//! Client side: fetch `.pk3` archives from the game server over QUIC.

use std::future::Future;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use etgold_vfs::{DownloadProgress, Pk3DownloadSink, Pk3DownloadTarget};
use socket2::{Domain, Protocol, Socket, Type};
use tracing::{debug, info};

use crate::socket::ClientSocket;
use crate::wire::{RESPONSE_HEADER_LEN, Request, ResponseStatus, decode_response_header};
use crate::{QuicDlError, tls};

/// Transfers attempted per file. A new attempt resumes from the last byte received, and is only
/// made when the previous one made progress (so an unreachable server fails over quickly).
const ATTEMPTS: usize = 3;
/// Time allowed for the QUIC handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest wait for the next piece of the response.
const READ_TIMEOUT: Duration = Duration::from_secs(20);
/// How often a blocked wait checks the cancel flag.
const CANCEL_POLL: Duration = Duration::from_millis(200);
/// Brief cap when flushing `CONNECTION_CLOSE` on session teardown.
const CLOSE_WAIT_TIMEOUT: Duration = Duration::from_millis(50);
/// Read buffer per chunk.
const CHUNK: usize = 256 * 1024;
/// Requested OS receive buffer for the client socket (best effort).
const RECV_BUFFER: usize = 8 * 1024 * 1024;
/// Application close code for a finished or abandoned transfer.
const CLOSE_DONE: quinn::VarInt = quinn::VarInt::from_u32(0);

/// Where and as whom to fetch: the game server, its advertised certificate, and the game
/// connection's identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuicDlOffer {
    /// Game server address (QuicDL shares its UDP port).
    pub server: SocketAddr,
    /// SHA-256 of the server certificate from `CS_SYSTEMINFO`.
    pub fingerprint: [u8; 32],
    /// Our client number on the game server.
    pub client_num: u16,
    /// Our game connection challenge.
    pub challenge: i32,
}

/// Reusable QuicDL client session bound to one server [`QuicDlOffer`].
///
/// Owns a single-threaded Tokio runtime, UDP socket, QUIC endpoint, and lazily established QUIC
/// connection so downloading multiple `.pk3` files from the same server reuses the runtime and
/// QUIC/TLS handshake instead of tearing down and reconnecting per file.
pub struct QuicDlSession {
    offer: QuicDlOffer,
    runtime: tokio::runtime::Runtime,
    endpoint: quinn::Endpoint,
    connection: Option<quinn::Connection>,
}

impl std::fmt::Debug for QuicDlSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuicDlSession")
            .field("server", &self.offer.server)
            .field("connected", &self.is_connected())
            .finish_non_exhaustive()
    }
}

