//! Optional ETGold AI-upscaled HD texture pack and authored PBR sidecar pack, downloaded from a
//! configured release host.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use bevy::prelude::*;
use bevy_egui::egui;
use etgold_net::ConnectionState;
use etgold_vfs::Vfs;
use zip::ZipArchive;

use crate::bridge::ClientGameSession;
use crate::render::TextureCache;
use crate::ui::state::UiScreen;
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_primary_button, et_progress_bar, et_subwindow,
};

const PACK_DIR_NAME: &str = "etgold-hd";
pub(crate) const PBR_PACK_DIR_NAME: &str = "etgold-pbr";
const PAK_FILENAME: &str = "z_etgold_hd_v1.pk3";
pub(crate) const PBR_PAK_FILENAME: &str = "z_etgold_pbr_v1.pk3";

/// Hosted HTTPS URL for `z_etgold_hd_v1.pk3` on ETGold's Cloudflare R2 mirror.
/// Override with `ETGOLD_HD_PACK_URL` at runtime for local/staging testing.
const HOSTED_DOWNLOAD_URL: Option<&str> =
    Some("https://mirror.etgold.app/packs/z_etgold_hd_v1.pk3");
const HOSTED_PACK_BYTES: Option<u64> = Some(540_418_257);
const HOSTED_PACK_SHA256: Option<&str> =
    Some("f61c4d2474169f825d2e5f91749430a128545bf624bd9ad433f51ff0cd450e9f");

/// Optional hosted HTTPS URL for `z_etgold_pbr_v1.pk3` (unconfigured until pilot sign-off).
/// Override with `ETGOLD_PBR_PACK_URL` / `ETGOLD_PBR_PACK_BYTES` / `ETGOLD_PBR_PACK_SHA256`.
const HOSTED_PBR_DOWNLOAD_URL: Option<&str> = None;
const HOSTED_PBR_PACK_BYTES: Option<u64> = None;
const HOSTED_PBR_PACK_SHA256: Option<&str> = None;

const ENV_DOWNLOAD_URL: &str = "ETGOLD_HD_PACK_URL";
const ENV_PACK_BYTES: &str = "ETGOLD_HD_PACK_BYTES";
const ENV_PACK_SHA256: &str = "ETGOLD_HD_PACK_SHA256";

const ENV_PBR_DOWNLOAD_URL: &str = "ETGOLD_PBR_PACK_URL";
const ENV_PBR_PACK_BYTES: &str = "ETGOLD_PBR_PACK_BYTES";
const ENV_PBR_PACK_SHA256: &str = "ETGOLD_PBR_PACK_SHA256";

const MIB: f64 = 1024.0 * 1024.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PackRelease {
    pub(super) url: String,
    pub(super) bytes: u64,
    pub(super) sha256: String,
}

fn parse_release_inputs(
    env_url: Option<&str>,
    env_bytes: Option<&str>,
    env_sha256: Option<&str>,
    hosted_url: Option<&str>,
    hosted_bytes: Option<u64>,
    hosted_sha256: Option<&str>,
) -> Option<(PackRelease, bool)> {
    let env_url_trimmed = env_url
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    let allow_local_http = env_url_trimmed
        .as_deref()
        .is_some_and(is_local_dev_http_url);
    let url = env_url_trimmed.or_else(|| hosted_url.map(str::to_owned))?;

    let bytes = env_bytes
        .and_then(|value| value.trim().parse::<u64>().ok())
        .or(hosted_bytes)
        .filter(|&size| size > 0)?;

    let sha256 = env_sha256
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
        .or_else(|| hosted_sha256.map(str::to_ascii_lowercase))?;

    Some((PackRelease { url, bytes, sha256 }, allow_local_http))
}

fn read_release_from_env(
    url_var: &str,
    bytes_var: &str,
    sha256_var: &str,
    hosted_url: Option<&str>,
    hosted_bytes: Option<u64>,
    hosted_sha256: Option<&str>,
) -> Option<(PackRelease, bool)> {
    let env_url = std::env::var(url_var).ok();
    let env_bytes = std::env::var(bytes_var).ok();
    let env_sha256 = std::env::var(sha256_var).ok();
    parse_release_inputs(
        env_url.as_deref(),
        env_bytes.as_deref(),
        env_sha256.as_deref(),
        hosted_url,
        hosted_bytes,
        hosted_sha256,
    )
}

pub(super) fn configured_release() -> Option<PackRelease> {
    read_release_from_env(
        ENV_DOWNLOAD_URL,
        ENV_PACK_BYTES,
        ENV_PACK_SHA256,
        HOSTED_DOWNLOAD_URL,
        HOSTED_PACK_BYTES,
        HOSTED_PACK_SHA256,
    )
    .map(|(release, _)| release)
}

pub(super) fn has_configured_release() -> bool {
    configured_release().is_some()
}

fn expected_pak_bytes() -> Option<u64> {
    configured_release()
        .map(|release| release.bytes)
        .or(HOSTED_PACK_BYTES)
}

fn is_local_dev_http_url(url: &str) -> bool {
    url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:")
}

/// Configuration and lifecycle helpers for the optional cosmetic PBR sidecar pack
/// (`z_etgold_pbr_v1.pk3`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PbrPackConfig {
    pub(crate) dir_name: &'static str,
    pub(crate) pak_filename: &'static str,
    pub(crate) release: Option<PackRelease>,
    pub(crate) allow_local_http: bool,
}

