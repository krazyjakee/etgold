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
use bevy::tasks::{AsyncComputeTaskPool, Task};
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

/// Server VFS manifest the mounted VFS was last set up for: covers both `sv_pure 1`
/// (`checksum_feed`, `sv_paks`, `sv_referencedPaks`, `mapname`) and `sv_pure 0`
/// (`sv_referencedPaks`, `mapname`) so map changes remount with updated map-pak scoping.
#[derive(Debug, Clone, PartialEq, Eq)]
struct VfsManifest {
    pure: bool,
    checksum_feed: i32,
    sv_paks: String,
    sv_referenced_paks: String,
    map_name: String,
}

fn vfs_manifest_for_gamestate(gamestate: &etgold_net::Gamestate) -> Option<VfsManifest> {
    let info = gamestate.system_info();
    let pure = info
        .get("sv_pure")
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(0)
        != 0;
    let sv_paks = if pure {
        info.get("sv_paks").unwrap_or_default().to_owned()
    } else {
        String::new()
    };
    let sv_referenced_paks = info.get("sv_referencedPaks").unwrap_or_default().to_owned();
    let map_name = gamestate.map_name().unwrap_or_default();
    let effective_pure = pure && !sv_paks.is_empty();
    if effective_pure || !sv_referenced_paks.is_empty() || !map_name.is_empty() {
        Some(VfsManifest {
            pure: effective_pure,
            checksum_feed: if effective_pure {
                gamestate.checksum_feed
            } else {
                0
            },
            sv_paks,
            sv_referenced_paks,
            map_name,
        })
    } else {
        None
    }
}

/// Background full VFS rebuild spawned on [`AsyncComputeTaskPool`] when `fs_game` or the on-disk
/// `.pk3` set actually changed (#108).
struct PendingVfsRemount {
    fs_game: String,
    pure: bool,
    manifest: Option<VfsManifest>,
    task: Task<Result<MapVfsResource, String>>,
}

impl std::fmt::Debug for PendingVfsRemount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingVfsRemount")
            .field("fs_game", &self.fs_game)
            .field("pure", &self.pure)
            .field("manifest", &self.manifest)
            .finish_non_exhaustive()
    }
}

/// Per-connection systeminfo / `sv_cvar` state.
#[derive(Resource, Debug, Default)]
pub struct SystemInfoState {
    /// Last applied `CS_SYSTEMINFO` string.
    last_systeminfo: Option<String>,
    /// Server manifest the mounted VFS was last set up for (`None` while disconnected/unscoped).
    vfs_manifest: Option<VfsManifest>,
    /// Forces a full [`crate::config::build_vfs`] re-index on the next mount/systeminfo pass
    /// (e.g. immediately after autodownloads complete, #108).
    force_rebuild: bool,
    /// In-flight background full VFS rebuild when `AsyncComputeTaskPool` is active (#108).
    pending_remount: Option<PendingVfsRemount>,
    /// `sv_cvar` rules and the user's backed-up values.
    pub sv_cvars: SvCvarEnforcer,
    /// Monotonically incremented whenever `sv_cvars` rules change or are restored.
    sv_cvars_version: u64,
}

