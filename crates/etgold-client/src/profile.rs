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
use bevy_egui::{EguiContexts, egui};
use etgold_cvar::{CvarRegistry, strip_colors};

use crate::cmd::{LocalCommandEvent, home_game_dir};
use crate::config::{CONFIG_NAME, ConfigState};
use crate::ui::CvarStore;
use crate::ui::theme::egui_colors;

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

/// `Com_CheckProfile`: a pid file with a different pid (or unreadable) means a crash.
#[must_use]
pub fn check_pid(profile_dir: &Path, pid: u32) -> PidCheck {
    let path = profile_dir.join(PID_FILE);
    match std::fs::read_to_string(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => PidCheck::Clean,
        Ok(text) if text.trim().parse::<u32>().ok() == Some(pid) => PidCheck::Clean,
        Ok(_) | Err(_) => PidCheck::Crashed,
    }
}

/// `Sys_WritePIDFile`.
pub fn write_pid(profile_dir: &Path, pid: u32) -> io::Result<()> {
    std::fs::create_dir_all(profile_dir)?;
    std::fs::write(profile_dir.join(PID_FILE), pid.to_string())
}

/// `Sys_RemovePIDFile`: called on a clean exit.
pub fn remove_pid(profile_dir: &Path) {
    let _ = std::fs::remove_file(profile_dir.join(PID_FILE));
}

/// Profile manager window state (`profiles` command).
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
}

/// Bevy plugin: crash safe-mode prompt and the profile manager window.
pub struct EtProfilePlugin;

impl Plugin for EtProfilePlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ProfileManagerState>().add_systems(
            Update,
            (
                open_profile_manager_system.after(crate::cmd::CmdSystems::Execute),
                render_crash_prompt_system,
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
    egui::Window::new(crate::i18n::tr("ETGOLD CRASHED LAST TIME"))
        .id(egui::Id::new("etgold_crash_prompt"))
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            ui.label(format!(
                "ETGold did not exit cleanly last time (profile \"{profile}\").\n\
                 Do you want to start with safe settings? Unsafe settings such as the video \
                 mode keep their default values and are written back to the profile."
            ));
            ui.label(
                egui::RichText::new(
                    "If you run several clients at once, give each its own fs_homepath.",
                )
                .size(12.0)
                .color(egui_colors::TEXT_MUTED),
            );
            if let Some(log) = &crash_log {
                ui.horizontal(|ui| {
                    ui.label(crate::i18n::tr("A crash report was saved to:"));
                    ui.monospace(log.display().to_string());
                    if let Some(dir) = log.parent()
                        && ui.button(crate::i18n::tr("Open folder")).clicked()
                        && let Err(err) = crate::diagnostics::open_external(&dir.to_string_lossy())
                    {
                        tracing::warn!("couldn't open {}: {err}", dir.display());
                    }
                });
            }
            ui.horizontal(|ui| {
                if ui.button(crate::i18n::tr("Use safe settings")).clicked() {
                    answer = Some(true);
                }
                if ui.button(crate::i18n::tr("Keep my settings")).clicked() {
                    answer = Some(false);
                }
            });
        });
    if let Some(safe) = answer {
        config.answer_crash_prompt(safe);
    }
}

fn render_profile_manager_system(
    mut contexts: EguiContexts,
    mut state: ResMut<ProfileManagerState>,
    mut cvars: ResMut<CvarStore>,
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
    let mut open = state.open;
    let mut action: Option<&'static str> = None;

    egui::Window::new("PLAYER PROFILES")
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .default_size([420.0, 320.0])
        .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .max_height(180.0)
                .show(ui, |ui| {
                    for name in &profiles {
                        let mut label = name.clone();
                        if active.as_deref() == Some(name.as_str()) {
                            label.push_str("  (active)");
                        }
                        if default.as_deref() == Some(name.as_str()) {
                            label.push_str("  (default)");
                        }
                        let selected = state.selected.as_deref() == Some(name.as_str());
                        if ui.selectable_label(selected, label).clicked() {
                            state.selected = Some(name.clone());
                            state.name_input.clone_from(name);
                        }
                    }
                });
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Name:");
                ui.text_edit_singleline(&mut state.name_input);
            });
            ui.horizontal(|ui| {
                if ui.button("Create").clicked() {
                    action = Some("create");
                }
                let has_sel = state.selected.is_some();
                if ui
                    .add_enabled(has_sel, egui::Button::new("Rename"))
                    .clicked()
                {
                    action = Some("rename");
                }
                if ui
                    .add_enabled(has_sel, egui::Button::new("Delete"))
                    .clicked()
                {
                    action = Some("delete");
                }
                if ui
                    .add_enabled(has_sel, egui::Button::new("Set default"))
                    .clicked()
                {
                    action = Some("default");
                }
            });
            if let Some((text, error)) = &state.status {
                let color = if *error {
                    egui_colors::ACCENT_CRIMSON
                } else {
                    egui_colors::TEXT_MUTED
                };
                ui.label(egui::RichText::new(text).color(color));
            }
        });
    state.open = open;

    let Some(action) = action else {
        return;
    };
    let selected = state.selected.clone().unwrap_or_default();
    let input = state.name_input.clone();
    let result = match action {
        "create" => create_profile(&game_dir, &input).map(|n| format!("Created profile \"{n}\".")),
        "rename" => rename_profile(&game_dir, &selected, &input, active.as_deref())
            .map(|n| format!("Renamed \"{selected}\" to \"{n}\".")),
        "delete" => delete_profile(&game_dir, &selected, active.as_deref())
            .map(|n| format!("Deleted profile \"{n}\".")),
        _ => write_default_profile(&game_dir, &selected)
            .map_err(ProfileError::from)
            .map(|()| {
                let _ = cvars.0.force_set("cl_defaultProfile", &selected);
                format!("\"{selected}\" loads on the next start.")
            }),
    };
    state.status = Some(match result {
        Ok(text) => {
            if action == "delete" {
                state.selected = None;
            }
            (text, false)
        }
        Err(err) => (err.to_string(), true),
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
        remove_pid(&dir);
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
}
