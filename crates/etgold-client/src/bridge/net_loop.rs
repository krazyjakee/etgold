//! Live multiplayer loop wiring [`NetClient`] into the Bevy frame in `CL_Frame` order
//! (ET:Legacy `client/cl_main.c`, `cl_input.c`, `cl_cgame.c`):
//!
//! 1. `PreUpdate` ([`net_receive_system`]): cvar sync, `NetClient::poll`, and routing of
//!    [`ClientEvent`]s (`CL_PacketEvent` / `CL_GetServerCommand` / `CL_GetSnapshot`) into the
//!    [`etgold_cgame::CGameRuntime`].
//! 2. `Update` ([`finish_loading_system`]): the loading state between `svc_gamestate` and `cp`.
//!    The map named by the `CS_SERVERINFO` `mapname` is loaded, the clip map is built, and only
//!    then the `cp` pure checksums are queued.
//! 3. `PostUpdate` ([`net_frame_system`]): `CL_SetCGameTime`, `CL_CreateNewCommands`,
//!    `CL_ReadyToSendPacket` + `CL_WritePacket`, then one cgame frame whose [`CGameOutput`]
//!    feeds camera, audio, VFX, world entities, and the HUD.
//!
//! Every per-frame `NetClient` call site lives in this file.

mod connection;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use bevy::ecs::change_detection::Tick;
use bevy::ecs::system::SystemChangeTick;
use bevy::platform::time::Instant;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use etgold_cgame::{
    CGameAudioEvent, CGameFrameInput, CGameModule, CGameOutput, CGameRuntime, ClientEngineApi,
    ScriptSpeakerAction,
};
use etgold_cvar::CvarRegistry;
// The `CL_CreateNewCommands` / `CL_ReadyToSendPacket` pacing lives in `etgold_net::pacing`
// so the live `etlded` harness drives the exact same connect path.
pub use etgold_net::pacing::{
    DEFAULT_MAX_PACKETS, MAX_MAX_PACKETS, MIN_MAX_PACKETS, PRE_GAMESTATE_PACKET_INTERVAL_MS,
    UserCmdPacing, is_lan_address, ready_to_send_packet,
};
use etgold_net::{
    ClientEvent, ConnectionState, OobPacket, create_new_usercmds_with_interval,
    send_packet_if_ready, userinfo_from_cvars,
};
use etgold_physics::ClipMap;
use glam::Vec2;
use tracing::{debug, info, warn};

use super::ClientGameSession;
use super::download::{missing_downloads, missing_pak_names, referenced_paks};
use super::viewmodels;
use crate::audio::{PlaySoundEvent, ScriptSpeakerCommand, SpeakerAction};
use crate::input::{ConsoleCommandEvent, InputState};
use crate::render::{LoadMapRequest, LoadedMapAssets, MapCollision};
use crate::ui::connection::{ConnectionUiState, classify_drop};
use crate::ui::console::ConsolePrintEvent;
use crate::ui::{
    CvarStore, HudViewModel, NetGraphHistory, NetGraphSample, ServerBrowserState, UiScreen,
};
use crate::vfx::gore::GoreSettings;
use crate::vfx::{SpawnDecalEvent, SpawnVfxEvent};

use self::connection::reset_game;
pub use self::connection::{
    clientinfo_text, configstrings_text, connect, disconnect, disconnect_on_exit_system, ping,
    print_console, rcon, reconnect, server_status,
};

/// Seconds allowed for the renderer to load the server's map before giving up.
pub const MAP_LOAD_TIMEOUT_SECS: f64 = 60.0;

/// Seconds without a gamestate after `donedl` before asking the server again.
pub const DONEDL_RESEND_SECS: f64 = 5.0;

/// `donedl` resends before giving up on a server that never answers with a gamestate.
pub const DONEDL_MAX_RESENDS: u32 = 3;

/// Client-side phase of a live connection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LinkPhase {
    /// No server connection (an idle client may still serve `ping` / `serverstatus` / `rcon`).
    #[default]
    Idle,
    /// `getchallenge` / `getinfo` / `connect` handshake until `svc_gamestate`.
    Handshake,
    /// Gamestate received; fetching missing `.pk3`s before loading (`Com_InitDownloads`).
    Downloading,
    /// Gamestate received; waiting for the renderer to load `map` before sending `cp`.
    Loading {
        /// Map name from `CS_SERVERINFO` `mapname`.
        map: String,
    },
    /// `cp` sent; usercmds are streamed and the cgame runs every frame.
    Active,
}

