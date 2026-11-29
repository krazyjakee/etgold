//! First-Launch In-App Onboarding: Official W:ET EULA Acceptance, Verified PK3 Asset
//! Downloader, Player Identity (`etkey`) & Initial Profile Setup (Issues #34, #58, #85, #135).
//!
//! Players never need a manual folder picker: on first run, ETGold presents a branded multi-step
//! onboarding flow modeled on the ET:Legacy installer:
//!
//! 1. **Welcome** — detects existing W:ET / ET:Legacy / Steam / GOG / Flatpak data if present,
//!    or prepares a seamless official asset download.
//! 2. **License Agreement** — displays the official id Software Wolfenstein: Enemy Territory EULA
//!    requiring explicit user acceptance before any asset download begins.
//! 3. **Official Game Assets** — downloads `pak0.pk3`, `pak1.pk3`, and `pak2.pk3` on a background
//!    thread with live progress/speed/ETA, cryptographic SHA-256 verification, and atomic install
//!    into `<fs_homepath>/etmain/`.
//! 4. **HD Textures** — offers the optional ETGold AI HD texture pack.
//! 5. **Player Profile** — configures player name (with live Quake color-code preview), optional
//!    existing `etkey` import, and mouse settings, then mounts the VFS and enters the Main Menu
//!    without restarting the client.

use std::path::{Path, PathBuf};

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cvar::CvarRegistry;
use etgold_net::NetError;
use etgold_net::etkey::{
    ETKEY_GAME_DIR, ensure_cl_guid, etkey_path, import_etkey, read_etkey_guid,
};
use etgold_vfs::VfsConfig;

use crate::cmd::home_game_dir;
use crate::config::{DEFAULT_GAME, StartupCommands};
use crate::profile;
use crate::ui::asset_downloader::{
    DownloadProgress, DownloadStage, DownloadUpdate, OFFICIAL_WET_EULA_TEXT,
    OfficialAssetDownloader, format_bytes, format_eta, is_eula_accepted, official_wet_pak_specs,
    record_eula_accepted,
};
use crate::ui::brand;
use crate::ui::hd_textures::{self, HdTextures, PackEdit, PackStatus};
use crate::ui::state::{CvarStore, EtDataPathConfirmedEvent, UiScreen};
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_ingame_frame, et_primary_button, et_progress_bar,
    et_subwindow, et_titlebar, monospace_quake_colored,
};

/// Official Wolfenstein: Enemy Territory base game archives required inside `etmain/`.
pub const REQUIRED_ET_PAKS: [&str; 3] = ["pak0.pk3", "pak1.pk3", "pak2.pk3"];

/// Result of validating a candidate W:ET / ET:Legacy base installation directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EtDataValidation {
    /// Resolved base installation directory (parent of `etmain/`).
    pub base_path: PathBuf,
    /// Resolved `etmain/` subdirectory inspected for required `.pk3` files.
    pub etmain_dir: PathBuf,
    /// Required `.pk3` files found (canonical lowercase names).
    pub found_paks: Vec<String>,
    /// Required `.pk3` files missing (canonical lowercase names).
    pub missing_paks: Vec<String>,
}

impl EtDataValidation {
    /// Returns `true` when all three core official archives (`pak0.pk3`, `pak1.pk3`, `pak2.pk3`)
    /// are present in `etmain/`.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.missing_paks.is_empty() && self.found_paks.len() == REQUIRED_ET_PAKS.len()
    }
}

/// Validates a candidate directory for `etmain/{pak0.pk3, pak1.pk3, pak2.pk3}`.
///
/// Accepts either the base installation folder (containing `etmain/`) or the `etmain/` folder
/// itself, and matches archive filenames ASCII case-insensitively.
#[must_use]
pub fn validate_et_data_dir(input_dir: &Path) -> EtDataValidation {
    let (base_path, etmain_dir) = resolve_base_and_etmain(input_dir);

    let mut found_paks = Vec::new();
    let mut missing_paks = Vec::new();

    let present_lower: Vec<String> = std::fs::read_dir(&etmain_dir)
        .ok()
        .into_iter()
        .flat_map(|rd| rd.filter_map(Result::ok))
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| entry.file_name().to_str().map(str::to_ascii_lowercase))
        .collect();

    for &required in &REQUIRED_ET_PAKS {
        if present_lower.iter().any(|name| name == required) {
            found_paks.push(required.to_owned());
        } else {
            missing_paks.push(required.to_owned());
        }
    }

    EtDataValidation {
        base_path,
        etmain_dir,
        found_paks,
        missing_paks,
    }
}

fn resolve_base_and_etmain(dir: &Path) -> (PathBuf, PathBuf) {
    let direct_etmain = dir.join("etmain");
    if direct_etmain.is_dir() {
        return (dir.to_path_buf(), direct_etmain);
    }

    if dir
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("etmain"))
        && let Some(parent) = dir.parent()
    {
        return (parent.to_path_buf(), dir.to_path_buf());
    }

    (dir.to_path_buf(), direct_etmain)
}

/// Returns standard Linux, Windows, and macOS Wolfenstein: Enemy Territory, ET:Legacy, Steam,
/// GOG, Flatpak, and portable sibling install paths to probe during first-launch auto-detection.
#[must_use]
pub fn candidate_et_data_dirs(home_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = Vec::new();

    // Portable sibling `etmain/` next to the running `etgold` executable.
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        paths.push(exe_dir.to_path_buf());
    }

    if let Some(home) = home_dir {
        // ETGold's own writable data directory (previously downloaded official PK3s).
        paths.push(home.join(".local/share/etgold"));
        paths.push(home.join(".etgold"));
        paths.push(home.join("Library/Application Support/ETGold"));

        // Linux & Unix standard paths (ET:Legacy, vanilla W:ET, Flatpak, Steam)
        paths.push(home.join("etlegacy"));
        paths.push(home.join(".etlegacy"));
        paths.push(home.join(".etwolf"));
        paths.push(home.join(".local/share/etlegacy"));
        paths.push(home.join(".var/app/com.etlegacy.ETLegacy/data/etlegacy"));
        paths.push(home.join(".local/share/Steam/steamapps/common/Wolfenstein Enemy Territory"));
        paths.push(home.join(".steam/steam/steamapps/common/Wolfenstein Enemy Territory"));

        // macOS standard paths (ET:Legacy, vanilla W:ET, Steam)
        paths.push(home.join("Library/Application Support/etlegacy"));
        paths.push(home.join("Library/Application Support/Wolfenstein ET"));
        paths.push(home.join(
            "Library/Application Support/Steam/steamapps/common/Wolfenstein Enemy Territory",
        ));

        // Windows user profile paths
        paths.push(home.join("Documents").join("ETLegacy"));
    }

    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        paths.push(PathBuf::from(local_app_data).join("ETGold"));
    }

    // System-wide Linux paths
    paths.push(PathBuf::from("/usr/share/games/et"));
    paths.push(PathBuf::from("/usr/share/games/etlegacy"));
    paths.push(PathBuf::from("/usr/local/games/enemy-territory"));
    paths.push(PathBuf::from("/opt/enemy-territory"));

    // System-wide Windows paths (vanilla, ET:Legacy, Steam, GOG)
    paths.push(PathBuf::from(
        r"C:\Program Files (x86)\Wolfenstein - Enemy Territory",
    ));
    paths.push(PathBuf::from(r"C:\Program Files\ETLegacy"));
    paths.push(PathBuf::from(r"C:\Program Files (x86)\ETLegacy"));
    paths.push(PathBuf::from(
        r"C:\Program Files (x86)\Steam\steamapps\common\Wolfenstein Enemy Territory",
    ));
    paths.push(PathBuf::from(r"C:\GOG Games\Wolfenstein - Enemy Territory"));

    // System-wide macOS paths
    paths.push(PathBuf::from(
        "/Applications/ETLegacy/ETLegacy.app/Contents/Resources",
    ));
    paths.push(PathBuf::from("/Applications/Wolfenstein ET"));

    // Deduplicate while preserving priority order.
    let mut deduped = Vec::with_capacity(paths.len());
    for p in paths {
        if !deduped.contains(&p) {
            deduped.push(p);
        }
    }
    deduped
}

