//! Protocol 84 & ET:Legacy wire definitions: `ProtocolProfile`, `EntityState`, `PlayerState`,
//! `UserCmd`, `SvcOp`, `ClcOp`, and exact delta-compression codecs (`qcommon/msg.c`).

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::error::NetError;
use crate::msg::{MsgReader, MsgWriter};

mod delta;
mod netfields;

pub(crate) use delta::read_delta_entity_opt;
pub use delta::{
    read_delta_entity, read_delta_playerstate, read_delta_usercmd_key, write_delta_entity,
    write_delta_playerstate, write_delta_usercmd_key,
};
pub use netfields::{ENTITY_STATE_FIELDS, NetFieldSpec, PLAYER_STATE_FIELDS};

/// Wolfenstein: Enemy Territory / ET:Legacy wire protocol version (`PROTOCOL_VERSION`).
pub const PROTOCOL_VERSION: u32 = 84;
/// Entity index bit width (`GENTITYNUM_BITS`).
pub const GENTITYNUM_BITS: i32 = 10;
/// Maximum number of networked entities (`MAX_GENTITIES = 1 << GENTITYNUM_BITS`).
pub const MAX_GENTITIES: usize = 1 << (GENTITYNUM_BITS as usize);
/// Sentinel entity number indicating entity removal / end of packet entities (`MAX_GENTITIES - 1`).
pub const ENTITYNUM_NONE: i32 = (MAX_GENTITIES as i32) - 1;
/// Entity index bit width for [`ProtocolProfile::EtGoldNative`] (`13` bits = `8192` entities).
pub const NATIVE_GENTITYNUM_BITS: i32 = 13;
/// Maximum number of networked entities for [`ProtocolProfile::EtGoldNative`] (`8192`).
pub const NATIVE_MAX_GENTITIES: usize = 1 << (NATIVE_GENTITYNUM_BITS as usize);
/// Sentinel entity number for [`ProtocolProfile::EtGoldNative`] (`8191`).
pub const NATIVE_ENTITYNUM_NONE: i32 = (NATIVE_MAX_GENTITIES as i32) - 1;
/// Maximum client slots in classic Protocol 84 (`Et260b` / `EtLegacy`).
pub const CLASSIC_MAX_CLIENTS: usize = 64;
/// Maximum client slots in [`ProtocolProfile::EtGoldNative`].
pub const NATIVE_MAX_CLIENTS: usize = 128;
/// Maximum byte length of a [`ClientBitset`] (`NATIVE_MAX_CLIENTS / 8 = 16`).
pub const MAX_CLIENT_BITSET_BYTES: usize = NATIVE_MAX_CLIENTS / 8;

const fn widen_entity_num_fields<const N: usize>(
    mut fields: [NetFieldSpec; N],
    indices: &[usize],
) -> [NetFieldSpec; N] {
    let mut i = 0;
    while i < indices.len() {
        let idx = indices[i];
        assert!(fields[idx].bits == GENTITYNUM_BITS);
        fields[idx].bits = NATIVE_GENTITYNUM_BITS;
        i += 1;
    }
    fields
}

/// `entityStateFields[]` for [`ProtocolProfile::EtGoldNative`] with 13-bit entity indices.
pub const NATIVE_ENTITY_STATE_FIELDS: [NetFieldSpec; 71] =
    widen_entity_num_fields(ENTITY_STATE_FIELDS, &[34, 35, 36]);

/// `playerStateFields[]` for [`ProtocolProfile::EtGoldNative`] with 13-bit entity indices.
pub const NATIVE_PLAYER_STATE_FIELDS: [NetFieldSpec; 77] =
    widen_entity_num_fields(PLAYER_STATE_FIELDS, &[20]);
/// Animation index bit width (`ANIM_BITS`).
pub const ANIM_BITS: i32 = 10;
/// Maximum configstrings (`MAX_CONFIGSTRINGS`).
pub const MAX_CONFIGSTRINGS: usize = 1024;
/// First classic player-info configstring slot (`CS_PLAYERS`, covering clients `0..64`).
pub const CS_PLAYERS: u16 = 689;
/// First extended Native player-info configstring slot (`960..1024`, covering clients `64..128`
/// strictly above `CS_MAX = 943` and within `MAX_CONFIGSTRINGS = 1024`).
pub const CS_PLAYERS_EXT: u16 = 960;

