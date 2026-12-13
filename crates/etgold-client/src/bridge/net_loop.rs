//! Live multiplayer loop wiring [`NetClient`] into the Bevy frame in `CL_Frame` order
//! (ET:Legacy `client/cl_main.c`, `cl_input.c`, `cl_cgame.c`):
//!
//! 1. `PreUpdate` ([`net_receive_system`]): cvar sync, `NetClient::poll`, and routing of
//!    `ClientEvent`s (`CL_PacketEvent` / `CL_GetServerCommand` / `CL_GetSnapshot`) into the
//!    [`etgold_cgame::CGameRuntime`].
//! 2. `Update` ([`finish_loading_system`]): the loading state between `svc_gamestate` and `cp`.
//!    The map named by the `CS_SERVERINFO` `mapname` is loaded, the clip map is built, and only
//!    then the `cp` pure checksums are queued.
//! 3. `PostUpdate` ([`net_frame_system`]): `CL_SetCGameTime`, `CL_CreateNewCommands`,
//!    `CL_ReadyToSendPacket` + `CL_WritePacket`, then one cgame frame whose [`CGameOutput`]
//!    feeds camera, audio, VFX, world entities, and the HUD.

mod connection;
mod frame;
mod output;
mod receive;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use bevy::ecs::change_detection::Tick;
use bevy::platform::time::Instant;
use bevy::prelude::*;
use etgold_cgame::{CGameOutput, ClientEngineApi};
use etgold_cvar::CvarRegistry;
// The `CL_CreateNewCommands` / `CL_ReadyToSendPacket` pacing lives in `etgold_net::pacing`
// so the live `etlded` harness drives the exact same connect path.
pub use etgold_net::pacing::{
    DEFAULT_MAX_PACKETS, MAX_MAX_PACKETS, MIN_MAX_PACKETS, PRE_GAMESTATE_PACKET_INTERVAL_MS,
    UserCmdPacing, is_lan_address, ready_to_send_packet,
};
use etgold_physics::ClipMap;

pub use self::connection::{
    clientinfo_text, configstrings_text, connect, connect_hosted, disconnect,
    disconnect_on_exit_system, ping, print_console, rcon, reconnect, server_status,
};
pub use self::frame::net_frame_system;
pub use self::output::{
    play_sound_from_cgame_for_listener, route_cgame_output_system,
    script_speaker_command_from_cgame,
};
pub use self::receive::{
    NetAudioParams, finish_loading_system, load_cgame_map_entities, loaded_map_is_current,
    music_command_for_server_command, net_receive_system, sync_cgame_vehicle_defs,
};

/// `PostUpdate` ordering boundary between systems that populate [`LiveFrame`]
/// (`net_frame_system`, `demo_frame_system`) and every system that consumes it.
#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LiveFrameSet {
    /// Populates [`LiveFrame`] for the current tick (live network frame or demo playback frame).
    Produce,
}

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

/// Frozen player/clock state captured while `Connection Interrupted` is active so local
/// prediction, camera look, and world extrapolation halt until the server responds or the
/// active timeout expires.
#[derive(Debug, Clone, Copy)]
pub struct FrozenLinkState {
    /// Frozen `cg.time` handed to cgame so entities and view stay motionless.
    pub cg_time: i32,
    /// View angles `[pitch, yaw, roll]` captured when the interruption began.
    pub view_angles_deg: [f32; 3],
    /// Selected weapon captured when the interruption began.
    pub weapon: u8,
    /// Realtime (seconds) of the last `MoveNoDelta` keepalive probe sent to the server.
    pub last_probe_secs: Option<f64>,
}

/// Per-connection client loop state stored in [`crate::bridge::ClientGameSession`].
#[derive(Default)]
pub struct LinkState {
    /// Current phase.
    pub phase: LinkPhase,
    /// World collision for prediction, built once the map is loaded.
    pub clipmap: Option<Arc<ClipMap>>,
    /// Middle coach brush, used to interpolate Norddal's map and compass target.
    pub(crate) norddal_coach_model: Option<usize>,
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
    /// `LoadedMapAssets` changed after it counts as loaded, so a same-name map left over from
    /// an earlier load (unpure VFS, old checksum feed) cannot complete the loading state.
    pub map_requested_tick: Option<Tick>,
    /// Usercmd pacing (`CL_CreateNewCommands`) for frames sharing a `server_time` millisecond.
    pub cmd_pacing: UserCmdPacing,
    /// Password of an `et://host/password` target, stored into the `password` cvar by the next
    /// [`net_frame_system`] (`CL_Connect_f`: `Cvar_Set("password", ...)`), so the userinfo
    /// rebuilt from cvars keeps carrying it.
    pub pending_password: Option<String>,
    /// The server belongs to this client. Its password stays local to this connection.
    pub hosted: bool,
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
    /// Active freeze state while `Connection Interrupted` is holding local movement and probing
    /// the server for recovery.
    pub frozen: Option<FrozenLinkState>,
    /// Most recent mod anti-cheat violation broadcast observed on this connection (e.g. N!tmod
    /// `NxAC Server - Slot #...`), attached to the disconnect dialog if the server drops us.
    pub last_anticheat_notice: Option<String>,
}

impl LinkState {
    pub(super) fn enter(phase: LinkPhase, now_secs: f64) -> Self {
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
    /// Whether this frame was synthesized offline for a `--scene` capture rather than a live
    /// server connection or demo playback. Offline BSP brushes, scripted prop previews,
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
    /// Seconds remaining before an unresponsive server times out and disconnects, `Some` while
    /// [`Self::interrupted`] is caused by server packet silence.
    pub interrupted_remaining_secs: Option<f32>,
    /// Typed cgame output (render events are consumed by `world`, the rest by
    /// [`route_cgame_output_system`]).
    pub output: CGameOutput,
}

/// Minimal [`ClientEngineApi`] used for `CGameModule::init` (reads cvars only).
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

/// Bare lowercase map name (`maps/Oasis.bsp` -> `oasis`, `maps/ironvalley.egw` -> `ironvalley`).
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
