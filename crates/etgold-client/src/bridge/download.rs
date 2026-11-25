//! Server `.pk3` autodownload (`Com_InitDownloads` / `Com_NextDownload` from ET:Legacy
//! `qcommon/download.c`, `CL_ParseDownload` from `client/cl_parse.c`).
//!
//! After `svc_gamestate` the referenced paks (`sv_referencedPaks` / `sv_referencedPakNames` in
//! `CS_SYSTEMINFO`) are compared with the mounted VFS. Each missing pak is requested with
//! `download <name>.pk3`; the server answers with UDP `svc_download` blocks (acknowledged with
//! `nextdl <block>`) or a `DLTYPE_WWW` redirect (`wwwdl ack`, an HTTP fetch, then `wwwdl done`).
//! When the list is empty the client sends `donedl` and the server resends the gamestate.
//!
//! Every finished file is verified (announced size, ZIP structure, `sv_referencedPaks` checksum)
//! before it replaces anything under `fs_homepath`; HTTP redirects are restricted to public
//! destinations unless the game server itself is on a private network.

use std::collections::{HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use etgold_cvar::InfoString;
use etgold_net::{DL_FLAG_DISCON, DL_FLAG_URL, DownloadMessage};
use etgold_vfs::{
    DEFAULT_MAX_DOWNLOAD_BYTES, DownloadProgress, HttpDownloadConfig, HttpDownloader,
    Pk3DownloadTarget, UdpBlockStatus, UdpDownloadSession, VfsError, is_public_ip,
    validate_http_url,
};
use tracing::{info, warn};

/// One file to fetch: the server-side name and the local destination (both `<mod>/<file>.pk3`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDownload {
    /// Name requested from the server (`download <remote>`).
    pub remote: String,
    /// Destination under `fs_homepath` (differs when a pak with the same name already exists).
    pub local: String,
    /// Pak checksum from `sv_referencedPaks` the downloaded file must match.
    pub checksum: i32,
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

/// `FS_idPak` for W:ET: the stock `etmain/pak0..pak2` and `etmain/mp_bin` archives are never
/// downloaded (a server must not be able to replace or plant them).
fn is_id_pak(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "etmain/pak0" | "etmain/pak1" | "etmain/pak2" | "etmain/mp_bin"
    )
}