const _: () = assert!(
    (CS_PLAYERS_EXT as usize) + (NATIVE_MAX_CLIENTS - CLASSIC_MAX_CLIENTS) <= MAX_CONFIGSTRINGS,
    "CS_PLAYERS_EXT range overflows MAX_CONFIGSTRINGS"
);

/// Map a client slot index (`0..NATIVE_MAX_CLIENTS`) to its player-info configstring index.
///
/// - Classic slots `0..64` map to `CS_PLAYERS + slot` (`689..753`), matching stock W:ET / ET:Legacy.
/// - Extended Native slots `64..128` map to `CS_PLAYERS_EXT + (slot - 64)` (`960..1024`),
///   preventing overwrites of `CS_MULTI_SPAWNTARGETS`, `CS_OID_*`, and `CS_DLIGHTS`.
/// - Out-of-range slots return `None`.
#[must_use]
pub const fn player_configstring_index(client_num: usize) -> Option<u16> {
    if client_num < CLASSIC_MAX_CLIENTS {
        Some(CS_PLAYERS + client_num as u16)
    } else if client_num < NATIVE_MAX_CLIENTS {
        Some(CS_PLAYERS_EXT + (client_num - CLASSIC_MAX_CLIENTS) as u16)
    } else {
        None
    }
}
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

/// Target server wire dialect isolating vanilla ET 2.60b, ET:Legacy, and ETGold Native.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProtocolProfile {
    /// Vanilla Wolfenstein: Enemy Territory 2.60b (`etmain`).
    Et260b,
    /// ET:Legacy (`etlded`, `legacy` mod / compatible Protocol 84 extensions).
    #[default]
    EtLegacy,
    /// ETGold Native extended profile (128 clients, 8192 entities, 13-bit entity indices).
    EtGoldNative,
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

    /// Wire bit width used for entity indices (`10` for Classic, `13` for [`Self::EtGoldNative`]).
    #[must_use]
    pub const fn entity_num_bits(self) -> i32 {
        match self {
            Self::Et260b | Self::EtLegacy => GENTITYNUM_BITS,
            Self::EtGoldNative => NATIVE_GENTITYNUM_BITS,
        }
    }

    /// Maximum networked entity count (`1024` for Classic, `8192` for [`Self::EtGoldNative`]).
    #[must_use]
    pub const fn max_gentities(self) -> usize {
        match self {
            Self::Et260b | Self::EtLegacy => MAX_GENTITIES,
            Self::EtGoldNative => NATIVE_MAX_GENTITIES,
        }
    }

    /// Sentinel entity number (`1023` for Classic, `8191` for [`Self::EtGoldNative`]).
    #[must_use]
    pub const fn entitynum_none(self) -> i32 {
        match self {
            Self::Et260b | Self::EtLegacy => ENTITYNUM_NONE,
            Self::EtGoldNative => NATIVE_ENTITYNUM_NONE,
        }
    }

    /// Maximum client slots (`64` for Classic, `128` for [`Self::EtGoldNative`]).
    #[must_use]
    pub const fn max_clients(self) -> usize {
        match self {
            Self::Et260b | Self::EtLegacy => CLASSIC_MAX_CLIENTS,
            Self::EtGoldNative => NATIVE_MAX_CLIENTS,
        }
    }

    /// Returns `true` when this profile uses the ETGold Native extended wire layout.
    #[must_use]
    pub const fn is_native(self) -> bool {
        matches!(self, Self::EtGoldNative)
    }

    /// Canonical `entityState_t` netfield table for this profile.
    #[must_use]
    pub const fn entity_state_fields(self) -> &'static [NetFieldSpec] {
        match self {
            Self::Et260b | Self::EtLegacy => &ENTITY_STATE_FIELDS,
            Self::EtGoldNative => &NATIVE_ENTITY_STATE_FIELDS,
        }
    }

    /// Canonical `playerState_t` netfield table for this profile.
    #[must_use]
    pub const fn player_state_fields(self) -> &'static [NetFieldSpec] {
        match self {
            Self::Et260b | Self::EtLegacy => &PLAYER_STATE_FIELDS,
            Self::EtGoldNative => &NATIVE_PLAYER_STATE_FIELDS,
        }
    }
}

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

/// Variable-length wire bitset covering `0..=128` client slots (`MAX_CLIENT_BITSET_BYTES = 16`).
///
/// Serializes as a 1-byte length prefix (`0..=16`) followed by that many little-endian bitmask
/// bytes, using zero heap allocations and rejecting oversized wire lengths before reading payload.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ClientBitset {
    bytes: [u8; MAX_CLIENT_BITSET_BYTES],
    byte_len: u8,
}

