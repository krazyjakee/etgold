//! First-Launch W:ET Game Data Discovery & Setup Wizard (Issue #34), including the optional
//! import of an existing ET / ET:Legacy `etkey` player identity (Issue #58) and the player
//! profile step (Issue #85): profile name, player name with a live colour-code preview, and
//! mouse settings, saved as the first profile (`profiles/<name>/etconfig.cfg`).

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
use crate::config::{ConfigState, DEFAULT_GAME, StartupCommands};
use crate::profile;
use crate::ui::state::{CvarStore, EtDataPathConfirmedEvent, UiScreen};
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_ingame_frame, et_primary_button, et_subwindow,
    et_subwindow_with_header, et_titlebar, monospace_quake_colored,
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

    // Also allow the user to select `.../etmain` directly.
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

/// Returns standard Linux, Windows, and macOS Wolfenstein: Enemy Territory / ET:Legacy install
/// paths to probe during first-launch auto-detection.
#[must_use]
pub fn candidate_et_data_dirs(home_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = Vec::new();

    if let Some(home) = home_dir {
        // Linux & Unix standard paths
        paths.push(home.join("etlegacy"));
        paths.push(home.join(".etlegacy"));
        paths.push(home.join(".etwolf"));
        paths.push(home.join(".local/share/etlegacy"));
        // macOS standard paths
        paths.push(home.join("Library/Application Support/etlegacy"));
        paths.push(home.join("Library/Application Support/Wolfenstein ET"));
        // Windows user profile paths
        paths.push(home.join("Documents").join("ETLegacy"));
    }

    // System-wide Linux paths
    paths.push(PathBuf::from("/usr/share/games/et"));
    paths.push(PathBuf::from("/usr/share/games/etlegacy"));
    paths.push(PathBuf::from("/usr/local/games/enemy-territory"));
    paths.push(PathBuf::from("/opt/enemy-territory"));

    // System-wide Windows paths
    paths.push(PathBuf::from(
        r"C:\Program Files (x86)\Wolfenstein - Enemy Territory",
    ));
    paths.push(PathBuf::from(r"C:\Program Files\ETLegacy"));
    paths.push(PathBuf::from(r"C:\Program Files (x86)\ETLegacy"));

    // System-wide macOS paths
    paths.push(PathBuf::from(
        "/Applications/ETLegacy/ETLegacy.app/Contents/Resources",
    ));
    paths.push(PathBuf::from("/Applications/Wolfenstein ET"));

    paths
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
        dirs.push(home.join(".etwolf"));
        dirs.push(home.join("Library/Application Support/etlegacy"));
        dirs.push(home.join("Library/Application Support/Wolfenstein ET"));
        dirs.push(home.join("Documents").join("ETLegacy"));
        dirs.push(home.join("etlegacy"));
    }
    // Vanilla Windows installs keep the key next to the game data.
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

/// State backing the first-launch W:ET data directory wizard.
#[derive(Resource, Debug, Clone, Default)]
pub struct WizardState {
    /// Detected candidate installations on the host machine.
    pub detected: Vec<EtDataValidation>,
    /// Manual path input box.
    pub manual_path: String,
    /// Live validation result for [`Self::manual_path`].
    pub manual_validation: Option<EtDataValidation>,
    /// Optional status feedback message.
    pub status_message: String,
    /// Existing `etkey` identities found on this machine.
    pub etkey_candidates: Vec<EtKeyCandidate>,
    /// Index into [`Self::etkey_candidates`] to import; `None` generates a new identity.
    pub etkey_import: Option<usize>,
    /// Player profile step (#85), filled from the cvars when the wizard first shows.
    pub identity: Option<WizardIdentity>,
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
            sensitivity: cvars.get_f32("sensitivity").unwrap_or(2.5),
            invert_mouse: cvars.get_f32("m_pitch").is_some_and(|p| p < 0.0),
        }
    }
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

    /// Re-scans all standard OS install locations.
    pub fn rescan(&mut self) {
        self.rescan_for_home(&default_etgold_home_path());
    }

    /// Re-scans all standard OS install locations using `home_path` for `etkey` checks.
    pub fn rescan_for_home(&mut self, home_path: &Path) {
        let home_dir = current_home_dir();
        let candidates = candidate_et_data_dirs(home_dir.as_deref());
        self.detected = detect_et_data_dirs(&candidates);
        self.etkey_candidates =
            detect_etkeys(&candidate_etkey_paths(home_dir.as_deref(), &self.detected));
        self.etkey_import = self.offers_etkey_import_in(home_path).then_some(0);
        if let Some(first_valid) = self.detected.iter().find(|v| v.is_valid()) {
            self.manual_path = first_valid.base_path.display().to_string();
            self.manual_validation = Some(first_valid.clone());
            self.status_message = format!(
                "Found valid W:ET data at {}",
                first_valid.base_path.display()
            );
        } else {
            self.status_message =
                "No complete W:ET installation found automatically. Enter a folder containing etmain/pak0.pk3, pak1.pk3, and pak2.pk3."
                    .to_owned();
        }
    }
}

