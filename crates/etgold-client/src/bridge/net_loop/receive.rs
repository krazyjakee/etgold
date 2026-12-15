//! `PreUpdate` socket receive/event routing and `Update` map-load completion (`finish_loading_system`).

use std::fmt::Write as _;
use std::sync::Arc;

use bevy::ecs::change_detection::Tick;
use bevy::ecs::system::SystemChangeTick;
use bevy::platform::time::Instant;
use bevy::prelude::*;
use etgold_cgame::{CGameModule, CGameRuntime};
use etgold_cvar::{CmdArgs, strip_colors};
use etgold_net::{ClientEvent, OobPacket, userinfo_from_cvars};
use etgold_physics::ClipMap;
use tracing::{debug, info, warn};

use super::connection::{print_console, reset_game};
use super::{
    CvarEngine, DONEDL_MAX_RESENDS, DONEDL_RESEND_SECS, LinkPhase, LinkState,
    MAP_LOAD_TIMEOUT_SECS, normalize_map_name,
};
use crate::bridge::ClientGameSession;
use crate::bridge::download::{missing_downloads, missing_pak_names, referenced_paks};
use crate::render::{LoadMapRequest, LoadedMapAssets, MapCollision};
use crate::ui::connection::{ConnectionUiState, classify_drop};
use crate::ui::console::ConsolePrintEvent;
use crate::ui::{CvarStore, NetGraphHistory, NetGraphSample, ServerBrowserState, UiScreen};

/// Audio parameters used by [`net_receive_system`] for server music updates and disconnect
/// cleanup.
#[derive(bevy::ecs::system::SystemParam)]
pub struct NetAudioParams<'w> {
    /// Background music commands (`CS_MUSIC`, `CS_MUSIC_QUEUE`, `mu_*`, `snd_fade`).
    pub music: MessageWriter<'w, crate::audio::MusicCommand>,
    /// Clears entity looping and channel sounds on disconnect.
    pub clear_sounds: MessageWriter<'w, crate::audio::ClearLoopingSoundsEvent>,
    /// Active map `.sps` speakers, cleared on disconnect.
    pub speakers: Option<ResMut<'w, crate::audio::ScriptSpeakers>>,
}

/// Parses live server commands affecting music, including mid-match `cs 2` (`CS_MUSIC`),
/// `cs 27` (`CS_MUSIC_QUEUE`), and `mu_*` / `snd_fade` / `rockandroll`.
#[must_use]
pub fn music_command_for_server_command(command: &str) -> Option<crate::audio::MusicCommand> {
    crate::audio::parse_music_server_command(command)
}

/// Synchronize data-driven vehicle definitions (`CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END`)
/// from the active `sv_pure`-enforced VFS into both `cgame` and the client
/// [`crate::render::vehicles::ClientVehicleDefs`] resource.
pub fn sync_cgame_vehicle_defs(
    cgame: &mut CGameRuntime,
    vfs: Option<&etgold_vfs::Vfs>,
    client_defs: Option<&mut crate::render::vehicles::ClientVehicleDefs>,
) {
    if let Some(defs) = client_defs {
        defs.sync_from_cgame(cgame, vfs);
    } else if !cgame.state.vehicle_def_wire_entries.is_empty()
        && let Some(vfs) = vfs
    {
        let report = cgame.load_vehicle_defs(true, |path| vfs.read_text(path).ok());
        info!(
            loaded = report.loaded,
            skipped = report.skipped,
            total = cgame.state.vehicle_defs.len(),
            "loaded data-driven vehicle definitions from VFS"
        );
    }
}

