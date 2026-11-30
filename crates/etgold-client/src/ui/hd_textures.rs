//! Optional ETGold AI-upscaled HD texture pack, downloaded from a configured release host.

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
use crate::ui::asset_downloader::file_sha256_hex;
use crate::ui::state::UiScreen;
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_primary_button, et_progress_bar, et_subwindow,
};

const PACK_DIR_NAME: &str = "etgold-hd";
pub(crate) const PBR_PACK_DIR_NAME: &str = "etgold-pbr";
const PAK_FILENAME: &str = "z_etgold_hd_v1.pk3";

/// Hosted HTTPS URL for `z_etgold_hd_v1.pk3` on ETGold's Cloudflare R2 mirror.
/// Override with `ETGOLD_HD_PACK_URL` at runtime for local/staging testing.
const HOSTED_DOWNLOAD_URL: Option<&str> =
    Some("https://mirror.etgold.app/packs/z_etgold_hd_v1.pk3");
const HOSTED_PACK_BYTES: Option<u64> = Some(545_461_815);
const HOSTED_PACK_SHA256: Option<&str> =
    Some("0f5a8905608174a84b2f47e0dc3bb6e7c1aa9217beb1d620a9fdaab56aecfb8e");

const ENV_DOWNLOAD_URL: &str = "ETGOLD_HD_PACK_URL";
const ENV_PACK_BYTES: &str = "ETGOLD_HD_PACK_BYTES";
const ENV_PACK_SHA256: &str = "ETGOLD_HD_PACK_SHA256";

const MIB: f64 = 1024.0 * 1024.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PackRelease {
    pub(super) url: String,
    pub(super) bytes: u64,
    pub(super) sha256: String,
}