/// Scans `candidates` for existing directories and returns their [`EtDataValidation`] summaries,
/// sorted with valid complete installations first.
#[must_use]
pub fn detect_et_data_dirs(candidates: &[PathBuf]) -> Vec<EtDataValidation> {
    let mut results: Vec<EtDataValidation> = candidates
        .iter()
        .filter(|path| path.is_dir())
        .map(|path| validate_et_data_dir(path))
        .collect();

    results.sort_by_key(|v| (!v.is_valid(), v.missing_paks.len()));
    results
}

/// Resolves the current user's home directory from standard environment variables (`HOME` / `USERPROFILE`).
#[must_use]
pub fn current_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// Pure OS-native writable `fs_homepath` resolver (preserving legacy `~/.etgold` if it already exists).
#[must_use]
pub fn resolve_default_home_path(
    target_os: &str,
    home: Option<&Path>,
    xdg_data_home: Option<&Path>,
    local_app_data: Option<&Path>,
    exists: impl Fn(&Path) -> bool,
) -> PathBuf {
    if let Some(h) = home {
        let legacy = h.join(".etgold");
        if exists(&legacy) {
            return legacy;
        }
    }

    match target_os {
        "windows" => local_app_data
            .map(|d| d.join("ETGold"))
            .or_else(|| home.map(|h| h.join("AppData").join("Local").join("ETGold")))
            .unwrap_or_else(|| PathBuf::from(".etgold")),
        "macos" => home
            .map(|h| h.join("Library/Application Support/ETGold"))
            .unwrap_or_else(|| PathBuf::from(".etgold")),
        _ => xdg_data_home
            .filter(|p| !p.as_os_str().is_empty())
            .map(|d| d.join("etgold"))
            .or_else(|| home.map(|h| h.join(".local/share/etgold")))
            .unwrap_or_else(|| PathBuf::from(".etgold")),
    }
}

/// Default writable `fs_homepath` for ETGold using OS conventions (with automatic preservation of
/// existing `~/.etgold` directories).
#[must_use]
pub fn default_etgold_home_path() -> PathBuf {
    let home = current_home_dir();
    let xdg = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let local_app = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    resolve_default_home_path(
        std::env::consts::OS,
        home.as_deref(),
        xdg.as_deref(),
        local_app.as_deref(),
        |p| p.is_dir(),
    )
}

/// An existing ET / ET:Legacy `etkey` found on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EtKeyCandidate {
    /// Path of the `etkey` file.
    pub path: PathBuf,
    /// `cl_guid` the key produces.
    pub guid: String,
}

/// Standard ET / ET:Legacy homepath and install locations that may hold an `etmain/etkey`.
#[must_use]
pub fn candidate_etkey_paths(
    home_dir: Option<&Path>,
    installs: &[EtDataValidation],
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = home_dir {
        dirs.push(home.join(".etlegacy"));
        dirs.push(home.join(".local/share/etlegacy"));
        dirs.push(home.join(".var/app/com.etlegacy.ETLegacy/data/etlegacy"));
        dirs.push(home.join(".etwolf"));
        dirs.push(home.join("Library/Application Support/etlegacy"));
        dirs.push(home.join("Library/Application Support/Wolfenstein ET"));
        dirs.push(home.join("Documents").join("ETLegacy"));
        dirs.push(home.join("etlegacy"));
    }
    dirs.extend(installs.iter().map(|v| v.base_path.clone()));

    let mut paths: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        let path = etkey_path(&dir);
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

/// Returns the valid `etkey` files among `paths`, skipping duplicates of the same identity.
#[must_use]
pub fn detect_etkeys(paths: &[PathBuf]) -> Vec<EtKeyCandidate> {
    let mut found: Vec<EtKeyCandidate> = Vec::new();
    for path in paths {
        if let Some(guid) = read_etkey_guid(path)
            && !found.iter().any(|c| c.guid == guid)
        {
            found.push(EtKeyCandidate {
                path: path.clone(),
                guid,
            });
        }
    }
    found
}

/// Sets up the player identity in `home_path`: imports `import` as the ETGold `etkey` when ETGold
/// has none yet, otherwise keeps/generates the local key; then registers the ROM `cl_guid`.
pub fn finalize_player_identity(
    cvars: &mut CvarRegistry,
    home_path: &Path,
    import: Option<&Path>,
) -> Result<String, NetError> {
    if let Some(source) = import
        && !etkey_path(home_path).is_file()
    {
        import_etkey(source, home_path, false)?;
    }
    ensure_cl_guid(cvars, home_path)
}

fn apply_player_identity(cvars: &mut CvarRegistry, home_path: &Path, import: Option<&Path>) {
    match finalize_player_identity(cvars, home_path, import) {
        Ok(guid) => info!(
            %guid,
            "cl_guid set from {}",
            home_path.join(ETKEY_GAME_DIR).display()
        ),
        Err(err) => warn!("Failed to set up etkey / cl_guid: {err}"),
    }
}

/// Step within the multi-step in-app first-run onboarding wizard (#135).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnboardingStep {
    /// Branded welcome & instant detection of existing W:ET installs.
    #[default]
    Welcome,
    /// Official id Software Wolfenstein: Enemy Territory EULA review & acceptance gate.
    LicenseAgreement,
    /// Live official PK3 download, SHA-256 verification, and atomic install.
    DownloadAssets,
    /// Optional ETGold AI HD texture pack.
    HdTextures,
    /// Player name, color preview, optional `etkey` import, and mouse setup.
    ProfileSetup,
}

impl OnboardingStep {
    const fn index(self) -> usize {
        match self {
            Self::Welcome => 0,
            Self::LicenseAgreement => 1,
            Self::DownloadAssets => 2,
            Self::HdTextures => 3,
            Self::ProfileSetup => 4,
        }
    }
}

