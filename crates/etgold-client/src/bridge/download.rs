//! Server `.pk3` autodownload (`Com_InitDownloads` / `Com_NextDownload` from ET:Legacy
//! `qcommon/download.c`, `CL_ParseDownload` from `client/cl_parse.c`).
//!
//! After `svc_gamestate` the referenced paks (`sv_referencedPaks` / `sv_referencedPakNames` in
//! `CS_SYSTEMINFO`) are compared with the mounted VFS. Each missing pak is requested with
//! `download <name>.pk3`; the server answers with UDP `svc_download` blocks (acknowledged with
//! `nextdl <block>`) or a `DLTYPE_WWW` redirect (`wwwdl ack`, an HTTP fetch, then `wwwdl done`).
//! When the list is empty the client sends `donedl` and the server resends the gamestate.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use etgold_cvar::InfoString;
use etgold_net::{DL_FLAG_DISCON, DL_FLAG_URL, DownloadMessage};
use etgold_vfs::{
    DEFAULT_MAX_DOWNLOAD_BYTES, DownloadProgress, HttpDownloadConfig, HttpDownloader,
    UdpBlockStatus, UdpDownloadSession,
};
use tracing::{info, warn};

/// One file to fetch: the server-side name and the local destination (both `<mod>/<file>.pk3`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDownload {
    /// Name requested from the server (`download <remote>`).
    pub remote: String,
    /// Destination under `fs_homepath` (differs when a pak with the same name already exists).
    pub local: String,
}

/// `(checksum, name)` pairs from `sv_referencedPaks` / `sv_referencedPakNames`.
#[must_use]
pub fn referenced_paks(system_info: &InfoString) -> Vec<(i32, String)> {
    let sums = system_info.get("sv_referencedPaks").unwrap_or_default();
    let names = system_info.get("sv_referencedPakNames").unwrap_or_default();
    sums.split_whitespace()
        .zip(names.split_whitespace())
        .filter_map(|(sum, name)| Some((sum.parse::<i32>().ok()?, name.to_owned())))
        .collect()
}

