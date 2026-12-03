//! Server side: a QUIC endpoint on the game server's UDP socket.

use std::io::SeekFrom;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::socket::{Datagram, ServerSocket, is_transient};
use crate::wire::{MAX_REQUEST_LEN, Request, ResponseStatus, encode_response};
use crate::{QUICDL_MAGIC, QuicDlError, format_offer, tls};

/// Game datagrams the router may queue for the frame loop (a few frames of a full server).
const GAME_QUEUE: usize = 16_384;
/// QUIC datagrams queued for the endpoint.
const QUIC_QUEUE: usize = 4_096;
/// Time a client gets to send its request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// File read / stream write size.
const CHUNK: usize = 64 * 1024;
/// Unused bandwidth allowance carried over by the `sv_dlRate` gate.
const MAX_BURST: Duration = Duration::from_millis(100);
/// QUIC handshakes in progress at once.
const MAX_INCOMING: usize = 64;

/// What the game server decides for QuicDL requests. Called from QuicDL worker threads.
pub trait QuicDlPolicy: Send + Sync + 'static {
    /// Whether `client_num` / `challenge` belong to a player connected from `peer`.
    fn authorize(&self, client_num: u16, challenge: i32, peer: IpAddr) -> bool;
    /// Local path of the pak `name` (`<mod>/<file>.pk3`) if the server offers it for download.
    fn resolve(&self, name: &str) -> Option<PathBuf>;
    /// Total QuicDL bandwidth in KB/s (`0` = unlimited).
    fn rate_kbps(&self) -> u32;
}

/// QuicDL endpoint sharing the game server's UDP socket.
///
/// Until the first QuicDL datagram arrives, the game loop keeps reading the socket and passes
/// every datagram to [`Self::intercept`]. The first QuicDL datagram starts a router task that
/// reads the socket from then on: QUIC goes to the endpoint immediately, and game datagrams wait
/// in order for [`Self::recv_game`].
pub struct QuicDlServer {
    runtime: Option<tokio::runtime::Runtime>,
    endpoint: quinn::Endpoint,
    socket: Arc<UdpSocket>,
    quic_tx: mpsc::Sender<Datagram>,
    game_rx: Option<Receiver<Datagram>>,
    fingerprint: [u8; 32],
}

impl std::fmt::Debug for QuicDlServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuicDlServer")
            .field("routing", &self.is_routing())
            .finish_non_exhaustive()
    }
}

impl QuicDlServer {
    /// Starts the endpoint on a clone of the game socket (which must be non-blocking).
    pub fn start(
        game_socket: &std::net::UdpSocket,
        policy: Arc<dyn QuicDlPolicy>,
    ) -> Result<Self, QuicDlError> {
        let identity = tls::generate_identity()?;
        let mut server_config = tls::server_config(&identity)?;
        server_config.max_incoming(MAX_INCOMING);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("etgold-quicdl")
            .enable_io()
            .enable_time()
            .build()?;
        let clone = game_socket.try_clone()?;
        let (quic_tx, quic_rx) = mpsc::channel(QUIC_QUEUE);
        // Registering the socket and spawning the endpoint driver need the runtime context.
        let (socket, endpoint) = {
            let _context = runtime.enter();
            let socket = Arc::new(UdpSocket::from_std(clone)?);
            let endpoint = quinn::Endpoint::new_with_abstract_socket(
                quinn::EndpointConfig::default(),
                Some(server_config),
                Arc::new(ServerSocket::new(Arc::clone(&socket), quic_rx)),
                Arc::new(quinn::TokioRuntime),
            )?;
            (socket, endpoint)
        };
        runtime.spawn(accept_loop(
            endpoint.clone(),
            policy,
            Arc::new(RateGate::default()),
        ));
        info!(addr = ?socket.local_addr().ok(), "QUIC pak downloads enabled on the game port");
        Ok(Self {
            runtime: Some(runtime),
            endpoint,
            socket,
            quic_tx,
            game_rx: None,
            fingerprint: identity.fingerprint,
        })
    }

    /// SHA-256 of the server certificate.
    #[must_use]
    pub fn fingerprint(&self) -> &[u8; 32] {
        &self.fingerprint
    }

    /// `CS_SYSTEMINFO` value for [`crate::SYSTEMINFO_KEY`].
    #[must_use]
    pub fn offer(&self) -> String {
        format_offer(&self.fingerprint)
    }

