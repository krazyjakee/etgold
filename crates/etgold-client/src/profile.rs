//! ET:Legacy player profiles (#85), after `src/qcommon/common.c` (`Com_Init`, `Com_CheckProfile`,
//! `Com_TrackProfile`) and `src/ui/ui_main.c` (profile create / rename / delete / default).
//!
//! - Each profile is a folder `fs_homepath/<fs_game>/profiles/<name>/` holding its
//!   `etconfig.cfg`, console history ([`HISTORY_FILE`]) and favourites ([`FAVOURITES_FILE`]).
//! - The active profile is `+set cl_profile`, else the one named in
//!   `profiles/defaultprofile.dat` (`cl_defaultProfile`), else the first existing profile, else
//!   [`FALLBACK_PROFILE`] (created on demand, inheriting a pre-profile `etconfig.cfg`).
//! - `profile.pid` holds the running process id. It is removed on a clean exit, so finding one
//!   with another pid at startup means the last session crashed: the player is offered safe
//!   mode (`com_crashed 1`, which keeps `CVAR_UNSAFE` cvars at their defaults while the configs
//!   run). `com_ignorecrash 1` skips the check.
//!
//! [`EtProfilePlugin`] draws the crash prompt and the profile manager window (`profiles`).
//! A panic keeps the `profile.pid` in place and writes a crash log ([`crate::crash`]); the crash
//! prompt links the newest one.

use std::io;
use std::path::{Path, PathBuf};

use bevy::prelude::*;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cvar::{CvarRegistry, strip_colors};

use crate::cmd::{CommandBuffer, LocalCommandEvent, home_game_dir};
use crate::config::{CONFIG_NAME, ConfigState};
use crate::i18n::tr;
use crate::input::KeyBindTable;
use crate::ui::CvarStore;
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_ingame_frame, et_primary_button, et_titlebar,
    monospace_quake_colored,
};

/// Folder under `<fs_game>/` holding the profiles.
pub const PROFILES_DIR: &str = "profiles";
/// Default profile marker (`DEFAULT_PROFILE_DAT`), relative to `<fs_game>/`.
pub const DEFAULT_PROFILE_DAT: &str = "profiles/defaultprofile.dat";
/// Crash detection pid file inside a profile folder.
pub const PID_FILE: &str = "profile.pid";
/// Console history file inside a profile folder (`ETL_CONSOLE_HISTORY_FILE`).
pub const HISTORY_FILE: &str = "etl-history";
/// Server browser favourites file inside a profile folder.
pub const FAVOURITES_FILE: &str = "favourites.dat";
/// Profile used when none exists yet.
pub const FALLBACK_PROFILE: &str = "default";

/// Profile management failures.
#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    /// The name is empty or contains no usable characters.
    #[error("invalid profile name \"{0}\"")]
    InvalidName(String),
    /// A profile with that name already exists.
    #[error("profile \"{0}\" already exists")]
    Exists(String),
    /// No such profile.
    #[error("profile \"{0}\" does not exist")]
    NotFound(String),
    /// The profile is in use by this session.
    #[error("can't {action} the active profile \"{name}\"")]
    Active {
        /// What was refused (`delete`, `rename`).
        action: &'static str,
        /// The active profile.
        name: String,
    },
    /// Filesystem error.
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Turns a player-typed name into a folder name: colour codes stripped, spaces become `_`, and
/// only `A-Z a-z 0-9 _ - .` are kept (no leading `.`). `None` when nothing usable is left.
#[must_use]
pub fn sanitize_profile_name(raw: &str) -> Option<String> {
    let name: String = strip_colors(raw)
        .trim()
        .chars()
        .map(|c| if c.is_whitespace() { '_' } else { c })
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .take(32)
        .collect();
    let name = name.trim_start_matches('.').to_owned();
    (!name.is_empty()).then_some(name)
}

/// `<game_dir>/profiles/<name>`.
#[must_use]
pub fn profile_dir(game_dir: &Path, name: &str) -> PathBuf {
    game_dir.join(PROFILES_DIR).join(name)
}

/// `profiles/<name>/<file>`, relative to `<fs_game>/` (for `exec` and `write_home_file`).
#[must_use]
pub fn profile_rel_path(name: &str, file: &str) -> String {
    format!("{PROFILES_DIR}/{name}/{file}")
}

/// `fs_homepath/<fs_game>/profiles/<cl_profile>/<file>` for the active profile, if any.
/// Other subsystems use this for per-profile files (e.g. [`FAVOURITES_FILE`]).
#[must_use]
pub fn active_profile_file(cvars: &CvarRegistry, file: &str) -> Option<PathBuf> {
    let name = active_profile(cvars)?;
    Some(profile_dir(&home_game_dir(cvars)?, &name).join(file))
}

/// The active profile (`cl_profile`), if set and valid.
#[must_use]
pub fn active_profile(cvars: &CvarRegistry) -> Option<String> {
    cvars.get_str("cl_profile").and_then(sanitize_profile_name)
}

/// Existing profile folders, sorted case-insensitively.
#[must_use]
pub fn list_profiles(game_dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(game_dir.join(PROFILES_DIR)) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| sanitize_profile_name(n).as_deref() == Some(n.as_str()))
        .collect();
    names.sort_by_key(|n| n.to_ascii_lowercase());
    names
}