/// Per-connection client loop state stored in [`ClientGameSession`].
#[derive(Default)]
pub struct LinkState {
    /// Current phase.
    pub phase: LinkPhase,
    /// World collision for prediction, built once the map is loaded.
    pub clipmap: Option<Arc<ClipMap>>,
    /// Realtime (seconds) at which the current phase started.
    pub phase_started_secs: f64,
    /// Output from server commands, delivered with the next cgame frame.
    pub pending_output: CGameOutput,
    /// View angles from the previous frame, for weapon sway.
    pub last_view_angles: [f32; 2],
    /// Connection error raised during the frame, handled by the next [`net_receive_system`].
    pub drop_reason: Option<String>,
    /// Referenced paks that are not mounted (`com_missingFiles`), appended to drop reasons.
    pub missing_paks: Vec<String>,
    /// World change tick at which the `Loading` phase requested its map. Only a
    /// [`LoadedMapAssets`] changed after it counts as loaded, so a same-name map left over from
    /// an earlier load (unpure VFS, old checksum feed) cannot complete the loading state.
    pub map_requested_tick: Option<Tick>,
    /// Usercmd pacing (`CL_CreateNewCommands`) for frames sharing a `server_time` millisecond.
    pub cmd_pacing: UserCmdPacing,
    /// Password of an `et://host/password` target, stored into the `password` cvar by the next
    /// [`net_frame_system`] (`CL_Connect_f`: `Cvar_Set("password", ...)`), so the userinfo
    /// rebuilt from cvars keeps carrying it (#233).
    pub pending_password: Option<String>,
    /// Instant [`net_receive_system`] drained the socket this frame; [`net_frame_system`] runs
    /// the server clock from it, like `cls.realtime` sampled after `Com_EventLoop`.
    /// `Time<Real>` can be far older than the packets: with pipelined rendering the frame
    /// limiter pins it before the render-thread sync, so a long render stall paired that stale
    /// time with fresh snapshots, pushed `serverTimeDelta` ahead by the stall, and ETGold
    /// servers dropped the client for speedhacking.
    pub net_realtime: Option<Instant>,
    /// Realtime (seconds) of the last `donedl` whose gamestate has not arrived yet.
    pub donedl_sent_secs: Option<f64>,
    /// `donedl` resends since the download batch completed.
    pub donedl_resends: u32,
}

impl LinkState {
    fn enter(phase: LinkPhase, now_secs: f64) -> Self {
        Self {
            phase,
            phase_started_secs: now_secs,
            ..Self::default()
        }
    }
}

/// One frame of cgame output for the presentation systems (camera, world, HUD).
#[derive(Resource, Default)]
pub struct LiveFrame {
    /// Whether the cgame ran this frame.
    pub active: bool,
    /// Whether this frame was synthesized offline for a `--scene` capture (#43) rather than a
    /// live server connection or demo playback. Offline BSP brushes, scripted prop previews,
    /// free-cam, and offline `pmove` coexist when `synthetic` is `true`.
    pub synthetic: bool,
    /// `cg.time` for this frame.
    pub cg_time_ms: i32,
    /// Sub-millisecond fractional offset (`[0.0, 1.0)`) added to [`Self::cg_time_ms`] for smooth
    /// high-FPS interpolation.
    pub cg_time_sub_ms: f32,
    /// Local client slot.
    pub local_client_num: i32,
    /// `CG_DrawDisconnect` "Connection Interrupted" condition.
    pub interrupted: bool,
    /// Typed cgame output (render events are consumed by `world`, the rest by
    /// [`route_cgame_output_system`]).
    pub output: CGameOutput,
}

/// Minimal [`ClientEngineApi`] used for [`CGameModule::init`] (reads cvars only).
pub(crate) struct CvarEngine<'a> {
    pub(crate) cvars: &'a CvarRegistry,
    pub(crate) clipmap: ClipMap,
    /// Demo playback: report `cg_nopredict 1` whatever the cvar says.
    pub(crate) no_predict: bool,
}

