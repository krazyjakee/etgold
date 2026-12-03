//! Client side: fetch one `.pk3` from the game server over QUIC.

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

/// Downloads `target.remote` into `<home>/<target.local>` and verifies it like any other pak
/// download (announced size, ZIP structure, `target.expected_checksum`).
///
/// Blocks the calling thread (it runs its own single-threaded runtime); `on_progress` is called
/// after every chunk. A dropped connection is resumed up to [`ATTEMPTS`] times.
pub fn download_pk3(
    offer: &QuicDlOffer,
    target: &Pk3DownloadTarget<'_>,
    home: &Path,
    max_bytes: u64,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(&DownloadProgress),
) -> Result<PathBuf, QuicDlError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()?;
    let mut sink = Pk3DownloadSink::create(home, target, max_bytes)?;
    let started = Instant::now();
    runtime.block_on(async {
        let endpoint = client_endpoint(offer)?;
        let mut result = Ok(());
        for attempt in 1..=ATTEMPTS {
            let before = sink.bytes_written();
            result = fetch(
                &endpoint,
                offer,
                target.remote,
                &mut sink,
                cancel,
                on_progress,
            )
            .await;
            let resumable = attempt < ATTEMPTS
                && sink.bytes_written() > before
                && !cancel.load(Ordering::Relaxed);
            match &result {
                Err(
                    err @ (QuicDlError::Connection(_)
                    | QuicDlError::Protocol(_)
                    | QuicDlError::Io(_)),
                ) if resumable => {
                    debug!(
                        file = target.remote,
                        attempt,
                        offset = sink.bytes_written(),
                        %err,
                        "QuicDL transfer interrupted; resuming"
                    );
                }
                _ => break,
            }
        }
        endpoint.close(CLOSE_DONE, b"done");
        let _ = tokio::time::timeout(Duration::from_secs(1), endpoint.wait_idle()).await;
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

/// One request on a fresh connection, appending from `sink.bytes_written()`.
async fn fetch(
    endpoint: &quinn::Endpoint,
    offer: &QuicDlOffer,
    remote: &str,
    sink: &mut Pk3DownloadSink,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(&DownloadProgress),
) -> Result<(), QuicDlError> {
    let connecting = endpoint
        .connect(offer.server, tls::SERVER_NAME)
        .map_err(connection_error)?;
    let connection = bounded(cancel, CONNECT_TIMEOUT, connecting)
        .await?
        .map_err(connection_error)?;
    let result = transfer(&connection, offer, remote, sink, cancel, on_progress).await;
    connection.close(CLOSE_DONE, b"done");
    result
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
