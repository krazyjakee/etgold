//! `CS_SYSTEMINFO` / `CS_SVCVAR` on the live connection (#59).
//!
//! Every frame while connected: re-apply systeminfo when configstring `1` changed
//! (`CL_SystemInfoChanged`: cheat lock, allowlisted cvars, `pmove_fixed` / `pmove_msec` into
//! prediction, `FS_ConditionalRestart` / `CL_PurgeCache` VFS remount), re-parse `CS_SVCVAR`
//! and force restricted cvars into range (`CG_ProcessCvars`), and refresh `cg_uinfo`. The
//! existing userinfo check in the net loop then sends `userinfo "<info>"`. On disconnect the
//! user's restricted cvars are restored (`CG_RestoreProfile`).

use std::sync::Arc;

use bevy::prelude::*;
use etgold_cvar::{CvarRegistry, SvCvarEnforcer};
use etgold_net::{
    CS_SVCVAR, CS_SYSTEMINFO, ConnectionState, SystemInfoChange, apply_system_info, client_uinfo,
    sync_userinfo_cvars,
};
use etgold_vfs::Vfs;

use crate::audio::AudioVfs;
use crate::bridge::ClientGameSession;
use crate::render::MapVfsResource;
use crate::ui::{ConsoleState, CvarStore};

/// Base game folder used when the server sets no `fs_game`.
pub const BASE_GAME: &str = "etmain";

/// Per-connection systeminfo / `sv_cvar` state.
#[derive(Resource, Debug, Default)]
pub struct SystemInfoState {
    /// Last applied `CS_SYSTEMINFO` string.
    last_systeminfo: Option<String>,
    /// Pure manifest the mounted VFS was last set up for: `(checksum_feed, sv_paks)` while
    /// connected to a pure server (`cl_connectedToPureServer`), `None` otherwise.
    pure_manifest: Option<(i32, String)>,
    /// `sv_cvar` rules and the user's backed-up values.
    pub sv_cvars: SvCvarEnforcer,
    /// Monotonically incremented whenever `sv_cvars` rules change or are restored.
    sv_cvars_version: u64,
}

impl SystemInfoState {
    /// Forgets which systeminfo / pure manifest the mounted VFS was set up for.
    ///
    /// Call after mounting a fresh (unpure) VFS outside this module, e.g. once autodownloads
    /// finish: the next systeminfo pass or (re)sent gamestate then remounts with `sv_pure 1`
    /// and the current checksum feed instead of assuming the old mount is still in place.
    pub fn invalidate_vfs_mount(&mut self) {
        self.last_systeminfo = None;
        self.pure_manifest = None;
    }
}

/// The game folder the VFS must mount for a server `fs_game` (`""` = base game).
#[must_use]
pub fn target_game_dir(server_fs_game: &str) -> &str {
    if server_fs_game.is_empty() {
        BASE_GAME
    } else {
        server_fs_game
    }
}

/// `CL_SystemInfoChanged`: a systeminfo without a valid `fs_game` puts the `fs_game` cvar back
/// on the base game (ET:Legacy clears it), so demos, screenshots and configs follow the server's
/// game folder. Returns `true` when the cvar changed.
pub fn reset_unset_server_game(cvars: &mut CvarRegistry, change: &SystemInfoChange) -> bool {
    let current = cvars.get_str("fs_game").map(str::trim);
    if !change.fs_game.is_empty() || current.is_none_or(|g| g.eq_ignore_ascii_case(BASE_GAME)) {
        return false;
    }
    cvars.force_set("fs_game", BASE_GAME).is_ok()
}

/// Remounts the VFS for `fs_game` with the gamestate's pure manifest and publishes it to the
/// session, renderer and audio (`FS_ConditionalRestart` + `FS_PureServerSetLoadedPaks`).
fn remount_vfs(
    commands: &mut Commands,
    session: &mut ClientGameSession,
    fs_game: &str,
    gamestate: &etgold_net::Gamestate,
) -> Result<(), String> {
    remount_vfs_slot(commands, &mut session.vfs, fs_game, gamestate)
}

