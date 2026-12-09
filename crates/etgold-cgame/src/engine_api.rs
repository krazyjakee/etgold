//! Engine trait boundary (`ClientEngineApi` / `CGameModule`) per Technical Specification ADR #2.
//!
//! Keeps `etgold-cgame` 100% Bevy-free and decoupled from rendering, audio, and OS I/O so game
//! logic can be tested headlessly and optionally swapped with a future native FFI host layer.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use etgold_net::{Gamestate, Snapshot, UserCmd};
use etgold_physics::{ClipMap, TraceResult};
use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::classes::Team;
use crate::events::MeansOfDeath;
use crate::interp::InterpolatedEntity;
use crate::weapons::WeaponId;

mod output;

pub use output::{
    CGameAudioEvent, CGameChatMessage, CGameDecalEvent, CGameGibEvent, CGameHitEvent,
    CGameHudAlert, CGameKillFeedEntry, CGameLightEvent, CGameOutput, CGamePrompt, CGameRenderEvent,
    CGameShaderRemap, CGameShotEvent, CGameVfxEvent, CGameVoiceChat, CGameXpGain, CHAN_ANNOUNCER,
    CHAN_AUTO, CHAN_BODY, CHAN_ITEM, CHAN_LOCAL, CHAN_LOCAL_SOUND, CHAN_VOICE, CHAN_WEAPON,
    DecalKind, HitEventKind, HudAlertChannel, PopupIcon, SND_CUTOFF, SND_CUTOFF_ALL,
    SND_NO_ATTENUATION, SND_NOCUT, SND_OKTOCUT, SND_PAUSABLE, SND_REQUESTCUT, SOUND_RANGE_DEFAULT,
    ScriptSpeakerAction, ShotHand, VfxKind, VoiceChatMode,
};

/// Errors returned by [`CGameModule`] lifecycle or frame operations.
#[derive(Debug, Error)]
pub enum CGameError {
    /// Module was ticked or updated before [`CGameModule::init`].
    #[error("cgame module is not initialized")]
    NotInitialized,
    /// Invalid or malformed server configstring payload.
    #[error("invalid configstring {index}: {reason}")]
    InvalidConfigstring {
        /// Configstring index (`0..1024`).
        index: u16,
        /// Human-readable reason.
        reason: String,
    },
    /// Invalid entity or snapshot payload.
    #[error("invalid snapshot data: {0}")]
    InvalidSnapshot(String),
}

/// A cvar the cgame reads (`cg_cvars.c` registration table subset).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CGameCvarDef {
    /// Cvar name.
    pub name: &'static str,
    /// ET:Legacy default value.
    pub default: &'static str,
    /// `CVAR_ARCHIVE`.
    pub archive: bool,
    /// `CVAR_USERINFO` (sent to the server in the userinfo string).
    pub userinfo: bool,
    /// `CVAR_CHEAT`.
    pub cheat: bool,
}

const fn cvar(name: &'static str, default: &'static str) -> CGameCvarDef {
    CGameCvarDef {
        name,
        default,
        archive: true,
        userinfo: false,
        cheat: false,
    }
}

const fn cheat_cvar(name: &'static str, default: &'static str) -> CGameCvarDef {
    CGameCvarDef {
        name,
        default,
        archive: false,
        userinfo: false,
        cheat: true,
    }
}

const fn systeminfo_cvar(name: &'static str, default: &'static str) -> CGameCvarDef {
    CGameCvarDef {
        name,
        default,
        archive: false,
        userinfo: false,
        cheat: false,
    }
}