/// `FS_idPak`: the stock `etmain/pak*` archives are never downloaded.
fn is_id_pak(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower
        .strip_prefix("etmain/pak")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

/// `FS_CheckDirTraversal` plus the `<mod>/<file>` shape required for a download target.
fn is_safe_pak_name(name: &str) -> bool {
    let mut parts = name.split('/');
    let (Some(dir), Some(file), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let ok = |s: &str| {
        !s.is_empty()
            && !s.starts_with('.')
            && !s.contains("..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    };
    ok(dir) && ok(file)
}

/// `FS_ComparePaks(dlstring = qtrue)`: the paks to download, in server order.
///
/// `have` holds the checksums of mounted paks; `exists(local)` reports whether a file named
/// `<mod>/<file>.pk3` already exists in `fs_homepath`, in which case the download goes to
/// `<name>.<checksum hex>.pk3` instead. `already_downloaded` lists remote names fetched earlier
/// on this connection: needing one of them again means the server's checksum never matched, which
/// is reported as an error instead of looping forever.
pub fn missing_downloads(
    referenced: &[(i32, String)],
    have: &HashSet<i32>,
    exists: impl Fn(&str) -> bool,
    already_downloaded: &[String],
) -> Result<Vec<PendingDownload>, String> {
    let mut out = Vec::new();
    for (checksum, name) in referenced {
        if is_id_pak(name) || have.contains(checksum) {
            continue;
        }
        if !is_safe_pak_name(name) {
            warn!(name = %name, "invalid download name");
            continue;
        }
        let remote = format!("{name}.pk3");
        if already_downloaded.contains(&remote) {
            return Err(format!(
                "Downloaded {remote}, but it does not match the server's checksum."
            ));
        }
        let local = if exists(&remote) {
            format!("{name}.{:08x}.pk3", *checksum as u32)
        } else {
            remote.clone()
        };
        out.push(PendingDownload { remote, local });
    }
    Ok(out)
}

/// Names (without `.pk3`) of the referenced paks that are not mounted (`com_missingFiles`).
#[must_use]
pub fn missing_pak_names(referenced: &[(i32, String)], have: &HashSet<i32>) -> Vec<String> {
    referenced
        .iter()
        .filter(|(sum, name)| !is_id_pak(name) && !have.contains(sum))
        .map(|(_, name)| name.clone())
        .collect()
}

/// Splits a `DLTYPE_WWW` URL (`<sv_wwwBaseURL>/<remote>`) into its base URL.
#[must_use]
pub fn www_base_url(url: &str, remote: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return None;
    }
    let base = url.strip_suffix(remote)?.strip_suffix('/')?;
    (!base.is_empty()).then(|| base.to_owned())
}

/// Exponentially smoothed transfer rate for the download modal's speed and ETA.
#[derive(Debug, Clone, Default)]
pub struct RateEstimator {
    last: Option<(f64, u64)>,
    bytes_per_sec: f64,
}

impl RateEstimator {
    /// Smoothing window in seconds.
    const WINDOW_SECS: f64 = 2.0;

    /// Forgets all samples (new file).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Records `bytes` received in total at `now_secs`; returns the smoothed rate.
    pub fn sample(&mut self, now_secs: f64, bytes: u64) -> f64 {
        match self.last {
            Some((t, b)) if now_secs > t => {
                let dt = now_secs - t;
                let inst = bytes.saturating_sub(b) as f64 / dt;
                let alpha = (dt / Self::WINDOW_SECS).min(1.0);
                self.bytes_per_sec = if self.bytes_per_sec == 0.0 {
                    inst
                } else {
                    self.bytes_per_sec + alpha * (inst - self.bytes_per_sec)
                };
                self.last = Some((now_secs, bytes));
            }
            Some(_) => {}
            None => self.last = Some((now_secs, bytes)),
        }
        self.bytes_per_sec
    }

    /// Current rate in bytes per second.
    #[must_use]
    pub fn rate(&self) -> f64 {
        self.bytes_per_sec
    }
}

/// Estimated seconds remaining, if the total and a rate are known.
#[must_use]
pub fn eta_secs(received: u64, total: Option<u64>, bytes_per_sec: f64) -> Option<f64> {
    let total = total?;
    (bytes_per_sec > 1.0 && received < total).then(|| (total - received) as f64 / bytes_per_sec)
}

enum HttpUpdate {
    Progress(u64, Option<u64>),
    Done(Result<(), String>),
}

struct HttpTransfer {
    cancel: Arc<AtomicBool>,
    rx: Mutex<Receiver<HttpUpdate>>,
}

enum Transfer {
    /// `download` sent; waiting for block 0 or a WWW redirect.
    Requested,
    /// UDP block transfer (the file is opened at block 0).
    Udp(UdpDownloadSession),
    /// HTTP transfer on a worker thread.
    Http(HttpTransfer),
    /// The server keeps resending the redirect until it sees `wwwdl ack`; ignore those.
    HttpFailed,
}

struct ActiveDownload {
    file: PendingDownload,
    transfer: Transfer,
    received: u64,
    total: Option<u64>,
}

/// What the caller must do after feeding the driver.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DownloadStep {
    /// Reliable commands to queue (`nextdl`, `wwwdl ack`, `download`, `stopdl`...).
    pub commands: Vec<String>,
    /// The connection must be dropped with this reason.
    pub error: Option<String>,
}

/// Download list and current transfer for one connection.
#[derive(Default)]
pub struct DownloadDriver {
    queue: VecDeque<PendingDownload>,
    current: Option<ActiveDownload>,
    downloaded: Vec<String>,
    home: PathBuf,
    rate: RateEstimator,
    /// Every queued file finished: remount the VFS and send `donedl` (or reconnect).
    pub complete: bool,
    /// `DL_FLAG_DISCON`: the server drops us during the HTTP download; reconnect afterwards.
    pub reconnect_after: bool,
    /// Files in this batch (for "file N of M").
    pub total_files: usize,
}

impl DownloadDriver {
    /// Whether a download batch is running (or waiting for the VFS remount).
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.current.is_some() || !self.queue.is_empty() || self.complete
    }

    /// Remote names fetched on this connection (checksum loop guard).
    #[must_use]
    pub fn downloaded(&self) -> &[String] {
        &self.downloaded
    }

    /// Forget everything (new connection).
    pub fn reset(&mut self) {
        self.cancel();
        *self = Self::default();
    }

    /// Starts a batch (`Com_NextDownload`); returns the first `download` command.
    pub fn start(&mut self, files: Vec<PendingDownload>, home: PathBuf) -> Vec<String> {
        self.total_files = files.len();
        self.queue = files.into();
        self.home = home;
        self.complete = false;
        self.reconnect_after = false;
        self.next()
    }

    /// 1-based index of the current file.
    #[must_use]
    pub fn file_number(&self) -> usize {
        self.total_files.saturating_sub(self.queue.len())
    }

    fn next(&mut self) -> Vec<String> {
        self.rate.reset();
        match self.queue.pop_front() {
            Some(file) => {
                info!(file = %file.remote, "Client downloading");
                let cmd = format!("download {}", file.remote);
                self.current = Some(ActiveDownload {
                    file,
                    transfer: Transfer::Requested,
                    received: 0,
                    total: None,
                });
                vec![cmd]
            }
            None => {
                self.current = None;
                self.complete = true;
                Vec::new()
            }
        }
    }

    fn finish_current(&mut self) -> Vec<String> {
        if let Some(cur) = self.current.take() {
            self.downloaded.push(cur.file.remote);
        }
        self.next()
    }

    /// `CL_ParseDownload`.
    pub fn on_message(&mut self, msg: DownloadMessage) -> DownloadStep {
        let mut step = DownloadStep::default();
        let Some(cur) = self.current.as_mut() else {
            // "Server sending download, but no download was requested".
            step.commands.push("stopdl".to_owned());
            return step;
        };
        match msg {
            DownloadMessage::Error(reason) => {
                step.error = Some(if reason.trim().is_empty() {
                    format!("Server refused to send {}", cur.file.remote)
                } else {
                    reason.trim().to_owned()
                });
            }
            DownloadMessage::WwwRedirect { url, size, flags } => {
                if !matches!(cur.transfer, Transfer::Requested) {
                    return step; // repeated until acknowledged
                }
                if flags & DL_FLAG_URL != 0 {
                    step.commands.push("wwwdl bbl8r".to_owned());
                    step.error = Some(format!(
                        "This server requires downloading {} from:\n{url}",
                        cur.file.remote
                    ));
                    return step;
                }
                step.commands.push("wwwdl ack".to_owned());
                let base = www_base_url(&url, &cur.file.remote)
                    .filter(|_| cur.file.local == cur.file.remote);
                let Some(base) = base else {
                    // Fall back to UDP (`wwwdl fail`).
                    step.commands.push("wwwdl fail".to_owned());
                    cur.transfer = Transfer::HttpFailed;
                    return step;
                };
                if flags & DL_FLAG_DISCON != 0 {
                    step.commands.push("wwwdl bbl8r".to_owned());
                    self.reconnect_after = true;
                }
                cur.total = u64::try_from(size).ok().filter(|&s| s > 0);
                cur.transfer =
                    Transfer::Http(spawn_http(base, cur.file.remote.clone(), self.home.clone()));
            }
            DownloadMessage::Block(block) => {
                if matches!(cur.transfer, Transfer::Requested | Transfer::HttpFailed)
                    && block.block == 0
                {
                    match UdpDownloadSession::start(
                        &self.home,
                        &cur.file.local,
                        DEFAULT_MAX_DOWNLOAD_BYTES,
                    ) {
                        Ok(session) => cur.transfer = Transfer::Udp(session),
                        Err(err) => {
                            warn!(%err, "could not create download file");
                            step.commands.push("stopdl".to_owned());
                            step.commands.extend(self.finish_current());
                            return step;
                        }
                    }
                    cur.total = block
                        .total_size
                        .and_then(|s| u64::try_from(s).ok())
                        .filter(|&s| s > 0);
                }
                let Transfer::Udp(session) = &mut cur.transfer else {
                    return step;
                };
                // Block numbers are 16-bit on the wire.
                let expected = session.expected_block();
                if block.block != expected as u16 {
                    return step; // "Expected block %d, got %d"
                }
                match session.receive_block(expected, &block.data) {
                    Ok(UdpBlockStatus::InProgress { bytes_received, .. }) => {
                        cur.received = bytes_received;
                        step.commands.push(format!("nextdl {}", block.block));
                    }
                    Ok(UdpBlockStatus::Completed { path, .. }) => {
                        info!(path = %path.display(), "download complete");
                        step.commands.push(format!("nextdl {}", block.block));
                        step.commands.extend(self.finish_current());
                    }
                    Ok(UdpBlockStatus::Duplicate { .. }) => {}
                    Err(err) => {
                        warn!(%err, "can't write download to disk");
                        step.commands.push("stopdl".to_owned());
                        step.commands.extend(self.finish_current());
                    }
                }
            }
        }
        step
    }

    /// Advances an HTTP transfer (`Com_WebDownloadLoop`).
    pub fn poll_http(&mut self) -> DownloadStep {
        let mut step = DownloadStep::default();
        let Some(cur) = self.current.as_mut() else {
            return step;
        };
        let Transfer::Http(http) = &cur.transfer else {
            return step;
        };
        let mut done = None;
        if let Ok(rx) = http.rx.lock() {
            loop {
                match rx.try_recv() {
                    Ok(HttpUpdate::Progress(received, total)) => {
                        cur.received = received;
                        if total.is_some() {
                            cur.total = total;
                        }
                    }
                    Ok(HttpUpdate::Done(result)) => {
                        done = Some(result);
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        done = Some(Err("download thread ended".to_owned()));
                        break;
                    }
                }
            }
        }
        match done {
            Some(Ok(())) => {
                if !self.reconnect_after {
                    step.commands.push("wwwdl done".to_owned());
                }
                step.commands.extend(self.finish_current());
            }
            Some(Err(err)) => {
                step.error = Some(format!("Download of {} failed: {err}", cur.file.remote));
            }
            None => {}
        }
        step
    }

    /// Stops the current transfer (cancel / disconnect); the partial file is removed.
    pub fn cancel(&mut self) {
        if let Some(cur) = self.current.take()
            && let Transfer::Http(http) = &cur.transfer
        {
            http.cancel.store(true, Ordering::Relaxed);
        }
        self.queue.clear();
        self.complete = false;
    }

    /// Progress of the current file and the smoothed rate.
    pub fn progress(&mut self, now_secs: f64) -> Option<(DownloadProgress, f64)> {
        let cur = self.current.as_ref()?;
        let rate = self.rate.sample(now_secs, cur.received);
        Some((
            DownloadProgress {
                file: cur.file.remote.clone(),
                bytes_received: cur.received,
                total_bytes: cur.total,
            },
            rate,
        ))
    }

    /// `"HTTP"` or `"UDP"` for the modal.
    #[must_use]
    pub fn transport_label(&self) -> &'static str {
        match self.current.as_ref().map(|c| &c.transfer) {
            Some(Transfer::Http(_)) => "HTTP",
            _ => "UDP",
        }
    }
}