impl ClientBitset {
    /// Create a zeroed bitset sized for `num_clients` slots (clamped to [`NATIVE_MAX_CLIENTS`]).
    #[must_use]
    pub const fn new(num_clients: usize) -> Self {
        let clamped = if num_clients > NATIVE_MAX_CLIENTS {
            NATIVE_MAX_CLIENTS
        } else {
            num_clients
        };
        Self {
            bytes: [0u8; MAX_CLIENT_BITSET_BYTES],
            byte_len: clamped.div_ceil(8) as u8,
        }
    }

    /// Create a zeroed bitset sized for `profile.max_clients()`.
    #[must_use]
    pub const fn for_profile(profile: ProtocolProfile) -> Self {
        Self::new(profile.max_clients())
    }

    /// Active wire byte length (`0..=MAX_CLIENT_BITSET_BYTES`).
    #[must_use]
    pub const fn byte_len(&self) -> usize {
        self.byte_len as usize
    }

    /// Number of addressable bit slots (`byte_len * 8`).
    #[must_use]
    pub const fn capacity(&self) -> usize {
        (self.byte_len as usize) * 8
    }

    /// Borrow the active bitset bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.byte_len)]
    }

    /// Set the bit for client `slot`. Out-of-range slots are ignored without panicking.
    pub fn set(&mut self, slot: usize) {
        let byte_idx = slot >> 3;
        if byte_idx < usize::from(self.byte_len) {
            self.bytes[byte_idx] |= 1u8 << (slot & 7);
        }
    }

    /// Clear the bit for client `slot`. Out-of-range slots are ignored without panicking.
    pub fn clear(&mut self, slot: usize) {
        let byte_idx = slot >> 3;
        if byte_idx < usize::from(self.byte_len) {
            self.bytes[byte_idx] &= !(1u8 << (slot & 7));
        }
    }

    /// Returns `true` if client `slot` is set in this bitset.
    #[must_use]
    pub const fn contains(&self, slot: usize) -> bool {
        let byte_idx = slot >> 3;
        if byte_idx >= self.byte_len as usize {
            return false;
        }
        (self.bytes[byte_idx] & (1u8 << (slot & 7))) != 0
    }

    /// Count the number of set client bits.
    #[must_use]
    pub fn count_ones(&self) -> u32 {
        self.as_bytes().iter().map(|b| b.count_ones()).sum()
    }

    /// Returns `true` when no client bits are set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.count_ones() == 0
    }

    /// Serialize this bitset to `writer` as a 1-byte length followed by its active bytes.
    pub fn write_to(&self, writer: &mut MsgWriter) -> Result<(), NetError> {
        writer.write_byte(self.byte_len)?;
        writer.write_data(self.as_bytes())
    }

    /// Read a bounded [`ClientBitset`] from `reader`, rejecting lengths past
    /// [`MAX_CLIENT_BITSET_BYTES`] so untrusted packets cannot OOM or over-read.
    pub fn read_from(reader: &mut MsgReader<'_>) -> Result<Self, NetError> {
        let byte_len = usize::from(reader.read_byte()?);
        if byte_len > MAX_CLIENT_BITSET_BYTES {
            return Err(NetError::Protocol(format!(
                "client bitset byte length {byte_len} exceeds maximum {MAX_CLIENT_BITSET_BYTES}"
            )));
        }
        let mut bytes = [0u8; MAX_CLIENT_BITSET_BYTES];
        for slot in &mut bytes[..byte_len] {
            *slot = reader.read_byte()?;
        }
        Ok(Self {
            bytes,
            byte_len: byte_len as u8,
        })
    }
}

/// Squared distance threshold (id Tech 3 units^2) within which full float precision is kept
/// (`1024` units).
pub const POSITION_FULL_DISTANCE_SQ: f32 = 1024.0 * 1024.0;
/// Squared distance threshold (id Tech 3 units^2) within which medium (4-unit) quantization is
/// used (`4096` units); beyond this, coarse (16-unit) quantization applies.
pub const POSITION_MEDIUM_DISTANCE_SQ: f32 = 4096.0 * 4096.0;
/// Grid step in id Tech 3 units for [`PositionPrecision::Medium`].
pub const POSITION_MEDIUM_STEP: f32 = 4.0;
/// Grid step in id Tech 3 units for [`PositionPrecision::Coarse`].
pub const POSITION_COARSE_STEP: f32 = 16.0;

