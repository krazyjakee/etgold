//! Optional Splatterladder HD texture pack, downloaded directly from its Wolffiles release.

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

const RELEASE_PAGE: &str = "https://www.wolffiles.de/index.php?filebase&fid=5089";
const CREDITS_PAGE: &str = "https://www.moddb.com/mods/splatterladder-wolfet-hd-pack";
const DOWNLOAD_URL: &str = "https://wolffiles.de/filebase/ET/Mods/sl-hdet2.6.zip";
const ARCHIVE_BYTES: u64 = 683_206_931;
const ARCHIVE_SHA256: &str = "5c956a7bb37b196800ccb15f7cffaed26774db7deb29c80d469bde7edc6d0d90";
const PAKS: [(&str, u64); 2] = [("z_axis.pk3", 14_956_455), ("z_hdet2.6.pk3", 668_451_576)];
const MIB: f64 = 1024.0 * 1024.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PackStatus {
    Missing,
    Incomplete,
    Disabled,
    Enabled,
}

fn pack_root(home: &Path) -> PathBuf {
    home.join("etgold-packs").join("splatterladder-2.6")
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
    if !PAKS.iter().all(|&(name, size)| {
        installed
            .join(name)
            .metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() == size)
    }) {
        return PackStatus::Incomplete;
    }
    if root.join("enabled").is_file() {
        PackStatus::Enabled
    } else {
        PackStatus::Disabled
    }
}

pub(crate) fn enabled_paks(home: &Path) -> Option<[PathBuf; 2]> {
    (!home.as_os_str().is_empty() && pack_status(home) == PackStatus::Enabled).then(|| {
        let installed = pack_root(home).join("installed");
        PAKS.map(|(name, _)| installed.join(name))
    })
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

/// Inspects whether the enabled HD pack archives are actually active in `vfs`.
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
    Downloading(u64),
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
        self.error = None;
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let home = home.to_path_buf();
        let worker_home = home.clone();
        let worker = std::thread::Builder::new()
            .name("etgold-hd-textures".into())
            .spawn(move || {
                let result = install_pack(&worker_home, &worker_cancel, &tx);
                let _ = tx.send(InstallUpdate::Finished(result));
            });
        match worker {
            Ok(_) => {
                self.job = Some(InstallJob {
                    home,
                    rx: Mutex::new(rx),
                    cancel,
                    progress: InstallProgress::Downloading(0),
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
        download_and_unpack(&staging, cancel, tx)?;
        check_cancel(cancel)?;
        // Publish both archives together. The frontend enables them once it can remount safely.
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

fn download_and_unpack(
    staging: &Path,
    cancel: &AtomicBool,
    tx: &mpsc::Sender<InstallUpdate>,
) -> io::Result<()> {
    check_cancel(cancel)?;
    let agent = ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(3600)))
        .build()
        .new_agent();
    let mut response = agent.get(DOWNLOAD_URL).call().map_err(io::Error::other)?;
    if !response.status().is_success() {
        return Err(io::Error::other(format!(
            "Wolffiles returned {}",
            response.status()
        )));
    }
    let zip_path = staging.join("download.zip");
    let mut last_update = Instant::now();
    copy_exact(
        response.body_mut().as_reader(),
        &zip_path,
        ARCHIVE_BYTES,
        cancel,
        |bytes| {
            if last_update.elapsed() >= Duration::from_millis(100) {
                let _ = tx.send(InstallUpdate::Progress(InstallProgress::Downloading(bytes)));
                last_update = Instant::now();
            }
        },
    )?;
    let _ = tx.send(InstallUpdate::Progress(InstallProgress::Verifying));
    if file_sha256_hex(&zip_path)? != ARCHIVE_SHA256 {
        return Err(io::Error::other(
            "Wolffiles ZIP failed SHA-256 verification.",
        ));
    }
    let _ = tx.send(InstallUpdate::Progress(InstallProgress::Installing));
    let mut archive =
        ZipArchive::new(BufReader::new(File::open(&zip_path)?)).map_err(io::Error::other)?;
    for (name, size) in PAKS {
        let entry = archive.by_name(name).map_err(io::Error::other)?;
        if !entry.is_file() || entry.size() != size {
            return Err(io::Error::other(format!(
                "Unexpected ZIP entry for {name}."
            )));
        }
        // The expected filenames are constants, never paths supplied by the archive.
        copy_exact(entry, &staging.join(name), size, cancel, |_| {})?;
    }
    drop(archive);
    fs::remove_file(zip_path)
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
    ui.label("Splatterladder Wolf:ET HD Pack 2.6");
    ui.label("By Wolf Enstein for Splatterladder, with textures and skins from contributors.");
    ui.horizontal_wrapped(|ui| {
        ui.hyperlink_to("Wolffiles release", RELEASE_PAGE);
        ui.hyperlink_to("Contributor credits", CREDITS_PAGE);
    });
    ui.label(format!(
        "Download size · {:.1} MiB",
        ARCHIVE_BYTES as f64 / MIB
    ));
}

pub(super) fn render_install_status(ui: &mut egui::Ui, pack: &HdTextures) {
    if let Some(job) = &pack.job {
        ui.ctx().request_repaint_after(Duration::from_millis(100));
        if job.cancel.load(Ordering::Relaxed) {
            ui.label("Cancelling download…");
        } else {
            match job.progress {
                InstallProgress::Downloading(bytes) => {
                    et_progress_bar(
                        ui,
                        bytes as f32 / ARCHIVE_BYTES as f32,
                        20.0,
                        format!(
                            "Downloading {:.1} / {:.1} MiB",
                            bytes as f64 / MIB,
                            ARCHIVE_BYTES as f64 / MIB,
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
        if pack.job.is_none() {
            match status {
                PackStatus::Missing => {
                    ui.label("Not installed");
                }
                PackStatus::Incomplete => {
                    ui.colored_label(egui_colors::ACCENT_GOLD, "Installation incomplete");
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
                        if et_primary_button(ui, "INSTALL & ENABLE", size).clicked() {
                            pack.start_install(home);
                        }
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
