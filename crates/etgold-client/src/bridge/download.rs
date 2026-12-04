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
//! ETGold QuicDL (`cl_quicDownload`): when an `etgold-ded` server advertises `etgold_quicdl` in
//! `CS_SYSTEMINFO`, each pak is fetched over QUIC on the game port instead (no `download`
//! command). Any QuicDL failure falls back to the server's UDP download for the rest of the batch.
//!
//! Community mirror fallback (`cl_mirrorFallback`, `cl_mirrorURLs`): server FastDL is always
//! tried first. When the server answers with UDP block 0 (no HTTP service, or after its HTTP
//! download failed) and a mirror index lists the pak, the client sends `stopdl`, fetches
//! `<mirror>/<sha256>.pk3` or its compressed `.gz` / `.zst` / `.zip` variant (unpacked with
//! bounded streaming decoders, then verified against both the index SHA-256 and the server
//! checksum), and continues with the next file. A mirror miss goes straight to UDP; a failed
//! mirror transfer re-requests the file from the server over UDP.

mod mirror;
#[cfg(test)]
mod tests;

use std::collections::{HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use etgold_cvar::InfoString;
use etgold_net::{DL_FLAG_DISCON, DL_FLAG_URL, DownloadMessage};
use etgold_quicdl::{QuicDlOffer, QuicDlSession};
use etgold_vfs::{
    DEFAULT_MAX_DOWNLOAD_BYTES, DLCACHE_DIR, DownloadProgress, HttpDownloadConfig, HttpDownloader,
    Pk3DownloadTarget, UdpBlockStatus, UdpDownloadSession, VfsError, is_public_ip,
    parse_official_etlegacy_pk3, validate_http_url,
};
use tracing::{info, warn};

use self::mirror::{MirrorCatalog, mirror_job, spawn_catalog, spawn_mirror};
pub use self::mirror::{MirrorSettings, register_mirror_cvars};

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

/// The QuicDL offer of the server at `server` (`etgold_quicdl` in `CS_SYSTEMINFO`) for our game
/// connection, if it advertises a version this client speaks.
#[must_use]
pub fn quicdl_offer(
    system_info: &InfoString,
    server: Option<SocketAddr>,
    client_num: i32,
    challenge: i32,
) -> Option<QuicDlOffer> {
    let fingerprint = etgold_quicdl::parse_offer(system_info.get(etgold_quicdl::SYSTEMINFO_KEY)?)?;
    Some(QuicDlOffer {
        server: server?,
        fingerprint,
        client_num: u16::try_from(client_num).ok()?,
        challenge,
    })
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

/// Everything the QuicDL worker thread needs for one file.
struct QuicJob {
    offer: QuicDlOffer,
    session: Arc<Mutex<Option<QuicDlSession>>>,
    keep_session: bool,
    remote: String,
    local: String,
    expected_checksum: i32,
    home: PathBuf,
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
    /// ETGold QUIC transfer on a worker thread; no server download state is involved.
    Quic(HttpTransfer),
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
    /// The server's QuicDL offer for this connection ([`Self::set_quic_offer`]).
    quic: Option<QuicDlOffer>,
    /// Reusable QuicDL session shared across sequential `.pk3` downloads for `quic`.
    quic_session: Arc<Mutex<Option<QuicDlSession>>>,
    /// A QuicDL transfer failed on this connection: the rest of the batch uses UDP.
    quic_failed: bool,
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
    #[cfg(test)]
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

    /// Uses ETGold QuicDL for the next batch when `offer` is set (call before [`Self::start`]).
    pub fn set_quic_offer(&mut self, offer: Option<QuicDlOffer>) {
        if self.quic != offer {
            self.quic_session = Arc::new(Mutex::new(None));
        }
        self.quic = offer;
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
                if let Some(offer) = self.quic.filter(|_| !self.quic_failed) {
                    info!(file = %file.remote, "Client downloading over QUIC");
                    let keep_session = !self.queue.is_empty();
                    let transfer = spawn_quic(QuicJob {
                        offer,
                        session: Arc::clone(&self.quic_session),
                        keep_session,
                        remote: file.remote.clone(),
                        local: file.local.clone(),
                        expected_checksum: file.checksum,
                        home: self.home.clone(),
                    });
                    self.current = Some(ActiveDownload {
                        file,
                        transfer: Transfer::Quic(transfer),
                        received: 0,
                        total: None,
                    });
                    return Vec::new();
                }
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
        let (http, mirror, after_http_failure, quic) = match &cur.transfer {
            Transfer::Http(http) => (http, false, None, false),
            Transfer::Mirror {
                transfer,
                after_http_failure,
            } => (transfer, true, *after_http_failure, false),
            Transfer::Quic(transfer) => (transfer, false, None, true),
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
            Some(Ok(())) if quic => {
                step.commands.extend(self.finish_current());
            }
            Some(Err(failure)) if quic => {
                // The server has no download state for this file yet: request it over UDP (a
                // mirror is still tried when the UDP transfer starts).
                warn!(error = %failure.message, "QuicDL failed; using the server's UDP download");
                self.quic_failed = true;
                step.commands.push(format!("download {}", cur.file.remote));
                cur.transfer = Transfer::Requested;
                cur.received = 0;
                cur.total = None;
            }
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
            && let Transfer::Http(http)
            | Transfer::Mirror { transfer: http, .. }
            | Transfer::Quic(http) = &cur.transfer
        {
            http.cancel.store(true, Ordering::Relaxed);
        }
        self.quic_session = Arc::new(Mutex::new(None));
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

    /// `"QUIC"`, `"HTTP"`, `"MIRROR"` or `"UDP"` for the modal.
    #[must_use]
    pub fn transport_label(&self) -> &'static str {
        match self.current.as_ref().map(|c| &c.transfer) {
            Some(Transfer::Quic(_)) => "QUIC",
            Some(Transfer::Http(_)) => "HTTP",
            Some(Transfer::Mirror { .. }) => "MIRROR",
            _ => "UDP",
        }
    }
}

impl HttpTransfer {
    /// Runs `work` on a named worker thread, forwarding its progress and result.
    fn spawn(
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

fn spawn_quic(job: QuicJob) -> HttpTransfer {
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

fn spawn_http(job: HttpJob) -> HttpTransfer {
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