/// View, zoom and weapon-switching cvars read by `CGameRuntime::update_cvars`, with their
/// ET:Legacy defaults; hosts register any that are missing. `cg_uinfo` is written by the
/// cgame (`CVAR_ROM | CVAR_USERINFO`).
pub const CGAME_CVARS: &[CGameCvarDef] = &[
    cvar("cg_fov", "90"),
    cvar("cg_gunFovOffset", "75"),
    cvar("cg_bobbing", "0.0"),
    cheat_cvar("cg_thirdPerson", "0"),
    cheat_cvar("cg_thirdPersonRange", "80"),
    cheat_cvar("cg_thirdPersonAngle", "0"),
    cvar("cg_zoomDefaultSniper", "20"),
    cvar("cg_zoomStepSniper", "2"),
    cvar("cg_scopedSensitivityScaler", "0.6"),
    cvar("cg_weapzoomFov", "75"),
    cvar("cg_weapzoomInTimeMs", "100"),
    cvar("cg_weapzoomOutTimeMs", "100"),
    cvar("cg_weapzoomSensitivityScale", "1.0"),
    cvar("cg_weapzoomSensitivityOverride", "0"),
    cvar("cg_useWeapsForZoom", "1"),
    cvar("cg_cycleAllWeaps", "1"),
    cvar("cg_weapBankCollisions", "0"),
    cvar("cg_weapaltReloads", "0"),
    cvar("cg_weapaltSwitches", "1"),
    cvar("cg_weapaltMgAutoProne", "1"),
    cvar("cg_noAmmoAutoSwitch", "1"),
    cvar("cg_weaponCycleDelay", "150"),
    cvar("cg_weapSwitchNoAmmoSounds", "1"),
    cvar("cg_autoReload", "1"),
    cvar("cg_autoAction", "4"),
    cvar("cg_autoactivate", "1"),
    cvar("cg_predictItems", "1"),
    cvar("cg_activateLean", "0"),
    cvar("cg_locations", "3"),
    // Prediction (`CG_UpdateCvars`): `pmove_fixed` / `pmove_msec` are `CVAR_SYSTEMINFO` (the
    // server's values win), `cg_errordecay` is `CVAR_CHEAT`.
    systeminfo_cvar("pmove_fixed", "0"),
    systeminfo_cvar("pmove_msec", "8"),
    cheat_cvar("cg_errordecay", "100"),
    // Mod-compatibility client cvars (ETPro / silEnT / N!tmod). Fixed physics is server-side
    // only (`b_fixedphysics` in `CS_SERVERINFO`), so there is no client cvar for it.
    cvar("b_hitsounds", "1"),
    CGameCvarDef {
        name: "cg_uinfo",
        default: "0",
        archive: false,
        userinfo: true,
        cheat: false,
    },
];

/// Engine services exposed to [`CGameModule`] (ADR #2 syscall boundary).
///
/// Implemented by `etgold-client` (or headless test harnesses like [`RecordingEngineApi`]).
pub trait ClientEngineApi {
    /// Current client simulation timestamp in milliseconds.
    fn server_time_ms(&self) -> i32;

    /// Read a cvar value by name, if present.
    fn get_cvar(&self, name: &str) -> Option<String>;

    /// Read a cvar value by name, borrowing when the host keeps cvars in memory.
    fn get_cvar_cow(&self, name: &str) -> Option<Cow<'_, str>> {
        self.get_cvar(name).map(Cow::Owned)
    }

    /// Monotonic generation counter for the host's cvar table, when available.
    ///
    /// Returning `Some(gen)` lets [`crate::CGameRuntime::sync_cvars`] skip all cvar lookups and
    /// parses in O(1) on steady-state frames when `gen` has not changed.
    fn cvar_generation(&self) -> Option<u64> {
        None
    }

    /// Set a cvar value by name.
    fn set_cvar(&mut self, name: &str, value: &str);

    /// Read a server configstring by index (`0..1024`).
    fn get_configstring(&self, index: u16) -> Option<&str>;

    /// Access the loaded world BSP [`ClipMap`] for movement prediction and traces.
    fn clipmap(&self) -> &ClipMap;

    /// Sweep a box trace against static world geometry.
    fn box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.clipmap()
            .box_trace(start, end, mins, maxs, 0, content_mask)
    }

    /// Query combined `CONTENTS_*` flags at a Z-up world point.
    fn point_contents(&self, point: Vec3) -> u32 {
        self.clipmap().point_contents(point, 0)
    }

    /// Queue a reliable client command to send to the server (`clc_clientCommand`).
    fn send_client_command(&mut self, command: &str);

    /// Whether [`Self::submit_output`] consumes the frame output.
    ///
    /// Hosts that consume the [`CGameOutput`] returned by [`CGameModule::frame`] directly and
    /// leave [`Self::submit_output`] as a no-op can return `false` to skip cloning the entire
    /// frame output every frame.
    fn wants_submit_output(&self) -> bool {
        true
    }

    /// Submit a frame's typed [`CGameOutput`] to engine subsystems (renderer, audio, VFX, UI).
    fn submit_output(&mut self, output: CGameOutput);
}

/// Input bundle passed into [`CGameModule::frame`] each render/simulation frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CGameFrameInput {
    /// Target client render/interpolation time in server milliseconds (`cg.time`).
    pub cg_time_ms: i32,
    /// Sub-millisecond fraction in `[0.0, 1.0)` of [`Self::cg_time_ms`] for smooth entity and
    /// local-player interpolation at high render frame rates (`> 200 FPS`).
    pub sub_ms: f32,
    /// Fixed simulation / `usercmd` tick interval in milliseconds (`1000 / com_maxfps`, e.g. `8`
    /// at `125 Hz`). `0` or `1` disables decoupled local-player tick interpolation (legacy coupled
    /// behaviour).
    pub tick_interval_ms: i32,
    /// Live render-frame client view angles `[pitch, yaw, roll]` in degrees from raw mouse input
    /// so camera orientation updates with zero latency between physics ticks.
    pub live_view_angles_deg: Option<[f32; 3]>,
    /// Frame delta time in seconds for viewmodel springs and animations.
    pub dt_sec: f32,
    /// Raw look angular delta `[delta_pitch, delta_yaw]` in degrees for weapon sway.
    pub look_delta_deg: Vec2,
    /// Base player FOV (`cg_fov`, default `90.0`).
    pub base_fov_deg: f32,
}