/// Profile, player name and mouse settings chosen in the wizard.
#[derive(Debug, Clone, PartialEq)]
pub struct WizardIdentity {
    /// Profile folder name (sanitized on save).
    pub profile_name: String,
    /// `name` with Quake colour codes.
    pub player_name: String,
    /// `sensitivity`.
    pub sensitivity: f32,
    /// Negative `m_pitch`.
    pub invert_mouse: bool,
}

impl WizardIdentity {
    /// Defaults from the current cvars.
    #[must_use]
    pub fn from_cvars(cvars: &CvarRegistry) -> Self {
        let player_name = cvars
            .get_str("name")
            .filter(|n| !n.trim().is_empty())
            .unwrap_or("ETPlayer")
            .to_owned();
        Self {
            profile_name: profile::sanitize_profile_name(&player_name)
                .unwrap_or_else(|| "ETPlayer".to_owned()),
            player_name,
            sensitivity: cvars
                .get_f32("sensitivity")
                .unwrap_or(crate::input::DEFAULT_SENSITIVITY),
            invert_mouse: cvars.get_f32("m_pitch").is_some_and(|p| p < 0.0),
        }
    }
}

/// State backing the first-run in-app onboarding & official asset setup wizard (#135).
#[derive(Resource, Debug, Default)]
pub struct WizardState {
    /// Active onboarding step.
    pub step: OnboardingStep,
    /// Detected candidate installations on the host machine.
    pub detected: Vec<EtDataValidation>,
    /// Valid base data path chosen via auto-detection or freshly downloaded into `fs_homepath`.
    pub resolved_base_path: Option<PathBuf>,
    /// Whether the player explicitly ticked the W:ET EULA consent checkbox.
    pub eula_checked: bool,
    /// Active background official PK3 downloader handle (when on [`OnboardingStep::DownloadAssets`]).
    pub downloader: Option<OfficialAssetDownloader>,
    /// Latest progress snapshot from [`Self::downloader`].
    pub download_progress: Option<DownloadProgress>,
    /// User-readable download error message (if a download failed).
    pub download_error: Option<String>,
    /// Whether the player opted out of the optional HD textures.
    pub skip_hd_textures: bool,
    /// Desired pack state while waiting to continue to profile setup.
    pub hd_textures_pending: Option<bool>,
    /// Optional status feedback message.
    pub status_message: String,
    /// Existing `etkey` identities found on this machine.
    pub etkey_candidates: Vec<EtKeyCandidate>,
    /// Index into [`Self::etkey_candidates`] to import; `None` generates a new identity.
    pub etkey_import: Option<usize>,
    /// Player profile step (#85), filled from the cvars when the wizard first shows.
    pub identity: Option<WizardIdentity>,
}

/// `true` when no player profile exists yet in `home_path` for `game` (a first launch).
#[must_use]
pub fn needs_first_profile(home_path: &Path, game: &str) -> bool {
    profile::list_profiles(&home_path.join(game)).is_empty()
}

/// Returns `true` when the process was launched in automated `--screenshot` capture mode.
#[must_use]
pub fn is_screenshot_launch() -> bool {
    std::env::args_os().any(|arg| arg == "--screenshot")
}

/// Returns `true` when the client should prompt for initial profile/name setup (matching
/// ET:Legacy `ui/profile_create_initial.menu`): `fs_homepath/<fs_game>/profiles/` has no
/// profiles yet, and neither `--screenshot` nor an explicit `+set cl_profile` was supplied.
#[must_use]
pub fn should_prompt_initial_profile(
    home_path: &Path,
    fs_game: &str,
    startup: Option<&StartupCommands>,
    is_screenshot: bool,
) -> bool {
    if is_screenshot {
        return false;
    }
    if startup
        .and_then(|s| s.variable("cl_profile"))
        .and_then(|p| profile::sanitize_profile_name(&p))
        .is_some()
    {
        return false;
    }
    needs_first_profile(home_path, fs_game)
}

/// Creates the wizard's profile in `fs_homepath/<fs_game>/` and applies its cvars.
fn apply_wizard_profile(cvars: &mut CvarRegistry, identity: &WizardIdentity) {
    let game_dir =
        home_game_dir(cvars).unwrap_or_else(|| default_etgold_home_path().join("etmain"));
    match profile::create_profile_with_settings(
        &game_dir,
        &identity.profile_name,
        &identity.player_name,
        identity.sensitivity,
        identity.invert_mouse,
    ) {
        Ok(name) => {
            info!(profile = %name, "Created player profile");
            let _ = cvars.force_set("cl_profile", &name);
            let _ = cvars.set("name", &identity.player_name);
            let _ = cvars.set_f32("sensitivity", identity.sensitivity);
            let pitch = if identity.invert_mouse { -0.022 } else { 0.022 };
            let _ = cvars.set_f32("m_pitch", pitch);
        }
        Err(err) => warn!("Couldn't create the player profile: {err}"),
    }
}

impl WizardState {
    /// `true` when an existing identity could be imported and ETGold has no `etkey` yet.
    #[must_use]
    pub fn offers_etkey_import(&self) -> bool {
        self.offers_etkey_import_in(&default_etgold_home_path())
    }

    /// `true` when an existing identity could be imported into `home_path` (no `etkey` there yet).
    #[must_use]
    pub fn offers_etkey_import_in(&self, home_path: &Path) -> bool {
        !self.etkey_candidates.is_empty() && !etkey_path(home_path).is_file()
    }

    /// Path of the `etkey` selected for import, if any.
    #[must_use]
    pub fn selected_etkey(&self) -> Option<&Path> {
        self.etkey_import
            .and_then(|i| self.etkey_candidates.get(i))
            .map(|c| c.path.as_path())
    }

    /// Returns the first complete valid detected installation, if any.
    #[must_use]
    pub fn first_valid_detected(&self) -> Option<&EtDataValidation> {
        self.detected.iter().find(|v| v.is_valid())
    }

    /// Re-scans all standard OS install locations.
    pub fn rescan(&mut self) {
        self.rescan_for_home(&default_etgold_home_path());
    }

    /// Re-scans all standard OS install locations using `home_path` for `etkey` & EULA checks.
    pub fn rescan_for_home(&mut self, home_path: &Path) {
        let home_dir = current_home_dir();
        let mut candidates = candidate_et_data_dirs(home_dir.as_deref());
        // Always check `home_path` first (where in-app downloads are installed).
        if !candidates.iter().any(|p| p == home_path) {
            candidates.insert(0, home_path.to_path_buf());
        }
        self.detected = detect_et_data_dirs(&candidates);
        self.etkey_candidates =
            detect_etkeys(&candidate_etkey_paths(home_dir.as_deref(), &self.detected));
        self.etkey_import = self.offers_etkey_import_in(home_path).then_some(0);
        self.eula_checked = is_eula_accepted(home_path);

        if let Some(first_valid) = self.detected.iter().find(|v| v.is_valid()).cloned() {
            self.resolved_base_path = Some(first_valid.base_path.clone());
            self.status_message = format!(
                "Found valid Wolfenstein: Enemy Territory data at {}",
                first_valid.base_path.display()
            );
        } else {
            self.resolved_base_path = None;
            self.status_message =
                "Accept the official license agreement to download the free Wolfenstein: Enemy Territory game archives."
                    .to_owned();
        }
    }

