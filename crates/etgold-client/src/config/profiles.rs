//! Live profile switch / rename / delete on the running session (Profile Manager and the
//! `profile_*` console commands).

use std::path::PathBuf;

use bevy::prelude::*;
use etgold_cvar::{CmdArgs, CvarRegistry};

use super::{
    ActiveProfile, ConfigPhase, ConfigState, mount_values, startup_execs, write_pid_or_warn,
};
use crate::cmd::{CommandBuffer, LocalCommandEvent, home_game_dir};
use crate::input::KeyBindTable;
use crate::profile;
use crate::ui::{ConsoleState, CvarStore};

impl ConfigState {
    /// Live-switches to an existing profile without restarting the client: saves the current
    /// profile's config, hands off `profile.pid`, resets mutable cvars/binds to defaults, sets
    /// `cl_profile`, and queues `default.cfg` / `profiles/<target>/etconfig.cfg` / `autoexec.cfg`.
    pub fn switch_profile(
        &mut self,
        target: &str,
        cvars: &mut CvarRegistry,
        binds: &mut KeyBindTable,
        buffer: &mut CommandBuffer,
    ) -> Result<String, profile::ProfileError> {
        self.switch_profile_inner(target, cvars, binds, buffer, true)
    }

    fn switch_profile_inner(
        &mut self,
        target: &str,
        cvars: &mut CvarRegistry,
        binds: &mut KeyBindTable,
        buffer: &mut CommandBuffer,
        save_current: bool,
    ) -> Result<String, profile::ProfileError> {
        let (game_dir, canonical) = find_existing_profile(cvars, target)?;

        if save_current && self.is_loaded() && self.profile.is_some() {
            self.write_if_changed(cvars, binds);
        }

        let mount_values = mount_values(cvars);
        let default_profile = profile::read_default_profile(&game_dir);

        let new_dir = profile::ensure_profile(&game_dir, &canonical)?;
        if let Some(old) = self.profile.take()
            && old.dir != new_dir
        {
            profile::remove_pid(&old.dir);
        }
        write_pid_or_warn(&new_dir);

        cvars.reset_all();
        *binds = KeyBindTable::default_et();
        for (name, value) in &mount_values {
            let _ = cvars.force_set(name, value);
        }
        let _ = cvars.force_set("cl_profile", &canonical);
        if let Some(default) = default_profile {
            let _ = cvars.force_set("cl_defaultProfile", &default);
        }

        self.mount_values = mount_values;
        self.profile = Some(ActiveProfile {
            name: canonical.clone(),
            dir: new_dir,
        });
        self.profile_ready = true;
        self.crash_prompt = None;
        self.safe_mode = false;
        self.last_written = None;
        self.suppress_startup_vars_once = true;
        for line in startup_execs(Some(&canonical)) {
            buffer.add_line(&line);
        }
        self.phase = ConfigPhase::Executing;
        info!(profile = %canonical, "Switched active player profile");
        Ok(canonical)
    }

    /// Renames any profile — inactive or currently active — updating `cl_profile`,
    /// `cl_defaultProfile`, `defaultprofile.dat`, and `profile.pid` live without restart.
    pub fn rename_profile(
        &mut self,
        from: &str,
        to: &str,
        cvars: &mut CvarRegistry,
        binds: &KeyBindTable,
    ) -> Result<String, profile::ProfileError> {
        let (game_dir, canonical_from) = find_existing_profile(cvars, from)?;
        if !self.is_active_profile(cvars, &canonical_from) {
            let renamed = profile::rename_profile(&game_dir, &canonical_from, to, None)?;
            if let Some(default) = profile::read_default_profile(&game_dir) {
                let _ = cvars.force_set("cl_defaultProfile", &default);
            }
            return Ok(renamed);
        }

        let to_name = profile::sanitize_profile_name(to)
            .ok_or_else(|| profile::ProfileError::InvalidName(to.to_owned()))?;
        if !to_name.eq_ignore_ascii_case(&canonical_from)
            && let Some(existing) = profile::find_profile(&game_dir, &to_name)
        {
            return Err(profile::ProfileError::Exists(existing));
        }
        if canonical_from == to_name {
            return Ok(to_name);
        }

        self.save_now(cvars, binds);

        let old_dir = profile::profile_dir(&game_dir, &canonical_from);
        let new_dir = profile::profile_dir(&game_dir, &to_name);
        profile::remove_pid(&old_dir);
        if let Err(err) = std::fs::rename(&old_dir, &new_dir) {
            let _ = profile::write_pid(&old_dir, std::process::id());
            return Err(err.into());
        }
        write_pid_or_warn(&new_dir);
        if profile::read_default_profile(&game_dir)
            .is_some_and(|d| d.eq_ignore_ascii_case(&canonical_from))
        {
            profile::write_default_profile(&game_dir, &to_name)?;
            let _ = cvars.force_set("cl_defaultProfile", &to_name);
        }
        let _ = cvars.force_set("cl_profile", &to_name);
        self.profile = Some(ActiveProfile {
            name: to_name.clone(),
            dir: new_dir,
        });
        self.last_written = None;
        info!(from = %canonical_from, to = %to_name, "Renamed active player profile");
        Ok(to_name)
    }

