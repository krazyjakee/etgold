//! Protocol 84 & ET:Legacy wire definitions: `ProtocolProfile`, `EntityState`, `PlayerState`,
//! `UserCmd`, `SvcOp`, `ClcOp`, and exact delta-compression codecs (`qcommon/msg.c`).

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::error::NetError;
use crate::msg::{MsgReader, MsgWriter};

/// Wolfenstein: Enemy Territory / ET:Legacy wire protocol version (`PROTOCOL_VERSION`).
pub const PROTOCOL_VERSION: u32 = 84;
/// Entity index bit width (`GENTITYNUM_BITS`).
pub const GENTITYNUM_BITS: i32 = 10;
/// Maximum number of networked entities (`MAX_GENTITIES = 1 << GENTITYNUM_BITS`).
pub const MAX_GENTITIES: usize = 1 << (GENTITYNUM_BITS as usize);
/// Sentinel entity number indicating entity removal / end of packet entities (`MAX_GENTITIES - 1`).
pub const ENTITYNUM_NONE: i32 = (MAX_GENTITIES as i32) - 1;
/// Animation index bit width (`ANIM_BITS`).
pub const ANIM_BITS: i32 = 10;
/// Maximum configstrings (`MAX_CONFIGSTRINGS`).
pub const MAX_CONFIGSTRINGS: usize = 1024;
/// Maximum `stats` slots in `playerState_t` (`MAX_STATS`).
pub const MAX_STATS: usize = 16;
/// Maximum `persistant` slots in `playerState_t` (`MAX_PERSISTANT`).
pub const MAX_PERSISTANT: usize = 16;
/// Maximum `holdable` slots in `playerState_t` (`MAX_HOLDABLE`).
pub const MAX_HOLDABLE: usize = 16;
/// Maximum `powerups` slots in `playerState_t` (`MAX_POWERUPS`).
pub const MAX_POWERUPS: usize = 16;
/// Maximum weapons in `playerState_t` (`MAX_WEAPONS`).
pub const MAX_WEAPONS: usize = 64;
/// Maximum ring-buffered events in `entityState_t` / `playerState_t` (`MAX_EVENTS` / `MAX_PS_EVENTS`).
pub const MAX_PS_EVENTS: usize = 4;
/// Maximum `areamask` byte length in a snapshot (`MAX_MAP_AREA_BYTES`).
pub const MAX_MAP_AREA_BYTES: usize = 32;
/// Snapshot history ring size (`PACKET_BACKUP`).
pub const PACKET_BACKUP: usize = 32;
/// Mask for indexing into [`PACKET_BACKUP`].
pub const PACKET_MASK: usize = PACKET_BACKUP - 1;
/// Unacknowledged `usercmd_t` ring size (`CMD_BACKUP`).
pub const CMD_BACKUP: usize = 64;
/// Mask for indexing into [`CMD_BACKUP`].
pub const CMD_MASK: usize = CMD_BACKUP - 1;
/// Reliable command ring size (`MAX_RELIABLE_COMMANDS` in Wolfenstein: ET / ET:Legacy).
pub const MAX_RELIABLE_COMMANDS: usize = 256;
/// Maximum `usercmd_t` entries bundled into a single `clc_move` packet (`MAX_PACKET_USERCMDS`).
pub const MAX_PACKET_USERCMDS: usize = 32;

/// Small-integer float quantization bit width (`FLOAT_INT_BITS`).
pub const FLOAT_INT_BITS: i32 = 13;
/// Small-integer float quantization bias (`FLOAT_INT_BIAS = 1 << (FLOAT_INT_BITS - 1)`).
pub const FLOAT_INT_BIAS: i32 = 1 << (FLOAT_INT_BITS - 1);

/// `usercmd_t.buttons` bit flags (`q_shared.h`).
pub mod buttons {
    /// Primary fire (`+attack`).
    pub const BUTTON_ATTACK: u8 = 1;
    /// Chat / talk balloon active.
    pub const BUTTON_TALK: u8 = 2;
    /// Salute / gesture (`+salute`).
    pub const BUTTON_GESTURE: u8 = 8;
    /// Walking speed modifier.
    pub const BUTTON_WALKING: u8 = 16;
    /// Sprint (`+sprint`).
    pub const BUTTON_SPRINT: u8 = 32;
    /// Activate / use (`+activate`).
    pub const BUTTON_ACTIVATE: u8 = 64;
    /// Any key pressed.
    pub const BUTTON_ANY: u8 = 128;

    /// Secondary fire / alt-mode (`+attack2`).
    pub const WBUTTON_ATTACK2: u8 = 1;
    /// Binoculars / scope zoom (`+zoom`).
    pub const WBUTTON_ZOOM: u8 = 2;
    /// Manual weapon reload (`+reload`).
    pub const WBUTTON_RELOAD: u8 = 8;
    /// Lean left (`+leanleft`).
    pub const WBUTTON_LEANLEFT: u8 = 16;
    /// Lean right (`+leanright`).
    pub const WBUTTON_LEANRIGHT: u8 = 32;
    /// Drop weapon / objective.
    pub const WBUTTON_DROP: u8 = 64;
    /// Prone toggle (`+prone`).
    pub const WBUTTON_PRONE: u8 = 128;
}

/// Target server wire dialect isolating vanilla ET 2.60b vs ET:Legacy quirks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProtocolProfile {
    /// Vanilla Wolfenstein: Enemy Territory 2.60b (`etmain`).
    Et260b,
    /// ET:Legacy (`etlded`, `legacy` mod / compatible Protocol 84 extensions).
    #[default]
    EtLegacy,
}

impl ProtocolProfile {
    /// Numeric wire protocol version (`84`).
    #[must_use]
    pub const fn protocol_version(self) -> u32 {
        PROTOCOL_VERSION
    }

    /// Whether high-ASCII (`>= 0x80`) bytes are stripped to `'.'` in netstrings & XOR keys.
    #[must_use]
    pub const fn strip_high_ascii(self) -> bool {
        matches!(self, Self::Et260b)
    }

    /// Canonical `entityState_t` netfield table for this profile.
    #[must_use]
    pub const fn entity_state_fields(self) -> &'static [NetFieldSpec] {
        &ENTITY_STATE_FIELDS
    }

    /// Canonical `playerState_t` netfield table for this profile.
    #[must_use]
    pub const fn player_state_fields(self) -> &'static [NetFieldSpec] {
        &PLAYER_STATE_FIELDS
    }

    /// Default `etVersion` userinfo / engine identification string.
    #[must_use]
    pub const fn default_et_version(self) -> &'static str {
        match self {
            Self::Et260b => "ET 2.60b linux-i386",
            Self::EtLegacy => "ET:Legacy v2.83.2 linux-x86_64",
        }
    }
}

/// Descriptor for a single delta-compressed network field (`netField_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetFieldSpec {
    /// Field name matching `qcommon/msg.c`.
    pub name: &'static str,
    /// Bit width (`0` = float, negative = signed integer, positive = unsigned integer).
    pub bits: i32,
}