    /// Begins the verified official PK3 download into `home_path/etmain/` after EULA acceptance.
    pub fn begin_official_download(&mut self, home_path: &Path) {
        if let Err(err) = record_eula_accepted(home_path) {
            warn!("Could not persist EULA acceptance marker: {err}");
        }
        self.download_error = None;
        self.download_progress = None;
        self.step = OnboardingStep::DownloadAssets;
        self.downloader = Some(OfficialAssetDownloader::start_official(
            home_path.to_path_buf(),
        ));
    }

    /// Polls the active background download and advances to [`OnboardingStep::HdTextures`] on
    /// verified completion. Returns `true` if the download finished cleanly on this call.
    pub fn poll_download(&mut self) -> bool {
        let Some(dl) = self.downloader.as_ref() else {
            return false;
        };
        let updates = dl.poll();
        let mut finished_ok = false;
        let mut stop_downloader = false;
        for update in updates {
            match update {
                DownloadUpdate::Progress(p) => {
                    self.download_progress = Some(p);
                }
                DownloadUpdate::Completed { base_path } => {
                    self.resolved_base_path = Some(base_path);
                    self.download_error = None;
                    self.step = OnboardingStep::HdTextures;
                    finished_ok = true;
                    stop_downloader = true;
                }
                DownloadUpdate::Cancelled => {
                    self.download_error = Some("Download cancelled.".to_owned());
                    self.download_progress = None;
                    stop_downloader = true;
                }
                DownloadUpdate::Failed(msg) => {
                    self.download_error = Some(msg);
                    stop_downloader = true;
                }
            }
        }
        if stop_downloader {
            self.downloader = None;
        }
        finished_ok
    }

    /// Cancels an active download and returns to the license step.
    pub fn cancel_download(&mut self) {
        if let Some(dl) = self.downloader.take() {
            dl.cancel();
        }
        self.download_progress = None;
        self.download_error = None;
        self.step = OnboardingStep::LicenseAgreement;
    }
}

/// Data directory supplied on the command line (`--et-dir`) or via
/// `ETGOLD_ET_DIR`. When present, the startup wizard scan neither auto-detects
/// nor re-confirms a data path, because the launcher mounts it directly.
#[derive(Resource, Debug, Clone)]
pub struct LaunchDataDirOverride(pub PathBuf);

/// Runs at startup to scan standard OS paths and enter [`UiScreen::FirstLaunchWizard`] if no valid
/// W:ET installation is configured yet, or when first-run setup is needed.
pub fn init_wizard_scan_system(
    mut wizard: ResMut<WizardState>,
    mut cvars: ResMut<CvarStore>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut confirmed_writer: MessageWriter<EtDataPathConfirmedEvent>,
    launch_override: Option<Res<LaunchDataDirOverride>>,
    startup: Option<Res<StartupCommands>>,
) {
    let home_path = startup
        .as_deref()
        .map(|s| s.home_path(default_etgold_home_path))
        .unwrap_or_else(default_etgold_home_path);
    let fs_game = startup
        .as_deref()
        .map(StartupCommands::fs_game)
        .unwrap_or_else(|| DEFAULT_GAME.to_owned());
    let is_screenshot = is_screenshot_launch();

    if let Some(dir) = launch_override {
        let _ = cvars.0.set("fs_basepath", &dir.0.display().to_string());
        let _ = cvars.0.set("fs_homepath", &home_path.display().to_string());
        if should_prompt_initial_profile(&home_path, &fs_game, startup.as_deref(), is_screenshot) {
            wizard.resolved_base_path = Some(dir.0.clone());
            wizard.step = OnboardingStep::HdTextures;
            next_screen.set(UiScreen::FirstLaunchWizard);
            return;
        }
        apply_player_identity(&mut cvars.0, &home_path, None);
        next_screen.set(UiScreen::MainMenu);
        return;
    }

    wizard.rescan_for_home(&home_path);

    // First launch without a valid install, with an importable identity, or without a profile:
    // show the polished in-app onboarding flow.
    if wizard.resolved_base_path.is_none()
        || wizard.offers_etkey_import_in(&home_path)
        || should_prompt_initial_profile(&home_path, &fs_game, startup.as_deref(), is_screenshot)
    {
        let _ = cvars.0.set("fs_homepath", &home_path.display().to_string());
        next_screen.set(UiScreen::FirstLaunchWizard);
        return;
    }

    if let Some(base_path) = wizard.resolved_base_path.clone() {
        let base_str = base_path.display().to_string();
        let _ = cvars.0.set("fs_basepath", &base_str);
        let _ = cvars.0.set("fs_homepath", &home_path.display().to_string());
        let base_game = cvars
            .0
            .get_str("fs_basegame")
            .unwrap_or_default()
            .to_owned();
        confirmed_writer.write(EtDataPathConfirmedEvent(
            VfsConfig::new(base_path, home_path.clone(), fs_game).with_base_game(base_game),
        ));
        apply_player_identity(&mut cvars.0, &home_path, None);
        next_screen.set(UiScreen::MainMenu);
    } else {
        let _ = cvars.0.set("fs_homepath", &home_path.display().to_string());
        next_screen.set(UiScreen::FirstLaunchWizard);
    }
}

/// Finalizes onboarding: writes `fs_basepath` / `fs_homepath`, creates the player profile and
/// `etkey` identity, emits [`EtDataPathConfirmedEvent`] to mount the VFS live, and switches to
/// [`UiScreen::MainMenu`].
pub fn complete_onboarding(
    wizard: &WizardState,
    cvars: &mut CvarRegistry,
    home_path: &Path,
    fs_game: &str,
    confirmed_writer: &mut MessageWriter<EtDataPathConfirmedEvent>,
    next_screen: &mut NextState<UiScreen>,
) {
    let import = wizard.selected_etkey().map(Path::to_path_buf);
    apply_player_identity(cvars, home_path, import.as_deref());
    let _ = cvars.set("fs_homepath", &home_path.display().to_string());
    if let Some(base_path) = &wizard.resolved_base_path {
        let _ = cvars.set("fs_basepath", &base_path.display().to_string());
    }
    if let Some(identity) = &wizard.identity {
        apply_wizard_profile(cvars, identity);
    }
    if let Some(base_path) = wizard.resolved_base_path.clone() {
        let base_game = cvars.get_str("fs_basegame").unwrap_or_default().to_owned();
        confirmed_writer.write(EtDataPathConfirmedEvent(
            VfsConfig::new(base_path, home_path.to_path_buf(), fs_game.to_owned())
                .with_base_game(base_game),
        ));
    }
    next_screen.set(UiScreen::MainMenu);
}