    /// Whether the router reads the socket (the game loop must use [`Self::recv_game`]).
    #[must_use]
    pub fn is_routing(&self) -> bool {
        self.game_rx.is_some()
    }

    /// For datagrams the game loop read itself: returns `true` (and takes the datagram) when it
    /// belongs to QuicDL. The first one hands socket reads over to the router.
    pub fn intercept(&mut self, datagram: &[u8], from: SocketAddr) -> bool {
        let Some(quic) = datagram.strip_prefix(&QUICDL_MAGIC) else {
            return false;
        };
        let _ = self.quic_tx.try_send((quic.to_vec(), from));
        if self.game_rx.is_none()
            && let Some(runtime) = self.runtime.as_ref()
        {
            let (game_tx, game_rx) = sync_channel(GAME_QUEUE);
            runtime.spawn(route(
                Arc::clone(&self.socket),
                game_tx,
                self.quic_tx.clone(),
            ));
            self.game_rx = Some(game_rx);
            debug!("QuicDL router now reads the game socket");
        }
        true
    }

    /// Next game datagram the router queued, in arrival order.
    pub fn recv_game(&self) -> Option<Datagram> {
        self.game_rx.as_ref()?.try_recv().ok()
    }
}

impl Drop for QuicDlServer {
    fn drop(&mut self) {
        self.endpoint
            .close(quinn::VarInt::from_u32(0), b"server shutdown");
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// Reads the shared socket: QuicDL datagrams to QUIC, everything else to the game loop.
async fn route(
    socket: Arc<UdpSocket>,
    game_tx: SyncSender<Datagram>,
    quic_tx: mpsc::Sender<Datagram>,
) {
    let mut buf = vec![0u8; 65_536];
    let mut dropped = 0u64;
    loop {
        let (len, from) = match socket.recv_from(&mut buf).await {
            Ok(received) => received,
            Err(err) if is_transient(&err) => continue,
            Err(err) => {
                warn!(%err, "QuicDL router: receive failed");
                tokio::time::sleep(Duration::from_millis(1)).await;
                continue;
            }
        };
        let datagram = &buf[..len];
        if let Some(quic) = datagram.strip_prefix(&QUICDL_MAGIC) {
            let _ = quic_tx.try_send((quic.to_vec(), from));
            continue;
        }
        match game_tx.try_send((datagram.to_vec(), from)) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                dropped += 1;
                if dropped.is_power_of_two() {
                    warn!(dropped, "game packet queue full; dropping datagrams");
                }
            }
            Err(TrySendError::Disconnected(_)) => return,
        }
    }
}

async fn accept_loop(
    endpoint: quinn::Endpoint,
    policy: Arc<dyn QuicDlPolicy>,
    gate: Arc<RateGate>,
) {
    while let Some(incoming) = endpoint.accept().await {
        let policy = Arc::clone(&policy);
        let gate = Arc::clone(&gate);
        tokio::spawn(async move {
            match incoming.await {
                Ok(connection) => serve_connection(connection, policy, gate).await,
                Err(err) => debug!(%err, "QuicDL handshake failed"),
            }
        });
    }
}

async fn serve_connection(
    connection: quinn::Connection,
    policy: Arc<dyn QuicDlPolicy>,
    gate: Arc<RateGate>,
) {
    let peer = connection.remote_address().ip();
    while let Ok((send, recv)) = connection.accept_bi().await {
        tokio::spawn(serve_stream(
            send,
            recv,
            peer,
            Arc::clone(&policy),
            Arc::clone(&gate),
        ));
    }
}

async fn serve_stream(
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    peer: IpAddr,
    policy: Arc<dyn QuicDlPolicy>,
    gate: Arc<RateGate>,
) {
    let opened = open_requested(&mut recv, peer, policy.as_ref()).await;
    let (file, size, offset, name) = match opened {
        Ok(opened) => opened,
        Err((status, message)) => {
            debug!(%peer, ?status, %message, "QuicDL request refused");
            let _ = send.write_all(&encode_response(status, 0, &message)).await;
            let _ = send.finish();
            return;
        }
    };
    if send
        .write_all(&encode_response(ResponseStatus::Ok, size, ""))
        .await
        .is_err()
    {
        return;
    }
    debug!(%peer, file = %name, size, offset, "QuicDL transfer started");
    if let Err(err) = stream_file(file, size - offset, &mut send, policy.as_ref(), &gate).await {
        debug!(%peer, file = %name, %err, "QuicDL transfer aborted");
        let _ = send.reset(quinn::VarInt::from_u32(1));
        return;
    }
    let _ = send.finish();
    // Keep the stream alive until the client has everything (or goes away).
    let _ = send.stopped().await;
}