impl SystemInfoState {
    /// Forgets which systeminfo / VFS manifest the mounted VFS was set up for and marks the next
    /// mount for a full re-index.
    ///
    /// Call after autodownloads complete or after mounting a fresh (unpure) VFS outside this
    /// module: the next systeminfo pass or (re)sent gamestate then re-indexes newly downloaded
    /// `.pk3`s and applies `sv_pure 1` and the current checksum feed without a double remount.
    pub fn invalidate_vfs_mount(&mut self) {
        self.last_systeminfo = None;
        self.vfs_manifest = None;
        self.force_rebuild = true;
        self.pending_remount = None;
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

/// Reuses `current` via [`Vfs::rescoped_with`] whenever `fs_game` and the on-disk `.pk3` metadata
/// fingerprint are unchanged and `force_rebuild` is `false`, applying `configure` before building
/// the active overlay index once; otherwise performs a full [`crate::config::build_vfs`] mount
/// (#108). Returns `(vfs, was_full_rebuild)`.
fn rescope_or_build_vfs_with(
    current: &Vfs,
    fs_game: &str,
    force_rebuild: bool,
    configure: impl FnOnce(&mut Vfs),
) -> Result<(Vfs, bool), String> {
    let mut config = current.config().clone();
    fs_game.clone_into(&mut config.fs_game);
    let managed_paks = crate::config::enabled_managed_paks(&config.home_path);
    if !force_rebuild && current.can_rescope_for(&config, &managed_paks) {
        Ok((current.rescoped_with(configure), false))
    } else {
        crate::config::build_vfs(config)
            .map(|mut vfs| {
                configure(&mut vfs);
                (vfs, true)
            })
            .map_err(|e| e.to_string())
    }
}

/// Reuses `current` via [`Vfs::rescoped`] whenever `fs_game` and the on-disk `.pk3` metadata
/// fingerprint are unchanged and `force_rebuild` is `false`; otherwise performs a full
/// [`crate::config::build_vfs`] mount (#108). Returns `(vfs, was_full_rebuild)`.
fn rescope_or_build_vfs(
    current: &Vfs,
    fs_game: &str,
    force_rebuild: bool,
) -> Result<(Vfs, bool), String> {
    rescope_or_build_vfs_with(current, fs_game, force_rebuild, |_| {})
}

fn needs_full_vfs_rebuild(current: &Vfs, fs_game: &str, force_rebuild: bool) -> bool {
    if force_rebuild {
        return true;
    }
    let mut config = current.config().clone();
    fs_game.clone_into(&mut config.fs_game);
    let managed_paks = crate::config::enabled_managed_paks(&config.home_path);
    !current.can_rescope_for(&config, &managed_paks)
}

/// Remounts (or rescopes) the VFS for `fs_game` with the gamestate's pure/map manifest and
/// publishes it to the session, renderer and audio (`FS_ConditionalRestart` +
/// `FS_PureServerSetLoadedPaks`).
fn remount_vfs(
    commands: &mut Commands,
    session: &mut ClientGameSession,
    fs_game: &str,
    gamestate: &etgold_net::Gamestate,
    force_rebuild: bool,
) -> Result<bool, String> {
    remount_vfs_slot(
        commands,
        &mut session.vfs,
        fs_game,
        gamestate,
        force_rebuild,
    )
}

fn remount_vfs_slot(
    commands: &mut Commands,
    vfs_slot: &mut Option<Arc<Vfs>>,
    fs_game: &str,
    gamestate: &etgold_net::Gamestate,
    force_rebuild: bool,
) -> Result<bool, String> {
    let Some(current) = vfs_slot.as_deref() else {
        return Ok(false);
    };
    let (vfs, rebuilt) =
        rescope_or_build_vfs_with(current, fs_game, force_rebuild, |vfs| {
            gamestate.apply_to_vfs(vfs);
        })?;
    let resource = MapVfsResource::new(vfs);
    *vfs_slot = Some(Arc::clone(&resource.vfs));
    commands.insert_resource(AudioVfs(Arc::clone(&resource.vfs)));
    commands.insert_resource(resource);
    Ok(rebuilt)
}

fn publish_vfs(
    commands: &mut Commands,
    vfs_slot: &mut Option<Arc<Vfs>>,
    map_vfs: Option<&mut MapVfsResource>,
    audio_vfs: Option<&mut AudioVfs>,
    resource: MapVfsResource,
) {
    let shared = Arc::clone(&resource.vfs);
    *vfs_slot = Some(Arc::clone(&shared));
    match audio_vfs {
        Some(audio) => audio.0 = shared,
        None => commands.insert_resource(AudioVfs(shared)),
    }
    match map_vfs {
        Some(slot) => *slot = resource,
        None => commands.insert_resource(resource),
    }
}

/// Mounts the VFS for a demo gamestate in unpure scoped mode (activates `dlcache` paks listed in
/// `sv_referencedPaks` and excludes unrelated custom map paks without pure-checksum lockouts).
pub(crate) fn mount_for_demo_gamestate(
    commands: &mut Commands,
    vfs_slot: &mut Option<Arc<Vfs>>,
    map_vfs: Option<&mut MapVfsResource>,
    audio_vfs: Option<&mut AudioVfs>,
    gamestate: &etgold_net::Gamestate,
) {
    let Some(current) = vfs_slot.as_deref() else {
        return;
    };
    let info = gamestate.system_info();
    let game = info
        .get("fs_game")
        .map(str::trim)
        .filter(|g| !g.is_empty() && !etgold_net::invalid_game_dir(g))
        .map(str::to_owned)
        .unwrap_or_else(|| current.config().fs_game.clone());
    match rescope_or_build_vfs_with(current, &game, false, |vfs| {
        gamestate.apply_demo_to_vfs(vfs);
    }) {
        Ok((vfs, rebuilt)) => {
            publish_vfs(
                commands,
                vfs_slot,
                map_vfs,
                audio_vfs,
                MapVfsResource::new(vfs),
            );
            info!(
                fs_game = %game,
                map = ?gamestate.map_name(),
                rebuilt,
                "mounted VFS for demo gamestate"
            );
        }
        Err(err) => warn!(%err, fs_game = %game, "VFS mount for demo gamestate failed"),
    }
}

/// Rescopes (or remounts) a clean unscoped VFS (re-quarantining `dlcache` archives and clearing
/// any server, demo, or local map scope) when returning to the main menu or switching from server
/// play into a local map.
pub(crate) fn reset_vfs_to_unscoped(
    commands: &mut Commands,
    vfs_slot: &mut Option<Arc<Vfs>>,
    map_vfs: Option<&mut MapVfsResource>,
    audio_vfs: Option<&mut AudioVfs>,
) {
    let Some(current) = vfs_slot.as_deref() else {
        return;
    };
    if !current.is_server_scoped() && current.active_map_scope().is_none() {
        return;
    }
    let game = current.config().fs_game.clone();
    match rescope_or_build_vfs(current, &game, false) {
        Ok((vfs, _)) => {
            publish_vfs(
                commands,
                vfs_slot,
                map_vfs,
                audio_vfs,
                MapVfsResource::new(vfs),
            );
        }
        Err(err) => warn!(%err, "VFS reset to unscoped state failed"),
    }
}

/// Mounts (or rescopes) the server's `fs_game` and pure/referenced manifest as soon as a gamestate
/// arrives, before the referenced-pak comparison (`CL_SystemInfoChanged` +
/// `FS_ConditionalRestart` run before `Com_InitDownloads` in ET). Without this the download check
/// runs against the previously mounted game folder and fetches paks the install already has.
pub(crate) fn mount_for_gamestate(
    commands: &mut Commands,
    vfs_slot: &mut Option<Arc<Vfs>>,
    state: &mut SystemInfoState,
    gamestate: &etgold_net::Gamestate,
) {
    let info = gamestate.system_info();
    let raw_game = info.get("fs_game").unwrap_or_default();
    let game = if etgold_net::invalid_game_dir(raw_game.trim()) {
        warn!(value = raw_game, "ignoring invalid fs_game in gamestate");
        "etmain"
    } else {
        target_game_dir(raw_game)
    };
    let manifest = vfs_manifest_for_gamestate(gamestate);
    let pure = manifest.as_ref().is_some_and(|m| m.pure);
    let game_changed = vfs_slot
        .as_deref()
        .is_some_and(|v| !v.config().fs_game.eq_ignore_ascii_case(game));
    if game_changed || manifest != state.vfs_manifest || state.force_rebuild {
        state.pending_remount = None;
        match remount_vfs_slot(commands, vfs_slot, game, gamestate, state.force_rebuild) {
            Ok(rebuilt) => {
                info!(
                    fs_game = game,
                    pure, rebuilt, "mounted VFS for server gamestate"
                );
                state.vfs_manifest = manifest;
                state.force_rebuild = false;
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
#[allow(clippy::too_many_arguments)]
pub fn systeminfo_system(
    mut commands: Commands,
    mut session: ResMut<ClientGameSession>,
    mut cvars: ResMut<CvarStore>,
    mut console: ResMut<ConsoleState>,
    mut state: ResMut<SystemInfoState>,
    mut vehicle_defs: Option<ResMut<crate::render::vehicles::ClientVehicleDefs>>,
    mut last_svcvar_check: Local<Option<(u64, u64)>>,
    mut last_uinfo_gen: Local<Option<u64>>,
) {
    let connected = session
        .net
        .as_ref()
        .is_some_and(|n| n.state() >= ConnectionState::Connected && n.gamestate().is_some());

    if !connected {
        *last_svcvar_check = None;
        state.pending_remount = None;
        // `vfs_manifest` alone is enough: a drop right after the gamestate mounted a scoped/pure
        // VFS (before systeminfo was applied) must still restore the clean unscoped filesystem.
        if state.last_systeminfo.is_some()
            || state.vfs_manifest.is_some()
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
            state.force_rebuild = false;
            // Leaving a server unrestricts the filesystem and re-quarantines `dlcache`.
            if state.vfs_manifest.take().is_some() {
                let game = session
                    .vfs
                    .as_deref()
                    .map(|v| v.config().fs_game.clone())
                    .unwrap_or_else(|| BASE_GAME.to_owned());
                let unpure = etgold_net::Gamestate::default();
                if let Err(err) = remount_vfs(&mut commands, &mut session, &game, &unpure, false) {
                    warn!(%err, "VFS remount after disconnect failed");
                }
            }
        }
    } else {
        if let Some(mut pending) = state.pending_remount.take() {
            if let Some(result) = bevy::tasks::futures::check_ready(&mut pending.task) {
                match result {
                    Ok(resource) => {
                        let shared = Arc::clone(&resource.vfs);
                        session.vfs = Some(Arc::clone(&shared));
                        crate::bridge::net_loop::sync_cgame_vehicle_defs(
                            &mut session.cgame,
                            Some(shared.as_ref()),
                            vehicle_defs.as_deref_mut(),
                        );
                        commands.insert_resource(AudioVfs(shared));
                        commands.insert_resource(resource);
                        state.vfs_manifest = pending.manifest;
                        state.force_rebuild = false;
                        info!(
                            fs_game = %pending.fs_game,
                            pure = pending.pure,
                            "completed background VFS remount for server"
                        );
                    }
                    Err(err) => {
                        state.force_rebuild = false;
                        warn!(
                            %err,
                            fs_game = %pending.fs_game,
                            "background VFS remount for server failed"
                        );
                    }
                }
            } else {
                state.pending_remount = Some(pending);
            }
        }

        let Some(gs) = session.net.as_ref().and_then(|n| n.gamestate()) else {
            return;
        };
        // CG_UpdateSvCvars (re-parsed only when `CS_SVCVAR` changed). The string is numbered
        // per mod (No Quarter: 40; ETJump has none and keeps its own string at 41).
        let svcvar = session
            .cgame
            .state
            .wire_configstring_index(CS_SVCVAR)
            .and_then(|index| gs.configstrings.get(&index))
            .map_or("", String::as_str);
        if state.sv_cvars.update(svcvar, &cvars.0) {
            state.sv_cvars_version = state.sv_cvars_version.wrapping_add(1);
        }

        // CL_SystemInfoChanged.
        let sysinfo = gs
            .configstrings
            .get(&CS_SYSTEMINFO)
            .map_or("", String::as_str);
        let next_manifest = vfs_manifest_for_gamestate(gs);
        if state.last_systeminfo.as_deref() != Some(sysinfo)
            || next_manifest != state.vfs_manifest
            || state.force_rebuild
        {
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
            let manifest_changed = next_manifest != state.vfs_manifest;
            if game_changed || manifest_changed || state.force_rebuild {
                let already_pending = state.pending_remount.as_ref().is_some_and(|p| {
                    p.fs_game.eq_ignore_ascii_case(game) && p.manifest == next_manifest
                });
                if !already_pending {
                    let gs = session
                        .net
                        .as_ref()
                        .and_then(|n| n.gamestate())
                        .cloned()
                        .unwrap_or_default();
                    let async_rebuild = session
                        .vfs
                        .as_deref()
                        .filter(|v| needs_full_vfs_rebuild(v, game, state.force_rebuild))
                        .and_then(|v| {
                            let pool = AsyncComputeTaskPool::try_get()?;
                            let mut config = v.config().clone();
                            game.clone_into(&mut config.fs_game);
                            Some((pool, config))
                        });
                    if let Some((pool, config)) = async_rebuild {
                        let fs_game = game.to_owned();
                        let pure = change.pure;
                        let task = pool.spawn(async move {
                            let mut vfs =
                                crate::config::build_vfs(config).map_err(|e| e.to_string())?;
                            gs.apply_to_vfs(&mut vfs);
                            Ok(MapVfsResource::new(vfs))
                        });
                        state.pending_remount = Some(PendingVfsRemount {
                            fs_game,
                            pure,
                            manifest: next_manifest,
                            task,
                        });
                    } else {
                        state.pending_remount = None;
                        match remount_vfs(
                            &mut commands,
                            &mut session,
                            game,
                            &gs,
                            state.force_rebuild,
                        ) {
                            Ok(rebuilt) => {
                                info!(
                                    fs_game = game,
                                    pure = change.pure,
                                    rebuilt,
                                    "remounted VFS for server"
                                );
                                state.vfs_manifest = next_manifest;
                                state.force_rebuild = false;
                            }
                            Err(err) => {
                                state.force_rebuild = false;
                                warn!(%err, fs_game = game, "VFS remount for server failed");
                            }
                        }
                    }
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
            vfs_manifest: Some(VfsManifest {
                pure: true,
                checksum_feed: 42,
                sv_paks: "123".to_owned(),
                sv_referenced_paks: String::new(),
                map_name: "radar".to_owned(),
            }),
            ..SystemInfoState::default()
        };
        state.invalidate_vfs_mount();
        assert!(state.last_systeminfo.is_none());
        assert!(state.vfs_manifest.is_none());
    }

    #[test]
    fn vfs_manifest_tracks_referenced_paks_and_map_changes() {
        let mut gs_radar = etgold_net::Gamestate {
            checksum_feed: 100,
            ..etgold_net::Gamestate::default()
        };
        gs_radar
            .configstrings
            .insert(0, r"\mapname\radar".to_owned());
        gs_radar.configstrings.insert(
            1,
            r"\sv_pure\1\sv_paks\10 20\sv_referencedPaks\10".to_owned(),
        );

        let mut gs_xmas = gs_radar.clone();
        gs_xmas
            .configstrings
            .insert(0, r"\mapname\radar_xmas".to_owned());
        gs_xmas.configstrings.insert(
            1,
            r"\sv_pure\1\sv_paks\10 20\sv_referencedPaks\10 20".to_owned(),
        );

        let m_radar = vfs_manifest_for_gamestate(&gs_radar);
        let m_xmas = vfs_manifest_for_gamestate(&gs_xmas);
        assert_ne!(
            m_radar, m_xmas,
            "map or sv_referencedPaks change must trigger VFS remount even with identical sv_paks"
        );

        // Unpure server with sv_referencedPaks still produces a scoped manifest.
        let mut gs_unpure = etgold_net::Gamestate::default();
        gs_unpure
            .configstrings
            .insert(0, r"\mapname\radar".to_owned());
        gs_unpure
            .configstrings
            .insert(1, r"\sv_pure\0\sv_referencedPaks\10".to_owned());
        let m_unpure = vfs_manifest_for_gamestate(&gs_unpure).expect("unpure server scoped");
        assert!(!m_unpure.pure);
        assert_eq!(m_unpure.sv_referenced_paks, "10");
        assert_eq!(m_unpure.map_name, "radar");

        assert!(vfs_manifest_for_gamestate(&etgold_net::Gamestate::default()).is_none());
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

    #[test]
    fn rescope_or_build_vfs_reuses_layers_until_game_or_disk_paks_change() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        use zip::{CompressionMethod, ZipWriter};

        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("etgold-sysinfo-rescope-{pid}"));
        let _ = std::fs::remove_dir_all(&root);
        let base = root.join("base");
        let home = root.join("home");
        std::fs::create_dir_all(base.join("etmain")).unwrap();
        std::fs::create_dir_all(base.join("legacy")).unwrap();
        std::fs::create_dir_all(home.join("etmain/dlcache")).unwrap();

        let write_pk3 = |path: &std::path::Path, entry: &str, bytes: &[u8]| {
            let file = std::fs::File::create(path).unwrap();
            let mut writer = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            writer.start_file(entry, opts).unwrap();
            writer.write_all(bytes).unwrap();
            writer.finish().unwrap();
        };
        write_pk3(&base.join("etmain/pak0.pk3"), "maps/oasis.bsp", b"oasis");

        let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&base, &home, "etmain"))
            .expect("mount");

        // Same fs_game and unchanged disk paks -> fast rescope (no full rebuild).
        assert!(!needs_full_vfs_rebuild(&vfs, "etmain", false));
        let (rescoped, rebuilt) = rescope_or_build_vfs(&vfs, "etmain", false).unwrap();
        assert!(!rebuilt);
        assert_eq!(
            vfs.active_layer_signature(),
            rescoped.active_layer_signature()
        );

        // `force_rebuild` (e.g. after `invalidate_vfs_mount`) forces a full rebuild.
        assert!(needs_full_vfs_rebuild(&vfs, "etmain", true));
        let (_, rebuilt_forced) = rescope_or_build_vfs(&vfs, "etmain", true).unwrap();
        assert!(rebuilt_forced);

        // Changing `fs_game` forces a full rebuild.
        assert!(needs_full_vfs_rebuild(&vfs, "legacy", false));
        let (legacy_vfs, rebuilt_mod) = rescope_or_build_vfs(&vfs, "legacy", false).unwrap();
        assert!(rebuilt_mod);
        assert_eq!(legacy_vfs.config().fs_game, "legacy");

        // Adding a downloaded `.pk3` into `dlcache/` triggers a full rebuild even for same fs_game.
        write_pk3(
            &home.join("etmain/dlcache/new_dl.pk3"),
            "maps/new_dl.bsp",
            b"dl",
        );
        assert!(needs_full_vfs_rebuild(&vfs, "etmain", false));
        let (reindexed, rebuilt_dl) = rescope_or_build_vfs(&vfs, "etmain", false).unwrap();
        assert!(rebuilt_dl);
        assert!(reindexed.exists_discoverable("maps/new_dl.bsp"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