/// Renders the polished, multi-step first-run onboarding wizard when [`UiScreen::FirstLaunchWizard`]
/// is active.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn render_first_launch_wizard_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut wizard: ResMut<WizardState>,
    mut hd_textures: ResMut<HdTextures>,
    mut cvars: ResMut<CvarStore>,
    mut confirmed_writer: MessageWriter<EtDataPathConfirmedEvent>,
    mut emblem_tex: Local<Option<egui::TextureHandle>>,
) {
    if *screen.get() != UiScreen::FirstLaunchWizard {
        return;
    }

    // Advance background download state every frame.
    wizard.poll_download();

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    if wizard.downloader.is_some() {
        ctx.request_repaint_after(std::time::Duration::from_millis(80));
    }

    if wizard.identity.is_none() {
        wizard.identity = Some(WizardIdentity::from_cvars(&cvars.0));
    }
    let home_path = cvars
        .0
        .get_str("fs_homepath")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_etgold_home_path);
    let fs_game = cvars
        .0
        .get_str("fs_game")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_GAME)
        .to_owned();

    let viewport = ctx.content_rect();
    let win_w = (viewport.width() - 48.0).clamp(560.0, 740.0);
    let win_h = (viewport.height() - 48.0).clamp(440.0, 580.0);

    let mut finish_now = false;
    let mut start_download = false;
    let mut cancel_download = false;
    let mut use_detected: Option<PathBuf> = None;

    let emblem_id = brand::egui_emblem_texture(ctx, &mut emblem_tex).map(|t| t.id());

    egui::Window::new("ETGOLD FIRST-RUN SETUP")
        .id(egui::Id::new("etgold_setup_wizard"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .fixed_size([win_w, win_h])
        .show(ctx, |ui| {
            et_titlebar(ui, "ETGOLD — FIRST-RUN SETUP", |ui| {
                ui.label(
                    egui::RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                        .size(11.0)
                        .color(egui_colors::TEXT_MUTED),
                );
            });
            ui.add_space(8.0);

            // Branded header banner
            ui.horizontal(|ui| {
                if let Some(tex_id) = emblem_id {
                    ui.image((tex_id, egui::vec2(40.0, 40.0)));
                    ui.add_space(10.0);
                }
                ui.label(
                    egui::RichText::new("ETGOLD")
                        .size(22.0)
                        .strong()
                        .color(egui_colors::ACCENT_GOLD),
                );
            });
            ui.add_space(8.0);

            render_step_strip(ui, wizard.step);
            ui.add_space(10.0);

            match wizard.step {
                OnboardingStep::Welcome => {
                    render_welcome_step(ui, &mut wizard, &mut use_detected);
                }
                OnboardingStep::LicenseAgreement => {
                    render_eula_step(ui, &mut wizard, &mut start_download);
                }
                OnboardingStep::DownloadAssets => {
                    render_download_step(
                        ui,
                        &wizard,
                        &home_path,
                        &mut start_download,
                        &mut cancel_download,
                    );
                }
                OnboardingStep::HdTextures => {
                    render_hd_textures_step(ui, &mut wizard, &mut hd_textures, &home_path);
                }
                OnboardingStep::ProfileSetup => {
                    render_profile_step(ui, &mut wizard, &home_path, &mut finish_now);
                }
            }
        });

    if let Some(detected_base) = use_detected {
        wizard.resolved_base_path = Some(detected_base);
        wizard.step = OnboardingStep::HdTextures;
    }
    if cancel_download {
        wizard.cancel_download();
    }
    if start_download {
        wizard.begin_official_download(&home_path);
    }
    if finish_now {
        complete_onboarding(
            &wizard,
            &mut cvars.0,
            &home_path,
            &fs_game,
            &mut confirmed_writer,
            &mut next_screen,
        );
    }
}

fn render_step_strip(ui: &mut egui::Ui, active: OnboardingStep) {
    const LABELS: [&str; 5] = [
        "1. WELCOME",
        "2. LICENSE",
        "3. GAME ASSETS",
        "4. HD TEXTURES",
        "5. PROFILE",
    ];
    let cur = active.index();
    egui::Frame::NONE
        .fill(egui_colors::ET_SUBWINDOW_BG)
        .stroke(egui::Stroke::new(1.0, egui_colors::ET_BORDER))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.columns(LABELS.len(), |cols| {
                for (i, label) in LABELS.iter().enumerate() {
                    let (prefix, fg, strong) = if i == cur {
                        ("▶ ", egui_colors::ACCENT_GOLD, true)
                    } else if i < cur {
                        ("✔ ", egui_colors::ACCENT_COMPATIBLE, true)
                    } else {
                        ("", egui_colors::TEXT_MUTED, false)
                    };
                    let mut text = egui::RichText::new(format!("{prefix}{label}"))
                        .size(11.0)
                        .color(fg);
                    if strong {
                        text = text.strong();
                    }
                    cols[i].vertical_centered(|ui| {
                        ui.label(text);
                    });
                }
            });
        });
}

fn render_welcome_step(
    ui: &mut egui::Ui,
    wizard: &mut WizardState,
    use_detected: &mut Option<PathBuf>,
) {
    if let Some(valid) = wizard.first_valid_detected().cloned() {
        et_subwindow(ui, "EXISTING INSTALLATION DETECTED", |ui| {
            ui.label(
                egui::RichText::new(
                    "ETGold uses the free official Wolfenstein: Enemy Territory 2.60b base game files (pak0.pk3, pak1.pk3, pak2.pk3).",
                )
                .size(12.5)
                .color(egui_colors::TEXT_PARCHMENT),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("✔ VERIFIED")
                        .strong()
                        .monospace()
                        .color(egui_colors::ACCENT_COMPATIBLE),
                );
                ui.label(
                    egui::RichText::new(valid.base_path.display().to_string())
                        .monospace()
                        .color(egui_colors::TEXT_PARCHMENT),
                );
            });
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "All three required official archives are already present on this machine.",
                )
                .size(12.0)
                .color(egui_colors::TEXT_MUTED),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if et_primary_button(ui, "USE DETECTED INSTALLATION", egui::vec2(220.0, 28.0))
                    .clicked()
                {
                    *use_detected = Some(valid.base_path);
                }
                ui.add_space(8.0);
                if et_button(ui, "DOWNLOAD FRESH COPY INSTEAD", egui::vec2(220.0, 28.0)).clicked() {
                    wizard.step = OnboardingStep::LicenseAgreement;
                }
            });
        });
    } else {
        et_subwindow(ui, "AUTOMATIC OFFICIAL ASSET SETUP", |ui| {
            ui.label(
                egui::RichText::new(
                    "ETGold uses the free official Wolfenstein: Enemy Territory 2.60b base game files (pak0.pk3, pak1.pk3, pak2.pk3).",
                )
                .size(12.5)
                .color(egui_colors::TEXT_PARCHMENT),
            );
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(
                    "No existing installation was found on this system. Accept the id Software license agreement on the next step to download and verify (SHA-256) the official archives (~218 MB) into your user data folder.",
                )
                .size(12.0)
                .color(egui_colors::TEXT_MUTED),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if et_primary_button(ui, "CONTINUE TO LICENSE AGREEMENT", egui::vec2(250.0, 30.0))
                    .clicked()
                {
                    wizard.step = OnboardingStep::LicenseAgreement;
                }
            });
        });
    }
}