type Refusal = (ResponseStatus, String);

/// Reads, authorizes and resolves a request: `(file at offset, file size, offset, name)`.
async fn open_requested(
    recv: &mut quinn::RecvStream,
    peer: IpAddr,
    policy: &dyn QuicDlPolicy,
) -> Result<(tokio::fs::File, u64, u64, String), Refusal> {
    let bad = |message: &str| (ResponseStatus::BadRequest, message.to_owned());
    let raw = tokio::time::timeout(REQUEST_TIMEOUT, recv.read_to_end(MAX_REQUEST_LEN))
        .await
        .map_err(|_| bad("request timed out"))?
        .map_err(|_| bad("malformed request"))?;
    let request = Request::decode(&raw).map_err(|err| bad(&err))?;
    if !policy.authorize(request.client_num, request.challenge, peer) {
        return Err((
            ResponseStatus::Unauthorized,
            "not a player connected to this server".to_owned(),
        ));
    }
    let path = policy.resolve(&request.name).ok_or_else(|| {
        (
            ResponseStatus::NotFound,
            format!("{} is not offered for download", request.name),
        )
    })?;
    let unavailable = || {
        (
            ResponseStatus::Unavailable,
            "server could not read the file".to_owned(),
        )
    };
    let mut file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| unavailable())?;
    let size = file.metadata().await.map_err(|_| unavailable())?.len();
    if request.offset > size {
        return Err(bad("offset past the end of the file"));
    }
    file.seek(SeekFrom::Start(request.offset))
        .await
        .map_err(|_| unavailable())?;
    Ok((file, size, request.offset, request.name))
}

async fn stream_file(
    mut file: tokio::fs::File,
    mut remaining: u64,
    send: &mut quinn::SendStream,
    policy: &dyn QuicDlPolicy,
    gate: &RateGate,
) -> Result<(), String> {
    let mut buf = vec![0u8; CHUNK];
    while remaining > 0 {
        let want = usize::try_from(remaining).unwrap_or(CHUNK).min(CHUNK);
        let n = file
            .read(&mut buf[..want])
            .await
            .map_err(|err| err.to_string())?;
        if n == 0 {
            return Err("file shrank while sending".to_owned());
        }
        gate.acquire(n, policy.rate_kbps()).await;
        send.write_all(&buf[..n])
            .await
            .map_err(|err| err.to_string())?;
        remaining -= n as u64;
    }
    Ok(())
}

/// Server-wide pacing for `sv_dlRate`: each chunk reserves its share of time.
#[derive(Debug, Default)]
struct RateGate {
    next_free: Mutex<Option<Instant>>,
}

impl RateGate {
    async fn acquire(&self, bytes: usize, rate_kbps: u32) {
        if rate_kbps == 0 {
            return;
        }
        let cost = Duration::from_secs_f64(bytes as f64 / (f64::from(rate_kbps) * 1024.0));
        let start = {
            let mut next_free = self
                .next_free
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            let earliest = now.checked_sub(MAX_BURST).unwrap_or(now);
            let start = next_free.map_or(earliest, |t| t.max(earliest));
            *next_free = Some(start + cost);
            start
        };
        if start > Instant::now() {
            tokio::time::sleep_until(start.into()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_gate_paces_after_the_burst_allowance() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let gate = RateGate::default();
            // Unlimited never waits.
            let t0 = Instant::now();
            for _ in 0..100 {
                gate.acquire(1 << 20, 0).await;
            }
            assert!(t0.elapsed() < Duration::from_millis(50));

            // 1024 KB/s: 64 KiB chunks cost 62.5 ms each and up to 100 ms is pre-paid, so the
            // sixth chunk may start at 6 * 62.5 - 62.5 - 100 = 212.5 ms.
            let t0 = Instant::now();
            for _ in 0..6 {
                gate.acquire(64 * 1024, 1024).await;
            }
            let elapsed = t0.elapsed();
            assert!(elapsed >= Duration::from_millis(200), "{elapsed:?}");
            assert!(elapsed < Duration::from_millis(600), "{elapsed:?}");
        });
    }
}