impl CvarEngine<'_> {
    fn forced_cvar(&self, name: &str) -> Option<&'static str> {
        (self.no_predict && name.eq_ignore_ascii_case("cg_nopredict")).then_some("1")
    }
}

impl ClientEngineApi for CvarEngine<'_> {
    fn server_time_ms(&self) -> i32 {
        0
    }

    fn get_cvar(&self, name: &str) -> Option<String> {
        if let Some(value) = self.forced_cvar(name) {
            return Some(value.to_owned());
        }
        self.cvars.get(name).map(|c| c.value().to_owned())
    }

    fn get_cvar_cow(&self, name: &str) -> Option<std::borrow::Cow<'_, str>> {
        if let Some(value) = self.forced_cvar(name) {
            return Some(std::borrow::Cow::Borrowed(value));
        }
        self.cvars.get_str(name).map(std::borrow::Cow::Borrowed)
    }

    fn cvar_generation(&self) -> Option<u64> {
        Some(self.cvars.generation())
    }

    fn set_cvar(&mut self, _name: &str, _value: &str) {}

    fn get_configstring(&self, _index: u16) -> Option<&str> {
        None
    }

    fn clipmap(&self) -> &ClipMap {
        &self.clipmap
    }

    fn send_client_command(&mut self, _command: &str) {}

    fn wants_submit_output(&self) -> bool {
        false
    }

    fn submit_output(&mut self, _output: CGameOutput) {}
}

/// Bare lowercase map name (`maps/Oasis.bsp` -> `oasis`, `maps/tank_arena.egw` -> `tank_arena`).
/// Only a leading `maps/` is removed, so other directories stay part of the name (unlike
/// [`raw_map_name`]).
#[must_use]
pub fn normalize_map_name(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase().replace('\\', "/");
    let base = lower.strip_prefix("maps/").unwrap_or(&lower);
    base.strip_suffix(".bsp")
        .or_else(|| base.strip_suffix(".egw"))
        .unwrap_or(base)
        .to_owned()
}