fn spawn_http(base: String, remote: String, home: PathBuf) -> HttpTransfer {
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = channel();
    let thread_cancel = Arc::clone(&cancel);
    let spawned = std::thread::Builder::new()
        .name("etgold-www-download".to_owned())
        .spawn(move || {
            let downloader = HttpDownloader::new(HttpDownloadConfig {
                read_timeout: Duration::from_secs(30),
                ..HttpDownloadConfig::default()
            });
            let progress_tx = tx.clone();
            let result = downloader
                .download_pk3(&base, &remote, Path::new(&home), &thread_cancel, |p| {
                    let _ = progress_tx.send(HttpUpdate::Progress(p.bytes_received, p.total_bytes));
                })
                .map(|_| ())
                .map_err(|e| e.to_string());
            let _ = tx.send(HttpUpdate::Done(result));
        });
    if let Err(err) = spawned {
        warn!(%err, "failed to start download thread");
    }
    HttpTransfer {
        cancel,
        rx: Mutex::new(rx),
    }
}

#[cfg(test)]
mod tests {
    use etgold_net::DownloadBlock;

    use super::*;

    fn refs() -> Vec<(i32, String)> {
        let info = InfoString::parse(
            r"\sv_referencedPaks\111 222 -333 \sv_referencedPakNames\etmain/pak0 etmain/goldrush_te legacy/legacy_v2.83",
        );
        referenced_paks(&info)
    }