impl Default for PbrPackConfig {
    fn default() -> Self {
        Self::with_release(None, false)
    }
}

impl PbrPackConfig {
    /// Builds a [`PbrPackConfig`] with an explicit optional release (useful for offline or
    /// deterministic testing).
    #[must_use]
    pub(crate) fn with_release(release: Option<PackRelease>, allow_local_http: bool) -> Self {
        Self {
            dir_name: PBR_PACK_DIR_NAME,
            pak_filename: PBR_PAK_FILENAME,
            release,
            allow_local_http,
        }
    }

    /// Reads the PBR pack download configuration from environment overrides or compiled defaults,
    /// returning an unconfigured `release: None` when no mirror URL is set.
    #[must_use]
    pub(crate) fn from_env() -> Self {
        match read_release_from_env(
            ENV_PBR_DOWNLOAD_URL,
            ENV_PBR_PACK_BYTES,
            ENV_PBR_PACK_SHA256,
            HOSTED_PBR_DOWNLOAD_URL,
            HOSTED_PBR_PACK_BYTES,
            HOSTED_PBR_PACK_SHA256,
        ) {
            Some((release, allow_local_http)) => {
                Self::with_release(Some(release), allow_local_http)
            }
            None => Self::default(),
        }
    }

    #[must_use]
    pub(crate) fn is_configured(&self) -> bool {
        self.release.is_some()
    }

    fn root(&self, home: &Path) -> PathBuf {
        pack_root_for(home, self.dir_name)
    }

    fn expected_bytes(&self) -> Option<u64> {
        self.release
            .as_ref()
            .map(|release| release.bytes)
            .or(HOSTED_PBR_PACK_BYTES)
    }

    /// Inspects the on-disk state of the cosmetic PBR sidecar pack under `home`.
    ///
    /// Unlike `etgold-hd`, manually placed `.pk3` packs under `etgold-pbr/installed/` are active
    /// by default unless a `disabled` marker file exists.
    #[must_use]
    pub(crate) fn status(&self, home: &Path) -> PackStatus {
        let root = self.root(home);
        let installed = root.join("installed");
        if !installed.exists() {
            return if root.join("staging").exists() {
                PackStatus::Incomplete
            } else {
                PackStatus::Missing
            };
        }
        let expected = self.expected_bytes();
        let managed_pak = installed.join(self.pak_filename);
        let pak_valid = if managed_pak.exists() {
            managed_pak.metadata().is_ok_and(|meta| {
                meta.is_file() && expected.map_or(meta.len() > 0, |size| meta.len() == size)
            })
        } else if expected.is_none() {
            !list_pk3s_descending(&installed).is_empty()
        } else {
            false
        };
        if !pak_valid {
            return PackStatus::Incomplete;
        }
        if root.join("disabled").is_file() {
            PackStatus::Disabled
        } else {
            PackStatus::Enabled
        }
    }

    /// Returns `true` when an older or size-mismatched `z_etgold_pbr_v1.pk3` is present in
    /// `installed/` and needs to be re-downloaded to match the configured release.
    #[must_use]
    pub(crate) fn has_outdated_installed_pak(&self, home: &Path) -> bool {
        !home.as_os_str().is_empty()
            && self.status(home) == PackStatus::Incomplete
            && self
                .root(home)
                .join("installed")
                .join(self.pak_filename)
                .is_file()
    }