/// Distance-tiered spatial quantization precision for entity positions and coarse sound origins.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PositionPrecision {
    /// Full floating-point precision (near the viewer).
    #[default]
    Full,
    /// Quantized to a 4-unit grid (mid-to-far entities).
    Medium,
    /// Quantized to a 16-unit grid (very distant entities or out-of-sight coarse sound origins).
    Coarse,
}

impl PositionPrecision {
    /// Grid step in id Tech 3 units, or `0.0` for [`Self::Full`].
    #[must_use]
    pub const fn grid_step(self) -> f32 {
        match self {
            Self::Full => 0.0,
            Self::Medium => POSITION_MEDIUM_STEP,
            Self::Coarse => POSITION_COARSE_STEP,
        }
    }
}

/// Select a [`PositionPrecision`] tier from the squared distance (`distance_sq`, in id Tech 3
/// units^2) between viewer and entity.
#[must_use]
pub fn select_position_precision(distance_sq: f32) -> PositionPrecision {
    if distance_sq.is_nan() || distance_sq <= POSITION_FULL_DISTANCE_SQ {
        PositionPrecision::Full
    } else if distance_sq <= POSITION_MEDIUM_DISTANCE_SQ {
        PositionPrecision::Medium
    } else {
        PositionPrecision::Coarse
    }
}