/// Data directory supplied on the command line (`--et-dir`) or via
/// `ETGOLD_ET_DIR`. When present, the startup wizard scan neither auto-detects
/// nor re-confirms a data path, because the launcher mounts it directly.
#[derive(Resource, Debug, Clone)]
pub struct LaunchDataDirOverride(pub PathBuf);

/// Runs at startup to scan standard OS paths and enter [`UiScreen::FirstLaunchWizard`] if no valid
/// W:ET installation is configured yet, or opens the initial profile creation prompt when a data
/// directory override is supplied but `fs_homepath` has no player profiles yet.
#[allow(clippy::too_many_arguments)]
pub fn init_wizard_scan_system(
    mut wizard: ResMut<WizardState>,
    mut cvars: ResMut<CvarStore>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut confirmed_writer: MessageWriter<EtDataPathConfirmedEvent>,
    launch_override: Option<Res<LaunchDataDirOverride>>,
    startup: Option<Res<StartupCommands>>,
    mut profile_manager: Option<ResMut<profile::ProfileManagerState>>,
    mut config_state: Option<ResMut<ConfigState>>,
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
        // The launcher already mounts this directory; record its paths.
        let _ = cvars.0.set("fs_basepath", &dir.0.display().to_string());
        let _ = cvars.0.set("fs_homepath", &home_path.display().to_string());
        apply_player_identity(&mut cvars.0, &home_path, None);
        next_screen.set(UiScreen::MainMenu);
        if should_prompt_initial_profile(
            &home_path,
            &fs_game,
            startup.as_deref(),
            is_screenshot,
        ) {
            if let Some(mut pm) = profile_manager {
                pm.open_initial_create(&cvars.0);
            }
            if let Some(mut cfg) = config_state {
                cfg.set_awaiting_initial_profile(true);
            }
        }
        return;
    }

    wizard.rescan_for_home(&home_path);

    // First launch with an importable identity or without a player profile: show the wizard
    // so the player can choose.
    if wizard.offers_etkey_import_in(&home_path)
        || should_prompt_initial_profile(&home_path, &fs_game, startup.as_deref(), is_screenshot)
    {
        let _ = cvars.0.set("fs_homepath", &home_path.display().to_string());
        next_screen.set(UiScreen::FirstLaunchWizard);
        return;
    }

    if let Some(valid) = wizard.detected.iter().find(|v| v.is_valid()).cloned() {
        let base_str = valid.base_path.display().to_string();
        let _ = cvars.0.set("fs_basepath", &base_str);
        let _ = cvars.0.set("fs_homepath", &home_path.display().to_string());
        confirmed_writer.write(EtDataPathConfirmedEvent(VfsConfig::new(
            valid.base_path,
            home_path.clone(),
            fs_game,
        )));
        apply_player_identity(&mut cvars.0, &home_path, None);
        next_screen.set(UiScreen::MainMenu);
    } else {
        let _ = cvars.0.set("fs_homepath", &home_path.display().to_string());
        next_screen.set(UiScreen::FirstLaunchWizard);
    }
}