    pub(crate) fn apply_edit(&self, home: &Path, edit: PackEdit) -> io::Result<()> {
        let root = self.root(home);
        let _lock = lock_pack(&root)?;
        let disabled = root.join("disabled");
        let enabled = root.join("enabled");
        match edit {
            PackEdit::Enable => match self.status(home) {
                PackStatus::Enabled | PackStatus::Disabled => missing_ok(fs::remove_file(disabled)),
                _ => Err(io::Error::other(
                    "The PBR sidecar pack must be installed first.",
                )),
            },
            PackEdit::Disable => {
                if root.join("installed").exists() {
                    missing_ok(fs::remove_file(enabled))?;
                    File::create(disabled).map(drop)
                } else {
                    Ok(())
                }
            }
            PackEdit::Remove => {
                missing_ok(fs::remove_file(disabled))?;
                missing_ok(fs::remove_file(enabled))?;
                missing_ok(fs::remove_dir_all(root.join("installed")))?;
                missing_ok(fs::remove_dir_all(root.join("staging")))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PackStatus {
    Missing,
    Incomplete,
    Disabled,
    Enabled,
}

fn pack_root_for(home: &Path, dir_name: &str) -> PathBuf {
    home.join("etgold-packs").join(dir_name)
}

fn pack_root(home: &Path) -> PathBuf {
    pack_root_for(home, PACK_DIR_NAME)
}

pub(super) fn pack_status(home: &Path) -> PackStatus {
    let root = pack_root(home);
    let installed = root.join("installed");
    if !installed.exists() {
        return if root.join("staging").exists() {
            PackStatus::Incomplete
        } else {
            PackStatus::Missing
        };
    }
    let expected = expected_pak_bytes();
    let pak_valid = installed.join(PAK_FILENAME).metadata().is_ok_and(|meta| {
        meta.is_file() && expected.map_or(meta.len() > 0, |size| meta.len() == size)
    });
    if !pak_valid {
        return PackStatus::Incomplete;
    }
    if root.join("enabled").is_file() {
        PackStatus::Enabled
    } else {
        PackStatus::Disabled
    }
}

pub(crate) fn enabled_paks(home: &Path) -> Option<[PathBuf; 1]> {
    (!home.as_os_str().is_empty() && pack_status(home) == PackStatus::Enabled)
        .then(|| [pack_root(home).join("installed").join(PAK_FILENAME)])
}

/// Returns `true` when an older or size-mismatched `z_etgold_hd_v1.pk3` is present in
/// `installed/` and needs to be re-downloaded to match the current hosted release.
pub(crate) fn has_outdated_installed_pak(home: &Path) -> bool {
    !home.as_os_str().is_empty()
        && pack_status(home) == PackStatus::Incomplete
        && pack_root(home)
            .join("installed")
            .join(PAK_FILENAME)
            .is_file()
}

/// Lists non-empty `.pk3` files directly inside `dir` in descending case-insensitive filename
/// order (matching id Tech 3 pak precedence where `z_*` overrides `a_*`).
fn list_pk3s_descending(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paks: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let meta = entry.metadata().ok()?;
            if !meta.is_file() || meta.len() == 0 {
                return None;
            }
            let name = entry.file_name().to_str()?.to_ascii_lowercase();
            name.ends_with(".pk3").then_some((name, path))
        })
        .collect();
    paks.sort_by(|a, b| b.0.cmp(&a.0));
    paks.into_iter().map(|(_, path)| path).collect()
}

/// Discovers optional cosmetic PBR sidecar `.pk3` archives under `<home>/etgold-packs/`
/// strictly outside `etgold_vfs::Vfs` pure-server checksums:
///
/// 1. `<home>/etgold-packs/etgold-pbr/installed/*.pk3` (highest `.pk3` precedence, unless
///    `<home>/etgold-packs/etgold-pbr/disabled` is present),
/// 2. `<home>/etgold-packs/etgold-hd/installed/*.pk3` when the HD pack is enabled
///    (`<home>/etgold-packs/etgold-hd/enabled` is present).
#[must_use]
pub(crate) fn cosmetic_pbr_pack_paks(home: &Path) -> Vec<PathBuf> {
    if home.as_os_str().is_empty() {
        return Vec::new();
    }
    let packs_root = home.join("etgold-packs");
    let mut paks = Vec::new();
    let pbr_root = packs_root.join(PBR_PACK_DIR_NAME);
    if !pbr_root.join("disabled").is_file() {
        paks.extend(list_pk3s_descending(&pbr_root.join("installed")));
    }
    let hd_root = packs_root.join(PACK_DIR_NAME);
    if hd_root.join("enabled").is_file() {
        paks.extend(list_pk3s_descending(&hd_root.join("installed")));
    }
    paks
}

/// Live mount status of an enabled HD texture pack in the currently mounted VFS. The VFS keeps
/// the pack active on `sv_pure 1` servers too (images only, never reported to the server).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActivePackState {
    /// All pack archives are mounted and active in the current VFS.
    Active,
    /// Pack is enabled on disk, but not mounted (or not active) in the current VFS.
    NotMounted,
}

/// Inspects whether the enabled HD pack archive is actually active in `vfs`.
#[must_use]
pub(crate) fn active_pack_state(home: &Path, vfs: &Vfs) -> Option<ActivePackState> {
    let paks = enabled_paks(home)?;
    let all_active = paks
        .iter()
        .all(|path| vfs.is_pak_path_active(path) == Some(true));
    Some(if all_active {
        ActivePackState::Active
    } else {
        ActivePackState::NotMounted
    })
}

fn lock_pack(root: &Path) -> io::Result<File> {
    fs::create_dir_all(root)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(root.join("lock"))?;
    lock.try_lock().map_err(io::Error::from)?;
    Ok(lock)
}

fn missing_ok(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

#[derive(Clone, Copy)]
pub(super) enum PackEdit {
    Enable,
    Disable,
    Remove,
}

impl PackEdit {
    fn apply(self, home: &Path) -> io::Result<()> {
        let root = pack_root(home);
        let _lock = lock_pack(&root)?;
        let enabled = root.join("enabled");
        match self {
            Self::Enable => match pack_status(home) {
                PackStatus::Enabled | PackStatus::Disabled => File::create(enabled).map(drop),
                _ => Err(io::Error::other(
                    "The texture pack must be installed first.",
                )),
            },
            Self::Disable => missing_ok(fs::remove_file(enabled)),
            Self::Remove => {
                missing_ok(fs::remove_file(enabled))?;
                missing_ok(fs::remove_dir_all(root.join("installed")))?;
                missing_ok(fs::remove_dir_all(root.join("staging")))
            }
        }
    }
}

#[derive(Clone, Copy)]
enum PackKind {
    Hd,
    Pbr,
}

impl PackKind {
    const fn worker_name(self) -> &'static str {
        match self {
            Self::Hd => "etgold-hd-textures",
            Self::Pbr => "etgold-pbr-sidecars",
        }
    }

    const fn install_fail_msg(self) -> &'static str {
        match self {
            Self::Hd => "Could not install HD textures",
            Self::Pbr => "Could not install PBR sidecar pack",
        }
    }