/// Whether `name` exists (case-insensitive), returning the on-disk spelling.
#[must_use]
pub fn find_profile(game_dir: &Path, name: &str) -> Option<String> {
    list_profiles(game_dir)
        .into_iter()
        .find(|n| n.eq_ignore_ascii_case(name))
}

/// First token of `profiles/defaultprofile.dat`.
#[must_use]
pub fn read_default_profile(game_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(game_dir.join(DEFAULT_PROFILE_DAT)).ok()?;
    etgold_cvar::CmdArgs::tokenize(&text)
        .tokens()
        .first()
        .and_then(|t| sanitize_profile_name(t))
}

/// Writes `profiles/defaultprofile.dat`.
pub fn write_default_profile(game_dir: &Path, name: &str) -> io::Result<()> {
    crate::cmd::write_file_in(game_dir, DEFAULT_PROFILE_DAT, &format!("\"{name}\"")).map(|_| ())
}

/// Picks the profile to load: `requested` (`+set cl_profile`), the default profile, the first
/// existing one, or [`FALLBACK_PROFILE`].
#[must_use]
pub fn resolve_profile(game_dir: &Path, requested: Option<&str>) -> String {
    requested
        .and_then(sanitize_profile_name)
        .or_else(|| read_default_profile(game_dir))
        .map(|n| find_profile(game_dir, &n).unwrap_or(n))
        .or_else(|| list_profiles(game_dir).into_iter().next())
        .unwrap_or_else(|| FALLBACK_PROFILE.to_owned())
}

/// Creates the profile folder. Fails when it already exists.
pub fn create_profile(game_dir: &Path, raw_name: &str) -> Result<String, ProfileError> {
    let name = sanitize_profile_name(raw_name)
        .ok_or_else(|| ProfileError::InvalidName(raw_name.into()))?;
    if let Some(existing) = find_profile(game_dir, &name) {
        return Err(ProfileError::Exists(existing));
    }
    std::fs::create_dir_all(profile_dir(game_dir, &name))?;
    Ok(name)
}

/// Makes sure the folder of `name` exists. A new profile inherits a pre-profile
/// `<fs_game>/etconfig.cfg`, so settings from before profiles existed are kept.
pub fn ensure_profile(game_dir: &Path, name: &str) -> io::Result<PathBuf> {
    let dir = profile_dir(game_dir, name);
    std::fs::create_dir_all(&dir)?;
    let config = dir.join(CONFIG_NAME);
    let legacy = game_dir.join(CONFIG_NAME);
    if !config.exists() && legacy.is_file() {
        std::fs::copy(&legacy, &config)?;
    }
    Ok(dir)
}

/// Creates a profile from the first-launch wizard with its player name and mouse settings.
pub fn create_profile_with_settings(
    game_dir: &Path,
    raw_name: &str,
    player_name: &str,
    sensitivity: f32,
    invert_mouse: bool,
) -> Result<String, ProfileError> {
    let name = match create_profile(game_dir, raw_name) {
        Ok(name) | Err(ProfileError::Exists(name)) => name,
        Err(err) => return Err(err),
    };
    let pitch = if invert_mouse { -0.022 } else { 0.022 };
    let config = format!(
        "{}seta name \"{}\"\nseta sensitivity \"{sensitivity}\"\nseta m_pitch \"{pitch}\"\n",
        crate::cmd::CONFIG_HEADER,
        player_name.replace('"', "'"),
    );
    crate::cmd::write_file_in(game_dir, &profile_rel_path(&name, CONFIG_NAME), &config)?;
    if read_default_profile(game_dir).is_none() {
        write_default_profile(game_dir, &name)?;
    }
    Ok(name)
}

/// Renames a profile (refused for the active one).
pub fn rename_profile(
    game_dir: &Path,
    from: &str,
    to: &str,
    active: Option<&str>,
) -> Result<String, ProfileError> {
    let from = find_profile(game_dir, from).ok_or_else(|| ProfileError::NotFound(from.into()))?;
    if active.is_some_and(|a| a.eq_ignore_ascii_case(&from)) {
        return Err(ProfileError::Active {
            action: "rename",
            name: from,
        });
    }
    let to_name = sanitize_profile_name(to).ok_or_else(|| ProfileError::InvalidName(to.into()))?;
    if !to_name.eq_ignore_ascii_case(&from)
        && let Some(existing) = find_profile(game_dir, &to_name)
    {
        return Err(ProfileError::Exists(existing));
    }
    std::fs::rename(
        profile_dir(game_dir, &from),
        profile_dir(game_dir, &to_name),
    )?;
    if read_default_profile(game_dir).is_some_and(|d| d.eq_ignore_ascii_case(&from)) {
        write_default_profile(game_dir, &to_name)?;
    }
    Ok(to_name)
}

