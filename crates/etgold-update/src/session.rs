//! The update state machine the client drives (after `w2-client`'s `menu/update.rs`): one
//! background worker at a time writes the [`Phase`]; the UI reads a copy each frame.
use crate::install::{self, Environment, Install, Target};
use crate::{Releases, Version};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Where an update stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Checking,
    /// No newer release; the newest one seen (`None`: nothing is published yet).
    UpToDate(Option<Version>),
    /// The check could not happen or failed; says why.
    Unavailable(String),
    /// A newer release, and how this copy would install it.
    Available {
        version: Version,
        install: Install,
    },
    Downloading {
        version: Version,
        install: Install,
        done: u64,
        total: Option<u64>,
    },
    /// The new release replaced this copy; restart to run it.
    ReadyToRestart {
        version: Version,
        exe: PathBuf,
    },
    /// The verified installer waits to be run.
    InstallerReady {
        version: Version,
        path: PathBuf,
        all_users: bool,
    },
    Failed {
        version: Version,
        install: Install,
        message: String,
    },
}

impl Phase {
    /// The newer release this phase is about.
    #[must_use]
    pub fn version(&self) -> Option<Version> {
        match self {
            Self::Available { version, .. }
            | Self::Downloading { version, .. }
            | Self::ReadyToRestart { version, .. }
            | Self::InstallerReady { version, .. }
            | Self::Failed { version, .. } => Some(*version),
            Self::Idle | Self::Checking | Self::UpToDate(_) | Self::Unavailable(_) => None,
        }
    }

    /// A worker is running.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Checking | Self::Downloading { .. })
    }

    /// An applied update waits for the restart or installer that finishes it.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        matches!(
            self,
            Self::ReadyToRestart { .. } | Self::InstallerReady { .. }
        )
    }
}

fn publish(shared: &Mutex<Phase>, phase: Phase) {
    if let Ok(mut current) = shared.lock() {
        *current = phase;
    }
}

/// Checks for, downloads and applies updates on background threads.
#[derive(Debug)]
pub struct Updater {
    shared: Arc<Mutex<Phase>>,
    cancel: Arc<AtomicBool>,
    releases: Releases,
    current: Option<Version>,
    exe: Option<PathBuf>,
    environment: Environment,
}

impl Updater {
    /// Updates for this running copy (`current_version` is `CARGO_PKG_VERSION`).
    #[must_use]
    pub fn new(releases: Releases, current_version: &str) -> Self {
        Self {
            shared: Arc::default(),
            cancel: Arc::default(),
            releases,
            current: Version::parse(current_version),
            exe: std::env::current_exe().ok(),
            environment: Environment::current(),
        }
    }

    /// Plan and install for `exe` on a described machine instead of the running copy.
    #[must_use]
    pub fn with_install_context(mut self, exe: PathBuf, environment: Environment) -> Self {
        self.exe = Some(exe);
        self.environment = environment;
        self
    }

    /// The release source.
    #[must_use]
    pub fn releases(&self) -> &Releases {
        &self.releases
    }

    /// Switch the release source (e.g. `com_updatefeed` changed). Ignored while a worker runs.
    pub fn set_releases(&mut self, releases: Releases) {
        if !self.phase().is_busy() {
            self.releases = releases;
        }
    }

    /// The running copy's version.
    #[must_use]
    pub fn current(&self) -> Option<Version> {
        self.current
    }

    /// The executable that would be replaced.
    #[must_use]
    pub fn exe(&self) -> Option<&Path> {
        self.exe.as_deref()
    }

    /// A copy of the current phase.
    #[must_use]
    pub fn phase(&self) -> Phase {
        self.shared
            .lock()
            .map(|phase| phase.clone())
            .unwrap_or_default()
    }

    /// The release page to send players to: the offered release's, else the newest release.
    #[must_use]
    pub fn release_page(&self) -> String {
        match self.phase().version() {
            Some(version) => self.releases.page(version),
            None => self.releases.latest_page(),
        }
    }

    fn spawn(&self, work: impl FnOnce(&Mutex<Phase>) -> Phase + Send + 'static) {
        let shared = Arc::clone(&self.shared);
        let spawned = std::thread::Builder::new()
            .name("etgold-update".to_owned())
            .spawn(move || {
                let phase = work(&shared);
                publish(&shared, phase);
            });
        if let Err(error) = spawned {
            publish(
                &self.shared,
                Phase::Unavailable(format!("Could not start the update worker: {error}")),
            );
        }
    }