    const fn installing_label(self) -> &'static str {
        match self {
            Self::Hd => "Installing HD textures…",
            Self::Pbr => "Installing PBR sidecar pack…",
        }
    }

    const fn pending_label(self) -> &'static str {
        match self {
            Self::Hd => "Finishing texture pack changes…",
            Self::Pbr => "Finishing PBR pack changes…",
        }
    }
}

#[derive(Clone, Copy)]
enum InstallProgress {
    Downloading { bytes: u64, total: u64 },
    Verifying,
    Installing,
}

enum InstallUpdate {
    Progress(InstallProgress),
    Finished(io::Result<()>),
}

struct InstallJob {
    home: PathBuf,
    rx: Mutex<mpsc::Receiver<InstallUpdate>>,
    cancel: Arc<AtomicBool>,
    progress: InstallProgress,
}

impl Drop for InstallJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct PackSlot {
    job: Option<InstallJob>,
    pending_edit: Option<(PathBuf, PackEdit)>,
    error: Option<String>,
}

impl PackSlot {
    fn is_busy(&self) -> bool {
        self.job.is_some() || self.pending_edit.is_some()
    }

    fn is_cancelling(&self) -> bool {
        self.job
            .as_ref()
            .is_some_and(|job| job.cancel.load(Ordering::Relaxed))
    }

    fn request_edit(&mut self, home: &Path, edit: PackEdit) {
        self.error = None;
        self.pending_edit = Some((home.to_path_buf(), edit));
    }

    fn start_install(
        &mut self,
        kind: PackKind,
        home: &Path,
        dir_name: &'static str,
        pak_filename: &'static str,
        release: PackRelease,
        allow_local_http: bool,
    ) {
        if self.is_busy() {
            return;
        }
        self.error = None;
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let home = home.to_path_buf();
        let worker_home = home.clone();
        let total = release.bytes;
        let worker = std::thread::Builder::new()
            .name(kind.worker_name().into())
            .spawn(move || {
                let result = install_pack(
                    kind,
                    &worker_home,
                    dir_name,
                    pak_filename,
                    &release,
                    allow_local_http,
                    &worker_cancel,
                    &tx,
                );
                let _ = tx.send(InstallUpdate::Finished(result));
            });
        match worker {
            Ok(_) => {
                self.job = Some(InstallJob {
                    home,
                    rx: Mutex::new(rx),
                    cancel,
                    progress: InstallProgress::Downloading { bytes: 0, total },
                });
            }
            Err(err) => self.report_error("Could not start pack download", &err),
        }
    }

    fn poll_install(&mut self, kind: PackKind) {
        let Some(job) = self.job.as_mut() else {
            return;
        };
        let rx = job.rx.get_mut().unwrap_or_else(|err| err.into_inner());
        let result = loop {
            match rx.try_recv() {
                Ok(InstallUpdate::Progress(progress)) => job.progress = progress,
                Ok(InstallUpdate::Finished(result)) => break result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    break Err(io::Error::other(
                        "The download worker stopped unexpectedly.",
                    ));
                }
            }
        };
        let cancelled = job.cancel.load(Ordering::Relaxed);
        let home = job.home.clone();
        self.job = None;
        if !cancelled {
            match result {
                Ok(()) => self.request_edit(&home, PackEdit::Enable),
                Err(err) => self.report_error(kind.install_fail_msg(), &err),
            }
        }
    }

    fn report_error(&mut self, message: &str, err: &io::Error) {
        tracing::warn!(%err, "{message}");
        self.error = Some(format!("{message}. {err}"));
    }
}

/// Shared installation state for onboarding and Options (both HD textures and PBR sidecars).
#[derive(Resource, Default)]
pub struct HdTextures {
    hd: PackSlot,
    pbr: PackSlot,
}

impl HdTextures {
    pub(super) fn is_busy(&self) -> bool {
        self.hd.is_busy()
    }

    pub(super) fn is_cancelling(&self) -> bool {
        self.hd.is_cancelling()
    }

    pub(super) fn request_edit(&mut self, home: &Path, edit: PackEdit) {
        self.hd.request_edit(home, edit);
    }

    pub(super) fn start_install(&mut self, home: &Path) {
        if self.hd.is_busy() {
            return;
        }
        let Some((release, allow_local_http)) = read_release_from_env(
            ENV_DOWNLOAD_URL,
            ENV_PACK_BYTES,
            ENV_PACK_SHA256,
            HOSTED_DOWNLOAD_URL,
            HOSTED_PACK_BYTES,
            HOSTED_PACK_SHA256,
        ) else {
            self.hd.error = Some("HD texture pack download URL is not configured yet.".to_owned());
            return;
        };
        self.hd.start_install(
            PackKind::Hd,
            home,
            PACK_DIR_NAME,
            PAK_FILENAME,
            release,
            allow_local_http,
        );
    }

    pub(super) fn pbr_request_edit(&mut self, home: &Path, edit: PackEdit) {
        self.pbr.request_edit(home, edit);
    }