    /// Deletes a profile. When deleting the active profile and at least one other profile exists,
    /// switches live to another profile first and returns `(deleted, Some(switched_to))`.
    /// Returns [`profile::ProfileError::Active`] if it is the sole remaining profile.
    pub fn delete_profile(
        &mut self,
        name: &str,
        cvars: &mut CvarRegistry,
        binds: &mut KeyBindTable,
        buffer: &mut CommandBuffer,
    ) -> Result<(String, Option<String>), profile::ProfileError> {
        let (game_dir, canonical) = find_existing_profile(cvars, name)?;
        if !self.is_active_profile(cvars, &canonical) {
            let deleted = profile::delete_profile(&game_dir, &canonical, None)?;
            let next_default = profile::read_default_profile(&game_dir).unwrap_or_default();
            let _ = cvars.force_set("cl_defaultProfile", &next_default);
            return Ok((deleted, None));
        }

        let fallback = profile::read_default_profile(&game_dir)
            .filter(|d| !d.eq_ignore_ascii_case(&canonical))
            .and_then(|d| profile::find_profile(&game_dir, &d))
            .or_else(|| {
                profile::list_profiles(&game_dir)
                    .into_iter()
                    .find(|p| !p.eq_ignore_ascii_case(&canonical))
            });
        let Some(next_profile) = fallback else {
            return Err(profile::ProfileError::Active {
                action: "delete",
                name: canonical,
            });
        };

        let switched = self.switch_profile_inner(&next_profile, cvars, binds, buffer, false)?;
        let deleted = profile::delete_profile(&game_dir, &canonical, Some(&switched))?;
        if profile::read_default_profile(&game_dir).is_none()
            && profile::write_default_profile(&game_dir, &switched).is_ok()
        {
            let _ = cvars.force_set("cl_defaultProfile", &switched);
        }
        Ok((deleted, Some(switched)))
    }

    /// Whether `name` is this session's profile (or `cl_profile`, before it was resolved).
    fn is_active_profile(&self, cvars: &CvarRegistry, name: &str) -> bool {
        self.profile
            .as_ref()
            .is_some_and(|p| p.name.eq_ignore_ascii_case(name))
            || profile::active_profile(cvars).is_some_and(|a| a.eq_ignore_ascii_case(name))
    }
}

/// `fs_homepath/<fs_game>` and the on-disk spelling of the existing profile `name`.
fn find_existing_profile(
    cvars: &CvarRegistry,
    name: &str,
) -> Result<(PathBuf, String), profile::ProfileError> {
    let not_found = || profile::ProfileError::NotFound(name.to_owned());
    let game_dir = home_game_dir(cvars).ok_or_else(not_found)?;
    let canonical = profile::find_profile(&game_dir, name).ok_or_else(not_found)?;
    Ok((game_dir, canonical))
}

/// Console profile commands that act on the live session ([`run_profile_command`]).
pub const PROFILE_SESSION_COMMANDS: &[&str] = &["profile_load", "profile_rename", "profile_delete"];

/// `profile_load`, `profile_rename` and `profile_delete` from the console, through the same
/// [`ConfigState`] paths as the Profile Manager (live switch, active-profile rename / delete,
/// `cl_defaultProfile` and `profile.pid` upkeep). `None` for other commands.
pub fn run_profile_command(
    state: &mut ConfigState,
    args: &CmdArgs,
    cvars: &mut CvarRegistry,
    binds: &mut KeyBindTable,
    buffer: &mut CommandBuffer,
) -> Option<String> {
    let result = match args.argv(0).to_ascii_lowercase().as_str() {
        "profile_load" => state
            .switch_profile(args.argv(1), cvars, binds, buffer)
            .map(|n| format!("Loaded profile \"{n}\".")),
        "profile_rename" => state
            .rename_profile(args.argv(1), args.argv(2), cvars, binds)
            .map(|n| format!("Renamed \"{}\" to \"{n}\".", args.argv(1))),
        "profile_delete" => state
            .delete_profile(args.argv(1), cvars, binds, buffer)
            .map(|(deleted, switched)| match switched {
                Some(next) => format!("Deleted profile \"{deleted}\"; switched to \"{next}\"."),
                None => format!("Deleted profile \"{deleted}\"."),
            }),
        _ => return None,
    };
    Some(result.unwrap_or_else(|err| format!("^1{err}")))
}

pub(super) fn profile_command_system(
    mut local: MessageReader<LocalCommandEvent>,
    mut state: ResMut<ConfigState>,
    mut cvars: ResMut<CvarStore>,
    mut binds: ResMut<KeyBindTable>,
    mut buffer: ResMut<CommandBuffer>,
    mut console: ResMut<ConsoleState>,
) {
    for ev in local.read() {
        // Only touch the resources for profile commands, keeping change detection quiet.
        if !PROFILE_SESSION_COMMANDS.contains(&ev.name().as_str()) {
            continue;
        }
        if let Some(line) =
            run_profile_command(&mut state, &ev.0, &mut cvars.0, &mut binds, &mut buffer)
        {
            console.push_line(line);
        }
    }
}
