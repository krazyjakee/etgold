use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use bevy::prelude::*;
use etgold_net::ConnectionState;
use zip::ZipArchive;

use super::state::{
    PAK_FILENAME, PackEdit, PackRelease, PackStatus, lock_pack, missing_ok, pack_root, pack_status,
    read_release_from_env,
};
use crate::bridge::ClientGameSession;
use crate::render::TextureCache;
use crate::ui::state::UiScreen;

#[derive(Clone, Copy)]
pub(super) enum InstallProgress {
    Downloading { bytes: u64, total: u64 },
    Verifying,
    Installing,
}

enum InstallUpdate {
    Progress(InstallProgress),
    Finished(io::Result<()>),
}

pub(super) struct InstallJob {
    home: PathBuf,
    rx: Mutex<mpsc::Receiver<InstallUpdate>>,
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) progress: InstallProgress,
}

impl Drop for InstallJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Shared installation state for onboarding and Options for the unified HD texture & PBR pack.
#[derive(Resource, Default)]
pub struct HdTextures {
    pub(super) job: Option<InstallJob>,
    pub(super) pending_edit: Option<(PathBuf, PackEdit)>,
    pub(super) error: Option<String>,
}

impl HdTextures {
    pub(in crate::ui) fn is_busy(&self) -> bool {
        self.job.is_some() || self.pending_edit.is_some()
    }

    pub(in crate::ui) fn is_cancelling(&self) -> bool {
        self.job
            .as_ref()
            .is_some_and(|job| job.cancel.load(Ordering::Relaxed))
    }

    pub(in crate::ui) fn request_edit(&mut self, home: &Path, edit: PackEdit) {
        self.error = None;
        self.pending_edit = Some((home.to_path_buf(), edit));
    }

    pub(in crate::ui) fn start_install(&mut self, home: &Path) {
        if self.is_busy() {
            return;
        }
        let Some((release, allow_local_http)) = read_release_from_env() else {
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
                let result = install_pack(
                    &worker_home,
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
                Err(err) => self.report_error("Could not install HD texture & PBR pack", &err),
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

pub(super) fn check_pack_length(advertised: Option<u64>, expected: u64) -> io::Result<()> {
    if let Some(bytes) = advertised
        && bytes != expected
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "The mirror offers {bytes} bytes, but this build expects {expected}. \
                 Check for an ETGold update or skip the pack for now."
            ),
        ));
    }
    Ok(())
}

pub(super) fn copy_exact(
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
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("Download ended after {bytes} of {size} bytes. Please retry."),
        ));
    }
    output.sync_all()
}

fn install_pack(
    home: &Path,
    release: &PackRelease,
    allow_local_http: bool,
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
        download_and_verify(
            &staging,
            PAK_FILENAME,
            release,
            allow_local_http,
            cancel,
            tx,
        )?;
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
    let mut response = agent
        .get(&release.url)
        .header("Accept-Encoding", "identity")
        .call()
        .map_err(io::Error::other)?;
    if !response.status().is_success() {
        return Err(io::Error::other(format!(
            "Texture pack host returned {}",
            response.status()
        )));
    }
    // A complete response for another release can be hundreds of MiB. Reject it up front.
    let advertised = response
        .headers()
        .get("content-length")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    check_pack_length(advertised, release.bytes)?;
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

pub(in crate::ui) fn can_manage(screen: UiScreen, session: Option<&ClientGameSession>) -> bool {
    !crate::diagnostics::session_active(screen)
        && session
            .and_then(|session| session.net.as_ref())
            .is_none_or(|net| net.state() == ConnectionState::Disconnected)
}

pub(in crate::ui) fn update_hd_textures_system(
    mut commands: Commands,
    mut pack: ResMut<HdTextures>,
    screen: Res<State<UiScreen>>,
    mut session: Option<ResMut<ClientGameSession>>,
    mut texture_cache: Option<ResMut<TextureCache>>,
) {
    if pack.job.is_some() {
        pack.poll_install();
    }
    if !can_manage(*screen.get(), session.as_deref()) {
        return;
    }

    if pack.job.is_none()
        && let Some((home, edit)) = pack.pending_edit.take()
    {
        let was_enabled = pack_status(&home) == PackStatus::Enabled;
        // Release the mounted archive and cached PBR sidecar handles before removing the files.
        let remove_after_reload = was_enabled && matches!(edit, PackEdit::Remove);
        let current_edit = if remove_after_reload {
            PackEdit::Disable
        } else {
            edit
        };
        let result = current_edit.apply(&home);
        if let Err(err) = &result {
            pack.report_error("Could not update HD texture & PBR pack", err);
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
                    cache.configure_visual_lab(false, None);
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
}