    pub(super) fn start_pbr_install(&mut self, home: &Path) {
        if self.pbr.is_busy() {
            return;
        }
        let config = PbrPackConfig::from_env();
        let Some(release) = config.release else {
            self.pbr.error =
                Some("PBR sidecar pack download URL is not configured yet.".to_owned());
            return;
        };
        self.pbr.start_install(
            PackKind::Pbr,
            home,
            config.dir_name,
            config.pak_filename,
            release,
            config.allow_local_http,
        );
    }
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Download cancelled",
        ));
    }
    Ok(())
}

fn copy_exact(
    mut input: impl Read,
    path: &Path,
    size: u64,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64),
) -> io::Result<()> {
    let mut output = File::create(path)?;
    let mut buffer = [0; 64 * 1024];
    let mut bytes = 0;
    loop {
        check_cancel(cancel)?;
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        bytes += count as u64;
        if bytes > size {
            return Err(io::Error::other("Unexpected texture archive size."));
        }
        output.write_all(&buffer[..count])?;
        progress(bytes);
    }
    if bytes != size {
        return Err(io::Error::other("Incomplete texture archive."));
    }
    output.sync_all()
}

#[allow(clippy::too_many_arguments)]
fn install_pack(
    kind: PackKind,
    home: &Path,
    dir_name: &str,
    pak_filename: &str,
    release: &PackRelease,
    allow_local_http: bool,
    cancel: &AtomicBool,
    tx: &mpsc::Sender<InstallUpdate>,
) -> io::Result<()> {
    let root = pack_root_for(home, dir_name);
    let _lock = lock_pack(&root)?;
    let already_installed = match kind {
        PackKind::Hd => matches!(
            pack_status(home),
            PackStatus::Enabled | PackStatus::Disabled
        ),
        PackKind::Pbr => matches!(
            PbrPackConfig::from_env().status(home),
            PackStatus::Enabled | PackStatus::Disabled
        ),
    };
    if already_installed {
        return Ok(());
    }
    let staging = root.join("staging");
    missing_ok(fs::remove_dir_all(&staging))?;
    fs::create_dir(&staging)?;
    let result = (|| {
        download_and_verify(
            &staging,
            pak_filename,
            release,
            allow_local_http,
            cancel,
            tx,
        )?;
        check_cancel(cancel)?;
        let _ = tx.send(InstallUpdate::Progress(InstallProgress::Installing));
        let installed = root.join("installed");
        missing_ok(fs::remove_file(root.join("enabled")))?;
        missing_ok(fs::remove_file(root.join("disabled")))?;
        missing_ok(fs::remove_dir_all(&installed))?;
        fs::rename(&staging, installed)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(staging);
    }
    result
}

fn download_and_verify(
    staging: &Path,
    pak_filename: &str,
    release: &PackRelease,
    allow_local_http: bool,
    cancel: &AtomicBool,
    tx: &mpsc::Sender<InstallUpdate>,
) -> io::Result<()> {
    check_cancel(cancel)?;
    let agent = ureq::Agent::config_builder()
        .https_only(!allow_local_http)
        .max_redirects(5)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(3600)))
        .build()
        .new_agent();
    let mut response = agent.get(&release.url).call().map_err(io::Error::other)?;
    if !response.status().is_success() {
        return Err(io::Error::other(format!(
            "Texture pack host returned {}",
            response.status()
        )));
    }
    let pak_path = staging.join(pak_filename);
    let mut last_update = Instant::now();
    let total = release.bytes;
    copy_exact(
        response.body_mut().as_reader(),
        &pak_path,
        total,
        cancel,
        |bytes| {
            if last_update.elapsed() >= Duration::from_millis(100) {
                let _ = tx.send(InstallUpdate::Progress(InstallProgress::Downloading {
                    bytes,
                    total,
                }));
                last_update = Instant::now();
            }
        },
    )?;
    let _ = tx.send(InstallUpdate::Progress(InstallProgress::Verifying));
    if etgold_vfs::file_sha256_hex(&pak_path).map_err(io::Error::other)? != release.sha256 {
        return Err(io::Error::other(
            "Texture pack failed SHA-256 verification.",
        ));
    }
    // Validate the downloaded .pk3 is a readable ZIP archive before installing.
    let archive =
        ZipArchive::new(BufReader::new(File::open(&pak_path)?)).map_err(io::Error::other)?;
    if archive.is_empty() {
        return Err(io::Error::other("Downloaded texture pack is empty."));
    }
    Ok(())
}

pub(super) fn can_manage(screen: UiScreen, session: Option<&ClientGameSession>) -> bool {
    !crate::diagnostics::session_active(screen)
        && session
            .and_then(|session| session.net.as_ref())
            .is_none_or(|net| net.state() == ConnectionState::Disconnected)
}

