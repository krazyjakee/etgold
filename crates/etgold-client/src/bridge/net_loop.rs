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

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use bevy::ecs::change_detection::Tick;
use bevy::ecs::system::SystemChangeTick;
use bevy::prelude::*;
use bevy::window::PrimaryWindow;
use etgold_cgame::{
    CGameAudioEvent, CGameFrameInput, CGameModule, CGameOutput, ClientEngineApi,
    DecalKind as CgDecalKind, ScriptSpeakerAction, VfxKind, events::et_events_base,
};
use etgold_cvar::{CmdArgs, CvarRegistry};
use etgold_net::{
    AddressFamily, ClientEvent, ConnectionState, NetClient, NetClientConfig, OobPacket,
    SNAPFLAG_NOT_ACTIVE, ServerTarget, UserCmd, userinfo_from_cvars,
};
use etgold_physics::ClipMap;
use glam::Vec2;
use tracing::{debug, info, warn};

use super::ClientGameSession;
use super::download::{missing_downloads, missing_pak_names, referenced_paks};
use super::viewmodels;
use crate::audio::{PlaySoundEvent, ScriptSpeakerCommand, SpeakerAction, et_pos_to_bevy};
use crate::input::{ConsoleCommandEvent, InputState};
use crate::render::{LoadMapRequest, LoadedMapAssets, MapCollision};
use crate::ui::connection::{ConnectionUiState, classify_drop};
use crate::ui::console::ConsolePrintEvent;
use crate::ui::{
    CvarStore, HudViewModel, NetGraphHistory, NetGraphSample, ServerBrowserState, UiScreen,
};
use crate::vfx::gore::GoreSettings;
use crate::vfx::{
    DecalKind, ExplosionKind, ImpactSurface, SmokeKind, SpawnDecalEvent, SpawnVfxEvent,
    et_dir_to_bevy,
};

/// Default `cl_maxpackets` (ET:Legacy).
pub const DEFAULT_MAX_PACKETS: i32 = 125;
/// `cl_maxpackets` lower clamp (`CL_ReadyToSendPacket`).
pub const MIN_MAX_PACKETS: i32 = 15;
/// `cl_maxpackets` upper clamp (`CL_ReadyToSendPacket`).
pub const MAX_MAX_PACKETS: i32 = 125;
/// Before the cgame runs, only one packet a second is sent (`CL_ReadyToSendPacket`).
pub const PRE_GAMESTATE_PACKET_INTERVAL_MS: u64 = 1000;
/// Seconds allowed for the renderer to load the server's map before giving up.
pub const MAP_LOAD_TIMEOUT_SECS: f64 = 60.0;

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
    /// `EV_PLAYER_HIT` temp entities seen in the previous snapshot (hitmarker edge detection).
    pub last_hit_entities: Vec<i32>,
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

/// Keeps sub-millisecond frames (`com_maxfps 0`, or `cl_timeNudge` holding the server clock)
/// from queueing several usercmds with the same `server_time`.
///
/// ET:Legacy never runs frames shorter than a millisecond, and the server ignores a usercmd
/// whose `serverTime` is not newer than the last one (`SV_UserMove`), so duplicates only fill
/// `CMD_BACKUP` and `MAX_PACKET_USERCMDS`. Instead, the buttons pressed during the skipped
/// frames are carried into the next usercmd so short taps are not lost.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UserCmdPacing {
    last_server_time: Option<i32>,
    held_buttons: u8,
    held_wbuttons: u8,
    held_double_tap: u8,
}

impl UserCmdPacing {
    /// Returns the usercmd to push for this frame, or `None` when `cmd.server_time` repeats the
    /// last pushed usercmd's (its buttons are then held for the next one).
    pub fn next(&mut self, mut cmd: UserCmd) -> Option<UserCmd> {
        if self.last_server_time == Some(cmd.server_time) {
            self.held_buttons |= cmd.buttons;
            self.held_wbuttons |= cmd.wbuttons;
            if cmd.double_tap != 0 {
                self.held_double_tap = cmd.double_tap;
            }
            return None;
        }
        cmd.buttons |= std::mem::take(&mut self.held_buttons);
        cmd.wbuttons |= std::mem::take(&mut self.held_wbuttons);
        let double_tap = std::mem::take(&mut self.held_double_tap);
        if cmd.double_tap == 0 {
            cmd.double_tap = double_tap;
        }
        self.last_server_time = Some(cmd.server_time);
        Some(cmd)
    }
}

/// One frame of cgame output for the presentation systems (camera, world, HUD).
#[derive(Resource, Default)]
pub struct LiveFrame {
    /// Whether the cgame ran this frame.
    pub active: bool,
    /// `cg.time` for this frame.
    pub cg_time_ms: i32,
    /// Local client slot.
    pub local_client_num: i32,
    /// `CG_DrawDisconnect` "Connection Interrupted" condition.
    pub interrupted: bool,
    /// Typed cgame output (render events are consumed by `world`, the rest by
    /// [`route_cgame_output_system`]).
    pub output: CGameOutput,
}

/// Minimal [`ClientEngineApi`] used for [`CGameModule::init`] (reads cvars only).
struct CvarEngine<'a> {
    cvars: &'a CvarRegistry,
    clipmap: ClipMap,
}

impl ClientEngineApi for CvarEngine<'_> {
    fn server_time_ms(&self) -> i32 {
        0
    }

    fn get_cvar(&self, name: &str) -> Option<String> {
        self.cvars.get(name).map(|c| c.value().to_owned())
    }

    fn set_cvar(&mut self, _name: &str, _value: &str) {}

    fn get_configstring(&self, _index: u16) -> Option<&str> {
        None
    }

    fn clipmap(&self) -> &ClipMap {
        &self.clipmap
    }

    fn send_client_command(&mut self, _command: &str) {}

    fn submit_output(&mut self, _output: CGameOutput) {}
}

// ---------------------------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------------------------

/// `CL_ReadyToSendPacket`: whether a client packet may be sent this frame.
///
/// - nothing before the netchan exists (`< CA_CONNECTED`; the handshake retransmits itself),
/// - one packet a second until the cgame runs (`!CA_PRIMED && !CA_ACTIVE`),
/// - every frame for LAN / loopback servers,
/// - otherwise at most `cl_maxpackets` (clamped `15..=125`) packets a second.
#[must_use]
pub fn ready_to_send_packet(
    state: ConnectionState,
    cgame_running: bool,
    since_last_send_ms: u64,
    max_packets: i32,
    lan: bool,
) -> bool {
    if state < ConnectionState::Connected {
        return false;
    }
    if !(cgame_running && state >= ConnectionState::Primed) {
        return since_last_send_ms >= PRE_GAMESTATE_PACKET_INTERVAL_MS;
    }
    if lan {
        return true;
    }
    let max_packets = u64::from(
        max_packets
            .clamp(MIN_MAX_PACKETS, MAX_MAX_PACKETS)
            .unsigned_abs(),
    );
    since_last_send_ms >= 1000 / max_packets
}

/// `Sys_IsLANAddress`: loopback, RFC 1918 / link-local IPv4, and loopback / ULA / link-local IPv6.
#[must_use]
pub fn is_lan_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            v6.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

