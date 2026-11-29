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
//!
//! Community mirror fallback (`cl_mirrorFallback`, `cl_mirrorURLs`): server FastDL is always
//! tried first. When the server answers with UDP block 0 (no HTTP service, or after its HTTP
//! download failed) and a mirror index lists the pak, the client sends `stopdl`, fetches
//! `<mirror>/<sha256>.pk3` or its compressed `.gz` / `.zst` / `.zip` variant (unpacked with
//! bounded streaming decoders, then verified against both the index SHA-256 and the server
//! checksum), and continues with the next file. A mirror miss goes straight to UDP; a failed
//! mirror transfer re-requests the file from the server over UDP.

use std::collections::{HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use etgold_cvar::{CvarFlags, CvarRegistry, InfoString};
use etgold_net::{DL_FLAG_DISCON, DL_FLAG_URL, DownloadMessage};
use etgold_vfs::{
    DEFAULT_MAX_DOWNLOAD_BYTES, DEFAULT_MIRROR_URLS, DLCACHE_DIR, DownloadProgress,
    ETLEGACY_OFFICIAL_BASE_URL, HttpDownloadConfig, HttpDownloader, MirrorEntry, MirrorIndex,
    Pk3DownloadTarget, UdpBlockStatus, UdpDownloadSession, VfsError, is_public_ip,
    mirror_cache_dir, parse_mirror_urls, parse_official_etlegacy_pk3, validate_http_url,
};
use tracing::{info, warn};

/// Registers `cl_mirrorFallback` (1 = fall back to community mirrors) and `cl_mirrorURLs`
/// (space/comma-separated mirror base URLs; empty disables mirrors).
pub fn register_mirror_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register_i32(
        "cl_mirrorFallback",
        1,
        CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
    );
    let _ = reg.register(
        "cl_mirrorURLs",
        DEFAULT_MIRROR_URLS,
        CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
    );
}

/// Mirror fallback configuration (`cl_mirrorFallback`, `cl_mirrorURLs`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MirrorSettings {
    /// `cl_mirrorFallback != 0`.
    pub enabled: bool,
    /// Validated mirror base URLs, in priority order.
    pub urls: Vec<String>,
}

impl MirrorSettings {
    /// Reads the mirror cvars (unregistered cvars use their defaults).
    #[must_use]
    pub fn from_cvars(cvars: &CvarRegistry) -> Self {
        Self {
            enabled: cvars.get_i32("cl_mirrorFallback").unwrap_or(1) != 0,
            urls: parse_mirror_urls(
                cvars
                    .get_str("cl_mirrorURLs")
                    .unwrap_or(DEFAULT_MIRROR_URLS),
            ),
        }
    }

    /// Whether any mirror may be used.
    #[must_use]
    pub fn active(&self) -> bool {
        self.enabled && !self.urls.is_empty()
    }
}

/// Mirror indices loaded for one URL list: `(base URL, index)` in priority order. Set exactly
/// once by the loader thread (empty when no mirror could be reached).
type LoadedIndices = Arc<OnceLock<Vec<(String, MirrorIndex)>>>;

/// Longest a mirror transfer waits for the index loader before giving up.
const MIRROR_INDEX_WAIT: Duration = Duration::from_secs(90);

/// Background-loaded mirror indices for the configured URLs.
struct MirrorCatalog {
    urls: Vec<String>,
    indices: LoadedIndices,
    cancel: Arc<AtomicBool>,
}

impl Drop for MirrorCatalog {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Downloader for user-configured mirrors: no `Referer` (the game server address is not sent
/// to third parties); private mirrors only while playing on a private network.
fn mirror_downloader(server: Option<SocketAddr>) -> HttpDownloader {
    HttpDownloader::new(HttpDownloadConfig {
        allow_private_hosts: server.is_some_and(|addr| !is_public_ip(addr.ip())),
        ..HttpDownloadConfig::default()
    })
}

/// Starts fetching (or revalidating, via the `ETag` cache) every mirror index.
fn spawn_catalog(urls: Vec<String>, home: &Path, server: Option<SocketAddr>) -> MirrorCatalog {
    let indices: LoadedIndices = Arc::new(OnceLock::new());
    let cancel = Arc::new(AtomicBool::new(false));
    let thread_indices = Arc::clone(&indices);
    let thread_cancel = Arc::clone(&cancel);
    let thread_urls = urls.clone();
    let cache = mirror_cache_dir(home);
    let spawned = std::thread::Builder::new()
        .name("etgold-mirror-index".to_owned())
        .spawn(move || {
            let downloader = mirror_downloader(server);
            let mut loaded = Vec::new();
            for url in thread_urls {
                if thread_cancel.load(Ordering::Relaxed) {
                    break;
                }
                match downloader.fetch_mirror_index(&url, Some(&cache), &thread_cancel) {
                    Ok(fetched) => {
                        info!(
                            mirror = %url,
                            entries = fetched.index.len(),
                            source = ?fetched.source,
                            "mirror index ready"
                        );
                        loaded.push((url, fetched.index));
                    }
                    Err(err) => warn!(mirror = %url, %err, "mirror index unavailable"),
                }
            }
            let _ = thread_indices.set(loaded);
        });
    if let Err(err) = spawned {
        warn!(%err, "failed to start mirror index thread");
        let _ = indices.set(Vec::new());
    }
    MirrorCatalog {
        urls,
        indices,
        cancel,
    }
}

/// Mirror objects for `file`, best first: mirrors in configured order, then index order.
fn mirror_candidates(
    indices: &[(String, MirrorIndex)],
    file: &PendingDownload,
) -> Vec<(String, MirrorEntry)> {
    indices
        .iter()
        .flat_map(|(base, index)| {
            index
                .lookup(file.checksum, &file.remote)
                .into_iter()
                .map(move |entry| (base.clone(), entry.clone()))
        })
        .collect()
}

/// Everything the mirror worker thread needs for one file.
struct MirrorJob {
    indices: Option<LoadedIndices>,
    /// Official ET:Legacy release mirror `(base_url, version)` for `legacy/legacy_v<ver>.pk3`.
    official_etlegacy: Option<(String, String)>,
    file: PendingDownload,
    home: PathBuf,
    server: Option<SocketAddr>,
}

/// A mirror transfer for `file`, or `None` when mirrors are off and neither the official
/// ET:Legacy release mirror nor any configured community mirror can serve `file`.
fn mirror_job(
    mirrors: &MirrorSettings,
    catalog: Option<&MirrorCatalog>,
    official_etlegacy_base: Option<&str>,
    file: &PendingDownload,
    home: &Path,
    server: Option<SocketAddr>,
) -> Option<MirrorJob> {
    if !mirrors.enabled {
        return None;
    }
    let official_etlegacy = parse_official_etlegacy_pk3(&file.remote).map(|version| {
        let base = official_etlegacy_base
            .unwrap_or(ETLEGACY_OFFICIAL_BASE_URL)
            .to_owned();
        (base, version)
    });
    let indices = catalog.and_then(|catalog| {
        if let Some(loaded) = catalog.indices.get()
            && mirror_candidates(loaded, file).is_empty()
        {
            return None;
        }
        Some(Arc::clone(&catalog.indices))
    });
    if official_etlegacy.is_none() && indices.is_none() {
        return None;
    }
    Some(MirrorJob {
        indices,
        official_etlegacy,
        file: file.clone(),
        home: home.to_path_buf(),
        server,
    })
}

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
/// to `etmain` or the server's (already validated) `fs_game`. Returns `(dir, file)` with `dir`
/// spelled as mounted locally, used to place the downloaded archive inside
/// `<dir>/dlcache/<file>.pk3`.
fn safe_pak_name<'a>(name: &'a str, fs_game: &'a str) -> Option<(&'a str, &'a str)> {
    let mut parts = name.split('/');
    let (Some(dir), Some(file), None) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    // Community paks use `~`, `+`, `!`, parentheses... (`~` sorts after `zzz`).
    if !etgold_vfs::is_valid_download_segment(dir) || !etgold_vfs::is_valid_download_segment(file) {
        return None;
    }
    let dir = if dir.eq_ignore_ascii_case("etmain") {
        "etmain"
    } else if !fs_game.is_empty() && dir.eq_ignore_ascii_case(fs_game) {
        fs_game
    } else {
        return None;
    };
    Some((dir, file))
}

/// Paks fetched on one connection (kept across `DL_FLAG_DISCON` reconnects).
///
/// A batch is only mounted once every file in it has finished, so a gamestate the server
/// resends mid-batch (`wwwdl fail` / `chkfail` fallback to UDP) still sees the old mount: paks
/// verified in the running batch count as present until then.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DownloadHistory {
    /// Remote names of paks installed by a finished (remounted) batch.
    mounted: Vec<String>,
    /// `(remote name, checksum)` of paks verified and installed in the running batch.
    unmounted: Vec<(String, i32)>,
}