    #[test]
    fn referenced_paks_pair_checksums_with_names() {
        assert_eq!(
            refs(),
            vec![
                (111, "etmain/pak0".to_owned()),
                (222, "etmain/goldrush_te".to_owned()),
                (-333, "legacy/legacy_v2.83".to_owned()),
            ]
        );
    }

    #[test]
    fn missing_downloads_skip_id_paks_and_mounted_checksums() {
        let have: HashSet<i32> = [222].into();
        let missing = missing_downloads(&refs(), &have, |_| false, &[]).unwrap();
        assert_eq!(
            missing,
            vec![PendingDownload {
                remote: "legacy/legacy_v2.83.pk3".to_owned(),
                local: "legacy/legacy_v2.83.pk3".to_owned(),
            }]
        );
        assert_eq!(
            missing_pak_names(&refs(), &have),
            vec!["legacy/legacy_v2.83"]
        );
    }

    #[test]
    fn existing_file_with_other_checksum_downloads_to_checksum_name() {
        let missing =
            missing_downloads(&refs(), &HashSet::new(), |p| p.contains("goldrush"), &[]).unwrap();
        assert_eq!(missing[0].local, "etmain/goldrush_te.000000de.pk3");
        assert_eq!(missing[0].remote, "etmain/goldrush_te.pk3");
    }

