//! First-Launch In-App Onboarding: Official W:ET EULA Acceptance, Verified PK3 Asset
//! Downloader, Player Identity (`etkey`) & Initial Profile Setup.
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
    ETKEY_GAME_DIR, ETPRO_GUID_CVAR, N_GUID_CVAR, SIL_GUID_CVAR, derive_etpro_guid, ensure_cl_guid,
    etkey_path, import_etkey, load_or_generate_nitmod_guid, load_or_generate_silent_guid,
    read_etkey_guid, register_mod_guid,
};
use etgold_vfs::VfsConfig;

use crate::cmd::home_game_dir;
use crate::config::{DEFAULT_GAME, StartupCommands};
use crate::input::ControlScheme;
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
    egui_colors, et_box_frame, et_button, et_cancel_button, et_ingame_frame, et_primary_button,
    et_progress_bar, et_subwindow, et_titlebar, monospace_quake_colored,
};

mod view;

pub use view::render_first_launch_wizard_system;

/// Official Wolfenstein: Enemy Territory base game archives required inside `etmain/`.
pub const REQUIRED_ET_PAKS: [&str; 3] = ["pak0.pk3", "pak1.pk3", "pak2.pk3"];

/// Result of validating a candidate W:ET / ET:Legacy base installation directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EtDataValidation {
    /// Resolved base installation directory (parent of `etmain/`).
    pub base_path: PathBuf,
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

/// Resolves the current user's home directory from `HOME` / `USERPROFILE`.
#[must_use]
pub fn current_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// OS-native writable `fs_homepath` resolver (keeps a pre-existing legacy `~/.etgold`).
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
    let guid = ensure_cl_guid(cvars, home_path)?;
    // Also persist and register community-mod GUIDs (`sil_guid`, `n_guid`, `etpro_guid`) under
    // `home_path` so silEnT / N!tmod / ETPro servers receive stable identity without extra setup.
    if let Ok(sil) = load_or_generate_silent_guid(home_path) {
        let _ = register_mod_guid(cvars, SIL_GUID_CVAR, &sil);
    }
    if let Ok(nit) = load_or_generate_nitmod_guid(home_path) {
        let _ = register_mod_guid(cvars, N_GUID_CVAR, &nit);
    }
    if let Ok(raw_key) = std::fs::read(etkey_path(home_path))
        && let Some(etpro) = derive_etpro_guid(&raw_key)
    {
        let _ = register_mod_guid(cvars, ETPRO_GUID_CVAR, &etpro);
    }
    Ok(guid)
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

/// Step within the multi-step in-app first-run onboarding wizard.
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
    /// Player name, color preview, optional `etkey` import, mouse and control scheme.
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

/// Profile, player name, mouse settings and control scheme chosen in the wizard.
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
    /// Keyboard preset written into the new profile's binds.
    pub control_scheme: ControlScheme,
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
            control_scheme: ControlScheme::default(),
        }
    }
}

/// State backing the first-run in-app onboarding & official asset setup wizard.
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
    /// Background PK3 downloader while on [`OnboardingStep::DownloadAssets`].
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
    /// Player profile step, filled from the cvars when the wizard first shows.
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
        &identity.control_scheme.bind_cfg_lines(),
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
        let _ = cvars
            .0
            .force_set("fs_basepath", &dir.0.display().to_string());
        let _ = cvars
            .0
            .force_set("fs_homepath", &home_path.display().to_string());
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
        let _ = cvars
            .0
            .force_set("fs_homepath", &home_path.display().to_string());
        next_screen.set(UiScreen::FirstLaunchWizard);
        return;
    }

    if let Some(base_path) = wizard.resolved_base_path.clone() {
        let base_str = base_path.display().to_string();
        let _ = cvars.0.force_set("fs_basepath", &base_str);
        let _ = cvars
            .0
            .force_set("fs_homepath", &home_path.display().to_string());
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
        let _ = cvars
            .0
            .force_set("fs_homepath", &home_path.display().to_string());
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
    let _ = cvars.force_set("fs_homepath", &home_path.display().to_string());
    if let Some(base_path) = &wizard.resolved_base_path {
        let _ = cvars.force_set("fs_basepath", &base_path.display().to_string());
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

#[cfg(test)]
mod tests;
