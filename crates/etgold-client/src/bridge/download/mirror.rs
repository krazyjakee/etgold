//! Community / official ET:Legacy mirror fallback (`cl_mirrorFallback`, `cl_mirrorURLs`): index loading and verified mirror transfers.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use super::{HttpFailure, HttpTransfer, PendingDownload, failure_message};
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_vfs::{
    DEFAULT_MIRROR_URLS, DownloadProgress, ETLEGACY_OFFICIAL_BASE_URL, HttpDownloadConfig,
    HttpDownloader, MirrorEntry, MirrorIndex, VfsError, is_public_ip, mirror_cache_dir,
    parse_mirror_urls, parse_official_etlegacy_pk3,
};
use tracing::{info, warn};

/// Registers `cl_mirrorFallback` (1 = fall back to community mirrors), `cl_mirrorURLs`
/// (space/comma-separated mirror base URLs; empty disables mirrors) and `cl_quicDownload` (1 = fetch
/// paks from ETGold servers over QUIC when they offer it).
pub fn register_mirror_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register_i32("cl_quicDownload", 1, CvarFlags::ARCHIVE);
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
pub(super) type LoadedIndices = Arc<OnceLock<Vec<(String, MirrorIndex)>>>;

/// Longest a mirror transfer waits for the index loader before giving up.
const MIRROR_INDEX_WAIT: Duration = Duration::from_secs(90);

/// Background-loaded mirror indices for the configured URLs.
pub(super) struct MirrorCatalog {
    pub(super) urls: Vec<String>,
    pub(super) indices: LoadedIndices,
    pub(super) cancel: Arc<AtomicBool>,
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
pub(super) fn spawn_catalog(
    urls: Vec<String>,
    home: &Path,
    server: Option<SocketAddr>,
) -> MirrorCatalog {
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
pub(super) struct MirrorJob {
    indices: Option<LoadedIndices>,
    /// Official ET:Legacy release mirror `(base_url, version)` for `legacy/legacy_v<ver>.pk3`.
    official_etlegacy: Option<(String, String)>,
    file: PendingDownload,
    home: PathBuf,
    server: Option<SocketAddr>,
}

/// A mirror transfer for `file`, or `None` when mirrors are off and neither the official
/// ET:Legacy release mirror nor any configured community mirror can serve `file`.
pub(super) fn mirror_job(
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

pub(super) fn spawn_mirror(job: MirrorJob) -> HttpTransfer {
    HttpTransfer::spawn("etgold-mirror-download", move |cancel, progress| {
        run_mirror_job(&job, cancel, progress)
    })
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