/// Default writable `fs_homepath` for ETGold (`~/.etgold`).
pub fn default_etgold_home_path() -> PathBuf {
    current_home_dir()
        .map(|h| h.join(".etgold"))
        .unwrap_or_else(|| PathBuf::from(".etgold"))
}

/// Renders the First-Launch W:ET Data Setup Wizard when [`UiScreen::FirstLaunchWizard`] is active.
pub fn render_first_launch_wizard_system(
    mut contexts: EguiContexts,
    screen: Res<State<UiScreen>>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut wizard: ResMut<WizardState>,
    mut cvars: ResMut<CvarStore>,
    mut confirmed_writer: MessageWriter<EtDataPathConfirmedEvent>,
) {
    if *screen.get() != UiScreen::FirstLaunchWizard {
        return;
    }

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    let mut chosen_valid: Option<PathBuf> = None;
    let mut skipped = false;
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

    egui::Window::new("ETGOLD SETUP WIZARD — GAME DATA FOLDER")
        .id(egui::Id::new("etgold_setup_wizard"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .default_size([660.0, 480.0])
        .show(ctx, |ui| {
            et_titlebar(ui, "ETGOLD SETUP WIZARD — GAME DATA FOLDER", |_| {});
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new("LOCATE WOLFENSTEIN: ENEMY TERRITORY DATA FILES")
                    .strong()
                    .size(14.0)
                    .color(egui_colors::ACCENT_GOLD),
            );
            ui.label(
                egui::RichText::new(
                    "ETGold requires the free official W:ET base archives (etmain/pak0.pk3, pak1.pk3, pak2.pk3) from an existing Wolfenstein: Enemy Territory or ET:Legacy installation.",
                )
                .size(12.0)
                .color(egui_colors::TEXT_MUTED),
            );
            ui.add_space(6.0);

            let mut rescan = false;
            et_subwindow_with_header(
                ui,
                "DETECTED INSTALLATIONS",
                |ui| {
                    if et_button(ui, "RESCAN", egui::vec2(76.0, 17.0)).clicked() {
                        rescan = true;
                    }
                },
                |ui| {
                    if wizard.detected.is_empty() {
                        ui.label(
                            egui::RichText::new(
                                "No existing W:ET / ET:Legacy folders found in standard Linux, Windows, or macOS locations.",
                            )
                            .color(egui_colors::TEXT_MUTED),
                        );
                    } else {
                        egui::ScrollArea::vertical()
                            .max_height(120.0)
                            .show(ui, |ui| {
                                let detected = wizard.detected.clone();
                                for entry in &detected {
                                    ui.horizontal(|ui| {
                                        let (badge, color) = if entry.is_valid() {
                                            ("✓ VALID", egui_colors::ACCENT_COMPATIBLE)
                                        } else {
                                            ("✖ INCOMPLETE", egui_colors::ACCENT_CRIMSON)
                                        };
                                        ui.label(
                                            egui::RichText::new(badge)
                                                .monospace()
                                                .strong()
                                                .color(color),
                                        );
                                        ui.label(
                                            egui::RichText::new(
                                                entry.base_path.display().to_string(),
                                            )
                                            .monospace(),
                                        );
                                        if entry.is_valid()
                                            && et_button(ui, "SELECT", egui::vec2(68.0, 20.0))
                                                .clicked()
                                        {
                                            wizard.manual_path =
                                                entry.base_path.display().to_string();
                                            wizard.manual_validation = Some(entry.clone());
                                        }
                                    });
                                }
                            });
                    }
                },
            );
            if rescan {
                wizard.rescan_for_home(&home_path);
            }

            ui.add_space(6.0);
            et_subwindow(ui, "MANUAL INSTALLATION PATH", |ui| {
                ui.horizontal(|ui| {
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut wizard.manual_path)
                            .desired_width(460.0)
                            .hint_text("/usr/share/games/et  or  ~/etlegacy"),
                    );
                    if edit.changed()
                        || et_button(ui, "VALIDATE", egui::vec2(88.0, 22.0)).clicked()
                    {
                        let path = PathBuf::from(wizard.manual_path.trim());
                        wizard.manual_validation = Some(validate_et_data_dir(&path));
                    }
                });

                if let Some(val) = &wizard.manual_validation {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label("Required paks:");
                        for &pak in &REQUIRED_ET_PAKS {
                            let found = val.found_paks.iter().any(|p| p == pak);
                            let (icon, col) = if found {
                                ("✓", egui_colors::ACCENT_COMPATIBLE)
                            } else {
                                ("✖", egui_colors::ACCENT_CRIMSON)
                            };
                            ui.label(
                                egui::RichText::new(format!("{icon} {pak}"))
                                    .monospace()
                                    .color(col),
                            );
                        }
                    });
                    if !val.is_valid() {
                        ui.label(
                            egui::RichText::new(format!(
                                "Missing {} in {}",
                                val.missing_paks.join(", "),
                                val.etmain_dir.display()
                            ))
                            .size(12.0)
                            .color(egui_colors::ACCENT_CRIMSON),
                        );
                    }
                }
            });

            if !wizard.etkey_candidates.is_empty() {
                ui.add_space(6.0);
                et_subwindow(ui, "PLAYER IDENTITY (ETKEY)", |ui| {
                    if wizard.offers_etkey_import_in(&home_path) {
                        ui.label(
                            egui::RichText::new(
                                "Import your existing etkey to keep the same GUID (XP save, stats, admin levels) on servers.",
                            )
                            .size(12.0)
                            .color(egui_colors::TEXT_MUTED),
                        );
                        let candidates = wizard.etkey_candidates.clone();
                        for (i, cand) in candidates.iter().enumerate() {
                            let label =
                                format!("Import {}  (GUID {})", cand.path.display(), cand.guid);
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
            }

            if let Some(identity) = wizard.identity.as_mut() {
                ui.add_space(6.0);
                et_subwindow(ui, "PLAYER PROFILE", |ui| {
                    render_identity_step(ui, identity);
                });
            }

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let can_confirm = wizard
                    .manual_validation
                    .as_ref()
                    .is_some_and(EtDataValidation::is_valid);

                if ui
                    .add_enabled_ui(can_confirm, |ui| {
                        et_primary_button(ui, "USE SELECTED DATA FOLDER", egui::vec2(220.0, 26.0))
                    })
                    .inner
                    .clicked()
                    && let Some(val) = &wizard.manual_validation
                {
                    chosen_valid = Some(val.base_path.clone());
                }

                if et_cancel_button(ui, "SKIP TO MAIN MENU (LIMITED)", egui::vec2(220.0, 26.0))
                    .clicked()
                {
                    skipped = true;
                }
            });
        });

    if chosen_valid.is_some() || skipped {
        let import = wizard.selected_etkey().map(Path::to_path_buf);
        apply_player_identity(&mut cvars.0, &home_path, import.as_deref());
    }

    if let Some(base_path) = chosen_valid {
        let _ = cvars.0.set("fs_basepath", &base_path.display().to_string());
        let _ = cvars.0.set("fs_homepath", &home_path.display().to_string());
        if let Some(identity) = &wizard.identity {
            apply_wizard_profile(&mut cvars.0, identity);
        }
        confirmed_writer.write(EtDataPathConfirmedEvent(VfsConfig::new(
            base_path, home_path, fs_game,
        )));
        next_screen.set(UiScreen::MainMenu);
    } else if skipped {
        let _ = cvars.0.set("fs_homepath", &home_path.display().to_string());
        if let Some(identity) = &wizard.identity {
            apply_wizard_profile(&mut cvars.0, identity);
        }
        next_screen.set(UiScreen::MainMenu);
    }
}