/// Deletes a profile folder. Deleting the active profile is refused.
pub fn delete_profile(
    game_dir: &Path,
    name: &str,
    active: Option<&str>,
) -> Result<String, ProfileError> {
    let name = find_profile(game_dir, name).ok_or_else(|| ProfileError::NotFound(name.into()))?;
    if active.is_some_and(|a| a.eq_ignore_ascii_case(&name)) {
        return Err(ProfileError::Active {
            action: "delete",
            name,
        });
    }
    std::fs::remove_dir_all(profile_dir(game_dir, &name))?;
    if read_default_profile(game_dir).is_some_and(|d| d.eq_ignore_ascii_case(&name)) {
        let _ = std::fs::remove_file(game_dir.join(DEFAULT_PROFILE_DAT));
    }
    Ok(name)
}

/// Outcome of checking a profile's `profile.pid` (`Com_CheckProfile`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PidCheck {
    /// No pid file, or it belongs to this process.
    Clean,
    /// A pid file of another (dead) session: the last run did not exit cleanly.
    Crashed,
}

/// `Com_CheckProfile`: a pid file with a different pid (or unreadable) means a crash, unless
/// it is the process that launched this one as its replacement ([`handoff_pid`]).
#[must_use]
pub fn check_pid(profile_dir: &Path, pid: u32) -> PidCheck {
    check_pid_with_handoff(profile_dir, pid, handoff_pid())
}

/// The pid of the session that restarted into this process (the in-app updater sets
/// [`etgold_update::HANDOFF_PID_ENV`]): it may still be shutting down, so its `profile.pid` is
/// a clean handoff rather than a crash.
#[must_use]
pub fn handoff_pid() -> Option<u32> {
    std::env::var(etgold_update::HANDOFF_PID_ENV)
        .ok()
        .and_then(|v| v.trim().parse().ok())
}

/// [`check_pid`] with an explicit handoff pid.
#[must_use]
pub fn check_pid_with_handoff(profile_dir: &Path, pid: u32, handoff: Option<u32>) -> PidCheck {
    let path = profile_dir.join(PID_FILE);
    match std::fs::read_to_string(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => PidCheck::Clean,
        Ok(text) => match text.trim().parse::<u32>().ok() {
            Some(found) if found == pid || Some(found) == handoff => PidCheck::Clean,
            _ => PidCheck::Crashed,
        },
        Err(_) => PidCheck::Crashed,
    }
}

/// `Sys_WritePIDFile`.
pub fn write_pid(profile_dir: &Path, pid: u32) -> io::Result<()> {
    std::fs::create_dir_all(profile_dir)?;
    std::fs::write(profile_dir.join(PID_FILE), pid.to_string())
}

/// `Sys_RemovePIDFile`: called on a clean exit. A pid file that already names another process
/// (a replacement started by the updater) is left alone, so the exiting session never deletes
/// the new one's crash marker.
pub fn remove_pid(profile_dir: &Path) {
    remove_pid_of(profile_dir, std::process::id());
}

/// [`remove_pid`] for process `pid`.
pub fn remove_pid_of(profile_dir: &Path, pid: u32) {
    let path = profile_dir.join(PID_FILE);
    let other = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| t.trim().parse::<u32>().ok())
        .is_some_and(|found| found != pid);
    if !other {
        let _ = std::fs::remove_file(path);
    }
}

/// Draft values for the initial profile creation prompt (`ui/profile_create_initial.menu`).
#[derive(Debug, Clone, PartialEq)]
pub struct InitialProfileDraft {
    /// Player display name (`name`, supports Quake colour codes).
    pub player_name: String,
    /// Profile folder name (sanitized on save).
    pub profile_name: String,
    /// `true` once the user edits `profile_name` manually; until then it mirrors `player_name`.
    pub profile_name_edited: bool,
    /// Mouse sensitivity (`sensitivity`).
    pub sensitivity: f32,
    /// Negative `m_pitch`.
    pub invert_mouse: bool,
    /// Optional validation or I/O error message.
    pub error: Option<String>,
}

impl InitialProfileDraft {
    /// Initializes the prompt from current cvars (defaulting player and profile name to
    /// `"ETPlayer"`).
    #[must_use]
    pub fn from_cvars(cvars: &CvarRegistry) -> Self {
        let player_name = cvars
            .get_str("name")
            .filter(|n| !n.trim().is_empty())
            .unwrap_or("ETPlayer")
            .to_owned();
        let profile_name =
            sanitize_profile_name(&player_name).unwrap_or_else(|| "ETPlayer".to_owned());
        Self {
            player_name,
            profile_name,
            profile_name_edited: false,
            sensitivity: cvars
                .get_f32("sensitivity")
                .unwrap_or(crate::input::DEFAULT_SENSITIVITY),
            invert_mouse: cvars.get_f32("m_pitch").is_some_and(|p| p < 0.0),
            error: None,
        }
    }
}