fn remount_vfs_slot(
    commands: &mut Commands,
    vfs_slot: &mut Option<Arc<Vfs>>,
    fs_game: &str,
    gamestate: &etgold_net::Gamestate,
) -> Result<(), String> {
    let Some(current) = vfs_slot.as_deref() else {
        return Ok(());
    };
    let mut config = current.config().clone();
    fs_game.clone_into(&mut config.fs_game);
    let mut vfs = crate::config::build_vfs(config).map_err(|e| e.to_string())?;
    gamestate.apply_to_vfs(&mut vfs);
    let resource = MapVfsResource::new(vfs);
    *vfs_slot = Some(Arc::clone(&resource.vfs));
    commands.insert_resource(AudioVfs(Arc::clone(&resource.vfs)));
    commands.insert_resource(resource);
    Ok(())
}

/// Mounts the server's `fs_game` and pure manifest as soon as a gamestate arrives, before the
/// referenced-pak comparison (`CL_SystemInfoChanged` + `FS_ConditionalRestart` run before
/// `Com_InitDownloads` in ET). Without this the download check runs against the previously
/// mounted game folder and fetches paks the install already has.
pub(crate) fn mount_for_gamestate(
    commands: &mut Commands,
    vfs_slot: &mut Option<Arc<Vfs>>,
    state: &mut SystemInfoState,
    gamestate: &etgold_net::Gamestate,
) {
    let sysinfo = gamestate
        .configstrings
        .get(&CS_SYSTEMINFO)
        .map_or("", String::as_str);
    let info = etgold_cvar::InfoString::parse(sysinfo);
    let game = target_game_dir(info.get("fs_game").unwrap_or_default());
    let pure = info
        .get("sv_pure")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(0)
        != 0;
    let manifest = pure.then(|| {
        (
            gamestate.checksum_feed,
            info.get("sv_paks").unwrap_or_default().to_owned(),
        )
    });
    let game_changed = vfs_slot
        .as_deref()
        .is_some_and(|v| !v.config().fs_game.eq_ignore_ascii_case(game));
    if game_changed || manifest != state.pure_manifest {
        match remount_vfs_slot(commands, vfs_slot, game, gamestate) {
            Ok(()) => {
                info!(fs_game = game, pure, "mounted VFS for server gamestate");
                state.pure_manifest = manifest;
            }
            // Keep the old manifest so the next gamestate retries the mount.
            Err(err) => warn!(%err, fs_game = game, "VFS mount for server gamestate failed"),
        }
    }
}

/// `pmove_fixed` / `pmove_msec` from a systeminfo change into prediction. A server that omits
/// them gets the defaults, never the previous server's values: the leftover cvars are reset too,
/// because the cgame re-reads both in `CG_UpdateCvars`.
fn apply_systeminfo_pmove(
    cvars: &mut CvarRegistry,
    change: &SystemInfoChange,
    pmove: &mut etgold_physics::PmoveConfig,
) {
    let defaults = etgold_physics::PmoveConfig::default();
    if change.pmove_fixed.is_none() && cvars.get("pmove_fixed").is_some() {
        let _ = cvars.force_set("pmove_fixed", if defaults.pmove_fixed { "1" } else { "0" });
    }
    if change.pmove_msec.is_none() && cvars.get("pmove_msec").is_some() {
        let _ = cvars.force_set("pmove_msec", &defaults.pmove_msec.to_string());
    }
    pmove.pmove_fixed = change.pmove_fixed.unwrap_or(defaults.pmove_fixed);
    pmove.pmove_msec = change.pmove_msec.unwrap_or(defaults.pmove_msec);
}