pub(super) fn configured_release() -> Option<PackRelease> {
    let url = std::env::var(ENV_DOWNLOAD_URL)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .or_else(|| HOSTED_DOWNLOAD_URL.map(str::to_owned))?;

    let bytes = std::env::var(ENV_PACK_BYTES)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .or(HOSTED_PACK_BYTES)
        .filter(|&size| size > 0)?;

    let sha256 = std::env::var(ENV_PACK_SHA256)
        .ok()
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
        .or_else(|| HOSTED_PACK_SHA256.map(str::to_ascii_lowercase))?;

    Some(PackRelease { url, bytes, sha256 })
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PackStatus {
    Missing,
    Incomplete,
    Disabled,
    Enabled,
}

fn pack_root(home: &Path) -> PathBuf {
    home.join("etgold-packs").join(PACK_DIR_NAME)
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
/// strictly outside `etgold_vfs::Vfs` pure-server checksums (`#14`):
///
/// 1. `<home>/etgold-packs/etgold-pbr/installed/*.pk3` (highest `.pk3` precedence),
/// 2. `<home>/etgold-packs/etgold-hd/installed/*.pk3` when the HD pack is enabled
///    (`<home>/etgold-packs/etgold-hd/enabled` is present).
#[must_use]
pub(crate) fn cosmetic_pbr_pack_paks(home: &Path) -> Vec<PathBuf> {
    if home.as_os_str().is_empty() {
        return Vec::new();
    }
    let packs_root = home.join("etgold-packs");
    let mut paks = list_pk3s_descending(&packs_root.join(PBR_PACK_DIR_NAME).join("installed"));
    let hd_root = packs_root.join(PACK_DIR_NAME);
    if hd_root.join("enabled").is_file() {
        paks.extend(list_pk3s_descending(&hd_root.join("installed")));
    }
    paks
}

/// Live mount / `sv_pure` status of an enabled HD texture pack in the currently mounted VFS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActivePackState {
    /// All pack archives are mounted and active in the current VFS.
    Active,
    /// Pack archives are mounted, but `sv_pure 1` on the connected server does not allow them.
    BlockedByPureServer,
    /// Pack is enabled on disk, but not mounted in the current VFS.
    NotMounted,
}

/// Inspects whether the enabled HD pack archive is actually active in `vfs`.
#[must_use]
pub(crate) fn active_pack_state(home: &Path, vfs: &Vfs) -> Option<ActivePackState> {
    let paks = enabled_paks(home)?;
    let mut all_mounted = true;
    let mut any_blocked = false;
    for path in &paks {
        match vfs.is_pak_path_active(path) {
            Some(true) => {}
            Some(false) => any_blocked = true,
            None => all_mounted = false,
        }
    }
    Some(if !all_mounted {
        ActivePackState::NotMounted
    } else if any_blocked {
        ActivePackState::BlockedByPureServer
    } else {
        ActivePackState::Active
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

/// Shared installation state for onboarding and Options.
#[derive(Resource, Default)]
pub struct HdTextures {
    job: Option<InstallJob>,
    pending_edit: Option<(PathBuf, PackEdit)>,
    error: Option<String>,
}

impl HdTextures {
    pub(super) fn is_busy(&self) -> bool {
        self.job.is_some() || self.pending_edit.is_some()
    }

    pub(super) fn is_cancelling(&self) -> bool {
        self.job
            .as_ref()
            .is_some_and(|job| job.cancel.load(Ordering::Relaxed))
    }

    pub(super) fn request_edit(&mut self, home: &Path, edit: PackEdit) {
        self.error = None;
        self.pending_edit = Some((home.to_path_buf(), edit));
    }

    pub(super) fn start_install(&mut self, home: &Path) {
        if self.is_busy() {
            return;
        }
        let Some(release) = configured_release() else {
            self.error = Some("HD texture pack download URL is not configured yet.".to_owned());
            return;
        };
        self.error = None;
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let home = home.to_path_buf();
        let worker_home = home.clone();
        let total = release.bytes;
        let worker = std::thread::Builder::new()
            .name("etgold-hd-textures".into())
            .spawn(move || {
                let result = install_pack(&worker_home, &release, &worker_cancel, &tx);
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
            Err(err) => self.report_error("Could not start texture download", &err),
        }
    }

    fn poll_install(&mut self) {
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
                Err(err) => self.report_error("Could not install HD textures", &err),
            }
        }
    }

    fn report_error(&mut self, message: &str, err: &io::Error) {
        tracing::warn!(%err, "{message}");
        self.error = Some(format!("{message}. {err}"));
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

fn install_pack(
    home: &Path,
    release: &PackRelease,
    cancel: &AtomicBool,
    tx: &mpsc::Sender<InstallUpdate>,
) -> io::Result<()> {
    let root = pack_root(home);
    let _lock = lock_pack(&root)?;
    if matches!(
        pack_status(home),
        PackStatus::Enabled | PackStatus::Disabled
    ) {
        return Ok(());
    }
    let staging = root.join("staging");
    missing_ok(fs::remove_dir_all(&staging))?;
    fs::create_dir(&staging)?;
    let result = (|| {
        download_and_verify(&staging, release, cancel, tx)?;
        check_cancel(cancel)?;
        let _ = tx.send(InstallUpdate::Progress(InstallProgress::Installing));
        let installed = root.join("installed");
        missing_ok(fs::remove_file(root.join("enabled")))?;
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
    release: &PackRelease,
    cancel: &AtomicBool,
    tx: &mpsc::Sender<InstallUpdate>,
) -> io::Result<()> {
    check_cancel(cancel)?;
    let allow_local_http =
        std::env::var_os(ENV_DOWNLOAD_URL).is_some() && is_local_dev_http_url(&release.url);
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
    let pak_path = staging.join(PAK_FILENAME);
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
    if file_sha256_hex(&pak_path)? != release.sha256 {
        return Err(io::Error::other(
            "HD texture pack failed SHA-256 verification.",
        ));
    }
    // Validate the downloaded .pk3 is a readable ZIP archive before installing.
    let archive =
        ZipArchive::new(BufReader::new(File::open(&pak_path)?)).map_err(io::Error::other)?;
    if archive.is_empty() {
        return Err(io::Error::other("Downloaded HD texture pack is empty."));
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
    if pack.job.is_some() {
        pack.poll_install();
    }
    if pack.job.is_some() || !can_manage(*screen.get(), session.as_deref()) {
        return;
    }
    let Some((home, edit)) = pack.pending_edit.take() else {
        return;
    };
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
        pack.report_error("Could not update HD textures", err);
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
            pack.report_error(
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

pub(super) fn render_install_status(ui: &mut egui::Ui, pack: &HdTextures) {
    if let Some(job) = &pack.job {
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
                    ui.label("Installing HD textures…");
                }
            }
            if et_cancel_button(ui, "CANCEL DOWNLOAD", egui::vec2(160.0, 24.0)).clicked() {
                job.cancel.store(true, Ordering::Relaxed);
            }
        }
    } else if pack.pending_edit.is_some() {
        ui.label("Finishing texture pack changes…");
    }
    if let Some(error) = &pack.error {
        ui.colored_label(egui_colors::ACCENT_CRIMSON, error);
    }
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
        ui.label("Pure servers only load texture packs they allow.");
        let Some(home) = home else {
            ui.label("Set up the base game to manage HD textures.");
            return;
        };

        let status = pack_status(home);
        let outdated = has_outdated_installed_pak(home);
        let has_download = has_configured_release();
        if pack.job.is_none() {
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
                    Some(ActivePackState::BlockedByPureServer) => {
                        ui.colored_label(
                            egui_colors::ACCENT_GOLD,
                            "Installed · Enabled · Blocked by pure server",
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
}