fn render_eula_step(ui: &mut egui::Ui, wizard: &mut WizardState, start_download: &mut bool) {
    et_subwindow(
        ui,
        "WOLFENSTEIN: ENEMY TERRITORY — LICENSE AGREEMENT (EULA)",
        |ui| {
            ui.label(
                egui::RichText::new(
                    "Please review and accept the official id Software Limited Use Software License Agreement before ETGold downloads the official game archives.",
                )
                .size(12.0)
                .color(egui_colors::TEXT_MUTED),
            );
            ui.add_space(6.0);

            egui::Frame::NONE
                .fill(egui_colors::BG_DARK)
                .stroke(egui::Stroke::new(1.0, egui_colors::BORDER_GUNMETAL))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("etgold_eula_scroll")
                        .max_height(210.0)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(OFFICIAL_WET_EULA_TEXT)
                                        .size(11.5)
                                        .color(egui_colors::TEXT_PARCHMENT),
                                )
                                .wrap(),
                            );
                        });
                });

            ui.add_space(10.0);
            ui.checkbox(
                &mut wizard.eula_checked,
                egui::RichText::new(
                    "I have read and agree to the Wolfenstein: Enemy Territory End User License Agreement.",
                )
                .size(12.5)
                .strong()
                .color(egui_colors::TEXT_PARCHMENT),
            );
        },
    );

    ui.add_space(10.0);
    ui.horizontal(|ui| {
        if et_cancel_button(ui, "BACK", egui::vec2(100.0, 28.0)).clicked() {
            wizard.step = OnboardingStep::Welcome;
        }
        ui.add_space(10.0);
        if ui
            .add_enabled_ui(wizard.eula_checked, |ui| {
                et_primary_button(
                    ui,
                    "ACCEPT & DOWNLOAD OFFICIAL FILES (~218 MB)",
                    egui::vec2(330.0, 28.0),
                )
            })
            .inner
            .clicked()
        {
            *start_download = true;
        }
    });
}

fn render_download_step(
    ui: &mut egui::Ui,
    wizard: &WizardState,
    home_path: &Path,
    start_download: &mut bool,
    cancel_download: &mut bool,
) {
    let specs = official_wet_pak_specs();
    et_subwindow(ui, "DOWNLOADING & VERIFYING OFFICIAL GAME ARCHIVES", |ui| {
        ui.label(
            egui::RichText::new(format!(
                "Destination: {}",
                home_path.join("etmain").display()
            ))
            .size(11.5)
            .monospace()
            .color(egui_colors::TEXT_MUTED),
        );
        ui.add_space(8.0);

        if let Some(progress) = &wizard.download_progress {
            let stage_label = match progress.stage {
                DownloadStage::Downloading => "Downloading",
                DownloadStage::Verifying => "Verifying SHA-256",
                DownloadStage::Installing => "Installing",
            };
            let pct = (progress.overall_fraction() * 100.0).clamp(0.0, 100.0);
            ui.label(
                egui::RichText::new(format!(
                    "{stage_label} {} ({}/{}) — {:.1}%",
                    progress.current_file,
                    progress.file_index + 1,
                    progress.file_count,
                    pct
                ))
                .size(13.0)
                .strong()
                .color(egui_colors::ACCENT_GOLD),
            );
            ui.add_space(6.0);

            et_progress_bar(
                ui,
                progress.overall_fraction(),
                20.0,
                format!(
                    "{} / {}",
                    format_bytes(progress.overall_bytes),
                    format_bytes(progress.overall_total)
                ),
            );
            ui.add_space(6.0);

            let speed_txt = if progress.bytes_per_sec > 1.0 {
                format!("{}/s", format_bytes(progress.bytes_per_sec as u64))
            } else {
                "—".to_owned()
            };
            let eta_txt = progress
                .eta_secs()
                .map(format_eta)
                .unwrap_or_else(|| "calculating…".to_owned());
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("Speed: {speed_txt}"))
                        .size(12.0)
                        .monospace()
                        .color(egui_colors::TEXT_PARCHMENT),
                );
                ui.separator();
                ui.label(
                    egui::RichText::new(format!("ETA: {eta_txt}"))
                        .size(12.0)
                        .monospace()
                        .color(egui_colors::TEXT_PARCHMENT),
                );
                ui.separator();
                ui.label(
                    egui::RichText::new("SHA-256 Verified")
                        .size(11.5)
                        .color(egui_colors::ACCENT_COMPATIBLE),
                );
            });
        } else if wizard.downloader.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    egui::RichText::new(
                        "Connecting to official Wolfenstein: Enemy Territory mirror…",
                    )
                    .size(13.0)
                    .color(egui_colors::TEXT_PARCHMENT),
                );
            });
        }

        ui.add_space(10.0);

        // Per-file integrity checklist
        for spec in &specs {
            let done = wizard
                .download_progress
                .as_ref()
                .is_some_and(|p| p.completed_files.iter().any(|f| f == &spec.filename));
            let active = wizard
                .download_progress
                .as_ref()
                .is_some_and(|p| p.current_file == spec.filename && !done);
            let (icon, col) = if done {
                ("✔", egui_colors::ACCENT_COMPATIBLE)
            } else if active {
                ("▶", egui_colors::ACCENT_GOLD)
            } else {
                ("○", egui_colors::TEXT_MUTED)
            };
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(icon).monospace().strong().color(col));
                ui.label(
                    egui::RichText::new(format!(
                        "{}  ({})",
                        spec.filename,
                        format_bytes(spec.expected_bytes)
                    ))
                    .monospace()
                    .size(12.0)
                    .color(col),
                );
            });
        }

        if let Some(err) = &wizard.download_error {
            ui.add_space(10.0);
            egui::Frame::NONE
                .fill(egui::Color32::from_rgba_unmultiplied(0xb8, 0x22, 0x1e, 38))
                .stroke(egui::Stroke::new(1.0, egui_colors::ACCENT_CRIMSON))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(err)
                            .size(12.0)
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                });
        }
    });

    ui.add_space(10.0);
    ui.horizontal(|ui| {
        if wizard.downloader.is_some() {
            if et_cancel_button(ui, "CANCEL DOWNLOAD", egui::vec2(160.0, 28.0)).clicked() {
                *cancel_download = true;
            }
        } else {
            if et_cancel_button(ui, "BACK", egui::vec2(100.0, 28.0)).clicked() {
                *cancel_download = true;
            }
            ui.add_space(8.0);
            if et_primary_button(ui, "RETRY DOWNLOAD", egui::vec2(180.0, 28.0)).clicked() {
                *start_download = true;
            }
        }
    });
}

