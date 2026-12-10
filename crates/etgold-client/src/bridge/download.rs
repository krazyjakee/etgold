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

mod http;
mod manifest;
mod mirror;
#[cfg(test)]
mod tests;

use std::collections::{HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
#[cfg(test)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::mpsc::TryRecvError;
#[cfg(test)]
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};

#[cfg(test)]
use etgold_cvar::InfoString;
use etgold_net::{DL_FLAG_DISCON, DL_FLAG_URL, DownloadMessage};
use etgold_quicdl::{QuicDlOffer, QuicDlSession};
use etgold_vfs::{
    DEFAULT_MAX_DOWNLOAD_BYTES, DownloadProgress, UdpBlockStatus, UdpDownloadSession,
    parse_official_etlegacy_pk3,
};
use tracing::{info, warn};

use self::http::{HttpFailure, HttpJob, HttpTransfer, HttpUpdate, QuicJob, spawn_http, spawn_quic};
use self::manifest::failure_message;
#[cfg(test)]
use self::manifest::is_id_pak;
pub use self::manifest::{
    DownloadHistory, PendingDownload, RateEstimator, eta_secs, missing_downloads,
    missing_pak_names, quicdl_offer, referenced_paks, www_base_url,
};
use self::mirror::{MirrorCatalog, mirror_job, spawn_catalog, spawn_mirror};
pub use self::mirror::{MirrorSettings, register_mirror_cvars};

enum Transfer {
    /// `download` sent; waiting for block 0 or a WWW redirect.
    Requested,
    /// UDP block transfer (the file is opened at block 0).
    Udp(UdpDownloadSession),
    /// HTTP transfer on a worker thread.
    ///
    /// `speculative` is `true` for follow-up files fetched directly from the server's
    /// `sv_wwwBaseURL` after a `DL_FLAG_DISCON` disconnect (without reconnecting between files).
    Http {
        transfer: HttpTransfer,
        speculative: bool,
    },
    /// The server keeps resending the redirect until it sees `wwwdl ack`; ignore those.
    HttpFailed,
    /// ETGold QUIC transfer on a worker thread; no server download state is involved.
    Quic(HttpTransfer),
    /// Community or official ET:Legacy mirror transfer on a worker thread.
    ///
    /// When `after_http_failure` is `Some(was_checksum)`, the server is still waiting for
    /// `wwwdl done` / `wwwdl fail` / `wwwdl chkfail` after an earlier `wwwdl ack`; otherwise
    /// `stopdl` was already sent (or `DL_FLAG_DISCON` dropped us). `speculative` mirrors
    /// [`Transfer::Http`] so a follow-up failure falls back to a clean reconnect rather than
    /// aborting the connection.
    Mirror {
        transfer: HttpTransfer,
        after_http_failure: Option<bool>,
        speculative: bool,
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
    /// defaults to `ETLEGACY_OFFICIAL_BASE_URL`).
    official_etlegacy_base: Option<String>,
    /// Mirror indices for `mirrors.urls` (per connection; kept across `DL_FLAG_DISCON`).
    catalog: Option<MirrorCatalog>,
    /// Remote names whose server HTTP download failed on this connection.
    http_failed: HashSet<String>,
    /// Remote names whose mirror download failed on this connection (go to UDP next).
    mirror_failed: HashSet<String>,
    /// Server FastDL base URL (`sv_wwwBaseURL`) learned from a `DL_FLAG_DISCON` redirect so the
    /// remaining queued `.pk3` files download sequentially in one fluid batch before reconnecting.
    www_base: Option<String>,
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
    /// (primarily for local-mirror integration tests; defaults to `ETLEGACY_OFFICIAL_BASE_URL`).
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
        self.www_base = None;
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

    /// Advances a `DL_FLAG_DISCON` batch to the next queued pak directly against the server's
    /// FastDL base URL (`www_base`) without reconnecting between files.
    fn next_disconnected_http(&mut self) {
        self.rate.reset();
        let Some(base) = self.www_base.clone() else {
            self.current = None;
            self.queue.clear();
            self.complete_batch();
            return;
        };
        match self.queue.pop_front() {
            Some(file) => {
                info!(file = %file.remote, "Client downloading next pak over HTTP");
                let transfer = spawn_http(HttpJob {
                    base,
                    remote: file.remote.clone(),
                    local: file.local.clone(),
                    expected_size: None,
                    expected_checksum: file.checksum,
                    home: self.home.clone(),
                    server: self.server,
                });
                self.current = Some(ActiveDownload {
                    file,
                    transfer: Transfer::Http {
                        transfer,
                        speculative: true,
                    },
                    received: 0,
                    total: None,
                });
            }
            None => {
                self.current = None;
                self.complete_batch();
            }
        }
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
                    self.www_base = Some(base.clone());
                }
                cur.total = u64::try_from(size).ok().filter(|&s| s > 0);
                cur.transfer = Transfer::Http {
                    transfer: spawn_http(HttpJob {
                        base,
                        remote: cur.file.remote.clone(),
                        local: cur.file.local.clone(),
                        expected_size: cur.total,
                        expected_checksum: cur.file.checksum,
                        home: self.home.clone(),
                        server: self.server,
                    }),
                    speculative: false,
                };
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
                            speculative: false,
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
        let (http, mirror, after_http_failure, quic, speculative) = match &cur.transfer {
            Transfer::Http {
                transfer,
                speculative,
            } => (transfer, false, None, false, *speculative),
            Transfer::Mirror {
                transfer,
                after_http_failure,
                speculative,
            } => (transfer, true, *after_http_failure, false, *speculative),
            Transfer::Quic(transfer) => (transfer, false, None, true, false),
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
                // `DL_FLAG_DISCON`: the server already dropped us, but we know its `sv_wwwBaseURL`
                // and every missing pak's checksum. Fetch the rest of the queue directly over HTTP
                // before reconnecting once at the end.
                if let Some(cur) = self.current.take() {
                    self.downloaded.record(cur.file);
                }
                self.next_disconnected_http();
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
                } else if self.reconnect_after && speculative {
                    // A speculative follow-up pak wasn't on FastDL or mirrors: reconnect cleanly
                    // so the server can give an authoritative redirect or UDP fallback for it.
                    warn!(
                        error = %failure.message,
                        "speculative disconnected download failed; reconnecting for remaining paks"
                    );
                    self.current = None;
                    self.queue.clear();
                    self.complete_batch();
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
                // still provide the file before reconnecting.
                if !speculative {
                    self.http_failed.insert(cur.file.remote.clone());
                }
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
                            speculative,
                        };
                        cur.received = 0;
                        cur.total = None;
                    }
                    _ if speculative => {
                        // A speculative follow-up pak failed on `www_base` with no mirror copy:
                        // reconnect cleanly so the server can send its authoritative redirect or
                        // serve the remaining paks over UDP.
                        warn!(
                            error = %failure.message,
                            "speculative disconnected HTTP download failed; reconnecting for remaining paks"
                        );
                        self.current = None;
                        self.queue.clear();
                        self.complete_batch();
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
                        speculative: false,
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
            && let Transfer::Http { transfer: http, .. }
            | Transfer::Mirror { transfer: http, .. }
            | Transfer::Quic(http) = &cur.transfer
        {
            http.cancel.store(true, Ordering::Relaxed);
        }
        self.quic_session = Arc::new(Mutex::new(None));
        self.queue.clear();
        self.www_base = None;
        self.reconnect_after = false;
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
            Some(Transfer::Http { .. }) => "HTTP",
            Some(Transfer::Mirror { .. }) => "MIRROR",
            _ => "UDP",
        }
    }
}
