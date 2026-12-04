//! Background worker thread primitives for HTTP FastDL and QuicDL pak transfers.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use etgold_quicdl::{QuicDlOffer, QuicDlSession};
use etgold_vfs::{
    DEFAULT_MAX_DOWNLOAD_BYTES, DownloadProgress, HttpDownloadConfig, HttpDownloader,
    Pk3DownloadTarget, VfsError, is_public_ip,
};
use tracing::warn;

use super::manifest::failure_message;

/// Why an HTTP or mirror transfer failed: `checksum` selects `wwwdl chkfail` over `wwwdl fail`.
pub(super) struct HttpFailure {
    pub(super) checksum: bool,
    pub(super) message: String,
}

pub(super) enum HttpUpdate {
    Progress(u64, Option<u64>),
    Done(Result<(), HttpFailure>),
}

/// Everything the HTTP worker thread needs for one file.
pub(super) struct HttpJob {
    pub(super) base: String,
    pub(super) remote: String,
    pub(super) local: String,
    pub(super) expected_size: Option<u64>,
    pub(super) expected_checksum: i32,
    pub(super) home: PathBuf,
    /// Game server address: `Referer: ET://<addr>` and the LAN exemption for private mirrors.
    pub(super) server: Option<SocketAddr>,
}

/// Everything the QuicDL worker thread needs for one file.
pub(super) struct QuicJob {
    pub(super) offer: QuicDlOffer,
    pub(super) session: Arc<Mutex<Option<QuicDlSession>>>,
    pub(super) keep_session: bool,
    pub(super) remote: String,
    pub(super) local: String,
    pub(super) expected_checksum: i32,
    pub(super) home: PathBuf,
}

pub(super) struct HttpTransfer {
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) rx: Mutex<Receiver<HttpUpdate>>,
}

impl HttpTransfer {
    /// Runs `work` on a named worker thread, forwarding its progress and result.
    pub(super) fn spawn(
        name: &str,
        work: impl FnOnce(&AtomicBool, &mut dyn FnMut(&DownloadProgress)) -> Result<(), HttpFailure>
        + Send
        + 'static,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = channel();
        let thread_cancel = Arc::clone(&cancel);
        let spawned = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                let progress_tx = tx.clone();
                let result = work(&thread_cancel, &mut |p| {
                    let _ = progress_tx.send(HttpUpdate::Progress(p.bytes_received, p.total_bytes));
                });
                let _ = tx.send(HttpUpdate::Done(result));
            });
        if let Err(err) = spawned {
            warn!(%err, thread = name, "failed to start download thread");
        }
        Self {
            cancel,
            rx: Mutex::new(rx),
        }
    }
}

pub(super) fn spawn_quic(job: QuicJob) -> HttpTransfer {
    HttpTransfer::spawn("etgold-quicdl-download", move |cancel, progress| {
        let target = Pk3DownloadTarget {
            remote: &job.remote,
            local: &job.local,
            expected_size: None,
            expected_checksum: Some(job.expected_checksum),
        };
        let cached = job
            .session
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
            .filter(|session| session.offer() == job.offer);
        let mut session = match cached {
            Some(session) => session,
            None => QuicDlSession::new(job.offer).map_err(|err| HttpFailure {
                checksum: err.is_checksum_mismatch(),
                message: format!("Download of {} failed: {err}", job.remote),
            })?,
        };
        let result = session
            .download_pk3(
                &target,
                &job.home,
                DEFAULT_MAX_DOWNLOAD_BYTES,
                cancel,
                progress,
            )
            .map(|_| ())
            .map_err(|err| HttpFailure {
                checksum: err.is_checksum_mismatch(),
                message: format!("Download of {} failed: {err}", job.remote),
            });
        if result.is_ok()
            && job.keep_session
            && !cancel.load(Ordering::Relaxed)
            && let Ok(mut slot) = job.session.lock()
        {
            *slot = Some(session);
        }
        result
    })
}

pub(super) fn spawn_http(job: HttpJob) -> HttpTransfer {
    HttpTransfer::spawn("etgold-www-download", move |cancel, progress| {
        let downloader = HttpDownloader::new(HttpDownloadConfig {
            read_timeout: Duration::from_secs(30),
            // `DL_BeginDownload`: hotlink-protected FastDL mirrors check this.
            referer: job.server.map(|addr| format!("ET://{addr}")),
            // Private mirrors are only reachable when playing on a private network.
            allow_private_hosts: job.server.is_some_and(|addr| !is_public_ip(addr.ip())),
            ..HttpDownloadConfig::default()
        });
        let target = Pk3DownloadTarget {
            remote: &job.remote,
            local: &job.local,
            expected_size: job.expected_size,
            expected_checksum: Some(job.expected_checksum),
        };
        downloader
            .download_pk3_to(&job.base, &target, &job.home, cancel, progress)
            .map(|_| ())
            .map_err(|err| HttpFailure {
                checksum: matches!(err, VfsError::ChecksumMismatch { .. }),
                message: failure_message(&job.remote, &err),
            })
    })
}