fn render_hd_textures_step(
    ui: &mut egui::Ui,
    wizard: &mut WizardState,
    pack: &mut HdTextures,
    home: &Path,
) {
    let status = hd_textures::pack_status(home);
    let has_download = hd_textures::has_configured_release();
    if !pack.is_busy()
        && let Some(want_enabled) = wizard.hd_textures_pending.take()
        && want_enabled == (status == PackStatus::Enabled)
    {
        wizard.step = OnboardingStep::ProfileSetup;
        return;
    }

    let can_install_or_toggle =
        has_download || matches!(status, PackStatus::Disabled | PackStatus::Enabled);

    et_subwindow(ui, "OPTIONAL HD TEXTURES", |ui| {
        hd_textures::render_pack_info(ui);
        if can_install_or_toggle {
            ui.add_enabled_ui(!pack.is_busy() || pack.is_cancelling(), |ui| {
                ui.checkbox(&mut wizard.skip_hd_textures, "Skip HD textures");
            });
        } else {
            ui.label(
                "Continue setup to finish creating your profile; you can install the pack later \
                 once hosted.",
            );
        }
        ui.label("You can manage the pack later in Options → System → Graphics.");
        hd_textures::render_install_status(ui, pack);
    });

    ui.add_space(10.0);
    let can_continue = !pack.is_busy()
        || (pack.is_cancelling() && wizard.skip_hd_textures && status != PackStatus::Enabled);
    if can_continue && et_primary_button(ui, "NEXT", egui::vec2(120.0, 28.0)).clicked() {
        if !can_install_or_toggle {
            wizard.hd_textures_pending = None;
            wizard.step = OnboardingStep::ProfileSetup;
            return;
        }
        let want_enabled = !wizard.skip_hd_textures;
        match (want_enabled, status) {
            (true, PackStatus::Missing | PackStatus::Incomplete) => pack.start_install(home),
            (true, PackStatus::Disabled) => pack.request_edit(home, PackEdit::Enable),
            (false, PackStatus::Enabled) => pack.request_edit(home, PackEdit::Disable),
            _ => {
                wizard.hd_textures_pending = None;
                wizard.step = OnboardingStep::ProfileSetup;
                return;
            }
        }
        wizard.hd_textures_pending = Some(want_enabled);
    }
}

fn render_profile_step(
    ui: &mut egui::Ui,
    wizard: &mut WizardState,
    home_path: &Path,
    finish_now: &mut bool,
) {
    if let Some(base) = &wizard.resolved_base_path {
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("✔ GAME ASSETS READY")
                    .monospace()
                    .strong()
                    .color(egui_colors::ACCENT_COMPATIBLE),
            );
            ui.label(
                egui::RichText::new(base.display().to_string())
                    .size(11.5)
                    .monospace()
                    .color(egui_colors::TEXT_MUTED),
            );
        });
        ui.add_space(6.0);
    }

    if !wizard.etkey_candidates.is_empty() {
        et_subwindow(ui, "PLAYER IDENTITY (ETKEY)", |ui| {
            if wizard.offers_etkey_import_in(home_path) {
                ui.label(
                    egui::RichText::new(
                        "Import your existing etkey to preserve your GUID (XP save, stats, admin levels) on servers.",
                    )
                    .size(12.0)
                    .color(egui_colors::TEXT_MUTED),
                );
                let candidates = wizard.etkey_candidates.clone();
                for (i, cand) in candidates.iter().enumerate() {
                    let label = format!("Import {}  (GUID {})", cand.path.display(), cand.guid);
                    ui.radio_value(&mut wizard.etkey_import, Some(i), label);
                }
                ui.radio_value(&mut wizard.etkey_import, None, "Generate a new identity");
            } else {
                ui.label(
                    egui::RichText::new("ETGold already has an etkey; it will be kept.")
                        .size(12.0)
                        .color(egui_colors::TEXT_MUTED),
                );
            }
        });
        ui.add_space(6.0);
    }

    if let Some(identity) = wizard.identity.as_mut() {
        et_subwindow(ui, "PLAYER PROFILE", |ui| {
            render_identity_step(ui, identity);
        });
    }

    let valid_profile = wizard
        .identity
        .as_ref()
        .and_then(|id| profile::sanitize_profile_name(&id.profile_name))
        .is_some();

    ui.add_space(10.0);
    ui.horizontal(|ui| {
        if et_cancel_button(ui, "BACK", egui::vec2(100.0, 28.0)).clicked() {
            wizard.step = OnboardingStep::HdTextures;
        }
        ui.add_space(10.0);
        if ui
            .add_enabled_ui(valid_profile && wizard.resolved_base_path.is_some(), |ui| {
                et_primary_button(ui, "ENTER ETGOLD", egui::vec2(220.0, 30.0))
            })
            .inner
            .clicked()
        {
            *finish_now = true;
        }
    });
}