impl DownloadHistory {
    /// Whether nothing was fetched.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mounted.is_empty() && self.unmounted.is_empty()
    }

    /// Remote names of every fetched pak, in download order.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.mounted
            .iter()
            .map(String::as_str)
            .chain(self.unmounted.iter().map(|(name, _)| name.as_str()))
            .collect()
    }

    /// Whether a pak with `checksum` was verified in the running batch (on disk, not mounted).
    #[must_use]
    pub fn awaits_mount(&self, checksum: i32) -> bool {
        self.unmounted.iter().any(|&(_, sum)| sum == checksum)
    }

    /// Whether `remote` was installed by a batch that has since been remounted.
    #[must_use]
    pub fn was_mounted(&self, remote: &str) -> bool {
        self.mounted.iter().any(|name| name == remote)
    }

    fn record(&mut self, file: PendingDownload) {
        self.unmounted.push((file.remote, file.checksum));
    }

    /// The batch finished: the caller remounts the VFS with every installed pak.
    fn mark_mounted(&mut self) {
        self.mounted
            .extend(self.unmounted.drain(..).map(|(name, _)| name));
    }
}

/// `FS_ComparePaks(dlstring = qtrue)`: the paks to download, in server order.
///
/// `have` holds the checksums of mounted paks; `fs_game` is the server's mounted game folder
/// (downloads may only target `<mod>/dlcache/` for it or `etmain`, matching ET:Legacy 2.77+'s
/// download container isolation); `exists(local)` reports whether a file named
/// `<mod>/dlcache/<file>.pk3` already exists in `fs_homepath`, in which case the download goes to
/// `<mod>/dlcache/<file>.<checksum hex>.pk3` instead. `history` holds the paks fetched earlier on
/// this connection: one verified in the still-running batch counts as present (it is mounted with
/// the rest of the batch), while needing a pak again after its batch was mounted means the
/// server's checksum never matched, which is reported as an error instead of looping forever.
pub fn missing_downloads(
    referenced: &[(i32, String)],
    have: &HashSet<i32>,
    fs_game: &str,
    exists: impl Fn(&str) -> bool,
    history: &DownloadHistory,
) -> Result<Vec<PendingDownload>, String> {
    let mut out = Vec::new();
    for (checksum, name) in referenced {
        if is_id_pak(name) || have.contains(checksum) || history.awaits_mount(*checksum) {
            continue;
        }
        let Some((local_dir, local_file)) = safe_pak_name(name, fs_game) else {
            warn!(name = %name, "invalid download name");
            continue;
        };
        let remote = format!("{name}.pk3");
        if history.was_mounted(&remote) {
            return Err(format!(
                "Downloaded {remote}, but it does not match the server's checksum."
            ));
        }
        let local_base = format!("{local_dir}/{DLCACHE_DIR}/{local_file}");
        let local = format!("{local_base}.pk3");
        let local = if exists(&local) {
            format!("{local_base}.{:08x}.pk3", *checksum as u32)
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

/// Why an HTTP or mirror transfer failed: `checksum` selects `wwwdl chkfail` over `wwwdl fail`.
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
    /// Community or official ET:Legacy mirror transfer on a worker thread.
    ///
    /// When `after_http_failure` is `Some(was_checksum)`, the server is still waiting for
    /// `wwwdl done` / `wwwdl fail` / `wwwdl chkfail` after an earlier `wwwdl ack`; otherwise
    /// `stopdl` was already sent (or `DL_FLAG_DISCON` dropped us).
    Mirror {
        transfer: HttpTransfer,
        after_http_failure: Option<bool>,
    },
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
    downloaded: DownloadHistory,
    home: PathBuf,
    /// Game server address of the current batch.
    server: Option<SocketAddr>,
    /// Set right before an automatic `DL_FLAG_DISCON` reconnect: the next [`Self::reset`] keeps
    /// the download history so a still-mismatching pak is reported instead of looping.
    reconnect_pending: bool,
    rate: RateEstimator,
    /// `cl_mirrorFallback` / `cl_mirrorURLs` (kept across connections).
    mirrors: MirrorSettings,
    /// Optional override for the official ET:Legacy website base URL (used in tests; `None`
    /// defaults to [`ETLEGACY_OFFICIAL_BASE_URL`]).
    official_etlegacy_base: Option<String>,
    /// Mirror indices for `mirrors.urls` (per connection; kept across `DL_FLAG_DISCON`).
    catalog: Option<MirrorCatalog>,
    /// Remote names whose server HTTP download failed on this connection.
    http_failed: HashSet<String>,
    /// Remote names whose mirror download failed on this connection (go to UDP next).
    mirror_failed: HashSet<String>,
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

    /// Paks fetched on this connection (pending mount / checksum loop guard).
    #[must_use]
    pub fn downloaded(&self) -> &DownloadHistory {
        &self.downloaded
    }

    /// Forget everything (new connection). After [`Self::prepare_reconnect`] the download
    /// history, server address, mirror indices and fallback history survive this one reset.
    /// Mirror settings are configuration and always survive.
    pub fn reset(&mut self) {
        self.cancel();
        let reconnect = std::mem::take(&mut self.reconnect_pending);
        let old = std::mem::take(self);
        self.mirrors = old.mirrors;
        self.official_etlegacy_base = old.official_etlegacy_base;
        if reconnect {
            self.downloaded = old.downloaded;
            self.server = old.server;
            self.catalog = old.catalog;
            self.http_failed = old.http_failed;
            self.mirror_failed = old.mirror_failed;
        }
    }

    /// Overrides the base URL used to resolve official ET:Legacy `legacy_v*.pk3` archives
    /// (primarily for local-mirror integration tests; defaults to [`ETLEGACY_OFFICIAL_BASE_URL`]).
    pub fn set_official_etlegacy_base(&mut self, base: Option<String>) {
        self.official_etlegacy_base = base;
    }

    /// Applies `cl_mirrorFallback` / `cl_mirrorURLs` (call before [`Self::start`]). A changed
    /// URL list reloads the indices on the next batch.
    pub fn set_mirror_settings(&mut self, settings: MirrorSettings) {
        if !settings.active()
            || self
                .catalog
                .as_ref()
                .is_some_and(|catalog| catalog.urls != settings.urls)
        {
            self.catalog = None;
        }
        self.mirrors = settings;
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
        if self.mirrors.active() && !self.queue.is_empty() && self.catalog.is_none() {
            self.catalog = Some(spawn_catalog(
                self.mirrors.urls.clone(),
                &self.home,
                self.server,
            ));
        }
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
                self.complete_batch();
                Vec::new()
            }
        }
    }

    fn finish_current(&mut self) -> Vec<String> {
        if let Some(cur) = self.current.take() {
            self.downloaded.record(cur.file);
        }
        self.next()
    }

    /// Every queued file finished; the caller remounts the VFS (`Com_DownloadsComplete`).
    fn complete_batch(&mut self) {
        self.complete = true;
        self.downloaded.mark_mounted();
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
                if self.http_failed.contains(&cur.file.remote) {
                    // Already failed on this connection: go on to mirror / UDP, no retry loop.
                    step.commands.push("wwwdl fail".to_owned());
                    cur.transfer = Transfer::HttpFailed;
                    return step;
                }
                let Some(base) = www_base_url(&url, &cur.file.remote) else {
                    // Fall back to UDP (`wwwdl fail`).
                    warn!(url = %url, "rejecting download redirect URL");
                    self.http_failed.insert(cur.file.remote.clone());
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
                    // The server only offers (capped) UDP: prefer the official ET:Legacy mirror or
                    // a community mirror that lists the pak.
                    if !self.mirror_failed.contains(&cur.file.remote)
                        && let Some(job) = mirror_job(
                            &self.mirrors,
                            self.catalog.as_ref(),
                            self.official_etlegacy_base.as_deref(),
                            &cur.file,
                            &self.home,
                            self.server,
                        )
                    {
                        info!(file = %cur.file.remote, "server sends UDP; trying mirror");
                        step.commands.push("stopdl".to_owned());
                        cur.transfer = Transfer::Mirror {
                            transfer: spawn_mirror(job),
                            after_http_failure: None,
                        };
                        cur.received = 0;
                        cur.total = None;
                        return step;
                    }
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
                // Block numbers are 16-bit on the wire; `SV_NextDownload_f` compares the ack
                // with its full `int` counter.
                let expected = session.expected_block();
                if block.block != expected as u16 {
                    return step; // "Expected block %d, got %d"
                }
                match session.receive_block(expected, &block.data) {
                    Ok(UdpBlockStatus::InProgress { bytes_received, .. }) => {
                        cur.received = bytes_received;
                        step.commands.push(format!("nextdl {expected}"));
                    }
                    Ok(UdpBlockStatus::Completed { path, .. }) => {
                        info!(path = %path.display(), "download complete");
                        step.commands.push(format!("nextdl {expected}"));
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

    /// Advances an HTTP or mirror transfer (`Com_WebDownloadLoop`).
    pub fn poll_http(&mut self) -> DownloadStep {
        let mut step = DownloadStep::default();
        let Some(cur) = self.current.as_mut() else {
            return step;
        };
        let (http, mirror, after_http_failure) = match &cur.transfer {
            Transfer::Http(http) => (http, false, None),
            Transfer::Mirror {
                transfer,
                after_http_failure,
            } => (transfer, true, *after_http_failure),
            _ => return step,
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
                    self.downloaded.record(cur.file);
                }
                self.queue.clear();
                self.complete_batch();
            }
            Some(Ok(())) if mirror && after_http_failure.is_some() => {
                // Recovered a failed server FastDL download via the official mirror while the
                // server is still waiting for `wwwdl done`.
                step.commands.push("wwwdl done".to_owned());
                step.commands.extend(self.finish_current());
            }
            Some(Ok(())) if mirror => {
                // The server stopped its UDP transfer (`stopdl`); just ask for the next file.
                step.commands.extend(self.finish_current());
            }
            Some(Ok(())) => {
                step.commands.push("wwwdl done".to_owned());
                step.commands.extend(self.finish_current());
            }
            Some(Err(failure)) if mirror => {
                self.mirror_failed.insert(cur.file.remote.clone());
                if let Some(was_checksum) = after_http_failure {
                    warn!(error = %failure.message, "mirror recovery failed; falling back to UDP");
                    step.commands.push(
                        if was_checksum {
                            "wwwdl chkfail"
                        } else {
                            "wwwdl fail"
                        }
                        .to_owned(),
                    );
                    cur.transfer = Transfer::HttpFailed;
                    cur.received = 0;
                    cur.total = None;
                } else if self.reconnect_after {
                    step.error = Some(failure.message);
                } else {
                    warn!(error = %failure.message, "mirror download failed; using server UDP");
                    step.commands.push(format!("download {}", cur.file.remote));
                    cur.transfer = Transfer::Requested;
                    cur.received = 0;
                    cur.total = None;
                }
            }
            Some(Err(failure)) if self.reconnect_after => {
                // Disconnected download: the server cannot fall back to UDP, but a mirror can
                // still provide the file before the reconnect.
                self.http_failed.insert(cur.file.remote.clone());
                match mirror_job(
                    &self.mirrors,
                    self.catalog.as_ref(),
                    self.official_etlegacy_base.as_deref(),
                    &cur.file,
                    &self.home,
                    self.server,
                ) {
                    Some(job) if !self.mirror_failed.contains(&cur.file.remote) => {
                        warn!(error = %failure.message, "HTTP download failed; trying a mirror");
                        cur.transfer = Transfer::Mirror {
                            transfer: spawn_mirror(job),
                            after_http_failure: None,
                        };
                        cur.received = 0;
                        cur.total = None;
                    }
                    _ => step.error = Some(failure.message),
                }
            }
            Some(Err(failure)) => {
                self.http_failed.insert(cur.file.remote.clone());
                // For official ET:Legacy release paks (`legacy/legacy_v*.pk3`), recover from a
                // broken or mismatched server FastDL immediately via the official ET:Legacy mirror
                // before telling the server to fall back to slow UDP (or drop us on chkfail).
                if parse_official_etlegacy_pk3(&cur.file.remote).is_some()
                    && !self.mirror_failed.contains(&cur.file.remote)
                    && let Some(job) = mirror_job(
                        &self.mirrors,
                        self.catalog.as_ref(),
                        self.official_etlegacy_base.as_deref(),
                        &cur.file,
                        &self.home,
                        self.server,
                    )
                {
                    warn!(
                        error = %failure.message,
                        file = %cur.file.remote,
                        "server HTTP download failed; recovering via official ET:Legacy mirror"
                    );
                    cur.transfer = Transfer::Mirror {
                        transfer: spawn_mirror(job),
                        after_http_failure: Some(failure.checksum),
                    };
                    cur.received = 0;
                    cur.total = None;
                    return step;
                }
                // `Com_WebDownloadComplete`: tell the server so it falls back to UDP (a mirror
                // is tried when its UDP transfer starts).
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
            && let Transfer::Http(http) | Transfer::Mirror { transfer: http, .. } = &cur.transfer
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

    /// `"HTTP"`, `"MIRROR"` or `"UDP"` for the modal.
    #[must_use]
    pub fn transport_label(&self) -> &'static str {
        match self.current.as_ref().map(|c| &c.transfer) {
            Some(Transfer::Http(_)) => "HTTP",
            Some(Transfer::Mirror { .. }) => "MIRROR",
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

fn spawn_mirror(job: MirrorJob) -> HttpTransfer {
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = channel();
    let thread_cancel = Arc::clone(&cancel);
    let spawned = std::thread::Builder::new()
        .name("etgold-mirror-download".to_owned())
        .spawn(move || {
            let progress_tx = tx.clone();
            let result = run_mirror_job(&job, &thread_cancel, |p| {
                let _ = progress_tx.send(HttpUpdate::Progress(p.bytes_received, p.total_bytes));
            });
            let _ = tx.send(HttpUpdate::Done(result));
        });
    if let Err(err) = spawned {
        warn!(%err, "failed to start mirror download thread");
    }
    HttpTransfer {
        cancel,
        rx: Mutex::new(rx),
    }
}

/// Tries the official ET:Legacy release mirror (for `legacy/legacy_v<ver>.pk3`), then waits for
/// community mirror indices and tries every listed object until one verifies.
fn run_mirror_job(
    job: &MirrorJob,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&DownloadProgress),
) -> Result<(), HttpFailure> {
    let remote = &job.file.remote;
    let fail = |message: String| HttpFailure {
        checksum: false,
        message,
    };
    let downloader = mirror_downloader(job.server);
    let mut last = String::new();

    if let Some((base, version)) = &job.official_etlegacy {
        match downloader.download_official_etlegacy_pk3(
            base,
            version,
            &job.file.local,
            job.file.checksum,
            &job.home,
            cancel,
            &mut on_progress,
        ) {
            Ok(path) => {
                info!(
                    mirror = %base,
                    version = %version,
                    path = %path.display(),
                    "official ET:Legacy mirror download complete"
                );
                return Ok(());
            }
            Err(VfsError::DownloadCancelled) => {
                return Err(fail(failure_message(remote, &VfsError::DownloadCancelled)));
            }
            Err(err) => {
                warn!(
                    mirror = %base,
                    version = %version,
                    %err,
                    "official ET:Legacy mirror download failed"
                );
                last = failure_message(remote, &err);
            }
        }
    }

    let Some(loaded_indices) = job.indices.as_ref() else {
        return Err(fail(if last.is_empty() {
            format!("{remote} is not on any configured mirror")
        } else {
            last
        }));
    };

    let deadline = Instant::now() + MIRROR_INDEX_WAIT;
    let indices = loop {
        if let Some(indices) = loaded_indices.get() {
            break indices;
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(fail(failure_message(remote, &VfsError::DownloadCancelled)));
        }
        if Instant::now() >= deadline {
            return Err(fail(format!(
                "Mirror indices for {remote} did not load in time"
            )));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let candidates = mirror_candidates(indices, &job.file);
    if candidates.is_empty() {
        return Err(fail(if last.is_empty() {
            format!("{remote} is not on any configured mirror")
        } else {
            last
        }));
    }
    for (base, entry) in &candidates {
        match downloader.download_mirror_pk3(
            base,
            entry,
            &job.file.local,
            job.file.checksum,
            &job.home,
            cancel,
            &mut on_progress,
        ) {
            Ok(path) => {
                info!(mirror = %base, path = %path.display(), "mirror download complete");
                return Ok(());
            }
            Err(VfsError::DownloadCancelled) => {
                return Err(fail(failure_message(remote, &VfsError::DownloadCancelled)));
            }
            Err(err) => {
                warn!(mirror = %base, %err, "mirror download failed");
                last = failure_message(remote, &err);
            }
        }
    }
    Err(fail(last))
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::path::Path;

    use etgold_net::DownloadBlock;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    use super::*;

    const NO_HISTORY: &DownloadHistory = &DownloadHistory {
        mounted: Vec::new(),
        unmounted: Vec::new(),
    };

    fn refs() -> Vec<(i32, String)> {
        let info = InfoString::parse(
            r"\sv_referencedPaks\111 222 -333 \sv_referencedPakNames\etmain/pak0 etmain/goldrush_te legacy/legacy_v2.83",
        );
        referenced_paks(&info)
    }

    /// Isolated temporary `fs_homepath` for one test.
    fn temp_home(label: &str) -> PathBuf {
        let home =
            std::env::temp_dir().join(format!("etgold-dl-test-{label}-{}", std::process::id()));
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
        let missing = missing_downloads(&refs(), &have, "legacy", |_| false, NO_HISTORY).unwrap();
        assert_eq!(
            missing,
            vec![PendingDownload {
                remote: "legacy/legacy_v2.83.pk3".to_owned(),
                local: "legacy/dlcache/legacy_v2.83.pk3".to_owned(),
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
        for stock in [
            "etmain/pak0",
            "etmain/PAK2",
            "etmain/mp_bin",
            "ETMAIN/MP_BIN",
        ] {
            assert!(is_id_pak(stock), "{stock} must never be downloaded");
        }
        for custom in [
            "etmain/pak3",
            "etmain/pak10",
            "legacy/pak0",
            "etmain/mp_bin2",
        ] {
            assert!(!is_id_pak(custom), "{custom} is a normal pak");
        }
        let refs = vec![
            (1, "etmain/mp_bin".to_owned()),
            (2, "etmain/pak3".to_owned()),
        ];
        let missing =
            missing_downloads(&refs, &HashSet::new(), "etmain", |_| false, NO_HISTORY).unwrap();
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
        let missing =
            missing_downloads(&refs, &HashSet::new(), "legacy", |_| false, NO_HISTORY).unwrap();
        let locals: Vec<&str> = missing.iter().map(|m| m.local.as_str()).collect();
        assert_eq!(
            locals,
            [
                "etmain/dlcache/map_a.pk3",
                "legacy/dlcache/mod_b.pk3",
                "legacy/dlcache/mod_c.pk3"
            ]
        );
        // The server-side name is requested verbatim.
        assert_eq!(missing[2].remote, "LEGACY/mod_c.pk3");
        // Without a mod only `etmain` is writable.
        let missing =
            missing_downloads(&refs, &HashSet::new(), "etmain", |_| false, NO_HISTORY).unwrap();
        assert_eq!(missing.len(), 1);
    }

    #[test]
    fn community_pak_names_are_downloaded_and_traversal_is_not() {
        let refs = vec![
            (1, "etmain/~server_pack".to_owned()),
            (2, "etmain/map+(v2)".to_owned()),
            (3, "legacy/!first@#$%^=,".to_owned()),
            (4, "etmain/../evil".to_owned()),
            (5, "etmain/a:b".to_owned()),
            (6, "etmain/a|b".to_owned()),
            (7, "etmain/sub/deep".to_owned()),
            (8, "etmain/.hidden".to_owned()),
        ];
        let missing =
            missing_downloads(&refs, &HashSet::new(), "legacy", |_| false, NO_HISTORY).unwrap();
        let remotes: Vec<&str> = missing.iter().map(|m| m.remote.as_str()).collect();
        assert_eq!(
            remotes,
            [
                "etmain/~server_pack.pk3",
                "etmain/map+(v2).pk3",
                "legacy/!first@#$%^=,.pk3"
            ]
        );
        for file in &missing {
            etgold_vfs::sanitize_local_download_path(&file.local)
                .expect("local name is installable");
        }
    }

    #[test]
    fn udp_download_past_32768_blocks_stays_in_sequence() {
        let home = temp_home("udp-many-blocks");
        // Stored entry of incompressible-looking bytes: one byte per block > 32,768 blocks.
        let data: Vec<u8> = (0..33_000u32).map(|i| (i * 7 + i / 251) as u8).collect();
        let payload = pk3_bytes(&[("maps/big.bsp", &data)]);
        let checksum = pk3_checksum(&payload, &home);
        let mut driver = DownloadDriver::default();
        driver.start(
            vec![PendingDownload {
                remote: "etmain/~big.pk3".to_owned(),
                local: "etmain/~big.pk3".to_owned(),
                checksum,
            }],
            home.clone(),
            None,
        );
        let total = i32::try_from(payload.len()).unwrap();
        for (i, byte) in payload.iter().enumerate() {
            let n = u32::try_from(i).unwrap();
            let size = (n == 0).then_some(total);
            let step = driver.on_message(block(n as u16, size, std::slice::from_ref(byte)));
            assert_eq!(step.commands, vec![format!("nextdl {n}")], "block {n}");
        }
        let eof = u32::try_from(payload.len()).unwrap();
        assert!(eof > 32_768);
        let step = driver.on_message(block(eof as u16, None, &[]));
        assert_eq!(step.commands, vec![format!("nextdl {eof}")]);
        assert!(step.error.is_none());
        assert!(driver.complete);
        assert_eq!(
            std::fs::read(home.join("etmain/~big.pk3")).unwrap(),
            payload
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn existing_file_with_other_checksum_downloads_to_checksum_name() {
        let missing = missing_downloads(
            &refs(),
            &HashSet::new(),
            "legacy",
            |p| p.contains("goldrush"),
            NO_HISTORY,
        )
        .unwrap();
        assert_eq!(missing[0].local, "etmain/dlcache/goldrush_te.000000de.pk3");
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
            &DownloadHistory {
                mounted: vec!["etmain/goldrush_te.pk3".to_owned()],
                unmounted: Vec::new(),
            },
        )
        .unwrap_err();
        assert!(err.contains("checksum"));
        let evil = vec![
            (5, "../etc/passwd".to_owned()),
            (6, "etmain/a/b".to_owned()),
            (7, "../etmain".to_owned()),
        ];
        assert!(
            missing_downloads(&evil, &HashSet::new(), "etmain", |_| false, NO_HISTORY)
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
        assert_eq!(driver.downloaded().names(), ["etmain/test_dl.pk3"]);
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
        assert_eq!(driver.downloaded().names(), ["etmain/one.pk3"]);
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
        assert_eq!(driver.downloaded().names(), ["etmain/one.pk3"]);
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
    fn udp_fallback_for_a_later_file_keeps_earlier_verified_downloads() {
        let home = temp_home("fallback-batch");
        let two = pk3_bytes(&[("maps/two.bsp", b"two-data")]);
        let two_sum = pk3_checksum(&two, &home);
        let one_sum = 77;
        let pending = |name: &str, checksum: i32| PendingDownload {
            remote: name.to_owned(),
            local: name.to_owned(),
            checksum,
        };
        let mut driver = DownloadDriver::default();
        driver.start(
            vec![
                pending("etmain/one.pk3", one_sum),
                pending("etmain/two.pk3", two_sum),
            ],
            home.clone(),
            None,
        );
        // one.pk3 arrives (verified) over HTTP; two.pk3 is missing from the FastDL host.
        fake_http(&mut driver, Ok(()));
        let step = driver.poll_http();
        assert_eq!(
            step.commands,
            vec![
                "wwwdl done".to_owned(),
                "download etmain/two.pk3".to_owned(),
            ]
        );
        fake_http(&mut driver, Err(failure("404")));
        let step = driver.poll_http();
        assert_eq!(step.commands, vec!["wwwdl fail".to_owned()]);
        assert!(step.error.is_none());
        assert!(!driver.complete);

        // `SV_WWWDownload_f` resends the gamestate; the VFS is not remounted mid-batch, so
        // one.pk3 is on disk but not mounted. It must not read as a checksum mismatch.
        let refs = vec![
            (one_sum, "etmain/one".to_owned()),
            (two_sum, "etmain/two".to_owned()),
        ];
        let files = missing_downloads(
            &refs,
            &HashSet::new(),
            "etmain",
            |rel| rel == "etmain/dlcache/one.pk3",
            driver.downloaded(),
        )
        .unwrap();
        assert_eq!(
            files,
            vec![PendingDownload {
                remote: "etmain/two.pk3".to_owned(),
                local: "etmain/dlcache/two.pk3".to_owned(),
                checksum: two_sum,
            }]
        );

        // `Com_NextDownload` again: the server falls back to UDP for two.pk3.
        assert_eq!(
            driver.start(files, home.clone(), None),
            vec!["download etmain/two.pk3".to_owned()]
        );
        let total = i32::try_from(two.len()).unwrap();
        let step = driver.on_message(block(0, Some(total), &two));
        assert_eq!(step.commands, vec!["nextdl 0".to_owned()]);
        let step = driver.on_message(block(1, None, &[]));
        assert!(step.error.is_none());
        assert!(driver.complete);
        assert_eq!(
            driver.downloaded().names(),
            ["etmain/one.pk3", "etmain/two.pk3"]
        );
        assert_eq!(
            std::fs::read(home.join("etmain/dlcache/two.pk3")).unwrap(),
            two
        );

        // Once the batch is mounted, still needing one.pk3 is a real checksum mismatch.
        let err = missing_downloads(
            &refs,
            &HashSet::new(),
            "etmain",
            |_| true,
            driver.downloaded(),
        )
        .unwrap_err();
        assert!(err.contains("etmain/one.pk3"));
        let _ = std::fs::remove_dir_all(&home);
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

    // ---- community mirror fallback (#221) ----

    /// Mirror URL that the SSRF filter refuses without any network I/O (no private server).
    const OFFLINE_MIRROR: &str = "http://127.0.0.1:9/pk3";

    fn mirror_entry(checksum: i32, name: &str) -> MirrorEntry {
        MirrorEntry {
            checksum,
            sha256: "a".repeat(64),
            size: 10,
            canonical_name: name.to_owned(),
            encoding: etgold_vfs::MirrorEncoding::Identity,
            transfer_size: None,
        }
    }

    /// Installs an already-loaded mirror catalog.
    fn with_mirror(driver: &mut DownloadDriver, index: MirrorIndex) {
        let urls = vec![OFFLINE_MIRROR.to_owned()];
        let indices: LoadedIndices = Arc::new(OnceLock::new());
        indices.set(vec![(urls[0].clone(), index)]).unwrap();
        driver.set_mirror_settings(MirrorSettings {
            enabled: true,
            urls: urls.clone(),
        });
        driver.catalog = Some(MirrorCatalog {
            urls,
            indices,
            cancel: Arc::new(AtomicBool::new(false)),
        });
    }

    /// Feeds a mirror worker result straight into the driver.
    fn fake_mirror(driver: &mut DownloadDriver, result: Result<(), HttpFailure>) {
        let (tx, rx) = channel();
        tx.send(HttpUpdate::Done(result)).unwrap();
        if let Some(cur) = driver.current.as_mut() {
            cur.transfer = Transfer::Mirror {
                transfer: HttpTransfer {
                    cancel: Arc::new(AtomicBool::new(false)),
                    rx: Mutex::new(rx),
                },
                after_http_failure: None,
            };
        }
    }

    fn failure(message: &str) -> HttpFailure {
        HttpFailure {
            checksum: false,
            message: message.to_owned(),
        }
    }

    #[test]
    fn mirror_cvars_default_to_the_community_mirror_and_can_be_cleared() {
        let mut reg = CvarRegistry::new();
        register_mirror_cvars(&mut reg);
        let settings = MirrorSettings::from_cvars(&reg);
        assert!(settings.active());
        assert_eq!(settings.urls, parse_mirror_urls(DEFAULT_MIRROR_URLS));
        reg.set("cl_mirrorURLs", "https://a.example/m, https://b.example/m/")
            .unwrap();
        assert_eq!(
            MirrorSettings::from_cvars(&reg).urls,
            ["https://a.example/m", "https://b.example/m"]
        );
        reg.set("cl_mirrorURLs", "").unwrap();
        assert!(!MirrorSettings::from_cvars(&reg).active());
        reg.set("cl_mirrorURLs", "https://a.example/m").unwrap();
        reg.set("cl_mirrorFallback", "0").unwrap();
        assert!(!MirrorSettings::from_cvars(&reg).active());
    }

    #[test]
    fn fallback_order_is_server_http_then_mirror_then_server_udp() {
        let home = temp_home("mirror-order");
        let mut driver = DownloadDriver::default();
        with_mirror(
            &mut driver,
            MirrorIndex::from_entries([mirror_entry(0, "etmain/one.pk3")]),
        );
        driver.start(two_files(), home.clone(), None);

        // 1. Server FastDL is always tried first.
        let redirect = DownloadMessage::WwwRedirect {
            url: "http://192.0.2.1/et/etmain/one.pk3".to_owned(),
            size: 10,
            flags: 0,
        };
        let step = driver.on_message(redirect.clone());
        assert_eq!(step.commands, vec!["wwwdl ack".to_owned()]);
        assert_eq!(driver.transport_label(), "HTTP");
        fake_http(&mut driver, Err(failure("503")));
        let step = driver.poll_http();
        assert_eq!(step.commands, vec!["wwwdl fail".to_owned()]);

        // 2. The server falls back to UDP: stop it and use the mirror instead.
        let step = driver.on_message(block(0, Some(10), b"0123456789"));
        assert_eq!(step.commands, vec!["stopdl".to_owned()]);
        assert!(step.error.is_none());
        assert_eq!(driver.transport_label(), "MIRROR");
        // Stray UDP blocks are ignored while the mirror runs.
        assert!(driver.on_message(block(1, None, b"x")).commands.is_empty());

        // 3. Mirror failure: re-request the file from the server over UDP.
        fake_mirror(&mut driver, Err(failure("sha mismatch")));
        let step = driver.poll_http();
        assert_eq!(step.commands, vec!["download etmain/one.pk3".to_owned()]);
        assert!(step.error.is_none());
        assert_eq!(driver.transport_label(), "UDP");
        // A repeated redirect does not loop through the broken FastDL host again.
        let step = driver.on_message(redirect);
        assert_eq!(
            step.commands,
            vec!["wwwdl ack".to_owned(), "wwwdl fail".to_owned()]
        );
        let step = driver.on_message(block(0, Some(10), b"0123456789"));
        assert_eq!(step.commands, vec!["nextdl 0".to_owned()]);
        assert_eq!(driver.transport_label(), "UDP");
        driver.cancel();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn mirror_miss_or_disabled_mirrors_go_straight_to_udp() {
        let home = temp_home("mirror-miss");
        for mirrored in [false, true] {
            let mut driver = DownloadDriver::default();
            if mirrored {
                // Loaded index without this pak: no `stopdl`, no HTTP request.
                with_mirror(
                    &mut driver,
                    MirrorIndex::from_entries([mirror_entry(99, "etmain/one.pk3")]),
                );
            }
            driver.start(two_files(), home.clone(), None);
            let step = driver.on_message(block(0, Some(10), b"0123456789"));
            assert_eq!(step.commands, vec!["nextdl 0".to_owned()], "{mirrored}");
            assert_eq!(driver.transport_label(), "UDP");
            driver.cancel();
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn mirror_success_continues_the_batch_without_wwwdl_done() {
        let mut driver = DownloadDriver::default();
        with_mirror(
            &mut driver,
            MirrorIndex::from_entries([mirror_entry(0, "etmain/one.pk3")]),
        );
        driver.start(two_files(), temp_home("mirror-ok"), None);
        let step = driver.on_message(block(0, None, b"x"));
        assert_eq!(step.commands, vec!["stopdl".to_owned()]);
        fake_mirror(&mut driver, Ok(()));
        let step = driver.poll_http();
        assert_eq!(step.commands, vec!["download etmain/two.pk3".to_owned()]);
        assert_eq!(driver.downloaded().names(), ["etmain/one.pk3"]);
        assert_eq!(driver.file_number(), 2);
        driver.cancel();
    }

    #[test]
    fn disconnected_http_failure_is_rescued_by_a_mirror() {
        let mut driver = DownloadDriver::default();
        with_mirror(
            &mut driver,
            MirrorIndex::from_entries([mirror_entry(0, "etmain/one.pk3")]),
        );
        driver.start(two_files(), temp_home("mirror-discon"), None);
        driver.reconnect_after = true;
        fake_http(&mut driver, Err(failure("timeout")));
        let step = driver.poll_http();
        assert!(step.error.is_none());
        assert!(step.commands.is_empty());
        assert_eq!(driver.transport_label(), "MIRROR");
        fake_mirror(&mut driver, Ok(()));
        let step = driver.poll_http();
        assert!(step.commands.is_empty());
        assert!(driver.complete);
        assert_eq!(driver.downloaded().names(), ["etmain/one.pk3"]);

        // Without a mirror copy the disconnected failure still drops the connection.
        let mut driver = DownloadDriver::default();
        driver.start(two_files(), temp_home("mirror-discon2"), None);
        driver.reconnect_after = true;
        fake_http(&mut driver, Err(failure("timeout")));
        assert!(driver.poll_http().error.is_some());
    }

    #[test]
    fn reset_keeps_mirror_settings_and_cancel_stops_mirror_transfers() {
        let mut driver = DownloadDriver::default();
        with_mirror(
            &mut driver,
            MirrorIndex::from_entries([mirror_entry(0, "etmain/one.pk3")]),
        );
        driver.start(two_files(), temp_home("mirror-cancel"), None);
        driver.on_message(block(0, None, b"x"));
        let cancel = match &driver.current.as_ref().unwrap().transfer {
            Transfer::Mirror { transfer: http, .. } => Arc::clone(&http.cancel),
            _ => panic!("expected a mirror transfer"),
        };
        driver.reset();
        assert!(cancel.load(Ordering::Relaxed));
        assert!(!driver.is_active());
        assert!(driver.mirrors.active());
        assert!(driver.catalog.is_none(), "indices reload per connection");
    }

    /// Minimal loopback HTTP server answering `count` requests from `files` (404 otherwise).
    fn serve_files(
        files: Vec<(String, Vec<u8>)>,
        count: usize,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::Read;
        const NOT_FOUND: &[u8] =
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let mut paths = Vec::new();
            for _ in 0..count {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = request
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let body = files.iter().find(|(p, _)| *p == path).map(|(_, b)| b);
                let mut response = match body {
                    Some(body) => format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .into_bytes(),
                    None => NOT_FOUND.to_vec(),
                };
                if let Some(body) = body {
                    response.extend_from_slice(body);
                }
                let _ = stream.write_all(&response);
                paths.push(path);
            }
            paths
        });
        (format!("127.0.0.1:{}", addr.port()), handle)
    }

    #[test]
    fn udp_only_server_pak_is_fetched_and_verified_from_a_loopback_mirror() {
        fetch_from_loopback_mirror("mirror-e2e", etgold_vfs::MirrorEncoding::Identity);
    }

    #[test]
    fn compressed_mirror_objects_are_unpacked_before_install() {
        use etgold_vfs::MirrorEncoding;
        fetch_from_loopback_mirror("mirror-e2e-gz", MirrorEncoding::Gzip);
        fetch_from_loopback_mirror("mirror-e2e-zst", MirrorEncoding::Zstd);
        fetch_from_loopback_mirror("mirror-e2e-zip", MirrorEncoding::Zip);
    }

    /// Packs one pak as an `encoding` mirror object, serves it from a loopback mirror and
    /// checks that the UDP-only server's pak is installed byte-identical to the original.
    fn fetch_from_loopback_mirror(label: &str, encoding: etgold_vfs::MirrorEncoding) {
        let home = temp_home(label);
        let payload = pk3_bytes(&[("maps/mirrored.bsp", b"mirrored-bsp")]);
        let checksum = pk3_checksum(&payload, &home);
        let source = home.join("src/mirrored.pk3");
        let packed = home.join("src/object");
        std::fs::create_dir_all(home.join("src")).unwrap();
        std::fs::write(&source, &payload).unwrap();
        let transfer =
            etgold_vfs::encode_object(&source, &encoding, "mirrored.pk3", &packed).unwrap();
        let object = std::fs::read(&packed).unwrap();
        let compressed = encoding != etgold_vfs::MirrorEncoding::Identity;
        let entry = MirrorEntry {
            checksum,
            sha256: etgold_vfs::sha256_hex(&payload),
            size: payload.len() as u64,
            canonical_name: "etmain/mirrored.pk3".to_owned(),
            encoding,
            transfer_size: compressed.then_some(transfer),
        };
        let index = MirrorIndex::from_entries([entry.clone()]);
        let (host, server) = serve_files(
            vec![
                ("/m/index.tsv.gz".to_owned(), index.to_tsv_gz().unwrap()),
                (format!("/m/{}", entry.object_name()), object),
            ],
            2,
        );
        let mut driver = DownloadDriver::default();
        driver.set_mirror_settings(MirrorSettings {
            enabled: true,
            urls: vec![format!("http://{host}/m")],
        });
        // LAN game server: private mirrors are reachable.
        let lan: SocketAddr = "127.0.0.1:27960".parse().unwrap();
        let files = vec![
            PendingDownload {
                remote: "etmain/mirrored.pk3".to_owned(),
                local: "etmain/mirrored.pk3".to_owned(),
                checksum,
            },
            PendingDownload {
                remote: "etmain/after.pk3".to_owned(),
                local: "etmain/after.pk3".to_owned(),
                checksum: 1,
            },
        ];
        driver.start(files, home.clone(), Some(lan));
        let step = driver.on_message(block(0, Some(4), b"slow"));
        assert_eq!(step.commands, vec!["stopdl".to_owned()]);

        let deadline = Instant::now() + Duration::from_secs(20);
        let step = loop {
            let step = driver.poll_http();
            if !step.commands.is_empty() || step.error.is_some() {
                break step;
            }
            assert!(Instant::now() < deadline, "mirror download timed out");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(step.error.is_none(), "{:?}", step.error);
        assert_eq!(step.commands, vec!["download etmain/after.pk3".to_owned()]);
        assert_eq!(
            std::fs::read(home.join("etmain/mirrored.pk3")).unwrap(),
            payload
        );
        let paths = server.join().unwrap();
        assert_eq!(paths[1], format!("/m/{}", entry.object_name()));
        driver.cancel();
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Builds a ZIP wrapper mimicking `etlegacy-mod-v<ver>.zip` containing `legacy_v<ver>.pk3`.
    fn etlegacy_mod_zip(version: &str, pk3_payload: &[u8]) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut zip = ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            zip.start_file(format!("legacy_v{version}.pk3"), opts)
                .unwrap();
            zip.write_all(pk3_payload).unwrap();
            zip.start_file("qagame.mp.x86_64.so", opts).unwrap();
            zip.write_all(b"dummy-so").unwrap();
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn official_etlegacy_pk3_downloads_from_official_mirror_instead_of_udp() {
        let home = temp_home("official-etlegacy-udp");
        let payload = pk3_bytes(&[("scripts/legacy.shader", b"official-legacy-2840")]);
        let checksum = pk3_checksum(&payload, &home);
        let mod_zip = etlegacy_mod_zip("2.84.0", &payload);
        let zip_sha = etgold_vfs::sha256_hex(&mod_zip);
        let list_html = br#"<a href="/download/release/2840"><span class="dl-release-version">2.84.0</span></a>"#.to_vec();
        let release_html = format!(
            r#"<a data-href="/download/file/727" title="etlegacy-mod-v2.84.0.zip">Download</a>
               <dl><dt>Archive</dt><dd>etlegacy-mod-v2.84.0.zip</dd>
               <dt>SHA-256</dt><dd>{zip_sha}</dd></dl>"#
        )
        .into_bytes();

        let (host, server) = serve_files(
            vec![
                ("/download/release/list".to_owned(), list_html),
                ("/download/release/2840".to_owned(), release_html),
                ("/download/file/727".to_owned(), mod_zip),
            ],
            3,
        );

        let mut driver = DownloadDriver::default();
        // Even with empty community mirror URLs, `cl_mirrorFallback 1` uses the official mirror.
        driver.set_mirror_settings(MirrorSettings {
            enabled: true,
            urls: Vec::new(),
        });
        driver.set_official_etlegacy_base(Some(format!("http://{host}")));
        let lan: SocketAddr = "127.0.0.1:27960".parse().unwrap();
        driver.start(
            vec![PendingDownload {
                remote: "legacy/legacy_v2.84.0.pk3".to_owned(),
                local: "legacy/legacy_v2.84.0.pk3".to_owned(),
                checksum,
            }],
            home.clone(),
            Some(lan),
        );

        // Server tries to send slow UDP block 0: driver stops UDP and fetches from official mirror.
        let step = driver.on_message(block(0, Some(payload.len() as i32), b"slow"));
        assert_eq!(step.commands, vec!["stopdl".to_owned()]);
        assert_eq!(driver.transport_label(), "MIRROR");

        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let step = driver.poll_http();
            assert!(step.error.is_none(), "{:?}", step.error);
            if driver.complete {
                break;
            }
            assert!(Instant::now() < deadline, "official mirror timed out");
            std::thread::sleep(Duration::from_millis(20));
        }

        assert_eq!(
            std::fs::read(home.join("legacy/legacy_v2.84.0.pk3")).unwrap(),
            payload
        );
        let paths = server.join().unwrap();
        assert_eq!(
            paths,
            vec![
                "/download/release/list",
                "/download/release/2840",
                "/download/file/727"
            ]
        );
        driver.cancel();
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn official_etlegacy_pk3_recovers_from_fastdl_checksum_mismatch() {
        let home = temp_home("official-etlegacy-chkfail");
        let good_payload = pk3_bytes(&[("scripts/legacy.shader", b"official-good")]);
        let bad_payload = pk3_bytes(&[("scripts/legacy.shader", b"corrupt-server-fastdl")]);
        let checksum = pk3_checksum(&good_payload, &home);
        let mod_zip = etlegacy_mod_zip("2.84.0", &good_payload);
        let zip_sha = etgold_vfs::sha256_hex(&mod_zip);
        let list_html = br#"<a href="/download/release/2840"><span class="dl-release-version">2.84.0</span></a>"#.to_vec();
        let release_html = format!(
            r#"<a data-href="/download/file/727" title="etlegacy-mod-v2.84.0.zip">Download</a>
               <dl><dt>Archive</dt><dd>etlegacy-mod-v2.84.0.zip</dd>
               <dt>SHA-256</dt><dd>{zip_sha}</dd></dl>"#
        )
        .into_bytes();

        // Single mock server serves the mismatched FastDL file + the official release pages.
        let (host, server) = serve_files(
            vec![
                ("/fastdl/legacy/legacy_v2.84.0.pk3".to_owned(), bad_payload),
                ("/download/release/list".to_owned(), list_html),
                ("/download/release/2840".to_owned(), release_html),
                ("/download/file/727".to_owned(), mod_zip),
            ],
            4,
        );

        let mut driver = DownloadDriver::default();
        driver.set_mirror_settings(MirrorSettings {
            enabled: true,
            urls: Vec::new(),
        });
        driver.set_official_etlegacy_base(Some(format!("http://{host}")));
        let lan: SocketAddr = "127.0.0.1:27960".parse().unwrap();
        driver.start(
            vec![PendingDownload {
                remote: "legacy/legacy_v2.84.0.pk3".to_owned(),
                local: "legacy/legacy_v2.84.0.pk3".to_owned(),
                checksum,
            }],
            home.clone(),
            Some(lan),
        );

        let step = driver.on_message(DownloadMessage::WwwRedirect {
            url: format!("http://{host}/fastdl/legacy/legacy_v2.84.0.pk3"),
            size: 0,
            flags: 0,
        });
        assert_eq!(step.commands, vec!["wwwdl ack".to_owned()]);

        let deadline = Instant::now() + Duration::from_secs(20);
        let finish = loop {
            let step = driver.poll_http();
            assert!(step.error.is_none(), "{:?}", step.error);
            if !step.commands.is_empty() {
                break step;
            }
            assert!(Instant::now() < deadline, "recovery timed out");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(finish.commands, vec!["wwwdl done".to_owned()]);
        assert!(driver.complete);
        assert_eq!(
            std::fs::read(home.join("legacy/legacy_v2.84.0.pk3")).unwrap(),
            good_payload
        );
        server.join().unwrap();
        driver.cancel();
        let _ = std::fs::remove_dir_all(&home);
    }
}