/// Creates the initial player profile from `draft`, applies its cvars, and resumes startup config
/// loading so the new profile becomes active immediately.
pub fn complete_initial_profile_creation(
    draft: &InitialProfileDraft,
    cvars: &mut CvarRegistry,
    config: Option<&mut ConfigState>,
) -> Result<String, ProfileError> {
    let game_dir = home_game_dir(cvars).unwrap_or_else(|| {
        crate::ui::wizard::default_etgold_home_path().join(crate::config::DEFAULT_GAME)
    });
    let player_name = if draft.player_name.trim().is_empty() {
        "ETPlayer"
    } else {
        draft.player_name.trim()
    };
    let name = create_profile_with_settings(
        &game_dir,
        &draft.profile_name,
        player_name,
        draft.sensitivity,
        draft.invert_mouse,
    )?;
    let _ = cvars.force_set("cl_profile", &name);
    if let Some(default) = read_default_profile(&game_dir) {
        let _ = cvars.force_set("cl_defaultProfile", &default);
    }
    let _ = cvars.set("name", player_name);
    let _ = cvars.set_f32("sensitivity", draft.sensitivity);
    let pitch = if draft.invert_mouse { -0.022 } else { 0.022 };
    let _ = cvars.set_f32("m_pitch", pitch);
    if let Some(config) = config {
        config.set_awaiting_initial_profile(false);
    }
    info!(profile = %name, "Created initial player profile");
    Ok(name)
}

/// Profile manager window state (`profiles` command) and initial profile onboarding modal.
#[derive(Resource, Debug, Default)]
pub struct ProfileManagerState {
    /// Window visible.
    pub open: bool,
    /// Profile selected in the list.
    pub selected: Option<String>,
    /// Name typed for create / rename.
    pub name_input: String,
    /// Last result line (errors in red).
    pub status: Option<(String, bool)>,
    /// Active initial profile creation modal (`ui/profile_create_initial.menu`), when open.
    pub initial_create: Option<InitialProfileDraft>,
}

impl ProfileManagerState {
    /// Opens the initial profile creation modal seeded from `cvars`.
    pub fn open_initial_create(&mut self, cvars: &CvarRegistry) {
        self.initial_create = Some(InitialProfileDraft::from_cvars(cvars));
    }

    /// Returns `true` while the initial profile creation modal is open.
    #[must_use]
    pub fn is_initial_create_open(&self) -> bool {
        self.initial_create.is_some()
    }
}

/// Bevy plugin: crash safe-mode prompt, initial profile prompt, and the profile manager window.
pub struct EtProfilePlugin;

impl Plugin for EtProfilePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ProfileManagerState>()
            .add_systems(
                Update,
                open_profile_manager_system.after(crate::cmd::CmdSystems::Execute),
            )
            .add_systems(
                EguiPrimaryContextPass,
                (
                    render_crash_prompt_system,
                    render_initial_profile_modal_system,
                    render_profile_manager_system,
                ),
            );
    }
}

fn open_profile_manager_system(
    mut local: MessageReader<LocalCommandEvent>,
    mut state: ResMut<ProfileManagerState>,
) {
    for ev in local.read() {
        if ev.name() == "profiles" {
            state.open = !state.open;
            state.status = None;
        }
    }
}

/// `fs_homepath/<fs_game>` from a profile folder (`<fs_game>/profiles/<name>`), where crash
/// logs are written.
fn game_dir_of_profile(profile_dir: &Path) -> Option<&Path> {
    profile_dir.parent()?.parent()
}

/// The ET:Legacy "crashed last time" dialog, shown before the configs run.
fn render_crash_prompt_system(
    mut contexts: EguiContexts,
    mut config: ResMut<ConfigState>,
    mut crash_log: Local<Option<Option<PathBuf>>>,
) {
    let Some(profile) = config.crash_prompt().map(str::to_owned) else {
        return;
    };
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let crash_log = crash_log
        .get_or_insert_with(|| {
            config
                .profile()
                .and_then(|p| game_dir_of_profile(&p.dir))
                .and_then(crate::crash::latest_crash_log)
        })
        .clone();
    let mut answer = None;
    egui::Window::new(tr("ETGOLD CRASHED LAST TIME"))
        .id(egui::Id::new("etgold_crash_prompt"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .order(egui::Order::Foreground)
        .default_width(480.0)
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("ETGOLD CRASHED LAST TIME"), |_| {});
            ui.add_space(8.0);
            ui.label(format!(
                "ETGold did not exit cleanly last time (profile \"{profile}\").\n\
                 Do you want to start with safe settings? Unsafe settings such as the video \
                 mode keep their default values and are written back to the profile."
            ));
            ui.add_space(4.0);
            ui.label(
                egui::RichText::new(
                    "If you run several clients at once, give each its own fs_homepath.",
                )
                .size(12.0)
                .color(egui_colors::TEXT_MUTED),
            );
            if let Some(log) = &crash_log {
                ui.add_space(6.0);
                ui.label(tr("A crash report was saved to:"));
                ui.horizontal_wrapped(|ui| {
                    ui.monospace(log.display().to_string());
                    if let Some(dir) = log.parent()
                        && et_button(ui, &tr("OPEN FOLDER"), egui::vec2(100.0, 22.0)).clicked()
                        && let Err(err) = crate::diagnostics::open_external(&dir.to_string_lossy())
                    {
                        tracing::warn!("couldn't open {}: {err}", dir.display());
                    }
                });
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if et_primary_button(ui, &tr("USE SAFE SETTINGS"), egui::vec2(160.0, 24.0))
                    .clicked()
                {
                    answer = Some(true);
                }
                if et_cancel_button(ui, &tr("KEEP MY SETTINGS"), egui::vec2(150.0, 24.0)).clicked()
                {
                    answer = Some(false);
                }
            });
        });
    if let Some(safe) = answer {
        config.answer_crash_prompt(safe);
    }
}