    /// Look for a newer release in the background. `false` when a worker is already running or
    /// an applied update waits for its restart.
    pub fn check(&self) -> bool {
        let phase = self.phase();
        if phase.is_busy() || phase.is_ready() {
            return false;
        }
        publish(&self.shared, Phase::Checking);
        let releases = self.releases.clone();
        let current = self.current;
        let exe = self.exe.clone();
        let environment = self.environment.clone();
        self.spawn(move |_| look(&releases, current, exe.as_deref(), &environment));
        true
    }

    /// Download, verify and apply the offered release in the background. `false` unless a
    /// release is offered (or failed) and this copy can install it itself.
    pub fn download(&self) -> bool {
        let (Phase::Available { version, install }
        | Phase::Failed {
            version, install, ..
        }) = self.phase()
        else {
            return false;
        };
        let Some(exe) = self.exe.clone() else {
            return false;
        };
        if !install.is_automatic() {
            return false;
        }
        self.cancel.store(false, Ordering::Relaxed);
        publish(
            &self.shared,
            Phase::Downloading {
                version,
                install: install.clone(),
                done: 0,
                total: None,
            },
        );
        let releases = self.releases.clone();
        let cancel = Arc::clone(&self.cancel);
        self.spawn(move |shared| {
            let mut progress = |done, total| {
                publish(
                    shared,
                    Phase::Downloading {
                        version,
                        install: install.clone(),
                        done,
                        total,
                    },
                );
            };
            let result = apply(&releases, version, &install, &exe, &mut progress, &cancel);
            result.unwrap_or_else(|message| Phase::Failed {
                version,
                install,
                message,
            })
        });
        true
    }

    /// Stop a running download; it ends as [`Phase::Failed`] with [`crate::CANCELLED`].
    pub fn cancel(&self) -> bool {
        let downloading = matches!(self.phase(), Phase::Downloading { .. });
        if downloading {
            self.cancel.store(true, Ordering::Relaxed);
        }
        downloading
    }

    /// Finish an applied update: start the updated copy, or the verified installer. On `Ok` the
    /// caller must quit at once.
    pub fn finish(&self) -> Result<(), String> {
        match self.phase() {
            Phase::ReadyToRestart { exe, .. } => install::restart(&exe),
            Phase::InstallerReady {
                version,
                path,
                all_users,
            } => install::run_installer(&path, all_users).inspect_err(|message| {
                publish(
                    &self.shared,
                    Phase::Failed {
                        version,
                        install: Install::Installer { all_users },
                        message: message.clone(),
                    },
                );
            }),
            _ => Err("No update is ready to finish.".to_owned()),
        }
    }
}

/// Is a newer release out, and how would this copy install it?
fn look(
    releases: &Releases,
    current: Option<Version>,
    exe: Option<&Path>,
    environment: &Environment,
) -> Phase {
    match releases.latest() {
        Ok(Some(version)) if current.is_none_or(|current| version > current) => {
            let install = exe.map_or_else(
                || Install::Manual("Could not find the running ETGold.".to_owned()),
                |exe| install::plan_in(exe, environment),
            );
            Phase::Available { version, install }
        }
        Ok(latest) => Phase::UpToDate(latest),
        Err(error) => Phase::Unavailable(error),
    }
}

/// Download, verify and apply `version` the way `install` says.
fn apply(
    releases: &Releases,
    version: Version,
    install: &Install,
    exe: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>),
    cancel: &AtomicBool,
) -> Result<Phase, String> {
    match install {
        Install::InPlace(target) => {
            let platform = releases.platform().ok_or(crate::NO_PLATFORM)?;
            let extracted = releases.download_and_extract(version, progress, cancel)?;
            if cancel.load(Ordering::Relaxed) {
                return Err(crate::CANCELLED.to_owned());
            }
            install::install_extracted(target, extracted.root(), extracted.entries(), platform)?;
            let exe = match target {
                Target::Portable(exe) | Target::UserLocal { exe, .. } => exe.clone(),
                Target::Bundle(_) => exe.to_path_buf(),
            };
            Ok(Phase::ReadyToRestart { version, exe })
        }
        Install::Installer { all_users } => releases
            .download_installer(version, progress, cancel)
            .map(|path| Phase::InstallerReady {
                version,
                path,
                all_users: *all_users,
            }),
        Install::Manual(reason) => Err(reason.clone()),
    }
}