impl Default for CGameFrameInput {
    fn default() -> Self {
        Self {
            cg_time_ms: 0,
            sub_ms: 0.0,
            tick_interval_ms: 0,
            live_view_angles_deg: None,
            dt_sec: 1.0 / 60.0,
            look_delta_deg: Vec2::ZERO,
            base_fov_deg: 90.0,
        }
    }
}

/// Core `cgame` module trait separating game rules from engine host (`vmMain` analogue).
pub trait CGameModule {
    /// Initialize module state for a new level / connection.
    fn init(&mut self, engine: &mut dyn ClientEngineApi) -> Result<(), CGameError>;

    /// Reset and release level-scoped module state.
    fn shutdown(&mut self);

    /// Apply an initial `svc_gamestate` (configstrings, client number, baselines).
    fn on_gamestate(&mut self, gamestate: &Gamestate) -> Result<(), CGameError>;

    /// Apply a single updated configstring (`cs <index> <value>`).
    fn on_configstring(&mut self, index: u16, value: &str) -> Result<(), CGameError>;

    /// Process a reliable server command string (`svc_serverCommand`).
    fn on_server_command(&mut self, command: &str) -> Result<CGameOutput, CGameError>;

    /// Ingest a newly decoded world snapshot (`svc_snapshot`), shared via [`Arc`] to avoid
    /// per-snapshot deep copies on ET:Legacy / Native profiles.
    fn on_snapshot(&mut self, snapshot: Arc<Snapshot>) -> Result<(), CGameError>;

    /// Record a newly sampled local `UserCmd` into the prediction ring buffer.
    fn push_usercmd(&mut self, cmd: UserCmd) -> i32;

    /// Advance interpolation, client-side prediction, weapon viewmodel, class HUD state,
    /// and event dispatch for a single frame, returning all emitted engine outputs.
    fn frame(
        &mut self,
        engine: &mut dyn ClientEngineApi,
        input: CGameFrameInput,
    ) -> Result<CGameOutput, CGameError>;

    /// Borrow the latest interpolated visible entities from the most recent frame.
    fn interpolated_entities(&self) -> &[InterpolatedEntity];
}

/// Headless in-memory [`ClientEngineApi`] implementation for unit/integration tests and tools.
#[derive(Debug, Clone)]
pub struct RecordingEngineApi {
    /// Simulated server time in milliseconds.
    pub time_ms: i32,
    /// World collision map.
    pub clipmap: ClipMap,
    /// Cvar key/value table.
    pub cvars: BTreeMap<String, String>,
    /// Configstring table.
    pub configstrings: BTreeMap<u16, String>,
    /// Captured reliable client commands.
    pub sent_commands: Vec<String>,
    /// Captured frame outputs submitted via [`ClientEngineApi::submit_output`].
    pub submitted_outputs: Vec<CGameOutput>,
}

impl Default for RecordingEngineApi {
    fn default() -> Self {
        Self::new(ClipMap::empty())
    }
}

impl RecordingEngineApi {
    /// Construct a new [`RecordingEngineApi`] wrapping `clipmap`.
    #[must_use]
    pub fn new(clipmap: ClipMap) -> Self {
        Self {
            time_ms: 0,
            clipmap,
            cvars: BTreeMap::new(),
            configstrings: BTreeMap::new(),
            sent_commands: Vec::new(),
            submitted_outputs: Vec::new(),
        }
    }
}

impl ClientEngineApi for RecordingEngineApi {
    fn server_time_ms(&self) -> i32 {
        self.time_ms
    }

    fn get_cvar(&self, name: &str) -> Option<String> {
        self.cvars.get(name).cloned()
    }

    fn get_cvar_cow(&self, name: &str) -> Option<Cow<'_, str>> {
        self.cvars.get(name).map(|v| Cow::Borrowed(v.as_str()))
    }

    fn set_cvar(&mut self, name: &str, value: &str) {
        self.cvars.insert(name.to_owned(), value.to_owned());
    }

    fn get_configstring(&self, index: u16) -> Option<&str> {
        self.configstrings.get(&index).map(String::as_str)
    }

    fn clipmap(&self) -> &ClipMap {
        &self.clipmap
    }

    fn send_client_command(&mut self, command: &str) {
        self.sent_commands.push(command.to_owned());
    }

    fn submit_output(&mut self, output: CGameOutput) {
        self.submitted_outputs.push(output);
    }
}