/// Initial profile/identity setup prompt matching ET:Legacy `ui/profile_create_initial.menu`.
fn render_initial_profile_modal_system(
    mut contexts: EguiContexts,
    mut state: ResMut<ProfileManagerState>,
    mut cvars: ResMut<CvarStore>,
    mut config: Option<ResMut<ConfigState>>,
    mut app_exit: MessageWriter<AppExit>,
) {
    let Some(mut draft) = state.initial_create.clone() else {
        return;
    };
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    let mut submit = false;
    let mut quit = false;
    egui::Window::new(tr("CREATE PROFILE"))
        .id(egui::Id::new("etgold_initial_profile"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .order(egui::Order::Foreground)
        .default_width(390.0)
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("CREATE PROFILE"), |_| {});
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(tr(
                    "Choose your player name and profile before entering the battlefield.",
                ))
                .size(12.0)
                .color(egui_colors::TEXT_MUTED),
            );
            ui.add_space(8.0);

            let valid_profile = sanitize_profile_name(&draft.profile_name).is_some();
            egui::Grid::new("etgold_initial_profile_grid")
                .num_columns(2)
                .spacing([10.0, 6.0])
                .show(ui, |ui| {
                    ui.label(tr("Player Name:"));
                    let name_resp = ui.add(
                        egui::TextEdit::singleline(&mut draft.player_name)
                            .desired_width(220.0)
                            .hint_text("ETPlayer"),
                    );
                    if name_resp.changed() {
                        draft.error = None;
                        if !draft.profile_name_edited {
                            draft.profile_name =
                                sanitize_profile_name(&draft.player_name).unwrap_or_default();
                        }
                    }
                    if name_resp.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        && valid_profile
                    {
                        submit = true;
                    }
                    ui.end_row();

                    ui.label(tr("Preview:"));
                    monospace_quake_colored(ui, &draft.player_name, 14.0);
                    ui.end_row();

                    ui.label(tr("Profile:"));
                    let prof_resp = ui.add(
                        egui::TextEdit::singleline(&mut draft.profile_name)
                            .desired_width(220.0)
                            .hint_text("ETPlayer"),
                    );
                    if prof_resp.changed() {
                        draft.profile_name_edited = true;
                        draft.error = None;
                    }
                    if prof_resp.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        && valid_profile
                    {
                        submit = true;
                    }
                    ui.end_row();

                    ui.label(tr("Sensitivity:"));
                    ui.add(
                        egui::Slider::new(&mut draft.sensitivity, 0.05..=10.0)
                            .logarithmic(true)
                            .fixed_decimals(2)
                            .step_by(0.01)
                            .clamping(egui::SliderClamping::Never),
                    );
                    ui.end_row();

                    ui.label("");
                    ui.checkbox(&mut draft.invert_mouse, tr("Invert mouse"));
                    ui.end_row();
                });

            let can_create = sanitize_profile_name(&draft.profile_name).is_some();
            if !can_create {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(tr("Enter a valid profile name (letters, digits, _ - .)."))
                        .size(11.5)
                        .color(egui_colors::ACCENT_CRIMSON),
                );
            } else if let Some(err) = &draft.error {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(err)
                        .size(11.5)
                        .color(egui_colors::ACCENT_CRIMSON),
                );
            }

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled_ui(can_create, |ui| {
                        et_primary_button(ui, &tr("CREATE"), egui::vec2(120.0, 24.0))
                    })
                    .inner
                    .clicked()
                {
                    submit = true;
                }
                if et_cancel_button(ui, &tr("EXIT"), egui::vec2(88.0, 24.0)).clicked() {
                    quit = true;
                }
            });
        });

    if quit {
        app_exit.write(AppExit::Success);
        state.initial_create = Some(draft);
        return;
    }

    if submit {
        match complete_initial_profile_creation(&draft, &mut cvars.0, config.as_deref_mut()) {
            Ok(_) => {
                state.initial_create = None;
            }
            Err(err) => {
                draft.error = Some(err.to_string());
                state.initial_create = Some(draft);
            }
        }
    } else {
        state.initial_create = Some(draft);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_profile_manager_system(
    mut contexts: EguiContexts,
    mut state: ResMut<ProfileManagerState>,
    mut cvars: ResMut<CvarStore>,
    mut config: Option<ResMut<ConfigState>>,
    mut binds: Option<ResMut<KeyBindTable>>,
    mut buffer: Option<ResMut<CommandBuffer>>,
) {
    if !state.open {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let Some(game_dir) = home_game_dir(&cvars.0) else {
        return;
    };
    let active = active_profile(&cvars.0);
    let default = read_default_profile(&game_dir);
    let profiles = list_profiles(&game_dir);
    let mut open = state.open && !ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut action: Option<&'static str> = None;
    let viewport = ctx.content_rect().size();
    let win_w = (viewport.x - 24.0).clamp(360.0, 460.0);
    let win_h = (viewport.y - 80.0).clamp(280.0, 360.0);

    egui::Window::new(tr("PROFILES"))
        .id(egui::Id::new("etgold_profile_manager"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .default_size([win_w, win_h])
        .max_size([win_w, win_h])
        .show(ctx, |ui| {
            et_titlebar(ui, &tr("PROFILES"), |ui| {
                if et_button(ui, "X", egui::vec2(22.0, 18.0)).clicked() {
                    open = false;
                }
            });
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .max_height((win_h - 165.0).max(110.0))
                .show(ui, |ui| {
                    if profiles.is_empty() {
                        ui.label(
                            egui::RichText::new(tr(
                                "No profiles found. Enter a name below and click CREATE.",
                            ))
                            .size(11.5)
                            .color(egui_colors::TEXT_MUTED),
                        );
                    }
                    for name in &profiles {
                        let is_active = active
                            .as_deref()
                            .is_some_and(|a| a.eq_ignore_ascii_case(name));
                        let mut label = name.clone();
                        if is_active {
                            label.push_str("  (active)");
                        }
                        if default
                            .as_deref()
                            .is_some_and(|d| d.eq_ignore_ascii_case(name))
                        {
                            label.push_str("  (default)");
                        }
                        let selected = state.selected.as_deref() == Some(name.as_str());
                        let resp = ui.selectable_label(selected, label);
                        if resp.clicked() {
                            state.selected = Some(name.clone());
                            state.name_input.clone_from(name);
                        }
                        if resp.double_clicked() && !is_active {
                            state.selected = Some(name.clone());
                            state.name_input.clone_from(name);
                            action = Some("load");
                        }
                    }
                });
            ui.separator();
            ui.horizontal(|ui| {
                ui.label(tr("Name:"));
                ui.add(
                    egui::TextEdit::singleline(&mut state.name_input)
                        .desired_width(ui.available_width().max(180.0)),
                );
            });
            ui.add_space(6.0);
            let has_sel = state.selected.is_some();
            let sel_is_active = state
                .selected
                .as_deref()
                .zip(active.as_deref())
                .is_some_and(|(s, a)| s.eq_ignore_ascii_case(a));
            let can_delete = has_sel && !(sel_is_active && profiles.len() <= 1);
            let gap = 4.0;
            let bw = ((ui.available_width() - 4.0 * gap) / 5.0).max(66.0);
            let btn = egui::vec2(bw, 24.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                let can_load = has_sel && !sel_is_active;
                if ui
                    .add_enabled_ui(can_load, |ui| et_primary_button(ui, &tr("LOAD"), btn))
                    .inner
                    .clicked()
                {
                    action = Some("load");
                }
                if et_button(ui, &tr("CREATE"), btn).clicked() {
                    action = Some("create");
                }
                if ui
                    .add_enabled_ui(has_sel, |ui| et_button(ui, &tr("RENAME"), btn))
                    .inner
                    .clicked()
                {
                    action = Some("rename");
                }
                let del_resp = ui
                    .add_enabled_ui(can_delete, |ui| et_button(ui, &tr("DELETE"), btn))
                    .inner;
                if !can_delete && sel_is_active && profiles.len() <= 1 {
                    let _ = del_resp.on_disabled_hover_text("Cannot delete the only profile.");
                } else if del_resp.clicked() {
                    action = Some("delete");
                }
                if ui
                    .add_enabled_ui(has_sel, |ui| et_button(ui, &tr("DEFAULT"), btn))
                    .inner
                    .clicked()
                {
                    action = Some("default");
                }
            });
            if let Some((text, error)) = &state.status {
                ui.add_space(6.0);
                let color = if *error {
                    egui_colors::ACCENT_CRIMSON
                } else {
                    egui_colors::TEXT_MUTED
                };
                ui.label(egui::RichText::new(text).color(color));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if et_cancel_button(ui, &tr("BACK"), egui::vec2(96.0, 24.0)).clicked() {
                    open = false;
                }
            });
        });
    state.open = open;

    let Some(action) = action else {
        return;
    };
    let selected = state.selected.clone().unwrap_or_default();
    let input = state.name_input.clone();
    let result = match action {
        "load" => {
            if let Some(cfg) = config.as_deref_mut() {
                let mut fallback_binds;
                let binds_ref = match binds.as_deref_mut() {
                    Some(b) => b,
                    None => {
                        fallback_binds = KeyBindTable::default_et();
                        &mut fallback_binds
                    }
                };
                let mut fallback_buffer;
                let buffer_ref = match buffer.as_deref_mut() {
                    Some(b) => b,
                    None => {
                        fallback_buffer = CommandBuffer::new();
                        &mut fallback_buffer
                    }
                };
                cfg.switch_profile(&selected, &mut cvars.0, binds_ref, buffer_ref)
                    .map(|n| format!("Switched to profile \"{n}\"."))
                    .map_err(|err| err.to_string())
            } else {
                Err(ProfileError::NotFound(selected).to_string())
            }
        }
        "create" => create_profile(&game_dir, &input)
            .map(|n| {
                state.selected = Some(n.clone());
                state.name_input.clone_from(&n);
                format!("Created profile \"{n}\". Click LOAD to switch to it.")
            })
            .map_err(|err| err.to_string()),
        "rename" => {
            let res = if let Some(cfg) = config.as_deref_mut() {
                let fallback_binds;
                let binds_ref = match binds.as_deref() {
                    Some(b) => b,
                    None => {
                        fallback_binds = KeyBindTable::default_et();
                        &fallback_binds
                    }
                };
                cfg.rename_profile(&selected, &input, &mut cvars.0, binds_ref)
            } else {
                rename_profile(&game_dir, &selected, &input, active.as_deref())
            };
            res.map(|n| {
                state.selected = Some(n.clone());
                state.name_input.clone_from(&n);
                format!("Renamed \"{selected}\" to \"{n}\".")
            })
            .map_err(|err| err.to_string())
        }
        "delete" => {
            if let Some(cfg) = config.as_deref_mut() {
                let mut fallback_binds;
                let binds_ref = match binds.as_deref_mut() {
                    Some(b) => b,
                    None => {
                        fallback_binds = KeyBindTable::default_et();
                        &mut fallback_binds
                    }
                };
                let mut fallback_buffer;
                let buffer_ref = match buffer.as_deref_mut() {
                    Some(b) => b,
                    None => {
                        fallback_buffer = CommandBuffer::new();
                        &mut fallback_buffer
                    }
                };
                cfg.delete_profile(&selected, &mut cvars.0, binds_ref, buffer_ref)
                    .map(|(deleted, switched)| match switched {
                        Some(next) => {
                            state.selected = Some(next.clone());
                            state.name_input.clone_from(&next);
                            format!("Deleted \"{deleted}\" and switched to \"{next}\".")
                        }
                        None => {
                            state.selected = None;
                            format!("Deleted profile \"{deleted}\".")
                        }
                    })
                    .map_err(|err| match err {
                        ProfileError::Active { name, .. } => format!(
                            "Create another profile before deleting the last active profile \
                             \"{name}\"."
                        ),
                        other => other.to_string(),
                    })
            } else {
                delete_profile(&game_dir, &selected, active.as_deref())
                    .map(|n| {
                        state.selected = None;
                        format!("Deleted profile \"{n}\".")
                    })
                    .map_err(|err| err.to_string())
            }
        }
        _ => write_default_profile(&game_dir, &selected)
            .map_err(|err| ProfileError::from(err).to_string())
            .map(|()| {
                let _ = cvars.0.force_set("cl_defaultProfile", &selected);
                format!("\"{selected}\" set as default profile.")
            }),
    };
    state.status = Some(match result {
        Ok(text) => (text, false),
        Err(err) => (err, true),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_game_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("etgold-profile-{label}-{}", std::process::id()))
            .join("etmain");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn names_are_sanitized() {
        assert_eq!(
            sanitize_profile_name("^1Big ^7Boss").as_deref(),
            Some("Big_Boss")
        );
        assert_eq!(sanitize_profile_name("../evil").as_deref(), Some("evil"));
        assert_eq!(sanitize_profile_name("a/b\\c").as_deref(), Some("abc"));
        assert_eq!(sanitize_profile_name("  ^3 "), None);
        assert_eq!(
            profile_rel_path("x", HISTORY_FILE),
            "profiles/x/etl-history"
        );
    }

    #[test]
    fn resolution_order_and_management() {
        let game = temp_game_dir("manage");
        // Nothing yet: the fallback profile, inheriting a pre-profile etconfig.cfg.
        assert_eq!(resolve_profile(&game, None), FALLBACK_PROFILE);
        std::fs::write(game.join(CONFIG_NAME), "seta name old\n").unwrap();
        let dir = ensure_profile(&game, FALLBACK_PROFILE).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join(CONFIG_NAME)).unwrap(),
            "seta name old\n"
        );

        assert_eq!(create_profile(&game, "Alice").unwrap(), "Alice");
        assert!(matches!(
            create_profile(&game, "alice"),
            Err(ProfileError::Exists(_))
        ));
        assert!(matches!(
            create_profile(&game, "^1"),
            Err(ProfileError::InvalidName(_))
        ));
        assert_eq!(list_profiles(&game), vec!["Alice", "default"]);
        // First existing profile, then defaultprofile.dat, then +set cl_profile.
        assert_eq!(resolve_profile(&game, None), "Alice");
        write_default_profile(&game, "default").unwrap();
        assert_eq!(resolve_profile(&game, None), "default");
        assert_eq!(resolve_profile(&game, Some("alice")), "Alice");

        // The active profile can't be deleted or renamed.
        let err = delete_profile(&game, "Alice", Some("alice")).unwrap_err();
        assert_eq!(err.to_string(), "can't delete the active profile \"Alice\"");
        assert!(rename_profile(&game, "Alice", "Bob", Some("Alice")).is_err());
        assert_eq!(
            rename_profile(&game, "Alice", "Bob", Some("default")).unwrap(),
            "Bob"
        );
        assert!(matches!(
            rename_profile(&game, "Bob", "default", None),
            Err(ProfileError::Exists(_))
        ));
        assert_eq!(
            delete_profile(&game, "bob", Some("default")).unwrap(),
            "Bob"
        );
        assert!(matches!(
            delete_profile(&game, "Bob", None),
            Err(ProfileError::NotFound(_))
        ));
        assert_eq!(list_profiles(&game), vec!["default"]);
        let _ = std::fs::remove_dir_all(game.parent().unwrap());
    }

    #[test]
    fn crash_logs_live_next_to_the_profiles() {
        let game = temp_game_dir("crashlog");
        let dir = profile_dir(&game, "p");
        assert_eq!(game_dir_of_profile(&dir), Some(game.as_path()));
        let name = crate::crash::crash_log_name(1_000);
        let log = crate::crash::write_crash_log(&game, &name, "boom").unwrap();
        assert_eq!(
            crate::crash::latest_crash_log(game_dir_of_profile(&dir).unwrap()),
            Some(log)
        );
        let _ = std::fs::remove_dir_all(game.parent().unwrap());
    }

    #[test]
    fn updater_handoff_pid_is_not_a_crash_and_is_not_removed_by_the_old_session() {
        let game = temp_game_dir("pid_handoff");
        let dir = profile_dir(&game, "p");
        // The old session (pid 42) restarted into pid 43 before its exit removed the file.
        write_pid(&dir, 42).unwrap();
        assert_eq!(check_pid_with_handoff(&dir, 43, Some(42)), PidCheck::Clean);
        assert_eq!(check_pid_with_handoff(&dir, 43, Some(7)), PidCheck::Crashed);
        assert_eq!(check_pid_with_handoff(&dir, 43, None), PidCheck::Crashed);
        // The new session writes its pid; the old one's late exit must leave it in place.
        write_pid(&dir, 43).unwrap();
        remove_pid_of(&dir, 42);
        assert_eq!(std::fs::read_to_string(dir.join(PID_FILE)).unwrap(), "43");
        remove_pid_of(&dir, 43);
        assert!(!dir.join(PID_FILE).exists());
        let _ = std::fs::remove_dir_all(game.parent().unwrap());
    }

    #[test]
    fn pid_file_detects_unclean_exit() {
        let game = temp_game_dir("pid");
        let dir = profile_dir(&game, "p");
        assert_eq!(check_pid(&dir, 42), PidCheck::Clean, "no pid file");
        write_pid(&dir, 42).unwrap();
        assert_eq!(check_pid(&dir, 42), PidCheck::Clean, "our own pid");
        // A killed session leaves its pid behind; the next process has another pid.
        assert_eq!(check_pid(&dir, 43), PidCheck::Crashed);
        std::fs::write(dir.join(PID_FILE), "garbage").unwrap();
        assert_eq!(check_pid(&dir, 43), PidCheck::Crashed);
        remove_pid_of(&dir, 43);
        assert_eq!(
            check_pid(&dir, 43),
            PidCheck::Clean,
            "clean exit removes it"
        );
        let _ = std::fs::remove_dir_all(game.parent().unwrap());
    }

    #[test]
    fn wizard_profile_gets_name_and_mouse_settings() {
        let game = temp_game_dir("wizard");
        let name =
            create_profile_with_settings(&game, "^2Sniper", "^2Sni^7per", 3.5, true).unwrap();
        assert_eq!(name, "Sniper");
        let cfg = std::fs::read_to_string(profile_dir(&game, &name).join(CONFIG_NAME)).unwrap();
        assert!(cfg.contains("seta name \"^2Sni^7per\""));
        assert!(cfg.contains("seta sensitivity \"3.5\""));
        assert!(cfg.contains("seta m_pitch \"-0.022\""));
        assert_eq!(read_default_profile(&game).as_deref(), Some("Sniper"));
        let _ = std::fs::remove_dir_all(game.parent().unwrap());
    }

    #[test]
    fn initial_profile_creation_defaults_to_etplayer_and_resumes_config() {
        let game = temp_game_dir("initial_create");
        let home = game.parent().unwrap();
        let mut store = CvarStore::default();
        crate::config::register_profile_cvars(&mut store.0);
        store.0.set("fs_homepath", home.to_str().unwrap()).unwrap();

        let mut manager = ProfileManagerState::default();
        manager.open_initial_create(&store.0);
        let mut draft = manager.initial_create.clone().unwrap();
        assert_eq!(draft.player_name, "ETPlayer");
        assert_eq!(draft.profile_name, "ETPlayer");
        assert!(!draft.invert_mouse);

        draft.player_name = "^3Medic^7One".to_owned();
        draft.profile_name = "MedicOne".to_owned();
        draft.sensitivity = 3.2;
        draft.invert_mouse = true;

        let mut cfg = ConfigState::default();
        cfg.set_awaiting_initial_profile(true);
        let created =
            complete_initial_profile_creation(&draft, &mut store.0, Some(&mut cfg)).unwrap();
        assert_eq!(created, "MedicOne");
        assert!(!cfg.is_awaiting_initial_profile());
        assert_eq!(store.0.get_str("cl_profile"), Some("MedicOne"));
        assert_eq!(store.0.get_str("cl_defaultProfile"), Some("MedicOne"));
        assert_eq!(store.0.get_str("name"), Some("^3Medic^7One"));
        assert!(store.0.get_f32("m_pitch").unwrap() < 0.0);
        assert_eq!(list_profiles(&game), vec!["MedicOne"]);
        let _ = std::fs::remove_dir_all(home);
    }
}