/// The #85 first-launch step: profile, player name (with colour preview) and mouse.
fn render_identity_step(ui: &mut egui::Ui, identity: &mut WizardIdentity) {
    egui::Grid::new("wizard_identity")
        .num_columns(2)
        .show(ui, |ui| {
            ui.label("Profile:");
            ui.add(
                egui::TextEdit::singleline(&mut identity.profile_name)
                    .desired_width(220.0)
                    .hint_text("profile folder name"),
            );
            ui.end_row();
            ui.label("Player name:");
            ui.add(
                egui::TextEdit::singleline(&mut identity.player_name)
                    .desired_width(220.0)
                    .hint_text("^1E^7T^4Player (Quake colour codes)"),
            );
            ui.end_row();
            ui.label("Preview:");
            monospace_quake_colored(ui, &identity.player_name, 16.0);
            ui.end_row();
            ui.label("Mouse sensitivity:");
            ui.add(egui::Slider::new(&mut identity.sensitivity, 0.1..=20.0));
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

        // `detect_et_data_dirs` skips nonexistent paths and sorts valid installs first.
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

        // Selecting `etmain/` directly also resolves parent base_path cleanly.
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
        // A truncated key elsewhere is ignored.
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

        // Without an import, a fresh home generates its own identity.
        let other_home = root.join(".etgold2");
        let other = finalize_player_identity(&mut CvarRegistry::new(), &other_home, None).unwrap();
        assert_eq!(other.len(), 32);
        assert_ne!(other, guid);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn candidate_paths_include_linux_windows_and_macos_standards() {
        let home = PathBuf::from("/home/tester");
        let candidates = candidate_et_data_dirs(Some(&home));
        assert!(candidates.contains(&home.join("etlegacy")));
        assert!(candidates.contains(&home.join(".etlegacy")));
        assert!(candidates.contains(&PathBuf::from("/usr/share/games/et")));
        assert!(candidates.contains(&home.join("Library/Application Support/etlegacy")));
        assert!(candidates.contains(&PathBuf::from(
            r"C:\Program Files (x86)\Wolfenstein - Enemy Territory"
        )));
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
    fn initial_profile_prompt_triggers_with_launch_data_dir_override() {
        let home = unique_temp_dir("override_prompt");
        let et_dir = unique_temp_dir("override_data");

        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .add_message::<EtDataPathConfirmedEvent>()
            .init_resource::<WizardState>()
            .init_resource::<CvarStore>()
            .init_resource::<profile::ProfileManagerState>()
            .init_resource::<ConfigState>()
            .insert_resource(LaunchDataDirOverride(et_dir.clone()))
            .insert_resource(StartupCommands {
                lines: vec![format!("set fs_homepath {}", home.display())],
            })
            .add_systems(Startup, init_wizard_scan_system);
        app.update();

        let pm = app.world().resource::<profile::ProfileManagerState>();
        assert!(
            pm.is_initial_create_open(),
            "empty fs_homepath must prompt for initial profile even with LaunchDataDirOverride"
        );
        let draft = pm.initial_create.as_ref().unwrap();
        assert_eq!(draft.player_name, "ETPlayer");
        assert_eq!(draft.profile_name, "ETPlayer");

        let cfg = app.world().resource::<ConfigState>();
        assert!(cfg.is_awaiting_initial_profile());
        assert!(
            profile::list_profiles(&home.join(DEFAULT_GAME)).is_empty(),
            "must not silently auto-create default profile"
        );

        let _ = fs::remove_dir_all(&home);
        let _ = fs::remove_dir_all(&et_dir);
    }

    #[test]
    fn initial_profile_prompt_respects_screenshot_explicit_profile_and_existing_profiles() {
        let home = unique_temp_dir("prompt_rules");
        let empty_startup = StartupCommands::default();

        assert!(should_prompt_initial_profile(
            &home,
            DEFAULT_GAME,
            Some(&empty_startup),
            false
        ));
        assert!(!should_prompt_initial_profile(
            &home,
            DEFAULT_GAME,
            Some(&empty_startup),
            true
        ));

        let explicit = StartupCommands {
            lines: vec!["set cl_profile Custom".to_owned()],
        };
        assert!(!should_prompt_initial_profile(
            &home,
            DEFAULT_GAME,
            Some(&explicit),
            false
        ));

        profile::create_profile(&home.join(DEFAULT_GAME), "Existing").unwrap();
        assert!(!should_prompt_initial_profile(
            &home,
            DEFAULT_GAME,
            Some(&empty_startup),
            false
        ));
        let _ = fs::remove_dir_all(&home);
    }
}