/// `Update`: systeminfo, `sv_cvar` enforcement, `cg_uinfo`, restore on disconnect.
pub fn systeminfo_system(
    mut commands: Commands,
    mut session: ResMut<ClientGameSession>,
    mut cvars: ResMut<CvarStore>,
    mut console: ResMut<ConsoleState>,
    mut state: ResMut<SystemInfoState>,
    mut last_svcvar_check: Local<Option<(u64, u64)>>,
    mut last_uinfo_gen: Local<Option<u64>>,
) {
    let connected = session
        .net
        .as_ref()
        .is_some_and(|n| n.state() >= ConnectionState::Connected && n.gamestate().is_some());

    if !connected {
        *last_svcvar_check = None;
        // `pure_manifest` alone is enough: a drop right after the gamestate mounted a pure VFS
        // (before systeminfo was applied) must still unlock the filesystem.
        if state.last_systeminfo.is_some()
            || state.pure_manifest.is_some()
            || !state.sv_cvars.backups().is_empty()
        {
            let restored = state.sv_cvars.restore(&mut cvars.0);
            state.sv_cvars_version = state.sv_cvars_version.wrapping_add(1);
            if !restored.is_empty() {
                console.push_line("^2Restoring CVARS forced by server");
                for (name, value) in restored {
                    console.push_line(format!("^3cvar: {name} {value}"));
                }
            }
            state.last_systeminfo = None;
            // Leaving a pure server unrestricts the filesystem again.
            if state.pure_manifest.take().is_some() {
                let game = session
                    .vfs
                    .as_deref()
                    .map(|v| v.config().fs_game.clone())
                    .unwrap_or_else(|| BASE_GAME.to_owned());
                let unpure = etgold_net::Gamestate::default();
                if let Err(err) = remount_vfs(&mut commands, &mut session, &game, &unpure) {
                    warn!(%err, "VFS remount after disconnect failed");
                }
            }
        }
    } else {
        let Some(gs) = session.net.as_ref().and_then(|n| n.gamestate()) else {
            return;
        };
        // CG_UpdateSvCvars (re-parsed only when `CS_SVCVAR` changed).
        let svcvar = gs.configstrings.get(&CS_SVCVAR).map_or("", String::as_str);
        if state.sv_cvars.update(svcvar, &cvars.0) {
            state.sv_cvars_version = state.sv_cvars_version.wrapping_add(1);
        }

        // CL_SystemInfoChanged.
        let sysinfo = gs
            .configstrings
            .get(&CS_SYSTEMINFO)
            .map_or("", String::as_str);
        if state.last_systeminfo.as_deref() != Some(sysinfo) {
            let sysinfo = sysinfo.to_owned();
            let change = apply_system_info(&mut cvars.0, &sysinfo);
            reset_unset_server_game(&mut cvars.0, &change);
            apply_systeminfo_pmove(
                &mut cvars.0,
                &change,
                &mut session.cgame.prediction.pmove_config,
            );

            let game = target_game_dir(&change.fs_game);
            let mounted = session.vfs.as_deref().map(|v| v.config().fs_game.clone());
            let game_changed = mounted
                .as_deref()
                .is_some_and(|m| !m.eq_ignore_ascii_case(game));
            // `CL_PurgeCache` on a pure change; a new pure map also brings a new checksum feed.
            let checksum_feed = session
                .net
                .as_ref()
                .and_then(|n| n.gamestate())
                .map_or(0, |g| g.checksum_feed);
            let manifest = change.pure.then(|| {
                let paks = etgold_cvar::InfoString::parse(&sysinfo)
                    .get("sv_paks")
                    .unwrap_or_default()
                    .to_owned();
                (checksum_feed, paks)
            });
            let pure_changed = manifest != state.pure_manifest;
            if game_changed || pure_changed {
                let gs = session.net.as_ref().and_then(|n| n.gamestate()).cloned();
                let gs = gs.unwrap_or_default();
                match remount_vfs(&mut commands, &mut session, game, &gs) {
                    Ok(()) => {
                        info!(
                            fs_game = game,
                            pure = change.pure,
                            "remounted VFS for server"
                        );
                        state.pure_manifest = manifest;
                    }
                    Err(err) => warn!(%err, fs_game = game, "VFS remount for server failed"),
                }
            }
            state.last_systeminfo = Some(sysinfo);
        }

        // CG_ProcessCvars (skip re-scanning when neither cvars nor `sv_cvar` rules changed,
        // and only borrow the registry mutably when something must change).
        let svcvar_key = (cvars.0.generation(), state.sv_cvars_version);
        if *last_svcvar_check != Some(svcvar_key) {
            if !state.sv_cvars.rules().is_empty() && !state.sv_cvars.violations(&cvars.0).is_empty()
            {
                for (name, value) in state.sv_cvars.apply(&mut cvars.0) {
                    info!(cvar = %name, %value, "sv_cvar restriction enforced");
                    console.push_line(format!("^3sv_cvar: {name} forced to {value}"));
                }
            }
            *last_svcvar_check = Some((cvars.0.generation(), state.sv_cvars_version));
        }
    }

    // CG_setClientFlags (skip when no cvar changed since the last check).
    let cvar_gen = cvars.0.generation();
    if *last_uinfo_gen != Some(cvar_gen) {
        if cvars.0.get_str("cg_uinfo") != Some(client_uinfo(&cvars.0).as_str()) {
            sync_userinfo_cvars(&mut cvars.0);
        }
        *last_uinfo_gen = Some(cvars.0.generation());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_cvar::CvarFlags;

    #[test]
    fn server_fs_game_reaches_the_cvar_and_home_folder() {
        let mut cvars = crate::ui::CvarStore::default().0;
        let _ = cvars.force_set("fs_homepath", "/home/et");
        let change = apply_system_info(&mut cvars, r"\sv_serverid\1\fs_game\legacy");
        assert_eq!(change.fs_game, "legacy");
        assert!(!change.rejected.iter().any(|k| k == "fs_game"));
        assert!(!reset_unset_server_game(&mut cvars, &change));
        assert_eq!(cvars.get_str("fs_game"), Some("legacy"));
        assert_eq!(
            crate::cmd::home_game_dir(&cvars),
            Some(std::path::Path::new("/home/et").join("legacy"))
        );

        // A server without `fs_game` (or with an invalid one) runs the base game again.
        let change = apply_system_info(&mut cvars, r"\sv_serverid\2\fs_game\..");
        assert!(reset_unset_server_game(&mut cvars, &change));
        assert_eq!(cvars.get_str("fs_game"), Some(BASE_GAME));
        let change = apply_system_info(&mut cvars, r"\sv_serverid\3");
        assert!(
            !reset_unset_server_game(&mut cvars, &change),
            "already the base game"
        );
        assert_eq!(
            crate::cmd::home_game_dir(&cvars),
            Some(std::path::Path::new("/home/et").join(BASE_GAME))
        );
    }

    #[test]
    fn pmove_settings_do_not_leak_to_a_server_that_omits_them() {
        let mut cvars = CvarRegistry::new();
        let mut pmove = etgold_physics::PmoveConfig::default();
        let change = apply_system_info(&mut cvars, r"\sv_serverid\1\pmove_fixed\1\pmove_msec\15");
        apply_systeminfo_pmove(&mut cvars, &change, &mut pmove);
        assert!(pmove.pmove_fixed);
        assert_eq!(pmove.pmove_msec, 15);
        assert_eq!(cvars.get_str("pmove_fixed"), Some("1"));

        // The next server sends neither key: defaults, in prediction and in the cvars.
        let change = apply_system_info(&mut cvars, r"\sv_serverid\2");
        apply_systeminfo_pmove(&mut cvars, &change, &mut pmove);
        assert!(!pmove.pmove_fixed);
        assert_eq!(pmove.pmove_msec, 8);
        assert_eq!(cvars.get_str("pmove_fixed"), Some("0"));
        assert_eq!(cvars.get_str("pmove_msec"), Some("8"));
    }

    #[test]
    fn invalidating_the_mount_forces_pure_reapply() {
        let mut state = SystemInfoState {
            last_systeminfo: Some(r"\sv_pure\1\sv_paks\123".to_owned()),
            pure_manifest: Some((42, "123".to_owned())),
            ..SystemInfoState::default()
        };
        state.invalidate_vfs_mount();
        assert!(state.last_systeminfo.is_none());
        assert!(state.pure_manifest.is_none());
    }

    #[test]
    fn server_fs_game_selects_mount_folder() {
        assert_eq!(target_game_dir(""), "etmain");
        assert_eq!(target_game_dir("legacy"), "legacy");
    }

    #[test]
    fn forced_maxpackets_is_restored_after_disconnect() {
        let mut cvars = CvarRegistry::new();
        cvars
            .register("cl_maxpackets", "125", CvarFlags::ARCHIVE)
            .unwrap();
        cvars.set("cl_maxpackets", "100").unwrap();
        sync_userinfo_cvars(&mut cvars);
        assert_eq!(cvars.get_str("cg_uinfo"), Some("13 0 100"));

        let mut state = SystemInfoState::default();
        state.sv_cvars.update(r"\N\1\V0\4 cl_maxpackets 60", &cvars);
        state.sv_cvars.apply(&mut cvars);
        assert_eq!(cvars.get_str("cl_maxpackets"), Some("60"));
        assert!(sync_userinfo_cvars(&mut cvars));
        assert_eq!(
            cvars.get_str("cg_uinfo"),
            Some("13 0 60"),
            "userinfo reflects the limit"
        );

        state.sv_cvars.restore(&mut cvars);
        assert_eq!(cvars.get_str("cl_maxpackets"), Some("100"));
    }
}