/// Quantize `pos` (id Tech 3 Z-up) according to `precision`.
///
/// - [`PositionPrecision::Full`]: returned unmodified.
/// - [`PositionPrecision::Medium`]: snapped to the nearest 4-unit grid point.
/// - [`PositionPrecision::Coarse`]: snapped to the nearest 16-unit grid point.
///
/// Non-finite components are replaced with `0.0` so quantized coordinates stay well-formed.
#[must_use]
pub fn quantize_position(pos: Vec3, precision: PositionPrecision) -> Vec3 {
    let step = precision.grid_step();
    if step == 0.0 {
        return pos;
    }
    let snap = |v: f32| -> f32 {
        if !v.is_finite() {
            return 0.0;
        }
        let q = (v / step).round() * step;
        if q == 0.0 { 0.0 } else { q }
    };
    Vec3::new(snap(pos.x), snap(pos.y), snap(pos.z))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_profile_limits_and_native_fields() {
        for classic in [ProtocolProfile::Et260b, ProtocolProfile::EtLegacy] {
            assert_eq!(classic.entity_num_bits(), GENTITYNUM_BITS);
            assert_eq!(classic.max_gentities(), MAX_GENTITIES);
            assert_eq!(classic.entitynum_none(), ENTITYNUM_NONE);
            assert_eq!(classic.max_clients(), CLASSIC_MAX_CLIENTS);
            assert!(!classic.is_native());
            assert_eq!(classic.entity_state_fields().len(), 71);
            assert_eq!(classic.entity_state_fields()[34].bits, 10);
            assert_eq!(classic.player_state_fields()[20].bits, 10);
        }

        let native = ProtocolProfile::EtGoldNative;
        assert_eq!(native.protocol_version(), PROTOCOL_VERSION);
        assert!(!native.strip_high_ascii());
        assert_eq!(native.entity_num_bits(), NATIVE_GENTITYNUM_BITS);
        assert_eq!(native.max_gentities(), NATIVE_MAX_GENTITIES);
        assert_eq!(native.entitynum_none(), NATIVE_ENTITYNUM_NONE);
        assert_eq!(native.max_clients(), NATIVE_MAX_CLIENTS);
        assert!(native.is_native());
        assert_eq!(native.entity_state_fields()[34].bits, 13);
        assert_eq!(native.entity_state_fields()[35].bits, 13);
        assert_eq!(native.entity_state_fields()[36].bits, 13);
        assert_eq!(native.player_state_fields()[20].bits, 13);
    }

    #[test]
    fn client_bitset_roundtrip_64_and_128_and_hostile_length() {
        // 64-client classic bitset.
        let mut bs64 = ClientBitset::new(CLASSIC_MAX_CLIENTS);
        assert_eq!(bs64.byte_len(), 8);
        assert_eq!(bs64.capacity(), 64);
        assert!(bs64.is_empty());
        bs64.set(0);
        bs64.set(31);
        bs64.set(63);
        bs64.set(64); // out of range -> ignored
        bs64.set(999);
        assert_eq!(bs64.count_ones(), 3);
        assert!(bs64.contains(0) && bs64.contains(31) && bs64.contains(63));
        assert!(!bs64.contains(64));
        bs64.clear(31);
        assert!(!bs64.contains(31));
        assert_eq!(bs64.count_ones(), 2);

        let mut w = MsgWriter::new(64);
        bs64.write_to(&mut w).unwrap();
        let bytes = w.into_bytes();
        let decoded64 = ClientBitset::read_from(&mut MsgReader::new(&bytes)).unwrap();
        assert_eq!(decoded64, bs64);

        // 128-client native bitset.
        let mut bs128 = ClientBitset::for_profile(ProtocolProfile::EtGoldNative);
        assert_eq!(bs128.byte_len(), MAX_CLIENT_BITSET_BYTES);
        assert_eq!(bs128.capacity(), 128);
        for slot in [0usize, 1, 63, 64, 95, 127] {
            bs128.set(slot);
        }
        bs128.set(128); // out of range -> ignored
        assert_eq!(bs128.count_ones(), 6);
        assert!(bs128.contains(64) && bs128.contains(127) && !bs128.contains(128));

        let mut w128 = MsgWriter::new(64);
        bs128.write_to(&mut w128).unwrap();
        let bytes128 = w128.into_bytes();
        let decoded128 = ClientBitset::read_from(&mut MsgReader::new(&bytes128)).unwrap();
        assert_eq!(decoded128, bs128);

        // Hostile oversized length must be rejected before reading payload.
        for bad_len in [MAX_CLIENT_BITSET_BYTES as u8 + 1, 100, u8::MAX] {
            let mut w_bad = MsgWriter::new(32);
            w_bad.write_byte(bad_len).unwrap();
            let raw = w_bad.into_bytes();
            let err = ClientBitset::read_from(&mut MsgReader::new(&raw));
            assert!(matches!(err, Err(NetError::Protocol(_))), "len {bad_len}");
        }
    }

    #[test]
    fn position_precision_tiers_and_quantization() {
        assert_eq!(select_position_precision(0.0), PositionPrecision::Full);
        assert_eq!(
            select_position_precision(POSITION_FULL_DISTANCE_SQ),
            PositionPrecision::Full
        );
        assert_eq!(
            select_position_precision(POSITION_FULL_DISTANCE_SQ + 1.0),
            PositionPrecision::Medium
        );
        assert_eq!(
            select_position_precision(POSITION_MEDIUM_DISTANCE_SQ),
            PositionPrecision::Medium
        );
        assert_eq!(
            select_position_precision(POSITION_MEDIUM_DISTANCE_SQ + 16.0),
            PositionPrecision::Coarse
        );
        assert_eq!(select_position_precision(f32::NAN), PositionPrecision::Full);
        assert_eq!(
            select_position_precision(f32::INFINITY),
            PositionPrecision::Coarse
        );

        let pos = Vec3::new(101.7, -25.2, 63.9);
        assert_eq!(quantize_position(pos, PositionPrecision::Full), pos);
        assert_eq!(
            quantize_position(pos, PositionPrecision::Medium),
            Vec3::new(100.0, -24.0, 64.0)
        );
        assert_eq!(
            quantize_position(pos, PositionPrecision::Coarse),
            Vec3::new(96.0, -32.0, 64.0)
        );

        // Non-finite components and `-0.0` are sanitized safely.
        let edge = Vec3::new(-0.1, f32::NAN, f32::INFINITY);
        let q = quantize_position(edge, PositionPrecision::Medium);
        assert_eq!(q, Vec3::ZERO);
        assert!(!q.x.is_sign_negative());
    }

    #[test]
    fn player_configstring_index_maps_classic_and_extended_native_slots() {
        assert_eq!(player_configstring_index(0), Some(CS_PLAYERS));
        assert_eq!(player_configstring_index(63), Some(CS_PLAYERS + 63));
        assert_eq!(player_configstring_index(64), Some(CS_PLAYERS_EXT));
        assert_eq!(player_configstring_index(127), Some(CS_PLAYERS_EXT + 63));
        assert_eq!(player_configstring_index(128), None);
        assert_eq!(player_configstring_index(usize::MAX), None);

        // Slots 64..128 must stay strictly above `CS_MAX = 943` and below `MAX_CONFIGSTRINGS`.
        for slot in CLASSIC_MAX_CLIENTS..NATIVE_MAX_CLIENTS {
            let idx = player_configstring_index(slot).expect("valid native slot");
            assert!(idx >= 943 && usize::from(idx) < MAX_CONFIGSTRINGS);
        }
    }
}