/// `cgs.rawmapname`: lowercase last path component without `.bsp` / `.egw`
/// (`maps/Oasis.bsp` -> `oasis`).
#[must_use]
pub fn raw_map_name(name: &str) -> String {
    let lower = name.trim().replace('\\', "/").to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    base.strip_suffix(".bsp")
        .or_else(|| base.strip_suffix(".egw"))
        .unwrap_or(base)
        .to_owned()
}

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
/// from the active `sv_pure`-enforced VFS into both `cgame` and the client [`ClientVehicleDefs`]
/// resource (#168).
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
    (mut decal_pool, mut vehicle_defs): (
        Option<ResMut<crate::vfx::DecalPool>>,
        Option<ResMut<crate::render::vehicles::ClientVehicleDefs>>,
    ),
    ticks: SystemChangeTick,
) {
    if session.net.is_none() && session.link.drop_reason.is_none() {
        return;
    }
    let now_secs = time.elapsed_secs_f64();
    let session = &mut *session;
    let mut dropped = session.link.drop_reason.take();

    if let Some(net) = session.net.as_mut() {
        // 1. Runtime cvars and userinfo changes.
        // `CL_CheckUserinfo`: the userinfo (incl. `cl_wwwDownload`) is only ever replaced here,
        // so a change is always diffed against what the server last got and sent to it.
        if cvars.is_changed() {
            net.config_mut().apply_cvars(&cvars.0);
            net.sync_config();
            let info = userinfo_from_cvars(&cvars.0, &net.config().userinfo);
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
                                        super::download::MirrorSettings::from_cvars(&cvars.0),
                                    );
                                    let quic_on =
                                        cvars.0.get_i32("cl_quicDownload").unwrap_or(1) != 0;
                                    session.download.set_quic_offer(
                                        quic_on
                                            .then(|| {
                                                super::download::quicdl_offer(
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
                    session.link =
                        LinkState::enter(LinkPhase::Loading { map: map.clone() }, now_secs);
                    session.link.missing_paks = missing;
                    session.link.map_requested_tick = Some(ticks.this_run());
                    load_map.write(LoadMapRequest { map_name: map });
                }
                ClientEvent::ServerCommand { command, .. } => {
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
        // `DL_FLAG_DISCON`: the server drops us while the HTTP download continues; the
        // download system reconnects when it finishes.
        let www_disconnect = session.download.reconnect_after && session.download.is_active();
        let missing = std::mem::take(&mut session.link.missing_paks);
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
        let server = session
            .target_server
            .take()
            .map(|t| super::lifecycle::display_server(&t))
            .unwrap_or_default();
        session.download.reset();
        let mut message = reason.clone();
        if !missing.is_empty() && reason.to_ascii_lowercase().contains("pk3") {
            message.push_str("\n\nThe following packs are missing:\n");
            message.push_str(&missing.join("\n"));
        }
        browser.status_message = reason;
        connection_ui.dialog = Some(classify_drop(&message, &server));
        if was_live {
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
    // #261: a vanilla 2.60b server (no `cm_optimizePatchPlanes 0` in `CS_SYSTEMINFO`) builds
    // its patch bevels with the vanilla optimization; prediction must collide with the same
    // curves. The render-side `MapCollision` clip uses the ET:Legacy planes, so it is only
    // reused when the two agree (ET:Legacy server, or a map without patches).
    let vanilla_patches = etgold_physics::vanilla_patch_planes_for_server(
        net.gamestate()
            .and_then(|gs| gs.configstrings.get(&1))
            .map_or("", String::as_str),
    );
    // An ETGold World's collision only exists as the EGW-backed clip built by the map load
    // (#58); the BSP stand-in has no brushes to rebuild it from.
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

#[inline]
fn move_vec<T>(dst: &mut Vec<T>, src: &mut Vec<T>) {
    if src.is_empty() {
        return;
    }
    if dst.is_empty() {
        std::mem::swap(dst, src);
    } else {
        dst.append(src);
    }
}

/// Moves every event from `src` onto the end of `dst` while keeping both buffers' heap capacities
/// reusable across frames (#104).
fn move_cgame_output(dst: &mut CGameOutput, src: &mut CGameOutput) {
    let CGameOutput {
        render,
        audio,
        vfx,
        decals,
        lights,
        shots,
        hits,
        gibs,
        kill_feed,
        alerts,
        chat,
        client_commands,
        voice_chat,
        shader_remaps,
        xp_gains,
        prompts,
        console_commands,
    } = dst;
    move_vec(render, &mut src.render);
    move_vec(audio, &mut src.audio);
    move_vec(vfx, &mut src.vfx);
    move_vec(decals, &mut src.decals);
    move_vec(lights, &mut src.lights);
    move_vec(shots, &mut src.shots);
    move_vec(hits, &mut src.hits);
    move_vec(gibs, &mut src.gibs);
    move_vec(kill_feed, &mut src.kill_feed);
    move_vec(alerts, &mut src.alerts);
    move_vec(chat, &mut src.chat);
    move_vec(client_commands, &mut src.client_commands);
    move_vec(voice_chat, &mut src.voice_chat);
    move_vec(shader_remaps, &mut src.shader_remaps);
    move_vec(xp_gains, &mut src.xp_gains);
    move_vec(prompts, &mut src.prompts);
    move_vec(console_commands, &mut src.console_commands);
}

/// `PostUpdate`: server clock, usercmd, packet pacing and the cgame frame.
#[allow(clippy::too_many_arguments)]
pub fn net_frame_system(
    time: Res<Time<Real>>,
    mut cvars: ResMut<CvarStore>,
    mut input: ResMut<InputState>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut session: ResMut<ClientGameSession>,
    mut console: MessageWriter<ConsolePrintEvent>,
    mut cbuf: MessageWriter<ConsoleCommandEvent>,
    mut frame: ResMut<LiveFrame>,
    hud: Res<HudViewModel>,
    mut frame_scratch: Local<CGameOutput>,
) {
    if frame.active || frame.synthetic || frame.interrupted || !frame.output.is_empty() {
        frame.active = false;
        frame.synthetic = false;
        frame.cg_time_sub_ms = 0.0;
        frame.interrupted = false;
        frame.output.clear();
    }
    // `cl.cgameSensitivity` only applies while the cgame runs.
    if input.cgame_sensitivity != 1.0 {
        input.cgame_sensitivity = 1.0;
    }

    if session.link.pending_password.is_none()
        && session
            .net
            .as_ref()
            .is_none_or(|net| net.state() < ConnectionState::Connected)
    {
        return;
    }

    let session = &mut *session;
    // `CL_Connect_f`: `Cvar_Set("password", ...)` for an `et://host/password` target.
    if let Some(password) = session.link.pending_password.take()
        && let Err(err) = cvars.0.set("password", &password)
    {
        warn!(%err, "failed to store the et:// password in the password cvar");
    }
    let Some(net) = session.net.as_mut() else {
        return;
    };
    let state = net.state();
    if state < ConnectionState::Connected {
        return;
    }
    let cgame_running = session.link.phase == LinkPhase::Active;
    // `CL_ReadyToSendPacket` skips the one-packet-a-second limit while downloading.
    let downloading = session.download.is_active();

    // CL_SetCGameTime (decoupled from render FPS: `com_maxfps` sets the fixed usercmd/tick cadence
    // while `elapsed_ms_f64` supplies sub-millisecond interpolation precision for high-FPS renders).
    let max_fps = cvars.0.get_i32("com_maxfps").unwrap_or(125);
    let tick_msec = crate::input::pacing::tick_interval_msec(max_fps) as i32;
    // `cls.realtime`: never older than the snapshots just parsed (see `LinkState::net_realtime`).
    let sampled = session
        .link
        .net_realtime
        .take()
        .unwrap_or_else(Instant::now);
    let origin = time.first_update().unwrap_or_else(|| time.startup());
    let elapsed_ms_f64 = sampled.saturating_duration_since(origin).as_secs_f64() * 1000.0;
    let realtime_ms = elapsed_ms_f64.floor() as i32;
    let sub_ms = (elapsed_ms_f64 - elapsed_ms_f64.floor()).clamp(0.0, 0.9999) as f32;
    // `com_timescale` (`CVAR_CHEAT`: forced back to 1 unless the server allows cheats, #252).
    let timescale = cvars.0.get_f32("timescale").unwrap_or(1.0);
    let clock = match net.set_cgame_time(realtime_ms, tick_msec, timescale) {
        Ok(clock) => clock,
        Err(err) => {
            let _ = net.disconnect();
            session.link.drop_reason = Some(err.to_string());
            return;
        }
    };
    if let Some(debug) = clock.as_ref().and_then(|c| c.debug.as_deref()) {
        print_console(&mut console, debug);
    }
    let cg_time = clock.as_ref().map(|c| c.server_time);

    // CL_CreateNewCommands (decoupled fixed-interval pacing): emit exact `tick_msec` usercmd steps
    // (e.g. 8 ms at `com_maxfps 125`) regardless of render FPS, latching taps across intermediate
    // render frames and catching up cleanly on slow render frames.
    let cgame = &mut session.cgame;
    if cgame_running && let Some(target) = &hud.feedback.crosshair_target {
        cgame.set_identify_client_request(target.client_num);
    }
    // `trap_SetUserCmdValue`: the cgame owns `usercmd_t.weapon` (`cg.weaponSelect`) and
    // `identClient` (`cg.identifyClientRequest`).
    let cmd_value = cgame.user_cmd_value();
    let emitted_cmds = create_new_usercmds_with_interval(
        net,
        &mut session.link.cmd_pacing,
        cgame_running,
        cg_time,
        tick_msec,
        |server_time| {
            let mut cmd = input.last_user_cmd;
            cmd.server_time = server_time;
            cmd.weapon = cmd_value.weapon;
            cmd.ident_client = cmd_value.ident_client;
            cmd
        },
        |cmd| {
            cgame.push_usercmd(cmd);
        },
    );

    // CL_ReadyToSendPacket + CL_WritePacket.
    // On LAN/loopback, avoid sending redundant duplicate packets on intermediate high-FPS render
    // frames that didn't emit a new usercmd.
    let max_packets = cvars
        .0
        .get_i32("cl_maxpackets")
        .unwrap_or(DEFAULT_MAX_PACKETS);
    let allow_send = emitted_cmds > 0
        || downloading
        || !cgame_running
        || net.ms_since_last_send() >= tick_msec as u64;
    if allow_send
        && let Err(err) = send_packet_if_ready(net, cgame_running || downloading, max_packets)
    {
        debug!(%err, "failed to send client packet");
    }

    // One cgame render/interpolation frame.
    let (true, Some(cg_time), Some(clipmap)) =
        (cgame_running, cg_time, session.link.clipmap.clone())
    else {
        return;
    };
    let angles = [input.view_angles_deg[0], input.view_angles_deg[1]];
    let look_delta = Vec2::new(
        angles[0] - session.link.last_view_angles[0],
        angles[1] - session.link.last_view_angles[1],
    );
    session.link.last_view_angles = angles;
    let frame_input = CGameFrameInput {
        cg_time_ms: cg_time,
        sub_ms,
        tick_interval_ms: tick_msec,
        live_view_angles_deg: Some(input.view_angles_deg),
        dt_sec: time.delta_secs(),
        look_delta_deg: look_delta,
        base_fov_deg: cvars.0.get_f32("cg_fov").unwrap_or(90.0),
    };
    // `cgs.glconfig.vidWidth/Height` for the Hor+ FOV, then `CG_UpdateCvars`.
    if let Ok(window) = windows.single() {
        session.cgame.set_viewport(
            window.physical_width() as f32,
            window.physical_height() as f32,
        );
    }
    let cvar_gen = cvars.0.generation();
    let uinfo = {
        let reg = &cvars.0;
        session
            .cgame
            .update_cvars_if_changed(cvar_gen, |name| reg.get_str(name))
    };
    if let Some(uinfo) = uinfo {
        if let Err(err) = cvars.0.force_set("cg_uinfo", &uinfo) {
            debug!(%err, "failed to store cg_uinfo");
        } else {
            session.cgame.set_cvar_generation(cvars.0.generation());
        }
    }

    let out = &mut frame.output;
    if session.link.pending_output.is_empty() {
        if let Err(err) = session.cgame.tick_frame_into(&clipmap, frame_input, out) {
            debug!(%err, "cgame frame failed");
        }
    } else {
        move_cgame_output(out, &mut session.link.pending_output);
        let scratch = &mut *frame_scratch;
        match session
            .cgame
            .tick_frame_into(&clipmap, frame_input, scratch)
        {
            Ok(()) => move_cgame_output(out, scratch),
            Err(err) => debug!(%err, "cgame frame failed"),
        }
    }
    for command in out.client_commands.drain(..) {
        if let Err(err) = net.queue_reliable_command(command) {
            warn!(%err, "failed to queue cgame client command");
        }
    }
    // `trap_SendConsoleCommand` (`+reload` / `-reload`, `-zoom`, `+prone`, `followprev`).
    for command in out.console_commands.drain(..) {
        cbuf.write(ConsoleCommandEvent(command));
    }
    input.cgame_sensitivity = session.cgame.user_cmd_value().sensitivity;

    frame.active = true;
    frame.cg_time_ms = cg_time;
    frame.cg_time_sub_ms = sub_ms;
    frame.local_client_num = session.cgame.state.local_client_num;
    // `CG_DrawDisconnect` skips intermission: the server stops running `Pmove`, so
    // `ps.commandTime` freezes and the usercmd-ack check would always trip.
    frame.interrupted =
        !super::cgame_in_intermission(&session.cgame) && net.connection_interrupted(cg_time);
}

/// Maps a cgame [`CGameAudioEvent::AlertSpeaker`] into a Bevy [`ScriptSpeakerCommand`].
#[must_use]
pub fn script_speaker_command_from_cgame(ev: &CGameAudioEvent) -> Option<ScriptSpeakerCommand> {
    let CGameAudioEvent::AlertSpeaker {
        speaker_index,
        action,
    } = ev
    else {
        return None;
    };
    Some(ScriptSpeakerCommand {
        index: *speaker_index,
        action: match action {
            ScriptSpeakerAction::Toggle => SpeakerAction::Toggle,
            ScriptSpeakerAction::On => SpeakerAction::On,
            ScriptSpeakerAction::Off => SpeakerAction::Off,
        },
    })
}

/// Maps a cgame audio event into a [`PlaySoundEvent`], keeping sounds emitted by the local view
/// entity (`local_client_num`) non-spatial / head-locked (`origin: None`), matching W:ET
/// `S_Spatialize` (`if (ch->entnum == listener_number)`) so local gunfire and movement cues
/// never pan sideways when strafing.
#[must_use]
pub fn play_sound_from_cgame_for_listener(
    ev: &CGameAudioEvent,
    local_client_num: i32,
) -> Option<PlaySoundEvent> {
    let mut play = crate::audio::play_sound_from_cgame(ev)?;
    if local_client_num >= 0
        && let PlaySoundEvent::Entity {
            entity_num, origin, ..
        } = &mut play
        && *entity_num == local_client_num
    {
        *origin = None;
    }
    Some(play)
}

/// `PostUpdate`: routes cgame audio / VFX / decal output and HUD feeds (alerts, chat, kill feed).
/// Muzzle flashes carry the shooter's weapon and ride its `tag_flash`; impact sparks take the
/// struck surface's material; water splashes spawn splash rings.
#[allow(clippy::too_many_arguments)]
pub fn route_cgame_output_system(
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    mut voice: MessageWriter<crate::audio::VoiceChatEvent>,
    mut hud: ResMut<HudViewModel>,
    mut console: MessageWriter<ConsolePrintEvent>,
    (mut sounds, mut speakers, mut vehicle_engines): (
        MessageWriter<PlaySoundEvent>,
        MessageWriter<ScriptSpeakerCommand>,
        Option<ResMut<crate::audio::VehicleEngineFeed>>,
    ),
    mut vfx: MessageWriter<SpawnVfxEvent>,
    mut decals: MessageWriter<SpawnDecalEvent>,
    gore: Option<Res<GoreSettings>>,
    (mut rng, mut last_clock_epoch): (Local<u32>, Local<u64>),
    clock: Option<Res<crate::render::PresentationClock>>,
    anchors: Option<Res<crate::render::weapons::MuzzleAnchors>>,
    mut splashes: MessageWriter<crate::render::splash::WaterSplashEvent>,
    mut prev_local_camera: Local<Option<(glam::Vec3, glam::Vec3)>>,
) {
    if crate::render::PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch)
        && let Some(seed) = clock
            .as_deref()
            .and_then(|c| c.derive_seed_u32("cgame_vfx_route", 0))
    {
        *rng = seed;
    } else if *rng == 0
        && let Some(seed) = clock
            .as_deref()
            .and_then(|c| c.derive_seed_u32("cgame_vfx_route", 0))
    {
        *rng = seed;
    }
    if !frame.active {
        *prev_local_camera = None;
        return;
    }
    let out = &frame.output;
    let gore = gore.map(|g| *g).unwrap_or_default();
    let clip = session.link.clipmap.clone();
    let ps = session.cgame.prediction.predicted_player_state();

    // Only touch the HUD when there are alerts, so change detection is not tripped every frame.
    if !out.alerts.is_empty() {
        for line in viewmodels::apply_cgame_feeds(&mut hud, out) {
            print_console(&mut console, &line);
        }
    }

    for ev in &out.audio {
        if let Some(cmd) = script_speaker_command_from_cgame(ev) {
            speakers.write(cmd);
            continue;
        }
        if let Some(feed) = vehicle_engines.as_deref_mut() {
            match ev {
                CGameAudioEvent::Looping {
                    entity_num,
                    sound_path,
                    origin,
                    volume,
                    range,
                } => {
                    if let Some(spec) = crate::audio::classify_vehicle_engine_loop(sound_path) {
                        feed.push_loop(crate::audio::ClassicEngineObservation {
                            entity_num: *entity_num,
                            spec,
                            origin_et: *origin,
                            volume: *volume,
                            range: *range,
                        });
                        continue;
                    }
                }
                CGameAudioEvent::StopEntity { entity_num } => {
                    feed.push_stop(*entity_num);
                }
                CGameAudioEvent::ChannelSound {
                    entity_num,
                    sound_path,
                    ..
                }
                | CGameAudioEvent::Spatial {
                    entity_num: Some(entity_num),
                    sound_path,
                    ..
                } => {
                    if let Some(cue) = crate::audio::classify_vehicle_rev_cue(sound_path) {
                        feed.push_rev_cue(*entity_num, cue);
                    }
                }
                _ => {}
            }
        }
        if let Some(play) = play_sound_from_cgame_for_listener(ev, ps.client_num) {
            sounds.write(play);
        }
    }
    for chat in &out.voice_chat {
        let body =
            crate::audio::voice::sender_body_in_view(&out.render, chat.client_num, ps.client_num);
        voice.write(
            crate::audio::VoiceChatEvent::from_cgame(chat, &session.cgame.state)
                .with_sender_body(body),
        );
    }

    // Live predicted camera pose for zero-lag first-person muzzle / brass / barrel-smoke VFX.
    let (eye, view_angles, third_person) = out
        .render
        .iter()
        .rev()
        .find_map(|ev| match ev {
            etgold_cgame::CGameRenderEvent::CameraUpdate {
                origin,
                angles_deg,
                third_person,
                ..
            } => Some((*origin, *angles_deg, *third_person)),
            _ => None,
        })
        .unwrap_or_else(|| {
            (
                ps.origin + glam::Vec3::Z * ps.viewheight as f32,
                ps.viewangles,
                false,
            )
        });

    // VFX / decal routing (`CG_Bullet` / `CG_MissileHitWall` client half): `vfx::routing`.
    let route_ctx = crate::vfx::routing::VfxRouteCtx {
        clip: clip.as_deref(),
        gore,
        anchors: anchors.as_deref(),
        entities: session.cgame.interpolated_entities(),
        local: crate::vfx::routing::LocalShooter {
            client_num: ps.client_num,
            weapon: ps.weapon,
            origin: ps.origin,
            eye,
            view_angles,
            velocity: ps.velocity,
            yaw: ps.viewangles.y,
            first_person: !third_person,
            prev_camera: *prev_local_camera,
            server_cursor_hint: ps.server_cursor_hint,
        },
    };
    let routed = crate::vfx::routing::route_cgame_vfx(out, &route_ctx, &mut rng);
    *prev_local_camera = Some((eye, view_angles));
    vfx.write_batch(routed.vfx);
    decals.write_batch(routed.decals);
    splashes.write_batch(routed.splashes);
}

#[cfg(test)]
mod frame_reuse_tests {
    use etgold_cgame::{CGameHudAlert, CGameRenderEvent, HudAlertChannel};

    use super::*;

    #[test]
    fn move_cgame_output_preserves_order_and_retains_capacities() {
        let mut frame_out = CGameOutput::new();
        frame_out.render.reserve(32);
        frame_out.alerts.reserve(8);
        let initial_render_cap = frame_out.render.capacity();

        let mut pending = CGameOutput::new();
        pending.alerts.push(CGameHudAlert {
            channel: HudAlertChannel::CenterPrint,
            message: "pending".to_owned(),
            team: None,
            duration_ms: 1000,
            icon: None,
        });

        let mut scratch = CGameOutput::new();
        scratch.render.reserve(64);
        let fade = CGameRenderEvent::ScreenFade { alpha: 0.5 };
        scratch.render.push(fade);
        let scratch_render_ptr = scratch.render.as_ptr();
        scratch.alerts.push(CGameHudAlert {
            channel: HudAlertChannel::ObjectivePrint,
            message: "frame".to_owned(),
            team: None,
            duration_ms: 250,
            icon: None,
        });

        move_cgame_output(&mut frame_out, &mut pending);
        assert!(pending.is_empty());
        assert!(pending.alerts.capacity() >= 8);
        assert_eq!(frame_out.render.capacity(), initial_render_cap);

        move_cgame_output(&mut frame_out, &mut scratch);
        assert!(scratch.is_empty());
        // Empty `frame_out.render` swapped headers with `scratch.render` (zero copy),
        // handing `initial_render_cap` back to `scratch.render` for the next frame.
        assert_eq!(frame_out.render.as_ptr(), scratch_render_ptr);
        assert_eq!(scratch.render.capacity(), initial_render_cap);
        assert_eq!(frame_out.alerts.len(), 2);
        assert_eq!(frame_out.alerts[0].message, "pending");
        assert_eq!(frame_out.alerts[1].message, "frame");
    }
}