/// Bare lowercase map name (`maps/Oasis.bsp` -> `oasis`).
#[must_use]
pub fn normalize_map_name(name: &str) -> String {
    let lower = name.trim().to_ascii_lowercase().replace('\\', "/");
    let base = lower.strip_prefix("maps/").unwrap_or(&lower);
    base.strip_suffix(".bsp").unwrap_or(base).to_owned()
}

/// Splits `[-4|-6] <target>` console arguments.
fn family_and_target(args: &CmdArgs) -> (AddressFamily, Option<String>) {
    let first = args.argv(1);
    let (family, target) = match AddressFamily::from_flag(first) {
        Some(family) => (family, args.argv(2)),
        None => (AddressFamily::Any, first),
    };
    let target = (!target.is_empty()).then(|| target.to_owned());
    (family, target)
}

// ---------------------------------------------------------------------------------------------
// Connection lifecycle (called from the bridge's console command handler)
// ---------------------------------------------------------------------------------------------

/// Returns the session's [`NetClient`], creating an idle one from cvars if needed (`ping`,
/// `serverstatus` and `rcon` work without a connection).
pub fn ensure_client<'a>(
    session: &'a mut ClientGameSession,
    cvars: &CvarRegistry,
) -> Result<&'a mut NetClient, String> {
    if session.net.is_none() {
        let mut config = NetClientConfig::from_cvars(cvars);
        // The bridge sends `cp` itself once the map is loaded (loading state).
        config.auto_send_cp = false;
        session.net = Some(NetClient::bind_ephemeral(config).map_err(|e| e.to_string())?);
    }
    session
        .net
        .as_mut()
        .ok_or_else(|| "network client unavailable".to_owned())
}

/// Drops all level state: cgame, link phase, pending output.
fn reset_game(session: &mut ClientGameSession) {
    session.cgame.shutdown();
    session.link = LinkState::default();
}

/// `connect [-4|-6] <server>`.
pub fn connect(
    session: &mut ClientGameSession,
    cvars: &CvarRegistry,
    args: &CmdArgs,
    now_secs: f64,
) -> Result<SocketAddr, String> {
    let (family, Some(target)) = family_and_target(args) else {
        return Err("usage: connect [-4|-6] <server>".to_owned());
    };
    // Frees our slot on the previous server: `disconnect` is sent `DISCONNECT_PACKET_COUNT`
    // times before the client and its socket are dropped (#234).
    disconnect(session);
    // Fresh client so changed userinfo / qport / cvars are picked up.
    session.net = None;
    let addr = ensure_client(session, cvars)?
        .connect_to(&target, family)
        .map_err(|e| e.to_string())?;
    session.link = LinkState::enter(LinkPhase::Handshake, now_secs);
    session.link.pending_password = ServerTarget::parse(&target).ok().and_then(|t| t.password);
    session.target_server = Some(target);
    Ok(addr)
}

/// `reconnect` (`CL_Reconnect_f`: `connect <cls.servername>`).
///
/// Like `connect`, a live connection is dropped with a reliable `disconnect` first so the server
/// frees the slot (otherwise it lingers until it times out and can block a full server), and the
/// server label of the connecting screen is restored from the last server name.
pub fn reconnect(
    session: &mut ClientGameSession,
    cvars: &CvarRegistry,
    now_secs: f64,
) -> Result<SocketAddr, String> {
    // `CL_Reconnect_f` checks `cls.servername` before touching the connection.
    let has_server = session
        .net
        .as_ref()
        .and_then(NetClient::server_name)
        .is_some_and(|name| !name.is_empty() && name != "localhost");
    if !has_server {
        return Err("Can't reconnect to localhost".to_owned());
    }
    session.download.reset();
    if let Some(net) = session.net.as_mut() {
        // Sends `disconnect` only when connected; the server name is kept for the reconnect.
        let _ = net.disconnect();
    }
    reset_game(session);
    let net = ensure_client(session, cvars)?;
    let addr = net.reconnect().map_err(|e| e.to_string())?;
    let server = net.server_name().map(str::to_owned);
    session.link = LinkState::enter(LinkPhase::Handshake, now_secs);
    session.target_server = server;
    Ok(addr)
}

/// `disconnect`: sends the reliable `disconnect` and tears the level down. The idle client is
/// kept for OOB queries.
pub fn disconnect(session: &mut ClientGameSession) {
    session.download.reset();
    if let Some(net) = session.net.as_mut() {
        let _ = net.disconnect();
    }
    reset_game(session);
    session.target_server = None;
}

/// `Last`: `CL_Shutdown` -> `CL_Disconnect` on quit, menu exit or window close (all end in
/// [`AppExit`]), so the server frees our slot at once instead of keeping a ghost player until
/// `sv_timeout` (#234).
pub fn disconnect_on_exit_system(
    mut exits: MessageReader<AppExit>,
    session: Option<ResMut<ClientGameSession>>,
) {
    if exits.is_empty() {
        return;
    }
    exits.clear();
    if let Some(mut session) = session
        && let Some(net) = session.net.as_mut()
    {
        let _ = net.disconnect();
    }
}