impl QuicDlSession {
    /// Creates a new session bound to `offer`. The QUIC connection is opened on the first
    /// [`Self::download_pk3`] call and reused for subsequent files.
    pub fn new(offer: QuicDlOffer) -> Result<Self, QuicDlError> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()?;
        let endpoint = {
            let _context = runtime.enter();
            client_endpoint(&offer)?
        };
        Ok(Self {
            offer,
            runtime,
            endpoint,
            connection: None,
        })
    }

    /// The [`QuicDlOffer`] this session is bound to.
    #[must_use]
    pub fn offer(&self) -> QuicDlOffer {
        self.offer
    }

    /// Whether this session currently holds an open QUIC connection.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.connection
            .as_ref()
            .is_some_and(|conn| conn.close_reason().is_none())
    }

    /// Stable identifier of the active QUIC connection, if connected.
    #[must_use]
    pub fn connection_id(&self) -> Option<usize> {
        self.connection
            .as_ref()
            .filter(|conn| conn.close_reason().is_none())
            .map(quinn::Connection::stable_id)
    }

    /// Downloads `target.remote` into `<home>/<target.local>` over this session's QUIC connection
    /// and verifies it like any other pak download (announced size, ZIP structure,
    /// `target.expected_checksum`).
    ///
    /// Blocks the calling thread; `on_progress` is called after every chunk. Reuses the existing
    /// QUIC connection when alive, reconnecting transparently if it went stale or dropped
    /// mid-transfer (resuming from the last byte received up to [`ATTEMPTS`] times).
    pub fn download_pk3(
        &mut self,
        target: &Pk3DownloadTarget<'_>,
        home: &Path,
        max_bytes: u64,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(&DownloadProgress),
    ) -> Result<PathBuf, QuicDlError> {
        let mut sink = Pk3DownloadSink::create(home, target, max_bytes)?;
        let started = Instant::now();
        let offer = self.offer;
        let endpoint = &self.endpoint;
        let connection = &mut self.connection;
        self.runtime.block_on(async {
            let mut result = Ok(());
            let mut attempts_left = ATTEMPTS;
            let mut attempt = 0usize;
            while attempts_left > 0 {
                attempt += 1;
                attempts_left -= 1;
                let before = sink.bytes_written();
                if connection
                    .as_ref()
                    .is_some_and(|conn| conn.close_reason().is_some())
                {
                    *connection = None;
                }
                let reused = connection.is_some();
                let conn = match connection.as_ref() {
                    Some(conn) => conn.clone(),
                    None => match connect(endpoint, &offer, cancel).await {
                        Ok(conn) => {
                            *connection = Some(conn.clone());
                            conn
                        }
                        Err(err) => {
                            result = Err(err);
                            break;
                        }
                    },
                };
                result = transfer(
                    &conn,
                    &offer,
                    target.remote,
                    &mut sink,
                    cancel,
                    on_progress,
                )
                .await;
                match &result {
                    Ok(()) => break,
                    Err(QuicDlError::Cancelled) => {
                        conn.close(CLOSE_DONE, b"cancelled");
                        *connection = None;
                        break;
                    }
                    Err(QuicDlError::Refused { .. } | QuicDlError::Vfs(_)) => break,
                    Err(
                        err @ (QuicDlError::Connection(_)
                        | QuicDlError::Protocol(_)
                        | QuicDlError::Io(_)),
                    ) => {
                        conn.close(CLOSE_DONE, b"error");
                        *connection = None;
                        let made_progress = sink.bytes_written() > before;
                        let retry_stale = reused && !made_progress;
                        let can_retry =
                            (made_progress || retry_stale) && !cancel.load(Ordering::Relaxed);
                        if retry_stale {
                            // A silently dropped idle connection does not spend the fresh-connect
                            // attempt budget.
                            attempts_left = attempts_left.max(1);
                        }
                        if can_retry && attempts_left > 0 {
                            debug!(
                                file = target.remote,
                                attempt,
                                offset = sink.bytes_written(),
                                reused,
                                %err,
                                "QuicDL transfer interrupted; resuming"
                            );
                        } else {
                            break;
                        }
                    }
                }
            }
            result
        })?;
        let bytes = sink.bytes_written();
        let path = sink.commit()?;
        let secs = started.elapsed().as_secs_f64().max(0.001);
        info!(
            file = target.remote,
            bytes,
            kib_per_sec = (bytes as f64 / 1024.0 / secs).round(),
            "QuicDL download complete"
        );
        Ok(path)
    }
}

impl Drop for QuicDlSession {
    fn drop(&mut self) {
        if let Some(conn) = self.connection.take() {
            conn.close(CLOSE_DONE, b"done");
        }
        self.endpoint.close(CLOSE_DONE, b"done");
        if tokio::runtime::Handle::try_current().is_err() {
            let _ = self.runtime.block_on(async {
                // Yield once so Quinn's endpoint driver flushes CONNECTION_CLOSE on the UDP
                // socket, then drain briefly without stalling callers for a full second.
                tokio::task::yield_now().await;
                tokio::time::timeout(CLOSE_WAIT_TIMEOUT, self.endpoint.wait_idle()).await
            });
        }
    }
}

/// Downloads `target.remote` into `<home>/<target.local>` and verifies it like any other pak
/// download (announced size, ZIP structure, `target.expected_checksum`).
///
/// Blocks the calling thread (it runs its own single-threaded runtime); `on_progress` is called
/// after every chunk. A dropped connection is resumed up to [`ATTEMPTS`] times.
///
/// For downloading multiple `.pk3` files from the same server, prefer [`QuicDlSession`] so the
/// Tokio runtime and QUIC/TLS connection are reused across files.
pub fn download_pk3(
    offer: &QuicDlOffer,
    target: &Pk3DownloadTarget<'_>,
    home: &Path,
    max_bytes: u64,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(&DownloadProgress),
) -> Result<PathBuf, QuicDlError> {
    let mut session = QuicDlSession::new(*offer)?;
    session.download_pk3(target, home, max_bytes, cancel, on_progress)
}