pub(super) fn update_hd_textures_system(
    mut commands: Commands,
    mut pack: ResMut<HdTextures>,
    screen: Res<State<UiScreen>>,
    mut session: Option<ResMut<ClientGameSession>>,
    mut texture_cache: Option<ResMut<TextureCache>>,
) {
    if pack.hd.job.is_some() {
        pack.hd.poll_install(PackKind::Hd);
    }
    if pack.pbr.job.is_some() {
        pack.pbr.poll_install(PackKind::Pbr);
    }
    if !can_manage(*screen.get(), session.as_deref()) {
        return;
    }

    if pack.hd.job.is_none()
        && let Some((home, edit)) = pack.hd.pending_edit.take()
    {
        let was_enabled = pack_status(&home) == PackStatus::Enabled;
        // Release the mounted archive handles before removing the files.
        let remove_after_reload = was_enabled && matches!(edit, PackEdit::Remove);
        let current_edit = if remove_after_reload {
            PackEdit::Disable
        } else {
            edit
        };
        let result = current_edit.apply(&home);
        if let Err(err) = &result {
            pack.hd.report_error("Could not update HD textures", err);
        }
        if was_enabled != (pack_status(&home) == PackStatus::Enabled)
            && *screen.get() != UiScreen::FirstLaunchWizard
            && let Some(session) = session.as_deref_mut()
            && let Some(vfs) = session.vfs.as_deref()
            && vfs.config().home_path == home
        {
            let config = vfs.config().clone();
            if crate::config::mount_vfs(&mut commands, session, &config) {
                if let Some(cache) = texture_cache.as_deref_mut() {
                    cache.clear();
                }
            } else {
                pack.hd.report_error(
                    "Could not reload game assets",
                    &io::Error::other("Restart ETGold to apply the texture pack setting."),
                );
                return;
            }
        }
        if remove_after_reload && result.is_ok() {
            pack.request_edit(&home, PackEdit::Remove);
        }
    }

    if pack.pbr.job.is_none()
        && let Some((home, edit)) = pack.pbr.pending_edit.take()
    {
        let config = PbrPackConfig::from_env();
        let was_enabled = config.status(&home) == PackStatus::Enabled;
        // Drop cached ZipArchive file handles before deleting installed `.pk3` files.
        let remove_after_clear = was_enabled && matches!(edit, PackEdit::Remove);
        let current_edit = if remove_after_clear {
            PackEdit::Disable
        } else {
            edit
        };
        let result = config.apply_edit(&home, current_edit);
        if let Err(err) = &result {
            pack.pbr
                .report_error("Could not update PBR sidecar pack", err);
        } else if was_enabled != (config.status(&home) == PackStatus::Enabled)
            && let Some(cache) = texture_cache.as_deref_mut()
        {
            cache.clear();
            cache.configure_visual_lab(false, None);
        }
        if remove_after_clear && result.is_ok() {
            pack.pbr_request_edit(&home, PackEdit::Remove);
        }
    }
}

pub(super) fn render_pack_info(ui: &mut egui::Ui) {
    ui.label("ETGold AI HD Texture Pack");
    ui.label("Seamless AI-upscaled textures for stock Wolf:ET maps, models, and HUD.");
    if let Some(release) = configured_release() {
        ui.label(format!(
            "Download size · {:.1} MiB",
            release.bytes as f64 / MIB
        ));
    } else {
        ui.colored_label(
            egui_colors::TEXT_MUTED,
            "Hosted download URL not configured yet.",
        );
    }
}

fn render_pbr_pack_info(ui: &mut egui::Ui, config: &PbrPackConfig) {
    ui.label("ETGold Authored PBR Sidecar Pack");
    ui.label("Normal, roughness, metallic, height, and AO maps for stock Wolf:ET maps.");
    if let Some(release) = &config.release {
        ui.label(format!(
            "Download size · {:.1} MiB",
            release.bytes as f64 / MIB
        ));
    } else {
        ui.colored_label(
            egui_colors::TEXT_MUTED,
            "Hosted PBR pack URL not configured yet (manual .pk3 install supported).",
        );
    }
}

fn render_slot_install_status(ui: &mut egui::Ui, slot: &PackSlot, kind: PackKind) {
    if let Some(job) = &slot.job {
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        if job.cancel.load(Ordering::Relaxed) {
            ui.label("Cancelling download…");
        } else {
            match job.progress {
                InstallProgress::Downloading { bytes, total } => {
                    let frac = if total > 0 {
                        bytes as f32 / total as f32
                    } else {
                        0.0
                    };
                    et_progress_bar(
                        ui,
                        frac,
                        20.0,
                        format!(
                            "Downloading {:.1} / {:.1} MiB",
                            bytes as f64 / MIB,
                            total as f64 / MIB,
                        ),
                    );
                }
                InstallProgress::Verifying => {
                    ui.label("Verifying download…");
                }
                InstallProgress::Installing => {
                    ui.label(kind.installing_label());
                }
            }
            if et_cancel_button(ui, "CANCEL DOWNLOAD", egui::vec2(160.0, 24.0)).clicked() {
                job.cancel.store(true, Ordering::Relaxed);
            }
        }
    } else if slot.pending_edit.is_some() {
        ui.label(kind.pending_label());
    }
    if let Some(error) = &slot.error {
        ui.colored_label(egui_colors::ACCENT_CRIMSON, error);
    }
}

pub(super) fn render_install_status(ui: &mut egui::Ui, pack: &HdTextures) {
    render_slot_install_status(ui, &pack.hd, PackKind::Hd);
}