/// `rcon <command...>`.
pub fn rcon(
    session: &mut ClientGameSession,
    cvars: &CvarRegistry,
    args: &CmdArgs,
) -> Result<(), String> {
    let password = cvars.get_str("rconPassword").unwrap_or_default().to_owned();
    let address = cvars.get_str("rconAddress").unwrap_or_default().to_owned();
    ensure_client(session, cvars)?
        .send_rcon(&password, &args.args_from(1), &address)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `serverstatus [-4|-6] [server]`.
pub fn server_status(
    session: &mut ClientGameSession,
    cvars: &CvarRegistry,
    args: &CmdArgs,
) -> Result<(), String> {
    let (family, target) = family_and_target(args);
    ensure_client(session, cvars)?
        .send_server_status(target.as_deref(), family)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `ping [-4|-6] <server>`.
pub fn ping(
    session: &mut ClientGameSession,
    cvars: &CvarRegistry,
    args: &CmdArgs,
) -> Result<(), String> {
    let (family, Some(target)) = family_and_target(args) else {
        return Err("usage: ping [-4|-6] <server>".to_owned());
    };
    ensure_client(session, cvars)?
        .send_ping(&target, family)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// `clientinfo` text.
#[must_use]
pub fn clientinfo_text(session: &ClientGameSession) -> String {
    session.net.as_ref().map_or_else(
        || "Not connected to a server\n".to_owned(),
        NetClient::clientinfo_text,
    )
}

/// `configstrings` text.
#[must_use]
pub fn configstrings_text(session: &ClientGameSession) -> String {
    session
        .net
        .as_ref()
        .and_then(NetClient::configstrings_text)
        .unwrap_or_else(|| "Not connected to a server\n".to_owned())
}

/// Prints (possibly multi-line) text to the console.
pub fn print_console(console: &mut MessageWriter<ConsolePrintEvent>, text: &str) {
    if !text.trim().is_empty() {
        console.write(ConsolePrintEvent(text.trim_end().to_owned()));
    }
}

// ---------------------------------------------------------------------------------------------
// Systems
// ---------------------------------------------------------------------------------------------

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

/// `PreUpdate`: cvar sync, socket poll, and event routing into the cgame.
#[allow(clippy::too_many_arguments)]
pub fn net_receive_system(
    time: Res<Time<Real>>,
    cvars: Res<CvarStore>,
    mut session: ResMut<ClientGameSession>,
    mut console: MessageWriter<ConsolePrintEvent>,
    mut hud: ResMut<HudViewModel>,
    mut netgraph: ResMut<NetGraphHistory>,
    mut browser: ResMut<ServerBrowserState>,
    mut load_map: MessageWriter<LoadMapRequest>,
    mut audio: NetAudioParams<'_>,
    mut ui_cmds: MessageWriter<crate::ui::stats::UiServerCommand>,
    mut next_screen: ResMut<NextState<UiScreen>>,
    mut connection_ui: ResMut<ConnectionUiState>,
    mut commands: Commands,
    mut sysinfo: ResMut<crate::net_features::sysinfo::SystemInfoState>,
    mut decal_pool: Option<ResMut<crate::vfx::DecalPool>>,
    ticks: SystemChangeTick,
) {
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
                    // `Com_InitDownloads`: fetch referenced paks we do not have.
                    if let Some(vfs) = session.vfs.as_deref() {
                        let referenced = referenced_paks(&gs.system_info());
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
                    match session.cgame.on_server_command(&command) {
                        Ok(out) => session.link.pending_output.extend(out),
                        Err(err) => debug!(%err, command = %command, "cgame server command failed"),
                    }
                }
                ClientEvent::Snapshot(snap) => {
                    if !snap.valid {
                        continue;
                    }
                    if snap.snap_flags & SNAPFLAG_NOT_ACTIVE == 0 {
                        let et_events = et_events_base(net.config().profile);
                        let local = snap.player_state.client_num;
                        if viewmodels::detect_new_hits(
                            &snap,
                            et_events,
                            local,
                            &mut session.link.last_hit_entities,
                        ) {
                            hud.crosshair.hitmarker_alpha = 1.0;
                        }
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

/// `Update` (after the renderer's map load): completes the loading state once the renderer holds
/// the server's map, then sends `cp`.
pub fn finish_loading_system(
    time: Res<Time<Real>>,
    loaded: Res<LoadedMapAssets>,
    map_collision: Option<Res<MapCollision>>,
    mut session: ResMut<ClientGameSession>,
) {
    let session = &mut *session;
    let LinkPhase::Loading { map } = &session.link.phase else {
        return;
    };
    let Some(bsp) = loaded.bsp.as_ref() else {
        return;
    };
    if !loaded_map_is_current(&loaded, map, session.link.map_requested_tick) {
        return;
    }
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
    let reused_clip = map_collision
        .as_deref()
        .and_then(|mc| mc.clip.as_ref())
        .filter(|clip| clip_matches_bsp(clip))
        .cloned();
    // If `LoadedMapAssets` just changed this frame and `MapCollision` exists in this app but has
    // not been refreshed by `refresh_map_fog_system` yet, wait one tick so we reuse its `ClipMap`
    // instead of building a duplicate from scratch.
    if reused_clip.is_none()
        && loaded.is_changed()
        && map_collision.as_ref().is_some_and(|mc| !mc.is_changed())
    {
        return;
    }
    session.link.clipmap = Some(reused_clip.unwrap_or_else(|| Arc::new(ClipMap::from_bsp(bsp))));
    // `SP_worldspawn` map coordinates and `CG_LoadLocations` named locations (falling back to
    // `target_location` entities).
    // `BG_BuildSplinePaths`: spline / linear-path movers (`TR_SPLINE`, `TR_LINEAR_PATH`).
    session.cgame.load_map_splines(
        bsp.entities
            .iter()
            .map(|e| e.properties.iter().map(|(k, v)| (k.as_str(), v.as_str()))),
    );
    let locations = &mut session.cgame.state.map_locations;
    locations.load_map_entities(
        bsp.entities
            .iter()
            .map(|e| e.properties.iter().map(|(k, v)| (k.as_str(), v.as_str()))),
    );
    if let Some(text) = session.vfs.as_ref().and_then(|vfs| {
        ["_loc_local.dat", "_loc_override.dat", "_loc.dat"]
            .iter()
            .find_map(|suffix| vfs.read_string(&format!("maps/{map}{suffix}")).ok())
    }) {
        locations.set_location_file(&text);
    }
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
    mut last_cvar_gen: Local<Option<u64>>,
) {
    frame.active = false;
    frame.interrupted = false;
    frame.output = CGameOutput::default();
    // `cl.cgameSensitivity` only applies while the cgame runs.
    if input.cgame_sensitivity != 1.0 {
        input.cgame_sensitivity = 1.0;
    }

    let session = &mut *session;
    // `CL_Connect_f`: `Cvar_Set("password", ...)` for an `et://host/password` target.
    if let Some(password) = session.link.pending_password.take()
        && let Err(err) = cvars.0.set("password", &password)
    {
        warn!(%err, "failed to store the et:// password in the password cvar");
    }
    let Some(net) = session.net.as_mut() else {
        *last_cvar_gen = None;
        return;
    };
    let state = net.state();
    if state < ConnectionState::Connected {
        *last_cvar_gen = None;
        return;
    }
    let cgame_running = session.link.phase == LinkPhase::Active;
    if !cgame_running {
        *last_cvar_gen = None;
    }
    // `CL_ReadyToSendPacket` skips the one-packet-a-second limit while downloading.
    let downloading = session.download.is_active();

    // CL_SetCGameTime.
    let realtime_ms = time.elapsed().as_millis() as i32;
    let frame_msec = ((time.delta_secs() * 1000.0).round() as i32).max(1);
    let clock = match net.set_cgame_time(realtime_ms, frame_msec, 1.0) {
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

    // CL_CreateNewCommands: one usercmd per frame once `cp` is queued, but never two for the
    // same `server_time` millisecond (see [`UserCmdPacing`]). Before the first active snapshot
    // the clock is stopped; usercmds still go out every frame (`cl.serverTime`: the latest
    // snapshot's time or 0), because the server only puts a primed client into the world when
    // its first usercmd arrives and sends ET:Legacy clients no snapshot until then (#225).
    let cmd_server_time = cg_time.or_else(|| net.usercmd_server_time());
    if cgame_running && let Some(server_time) = cmd_server_time {
        let mut cmd = input.last_user_cmd;
        cmd.server_time = server_time;
        // `CG_ScanForCrosshairEntity` -> `cg.identifyClientRequest` (previous frame's scan).
        if let Some(target) = &hud.feedback.crosshair_target {
            session.cgame.set_identify_client_request(target.client_num);
        }
        // `trap_SetUserCmdValue`: the cgame owns `usercmd_t.weapon` (`cg.weaponSelect`) and
        // `identClient` (`cg.identifyClientRequest`).
        let value = session.cgame.user_cmd_value();
        cmd.weapon = value.weapon;
        cmd.ident_client = value.ident_client;
        if cg_time.is_none() {
            // Clock stopped: the time repeats every frame, so pacing would keep a single
            // usercmd (lost with its packet). The cgame does not predict before a snapshot.
            net.push_usercmd(cmd);
        } else if let Some(cmd) = session.link.cmd_pacing.next(cmd) {
            net.push_usercmd(cmd);
            session.cgame.push_usercmd(cmd);
        }
    }

    // CL_ReadyToSendPacket + CL_WritePacket.
    let since_last_send_ms =
        u64::try_from(net.time_since_last_send().as_millis()).unwrap_or(u64::MAX);
    let lan = net.server_addr().is_some_and(|a| is_lan_address(a.ip()));
    let max_packets = cvars
        .0
        .get_i32("cl_maxpackets")
        .unwrap_or(DEFAULT_MAX_PACKETS);
    if ready_to_send_packet(
        state,
        cgame_running || downloading,
        since_last_send_ms,
        max_packets,
        lan,
    ) && let Err(err) = net.send_packet(false)
    {
        debug!(%err, "failed to send client packet");
    }

    // One cgame frame.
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
    if *last_cvar_gen != Some(cvar_gen) {
        let uinfo = {
            let reg = &cvars.0;
            session
                .cgame
                .update_cvars(&|name: &str| reg.get(name).map(|c| c.value().to_owned()))
        };
        if let Some(uinfo) = uinfo
            && let Err(err) = cvars.0.force_set("cg_uinfo", &uinfo)
        {
            debug!(%err, "failed to store cg_uinfo");
        }
        *last_cvar_gen = Some(cvars.0.generation());
    }

    let mut out = std::mem::take(&mut session.link.pending_output);
    match session.cgame.tick_frame(&clipmap, frame_input) {
        Ok(frame_out) => out.extend(frame_out),
        Err(err) => debug!(%err, "cgame frame failed"),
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
    frame.local_client_num = session.cgame.state.local_client_num;
    frame.interrupted = net.connection_interrupted(cg_time);
    frame.output = out;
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
    mut sounds: MessageWriter<PlaySoundEvent>,
    mut speakers: MessageWriter<ScriptSpeakerCommand>,
    mut vfx: MessageWriter<SpawnVfxEvent>,
    mut decals: MessageWriter<SpawnDecalEvent>,
    gore: Option<Res<GoreSettings>>,
    mut rng: Local<u32>,
    anchors: Option<Res<crate::render::weapons::MuzzleAnchors>>,
    mut splashes: MessageWriter<crate::render::splash::WaterSplashEvent>,
) {
    if !frame.active {
        return;
    }
    let out = &frame.output;
    let gore = gore.map(|g| *g).unwrap_or_default();
    let clip = session.link.clipmap.clone();

    // Only touch the HUD when there are alerts, so change detection is not tripped every frame.
    if !out.alerts.is_empty() {
        for line in viewmodels::apply_cgame_feeds(&mut hud, out) {
            print_console(&mut console, &line);
        }
    }

    for ev in &out.audio {
        if let Some(cmd) = script_speaker_command_from_cgame(ev) {
            speakers.write(cmd);
        } else if let Some(play) = crate::audio::play_sound_from_cgame(ev) {
            sounds.write(play);
        }
    }
    for chat in &out.voice_chat {
        voice.write(crate::audio::VoiceChatEvent::from_cgame(
            chat,
            &session.cgame.state,
        ));
    }

    for ev in &out.vfx {
        if !cgame_vfx_allowed(ev.kind, &gore, next_roll(&mut rng)) {
            continue;
        }
        let pos = et_pos_to_bevy(ev.origin);
        let dir = et_dir_to_bevy(ev.direction_or_end);
        let radius = if ev.scale > 1.0 { ev.scale } else { 64.0 };
        let spawn = match ev.kind {
            VfxKind::MuzzleFlash | VfxKind::FlameStream => {
                // Shooter from the paired `EV_FIRE_WEAPON` sound; the flash rides its `tag_flash`.
                let shooter = crate::render::weapons::muzzle_flash_shooter(out, ev.origin);
                let (pos, dir) = shooter
                    .and_then(|n| anchors.as_ref().and_then(|a| a.anchor(n)))
                    .unwrap_or((pos, dir));
                if ev.kind == VfxKind::FlameStream {
                    SpawnVfxEvent::FlamethrowerJet { pos, dir }
                } else {
                    SpawnVfxEvent::MuzzleFlash {
                        pos,
                        dir,
                        weapon_id: shooter.map_or(0, |n| shooter_weapon(&session, n)),
                    }
                }
            }
            VfxKind::BulletTracer | VfxKind::RailTrail => SpawnVfxEvent::Tracer {
                start: pos,
                end: et_pos_to_bevy(ev.direction_or_end),
                color: Color::srgba(1.0, 0.9, 0.6, 0.8),
            },
            VfxKind::ImpactSparks => SpawnVfxEvent::ImpactSparks {
                pos,
                normal: dir,
                surface: clip.as_deref().map_or(ImpactSurface::Stone, |clip| {
                    trace_impact_surface(clip, ev.origin, ev.direction_or_end)
                }),
            },
            VfxKind::BloodImpact => SpawnVfxEvent::BloodPuff {
                pos,
                normal: dir,
                scale: ev.scale.max(0.25),
            },
            VfxKind::Gibs => SpawnVfxEvent::GibBurst {
                pos,
                normal: dir,
                scale: ev.scale.max(0.25),
            },
            VfxKind::Explosion => SpawnVfxEvent::Explosion {
                pos,
                radius,
                kind: ExplosionKind::Grenade,
            },
            VfxKind::MortarBlast => SpawnVfxEvent::Explosion {
                pos,
                radius,
                kind: ExplosionKind::Artillery,
            },
            VfxKind::SmokePlume => SpawnVfxEvent::SmokePlume {
                pos,
                radius,
                duration_sec: if ev.duration_ms > 0 {
                    ev.duration_ms as f32 / 1000.0
                } else {
                    20.0
                },
                kind: SmokeKind::CovertSmoke,
            },
            VfxKind::BrassEject => SpawnVfxEvent::ShellCasing { pos, vel: dir },
            VfxKind::WaterSplash => {
                splashes.write(crate::render::splash::WaterSplashEvent {
                    pos,
                    normal: if dir.length_squared() > 0.0 {
                        dir
                    } else {
                        Vec3::Y
                    },
                    radius: 16.0 * ev.scale.max(0.25),
                    duration_sec: if ev.duration_ms > 0 {
                        ev.duration_ms as f32 / 1000.0
                    } else {
                        0.4
                    },
                    color: ev.color,
                });
                continue;
            }
        };
        vfx.write(spawn);
    }

    for ev in &out.decals {
        let kind = match ev.kind {
            CgDecalKind::BulletHole => {
                if clip.as_deref().is_some_and(|c| {
                    trace_impact_surface(c, ev.origin, ev.normal) == ImpactSurface::Metal
                }) {
                    DecalKind::BulletHoleMetal
                } else {
                    DecalKind::BulletHole
                }
            }
            CgDecalKind::BulletHoleMetal => DecalKind::BulletHoleMetal,
            CgDecalKind::BlastScorch => DecalKind::ScorchMark,
            CgDecalKind::BloodSplatter => DecalKind::Blood,
            CgDecalKind::Footprint => DecalKind::Footprint,
        };
        decals.write(SpawnDecalEvent {
            pos: et_pos_to_bevy(ev.origin),
            normal: et_dir_to_bevy(ev.normal),
            radius: ev.radius,
            kind,
        });
    }
}

/// Active weapon (`weapon_t`) of the entity that fired: the predicted playerstate for the local
/// client, the interpolated entity state otherwise.
fn shooter_weapon(session: &ClientGameSession, entity_num: i32) -> u16 {
    let ps = session.cgame.prediction.predicted_player_state();
    let weapon = if entity_num == ps.client_num {
        ps.weapon
    } else {
        session
            .cgame
            .interpolated_entities()
            .iter()
            .find(|e| e.number == entity_num)
            .map_or(0, |e| e.weapon)
    };
    u16::try_from(weapon).unwrap_or(0)
}

/// Impact material from BSP `surfaceFlags` (`CG_MissileHitWall` / `CG_Bullet` mark selection).
#[must_use]
pub fn impact_surface_from_flags(surface_flags: u32) -> ImpactSurface {
    use etgold_physics::contents::{SURF_METAL, SURF_SNOW, SURF_WOOD};
    if surface_flags & SURF_METAL != 0 {
        ImpactSurface::Metal
    } else if surface_flags & SURF_WOOD != 0 {
        ImpactSurface::Wood
    } else if surface_flags & SURF_SNOW != 0 {
        ImpactSurface::Snow
    } else {
        ImpactSurface::Stone
    }
}

/// Short trace into the impacted surface (`origin` along `-normal`, ET space) for its material.
fn trace_impact_surface(clip: &ClipMap, origin: glam::Vec3, normal: glam::Vec3) -> ImpactSurface {
    let n = normal.normalize_or_zero();
    if n == glam::Vec3::ZERO {
        return ImpactSurface::Stone;
    }
    let trace = clip.box_trace(
        origin + n * 2.0,
        origin - n * 4.0,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        0,
        etgold_physics::contents::MASK_SOLID,
    );
    if trace.fraction < 1.0 {
        impact_surface_from_flags(trace.surface_flags)
    } else {
        ImpactSurface::Stone
    }
}

/// Whether the `cg_gibs` / `cg_showblood` / `cg_bloodPuff` / `cg_tracers` / `cg_tracerChance` /
/// `cg_brassTime` cvars let a cgame effect spawn; `roll` is uniform in `0.0..1.0`.
#[must_use]
pub fn cgame_vfx_allowed(kind: VfxKind, gore: &GoreSettings, roll: f32) -> bool {
    match kind {
        VfxKind::Gibs => gore.gibs_enabled(),
        VfxKind::BloodImpact => gore.blood_puff_enabled(),
        VfxKind::BulletTracer => gore.tracer_allowed(roll),
        VfxKind::BrassEject => gore.brass_lifetime_secs().is_some(),
        _ => true,
    }
}

/// Xorshift roll in `0.0..1.0` (`random()` for `cg_tracerChance`).
fn next_roll(state: &mut u32) -> f32 {
    let mut x = if *state == 0 { 0x9E37_79B9 } else { *state };
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    (x >> 8) as f32 / (1u32 << 24) as f32
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr, UdpSocket};
    use std::time::{Duration, Instant};

    use etgold_net::oob::build_oob_print;

    use super::*;
    use crate::input::InputSettings;
    use crate::net_features::sysinfo::SystemInfoState;

    const GETCHALLENGE: &[u8] = b"\xff\xff\xff\xffgetchallenge";

    fn poll_until(net: &mut NetClient, done: impl Fn(&NetClient) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !done(net) && Instant::now() < deadline {
            let _ = net.poll();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(done(net), "handshake stalled in {:?}", net.state());
    }

    fn drain(server: &UdpSocket) {
        let mut buf = vec![0u8; 16_384];
        server.set_nonblocking(true).unwrap();
        while server.recv_from(&mut buf).is_ok() {}
        server.set_nonblocking(false).unwrap();
    }

    /// A [`NetClient`] handshaken to `Connected` by a scripted loopback server.
    fn connected_client(cvars: &CvarRegistry) -> (NetClient, UdpSocket) {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let config = NetClientConfig {
            auto_send_cp: false,
            // The scripted server does not answer the `getinfo` profile probe.
            detect_profile: false,
            ..NetClientConfig::from_cvars(cvars)
        };
        let mut net = NetClient::new(SocketAddr::from(([127, 0, 0, 1], 0)), config).unwrap();
        net.connect(server.local_addr().unwrap()).unwrap();
        let mut buf = vec![0u8; 16_384];
        let (n, client) = server.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..n], GETCHALLENGE);
        server
            .send_to(&build_oob_print("challengeResponse 4242"), client)
            .unwrap();
        poll_until(&mut net, |n| n.state() == ConnectionState::Connecting);
        server.recv_from(&mut buf).unwrap();
        server
            .send_to(&build_oob_print("connectResponse"), client)
            .unwrap();
        poll_until(&mut net, |n| n.state() >= ConnectionState::Connected);
        (net, server)
    }

    #[test]
    fn reconnect_drops_the_live_slot_and_restores_the_server_label() {
        let cvars = CvarRegistry::new();
        // Nothing to reconnect to yet.
        let mut idle = ClientGameSession::default();
        assert!(reconnect(&mut idle, &cvars, 0.0).is_err());
        assert_eq!(idle.link.phase, LinkPhase::Idle);

        let (net, server) = connected_client(&cvars);
        let server_addr = server.local_addr().unwrap();
        let mut session = ClientGameSession {
            net: Some(net),
            ..ClientGameSession::default()
        };
        session.link = LinkState::enter(LinkPhase::Active, 0.0);
        drain(&server);

        let addr = reconnect(&mut session, &cvars, 1.0).unwrap();
        assert_eq!(addr, server_addr);
        assert_eq!(session.link.phase, LinkPhase::Handshake);
        assert_eq!(
            session.target_server.as_deref(),
            Some(server_addr.to_string().as_str()),
            "the connecting screen shows the server again"
        );

        // The reliable `disconnect` goes out on the netchan before the new `getchallenge`.
        let mut buf = vec![0u8; 16_384];
        let mut netchan_packets = 0;
        loop {
            let (n, _) = server.recv_from(&mut buf).unwrap();
            if buf[..n] == *GETCHALLENGE {
                break;
            }
            assert_ne!(&buf[..4], b"\xff\xff\xff\xff", "unexpected OOB packet");
            netchan_packets += 1;
        }
        assert_eq!(
            netchan_packets,
            etgold_net::client::DISCONNECT_PACKET_COUNT,
            "the disconnect goes out three times before reconnecting (#234)"
        );
    }

    /// Counts the netchan (non-OOB) datagrams `server` receives within a short window.
    fn count_netchan_packets(server: &UdpSocket) -> usize {
        server
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let mut buf = vec![0u8; 16_384];
        let mut count = 0;
        while let Ok((n, _)) = server.recv_from(&mut buf) {
            if n >= 4 && buf[..4] != *b"\xff\xff\xff\xff" {
                count += 1;
            }
        }
        count
    }

    #[test]
    fn quitting_disconnects_from_the_server() {
        let mut app = App::new();
        app.init_resource::<ClientGameSession>()
            .add_message::<AppExit>()
            .add_systems(Last, disconnect_on_exit_system);
        let (net, server) = connected_client(&CvarRegistry::new());
        app.world_mut().resource_mut::<ClientGameSession>().net = Some(net);
        drain(&server);

        app.update();
        assert_eq!(
            count_netchan_packets(&server),
            0,
            "nothing sent without AppExit"
        );

        // Window close (`exit_on_all_closed`), the menu's `quit` and `/quit` all write AppExit.
        app.world_mut().write_message(AppExit::Success);
        app.update();
        let session = app.world().resource::<ClientGameSession>();
        assert_eq!(
            session.net.as_ref().map(NetClient::state),
            Some(ConnectionState::Disconnected)
        );
        assert_eq!(
            count_netchan_packets(&server),
            etgold_net::client::DISCONNECT_PACKET_COUNT
        );
    }

    /// An app running only [`net_frame_system`].
    fn frame_app() -> App {
        let mut app = App::new();
        app.init_resource::<Time<Real>>()
            .init_resource::<CvarStore>()
            .init_resource::<InputState>()
            .init_resource::<ClientGameSession>()
            .init_resource::<LiveFrame>()
            .init_resource::<HudViewModel>()
            .add_message::<ConsolePrintEvent>()
            .add_message::<ConsoleCommandEvent>()
            .add_systems(PostUpdate, net_frame_system);
        app
    }

    #[test]
    fn et_url_password_is_stored_in_the_userinfo_password_cvar() {
        let mut app = frame_app();
        let cvars = app.world().resource::<CvarStore>().0.clone();
        let flags = cvars.get("password").expect("registered").flags();
        assert!(flags.contains(etgold_cvar::CvarFlags::USERINFO), "#233");
        {
            let mut session = app.world_mut().resource_mut::<ClientGameSession>();
            // Quoted like `handle_connection_ui_actions_system` does (`//` starts a comment).
            let args = CmdArgs::tokenize("connect \"et://127.0.0.1:27960/scrim\"");
            connect(&mut session, &cvars, &args, 0.0).unwrap();
            let net = session.net.as_ref().unwrap();
            assert_eq!(net.config().userinfo.get("password"), Some("scrim"));
            assert_eq!(
                session.target_server.as_deref(),
                Some("et://127.0.0.1:27960/scrim")
            );
        }
        app.update();
        let cvars = &app.world().resource::<CvarStore>().0;
        assert_eq!(cvars.get_str("password"), Some("scrim"));
        // The userinfo diff rebuilt from cvars keeps sending it.
        let session = app.world().resource::<ClientGameSession>();
        let net = session.net.as_ref().unwrap();
        let info = userinfo_from_cvars(cvars, &net.config().userinfo);
        assert_eq!(info.get("password"), Some("scrim"));
    }

    #[test]
    fn primed_client_sends_usercmds_before_any_snapshot() {
        use etgold_net::{
            Gamestate, MAX_MSGLEN, MsgReader, MsgWriter, NetSource, Netchan, ProtocolProfile,
            SvcOp, netchan_decode, netchan_encode_from_header, write_gamestate,
        };

        let mut app = frame_app();
        let (mut net, server) = connected_client(&CvarRegistry::new());

        // An ET:Legacy server sends the gamestate and then no snapshot at all while primed.
        let mut sv = Netchan::new(NetSource::Server, 0);
        let mut w = MsgWriter::new(MAX_MSGLEN);
        w.write_long(0).unwrap(); // reliable acknowledge
        write_gamestate(&mut w, &Gamestate::default(), ProtocolProfile::EtLegacy).unwrap();
        w.write_byte(SvcOp::Eof as u8).unwrap();
        let mut payload = w.into_bytes();
        netchan_decode(&mut payload, 4242, sv.outgoing_sequence, "", false);
        let dgram = sv.transmit(&payload).unwrap();
        server.send_to(&dgram, net.local_addr()).unwrap();
        poll_until(&mut net, |n| n.state() == ConnectionState::Primed);
        drain(&server);

        {
            let mut session = app.world_mut().resource_mut::<ClientGameSession>();
            session.net = Some(net);
            session.link = LinkState::enter(
                LinkPhase::Loading {
                    map: "oasis".to_owned(),
                },
                0.0,
            );
        }
        // No usercmd before `cp` is queued (vanilla drops a move that precedes it).
        app.update();
        let cmd_number = |app: &App| {
            let session = app.world().resource::<ClientGameSession>();
            session.net.as_ref().map_or(0, NetClient::cmd_number)
        };
        assert_eq!(cmd_number(&app), 0);
        drain(&server);

        // `cp` queued (`finish_loading_system`): usercmds flow every frame although the clock
        // has not started, so the server can put us into the world (#225).
        app.world_mut()
            .resource_mut::<ClientGameSession>()
            .link
            .phase = LinkPhase::Active;
        app.update();
        app.update();
        assert!(cmd_number(&app) >= 2, "one usercmd per frame while primed");
        let session = app.world().resource::<ClientGameSession>();
        assert_eq!(
            session.net.as_ref().map(NetClient::state),
            Some(ConnectionState::Primed)
        );

        let mut sv_in = Netchan::new(NetSource::Server, 0);
        let mut buf = vec![0u8; 16_384];
        let (n, _) = server.recv_from(&mut buf).unwrap();
        let mut payload = sv_in
            .process(&buf[..n])
            .unwrap()
            .expect("netchan packet")
            .payload;
        netchan_encode_from_header(&mut payload, 4242, false, |_| "").unwrap();
        let mut r = MsgReader::new(&payload);
        for _ in 0..3 {
            r.read_long().unwrap();
        }
        assert_eq!(r.read_byte().unwrap(), etgold_net::ClcOp::MoveNoDelta as u8);
        assert!(r.read_byte().unwrap() >= 1);
    }

    #[derive(Resource, Default)]
    struct PendingCvar(Option<(&'static str, &'static str)>);

    /// A console `set` during `Update`, before the bridge's cvar sync runs.
    fn apply_pending_cvar(mut pending: ResMut<PendingCvar>, mut cvars: ResMut<CvarStore>) {
        if let Some((name, value)) = pending.0.take() {
            cvars.0.set(name, value).unwrap();
        }
    }

    /// Queues a no-op reliable command and returns its sequence number.
    fn queue_probe(app: &mut App) -> i32 {
        app.world_mut()
            .resource_mut::<ClientGameSession>()
            .net
            .as_mut()
            .unwrap()
            .queue_reliable_command("noop")
            .unwrap()
    }

    #[test]
    fn www_download_change_is_sent_to_the_server_as_userinfo() {
        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<Time<Real>>()
            .init_resource::<CvarStore>()
            .init_resource::<InputSettings>()
            .init_resource::<ClientGameSession>()
            .init_resource::<HudViewModel>()
            .init_resource::<NetGraphHistory>()
            .init_resource::<ServerBrowserState>()
            .init_resource::<ConnectionUiState>()
            .init_resource::<SystemInfoState>()
            .init_resource::<PendingCvar>()
            .add_message::<ConsolePrintEvent>()
            .add_message::<LoadMapRequest>()
            .add_message::<crate::audio::MusicCommand>()
            .add_message::<crate::audio::ClearLoopingSoundsEvent>()
            .add_message::<crate::ui::stats::UiServerCommand>()
            .add_systems(PreUpdate, net_receive_system)
            .add_systems(
                Update,
                (
                    apply_pending_cvar,
                    crate::bridge::sync_cvars_to_input_system,
                )
                    .chain(),
            );
        crate::bridge::register_cgame_cvars(&mut app.world_mut().resource_mut::<CvarStore>().0);
        let (net, _server) = connected_client(&app.world().resource::<CvarStore>().0);
        app.world_mut().resource_mut::<ClientGameSession>().net = Some(net);
        app.update();

        let before = queue_probe(&mut app);
        app.world_mut().resource_mut::<PendingCvar>().0 = Some(("cl_wwwDownload", "0"));
        app.update();
        app.update();
        let after = queue_probe(&mut app);

        let session = app.world().resource::<ClientGameSession>();
        let net = session.net.as_ref().unwrap();
        assert_eq!(net.config().userinfo.get("cl_wwwDownload"), Some("0"));
        assert!(!net.config().www_download_enabled());
        assert_eq!(
            after - before,
            2,
            "exactly one `userinfo` command was queued"
        );
    }

    #[test]
    fn usercmds_are_not_duplicated_within_a_server_millisecond() {
        let cmd = |server_time, buttons| UserCmd {
            server_time,
            buttons,
            ..UserCmd::default()
        };
        let mut pacing = UserCmdPacing::default();
        assert_eq!(pacing.next(cmd(100, 0)).map(|c| c.server_time), Some(100));
        // Two more frames in the same millisecond: no new usercmd, but their taps are kept.
        assert!(pacing.next(cmd(100, 1)).is_none());
        assert!(
            pacing
                .next(UserCmd {
                    server_time: 100,
                    wbuttons: 4,
                    double_tap: 2,
                    ..UserCmd::default()
                })
                .is_none()
        );
        let next = pacing.next(cmd(101, 0)).unwrap();
        assert_eq!(next.server_time, 101);
        assert_eq!((next.buttons, next.wbuttons, next.double_tap), (1, 4, 2));
        assert_eq!(pacing.next(cmd(102, 0)).unwrap().buttons, 0, "merged once");

        // `com_maxfps 0`: 1000 frames inside 10 ms make 10 usercmds, well inside `CMD_BACKUP`.
        let mut pacing = UserCmdPacing::default();
        let pushed = (0..1000)
            .filter(|i| pacing.next(cmd(5_000 + i / 100, 0)).is_some())
            .count();
        assert_eq!(pushed, 10);
    }

    #[derive(Resource, Default)]
    struct LoadedIsCurrent(Option<bool>);

    fn probe_loaded_map(
        loaded: Res<LoadedMapAssets>,
        session: Res<ClientGameSession>,
        mut out: ResMut<LoadedIsCurrent>,
    ) {
        if let LinkPhase::Loading { map } = &session.link.phase {
            out.0 = Some(loaded_map_is_current(
                &loaded,
                map,
                session.link.map_requested_tick,
            ));
        }
    }

    #[test]
    fn stale_same_name_map_does_not_finish_loading() {
        let mut app = App::new();
        app.init_resource::<LoadedMapAssets>()
            .init_resource::<ClientGameSession>()
            .init_resource::<LoadedIsCurrent>()
            .add_systems(Update, probe_loaded_map);
        // `oasis` is already resident (local `map oasis`, or the previous connection).
        app.world_mut().resource_mut::<LoadedMapAssets>().map_name = Some("oasis".to_owned());
        app.update();

        // The server's gamestate asks for `oasis` again (pure VFS / new checksum feed).
        let requested = app.world_mut().change_tick();
        {
            let mut session = app.world_mut().resource_mut::<ClientGameSession>();
            session.link = LinkState::enter(
                LinkPhase::Loading {
                    map: "oasis".to_owned(),
                },
                0.0,
            );
            session.link.map_requested_tick = Some(requested);
        }
        app.update();
        assert_eq!(app.world().resource::<LoadedIsCurrent>().0, Some(false));

        // The renderer reloads the map for this request.
        {
            let mut loaded = app.world_mut().resource_mut::<LoadedMapAssets>();
            loaded.map_name = Some("maps/Oasis.bsp".to_owned());
        }
        app.update();
        assert_eq!(app.world().resource::<LoadedIsCurrent>().0, Some(true));

        // A different map never matches.
        {
            let mut session = app.world_mut().resource_mut::<ClientGameSession>();
            session.link.phase = LinkPhase::Loading {
                map: "goldrush".to_owned(),
            };
        }
        app.update();
        assert_eq!(app.world().resource::<LoadedIsCurrent>().0, Some(false));
    }

    #[test]
    fn impact_surfaces_follow_surface_flags() {
        use etgold_physics::contents::{SURF_METAL, SURF_SNOW, SURF_WOOD};
        assert_eq!(impact_surface_from_flags(SURF_METAL), ImpactSurface::Metal);
        assert_eq!(impact_surface_from_flags(SURF_WOOD), ImpactSurface::Wood);
        assert_eq!(impact_surface_from_flags(SURF_SNOW), ImpactSurface::Snow);
        assert_eq!(impact_surface_from_flags(0), ImpactSurface::Stone);
    }

    #[test]
    fn gore_cvars_gate_cgame_effects() {
        let mut gore = GoreSettings::default();
        assert!(cgame_vfx_allowed(VfxKind::Gibs, &gore, 0.0));
        assert!(cgame_vfx_allowed(VfxKind::BulletTracer, &gore, 0.3));
        assert!(!cgame_vfx_allowed(VfxKind::BulletTracer, &gore, 0.5));
        gore.gibs = false;
        gore.brass_time_ms = 0;
        gore.tracers = 0;
        assert!(!cgame_vfx_allowed(VfxKind::Gibs, &gore, 0.0));
        assert!(!cgame_vfx_allowed(VfxKind::BrassEject, &gore, 0.0));
        assert!(!cgame_vfx_allowed(VfxKind::BulletTracer, &gore, 0.0));
        assert!(cgame_vfx_allowed(VfxKind::RailTrail, &gore, 0.99));
        assert!(cgame_vfx_allowed(VfxKind::Explosion, &gore, 0.99));

        let mut state = 0;
        for _ in 0..1000 {
            let r = next_roll(&mut state);
            assert!((0.0..1.0).contains(&r));
        }
    }

    #[test]
    fn packet_pacing_follows_cl_ready_to_send_packet() {
        use ConnectionState::{Active, Challenging, Connected, Primed};
        // Handshake retransmits are NetClient's job.
        assert!(!ready_to_send_packet(Challenging, false, 5_000, 125, false));
        // Before the cgame runs: one packet a second.
        assert!(!ready_to_send_packet(Connected, false, 999, 125, true));
        assert!(ready_to_send_packet(Connected, false, 1000, 125, true));
        assert!(!ready_to_send_packet(Primed, false, 500, 125, true));
        // LAN: every frame.
        assert!(ready_to_send_packet(Active, true, 0, 30, true));
        // Internet: 1000 / cl_maxpackets ms between packets.
        assert!(!ready_to_send_packet(Active, true, 32, 30, false));
        assert!(ready_to_send_packet(Active, true, 33, 30, false));
        // cl_maxpackets is clamped to 15..=125.
        assert!(!ready_to_send_packet(Active, true, 65, 1, false));
        assert!(ready_to_send_packet(Active, true, 66, 1, false));
        assert!(ready_to_send_packet(Active, true, 8, 1000, false));
        assert!(!ready_to_send_packet(Active, true, 7, 1000, false));
    }

    #[test]
    fn lan_detection_and_map_names() {
        assert!(is_lan_address(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(is_lan_address(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 144))));
        assert!(is_lan_address(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert!(!is_lan_address(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
        assert_eq!(normalize_map_name("maps/Oasis.bsp"), "oasis");
        assert_eq!(normalize_map_name(" goldrush "), "goldrush");
    }

    #[test]
    fn console_target_arguments_accept_family_flags() {
        let (family, target) = family_and_target(&CmdArgs::tokenize("connect -6 [::1]:27960"));
        assert_eq!(family, AddressFamily::V6);
        assert_eq!(target.as_deref(), Some("[::1]:27960"));
        let (family, target) = family_and_target(&CmdArgs::tokenize("ping"));
        assert_eq!(family, AddressFamily::Any);
        assert!(target.is_none());
    }

    #[test]
    fn live_music_configstring_server_commands_are_routed() {
        use crate::audio::MusicCommand;

        assert_eq!(
            music_command_for_server_command("cs 2 \"sound/music/intro.wav sound/music/loop.wav\""),
            Some(MusicCommand::Start {
                intro: "sound/music/intro.wav".to_owned(),
                loop_track: "sound/music/loop.wav".to_owned(),
                fade_in_ms: 0,
            })
        );
        assert_eq!(
            music_command_for_server_command("cs 2 \"sound/music/oasis.wav\""),
            Some(MusicCommand::Start {
                intro: "sound/music/oasis.wav".to_owned(),
                loop_track: "sound/music/oasis.wav".to_owned(),
                fade_in_ms: 0,
            })
        );
        assert_eq!(
            music_command_for_server_command("cs 2 \"\""),
            Some(MusicCommand::Stop { fade_out_ms: 0 })
        );
        assert_eq!(
            music_command_for_server_command("cs 27 \"sound/music/next_loop.wav\""),
            Some(MusicCommand::Queue {
                track: "sound/music/next_loop.wav".to_owned(),
            })
        );
        assert_eq!(
            music_command_for_server_command("cs 27 \"\""),
            Some(MusicCommand::Queue {
                track: String::new(),
            })
        );
        assert!(music_command_for_server_command("cs 3 \"non-music\"").is_none());
    }

    #[test]
    fn alert_speaker_cgame_events_map_to_script_speaker_commands() {
        assert_eq!(
            script_speaker_command_from_cgame(&CGameAudioEvent::AlertSpeaker {
                speaker_index: 5,
                action: ScriptSpeakerAction::Toggle,
            }),
            Some(ScriptSpeakerCommand {
                index: 5,
                action: SpeakerAction::Toggle,
            })
        );
        assert_eq!(
            script_speaker_command_from_cgame(&CGameAudioEvent::AlertSpeaker {
                speaker_index: 2,
                action: ScriptSpeakerAction::On,
            }),
            Some(ScriptSpeakerCommand {
                index: 2,
                action: SpeakerAction::On,
            })
        );
        assert_eq!(
            script_speaker_command_from_cgame(&CGameAudioEvent::AlertSpeaker {
                speaker_index: 2,
                action: ScriptSpeakerAction::Off,
            }),
            Some(ScriptSpeakerCommand {
                index: 2,
                action: SpeakerAction::Off,
            })
        );
        assert!(
            script_speaker_command_from_cgame(&CGameAudioEvent::StopEntity { entity_num: 1 })
                .is_none()
        );
    }

    #[test]
    fn route_cgame_output_routes_blood_gibs_and_deduplicates_bullet_decals() {
        use etgold_cgame::{CGameDecalEvent, CGameVfxEvent};

        let mut app = App::new();
        let mut frame = LiveFrame {
            active: true,
            ..LiveFrame::default()
        };
        frame.output.vfx.push(CGameVfxEvent {
            kind: VfxKind::BloodImpact,
            origin: glam::Vec3::new(10.0, 20.0, 30.0),
            direction_or_end: glam::Vec3::Z,
            scale: 1.0,
            color: [0.7, 0.05, 0.05, 1.0],
            duration_ms: 250,
        });
        frame.output.vfx.push(CGameVfxEvent {
            kind: VfxKind::Gibs,
            origin: glam::Vec3::new(40.0, 50.0, 60.0),
            direction_or_end: glam::Vec3::Z,
            scale: 1.2,
            color: [0.6, 0.04, 0.04, 1.0],
            duration_ms: 800,
        });
        frame.output.vfx.push(CGameVfxEvent {
            kind: VfxKind::ImpactSparks,
            origin: glam::Vec3::new(100.0, 0.0, 32.0),
            direction_or_end: glam::Vec3::X,
            scale: 0.8,
            color: [1.0, 0.85, 0.4, 1.0],
            duration_ms: 200,
        });
        frame.output.decals.push(CGameDecalEvent {
            kind: CgDecalKind::BulletHoleMetal,
            origin: glam::Vec3::new(100.0, 0.0, 32.0),
            normal: glam::Vec3::X,
            radius: 3.0,
        });

        app.insert_resource(frame)
            .init_resource::<ClientGameSession>()
            .init_resource::<HudViewModel>()
            .init_resource::<GoreSettings>()
            .add_message::<crate::audio::VoiceChatEvent>()
            .add_message::<ConsolePrintEvent>()
            .add_message::<PlaySoundEvent>()
            .add_message::<ScriptSpeakerCommand>()
            .add_message::<SpawnVfxEvent>()
            .add_message::<SpawnDecalEvent>()
            .add_message::<crate::render::splash::WaterSplashEvent>()
            .add_systems(Update, route_cgame_output_system);

        app.update();

        let vfx_events: Vec<_> = app
            .world()
            .resource::<Messages<SpawnVfxEvent>>()
            .iter_current_update_messages()
            .cloned()
            .collect();
        assert!(
            vfx_events
                .iter()
                .any(|e| matches!(e, SpawnVfxEvent::BloodPuff { .. })),
            "BloodImpact must route to SpawnVfxEvent::BloodPuff"
        );
        assert!(
            vfx_events
                .iter()
                .any(|e| matches!(e, SpawnVfxEvent::GibBurst { .. })),
            "Gibs must route to SpawnVfxEvent::GibBurst"
        );
        assert!(
            !vfx_events.iter().any(|e| matches!(
                e,
                SpawnVfxEvent::ImpactSparks {
                    surface: ImpactSurface::Flesh,
                    ..
                }
            )),
            "Blood/Gibs must never route to ImpactSparks"
        );

        let decal_events: Vec<_> = app
            .world()
            .resource::<Messages<SpawnDecalEvent>>()
            .iter_current_update_messages()
            .cloned()
            .collect();
        assert_eq!(decal_events.len(), 1);
        assert_eq!(decal_events[0].kind, DecalKind::BulletHoleMetal);
    }
}