    #[test]
    fn redownloading_the_same_pak_is_a_checksum_error_and_traversal_is_skipped() {
        let err = missing_downloads(
            &refs(),
            &HashSet::new(),
            |_| false,
            &["etmain/goldrush_te.pk3".to_owned()],
        )
        .unwrap_err();
        assert!(err.contains("checksum"));
        let evil = vec![
            (5, "../etc/passwd".to_owned()),
            (6, "etmain/a/b".to_owned()),
        ];
        assert!(
            missing_downloads(&evil, &HashSet::new(), |_| false, &[])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn www_base_url_strips_the_remote_name() {
        assert_eq!(
            www_base_url("http://dl.example.com/et/etmain/map.pk3", "etmain/map.pk3").as_deref(),
            Some("http://dl.example.com/et")
        );
        assert_eq!(
            www_base_url("ftp://x/etmain/map.pk3", "etmain/map.pk3"),
            None
        );
        assert_eq!(www_base_url("http://x/other.pk3", "etmain/map.pk3"), None);
    }

    #[test]
    fn rate_and_eta_follow_samples() {
        let mut rate = RateEstimator::default();
        assert_eq!(rate.sample(0.0, 0), 0.0);
        let r = rate.sample(1.0, 1000);
        assert!((r - 1000.0).abs() < 1e-6);
        assert_eq!(eta_secs(1000, Some(5000), r), Some(4.0));
        assert_eq!(eta_secs(1000, None, r), None);
        assert_eq!(eta_secs(5000, Some(5000), r), None);
    }

    #[test]
    fn udp_blocks_are_acknowledged_and_complete_the_batch() {
        let home = std::env::temp_dir().join(format!("etgold-dl-test-{}", std::process::id()));
        let mut driver = DownloadDriver::default();
        let first = driver.start(
            vec![PendingDownload {
                remote: "etmain/test_dl.pk3".to_owned(),
                local: "etmain/test_dl.pk3".to_owned(),
            }],
            home.clone(),
        );
        assert_eq!(first, vec!["download etmain/test_dl.pk3".to_owned()]);
        let step = driver.on_message(DownloadMessage::Block(DownloadBlock {
            block: 0,
            total_size: Some(4),
            data: vec![1, 2, 3, 4],
        }));
        assert_eq!(step.commands, vec!["nextdl 0".to_owned()]);
        let (progress, _) = driver.progress(0.0).unwrap();
        assert_eq!(
            (progress.bytes_received, progress.total_bytes),
            (4, Some(4))
        );
        // A stale block is ignored without an ack.
        let stale = driver.on_message(DownloadMessage::Block(DownloadBlock {
            block: 0,
            total_size: None,
            data: vec![9],
        }));
        assert!(stale.commands.is_empty());
        let step = driver.on_message(DownloadMessage::Block(DownloadBlock {
            block: 1,
            total_size: None,
            data: Vec::new(),
        }));
        assert_eq!(step.commands, vec!["nextdl 1".to_owned()]);
        assert!(driver.complete);
        assert_eq!(driver.downloaded(), ["etmain/test_dl.pk3".to_owned()]);
        assert!(home.join("etmain/test_dl.pk3").exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn server_errors_and_fallback_urls_drop_the_connection() {
        let mut driver = DownloadDriver::default();
        driver.start(
            vec![PendingDownload {
                remote: "etmain/x.pk3".to_owned(),
                local: "etmain/x.pk3".to_owned(),
            }],
            std::env::temp_dir(),
        );
        let step = driver.on_message(DownloadMessage::WwwRedirect {
            url: "https://example.com/get-maps".to_owned(),
            size: 0,
            flags: DL_FLAG_URL,
        });
        assert!(step.error.unwrap().contains("https://example.com/get-maps"));
        let step = driver.on_message(DownloadMessage::Error("File not found".to_owned()));
        assert_eq!(step.error.as_deref(), Some("File not found"));
    }
}