fn render_pbr_options(
    ui: &mut egui::Ui,
    pack: &mut HdTextures,
    home: Option<&Path>,
    can_manage: bool,
) {
    let config = PbrPackConfig::from_env();
    et_subwindow(ui, "PBR SIDECAR PACK", |ui| {
        render_pbr_pack_info(ui, &config);
        ui.label("Strictly cosmetic — safe on sv_pure 1 servers.");
        let Some(home) = home else {
            ui.label("Set up the base game to manage PBR sidecars.");
            return;
        };

        let status = config.status(home);
        let outdated = config.has_outdated_installed_pak(home);
        let has_download = config.is_configured();
        if pack.pbr.job.is_none() {
            match status {
                PackStatus::Missing => {
                    ui.label("Not installed");
                }
                PackStatus::Incomplete => {
                    let msg = if outdated {
                        "Update available — re-download required to activate latest PBR pack"
                    } else {
                        "Installation incomplete"
                    };
                    ui.colored_label(egui_colors::ACCENT_GOLD, msg);
                }
                PackStatus::Disabled => {
                    ui.label("Installed · Disabled");
                }
                PackStatus::Enabled => {
                    ui.colored_label(egui_colors::ACCENT_COMPATIBLE, "Installed · Enabled");
                }
            }
        }
        render_slot_install_status(ui, &pack.pbr, PackKind::Pbr);
        if !can_manage {
            ui.label("Return to the main menu to manage PBR sidecars.");
        }
        ui.add_enabled_ui(can_manage && !pack.pbr.is_busy(), |ui| {
            ui.horizontal_wrapped(|ui| {
                let size = egui::vec2(152.0, 24.0);
                match status {
                    PackStatus::Missing | PackStatus::Incomplete => {
                        let label = if outdated {
                            "UPDATE & ENABLE"
                        } else {
                            "INSTALL & ENABLE"
                        };
                        ui.add_enabled_ui(has_download, |ui| {
                            if et_primary_button(ui, label, size).clicked() {
                                pack.start_pbr_install(home);
                            }
                        });
                    }
                    PackStatus::Disabled => {
                        if et_primary_button(ui, "ENABLE", size).clicked() {
                            pack.pbr_request_edit(home, PackEdit::Enable);
                        }
                    }
                    PackStatus::Enabled => {
                        if et_button(ui, "DISABLE", size).clicked() {
                            pack.pbr_request_edit(home, PackEdit::Disable);
                        }
                    }
                }
                if status != PackStatus::Missing && et_cancel_button(ui, "REMOVE", size).clicked() {
                    pack.pbr_request_edit(home, PackEdit::Remove);
                }
            });
        });
    });
}