/// Extracts a cleaned mod anti-cheat violation notice (e.g. N!tmod `NxAC Server - Slot #...`)
/// from an incoming reliable server command so a subsequent silent drop or timeout can explain
/// why the server cut the connection.
#[must_use]
pub(super) fn extract_anticheat_notice(command: &str) -> Option<String> {
    let args = CmdArgs::tokenize(command);
    if !matches!(args.argv(0), "cpm" | "cp" | "print" | "chat" | "bp") {
        return None;
    }
    let no_loc = args.argv(1).replace("[lon]", "").replace("[lof]", "");
    let clean = strip_colors(&no_loc)
        .replace(['\r', '\n'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if clean.is_empty() {
        return None;
    }
    let lower = clean.to_ascii_lowercase();
    let is_nxac = lower.contains("nxac")
        && (lower.contains("violation")
            || lower.contains("wallhack")
            || lower.contains("gamehack")
            || lower.contains("unknown_client_binary")
            || lower.contains("cvar scan")
            || lower.contains("memory module")
            || lower.contains("slot #"));
    let is_etpro_ac = lower.contains("etpro") && lower.contains("anticheat");
    (is_nxac || is_etpro_ac).then_some(clean)
}

/// Appends context about an enforced closed-source mod anti-cheat (e.g. `N!tmod NxAC` or
/// `ETPro b_anticheat`) and any recent violation notice onto a connection drop message.
pub(super) fn append_mod_anticheat_hint(
    message: &mut String,
    enforced_ac: Option<&str>,
    anticheat_notice: Option<&str>,
) {
    if let Some(notice) = anticheat_notice {
        if !message.contains(notice) {
            message.push_str("\n\nLast anti-cheat notice: ");
            message.push_str(notice);
        }
        let ac_name = enforced_ac.unwrap_or("mod anti-cheat");
        let _ = write!(
            message,
            "\n\nThis server enforces closed-source {ac_name}, \
             which ETGold's native client does not run."
        );
    } else if let Some(ac_name) = enforced_ac {
        let _ = write!(
            message,
            "\n\nNote: This server enforces {ac_name}, \
             which requires the mod's closed-source client binary and may refuse ETGold."
        );
    }
}

/// `PreUpdate`: cvar sync, socket poll, and event routing into the cgame.
#[allow(clippy::too_many_arguments)]
pub fn net_receive_system(
    time: Res<Time<Real>>,
    cvars: Res<CvarStore>,
    mut session: ResMut<ClientGameSession>,
    mut console: MessageWriter<ConsolePrintEvent>,
    mut netgraph: ResMut<NetGraphHistory>,
    mut browser: ResMut<ServerBrowserState>,
    mut load_map: MessageWriter<LoadMapRequest>,
    mut audio: NetAudioParams<'_>,
    mut ui_cmds: MessageWriter<crate::ui::stats::UiServerCommand>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut connection_ui: ResMut<ConnectionUiState>,
    mut commands: Commands,
    mut sysinfo: ResMut<crate::net_features::sysinfo::SystemInfoState>,
    (mut decal_pool, mut vehicle_defs, mut map_vfs, mut audio_vfs): (
        Option<ResMut<crate::vfx::DecalPool>>,
        Option<ResMut<crate::render::vehicles::ClientVehicleDefs>>,
        Option<ResMut<crate::render::MapVfsResource>>,
        Option<ResMut<crate::audio::AudioVfs>>,
    ),
    ticks: SystemChangeTick,
) {
    if session.net.is_none() && session.link.drop_reason.is_none() {
        return;
    }
    let now_secs = time.elapsed_secs_f64();
    let session = &mut *session;
    // Re-sync data-driven vehicle definitions whenever the active VFS changes (e.g. local map
    // scoping in `bsp_loader/pipeline.rs` or background pure VFS remounts in `sysinfo.rs`);
    // `sync_from_cgame` short-circuits in O(1) when `(revision, vfs_ptr)` is unchanged.
    if let Some(defs) = vehicle_defs.as_deref_mut() {
        defs.sync_from_cgame(&mut session.cgame, session.vfs.as_deref());
    }
    let mut dropped = session.link.drop_reason.take();

    if let Some(net) = session.net.as_mut() {
        // 1. Runtime cvars and userinfo changes.
        // `CL_CheckUserinfo`: the userinfo (incl. `cl_wwwDownload`) is only ever replaced here,
        // so a change is always diffed against what the server last got and sent to it.
        if cvars.is_changed() {
            net.config_mut().apply_cvars(&cvars.0);
            net.sync_config();
            let mut info = userinfo_from_cvars(&cvars.0, &net.config().userinfo);
            if session.link.hosted {
                let _ = info.set(
                    "password",
                    net.config().userinfo.get("password").unwrap_or(""),
                );
            }
            if info.to_wire_string() != net.config().userinfo.to_wire_string()
                && let Err(err) = net.update_userinfo(info)
            {
                warn!(%err, "failed to queue userinfo update");
            }
        }

        // 2. Poll.
        let events = net.poll().unwrap_or_else(|err| {
            debug!(%err, "net poll error");
            Vec::new()
        });
        session.link.net_realtime = Some(Instant::now());

        // 3. Route events.
        for event in events {
            match event {
                ClientEvent::StateChanged { from, to } => {
                    debug!(?from, ?to, "connection state changed");
                }
                ClientEvent::ProfileDetected { profile, .. } => {
                    info!(?profile, "server protocol dialect detected");
                }
                ClientEvent::Gamestate(gs) => {
                    if let Some(pool) = decal_pool.as_deref_mut() {
                        crate::vfx::decals::clear_decal_pool(&mut commands, pool);
                    }
                    audio
                        .music
                        .write(crate::audio::MusicCommand::Stop { fade_out_ms: 0 });
                    for m in crate::audio::music_from_configstrings(&gs.configstrings) {
                        audio.music.write(m);
                    }
                    let was_binoc_zoom_latched = session.cgame.weapon_selection.binoc_zoom_latched;
                    let mut engine = CvarEngine {
                        cvars: &cvars.0,
                        clipmap: ClipMap::empty(),
                        no_predict: false,
                    };
                    if let Err(err) = session.cgame.init(&mut engine) {
                        warn!(%err, "cgame init failed");
                    }
                    if let Err(err) = session.cgame.on_gamestate(&gs) {
                        warn!(%err, "cgame rejected gamestate");
                    }
                    let map = normalize_map_name(&session.cgame.state.match_info.map_name);
                    if map.is_empty() {
                        dropped = Some("Server sent no mapname in CS_SERVERINFO".to_owned());
                        let _ = net.disconnect();
                        break;
                    }

                    // `CL_SystemInfoChanged` / `FS_ConditionalRestart` first, so the pak
                    // comparison sees the server's game folder and pure manifest.
                    crate::net_features::sysinfo::mount_for_gamestate(
                        &mut commands,
                        &mut session.vfs,
                        &mut sysinfo,
                        &gs,
                    );
                    sync_cgame_vehicle_defs(
                        &mut session.cgame,
                        session.vfs.as_deref(),
                        vehicle_defs.as_deref_mut(),
                    );
                    // `Com_InitDownloads`: fetch referenced paks we do not have.
                    if let Some(vfs) = session.vfs.as_deref() {
                        let system_info = gs.system_info();
                        let referenced = referenced_paks(&system_info);
                        let have: std::collections::HashSet<i32> =
                            vfs.paks().iter().map(|p| p.checksum).collect();
                        session.link.missing_paks = missing_pak_names(&referenced, &have);
                        let allow = cvars.0.get_i32("cl_allowDownload").unwrap_or(1) != 0;
                        let home = vfs.config().home_path.clone();
                        let fs_game = vfs.config().fs_game.clone();
                        if allow && !session.link.missing_paks.is_empty() {
                            match missing_downloads(
                                &referenced,
                                &have,
                                &fs_game,
                                |rel| home.join(rel).exists(),
                                session.download.downloaded(),
                            ) {
                                Ok(files) if !files.is_empty() => {
                                    info!(count = files.len(), "downloading missing paks");
                                    session.link.phase = LinkPhase::Downloading;
                                    session.link.phase_started_secs = now_secs;
                                    let server = net.server_addr();
                                    session.download.set_mirror_settings(
                                        crate::bridge::download::MirrorSettings::from_cvars(
                                            &cvars.0,
                                        ),
                                    );
                                    let quic_on =
                                        cvars.0.get_i32("cl_quicDownload").unwrap_or(1) != 0;
                                    session.download.set_quic_offer(
                                        quic_on
                                            .then(|| {
                                                crate::bridge::download::quicdl_offer(
                                                    &system_info,
                                                    server,
                                                    net.client_num(),
                                                    net.challenge(),
                                                )
                                            })
                                            .flatten(),
                                    );
                                    for cmd in session.download.start(files, home, server) {
                                        let _ = net.queue_reliable_command(cmd);
                                    }
                                    continue;
                                }
                                Ok(_) => {}
                                Err(err) => {
                                    dropped = Some(err);
                                    let _ = net.disconnect();
                                    break;
                                }
                            }
                        }
                    }
                    info!(map = %map, "gamestate received; loading server map");
                    let missing = std::mem::take(&mut session.link.missing_paks);
                    let hosted = session.link.hosted;
                    session.link =
                        LinkState::enter(LinkPhase::Loading { map: map.clone() }, now_secs);
                    session.link.hosted = hosted;
                    if was_binoc_zoom_latched {
                        session
                            .link
                            .pending_output
                            .console_commands
                            .push("-zoom".to_owned());
                    }
                    session.link.missing_paks = missing;
                    session.link.map_requested_tick = Some(ticks.this_run());
                    load_map.write(LoadMapRequest { map_name: map });
                }
                ClientEvent::ServerCommand { command, .. } => {
                    if let Some(notice) = extract_anticheat_notice(&command) {
                        session.link.last_anticheat_notice = Some(notice);
                    }
                    ui_cmds.write(crate::ui::stats::UiServerCommand(command.clone()));
                    if let Some(m) = music_command_for_server_command(&command) {
                        audio.music.write(m);
                    }
                    let prev_vehicle_defs_rev = session.cgame.state.vehicle_defs_revision;
                    match session.cgame.on_server_command(&command) {
                        Ok(out) => session.link.pending_output.extend(out),
                        Err(err) => debug!(%err, command = %command, "cgame server command failed"),
                    }
                    if session.cgame.state.vehicle_defs_revision != prev_vehicle_defs_rev {
                        sync_cgame_vehicle_defs(
                            &mut session.cgame,
                            session.vfs.as_deref(),
                            vehicle_defs.as_deref_mut(),
                        );
                    }
                }
                ClientEvent::Snapshot(snap) => {
                    if !snap.valid {
                        continue;
                    }
                    if let Err(err) = session.cgame.on_snapshot(snap) {
                        debug!(%err, "cgame rejected snapshot");
                    }
                }
                ClientEvent::Print { message, .. } => print_console(&mut console, &message),
                // The following `Disconnected(et://...)` opens the redirect confirmation.
                ClientEvent::Redirect(url) => {
                    console.write(ConsolePrintEvent(format!(
                        "Server is full, redirect to: {url}"
                    )));
                }
                ClientEvent::Download(msg) => {
                    let step = session.download.on_message(msg);
                    for cmd in step.commands {
                        let _ = net.queue_reliable_command(cmd);
                    }
                    if let Some(err) = step.error {
                        dropped = Some(err);
                        session.download.reset();
                        let _ = net.disconnect();
                        break;
                    }
                }
                ClientEvent::Oob(OobPacket::InfoResponse(info)) => {
                    console.write(ConsolePrintEvent(format!(
                        "{}: {}ms",
                        info.address, info.ping_ms
                    )));
                }
                ClientEvent::Oob(OobPacket::StatusResponse(status)) => {
                    print_console(&mut console, &status.to_console_text());
                }
                ClientEvent::Oob(OobPacket::PunkBuster(pb)) => {
                    tracing::debug!(
                        tag = ?pb.tag_char(),
                        len = pb.payload.len(),
                        "received PunkBuster OOB packet from server"
                    );
                }
                ClientEvent::Disconnected(reason) => {
                    dropped = Some(reason.unwrap_or_else(|| "Disconnected from server".to_owned()));
                }
                ClientEvent::ChallengeReceived(_) | ClientEvent::Oob(_) => {}
            }
        }

        // Lagometer / netgraph.
        let frame_time_ms = time.delta_secs() * 1000.0;
        for stats in net.drain_snapshot_stats() {
            let dropped_packets = stats.dropped_packets.max(0) as f32;
            netgraph.push(NetGraphSample {
                snapshot_latency_ms: if (0..999).contains(&stats.ping_ms) {
                    stats.ping_ms as f32
                } else {
                    0.0
                },
                packet_loss_pct: dropped_packets / (dropped_packets + 1.0) * 100.0,
                prediction_error_units: session.cgame.prediction.last_prediction_error,
                frame_time_ms,
            });
        }

        if dropped.is_none()
            && matches!(session.link.phase, LinkPhase::Loading { .. })
            && now_secs - session.link.phase_started_secs > MAP_LOAD_TIMEOUT_SECS
        {
            let _ = net.disconnect();
            dropped = Some("Could not load the server's map (missing .pk3?)".to_owned());
        }

        // `donedl` goes out once; if the server drops it (or its gamestate is lost), ask again
        // instead of leaving the download screen up forever.
        if dropped.is_none()
            && session.link.phase == LinkPhase::Downloading
            && !session.download.is_active()
            && let Some(sent) = session.link.donedl_sent_secs
            && now_secs - sent > DONEDL_RESEND_SECS
        {
            if session.link.donedl_resends >= DONEDL_MAX_RESENDS {
                let _ = net.disconnect();
                dropped = Some("Server sent no game state after the download".to_owned());
            } else {
                session.link.donedl_resends += 1;
                warn!(
                    attempt = session.link.donedl_resends,
                    "no gamestate after donedl; asking again"
                );
                let _ = net.queue_reliable_command("donedl");
                session.link.donedl_sent_secs = Some(now_secs);
            }
        }
    }

    if let Some(reason) = dropped {
        warn!(%reason, "connection closed");
        let was_live = session.link.phase != LinkPhase::Idle;
        let was_active = session.link.phase == LinkPhase::Active;
        // `DL_FLAG_DISCON`: the server drops us while the HTTP download continues; the
        // download system reconnects when it finishes.
        let www_disconnect = session.download.reconnect_after && session.download.is_active();
        let missing = std::mem::take(&mut session.link.missing_paks);
        let enforced_ac = session.cgame.state.mod_flags.enforced_anticheat_label();
        let anticheat_notice = session.link.last_anticheat_notice.take();
        reset_game(session);
        if let Some(pool) = decal_pool.as_deref_mut() {
            crate::vfx::decals::clear_decal_pool(&mut commands, pool);
        }
        if let Some(speakers) = audio.speakers.as_deref_mut() {
            speakers.clear(&mut commands);
        }
        audio
            .clear_sounds
            .write(crate::audio::ClearLoopingSoundsEvent);
        if was_live {
            audio
                .music
                .write(crate::audio::MusicCommand::Stop { fade_out_ms: 0 });
        }
        if let Some(defs) = vehicle_defs.as_deref_mut() {
            defs.reset_to_builtins();
        }
        print_console(&mut console, &reason);
        if www_disconnect {
            return;
        }
        crate::net_features::sysinfo::reset_vfs_to_unscoped(
            &mut commands,
            &mut session.vfs,
            map_vfs.as_deref_mut(),
            audio_vfs.as_deref_mut(),
        );
        let server = session
            .target_server
            .take()
            .map(|t| crate::bridge::lifecycle::display_server(&t))
            .unwrap_or_default();
        session.download.reset();
        let mut message = reason.clone();
        if !missing.is_empty() && reason.to_ascii_lowercase().contains("pk3") {
            message.push_str("\n\nThe following packs are missing:\n");
            message.push_str(&missing.join("\n"));
        }
        append_mod_anticheat_hint(&mut message, enforced_ac, anticheat_notice.as_deref());
        browser.status_message = reason;
        connection_ui.dialog = Some(classify_drop(&message, &server));
        if was_active {
            next_screen.set(UiScreen::MainMenu);
        } else if was_live {
            next_screen.set(UiScreen::ServerBrowser);
        }
    }
}

/// Whether `loaded` holds `map` from a load made after the `Loading` phase requested it
/// (`requested`). A same-name map loaded earlier (local `map`, previous connection, or a
/// restart with a new checksum feed) came from another VFS mount and must not complete loading.
#[must_use]
pub fn loaded_map_is_current(
    loaded: &Res<LoadedMapAssets>,
    map: &str,
    requested: Option<Tick>,
) -> bool {
    loaded
        .map_name
        .as_deref()
        .is_some_and(|name| normalize_map_name(name) == map)
        && requested.is_none_or(|tick| loaded.is_changed_after(tick))
}

/// Map entity state the cgame needs once a map is loaded (live play and demo playback):
/// `BG_BuildSplinePaths` spline / linear-path movers (`TR_SPLINE`, `TR_LINEAR_PATH`), and
/// `SP_worldspawn` map coordinates with `CG_LoadLocations` named locations (falling back to
/// `target_location` entities).
pub fn load_cgame_map_entities(
    cgame: &mut CGameRuntime,
    vfs: Option<&etgold_vfs::Vfs>,
    bsp: &etgold_bsp::BspMap,
    map: &str,
) {
    let entities = || {
        bsp.entities
            .iter()
            .map(|e| e.properties.iter().map(|(k, v)| (k.as_str(), v.as_str())))
    };
    cgame.state.scenario_anchor = cgame
        .state
        .scenario
        .as_ref()
        .and_then(|d| d.escort.as_ref())
        .and_then(|e| e.units.get(e.marker))
        .and_then(|u| {
            bsp.entities
                .iter()
                .find(|ent| ent.get("targetname") == Some(u.target.as_str()))
        })
        .and_then(|ent| ent.inline_model_index());
    cgame.load_map_splines(entities());
    let locations = &mut cgame.state.map_locations;
    locations.load_map_entities(entities());
    if let Some(text) = vfs.and_then(|vfs| {
        ["_loc_local.dat", "_loc_override.dat", "_loc.dat"]
            .iter()
            .find_map(|suffix| vfs.read_text(&format!("maps/{map}{suffix}")).ok())
    }) {
        locations.set_location_file(&text);
    }
}

/// `Update` (after the renderer's map load): completes the loading state once the renderer holds
/// the server's map, then sends `cp`.
pub fn finish_loading_system(
    time: Res<Time<Real>>,
    loaded: Res<LoadedMapAssets>,
    map_collision: Option<Res<MapCollision>>,
    mut session: ResMut<ClientGameSession>,
    mut vehicle_defs: Option<ResMut<crate::render::vehicles::ClientVehicleDefs>>,
) {
    let LinkPhase::Loading { map } = &session.link.phase else {
        return;
    };
    let Some(bsp) = loaded.bsp.as_ref() else {
        return;
    };
    if !loaded_map_is_current(&loaded, map, session.link.map_requested_tick) {
        return;
    }
    if session.net.is_none() {
        return;
    }
    let session = &mut *session;
    let LinkPhase::Loading { map } = &session.link.phase else {
        return;
    };
    let Some(net) = session.net.as_mut() else {
        return;
    };

    let clip_matches_bsp = |clip: &ClipMap| -> bool {
        let Some(first) = bsp.models.first() else {
            return false;
        };
        let last_idx = bsp.models.len() - 1;
        let last = &bsp.models[last_idx];
        clip.model_bounds(0) == Some((first.mins, first.maxs))
            && clip.model_bounds(last_idx) == Some((last.mins, last.maxs))
            && clip.model_bounds(bsp.models.len()).is_none()
    };
    // A vanilla 2.60b server (no `cm_optimizePatchPlanes 0` in `CS_SYSTEMINFO`) builds its patch
    // bevels with the vanilla optimization; prediction must collide with the same curves. The
    // render-side `MapCollision` clip uses the ET:Legacy planes, so it is only reused when the two
    // agree (ET:Legacy server, or a map without patches).
    let vanilla_patches = etgold_physics::vanilla_patch_planes_for_server(
        net.gamestate()
            .and_then(|gs| gs.configstrings.get(&1))
            .map_or("", String::as_str),
    );
    // An ETGold World's collision only exists as the EGW-backed clip built by the map load;
    // the BSP stand-in has no brushes to rebuild it from.
    let egw_clip = loaded
        .clip
        .as_ref()
        .filter(|clip| clip.egw_world().is_some())
        .cloned();
    let reused_clip = egw_clip.or_else(|| {
        map_collision
            .as_deref()
            .and_then(|mc| mc.clip.as_ref())
            .filter(|clip| clip_matches_bsp(clip) && (!vanilla_patches || clip.patch_count() == 0))
            .cloned()
    });
    // If `LoadedMapAssets` just changed this frame and `MapCollision` exists in this app but has
    // not been refreshed by `refresh_map_fog_system` yet, wait one tick so we reuse its `ClipMap`
    // instead of building a duplicate from scratch.
    if reused_clip.is_none()
        && !vanilla_patches
        && loaded.is_changed()
        && map_collision.as_ref().is_some_and(|mc| !mc.is_changed())
    {
        return;
    }
    session.link.clipmap = Some(
        reused_clip.unwrap_or_else(|| Arc::new(ClipMap::from_bsp_for_server(bsp, vanilla_patches))),
    );
    session.cgame.state.scenario = loaded
        .egw
        .as_ref()
        .and_then(|world| etgold_bsp::scenario::Definition::load(&world.manifest));
    load_cgame_map_entities(&mut session.cgame, session.vfs.as_deref(), bsp, map);
    sync_cgame_vehicle_defs(
        &mut session.cgame,
        session.vfs.as_deref(),
        vehicle_defs.as_deref_mut(),
    );
    let queued = match &session.vfs {
        Some(vfs) => net.send_cp_from_vfs(vfs),
        None => {
            let cp = format!("cp {} @ {}", net.server_id(), net.checksum_feed());
            net.queue_reliable_command(cp)
        }
    };
    if let Err(err) = queued {
        warn!(%err, "failed to queue cp");
    }
    info!(map = %map, "map loaded; entering game");
    session.link.phase = LinkPhase::Active;
    session.link.phase_started_secs = time.elapsed_secs_f64();
}