/// Exact 71-entry `entityStateFields[]` table from Wolfenstein: ET 2.60b / ET:Legacy `qcommon/msg.c`.
pub const ENTITY_STATE_FIELDS: [NetFieldSpec; 71] = [
    NetFieldSpec {
        name: "eType",
        bits: 8,
    },
    NetFieldSpec {
        name: "eFlags",
        bits: 24,
    },
    NetFieldSpec {
        name: "pos.trType",
        bits: 8,
    },
    NetFieldSpec {
        name: "pos.trTime",
        bits: 32,
    },
    NetFieldSpec {
        name: "pos.trDuration",
        bits: 32,
    },
    NetFieldSpec {
        name: "pos.trBase[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "pos.trBase[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "pos.trBase[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "pos.trDelta[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "pos.trDelta[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "pos.trDelta[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "apos.trType",
        bits: 8,
    },
    NetFieldSpec {
        name: "apos.trTime",
        bits: 32,
    },
    NetFieldSpec {
        name: "apos.trDuration",
        bits: 32,
    },
    NetFieldSpec {
        name: "apos.trBase[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "apos.trBase[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "apos.trBase[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "apos.trDelta[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "apos.trDelta[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "apos.trDelta[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "time",
        bits: 32,
    },
    NetFieldSpec {
        name: "time2",
        bits: 32,
    },
    NetFieldSpec {
        name: "origin[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "origin[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "origin[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "origin2[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "origin2[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "origin2[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "angles[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "angles[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "angles[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "angles2[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "angles2[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "angles2[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "otherEntityNum",
        bits: GENTITYNUM_BITS,
    },
    NetFieldSpec {
        name: "otherEntityNum2",
        bits: GENTITYNUM_BITS,
    },
    NetFieldSpec {
        name: "groundEntityNum",
        bits: GENTITYNUM_BITS,
    },
    NetFieldSpec {
        name: "loopSound",
        bits: 8,
    },
    NetFieldSpec {
        name: "constantLight",
        bits: 32,
    },
    NetFieldSpec {
        name: "dl_intensity",
        bits: 32,
    },
    NetFieldSpec {
        name: "modelindex",
        bits: 9,
    },
    NetFieldSpec {
        name: "modelindex2",
        bits: 9,
    },
    NetFieldSpec {
        name: "frame",
        bits: 16,
    },
    NetFieldSpec {
        name: "clientNum",
        bits: 8,
    },
    NetFieldSpec {
        name: "solid",
        bits: 24,
    },
    NetFieldSpec {
        name: "event",
        bits: 10,
    },
    NetFieldSpec {
        name: "eventParm",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventSequence",
        bits: 8,
    },
    NetFieldSpec {
        name: "events[0]",
        bits: 8,
    },
    NetFieldSpec {
        name: "events[1]",
        bits: 8,
    },
    NetFieldSpec {
        name: "events[2]",
        bits: 8,
    },
    NetFieldSpec {
        name: "events[3]",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventParms[0]",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventParms[1]",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventParms[2]",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventParms[3]",
        bits: 8,
    },
    NetFieldSpec {
        name: "powerups",
        bits: 16,
    },
    NetFieldSpec {
        name: "weapon",
        bits: 8,
    },
    NetFieldSpec {
        name: "legsAnim",
        bits: ANIM_BITS,
    },
    NetFieldSpec {
        name: "torsoAnim",
        bits: ANIM_BITS,
    },
    NetFieldSpec {
        name: "density",
        bits: 10,
    },
    NetFieldSpec {
        name: "dmgFlags",
        bits: 32,
    },
    NetFieldSpec {
        name: "onFireStart",
        bits: 32,
    },
    NetFieldSpec {
        name: "onFireEnd",
        bits: 32,
    },
    NetFieldSpec {
        name: "nextWeapon",
        bits: 8,
    },
    NetFieldSpec {
        name: "teamNum",
        bits: 8,
    },
    NetFieldSpec {
        name: "effect1Time",
        bits: 32,
    },
    NetFieldSpec {
        name: "effect2Time",
        bits: 32,
    },
    NetFieldSpec {
        name: "effect3Time",
        bits: 32,
    },
    NetFieldSpec {
        name: "animMovetype",
        bits: 4,
    },
    NetFieldSpec {
        name: "aiState",
        bits: 2,
    },
];

/// Exact 77-entry `playerStateFields[]` table from Wolfenstein: ET 2.60b / ET:Legacy `qcommon/msg.c`.
pub const PLAYER_STATE_FIELDS: [NetFieldSpec; 77] = [
    NetFieldSpec {
        name: "commandTime",
        bits: 32,
    },
    NetFieldSpec {
        name: "pm_type",
        bits: 8,
    },
    NetFieldSpec {
        name: "bobCycle",
        bits: 8,
    },
    NetFieldSpec {
        name: "pm_flags",
        bits: 16,
    },
    NetFieldSpec {
        name: "pm_time",
        bits: -16,
    },
    NetFieldSpec {
        name: "origin[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "origin[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "origin[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "velocity[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "velocity[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "velocity[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "weaponTime",
        bits: -16,
    },
    NetFieldSpec {
        name: "weaponDelay",
        bits: -16,
    },
    NetFieldSpec {
        name: "grenadeTimeLeft",
        bits: -16,
    },
    NetFieldSpec {
        name: "gravity",
        bits: 16,
    },
    NetFieldSpec {
        name: "leanf",
        bits: 0,
    },
    NetFieldSpec {
        name: "speed",
        bits: 16,
    },
    NetFieldSpec {
        name: "delta_angles[0]",
        bits: 16,
    },
    NetFieldSpec {
        name: "delta_angles[1]",
        bits: 16,
    },
    NetFieldSpec {
        name: "delta_angles[2]",
        bits: 16,
    },
    NetFieldSpec {
        name: "groundEntityNum",
        bits: GENTITYNUM_BITS,
    },
    NetFieldSpec {
        name: "legsTimer",
        bits: 16,
    },
    NetFieldSpec {
        name: "torsoTimer",
        bits: 16,
    },
    NetFieldSpec {
        name: "legsAnim",
        bits: ANIM_BITS,
    },
    NetFieldSpec {
        name: "torsoAnim",
        bits: ANIM_BITS,
    },
    NetFieldSpec {
        name: "movementDir",
        bits: 8,
    },
    NetFieldSpec {
        name: "eFlags",
        bits: 24,
    },
    NetFieldSpec {
        name: "eventSequence",
        bits: 8,
    },
    NetFieldSpec {
        name: "events[0]",
        bits: 8,
    },
    NetFieldSpec {
        name: "events[1]",
        bits: 8,
    },
    NetFieldSpec {
        name: "events[2]",
        bits: 8,
    },
    NetFieldSpec {
        name: "events[3]",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventParms[0]",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventParms[1]",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventParms[2]",
        bits: 8,
    },
    NetFieldSpec {
        name: "eventParms[3]",
        bits: 8,
    },
    NetFieldSpec {
        name: "clientNum",
        bits: 8,
    },
    NetFieldSpec {
        name: "weapons[0]",
        bits: 32,
    },
    NetFieldSpec {
        name: "weapons[1]",
        bits: 32,
    },
    NetFieldSpec {
        name: "weapon",
        bits: 7,
    },
    NetFieldSpec {
        name: "weaponstate",
        bits: 4,
    },
    NetFieldSpec {
        name: "weapAnim",
        bits: 10,
    },
    NetFieldSpec {
        name: "viewangles[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "viewangles[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "viewangles[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "viewheight",
        bits: -8,
    },
    NetFieldSpec {
        name: "damageEvent",
        bits: 8,
    },
    NetFieldSpec {
        name: "damageYaw",
        bits: 8,
    },
    NetFieldSpec {
        name: "damagePitch",
        bits: 8,
    },
    NetFieldSpec {
        name: "damageCount",
        bits: 8,
    },
    NetFieldSpec {
        name: "mins[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "mins[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "mins[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "maxs[0]",
        bits: 0,
    },
    NetFieldSpec {
        name: "maxs[1]",
        bits: 0,
    },
    NetFieldSpec {
        name: "maxs[2]",
        bits: 0,
    },
    NetFieldSpec {
        name: "crouchMaxZ",
        bits: 0,
    },
    NetFieldSpec {
        name: "crouchViewHeight",
        bits: 0,
    },
    NetFieldSpec {
        name: "standViewHeight",
        bits: 0,
    },
    NetFieldSpec {
        name: "deadViewHeight",
        bits: 0,
    },
    NetFieldSpec {
        name: "runSpeedScale",
        bits: 0,
    },
    NetFieldSpec {
        name: "sprintSpeedScale",
        bits: 0,
    },
    NetFieldSpec {
        name: "crouchSpeedScale",
        bits: 0,
    },
    NetFieldSpec {
        name: "friction",
        bits: 0,
    },
    NetFieldSpec {
        name: "viewlocked",
        bits: 8,
    },
    NetFieldSpec {
        name: "viewlocked_entNum",
        bits: 16,
    },
    NetFieldSpec {
        name: "nextWeapon",
        bits: 8,
    },
    NetFieldSpec {
        name: "teamNum",
        bits: 8,
    },
    NetFieldSpec {
        name: "onFireStart",
        bits: 32,
    },
    NetFieldSpec {
        name: "curWeapHeat",
        bits: 8,
    },
    NetFieldSpec {
        name: "aimSpreadScale",
        bits: 8,
    },
    NetFieldSpec {
        name: "serverCursorHint",
        bits: 8,
    },
    NetFieldSpec {
        name: "serverCursorHintVal",
        bits: 8,
    },
    NetFieldSpec {
        name: "classWeaponTime",
        bits: 32,
    },
    NetFieldSpec {
        name: "identifyClient",
        bits: 8,
    },
    NetFieldSpec {
        name: "identifyClientHealth",
        bits: 8,
    },
    NetFieldSpec {
        name: "aiState",
        bits: 2,
    },
];

/// Server-to-client message opcode (`svc_ops_e`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum SvcOp {
    /// Invalid opcode (`0`).
    Bad = 0,
    /// No-op (`1`).
    Nop = 1,
    /// Full gamestate (`2`).
    Gamestate = 2,
    /// Configstring inside a gamestate (`3`).
    Configstring = 3,
    /// Entity baseline inside a gamestate (`4`).
    Baseline = 4,
    /// Reliable server command string (`5`).
    ServerCommand = 5,
    /// UDP download chunk or WWW redirect (`6`).
    Download = 6,
    /// Delta-compressed world snapshot (`7`).
    Snapshot = 7,
    /// End of server message (`8`).
    Eof = 8,
}

impl SvcOp {
    /// Decode a wire byte into [`SvcOp`].
    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Bad),
            1 => Some(Self::Nop),
            2 => Some(Self::Gamestate),
            3 => Some(Self::Configstring),
            4 => Some(Self::Baseline),
            5 => Some(Self::ServerCommand),
            6 => Some(Self::Download),
            7 => Some(Self::Snapshot),
            8 => Some(Self::Eof),
            _ => None,
        }
    }
}

/// Client-to-server message opcode (`clc_ops_e`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum ClcOp {
    /// Invalid opcode (`0`).
    Bad = 0,
    /// No-op (`1`).
    Nop = 1,
    /// Delta-compressed `usercmd_t` bundle (`2`).
    Move = 2,
    /// Uncompressed-snapshot request + `usercmd_t` bundle (`3`).
    MoveNoDelta = 3,
    /// Reliable client command string (`4`).
    ClientCommand = 4,
    /// End of client message (`5`).
    Eof = 5,
}

impl ClcOp {
    /// Decode a wire byte into [`ClcOp`].
    #[must_use]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Bad),
            1 => Some(Self::Nop),
            2 => Some(Self::Move),
            3 => Some(Self::MoveNoDelta),
            4 => Some(Self::ClientCommand),
            5 => Some(Self::Eof),
            _ => None,
        }
    }
}

/// Parametric motion trajectory type (`trType_t`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(i32)]
pub enum TrajectoryType {
    /// Stationary at `tr_base` (`0`).
    #[default]
    Stationary = 0,
    /// Non-parametric snapshot interpolation (`1`).
    Interpolate = 1,
    /// Constant velocity (`2`).
    Linear = 2,
    /// Linear motion stopping after `tr_duration` (`3`).
    LinearStop = 3,
    /// Reverse linear stop (`4`).
    LinearStopBack = 4,
    /// Sinusoidal oscillation (`5`).
    Sine = 5,
    /// Ballistic gravity (`6`).
    Gravity = 6,
    /// Low gravity (`7`).
    GravityLow = 7,
    /// Floating drift (`8`).
    GravityFloat = 8,
    /// Paused gravity (`9`).
    GravityPaused = 9,
    /// Accelerating motion (`10`).
    Accelerate = 10,
    /// Decelerating motion (`11`).
    Decelerate = 11,
    /// Spline path (`12`).
    Spline = 12,
    /// Linear path (`13`).
    LinearPath = 13,
}

impl TrajectoryType {
    /// Convert a wire integer into [`TrajectoryType`], falling back to `Stationary` for unknown values.
    #[must_use]
    pub const fn from_i32(v: i32) -> Self {
        match v {
            0 => Self::Stationary,
            1 => Self::Interpolate,
            2 => Self::Linear,
            3 => Self::LinearStop,
            4 => Self::LinearStopBack,
            5 => Self::Sine,
            6 => Self::Gravity,
            7 => Self::GravityLow,
            8 => Self::GravityFloat,
            9 => Self::GravityPaused,
            10 => Self::Accelerate,
            11 => Self::Decelerate,
            12 => Self::Spline,
            13 => Self::LinearPath,
            _ => Self::Stationary,
        }
    }

    /// Convert to wire integer representation.
    #[must_use]
    pub const fn as_i32(self) -> i32 {
        self as i32
    }
}

/// Parametric position or angle trajectory (`trajectory_t`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Trajectory {
    /// Motion model.
    pub tr_type: TrajectoryType,
    /// Raw trajectory type integer (preserves any custom mod enum values).
    pub tr_type_raw: i32,
    /// Start timestamp in server milliseconds.
    pub tr_time: i32,
    /// Duration in milliseconds (`0` = indefinite).
    pub tr_duration: i32,
    /// Base position/angle in id Tech 3 Z-up space.
    pub tr_base: Vec3,
    /// Velocity / delta vector.
    pub tr_delta: Vec3,
}

/// Networked entity state (`entityState_t`) matching Wolfenstein: ET 2.60b / ET:Legacy wire layout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct EntityState {
    /// Entity slot index (`0..MAX_GENTITIES`; `MAX_GENTITIES - 1` signals removal).
    pub number: i32,
    /// Entity type (`entityType_t`).
    pub e_type: i32,
    /// Entity flags (`EF_*`).
    pub e_flags: i32,
    /// Position trajectory.
    pub pos: Trajectory,
    /// Angle trajectory.
    pub apos: Trajectory,
    /// Misc timestamp 1.
    pub time: i32,
    /// Misc timestamp 2.
    pub time2: i32,
    /// Secondary origin vector.
    pub origin: Vec3,
    /// Tertiary origin vector.
    pub origin2: Vec3,
    /// Secondary angles vector.
    pub angles: Vec3,
    /// Tertiary angles vector.
    pub angles2: Vec3,
    /// Related entity index 1.
    pub other_entity_num: i32,
    /// Related entity index 2.
    pub other_entity_num2: i32,
    /// Supporting ground entity index.
    pub ground_entity_num: i32,
    /// Looping sound configstring index.
    pub loop_sound: i32,
    /// Constant light RGBA packed integer.
    pub constant_light: i32,
    /// Dynamic light intensity / corona color.
    pub dl_intensity: i32,
    /// Primary model index (or inline bmodel `*N` when `solid == 0xffffff`).
    pub modelindex: i32,
    /// Secondary model index.
    pub modelindex2: i32,
    /// Animation / model frame.
    pub frame: i32,
    /// Associated client number (`0..63`).
    pub client_num: i32,
    /// Packed bounding box or `SOLID_BMODEL` (`0xffffff`).
    pub solid: i32,
    /// Single-shot entity event.
    pub event: i32,
    /// Single-shot event parameter.
    pub event_parm: i32,
    /// Event ring sequence counter.
    pub event_sequence: i32,
    /// Ring-buffered event IDs.
    pub events: [i32; MAX_PS_EVENTS],
    /// Ring-buffered event parameters.
    pub event_parms: [i32; MAX_PS_EVENTS],
    /// Powerup bitmask.
    pub powerups: i32,
    /// Active weapon ID.
    pub weapon: i32,
    /// Legs animation index + toggle bit.
    pub legs_anim: i32,
    /// Torso animation index + toggle bit.
    pub torso_anim: i32,
    /// Fog / smoke density parameter.
    pub density: i32,
    /// Damage flags bitmask.
    pub dmg_flags: i32,
    /// Flamethrower burn start timestamp.
    pub on_fire_start: i32,
    /// Flamethrower burn end timestamp.
    pub on_fire_end: i32,
    /// Next queued weapon ID.
    pub next_weapon: i32,
    /// Team / class number.
    pub team_num: i32,
    /// Effect timestamp 1.
    pub effect1_time: i32,
    /// Effect timestamp 2.
    pub effect2_time: i32,
    /// Effect timestamp 3.
    pub effect3_time: i32,
    /// Animation movement stance type (stand/crouch/prone).
    pub anim_movetype: i32,
    /// AI state enum.
    pub ai_state: i32,
}

impl EntityState {
    fn get_field_raw(&self, index: usize) -> u32 {
        match index {
            0 => self.e_type as u32,
            1 => self.e_flags as u32,
            2 => self.pos.tr_type_raw as u32,
            3 => self.pos.tr_time as u32,
            4 => self.pos.tr_duration as u32,
            5 => self.pos.tr_base.x.to_bits(),
            6 => self.pos.tr_base.y.to_bits(),
            7 => self.pos.tr_base.z.to_bits(),
            8 => self.pos.tr_delta.x.to_bits(),
            9 => self.pos.tr_delta.y.to_bits(),
            10 => self.pos.tr_delta.z.to_bits(),
            11 => self.apos.tr_type_raw as u32,
            12 => self.apos.tr_time as u32,
            13 => self.apos.tr_duration as u32,
            14 => self.apos.tr_base.x.to_bits(),
            15 => self.apos.tr_base.y.to_bits(),
            16 => self.apos.tr_base.z.to_bits(),
            17 => self.apos.tr_delta.x.to_bits(),
            18 => self.apos.tr_delta.y.to_bits(),
            19 => self.apos.tr_delta.z.to_bits(),
            20 => self.time as u32,
            21 => self.time2 as u32,
            22 => self.origin.x.to_bits(),
            23 => self.origin.y.to_bits(),
            24 => self.origin.z.to_bits(),
            25 => self.origin2.x.to_bits(),
            26 => self.origin2.y.to_bits(),
            27 => self.origin2.z.to_bits(),
            28 => self.angles.x.to_bits(),
            29 => self.angles.y.to_bits(),
            30 => self.angles.z.to_bits(),
            31 => self.angles2.x.to_bits(),
            32 => self.angles2.y.to_bits(),
            33 => self.angles2.z.to_bits(),
            34 => self.other_entity_num as u32,
            35 => self.other_entity_num2 as u32,
            36 => self.ground_entity_num as u32,
            37 => self.loop_sound as u32,
            38 => self.constant_light as u32,
            39 => self.dl_intensity as u32,
            40 => self.modelindex as u32,
            41 => self.modelindex2 as u32,
            42 => self.frame as u32,
            43 => self.client_num as u32,
            44 => self.solid as u32,
            45 => self.event as u32,
            46 => self.event_parm as u32,
            47 => self.event_sequence as u32,
            48 => self.events[0] as u32,
            49 => self.events[1] as u32,
            50 => self.events[2] as u32,
            51 => self.events[3] as u32,
            52 => self.event_parms[0] as u32,
            53 => self.event_parms[1] as u32,
            54 => self.event_parms[2] as u32,
            55 => self.event_parms[3] as u32,
            56 => self.powerups as u32,
            57 => self.weapon as u32,
            58 => self.legs_anim as u32,
            59 => self.torso_anim as u32,
            60 => self.density as u32,
            61 => self.dmg_flags as u32,
            62 => self.on_fire_start as u32,
            63 => self.on_fire_end as u32,
            64 => self.next_weapon as u32,
            65 => self.team_num as u32,
            66 => self.effect1_time as u32,
            67 => self.effect2_time as u32,
            68 => self.effect3_time as u32,
            69 => self.anim_movetype as u32,
            70 => self.ai_state as u32,
            _ => unreachable!("entityState field index out of bounds: {index}"),
        }
    }

    fn set_field_raw(&mut self, index: usize, raw: u32) {
        let i = raw as i32;
        let f = f32::from_bits(raw);
        match index {
            0 => self.e_type = i,
            1 => self.e_flags = i,
            2 => {
                self.pos.tr_type_raw = i;
                self.pos.tr_type = TrajectoryType::from_i32(i);
            }
            3 => self.pos.tr_time = i,
            4 => self.pos.tr_duration = i,
            5 => self.pos.tr_base.x = f,
            6 => self.pos.tr_base.y = f,
            7 => self.pos.tr_base.z = f,
            8 => self.pos.tr_delta.x = f,
            9 => self.pos.tr_delta.y = f,
            10 => self.pos.tr_delta.z = f,
            11 => {
                self.apos.tr_type_raw = i;
                self.apos.tr_type = TrajectoryType::from_i32(i);
            }
            12 => self.apos.tr_time = i,
            13 => self.apos.tr_duration = i,
            14 => self.apos.tr_base.x = f,
            15 => self.apos.tr_base.y = f,
            16 => self.apos.tr_base.z = f,
            17 => self.apos.tr_delta.x = f,
            18 => self.apos.tr_delta.y = f,
            19 => self.apos.tr_delta.z = f,
            20 => self.time = i,
            21 => self.time2 = i,
            22 => self.origin.x = f,
            23 => self.origin.y = f,
            24 => self.origin.z = f,
            25 => self.origin2.x = f,
            26 => self.origin2.y = f,
            27 => self.origin2.z = f,
            28 => self.angles.x = f,
            29 => self.angles.y = f,
            30 => self.angles.z = f,
            31 => self.angles2.x = f,
            32 => self.angles2.y = f,
            33 => self.angles2.z = f,
            34 => self.other_entity_num = i,
            35 => self.other_entity_num2 = i,
            36 => self.ground_entity_num = i,
            37 => self.loop_sound = i,
            38 => self.constant_light = i,
            39 => self.dl_intensity = i,
            40 => self.modelindex = i,
            41 => self.modelindex2 = i,
            42 => self.frame = i,
            43 => self.client_num = i,
            44 => self.solid = i,
            45 => self.event = i,
            46 => self.event_parm = i,
            47 => self.event_sequence = i,
            48 => self.events[0] = i,
            49 => self.events[1] = i,
            50 => self.events[2] = i,
            51 => self.events[3] = i,
            52 => self.event_parms[0] = i,
            53 => self.event_parms[1] = i,
            54 => self.event_parms[2] = i,
            55 => self.event_parms[3] = i,
            56 => self.powerups = i,
            57 => self.weapon = i,
            58 => self.legs_anim = i,
            59 => self.torso_anim = i,
            60 => self.density = i,
            61 => self.dmg_flags = i,
            62 => self.on_fire_start = i,
            63 => self.on_fire_end = i,
            64 => self.next_weapon = i,
            65 => self.team_num = i,
            66 => self.effect1_time = i,
            67 => self.effect2_time = i,
            68 => self.effect3_time = i,
            69 => self.anim_movetype = i,
            70 => self.ai_state = i,
            _ => unreachable!("entityState field index out of bounds: {index}"),
        }
    }
}

mod serde_i16_64 {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S>(arr: &[i16; 64], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        arr.as_slice().serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<[i16; 64], D::Error>
    where
        D: Deserializer<'de>,
    {
        let vec = Vec::<i16>::deserialize(deserializer)?;
        vec.try_into()
            .map_err(|v: Vec<i16>| serde::de::Error::invalid_length(v.len(), &"64 elements"))
    }
}

/// Networked local player state (`playerState_t`) matching Wolfenstein: ET 2.60b / ET:Legacy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlayerState {
    /// Timestamp of last server-executed `usercmd_t`.
    pub command_time: i32,
    /// Player movement mode (`PM_*`).
    pub pm_type: i32,
    /// View bobbing cycle (`0..255`).
    pub bob_cycle: i32,
    /// Movement flags (`PMF_*`).
    pub pm_flags: i32,
    /// Movement timer in milliseconds.
    pub pm_time: i32,
    /// Player world origin (id Tech 3 Z-up).
    pub origin: Vec3,
    /// Player velocity (units/sec, Z-up).
    pub velocity: Vec3,
    /// Weapon cooldown timer (ms).
    pub weapon_time: i32,
    /// Weapon delay timer (ms).
    pub weapon_delay: i32,
    /// Primed grenade fuse remaining (ms).
    pub grenade_time_left: i32,
    /// Gravity acceleration (default 800).
    pub gravity: i32,
    /// Current lean amount (`leanf`).
    pub leanf: f32,
    /// Base movement speed.
    pub speed: i32,
    /// Angle delta offset added to `usercmd_t.angles` (16-bit shorts).
    pub delta_angles: [i32; 3],
    /// Ground entity index (`ENTITYNUM_NONE` in air).
    pub ground_entity_num: i32,
    /// Legs animation timer.
    pub legs_timer: i32,
    /// Torso animation timer.
    pub torso_timer: i32,
    /// Legs animation ID.
    pub legs_anim: i32,
    /// Torso animation ID.
    pub torso_anim: i32,
    /// Movement direction (`0..7`).
    pub movement_dir: i32,
    /// Entity flags (`EF_*`).
    pub e_flags: i32,
    /// Event ring sequence counter.
    pub event_sequence: i32,
    /// Event ring IDs.
    pub events: [i32; MAX_PS_EVENTS],
    /// Event ring parameters.
    pub event_parms: [i32; MAX_PS_EVENTS],
    /// Local client slot (`0..63`).
    pub client_num: i32,
    /// 64-bit bitmask of owned weapons (`weapons[0..2]`).
    pub weapons: [i32; 2],
    /// Active weapon ID (`0..127`).
    pub weapon: i32,
    /// Weapon FSM state (`WEAPON_*`).
    pub weaponstate: i32,
    /// Viewmodel weapon animation ID.
    pub weap_anim: i32,
    /// View angles `[pitch, yaw, roll]` in degrees.
    pub viewangles: Vec3,
    /// Eye height above origin.
    pub viewheight: i32,
    /// Damage feedback event counter.
    pub damage_event: i32,
    /// Damage direction yaw.
    pub damage_yaw: i32,
    /// Damage direction pitch.
    pub damage_pitch: i32,
    /// Damage amount.
    pub damage_count: i32,
    /// Player collision hull mins.
    pub mins: Vec3,
    /// Player collision hull maxs.
    pub maxs: Vec3,
    /// Crouch hull max Z.
    pub crouch_max_z: f32,
    /// Crouch eye height.
    pub crouch_view_height: f32,
    /// Standing eye height.
    pub stand_view_height: f32,
    /// Dead eye height.
    pub dead_view_height: f32,
    /// Run speed multiplier.
    pub run_speed_scale: f32,
    /// Sprint speed multiplier.
    pub sprint_speed_scale: f32,
    /// Crouch speed multiplier.
    pub crouch_speed_scale: f32,
    /// Surface friction multiplier.
    pub friction: f32,
    /// View-lock state (e.g. mounted MG42).
    pub viewlocked: i32,
    /// View-locked entity index.
    pub viewlocked_ent_num: i32,
    /// Next queued weapon.
    pub next_weapon: i32,
    /// Player class / team number.
    pub team_num: i32,
    /// Burn effect start time.
    pub on_fire_start: i32,
    /// Current weapon heat (`0..255`).
    pub cur_weap_heat: i32,
    /// Current aim spread scale (`0..255`).
    pub aim_spread_scale: i32,
    /// Server-dictated cursor hint icon ID.
    pub server_cursor_hint: i32,
    /// Server-dictated cursor hint progress value (`0..255`).
    pub server_cursor_hint_val: i32,
    /// Class weapon charge timestamp (`classWeaponTime`).
    pub class_weapon_time: i32,
    /// Crosshair-identified client slot.
    pub identify_client: i32,
    /// Crosshair-identified client health.
    pub identify_client_health: i32,
    /// AI state enum.
    pub ai_state: i32,

    /// Player stats array (`STAT_HEALTH`, `STAT_PLAYER_CLASS`, etc.).
    pub stats: [i16; MAX_STATS],
    /// Persistent stats across respawns (`PERS_SCORE`, `PERS_TEAM`, etc.).
    pub persistant: [i16; MAX_PERSISTANT],
    /// Holdable items array (`MAX_HOLDABLE = 16`).
    pub holdable: [i16; MAX_HOLDABLE],
    /// Powerup expiry timestamps (`MAX_POWERUPS = 16`).
    pub powerups: [i32; MAX_POWERUPS],
    /// Reserve ammo counts for all 64 weapons (`MAX_WEAPONS = 64`).
    #[serde(with = "serde_i16_64")]
    pub ammo: [i16; MAX_WEAPONS],
    /// Loaded magazine/clip counts for all 64 weapons (`MAX_WEAPONS = 64`).
    #[serde(with = "serde_i16_64")]
    pub ammoclip: [i16; MAX_WEAPONS],
}

impl Default for PlayerState {
    fn default() -> Self {
        Self {
            command_time: 0,
            pm_type: 0,
            bob_cycle: 0,
            pm_flags: 0,
            pm_time: 0,
            origin: Vec3::ZERO,
            velocity: Vec3::ZERO,
            weapon_time: 0,
            weapon_delay: 0,
            grenade_time_left: 0,
            gravity: 0,
            leanf: 0.0,
            speed: 0,
            delta_angles: [0; 3],
            ground_entity_num: 0,
            legs_timer: 0,
            torso_timer: 0,
            legs_anim: 0,
            torso_anim: 0,
            movement_dir: 0,
            e_flags: 0,
            event_sequence: 0,
            events: [0; MAX_PS_EVENTS],
            event_parms: [0; MAX_PS_EVENTS],
            client_num: 0,
            weapons: [0; 2],
            weapon: 0,
            weaponstate: 0,
            weap_anim: 0,
            viewangles: Vec3::ZERO,
            viewheight: 0,
            damage_event: 0,
            damage_yaw: 0,
            damage_pitch: 0,
            damage_count: 0,
            mins: Vec3::ZERO,
            maxs: Vec3::ZERO,
            crouch_max_z: 0.0,
            crouch_view_height: 0.0,
            stand_view_height: 0.0,
            dead_view_height: 0.0,
            run_speed_scale: 0.0,
            sprint_speed_scale: 0.0,
            crouch_speed_scale: 0.0,
            friction: 0.0,
            viewlocked: 0,
            viewlocked_ent_num: 0,
            next_weapon: 0,
            team_num: 0,
            on_fire_start: 0,
            cur_weap_heat: 0,
            aim_spread_scale: 0,
            server_cursor_hint: 0,
            server_cursor_hint_val: 0,
            class_weapon_time: 0,
            identify_client: 0,
            identify_client_health: 0,
            ai_state: 0,
            stats: [0; MAX_STATS],
            persistant: [0; MAX_PERSISTANT],
            holdable: [0; MAX_HOLDABLE],
            powerups: [0; MAX_POWERUPS],
            ammo: [0; MAX_WEAPONS],
            ammoclip: [0; MAX_WEAPONS],
        }
    }
}

impl PlayerState {
    fn get_field_raw(&self, index: usize) -> u32 {
        match index {
            0 => self.command_time as u32,
            1 => self.pm_type as u32,
            2 => self.bob_cycle as u32,
            3 => self.pm_flags as u32,
            4 => self.pm_time as u32,
            5 => self.origin.x.to_bits(),
            6 => self.origin.y.to_bits(),
            7 => self.origin.z.to_bits(),
            8 => self.velocity.x.to_bits(),
            9 => self.velocity.y.to_bits(),
            10 => self.velocity.z.to_bits(),
            11 => self.weapon_time as u32,
            12 => self.weapon_delay as u32,
            13 => self.grenade_time_left as u32,
            14 => self.gravity as u32,
            15 => self.leanf.to_bits(),
            16 => self.speed as u32,
            17 => self.delta_angles[0] as u32,
            18 => self.delta_angles[1] as u32,
            19 => self.delta_angles[2] as u32,
            20 => self.ground_entity_num as u32,
            21 => self.legs_timer as u32,
            22 => self.torso_timer as u32,
            23 => self.legs_anim as u32,
            24 => self.torso_anim as u32,
            25 => self.movement_dir as u32,
            26 => self.e_flags as u32,
            27 => self.event_sequence as u32,
            28 => self.events[0] as u32,
            29 => self.events[1] as u32,
            30 => self.events[2] as u32,
            31 => self.events[3] as u32,
            32 => self.event_parms[0] as u32,
            33 => self.event_parms[1] as u32,
            34 => self.event_parms[2] as u32,
            35 => self.event_parms[3] as u32,
            36 => self.client_num as u32,
            37 => self.weapons[0] as u32,
            38 => self.weapons[1] as u32,
            39 => self.weapon as u32,
            40 => self.weaponstate as u32,
            41 => self.weap_anim as u32,
            42 => self.viewangles.x.to_bits(),
            43 => self.viewangles.y.to_bits(),
            44 => self.viewangles.z.to_bits(),
            45 => self.viewheight as u32,
            46 => self.damage_event as u32,
            47 => self.damage_yaw as u32,
            48 => self.damage_pitch as u32,
            49 => self.damage_count as u32,
            50 => self.mins.x.to_bits(),
            51 => self.mins.y.to_bits(),
            52 => self.mins.z.to_bits(),
            53 => self.maxs.x.to_bits(),
            54 => self.maxs.y.to_bits(),
            55 => self.maxs.z.to_bits(),
            56 => self.crouch_max_z.to_bits(),
            57 => self.crouch_view_height.to_bits(),
            58 => self.stand_view_height.to_bits(),
            59 => self.dead_view_height.to_bits(),
            60 => self.run_speed_scale.to_bits(),
            61 => self.sprint_speed_scale.to_bits(),
            62 => self.crouch_speed_scale.to_bits(),
            63 => self.friction.to_bits(),
            64 => self.viewlocked as u32,
            65 => self.viewlocked_ent_num as u32,
            66 => self.next_weapon as u32,
            67 => self.team_num as u32,
            68 => self.on_fire_start as u32,
            69 => self.cur_weap_heat as u32,
            70 => self.aim_spread_scale as u32,
            71 => self.server_cursor_hint as u32,
            72 => self.server_cursor_hint_val as u32,
            73 => self.class_weapon_time as u32,
            74 => self.identify_client as u32,
            75 => self.identify_client_health as u32,
            76 => self.ai_state as u32,
            _ => unreachable!("playerState field index out of bounds: {index}"),
        }
    }

    fn set_field_raw(&mut self, index: usize, raw: u32) {
        let i = raw as i32;
        let f = f32::from_bits(raw);
        match index {
            0 => self.command_time = i,
            1 => self.pm_type = i,
            2 => self.bob_cycle = i,
            3 => self.pm_flags = i,
            4 => self.pm_time = i,
            5 => self.origin.x = f,
            6 => self.origin.y = f,
            7 => self.origin.z = f,
            8 => self.velocity.x = f,
            9 => self.velocity.y = f,
            10 => self.velocity.z = f,
            11 => self.weapon_time = i,
            12 => self.weapon_delay = i,
            13 => self.grenade_time_left = i,
            14 => self.gravity = i,
            15 => self.leanf = f,
            16 => self.speed = i,
            17 => self.delta_angles[0] = i,
            18 => self.delta_angles[1] = i,
            19 => self.delta_angles[2] = i,
            20 => self.ground_entity_num = i,
            21 => self.legs_timer = i,
            22 => self.torso_timer = i,
            23 => self.legs_anim = i,
            24 => self.torso_anim = i,
            25 => self.movement_dir = i,
            26 => self.e_flags = i,
            27 => self.event_sequence = i,
            28 => self.events[0] = i,
            29 => self.events[1] = i,
            30 => self.events[2] = i,
            31 => self.events[3] = i,
            32 => self.event_parms[0] = i,
            33 => self.event_parms[1] = i,
            34 => self.event_parms[2] = i,
            35 => self.event_parms[3] = i,
            36 => self.client_num = i,
            37 => self.weapons[0] = i,
            38 => self.weapons[1] = i,
            39 => self.weapon = i,
            40 => self.weaponstate = i,
            41 => self.weap_anim = i,
            42 => self.viewangles.x = f,
            43 => self.viewangles.y = f,
            44 => self.viewangles.z = f,
            45 => self.viewheight = i,
            46 => self.damage_event = i,
            47 => self.damage_yaw = i,
            48 => self.damage_pitch = i,
            49 => self.damage_count = i,
            50 => self.mins.x = f,
            51 => self.mins.y = f,
            52 => self.mins.z = f,
            53 => self.maxs.x = f,
            54 => self.maxs.y = f,
            55 => self.maxs.z = f,
            56 => self.crouch_max_z = f,
            57 => self.crouch_view_height = f,
            58 => self.stand_view_height = f,
            59 => self.dead_view_height = f,
            60 => self.run_speed_scale = f,
            61 => self.sprint_speed_scale = f,
            62 => self.crouch_speed_scale = f,
            63 => self.friction = f,
            64 => self.viewlocked = i,
            65 => self.viewlocked_ent_num = i,
            66 => self.next_weapon = i,
            67 => self.team_num = i,
            68 => self.on_fire_start = i,
            69 => self.cur_weap_heat = i,
            70 => self.aim_spread_scale = i,
            71 => self.server_cursor_hint = i,
            72 => self.server_cursor_hint_val = i,
            73 => self.class_weapon_time = i,
            74 => self.identify_client = i,
            75 => self.identify_client_health = i,
            76 => self.ai_state = i,
            _ => unreachable!("playerState field index out of bounds: {index}"),
        }
    }
}

/// Client input command sent each frame in `clc_move` (`usercmd_t`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserCmd {
    /// Client-predicted server timestamp in milliseconds.
    pub server_time: i32,
    /// Primary button bitflags ([`buttons::BUTTON_ATTACK`], etc.).
    pub buttons: u8,
    /// Wolfenstein button bitflags ([`buttons::WBUTTON_RELOAD`], etc.).
    pub wbuttons: u8,
    /// Requested weapon ID.
    pub weapon: u8,
    /// Extra cgame flags.
    pub flags: u8,
    /// Quantized 16-bit view angles `[pitch, yaw, roll]` (`angle2short`).
    pub angles: [i32; 3],
    /// Forward/backward movement (`-127..=127`).
    pub forward_move: i8,
    /// Right/left strafe movement (`-127..=127`).
    pub right_move: i8,
    /// Jump/crouch vertical movement (`-127..=127`).
    pub up_move: i8,
    /// Double-tap direction (`0..=7`, 3 wire bits).
    pub double_tap: u8,
    /// Crosshair-identified client slot.
    pub ident_client: u8,
}

impl UserCmd {
    /// Set quantized 16-bit view angles from degrees (`[pitch, yaw, roll]`), masked to `0..=65535`
    /// matching id Tech 3 `ANGLE2SHORT`.
    pub fn set_view_angles(&mut self, pitch: f32, yaw: f32, roll: f32) {
        self.angles[0] = i32::from(crate::msg::angle2short(pitch) as u16);
        self.angles[1] = i32::from(crate::msg::angle2short(yaw) as u16);
        self.angles[2] = i32::from(crate::msg::angle2short(roll) as u16);
    }
}

/// Write a keyed delta `usercmd_t` (`MSG_WriteDeltaUsercmdKey`).
pub fn write_delta_usercmd_key(
    writer: &mut MsgWriter,
    mut key: i32,
    from: &UserCmd,
    to: &UserCmd,
) -> Result<(), NetError> {
    let time_delta = to.server_time.wrapping_sub(from.server_time);
    if (0..256).contains(&time_delta) {
        writer.write_bits(1, 1)?;
        writer.write_bits(time_delta, 8)?;
    } else {
        writer.write_bits(0, 1)?;
        writer.write_bits(to.server_time, 32)?;
    }

    if from.angles == to.angles
        && from.forward_move == to.forward_move
        && from.right_move == to.right_move
        && from.up_move == to.up_move
        && from.buttons == to.buttons
        && from.wbuttons == to.wbuttons
        && from.weapon == to.weapon
        && from.flags == to.flags
        && from.double_tap == to.double_tap
        && from.ident_client == to.ident_client
    {
        writer.write_bits(0, 1)?;
        return Ok(());
    }

    key ^= to.server_time;
    writer.write_bits(1, 1)?;
    writer.write_delta_key(key, from.angles[0], to.angles[0], 16)?;
    writer.write_delta_key(key, from.angles[1], to.angles[1], 16)?;
    writer.write_delta_key(key, from.angles[2], to.angles[2], 16)?;
    writer.write_delta_key(
        key,
        i32::from(from.forward_move),
        i32::from(to.forward_move),
        8,
    )?;
    writer.write_delta_key(key, i32::from(from.right_move), i32::from(to.right_move), 8)?;
    writer.write_delta_key(key, i32::from(from.up_move), i32::from(to.up_move), 8)?;
    writer.write_delta_key(key, i32::from(from.buttons), i32::from(to.buttons), 8)?;
    writer.write_delta_key(key, i32::from(from.wbuttons), i32::from(to.wbuttons), 8)?;
    writer.write_delta_key(key, i32::from(from.weapon), i32::from(to.weapon), 8)?;
    writer.write_delta_key(key, i32::from(from.flags), i32::from(to.flags), 8)?;
    writer.write_delta_key(key, i32::from(from.double_tap), i32::from(to.double_tap), 3)?;
    writer.write_delta_key(
        key,
        i32::from(from.ident_client),
        i32::from(to.ident_client),
        8,
    )?;
    Ok(())
}

/// Read a keyed delta `usercmd_t` (`MSG_ReadDeltaUsercmdKey`).
pub fn read_delta_usercmd_key(
    reader: &mut MsgReader<'_>,
    mut key: i32,
    from: &UserCmd,
) -> Result<UserCmd, NetError> {
    let mut to = *from;
    if reader.read_bits(1)? != 0 {
        to.server_time = from.server_time.wrapping_add(reader.read_bits(8)?);
    } else {
        to.server_time = reader.read_bits(32)?;
    }

    if reader.read_bits(1)? != 0 {
        key ^= to.server_time;
        to.angles[0] = reader.read_delta_key(key, from.angles[0], 16)?;
        to.angles[1] = reader.read_delta_key(key, from.angles[1], 16)?;
        to.angles[2] = reader.read_delta_key(key, from.angles[2], 16)?;

        let mut fwd = reader.read_delta_key(key, i32::from(from.forward_move), 8)? as i8;
        if fwd == -128 {
            fwd = -127;
        }
        to.forward_move = fwd;

        let mut right = reader.read_delta_key(key, i32::from(from.right_move), 8)? as i8;
        if right == -128 {
            right = -127;
        }
        to.right_move = right;

        let mut up = reader.read_delta_key(key, i32::from(from.up_move), 8)? as i8;
        if up == -128 {
            up = -127;
        }
        to.up_move = up;

        to.buttons = reader.read_delta_key(key, i32::from(from.buttons), 8)? as u8;
        to.wbuttons = reader.read_delta_key(key, i32::from(from.wbuttons), 8)? as u8;
        to.weapon = reader.read_delta_key(key, i32::from(from.weapon), 8)? as u8;
        to.flags = reader.read_delta_key(key, i32::from(from.flags), 8)? as u8;
        to.double_tap = (reader.read_delta_key(key, i32::from(from.double_tap), 3)? as u8) & 0x7;
        to.ident_client = reader.read_delta_key(key, i32::from(from.ident_client), 8)? as u8;
    }

    Ok(to)
}

/// Write a delta-compressed `entityState_t` (`MSG_WriteDeltaEntity`).
///
/// Passing `to = None` emits a remove record for `from.number`.
pub fn write_delta_entity(
    writer: &mut MsgWriter,
    from: &EntityState,
    to: Option<&EntityState>,
    force: bool,
    profile: ProtocolProfile,
) -> Result<(), NetError> {
    let fields = profile.entity_state_fields();
    let Some(to) = to else {
        writer.write_bits(from.number, GENTITYNUM_BITS)?;
        writer.write_bits(1, 1)?; // remove
        return Ok(());
    };

    if to.number < 0 || to.number >= MAX_GENTITIES as i32 {
        return Err(NetError::Protocol(format!(
            "write_delta_entity: bad entity number {}",
            to.number
        )));
    }

    let mut lc = 0usize;
    for i in (0..fields.len()).rev() {
        if from.get_field_raw(i) != to.get_field_raw(i) {
            lc = i + 1;
            break;
        }
    }

    if lc == 0 {
        if !force {
            return Ok(());
        }
        writer.write_bits(to.number, GENTITYNUM_BITS)?;
        writer.write_bits(0, 1)?; // not removed
        writer.write_bits(0, 1)?; // no delta
        return Ok(());
    }

    writer.write_bits(to.number, GENTITYNUM_BITS)?;
    writer.write_bits(0, 1)?; // not removed
    writer.write_bits(1, 1)?; // has delta
    writer.write_byte(lc as u8)?;

    for (i, field) in fields[..lc].iter().enumerate() {
        let from_raw = from.get_field_raw(i);
        let to_raw = to.get_field_raw(i);
        if from_raw == to_raw {
            writer.write_bits(0, 1)?;
            continue;
        }
        writer.write_bits(1, 1)?;
        if field.bits == 0 {
            let full = f32::from_bits(to_raw);
            if full == 0.0 {
                writer.write_bits(0, 1)?;
            } else {
                writer.write_bits(1, 1)?;
                if let Some(biased) = quantize_small_float(full) {
                    writer.write_bits(0, 1)?;
                    writer.write_bits(biased, FLOAT_INT_BITS)?;
                } else {
                    writer.write_bits(1, 1)?;
                    writer.write_bits(to_raw as i32, 32)?;
                }
            }
        } else if to_raw == 0 {
            writer.write_bits(0, 1)?;
        } else {
            writer.write_bits(1, 1)?;
            writer.write_bits(to_raw as i32, field.bits)?;
        }
    }

    Ok(())
}

/// Read a delta-compressed `entityState_t` (`MSG_ReadDeltaEntity`) after `number` has already been
/// read from `reader`.
///
/// Returns `Ok(None)` without initializing an `EntityState` when the wire remove bit is set.
pub(crate) fn read_delta_entity_opt(
    reader: &mut MsgReader<'_>,
    from: &EntityState,
    number: i32,
    profile: ProtocolProfile,
) -> Result<Option<EntityState>, NetError> {
    if number < 0 || number >= MAX_GENTITIES as i32 {
        return Err(NetError::Protocol(format!(
            "read_delta_entity: bad entity number {number}"
        )));
    }

    // Check remove bit.
    if reader.read_bits(1)? == 1 {
        return Ok(None);
    }

    // Check delta bit.
    if reader.read_bits(1)? == 0 {
        let mut unchanged = *from;
        unchanged.number = number;
        return Ok(Some(unchanged));
    }

    let fields = profile.entity_state_fields();
    let lc = usize::from(reader.read_byte()?);
    if lc > fields.len() {
        return Err(NetError::Protocol(format!(
            "invalid entityState field count {lc} (max {})",
            fields.len()
        )));
    }

    let mut to = *from;
    to.number = number;

    for (i, field) in fields[..lc].iter().enumerate() {
        if reader.read_bits(1)? == 0 {
            continue;
        }
        if field.bits == 0 {
            if reader.read_bits(1)? == 0 {
                to.set_field_raw(i, 0.0f32.to_bits());
            } else if reader.read_bits(1)? == 0 {
                let trunc = reader.read_bits(FLOAT_INT_BITS)? - FLOAT_INT_BIAS;
                to.set_field_raw(i, (trunc as f32).to_bits());
            } else {
                let bits = reader.read_bits(32)? as u32;
                to.set_field_raw(i, bits);
            }
        } else if reader.read_bits(1)? == 0 {
            to.set_field_raw(i, 0);
        } else {
            let val = reader.read_bits(field.bits)? as u32;
            to.set_field_raw(i, val);
        }
    }

    Ok(Some(to))
}

/// Read a delta-compressed `entityState_t` (`MSG_ReadDeltaEntity`) after `number` has already been
/// read from `reader`.
///
/// If the entity was delta-removed, returns an `EntityState` with `number == ENTITYNUM_NONE`.
pub fn read_delta_entity(
    reader: &mut MsgReader<'_>,
    from: &EntityState,
    number: i32,
    profile: ProtocolProfile,
) -> Result<EntityState, NetError> {
    Ok(
        read_delta_entity_opt(reader, from, number, profile)?.unwrap_or(EntityState {
            number: ENTITYNUM_NONE,
            ..EntityState::default()
        }),
    )
}

/// Write a delta-compressed `playerState_t` (`MSG_WriteDeltaPlayerstate`).
pub fn write_delta_playerstate(
    writer: &mut MsgWriter,
    from: Option<&PlayerState>,
    to: &PlayerState,
    profile: ProtocolProfile,
) -> Result<(), NetError> {
    let dummy = PlayerState::default();
    let from = from.unwrap_or(&dummy);
    let fields = profile.player_state_fields();

    let mut lc = 0usize;
    for i in (0..fields.len()).rev() {
        if from.get_field_raw(i) != to.get_field_raw(i) {
            lc = i + 1;
            break;
        }
    }

    writer.write_byte(lc as u8)?;

    for (i, field) in fields[..lc].iter().enumerate() {
        let from_raw = from.get_field_raw(i);
        let to_raw = to.get_field_raw(i);
        if from_raw == to_raw {
            writer.write_bits(0, 1)?;
            continue;
        }
        writer.write_bits(1, 1)?;
        if field.bits == 0 {
            let full = f32::from_bits(to_raw);
            if let Some(biased) = quantize_small_float(full) {
                writer.write_bits(0, 1)?;
                writer.write_bits(biased, FLOAT_INT_BITS)?;
            } else {
                writer.write_bits(1, 1)?;
                writer.write_bits(to_raw as i32, 32)?;
            }
        } else {
            writer.write_bits(to_raw as i32, field.bits)?;
        }
    }

    // Infrequent arrays: stats, persistant, holdable, powerups.
    let stats_bits = diff_mask_i16(&from.stats, &to.stats);
    let pers_bits = diff_mask_i16(&from.persistant, &to.persistant);
    let hold_bits = diff_mask_i16(&from.holdable, &to.holdable);
    let power_bits = diff_mask_i32(&from.powerups, &to.powerups);

    if stats_bits != 0 || pers_bits != 0 || hold_bits != 0 || power_bits != 0 {
        writer.write_bits(1, 1)?;
        write_delta_array_i16(writer, stats_bits, &to.stats)?;
        write_delta_array_i16(writer, pers_bits, &to.persistant)?;
        write_delta_array_i16(writer, hold_bits, &to.holdable)?;
        if power_bits != 0 {
            writer.write_bits(1, 1)?;
            writer.write_short(power_bits as i16)?;
            let mut bits = power_bits;
            while bits != 0 {
                let i = bits.trailing_zeros() as usize;
                writer.write_long(to.powerups[i])?;
                bits &= bits - 1;
            }
        } else {
            writer.write_bits(0, 1)?;
        }
    } else {
        writer.write_bits(0, 1)?;
    }

    // Reserve ammo: 4 groups of 16 shorts with one outer changed bit.
    let mut ammo_bits = [0u16; 4];
    for (g, mask) in ammo_bits.iter_mut().enumerate() {
        let base = g * 16;
        *mask = diff_mask_i16(&from.ammo[base..base + 16], &to.ammo[base..base + 16]);
    }
    if ammo_bits.iter().any(|&m| m != 0) {
        writer.write_bits(1, 1)?;
        for (g, &mask) in ammo_bits.iter().enumerate() {
            let base = g * 16;
            write_delta_array_i16(writer, mask, &to.ammo[base..base + 16])?;
        }
    } else {
        writer.write_bits(0, 1)?;
    }

    // Clip ammo: 4 groups of 16 shorts (no outer bit in Protocol 84).
    for g in 0..4 {
        let base = g * 16;
        let mask = diff_mask_i16(
            &from.ammoclip[base..base + 16],
            &to.ammoclip[base..base + 16],
        );
        write_delta_array_i16(writer, mask, &to.ammoclip[base..base + 16])?;
    }

    Ok(())
}

/// Read a delta-compressed `playerState_t` (`MSG_ReadDeltaPlayerstate`).
pub fn read_delta_playerstate(
    reader: &mut MsgReader<'_>,
    from: Option<&PlayerState>,
    profile: ProtocolProfile,
) -> Result<PlayerState, NetError> {
    let mut to = from.cloned().unwrap_or_default();
    let fields = profile.player_state_fields();

    let lc = usize::from(reader.read_byte()?);
    if lc > fields.len() {
        return Err(NetError::Protocol(format!(
            "invalid playerState field count {lc} (max {})",
            fields.len()
        )));
    }

    for (i, field) in fields[..lc].iter().enumerate() {
        if reader.read_bits(1)? == 0 {
            continue;
        }
        if field.bits == 0 {
            if reader.read_bits(1)? == 0 {
                let trunc = reader.read_bits(FLOAT_INT_BITS)? - FLOAT_INT_BIAS;
                to.set_field_raw(i, (trunc as f32).to_bits());
            } else {
                let bits = reader.read_bits(32)? as u32;
                to.set_field_raw(i, bits);
            }
        } else {
            let val = reader.read_bits(field.bits)? as u32;
            to.set_field_raw(i, val);
        }
    }

    // Infrequent arrays.
    if reader.read_bits(1)? != 0 {
        read_delta_array_i16(reader, &mut to.stats)?;
        read_delta_array_i16(reader, &mut to.persistant)?;
        read_delta_array_i16(reader, &mut to.holdable)?;
        if reader.read_bits(1)? != 0 {
            let mut bits = reader.read_short()? as u16;
            while bits != 0 {
                let i = bits.trailing_zeros() as usize;
                to.powerups[i] = reader.read_long()?;
                bits &= bits - 1;
            }
        }
    }

    // Reserve ammo (outer bit + 4 groups of 16 shorts).
    if reader.read_bits(1)? != 0 {
        for g in 0..4 {
            let base = g * 16;
            read_delta_array_i16(reader, &mut to.ammo[base..base + 16])?;
        }
    }

    // Clip ammo (4 groups of 16 shorts, no outer bit).
    for g in 0..4 {
        let base = g * 16;
        read_delta_array_i16(reader, &mut to.ammoclip[base..base + 16])?;
    }

    Ok(to)
}

fn quantize_small_float(full: f32) -> Option<i32> {
    if !full.is_finite() {
        return None;
    }
    let min_val = (-FLOAT_INT_BIAS) as f32;
    let max_val = FLOAT_INT_BIAS as f32;
    if full < min_val || full >= max_val {
        return None;
    }
    let trunc = full as i32;
    if (trunc as f32) == full {
        let biased = trunc + FLOAT_INT_BIAS;
        if (0..(1 << FLOAT_INT_BITS)).contains(&biased) {
            return Some(biased);
        }
    }
    None
}

fn diff_mask_i16(from: &[i16], to: &[i16]) -> u16 {
    let mut mask = 0u16;
    for (i, (&a, &b)) in from.iter().zip(to.iter()).enumerate() {
        if a != b {
            mask |= 1u16 << i;
        }
    }
    mask
}

fn diff_mask_i32(from: &[i32], to: &[i32]) -> u16 {
    let mut mask = 0u16;
    for (i, (&a, &b)) in from.iter().zip(to.iter()).enumerate() {
        if a != b {
            mask |= 1u16 << i;
        }
    }
    mask
}

fn write_delta_array_i16(
    writer: &mut MsgWriter,
    mask: u16,
    values: &[i16],
) -> Result<(), NetError> {
    if mask != 0 {
        writer.write_bits(1, 1)?;
        writer.write_short(mask as i16)?;
        let mut bits = mask;
        while bits != 0 {
            let i = bits.trailing_zeros() as usize;
            writer.write_short(values[i])?;
            bits &= bits - 1;
        }
    } else {
        writer.write_bits(0, 1)?;
    }
    Ok(())
}

fn read_delta_array_i16(reader: &mut MsgReader<'_>, values: &mut [i16]) -> Result<(), NetError> {
    if reader.read_bits(1)? != 0 {
        let mut bits = reader.read_short()? as u16;
        while bits != 0 {
            let i = bits.trailing_zeros() as usize;
            values[i] = reader.read_short()?;
            bits &= bits - 1;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::msg::angle2short;

    #[test]
    fn delta_usercmd_roundtrip() {
        let from = UserCmd {
            server_time: 1000,
            buttons: buttons::BUTTON_SPRINT,
            wbuttons: 0,
            weapon: 3,
            flags: 0,
            angles: [i32::from(angle2short(0.0)), i32::from(angle2short(90.0)), 0],
            forward_move: 127,
            right_move: 0,
            up_move: 0,
            double_tap: 0,
            ident_client: 0,
        };
        let to = UserCmd {
            server_time: 1016,
            buttons: buttons::BUTTON_ATTACK | buttons::BUTTON_SPRINT,
            wbuttons: buttons::WBUTTON_LEANLEFT,
            weapon: 8,
            flags: 2,
            angles: [
                i32::from(angle2short(-15.0) as u16),
                i32::from(angle2short(135.0) as u16),
                0,
            ],
            forward_move: 127,
            right_move: -64,
            up_move: 127,
            double_tap: 3,
            ident_client: 7,
        };
        let key = 0x5A5A_1234;
        let mut w = MsgWriter::new(256);
        write_delta_usercmd_key(&mut w, key, &from, &to).unwrap();
        let bytes = w.into_bytes();

        let mut r = MsgReader::new(&bytes);
        let decoded = read_delta_usercmd_key(&mut r, key, &from).unwrap();
        assert_eq!(decoded, to);
    }

    #[test]
    fn delta_entity_and_playerstate_roundtrip() {
        let profile = ProtocolProfile::EtLegacy;
        let base_ent = EntityState::default();
        let ent = EntityState {
            number: 42,
            e_type: 1,
            e_flags: 0x0012_3456,
            pos: Trajectory {
                tr_type: TrajectoryType::Linear,
                tr_type_raw: TrajectoryType::Linear.as_i32(),
                tr_time: 5000,
                tr_duration: 0,
                tr_base: Vec3::new(128.0, -256.5, 64.0),
                tr_delta: Vec3::new(10.0, 0.0, -5.25),
            },
            modelindex: 311,
            weapon: 12,
            ai_state: 2,
            ..EntityState::default()
        };

        let mut w = MsgWriter::new(1024);
        write_delta_entity(&mut w, &base_ent, Some(&ent), true, profile).unwrap();
        let bytes = w.into_bytes();

        let mut r = MsgReader::new(&bytes);
        let num = r.read_bits(GENTITYNUM_BITS).unwrap();
        assert_eq!(num, 42);
        let decoded_ent = read_delta_entity(&mut r, &base_ent, num, profile).unwrap();
        assert_eq!(decoded_ent, ent);

        let mut stats = [0i16; MAX_STATS];
        stats[0] = 100;
        let mut persistant = [0i16; MAX_PERSISTANT];
        persistant[1] = 2;
        let mut holdable = [0i16; MAX_HOLDABLE];
        holdable[3] = 1;
        let mut powerups = [0i32; MAX_POWERUPS];
        powerups[4] = 99999;
        let mut ammo = [0i16; MAX_WEAPONS];
        ammo[8] = 90;
        ammo[55] = 4;
        let mut ammoclip = [0i16; MAX_WEAPONS];
        ammoclip[8] = 30;
        ammoclip[63] = 1;

        let ps = PlayerState {
            command_time: 12345,
            pm_type: 0,
            pm_time: -250,
            origin: Vec3::new(512.0, -1024.25, 32.0),
            velocity: Vec3::new(220.0, -15.5, 0.0),
            viewangles: Vec3::new(-10.5, 180.0, 0.0),
            viewheight: -12,
            weapon: 8,
            stats,
            persistant,
            holdable,
            powerups,
            ammo,
            ammoclip,
            ..PlayerState::default()
        };

        let mut w2 = MsgWriter::new(1024);
        write_delta_playerstate(&mut w2, None, &ps, profile).unwrap();
        let ps_bytes = w2.into_bytes();

        let mut r2 = MsgReader::new(&ps_bytes);
        let decoded_ps = read_delta_playerstate(&mut r2, None, profile).unwrap();
        assert_eq!(decoded_ps, ps);
    }
}