/// `FS_CheckDirTraversal` plus the `<mod>/<file>` shape required for a download target, limited
/// to `etmain` or the server's (already validated) `fs_game`. Returns the name with the folder
/// spelled as mounted locally, which is used for the destination path.
fn safe_pak_name(name: &str, fs_game: &str) -> Option<String> {
    let mut parts = name.split('/');
    let (Some(dir), Some(file), None) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    let ok = |s: &str| {
        !s.is_empty()
            && !s.starts_with('.')
            && !s.contains("..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    };
    if !ok(dir) || !ok(file) {
        return None;
    }
    let dir = if dir.eq_ignore_ascii_case("etmain") {
        "etmain"
    } else if !fs_game.is_empty() && dir.eq_ignore_ascii_case(fs_game) {
        fs_game
    } else {
        return None;
    };
    Some(format!("{dir}/{file}"))
}

/// `FS_ComparePaks(dlstring = qtrue)`: the paks to download, in server order.
///
/// `have` holds the checksums of mounted paks; `fs_game` is the server's mounted game folder
/// (downloads may only target it or `etmain`); `exists(local)` reports whether a file named
/// `<mod>/<file>.pk3` already exists in `fs_homepath`, in which case the download goes to
/// `<name>.<checksum hex>.pk3` instead. `already_downloaded` lists remote names fetched earlier
/// on this connection (kept across `DL_FLAG_DISCON` reconnects): needing one of them again means
/// the server's checksum never matched, which is reported as an error instead of looping forever.
pub fn missing_downloads(
    referenced: &[(i32, String)],
    have: &HashSet<i32>,
    fs_game: &str,
    exists: impl Fn(&str) -> bool,
    already_downloaded: &[String],
) -> Result<Vec<PendingDownload>, String> {
    let mut out = Vec::new();
    for (checksum, name) in referenced {
        if is_id_pak(name) || have.contains(checksum) {
            continue;
        }
        let Some(local_name) = safe_pak_name(name, fs_game) else {
            warn!(name = %name, "invalid download name");
            continue;
        };
        let remote = format!("{name}.pk3");
        if already_downloaded.contains(&remote) {
            return Err(format!(
                "Downloaded {remote}, but it does not match the server's checksum."
            ));
        }
        let local = format!("{local_name}.pk3");
        let local = if exists(&local) {
            format!("{local_name}.{:08x}.pk3", *checksum as u32)
        } else {
            local
        };
        out.push(PendingDownload {
            remote,
            local,
            checksum: *checksum,
        });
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
///
/// The base must be a plain `http(s)://host[:port][/path]` URL: userinfo, queries and fragments
/// are rejected (destination address policy is enforced by the downloader on every hop).
#[must_use]
pub fn www_base_url(url: &str, remote: &str) -> Option<String> {
    let base = url.strip_suffix(remote)?.strip_suffix('/')?;
    validate_http_url(base).ok()?;
    Some(base.to_owned())
}

/// Console / drop message for a failed download.
fn failure_message(remote: &str, err: &VfsError) -> String {
    match err {
        VfsError::ChecksumMismatch { .. } => {
            format!("Downloaded {remote}, but it does not match the server's checksum.")
        }
        _ => format!("Download of {remote} failed: {err}"),
    }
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

/// Why an HTTP transfer failed: `checksum` selects `wwwdl chkfail` over `wwwdl fail`.
struct HttpFailure {
    checksum: bool,
    message: String,
}

enum HttpUpdate {
    Progress(u64, Option<u64>),
    Done(Result<(), HttpFailure>),
}

/// Everything the HTTP worker thread needs for one file.
struct HttpJob {
    base: String,
    remote: String,
    local: String,
    expected_size: Option<u64>,
    expected_checksum: i32,
    home: PathBuf,
    /// Game server address: `Referer: ET://<addr>` and the LAN exemption for private mirrors.
    server: Option<SocketAddr>,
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
    /// Game server address of the current batch.
    server: Option<SocketAddr>,
    /// Set right before an automatic `DL_FLAG_DISCON` reconnect: the next [`Self::reset`] keeps
    /// the download history so a still-mismatching pak is reported instead of looping.
    reconnect_pending: bool,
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

    /// Forget everything (new connection). After [`Self::prepare_reconnect`] the download
    /// history and server address survive this one reset.
    pub fn reset(&mut self) {
        self.cancel();
        let keep = std::mem::take(&mut self.reconnect_pending)
            .then(|| (std::mem::take(&mut self.downloaded), self.server));
        *self = Self::default();
        if let Some((downloaded, server)) = keep {
            self.downloaded = downloaded;
            self.server = server;
        }
    }

    /// Marks the upcoming reset as the automatic `DL_FLAG_DISCON` reconnect to the same server.
    pub fn prepare_reconnect(&mut self) {
        self.reconnect_pending = true;
    }

    /// Starts a batch (`Com_NextDownload`) for the server at `server`; returns the first
    /// `download` command.
    pub fn start(
        &mut self,
        files: Vec<PendingDownload>,
        home: PathBuf,
        server: Option<SocketAddr>,
    ) -> Vec<String> {
        self.cancel();
        self.total_files = files.len();
        self.queue = files.into();
        self.home = home;
        self.server = server;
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
                let Some(base) = www_base_url(&url, &cur.file.remote) else {
                    // Fall back to UDP (`wwwdl fail`).
                    warn!(url = %url, "rejecting download redirect URL");
                    step.commands.push("wwwdl fail".to_owned());
                    cur.transfer = Transfer::HttpFailed;
                    return step;
                };
                if flags & DL_FLAG_DISCON != 0 {
                    step.commands.push("wwwdl bbl8r".to_owned());
                    self.reconnect_after = true;
                }
                cur.total = u64::try_from(size).ok().filter(|&s| s > 0);
                cur.transfer = Transfer::Http(spawn_http(HttpJob {
                    base,
                    remote: cur.file.remote.clone(),
                    local: cur.file.local.clone(),
                    expected_size: cur.total,
                    expected_checksum: cur.file.checksum,
                    home: self.home.clone(),
                    server: self.server,
                }));
            }
            DownloadMessage::Block(block) => {
                if matches!(cur.transfer, Transfer::Requested | Transfer::HttpFailed)
                    && block.block == 0
                {
                    let total = block
                        .total_size
                        .and_then(|s| u64::try_from(s).ok())
                        .filter(|&s| s > 0);
                    let started = UdpDownloadSession::start(
                        &self.home,
                        &cur.file.local,
                        DEFAULT_MAX_DOWNLOAD_BYTES,
                    )
                    .and_then(|mut session| {
                        session.set_expected_size(total)?;
                        session.set_expected_checksum(Some(cur.file.checksum));
                        Ok(session)
                    });
                    match started {
                        Ok(session) => cur.transfer = Transfer::Udp(session),
                        Err(err) => {
                            warn!(%err, "could not create download file");
                            step.commands.push("stopdl".to_owned());
                            step.error = Some(failure_message(&cur.file.remote, &err));
                            return step;
                        }
                    }
                    cur.total = total;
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
                        warn!(%err, "download failed");
                        step.commands.push("stopdl".to_owned());
                        step.error = Some(failure_message(&cur.file.remote, &err));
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
                        done = Some(Err(HttpFailure {
                            checksum: false,
                            message: format!(
                                "Download of {} failed: download thread ended",
                                cur.file.remote
                            ),
                        }));
                        break;
                    }
                }
            }
        }
        match done {
            Some(Ok(())) if self.reconnect_after => {
                // `DL_FLAG_DISCON`: the server already dropped us, so `download <next>` could
                // never be sent. Finish the batch here; the reconnect fetches the remaining paks.
                if let Some(cur) = self.current.take() {
                    self.downloaded.push(cur.file.remote);
                }
                self.queue.clear();
                self.complete = true;
            }
            Some(Ok(())) => {
                step.commands.push("wwwdl done".to_owned());
                step.commands.extend(self.finish_current());
            }
            Some(Err(failure)) if self.reconnect_after => {
                // Disconnected download: nobody to fall back to (`Com_WebDownloadComplete`).
                step.error = Some(failure.message);
            }
            Some(Err(failure)) => {
                // `Com_WebDownloadComplete`: tell the server so it falls back to UDP.
                warn!(error = %failure.message, "HTTP download failed; falling back to UDP");
                step.commands.push(
                    if failure.checksum {
                        "wwwdl chkfail"
                    } else {
                        "wwwdl fail"
                    }
                    .to_owned(),
                );
                cur.transfer = Transfer::HttpFailed;
                cur.received = 0;
                cur.total = None;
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

fn spawn_http(job: HttpJob) -> HttpTransfer {
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = channel();
    let thread_cancel = Arc::clone(&cancel);
    let spawned = std::thread::Builder::new()
        .name("etgold-www-download".to_owned())
        .spawn(move || {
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
            let progress_tx = tx.clone();
            let result = downloader
                .download_pk3_to(&job.base, &target, &job.home, &thread_cancel, |p| {
                    let _ = progress_tx.send(HttpUpdate::Progress(p.bytes_received, p.total_bytes));
                })
                .map(|_| ())
                .map_err(|err| HttpFailure {
                    checksum: matches!(err, VfsError::ChecksumMismatch { .. }),
                    message: failure_message(&job.remote, &err),
                });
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
    use std::io::Write;
    use std::path::Path;

    use etgold_net::DownloadBlock;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    use super::*;

    fn refs() -> Vec<(i32, String)> {
        let info = InfoString::parse(
            r"\sv_referencedPaks\111 222 -333 \sv_referencedPakNames\etmain/pak0 etmain/goldrush_te legacy/legacy_v2.83",
        );
        referenced_paks(&info)
    }

    /// Isolated temporary `fs_homepath` for one test.
    fn temp_home(label: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!(
            "etgold-dl-test-{label}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        home
    }

    fn pk3_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            for &(name, data) in files {
                writer.start_file(name, opts).unwrap();
                writer.write_all(data).unwrap();
            }
            writer.finish().unwrap();
        }
        cursor.into_inner()
    }

    fn pk3_checksum(bytes: &[u8], dir: &Path) -> i32 {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("probe.pk3");
        std::fs::write(&path, bytes).unwrap();
        let sum = etgold_vfs::pk3_file_checksum(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        sum
    }

    fn block(block: u16, total_size: Option<i32>, data: &[u8]) -> DownloadMessage {
        DownloadMessage::Block(DownloadBlock {
            block,
            total_size,
            data: data.to_vec(),
        })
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
        let missing = missing_downloads(&refs(), &have, "legacy", |_| false, &[]).unwrap();
        assert_eq!(
            missing,
            vec![PendingDownload {
                remote: "legacy/legacy_v2.83.pk3".to_owned(),
                local: "legacy/legacy_v2.83.pk3".to_owned(),
                checksum: -333,
            }]
        );
        assert_eq!(
            missing_pak_names(&refs(), &have),
            vec!["legacy/legacy_v2.83"]
        );
    }

    #[test]
    fn id_paks_cover_pak0_to_pak2_and_mp_bin_only() {
        for stock in ["etmain/pak0", "etmain/PAK2", "etmain/mp_bin", "ETMAIN/MP_BIN"] {
            assert!(is_id_pak(stock), "{stock} must never be downloaded");
        }
        for custom in ["etmain/pak3", "etmain/pak10", "legacy/pak0", "etmain/mp_bin2"] {
            assert!(!is_id_pak(custom), "{custom} is a normal pak");
        }
        let refs = vec![
            (1, "etmain/mp_bin".to_owned()),
            (2, "etmain/pak3".to_owned()),
        ];
        let missing = missing_downloads(&refs, &HashSet::new(), "etmain", |_| false, &[]).unwrap();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].remote, "etmain/pak3.pk3");
    }

    #[test]
    fn download_targets_are_limited_to_etmain_and_the_server_fs_game() {
        let refs = vec![
            (1, "etmain/map_a".to_owned()),
            (2, "legacy/mod_b".to_owned()),
            (3, "etpro/other".to_owned()),
            (4, "LEGACY/mod_c".to_owned()),
        ];
        let missing = missing_downloads(&refs, &HashSet::new(), "legacy", |_| false, &[]).unwrap();
        let locals: Vec<&str> = missing.iter().map(|m| m.local.as_str()).collect();
        assert_eq!(
            locals,
            ["etmain/map_a.pk3", "legacy/mod_b.pk3", "legacy/mod_c.pk3"]
        );
        // The server-side name is requested verbatim.
        assert_eq!(missing[2].remote, "LEGACY/mod_c.pk3");
        // Without a mod only `etmain` is writable.
        let missing = missing_downloads(&refs, &HashSet::new(), "etmain", |_| false, &[]).unwrap();
        assert_eq!(missing.len(), 1);
    }

    #[test]
    fn existing_file_with_other_checksum_downloads_to_checksum_name() {
        let missing = missing_downloads(
            &refs(),
            &HashSet::new(),
            "legacy",
            |p| p.contains("goldrush"),
            &[],
        )
        .unwrap();
        assert_eq!(missing[0].local, "etmain/goldrush_te.000000de.pk3");
        assert_eq!(missing[0].remote, "etmain/goldrush_te.pk3");
        assert_eq!(missing[0].checksum, 222);
    }

    #[test]
    fn redownloading_the_same_pak_is_a_checksum_error_and_traversal_is_skipped() {
        let err = missing_downloads(
            &refs(),
            &HashSet::new(),
            "legacy",
            |_| false,
            &["etmain/goldrush_te.pk3".to_owned()],
        )
        .unwrap_err();
        assert!(err.contains("checksum"));
        let evil = vec![
            (5, "../etc/passwd".to_owned()),
            (6, "etmain/a/b".to_owned()),
            (7, "../etmain".to_owned()),
        ];
        assert!(
            missing_downloads(&evil, &HashSet::new(), "etmain", |_| false, &[])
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
    fn www_base_url_rejects_query_fragment_and_userinfo_injection() {
        for url in [
            "http://127.0.0.1:8080/internal?x=/etmain/a.pk3",
            "http://dl.example.com/#/etmain/a.pk3",
            "http://user:pw@dl.example.com/etmain/a.pk3",
            "http://dl.example.com@169.254.169.254/etmain/a.pk3",
            "http:///etmain/a.pk3",
            "http://dl example.com/etmain/a.pk3",
        ] {
            assert_eq!(www_base_url(url, "etmain/a.pk3"), None, "{url}");
        }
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
    fn udp_blocks_are_acknowledged_verified_and_complete_the_batch() {
        let home = temp_home("udp-ok");
        let payload = pk3_bytes(&[("maps/test_dl.bsp", b"bsp-data")]);
        let checksum = pk3_checksum(&payload, &home);
        let mut driver = DownloadDriver::default();
        let first = driver.start(
            vec![PendingDownload {
                remote: "etmain/test_dl.pk3".to_owned(),
                local: "etmain/test_dl.pk3".to_owned(),
                checksum,
            }],
            home.clone(),
            None,
        );
        assert_eq!(first, vec!["download etmain/test_dl.pk3".to_owned()]);
        let (head, tail) = payload.split_at(payload.len() / 2);
        let total = i32::try_from(payload.len()).unwrap();
        let step = driver.on_message(block(0, Some(total), head));
        assert_eq!(step.commands, vec!["nextdl 0".to_owned()]);
        let (progress, _) = driver.progress(0.0).unwrap();
        assert_eq!(
            (progress.bytes_received, progress.total_bytes),
            (head.len() as u64, Some(payload.len() as u64))
        );
        // A stale block is ignored without an ack.
        let stale = driver.on_message(block(0, None, &[9]));
        assert!(stale.commands.is_empty());
        let step = driver.on_message(block(1, None, tail));
        assert_eq!(step.commands, vec!["nextdl 1".to_owned()]);
        let step = driver.on_message(block(2, None, &[]));
        assert_eq!(step.commands, vec!["nextdl 2".to_owned()]);
        assert!(step.error.is_none());
        assert!(driver.complete);
        assert_eq!(driver.downloaded(), ["etmain/test_dl.pk3".to_owned()]);
        let installed = std::fs::read(home.join("etmain/test_dl.pk3")).unwrap();
        assert_eq!(installed, payload);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn udp_checksum_mismatch_or_garbage_aborts_without_installing() {
        let home = temp_home("udp-bad");
        let payload = pk3_bytes(&[("maps/evil.bsp", b"evil")]);
        for (data, checksum) in [
            (payload.clone(), 0x1234_5678),
            (b"<html>404</html>".to_vec(), 0),
        ] {
            let mut driver = DownloadDriver::default();
            driver.start(
                vec![PendingDownload {
                    remote: "etmain/evil.pk3".to_owned(),
                    local: "etmain/evil.pk3".to_owned(),
                    checksum,
                }],
                home.clone(),
                None,
            );
            driver.on_message(block(0, None, &data));
            let step = driver.on_message(block(1, None, &[]));
            assert!(step.commands.contains(&"stopdl".to_owned()));
            assert!(step.error.is_some());
            assert!(!driver.complete);
            assert!(driver.downloaded().is_empty());
            assert!(!home.join("etmain/evil.pk3").exists());
            assert!(!home.join("etmain/evil.pk3.tmp").exists());
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn udp_truncated_transfer_is_an_error() {
        let home = temp_home("udp-short");
        let payload = pk3_bytes(&[("maps/short.bsp", b"short")]);
        let mut driver = DownloadDriver::default();
        driver.start(
            vec![PendingDownload {
                remote: "etmain/short.pk3".to_owned(),
                local: "etmain/short.pk3".to_owned(),
                checksum: 0,
            }],
            home.clone(),
            None,
        );
        let announced = i32::try_from(payload.len() + 100).unwrap();
        driver.on_message(block(0, Some(announced), &payload));
        let step = driver.on_message(block(1, None, &[]));
        assert!(step.error.is_some());
        assert!(!home.join("etmain/short.pk3").exists());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn udp_oversized_announcement_is_an_error_not_a_skip() {
        let home = temp_home("udp-big");
        let mut driver = DownloadDriver::default();
        driver.start(
            vec![
                PendingDownload {
                    remote: "etmain/big.pk3".to_owned(),
                    local: "etmain/big.pk3".to_owned(),
                    checksum: 0,
                },
                PendingDownload {
                    remote: "etmain/next.pk3".to_owned(),
                    local: "etmain/next.pk3".to_owned(),
                    checksum: 1,
                },
            ],
            home.clone(),
            None,
        );
        let step = driver.on_message(block(0, Some(i32::MAX), b"x"));
        assert_eq!(step.commands, vec!["stopdl".to_owned()]);
        assert!(step.error.is_some());
        assert!(driver.downloaded().is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Feeds an HTTP worker result straight into the driver.
    fn fake_http(driver: &mut DownloadDriver, result: Result<(), HttpFailure>) {
        let (tx, rx) = channel();
        tx.send(HttpUpdate::Done(result)).unwrap();
        if let Some(cur) = driver.current.as_mut() {
            cur.transfer = Transfer::Http(HttpTransfer {
                cancel: Arc::new(AtomicBool::new(false)),
                rx: Mutex::new(rx),
            });
        }
    }

    fn two_files() -> Vec<PendingDownload> {
        ["etmain/one.pk3", "etmain/two.pk3"]
            .into_iter()
            .enumerate()
            .map(|(i, name)| PendingDownload {
                remote: name.to_owned(),
                local: name.to_owned(),
                checksum: i as i32,
            })
            .collect()
    }

    #[test]
    fn disconnected_www_download_completes_the_batch_after_each_file() {
        let mut driver = DownloadDriver::default();
        driver.start(two_files(), std::env::temp_dir(), None);
        driver.reconnect_after = true;
        fake_http(&mut driver, Ok(()));
        let step = driver.poll_http();
        // No `download <file2>` on the dead connection; reconnect instead.
        assert!(step.commands.is_empty());
        assert!(step.error.is_none());
        assert!(driver.complete);
        assert!(driver.is_active());
        assert_eq!(driver.downloaded(), ["etmain/one.pk3".to_owned()]);
    }

    #[test]
    fn automatic_reconnect_keeps_the_download_history_but_a_new_connection_does_not() {
        let server: SocketAddr = "203.0.113.5:27960".parse().unwrap();
        let mut driver = DownloadDriver::default();
        driver.start(two_files(), std::env::temp_dir(), Some(server));
        driver.reconnect_after = true;
        fake_http(&mut driver, Ok(()));
        driver.poll_http();
        driver.prepare_reconnect();
        driver.reset();
        assert_eq!(driver.downloaded(), ["etmain/one.pk3".to_owned()]);
        assert!(!driver.is_active());
        // The reconnect's gamestate still references a mismatching one.pk3: error, no loop.
        let refs = vec![(0, "etmain/one".to_owned()), (1, "etmain/two".to_owned())];
        let err = missing_downloads(
            &refs,
            &HashSet::new(),
            "etmain",
            |_| false,
            driver.downloaded(),
        )
        .unwrap_err();
        assert!(err.contains("etmain/one.pk3"));
        // A manual disconnect / connect forgets it.
        driver.reset();
        assert!(driver.downloaded().is_empty());
    }

    #[test]
    fn failed_www_download_falls_back_to_udp_when_connected() {
        let mut driver = DownloadDriver::default();
        driver.start(two_files(), std::env::temp_dir(), None);
        fake_http(
            &mut driver,
            Err(HttpFailure {
                checksum: false,
                message: "404".to_owned(),
            }),
        );
        let step = driver.poll_http();
        assert_eq!(step.commands, vec!["wwwdl fail".to_owned()]);
        assert!(step.error.is_none());
        assert!(driver.downloaded().is_empty());

        fake_http(
            &mut driver,
            Err(HttpFailure {
                checksum: true,
                message: "bad".to_owned(),
            }),
        );
        let step = driver.poll_http();
        assert_eq!(step.commands, vec!["wwwdl chkfail".to_owned()]);

        // With `DL_FLAG_DISCON` there is no server to fall back to.
        driver.reconnect_after = true;
        fake_http(
            &mut driver,
            Err(HttpFailure {
                checksum: false,
                message: "Download of etmain/one.pk3 failed".to_owned(),
            }),
        );
        let step = driver.poll_http();
        assert!(step.commands.is_empty());
        assert!(step.error.is_some());
    }

    #[test]
    fn redirect_with_checksum_named_local_file_still_uses_http() {
        let mut driver = DownloadDriver::default();
        driver.start(
            vec![PendingDownload {
                remote: "etmain/map.pk3".to_owned(),
                local: "etmain/map.0000002a.pk3".to_owned(),
                checksum: 42,
            }],
            temp_home("http-local"),
            None,
        );
        let step = driver.on_message(DownloadMessage::WwwRedirect {
            url: "http://192.0.2.1/et/etmain/map.pk3".to_owned(),
            size: 10,
            flags: 0,
        });
        assert_eq!(step.commands, vec!["wwwdl ack".to_owned()]);
        assert_eq!(driver.transport_label(), "HTTP");
        driver.cancel();
    }

    #[test]
    fn injected_redirect_url_falls_back_to_udp() {
        let mut driver = DownloadDriver::default();
        driver.start(two_files(), std::env::temp_dir(), None);
        let step = driver.on_message(DownloadMessage::WwwRedirect {
            url: "http://127.0.0.1:8080/internal?x=/etmain/one.pk3".to_owned(),
            size: 0,
            flags: DL_FLAG_DISCON,
        });
        assert_eq!(
            step.commands,
            vec!["wwwdl ack".to_owned(), "wwwdl fail".to_owned()]
        );
        assert!(!driver.reconnect_after);
        assert_eq!(driver.transport_label(), "UDP");
    }

    #[test]
    fn server_errors_and_fallback_urls_drop_the_connection() {
        let mut driver = DownloadDriver::default();
        driver.start(
            vec![PendingDownload {
                remote: "etmain/x.pk3".to_owned(),
                local: "etmain/x.pk3".to_owned(),
                checksum: 0,
            }],
            std::env::temp_dir(),
            None,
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