pub(super) fn render_options(
    ui: &mut egui::Ui,
    pack: &mut HdTextures,
    home: Option<&Path>,
    vfs: Option<&Vfs>,
    can_manage: bool,
) {
    et_subwindow(ui, "HD TEXTURES", |ui| {
        render_pack_info(ui);
        ui.label("Also works on pure servers.");
        let Some(home) = home else {
            ui.label("Set up the base game to manage HD textures.");
            return;
        };

        let status = pack_status(home);
        let outdated = has_outdated_installed_pak(home);
        let has_download = has_configured_release();
        if pack.hd.job.is_none() {
            match status {
                PackStatus::Missing => {
                    ui.label("Not installed");
                }
                PackStatus::Incomplete => {
                    let msg = if outdated {
                        "Update available — re-download required to activate latest HD pack"
                    } else {
                        "Installation incomplete"
                    };
                    ui.colored_label(egui_colors::ACCENT_GOLD, msg);
                }
                PackStatus::Disabled => {
                    ui.label("Installed · Disabled");
                }
                PackStatus::Enabled => match vfs.and_then(|v| active_pack_state(home, v)) {
                    Some(ActivePackState::Active) => {
                        ui.colored_label(
                            egui_colors::ACCENT_COMPATIBLE,
                            "Installed · Enabled · Active",
                        );
                    }
                    Some(ActivePackState::NotMounted) => {
                        ui.colored_label(
                            egui_colors::ACCENT_GOLD,
                            "Installed · Enabled · Not loaded (restart to apply)",
                        );
                    }
                    None => {
                        ui.label("Installed · Enabled");
                    }
                },
            }
        }
        render_install_status(ui, pack);
        if !can_manage {
            ui.label("Return to the main menu to manage HD textures.");
        }
        ui.add_enabled_ui(can_manage && !pack.is_busy(), |ui| {
            ui.horizontal_wrapped(|ui| {
                let size = egui::vec2(152.0, 24.0);
                match status {
                    PackStatus::Missing | PackStatus::Incomplete => {
                        let label = if outdated {
                            "UPDATE & ENABLE"
                        } else {
                            "INSTALL & ENABLE"
                        };
                        ui.add_enabled_ui(has_download, |ui| {
                            if et_primary_button(ui, label, size).clicked() {
                                pack.start_install(home);
                            }
                        });
                    }
                    PackStatus::Disabled => {
                        if et_primary_button(ui, "ENABLE", size).clicked() {
                            pack.request_edit(home, PackEdit::Enable);
                        }
                    }
                    PackStatus::Enabled => {
                        if et_button(ui, "DISABLE", size).clicked() {
                            pack.request_edit(home, PackEdit::Disable);
                        }
                    }
                }
                if status != PackStatus::Missing && et_cancel_button(ui, "REMOVE", size).clicked() {
                    pack.request_edit(home, PackEdit::Remove);
                }
            });
        });
    });

    ui.add_space(6.0);
    render_pbr_options(ui, pack, home, can_manage);
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempHome(PathBuf);

    impl TempHome {
        fn new(label: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "etgold-hd-pbr-ui-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp home");
            Self(path)
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn pbr_pack_config_degrades_gracefully_without_mirror_url() {
        let home = TempHome::new("unconfigured");
        let cfg = PbrPackConfig::default();
        assert!(!cfg.is_configured());
        assert_eq!(cfg.dir_name, PBR_PACK_DIR_NAME);
        assert_eq!(cfg.pak_filename, PBR_PAK_FILENAME);
        assert_eq!(cfg.status(&home.0), PackStatus::Missing);
        assert!(!cfg.has_outdated_installed_pak(&home.0));

        // Attempting to start an install without a mirror URL records a clear error without
        // spawning threads or panicking.
        let mut state = HdTextures::default();
        if !PbrPackConfig::from_env().is_configured() {
            state.start_pbr_install(&home.0);
            assert!(state.pbr.error.is_some());
            assert!(!state.pbr.is_busy());
        }
    }

    #[test]
    fn pbr_pack_toggle_and_remove_update_status_and_cosmetic_discovery() {
        let home = TempHome::new("toggle");
        let cfg = PbrPackConfig::default();
        let pak_path = home
            .0
            .join("etgold-packs")
            .join(PBR_PACK_DIR_NAME)
            .join("installed")
            .join(PBR_PAK_FILENAME);
        fs::create_dir_all(pak_path.parent().expect("parent")).expect("mkdir");
        fs::write(&pak_path, b"PK\x03\x04dummy").expect("write pak");

        assert_eq!(cfg.status(&home.0), PackStatus::Enabled);
        assert_eq!(cosmetic_pbr_pack_paks(&home.0), vec![pak_path.clone()]);

        cfg.apply_edit(&home.0, PackEdit::Disable)
            .expect("disable pbr");
        assert_eq!(cfg.status(&home.0), PackStatus::Disabled);
        assert!(cosmetic_pbr_pack_paks(&home.0).is_empty());
        assert!(pak_path.is_file());

        cfg.apply_edit(&home.0, PackEdit::Enable)
            .expect("enable pbr");
        assert_eq!(cfg.status(&home.0), PackStatus::Enabled);
        assert_eq!(cosmetic_pbr_pack_paks(&home.0), vec![pak_path.clone()]);

        cfg.apply_edit(&home.0, PackEdit::Remove)
            .expect("remove pbr");
        assert_eq!(cfg.status(&home.0), PackStatus::Missing);
        assert!(cosmetic_pbr_pack_paks(&home.0).is_empty());
        assert!(!pak_path.exists());
    }

    #[test]
    fn pbr_pack_status_detects_outdated_or_size_mismatched_pak() {
        let home = TempHome::new("outdated");
        let cfg = PbrPackConfig::with_release(
            Some(PackRelease {
                url: "https://mirror.etgold.app/packs/z_etgold_pbr_v1.pk3".to_owned(),
                bytes: 64,
                sha256: "a".repeat(64),
            }),
            false,
        );
        assert!(cfg.is_configured());

        let pak_path = home
            .0
            .join("etgold-packs")
            .join(PBR_PACK_DIR_NAME)
            .join("installed")
            .join(PBR_PAK_FILENAME);
        fs::create_dir_all(pak_path.parent().expect("parent")).expect("mkdir");
        fs::write(&pak_path, vec![1u8; 16]).expect("write mismatched pak");

        assert_eq!(cfg.status(&home.0), PackStatus::Incomplete);
        assert!(cfg.has_outdated_installed_pak(&home.0));

        fs::write(&pak_path, vec![1u8; 64]).expect("write matching pak");
        assert_eq!(cfg.status(&home.0), PackStatus::Enabled);
        assert!(!cfg.has_outdated_installed_pak(&home.0));
    }

    #[test]
    fn pbr_pack_enable_before_install_fails_cleanly() {
        let home = TempHome::new("missing-enable");
        let cfg = PbrPackConfig::default();
        let err = cfg
            .apply_edit(&home.0, PackEdit::Enable)
            .expect_err("cannot enable uninstalled PBR pack");
        assert!(err.to_string().contains("installed first"));
    }

    #[test]
    fn release_input_parser_validates_url_size_sha256_and_local_http() {
        let valid_sha = "ABCDEF0123456789".repeat(4);
        let parsed = parse_release_inputs(
            Some("http://127.0.0.1:8080/z_etgold_pbr_v1.pk3"),
            Some("4096"),
            Some(&valid_sha),
            None,
            None,
            None,
        )
        .expect("valid local release");
        assert_eq!(parsed.0.bytes, 4096);
        assert_eq!(parsed.0.sha256, valid_sha.to_ascii_lowercase());
        assert!(parsed.1);

        assert!(
            parse_release_inputs(Some("  "), Some("4096"), Some(&valid_sha), None, None, None)
                .is_none()
        );
        assert!(
            parse_release_inputs(
                Some("https://mirror.etgold.app/pbr.pk3"),
                Some("0"),
                Some(&valid_sha),
                None,
                None,
                None,
            )
            .is_none()
        );
        assert!(
            parse_release_inputs(
                Some("https://mirror.etgold.app/pbr.pk3"),
                Some("4096"),
                Some("not-hex"),
                None,
                None,
                None,
            )
            .is_none()
        );
    }
}