fn connection_error(err: impl std::fmt::Display) -> QuicDlError {
    QuicDlError::Connection(err.to_string())
}

fn client_endpoint(offer: &QuicDlOffer) -> Result<quinn::Endpoint, QuicDlError> {
    let (domain, bind): (Domain, SocketAddr) = if offer.server.is_ipv6() {
        (Domain::IPV6, (Ipv6Addr::UNSPECIFIED, 0).into())
    } else {
        (Domain::IPV4, (Ipv4Addr::UNSPECIFIED, 0).into())
    };
    let raw = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    let _ = raw.set_recv_buffer_size(RECV_BUFFER);
    raw.set_nonblocking(true)?;
    raw.bind(&bind.into())?;
    let io = tokio::net::UdpSocket::from_std(raw.into())?;
    let mut endpoint = quinn::Endpoint::new_with_abstract_socket(
        quinn::EndpointConfig::default(),
        None,
        Arc::new(ClientSocket::new(io)),
        Arc::new(quinn::TokioRuntime),
    )?;
    endpoint.set_default_client_config(tls::client_config(&offer.fingerprint)?);
    Ok(endpoint)
}

/// Awaits `fut`, giving up after `limit` or as soon as `cancel` is set.
async fn bounded<F: Future>(
    cancel: &AtomicBool,
    limit: Duration,
    fut: F,
) -> Result<F::Output, QuicDlError> {
    let deadline = Instant::now() + limit;
    let mut fut = pin!(fut);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(QuicDlError::Cancelled);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(QuicDlError::Connection("timed out".to_owned()));
        }
        if let Ok(out) = tokio::time::timeout((deadline - now).min(CANCEL_POLL), fut.as_mut()).await
        {
            return Ok(out);
        }
    }
}

/// Opens a fresh QUIC connection to `offer.server`.
async fn connect(
    endpoint: &quinn::Endpoint,
    offer: &QuicDlOffer,
    cancel: &AtomicBool,
) -> Result<quinn::Connection, QuicDlError> {
    let connecting = endpoint
        .connect(offer.server, tls::SERVER_NAME)
        .map_err(connection_error)?;
    bounded(cancel, CONNECT_TIMEOUT, connecting)
        .await?
        .map_err(connection_error)
}

async fn transfer(
    connection: &quinn::Connection,
    offer: &QuicDlOffer,
    remote: &str,
    sink: &mut Pk3DownloadSink,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(&DownloadProgress),
) -> Result<(), QuicDlError> {
    let (mut send, mut recv) = bounded(cancel, READ_TIMEOUT, connection.open_bi())
        .await?
        .map_err(connection_error)?;
    let request = Request {
        client_num: offer.client_num,
        challenge: offer.challenge,
        offset: sink.bytes_written(),
        name: remote.to_owned(),
    }
    .encode()
    .map_err(QuicDlError::Protocol)?;
    send.write_all(&request).await.map_err(connection_error)?;
    send.finish().map_err(connection_error)?;

    let mut header = [0u8; RESPONSE_HEADER_LEN];
    bounded(cancel, READ_TIMEOUT, recv.read_exact(&mut header))
        .await?
        .map_err(connection_error)?;
    let (status, size, message_len) =
        decode_response_header(&header).map_err(QuicDlError::Protocol)?;
    if status != ResponseStatus::Ok {
        let mut message = vec![0u8; message_len];
        let _ = bounded(cancel, READ_TIMEOUT, recv.read_exact(&mut message)).await;
        return Err(QuicDlError::Refused {
            status,
            message: String::from_utf8_lossy(&message).into_owned(),
        });
    }
    sink.set_expected_size(size)?;

    let mut buf = vec![0u8; CHUNK];
    while sink.bytes_written() < size {
        let read = bounded(cancel, READ_TIMEOUT, recv.read(&mut buf))
            .await?
            .map_err(connection_error)?;
        let Some(n) = read else {
            return Err(QuicDlError::Connection(
                "server ended the transfer early".to_owned(),
            ));
        };
        sink.write(&buf[..n])?;
        on_progress(&DownloadProgress {
            file: sink.display_name().to_owned(),
            bytes_received: sink.bytes_written(),
            total_bytes: Some(size),
        });
    }
    Ok(())
}