/// The #85 first-launch step: profile, player name (with colour preview) and mouse.
fn render_identity_step(ui: &mut egui::Ui, identity: &mut WizardIdentity) {
    egui::Grid::new("wizard_identity")
        .num_columns(2)
        .spacing([12.0, 6.0])
        .show(ui, |ui| {
            ui.label("Profile:");
            ui.add(
                egui::TextEdit::singleline(&mut identity.profile_name)
                    .desired_width(240.0)
                    .hint_text("profile folder name"),
            );
            ui.end_row();
            ui.label("Player name:");
            ui.add(
                egui::TextEdit::singleline(&mut identity.player_name)
                    .desired_width(240.0)
                    .hint_text("^1E^7T^4Player (Quake colour codes)"),
            );
            ui.end_row();
            ui.label("Preview:");
            monospace_quake_colored(ui, &identity.player_name, 16.0);
            ui.end_row();
            ui.label("Mouse sensitivity:");
            ui.add(
                egui::Slider::new(&mut identity.sensitivity, 0.05..=10.0)
                    .logarithmic(true)
                    .fixed_decimals(2)
                    .step_by(0.01)
                    .clamping(egui::SliderClamping::Never),
            );
            ui.end_row();
            ui.label("");
            ui.checkbox(&mut identity.invert_mouse, "Invert mouse");
            ui.end_row();
        });
    if profile::sanitize_profile_name(&identity.profile_name).is_none() {
        ui.label(
            egui::RichText::new("Enter a profile name (letters, digits, _ - .).")
                .size(12.0)
                .color(egui_colors::ACCENT_CRIMSON),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("etgold_wizard_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn detect_et_data_dirs_validates_complete_and_incomplete_installs() {
        let root = unique_temp_dir("detect");
        let valid_install = root.join("etlegacy_good");
        let valid_etmain = valid_install.join("etmain");
        fs::create_dir_all(&valid_etmain).unwrap();
        fs::write(valid_etmain.join("pak0.pk3"), b"pk0").unwrap();
        fs::write(valid_etmain.join("PAK1.PK3"), b"pk1").unwrap();
        fs::write(valid_etmain.join("pak2.pk3"), b"pk2").unwrap();

        let partial_install = root.join("et_partial");
        let partial_etmain = partial_install.join("etmain");
        fs::create_dir_all(&partial_etmain).unwrap();
        fs::write(partial_etmain.join("pak0.pk3"), b"pk0").unwrap();

        let nonexistent = root.join("does_not_exist");

        let detected =
            detect_et_data_dirs(&[partial_install.clone(), nonexistent, valid_install.clone()]);
        assert_eq!(detected.len(), 2);
        assert!(detected[0].is_valid());
        assert_eq!(detected[0].base_path, valid_install);
        assert_eq!(detected[0].found_paks.len(), 3);
        assert!(detected[0].missing_paks.is_empty());

        assert!(!detected[1].is_valid());
        assert_eq!(detected[1].base_path, partial_install);
        assert_eq!(detected[1].found_paks, vec!["pak0.pk3".to_owned()]);
        assert_eq!(
            detected[1].missing_paks,
            vec!["pak1.pk3".to_owned(), "pak2.pk3".to_owned()]
        );

        let direct_etmain_check = validate_et_data_dir(&valid_etmain);
        assert!(direct_etmain_check.is_valid());
        assert_eq!(direct_etmain_check.base_path, valid_install);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn etkey_detection_and_import_keep_identity() {
        let root = unique_temp_dir("etkey");
        let legacy_home = root.join(".etlegacy");
        fs::create_dir_all(legacy_home.join("etmain")).unwrap();
        fs::write(
            legacy_home.join("etmain").join("etkey"),
            b"0000001002201101011230451234",
        )
        .unwrap();
        fs::create_dir_all(root.join(".etwolf").join("etmain")).unwrap();
        fs::write(root.join(".etwolf").join("etmain").join("etkey"), b"short").unwrap();

        let paths = candidate_etkey_paths(Some(&root), &[]);
        assert!(paths.contains(&legacy_home.join("etmain").join("etkey")));
        let found = detect_etkeys(&paths);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].guid, "101C78A2CF5FAAFA3B38855362F6F579");

        let etgold_home = root.join(".etgold");
        let mut cvars = CvarRegistry::new();
        let guid =
            finalize_player_identity(&mut cvars, &etgold_home, Some(&found[0].path)).unwrap();
        assert_eq!(guid, "101C78A2CF5FAAFA3B38855362F6F579");
        assert_eq!(cvars.get_str("cl_guid"), Some(guid.as_str()));

        let other_home = root.join(".etgold2");
        let other = finalize_player_identity(&mut CvarRegistry::new(), &other_home, None).unwrap();
        assert_eq!(other.len(), 32);
        assert_ne!(other, guid);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn candidate_paths_include_linux_windows_macos_steam_gog_and_flatpak() {
        let home = PathBuf::from("/home/tester");
        let candidates = candidate_et_data_dirs(Some(&home));
        assert!(candidates.contains(&home.join("etlegacy")));
        assert!(candidates.contains(&home.join(".etlegacy")));
        assert!(candidates.contains(&home.join(".var/app/com.etlegacy.ETLegacy/data/etlegacy")));
        assert!(candidates.contains(
            &home.join(".local/share/Steam/steamapps/common/Wolfenstein Enemy Territory")
        ));
        assert!(candidates.contains(&PathBuf::from("/usr/share/games/et")));
        assert!(candidates.contains(&home.join("Library/Application Support/etlegacy")));
        assert!(candidates.contains(&PathBuf::from(
            r"C:\Program Files (x86)\Wolfenstein - Enemy Territory"
        )));
        assert!(candidates.contains(&PathBuf::from(
            r"C:\Program Files (x86)\Steam\steamapps\common\Wolfenstein Enemy Territory"
        )));
        assert!(candidates.contains(&PathBuf::from(
            r"C:\GOG Games\Wolfenstein - Enemy Territory"
        )));
    }

    #[test]
    fn os_native_home_path_respects_platform_and_preserves_legacy_dot_etgold() {
        let home = Path::new("/home/alice");
        assert_eq!(
            resolve_default_home_path("linux", Some(home), None, None, |_| false),
            PathBuf::from("/home/alice/.local/share/etgold")
        );
        assert_eq!(
            resolve_default_home_path(
                "linux",
                Some(home),
                Some(Path::new("/data/xdg")),
                None,
                |_| false
            ),
            PathBuf::from("/data/xdg/etgold")
        );
        assert_eq!(
            resolve_default_home_path("macos", Some(home), None, None, |_| false),
            PathBuf::from("/home/alice/Library/Application Support/ETGold")
        );
        assert_eq!(
            resolve_default_home_path(
                "windows",
                Some(Path::new(r"C:\Users\Alice")),
                None,
                Some(Path::new(r"C:\Users\Alice\AppData\Local")),
                |_| false
            ),
            PathBuf::from(r"C:\Users\Alice\AppData\Local").join("ETGold")
        );
        // Existing legacy `~/.etgold` is preserved seamlessly without losing user configs.
        assert_eq!(
            resolve_default_home_path("linux", Some(home), None, None, |p| {
                p == Path::new("/home/alice/.etgold")
            }),
            PathBuf::from("/home/alice/.etgold")
        );
    }

    #[test]
    fn identity_step_creates_first_profile() {
        use etgold_cvar::CvarFlags;
        let home = unique_temp_dir("identity");
        assert!(needs_first_profile(&home, "etmain"));

        let mut cvars = CvarRegistry::new();
        cvars
            .register("name", "^1Rambo", CvarFlags::ARCHIVE)
            .unwrap();
        cvars
            .register_f32("sensitivity", 3.0, CvarFlags::ARCHIVE)
            .unwrap();
        cvars
            .register_f32("m_pitch", 0.022, CvarFlags::ARCHIVE)
            .unwrap();
        cvars
            .register("fs_homepath", home.to_str().unwrap(), CvarFlags::ARCHIVE)
            .unwrap();
        let mut identity = WizardIdentity::from_cvars(&cvars);
        assert_eq!(identity.profile_name, "Rambo");
        assert_eq!(identity.player_name, "^1Rambo");
        assert!(!identity.invert_mouse);

        identity.player_name = "^4Blue^7Fox".to_owned();
        identity.invert_mouse = true;
        apply_wizard_profile(&mut cvars, &identity);
        assert!(!needs_first_profile(&home, "etmain"));
        assert_eq!(cvars.get_str("cl_profile"), Some("Rambo"));
        assert_eq!(cvars.get_str("name"), Some("^4Blue^7Fox"));
        assert!(cvars.get_f32("m_pitch").unwrap() < 0.0);
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn texture_pack_onboarding_triggers_with_launch_data_dir_override() {
        let home = unique_temp_dir("override_prompt");
        let et_dir = unique_temp_dir("override_data");

        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .add_message::<EtDataPathConfirmedEvent>()
            .init_resource::<WizardState>()
            .init_resource::<CvarStore>()
            .insert_resource(LaunchDataDirOverride(et_dir.clone()))
            .insert_resource(StartupCommands {
                lines: vec![format!("set fs_homepath {}", home.display())],
            })
            .add_systems(Startup, init_wizard_scan_system);
        app.update();

        let wizard = app.world().resource::<WizardState>();
        assert_eq!(wizard.step, OnboardingStep::HdTextures);
        assert_eq!(wizard.resolved_base_path.as_deref(), Some(et_dir.as_path()));
        assert_eq!(
            *app.world().resource::<State<UiScreen>>().get(),
            UiScreen::FirstLaunchWizard
        );

        let _ = fs::remove_dir_all(&home);
        let _ = fs::remove_dir_all(&et_dir);
    }
}
