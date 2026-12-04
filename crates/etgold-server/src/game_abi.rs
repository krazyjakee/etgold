//! Game module ABI host: native `qagame.mp.*` `dllEntry` / `vmMain` FFI host with ET:Legacy
//! `vm_ext.h` extensions, plus a pure-Rust [`BuiltinClassicGameHost`] fallback for tests and
//! mod-free Classic servers (#49).

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::ffi::{CString, c_int};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use etgold_net::{
    EntityState, PlayerState, Trajectory, TrajectoryType, UserCmd, angle2short,
    player_configstring_index, short2angle,
};
use etgold_physics::{
    Buttons, CONTENTS_BODY, CONTENTS_SOLID, CROUCH_MAXS, CROUCH_MINS, CROUCH_VIEWHEIGHT, ClipMap,
    CollisionWorld, ENTITYNUM_NONE, LinkedEntity, PERS_TEAM, PmoveConfig, PmoveInput,
    PmovePlayerState, PmoveWorld, STAND_MAXS, STAND_MINS, STAND_VIEWHEIGHT, STAT_HEALTH,
    TraceResult, WButtons, pmove, snap_vector,
};
use glam::Vec3;

use crate::config::CLASSIC_MAX_CLIENTS;
use crate::error::ServerError;
use crate::interest::{EntityTeam, TrackedEntity};
use crate::territory::TerritoryClientSync;
use crate::vehicles::VehicleSoundEvent;
use crate::vote::CallVoteManager;
use crate::world::tokenize_entity_string;
use crate::world_bounds::BoundsVehicleObservation;

/// Server entity visibility flag: never send entity to clients (`SVF_NOCLIENT`).
pub const SVF_NOCLIENT: i32 = 0x0000_0001;
/// Server entity visibility flag: send entity to all clients regardless of PVS (`SVF_BROADCAST`).
pub const SVF_BROADCAST: i32 = 0x0000_0020;
/// Server entity visibility flag: send entity only to `single_client` (`SVF_SINGLECLIENT`).
pub const SVF_SINGLECLIENT: i32 = 0x0000_0100;
/// Server entity visibility flag: send to all clients except `single_client`
/// (`SVF_NOTSINGLECLIENT`).
pub const SVF_NOTSINGLECLIENT: i32 = 0x0000_0800;
/// Server entity visibility flag: filter visibility via client bitmask (`SVF_CLIENTMASK`).
pub const SVF_CLIENTMASK: i32 = 0x0000_2000;

/// Encode an ET:Legacy `etLegacyVersion` integer matching `ETL_VERSION_INT`
/// (`(major << 24) | (minor << 16) | (patch << 8) | commit`).
#[must_use]
pub const fn etl_version(major: u8, minor: u8, patch: u8, commit: u8) -> i32 {
    (((major as u32) << 24) | ((minor as u32) << 16) | ((patch as u32) << 8) | (commit as u32))
        as i32
}

/// ET:Legacy server version integer passed to `GAME_INIT` (`2.83.2.0` -> `0x0253_0200`).
pub const ET_LEGACY_SERVER_VERSION_INT: i32 = etl_version(2, 83, 2, 0);

/// Entity state paired with server-side visibility metadata exported by
/// [`GameHost::snapshot_entities_with_meta`].
#[derive(Debug, Clone)]
pub struct SnapshotEntityEntry {
    /// Wire `entityState_t` to serialize into the snapshot if visible.
    pub entity: EntityState,
    /// Server entity visibility flags (`SVF_*`).
    pub sv_flags: i32,
    /// Target client slot for `SVF_SINGLECLIENT` / `SVF_NOTSINGLECLIENT` (or 32-bit mask).
    pub single_client: i32,
    /// 64-bit client visibility mask (`SVF_CLIENTMASK` / `G_SNAPSHOT_SETCLIENTMASK`).
    pub client_mask: u64,
    /// World-space AABB minimum (`r.absmin`), used for bmodel leaf-cluster PVS checks.
    pub absmin: Vec3,
    /// World-space AABB maximum (`r.absmax`), used for bmodel leaf-cluster PVS checks.
    pub absmax: Vec3,
    /// Whether `r.snapshotCallback != 0` (`GAME_SNAPSHOT_CALLBACK` / `GAME_SNAPSHOT_CALLBACK_EXT`).
    pub snapshot_callback: bool,
}

/// Lightweight server-observed combat event exported via [`GameHost::drain_combat_events`] so
/// [`crate::DedicatedServer`] can feed [`crate::SuspicionTracker`] (#81).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostCombatEvent {
    /// Attacking client slot (`0..NATIVE_MAX_CLIENTS`).
    pub attacker: i32,
    /// Victim client slot (`0..NATIVE_MAX_CLIENTS`), or `-1` on miss / non-player hit.
    pub victim: i32,
    /// `true` if the shot landed on an enemy player.
    pub hit: bool,
    /// `true` if the hit struck the victim's head hitbox.
    pub headshot: bool,
    /// `true` for explosive splash / indirect damage.
    pub indirect: bool,
    /// Damage applied (`0` on miss).
    pub damage: i32,
    /// Server timestamp in milliseconds.
    pub time_ms: i32,
}

/// Canonical W:ET / ET:Legacy `gameExport_t` command opcodes (`src/game/g_public.h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum GameExport {
    Init = 0,
    Shutdown = 1,
    ClientConnect = 2,
    ClientBegin = 3,
    ClientUserinfoChanged = 4,
    ClientDisconnect = 5,
    ClientCommand = 6,
    ClientThink = 7,
    RunFrame = 8,
    ConsoleCommand = 9,
    SnapshotCallback = 10,
    MessageReceived = 14,
    DemoStateChanged = 15,
    SnapshotCallbackExt = 16,
}

/// Canonical W:ET / ET:Legacy `gameImport_t` engine syscall numbers
/// (`src/game/g_public.h` and `src/qcommon/vm_ext.h`).
#[allow(missing_docs)]
pub mod game_import {
    pub const G_PRINT: isize = 0;
    pub const G_ERROR: isize = 1;
    pub const G_MILLISECONDS: isize = 2;
    pub const G_CVAR_REGISTER: isize = 3;
    pub const G_CVAR_UPDATE: isize = 4;
    pub const G_CVAR_SET: isize = 5;
    pub const G_CVAR_VARIABLE_INTEGER_VALUE: isize = 6;
    pub const G_CVAR_VARIABLE_STRING_BUFFER: isize = 7;
    pub const G_CVAR_LATCHED_VARIABLE_STRING_BUFFER: isize = 8;
    pub const G_ARGC: isize = 9;
    pub const G_ARGV: isize = 10;
    pub const G_FS_FOPEN_FILE: isize = 11;
    pub const G_FS_READ: isize = 12;
    pub const G_FS_WRITE: isize = 13;
    pub const G_FS_RENAME: isize = 14;
    pub const G_FS_FCLOSE_FILE: isize = 15;
    pub const G_SEND_CONSOLE_COMMAND: isize = 16;
    pub const G_LOCATE_GAME_DATA: isize = 17;
    pub const G_DROP_CLIENT: isize = 18;
    pub const G_SEND_SERVER_COMMAND: isize = 19;
    pub const G_SET_CONFIGSTRING: isize = 20;
    pub const G_GET_CONFIGSTRING: isize = 21;
    pub const G_GET_USERINFO: isize = 22;
    pub const G_SET_USERINFO: isize = 23;
    pub const G_GET_SERVERINFO: isize = 24;
    pub const G_SET_BRUSH_MODEL: isize = 25;
    pub const G_TRACE: isize = 26;
    pub const G_POINT_CONTENTS: isize = 27;
    pub const G_IN_PVS: isize = 28;
    pub const G_IN_PVS_IGNORE_PORTALS: isize = 29;
    pub const G_ADJUST_AREA_PORTAL_STATE: isize = 30;
    pub const G_AREAS_CONNECTED: isize = 31;
    pub const G_LINKENTITY: isize = 32;
    pub const G_UNLINKENTITY: isize = 33;
    pub const G_ENTITIES_IN_BOX: isize = 34;
    pub const G_ENTITY_CONTACT: isize = 35;
    pub const G_BOT_ALLOCATE_CLIENT: isize = 36;
    pub const G_BOT_FREE_CLIENT: isize = 37;
    pub const G_GET_USERCMD: isize = 38;
    pub const G_GET_ENTITY_TOKEN: isize = 39;
    pub const G_FS_GETFILELIST: isize = 40;
    pub const G_DEBUG_POLYGON_CREATE: isize = 41;
    pub const G_DEBUG_POLYGON_DELETE: isize = 42;
    pub const G_REAL_TIME: isize = 43;
    pub const G_SNAPVECTOR: isize = 44;
    pub const G_TRACECAPSULE: isize = 45;
    pub const G_ENTITY_CONTACTCAPSULE: isize = 46;
    pub const G_GETTAG: isize = 47;
    pub const G_REGISTERTAG: isize = 48;
    pub const G_REGISTERSOUND: isize = 49;
    pub const G_GET_SOUND_LENGTH: isize = 50;

    // Q3 VM math/memory traps (retained for compatibility).
    pub const G_MEMSET: isize = 100;
    pub const G_MEMCPY: isize = 101;
    pub const G_STRNCPY: isize = 102;
    pub const G_SIN: isize = 103;
    pub const G_COS: isize = 104;
    pub const G_ATAN2: isize = 105;
    pub const G_SQRT: isize = 106;
    pub const G_MATRIXMULTIPLY: isize = 107;
    pub const G_ANGLEVECTORS: isize = 108;
    pub const G_PERPENDICULARVECTOR: isize = 109;
    pub const G_FLOOR: isize = 110;
    pub const G_CEIL: isize = 111;
    pub const G_TESTPRINTINT: isize = 112;
    pub const G_TESTPRINTFLOAT: isize = 113;

    pub const BOTLIB_PC_LOAD_SOURCE: isize = 579;
    pub const BOTLIB_PC_FREE_SOURCE: isize = 580;
    pub const BOTLIB_PC_READ_TOKEN: isize = 581;
    pub const BOTLIB_PC_SOURCE_FILE_AND_LINE: isize = 582;
    pub const BOTLIB_PC_UNREAD_TOKEN: isize = 583;
    pub const G_PB_STAT_REPORT: isize = 584;
    pub const G_SENDMESSAGE: isize = 585;
    pub const G_MESSAGESTATUS: isize = 586;

    // ET:Legacy `vm_ext.h` extension discovery traps.
    pub const TRAP_GETVALUE: isize = 700;
    pub const G_DEMOSUPPORT: isize = 701;
    pub const G_SNAPSHOT_CALLBACK_EXT: isize = 702;
    pub const G_SNAPSHOT_SETCLIENTMASK: isize = 703;
    pub const G_CVAR_SETDESCRIPTION: isize = 704;
    pub const TRAP_SET_USERCMD_VALUE: isize = 705;
    pub const TRAP_FS_SEEK: isize = 706;
    pub const TRAP_FS_TELL: isize = 707;
}

/// C-compatible `cplane_t` layout used inside `trace_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CPlane {
    pub normal: [f32; 3],
    pub dist: f32,
    pub plane_type: u8,
    pub signbits: u8,
    pub pad: [u8; 2],
}

/// C-compatible `trace_t` layout exchanged with `qagame` on `G_TRACE` / `G_TRACECAPSULE`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CTrace {
    pub allsolid: i32,
    pub startsolid: i32,
    pub fraction: f32,
    pub endpos: [f32; 3],
    pub plane: CPlane,
    pub surface_flags: i32,
    pub contents: i32,
    pub entity_num: i32,
}

impl From<TraceResult> for CTrace {
    fn from(tr: TraceResult) -> Self {
        let n = tr.plane_normal;
        let plane_type = if n.x == 1.0 {
            0
        } else if n.y == 1.0 {
            1
        } else if n.z == 1.0 {
            2
        } else {
            3
        };
        let mut signbits = 0u8;
        if n.x < 0.0 {
            signbits |= 1;
        }
        if n.y < 0.0 {
            signbits |= 2;
        }
        if n.z < 0.0 {
            signbits |= 4;
        }
        Self {
            allsolid: i32::from(tr.all_solid),
            startsolid: i32::from(tr.start_solid),
            fraction: tr.fraction,
            endpos: tr.end_pos.to_array(),
            plane: CPlane {
                normal: n.to_array(),
                dist: tr.plane_dist,
                plane_type,
                signbits,
                pad: [0, 0],
            },
            surface_flags: tr.surface_flags as i32,
            contents: tr.contents as i32,
            entity_num: tr.entity_num,
        }
    }
}

/// C-compatible `orientation_t` (48 bytes) returned by `G_GETTAG`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct COrientation {
    pub origin: [f32; 3],
    pub axis: [[f32; 3]; 3],
}

/// C-compatible `qtime_t` layout returned by `G_REAL_TIME`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CQTime {
    pub tm_sec: i32,
    pub tm_min: i32,
    pub tm_hour: i32,
    pub tm_mday: i32,
    pub tm_mon: i32,
    pub tm_year: i32,
    pub tm_wday: i32,
    pub tm_yday: i32,
    pub tm_isdst: i32,
}

impl CQTime {
    /// Convert Unix epoch seconds into a UTC calendar breakdown matching C `struct tm` / `qtime_t`.
    #[must_use]
    pub fn from_unix_secs(unix_secs: i64) -> Self {
        const MONTH_START_DAY: [i64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];

        let days = unix_secs.div_euclid(86_400);
        let secs_of_day = unix_secs.rem_euclid(86_400);
        let tm_hour = (secs_of_day / 3_600) as i32;
        let tm_min = ((secs_of_day % 3_600) / 60) as i32;
        let tm_sec = (secs_of_day % 60) as i32;
        // 1970-01-01 was Thursday (4); Sunday = 0 .. Saturday = 6.
        let tm_wday = (days + 4).rem_euclid(7) as i32;

        // Howard Hinnant's proleptic Gregorian `civil_from_days`.
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let mut year = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = if mp < 10 { mp + 3 } else { mp - 9 };
        if month <= 2 {
            year += 1;
        }

        let is_leap = (year % 4 == 0) && (year % 100 != 0 || year % 400 == 0);
        let leap_offset = i64::from(is_leap && month > 2);
        let tm_yday = (MONTH_START_DAY[(month - 1) as usize] + leap_offset + (day - 1)) as i32;

        Self {
            tm_sec,
            tm_min,
            tm_hour,
            tm_mday: day as i32,
            tm_mon: (month - 1) as i32,
            tm_year: (year - 1900) as i32,
            tm_wday,
            tm_yday,
            tm_isdst: 0,
        }
    }

    /// Sample the current UTC wall-clock time from [`SystemTime::now`], returning
    /// `(unix_epoch_secs, CQTime)`.
    #[must_use]
    pub fn now() -> (i64, Self) {
        let secs = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
            Err(err) => -(i64::try_from(err.duration().as_secs()).unwrap_or(0)),
        };
        (secs, Self::from_unix_secs(secs))
    }
}

/// C-compatible `vmCvar_t` layout (272 bytes) exchanged on `G_CVAR_REGISTER` / `G_CVAR_UPDATE`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CVmCvar {
    pub handle: i32,
    pub modification_count: i32,
    pub value: f32,
    pub integer: i32,
    pub string: [u8; 256],
}

impl CVmCvar {
    fn write_fields(&mut self, handle: i32, mod_count: i32, value: f32, integer: i32, text: &str) {
        self.handle = handle;
        self.modification_count = mod_count;
        self.value = value;
        self.integer = integer;
        self.string.fill(0);
        let bytes = text.as_bytes();
        let copy_len = bytes.len().min(255);
        self.string[..copy_len].copy_from_slice(&bytes[..copy_len]);
    }
}

/// C-compatible `usercmd_t` layout (28 bytes) returned on `G_GET_USERCMD`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CUserCmd {
    pub server_time: i32,
    pub buttons: u8,
    pub wbuttons: u8,
    pub weapon: u8,
    pub flags: u8,
    pub angles: [i32; 3],
    pub forwardmove: i8,
    pub rightmove: i8,
    pub upmove: i8,
    pub double_tap: u8,
    pub ident_client: u8,
    pub pad: [u8; 3],
}

impl From<UserCmd> for CUserCmd {
    fn from(cmd: UserCmd) -> Self {
        Self {
            server_time: cmd.server_time,
            buttons: cmd.buttons,
            wbuttons: cmd.wbuttons,
            weapon: cmd.weapon,
            flags: cmd.flags,
            angles: cmd.angles,
            forwardmove: cmd.forward_move,
            rightmove: cmd.right_move,
            upmove: cmd.up_move,
            double_tap: cmd.double_tap,
            ident_client: cmd.ident_client,
            pad: [0; 3],
        }
    }
}

/// C-compatible `trajectory_t` (36 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct CTrajectory {
    pub tr_type: i32,
    pub tr_time: i32,
    pub tr_duration: i32,
    pub tr_base: [f32; 3],
    pub tr_delta: [f32; 3],
}

impl From<CTrajectory> for Trajectory {
    fn from(t: CTrajectory) -> Self {
        Self {
            tr_type: TrajectoryType::from_i32(t.tr_type),
            tr_type_raw: t.tr_type,
            tr_time: t.tr_time,
            tr_duration: t.tr_duration,
            tr_base: Vec3::from_array(t.tr_base),
            tr_delta: Vec3::from_array(t.tr_delta),
        }
    }
}

/// C-compatible `entityState_t` (288 bytes) matching W:ET 2.60b / ET:Legacy.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CEntityState {
    pub number: i32,
    pub e_type: i32,
    pub e_flags: i32,
    pub pos: CTrajectory,
    pub apos: CTrajectory,
    pub time: i32,
    pub time2: i32,
    pub origin: [f32; 3],
    pub origin2: [f32; 3],
    pub angles: [f32; 3],
    pub angles2: [f32; 3],
    pub other_entity_num: i32,
    pub other_entity_num2: i32,
    pub ground_entity_num: i32,
    pub constant_light: i32,
    pub dl_intensity: i32,
    pub loop_sound: i32,
    pub modelindex: i32,
    pub modelindex2: i32,
    pub client_num: i32,
    pub frame: i32,
    pub solid: i32,
    pub event: i32,
    pub event_parm: i32,
    pub event_sequence: i32,
    pub events: [i32; 4],
    pub event_parms: [i32; 4],
    pub powerups: i32,
    pub weapon: i32,
    pub legs_anim: i32,
    pub torso_anim: i32,
    pub density: i32,
    pub dmg_flags: i32,
    pub on_fire_start: i32,
    pub on_fire_end: i32,
    pub next_weapon: i32,
    pub team_num: i32,
    pub effect1_time: i32,
    pub effect2_time: i32,
    pub effect3_time: i32,
    pub ai_state: i32,
    pub anim_movetype: i32,
}

impl From<&CEntityState> for EntityState {
    fn from(s: &CEntityState) -> Self {
        Self {
            number: s.number,
            e_type: s.e_type,
            e_flags: s.e_flags,
            pos: s.pos.into(),
            apos: s.apos.into(),
            time: s.time,
            time2: s.time2,
            origin: Vec3::from_array(s.origin),
            origin2: Vec3::from_array(s.origin2),
            angles: Vec3::from_array(s.angles),
            angles2: Vec3::from_array(s.angles2),
            other_entity_num: s.other_entity_num,
            other_entity_num2: s.other_entity_num2,
            ground_entity_num: s.ground_entity_num,
            loop_sound: s.loop_sound,
            constant_light: s.constant_light,
            dl_intensity: s.dl_intensity,
            modelindex: s.modelindex,
            modelindex2: s.modelindex2,
            frame: s.frame,
            client_num: s.client_num,
            solid: s.solid,
            event: s.event,
            event_parm: s.event_parm,
            event_sequence: s.event_sequence,
            events: s.events,
            event_parms: s.event_parms,
            powerups: s.powerups,
            weapon: s.weapon,
            legs_anim: s.legs_anim,
            torso_anim: s.torso_anim,
            density: s.density,
            dmg_flags: s.dmg_flags,
            on_fire_start: s.on_fire_start,
            on_fire_end: s.on_fire_end,
            next_weapon: s.next_weapon,
            team_num: s.team_num,
            effect1_time: s.effect1_time,
            effect2_time: s.effect2_time,
            effect3_time: s.effect3_time,
            anim_movetype: s.anim_movetype,
            ai_state: s.ai_state,
        }
    }
}

/// C-compatible `entityShared_t` (112 bytes) matching W:ET 2.60b / ET:Legacy.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CEntityShared {
    pub linked: i32,
    pub linkcount: i32,
    pub sv_flags: i32,
    pub single_client: i32,
    pub bmodel: i32,
    pub mins: [f32; 3],
    pub maxs: [f32; 3],
    pub contents: i32,
    pub absmin: [f32; 3],
    pub absmax: [f32; 3],
    pub current_origin: [f32; 3],
    pub current_angles: [f32; 3],
    pub owner_num: i32,
    pub event_time: i32,
    pub worldflags: i32,
    pub snapshot_callback: i32,
}

/// C-compatible `sharedEntity_t` prefix (400 bytes) of every `gentity_t`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CSharedEntity {
    pub s: CEntityState,
    pub r: CEntityShared,
}

/// C-compatible `playerState_t` (1452 bytes) prefix of every `gclient_t`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CPlayerState {
    pub command_time: i32,
    pub pm_type: i32,
    pub bob_cycle: i32,
    pub pm_flags: i32,
    pub pm_time: i32,
    pub origin: [f32; 3],
    pub velocity: [f32; 3],
    pub weapon_time: i32,
    pub weapon_delay: i32,
    pub grenade_time_left: i32,
    pub gravity: i32,
    pub leanf: f32,
    pub speed: i32,
    pub delta_angles: [i32; 3],
    pub ground_entity_num: i32,
    pub legs_timer: i32,
    pub legs_anim: i32,
    pub torso_timer: i32,
    pub torso_anim: i32,
    pub movement_dir: i32,
    pub e_flags: i32,
    pub event_sequence: i32,
    pub events: [i32; 4],
    pub event_parms: [i32; 4],
    pub old_event_sequence: i32,
    pub external_event: i32,
    pub external_event_parm: i32,
    pub external_event_time: i32,
    pub client_num: i32,
    pub weapon: i32,
    pub weaponstate: i32,
    pub item: i32,
    pub viewangles: [f32; 3],
    pub viewheight: i32,
    pub damage_event: i32,
    pub damage_yaw: i32,
    pub damage_pitch: i32,
    pub damage_count: i32,
    pub stats: [i32; 16],
    pub persistant: [i32; 16],
    pub powerups: [i32; 16],
    pub ammo: [i32; 64],
    pub ammoclip: [i32; 64],
    pub holdable: [i32; 16],
    pub holding: i32,
    pub weapons: [i32; 2],
    pub mins: [f32; 3],
    pub maxs: [f32; 3],
    pub crouch_max_z: f32,
    pub crouch_view_height: f32,
    pub stand_view_height: f32,
    pub dead_view_height: f32,
    pub run_speed_scale: f32,
    pub sprint_speed_scale: f32,
    pub crouch_speed_scale: f32,
    pub viewlocked: i32,
    pub viewlocked_ent_num: i32,
    pub friction: f32,
    pub next_weapon: i32,
    pub team_num: i32,
    pub on_fire_start: i32,
    pub server_cursor_hint: i32,
    pub server_cursor_hint_val: i32,
    pub server_cursor_hint_trace: CTrace,
    pub ping: i32,
    pub pmove_framecount: i32,
    pub entity_event_sequence: i32,
    pub sprint_exert_time: i32,
    pub class_weapon_time: i32,
    pub jump_time: i32,
    pub weap_anim: i32,
    pub released_fire: i32,
    pub aim_spread_scale_float: f32,
    pub aim_spread_scale: i32,
    pub last_fire_time: i32,
    pub quick_gren_time: i32,
    pub lean_stop_debounce_time: i32,
    pub weap_heat: [i32; 64],
    pub cur_weap_heat: i32,
    pub identify_client: i32,
    pub identify_client_health: i32,
    pub ai_state: i32,
}

impl From<&CPlayerState> for PlayerState {
    fn from(ps: &CPlayerState) -> Self {
        let mut stats = [0i16; 16];
        for (dst, &src) in stats.iter_mut().zip(ps.stats.iter()) {
            *dst = src as i16;
        }
        let mut persistant = [0i16; 16];
        for (dst, &src) in persistant.iter_mut().zip(ps.persistant.iter()) {
            *dst = src as i16;
        }
        let mut holdable = [0i16; 16];
        for (dst, &src) in holdable.iter_mut().zip(ps.holdable.iter()) {
            *dst = src as i16;
        }
        let mut ammo = [0i16; 64];
        for (dst, &src) in ammo.iter_mut().zip(ps.ammo.iter()) {
            *dst = src as i16;
        }
        let mut ammoclip = [0i16; 64];
        for (dst, &src) in ammoclip.iter_mut().zip(ps.ammoclip.iter()) {
            *dst = src as i16;
        }
        Self {
            command_time: ps.command_time,
            pm_type: ps.pm_type,
            bob_cycle: ps.bob_cycle,
            pm_flags: ps.pm_flags,
            pm_time: ps.pm_time,
            origin: Vec3::from_array(ps.origin),
            velocity: Vec3::from_array(ps.velocity),
            weapon_time: ps.weapon_time,
            weapon_delay: ps.weapon_delay,
            grenade_time_left: ps.grenade_time_left,
            gravity: ps.gravity,
            leanf: ps.leanf,
            speed: ps.speed,
            delta_angles: ps.delta_angles,
            ground_entity_num: ps.ground_entity_num,
            legs_timer: ps.legs_timer,
            torso_timer: ps.torso_timer,
            legs_anim: ps.legs_anim,
            torso_anim: ps.torso_anim,
            movement_dir: ps.movement_dir,
            e_flags: ps.e_flags,
            event_sequence: ps.event_sequence,
            events: ps.events,
            event_parms: ps.event_parms,
            client_num: ps.client_num,
            weapons: ps.weapons,
            weapon: ps.weapon,
            weaponstate: ps.weaponstate,
            weap_anim: ps.weap_anim,
            viewangles: Vec3::from_array(ps.viewangles),
            viewheight: ps.viewheight,
            damage_event: ps.damage_event,
            damage_yaw: ps.damage_yaw,
            damage_pitch: ps.damage_pitch,
            damage_count: ps.damage_count,
            mins: Vec3::from_array(ps.mins),
            maxs: Vec3::from_array(ps.maxs),
            crouch_max_z: ps.crouch_max_z,
            crouch_view_height: ps.crouch_view_height,
            stand_view_height: ps.stand_view_height,
            dead_view_height: ps.dead_view_height,
            run_speed_scale: ps.run_speed_scale,
            sprint_speed_scale: ps.sprint_speed_scale,
            crouch_speed_scale: ps.crouch_speed_scale,
            friction: ps.friction,
            viewlocked: ps.viewlocked,
            viewlocked_ent_num: ps.viewlocked_ent_num,
            next_weapon: ps.next_weapon,
            team_num: ps.team_num,
            on_fire_start: ps.on_fire_start,
            cur_weap_heat: ps.cur_weap_heat,
            aim_spread_scale: ps.aim_spread_scale,
            server_cursor_hint: ps.server_cursor_hint,
            server_cursor_hint_val: ps.server_cursor_hint_val,
            class_weapon_time: ps.class_weapon_time,
            identify_client: ps.identify_client,
            identify_client_health: ps.identify_client_health,
            ai_state: ps.ai_state,
            stats,
            persistant,
            holdable,
            powerups: ps.powerups,
            ammo,
            ammoclip,
        }
    }
}

/// Engine callback surface exposed to both native `qagame` libraries and pure-Rust game hosts.
pub trait GameEngineBridge {
    /// `G_PRINT`: log/print text from the game module.
    fn print(&mut self, text: &str);
    /// `G_ERROR`: record a fatal game-module error (must never silently corrupt server state).
    fn error(&mut self, text: &str);
    /// `G_MILLISECONDS`: monotonic server clock in milliseconds.
    fn milliseconds(&self) -> i32;
    /// `G_CVAR_REGISTER`: register/lookup a cvar and return `(handle, mod_count, float, int, string)`.
    fn cvar_register(
        &mut self,
        name: &str,
        default_value: &str,
        _flags: u32,
    ) -> (i32, i32, f32, i32, String) {
        let val = self.cvar_string(name);
        let eff = if val.is_empty() {
            default_value.to_owned()
        } else {
            val
        };
        let f = eff.parse::<f32>().unwrap_or(0.0);
        let i = eff.parse::<i32>().unwrap_or(f as i32);
        (0, 0, f, i, eff)
    }
    /// Fast `O(1)` lookup of a registered `vmCvar_t` handle's current `modification_count` so
    /// `G_CVAR_UPDATE` can short-circuit with zero allocation when unchanged (#79).
    fn cvar_modification_count(&self, _handle: i32) -> Option<i32> {
        None
    }
    /// `G_CVAR_UPDATE`: refresh a registered `vmCvar_t` by handle.
    fn cvar_update(&self, _handle: i32) -> Option<(i32, f32, i32, String)> {
        None
    }
    /// `G_CVAR_SET`: set a server cvar.
    fn cvar_set(&mut self, name: &str, value: &str);
    /// `G_CVAR_VARIABLE_INTEGER_VALUE`: read an integer cvar value.
    fn cvar_integer(&self, name: &str) -> i32;
    /// `G_CVAR_VARIABLE_STRING_BUFFER`: read a string cvar value.
    fn cvar_string(&self, name: &str) -> String;
    /// `G_CVAR_LATCHED_VARIABLE_STRING_BUFFER`: read a cvar's pending latched string value if
    /// present, otherwise its active string value (`Cvar_LatchedVariableStringBuffer`).
    fn cvar_latched_string(&self, name: &str) -> String {
        self.cvar_string(name)
    }
    /// `G_ARGC`: number of tokens in the currently dispatched command.
    fn argc(&self) -> usize;
    /// `G_ARGV`: token `index` of the currently dispatched command.
    fn argv(&self, index: usize) -> String;
    /// `G_SEND_CONSOLE_COMMAND`: queue a server console command.
    fn send_console_command(&mut self, exec_when: i32, text: &str);
    /// `G_DROP_CLIENT`: disconnect `client_num` with `reason`.
    fn drop_client(&mut self, client_num: i32, reason: &str);
    /// `G_SEND_SERVER_COMMAND`: queue a reliable server command (`client_num == -1` broadcasts).
    fn send_server_command(&mut self, client_num: i32, text: &str);
    /// `G_SEND_SERVER_COMMAND` raw byte variant preserving legacy Latin-1 / Windows-1252 bytes.
    fn send_server_command_bytes(&mut self, client_num: i32, raw: &[u8]) {
        let decoded = etgold_vfs::decode_et_wire_text(raw);
        self.send_server_command(client_num, &decoded);
    }
    /// `G_SET_CONFIGSTRING`: update configstring `index`.
    fn set_configstring(&mut self, index: u16, value: &str);
    /// `G_GET_CONFIGSTRING`: read configstring `index`.
    fn get_configstring(&self, index: u16) -> String;
    /// `G_GET_USERINFO`: read client `client_num`'s userinfo string.
    fn get_userinfo(&self, client_num: i32) -> String;
    /// `G_SET_USERINFO`: update client `client_num`'s userinfo string.
    fn set_userinfo(&mut self, client_num: i32, value: &str);
    /// `G_GET_SERVERINFO`: read `CS_SERVERINFO`.
    fn get_serverinfo(&self) -> String;
    /// `G_TRACE` / `G_TRACECAPSULE`: swept collision trace against world + linked entities.
    #[allow(clippy::too_many_arguments)]
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        pass_entity_num: i32,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult;
    /// `G_POINT_CONTENTS`: combined world + linked entity contents at `point`.
    fn point_contents(&self, point: Vec3, pass_entity_num: i32) -> u32;
    /// `G_IN_PVS`: PVS + area portal visibility query.
    fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool;
    /// `G_IN_PVS_IGNORE_PORTALS`: PVS-only visibility query.
    fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool;
    /// `G_ADJUST_AREA_PORTAL_STATE`: toggle an area portal between two areas.
    fn adjust_area_portal_state(&mut self, area1: i32, area2: i32, open: bool);
    /// `G_AREAS_CONNECTED`: query area connectivity.
    fn areas_connected(&self, area1: i32, area2: i32) -> bool;
    /// `G_ENTITIES_IN_BOX`: query linked entity numbers overlapping `[mins, maxs]`.
    fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32>;
    /// Scratch-buffer variant of [`Self::entities_in_box`] avoiding per-call `Vec` allocation
    /// inside `G_ENTITIES_IN_BOX` (#75).
    fn entities_in_box_into(&self, mins: Vec3, maxs: Vec3, out: &mut Vec<i32>, max_count: usize) {
        out.clear();
        if max_count == 0 {
            return;
        }
        out.extend(self.entities_in_box(mins, maxs, max_count));
    }
    /// `G_GET_USERCMD`: read the most recent `usercmd_t` for `client_num`.
    fn get_usercmd(&self, client_num: i32) -> UserCmd;
    /// `G_GET_ENTITY_TOKEN`: read the next token from the map's entity lump string.
    fn next_entity_token(&mut self) -> Option<String>;
    /// `G_FS_GETFILELIST`: list files in a VFS directory.
    fn fs_get_file_list(&self, dir: &str, ext: &str) -> Vec<String>;
    /// `G_FS_FOPEN_FILE` (read-only VFS open returning handle and byte length).
    fn fs_open_read(&mut self, path: &str) -> Option<(i32, i32)>;
    /// `G_FS_FOPEN_FILE` (writable open under `fs_homepath/<fs_game>` for `FS_WRITE` / `FS_APPEND` /
    /// `FS_APPEND_SYNC`).
    fn fs_open_write(&mut self, _path: &str, _append: bool, _sync: bool) -> Option<i32> {
        None
    }
    /// `G_FS_READ`: read bytes from an open VFS file handle.
    fn fs_read(&mut self, handle: i32, len: usize) -> Vec<u8>;
    /// `G_FS_WRITE`: write bytes to an open writable file handle, returning bytes written.
    fn fs_write(&mut self, _handle: i32, _data: &[u8]) -> usize {
        0
    }
    /// `G_FS_RENAME`: rename a file within `fs_homepath/<fs_game>`.
    fn fs_rename(&mut self, _from: &str, _to: &str) -> bool {
        false
    }
    /// `TRAP_FS_SEEK`: seek an open file handle (`0 = CUR`, `1 = END`, `2 = SET`); returns `0` on
    /// success or `-1` on error.
    fn fs_seek(&mut self, _handle: i32, _offset: i64, _origin: i32) -> i32 {
        -1
    }
    /// `TRAP_FS_TELL`: return the current byte offset of an open file handle, or `-1` on error.
    fn fs_tell(&mut self, _handle: i32) -> i32 {
        -1
    }
    /// `G_FS_FCLOSE_FILE`: close an open VFS file handle.
    fn fs_close(&mut self, handle: i32);
    /// `G_SET_BRUSH_MODEL`: resolve an inline brush model `*N` and return `(index, mins, maxs)`.
    fn set_brush_model(
        &mut self,
        _entity_num: i32,
        _model_name: &str,
    ) -> Option<(i32, Vec3, Vec3)> {
        None
    }
    /// `G_LINKENTITY`: register/update a linked entity collider in the active [`CollisionWorld`].
    fn link_entity(&mut self, _entity: LinkedEntity) {}
    /// `G_UNLINKENTITY`: remove a linked entity collider from the active [`CollisionWorld`].
    fn unlink_entity(&mut self, _entity_num: i32) {}
    /// `G_REGISTERTAG`: load a `.tag` file from VFS and return its 1-based handle (`0` on failure).
    fn register_tag(&mut self, _filename: &str) -> i32 {
        0
    }
    /// `G_GETTAG`: look up a named tag inside a registered `.tag` file handle.
    fn get_tag(
        &self,
        _client_num: i32,
        _tag_file_num: i32,
        _tag_name: &str,
    ) -> Option<([f32; 3], [[f32; 3]; 3])> {
        None
    }
    /// `G_REGISTERSOUND`: register a sound asset and return its 1-based `sfxHandle_t` (`0` on
    /// failure).
    fn register_sound(&mut self, _sample: &str, _compressed: bool) -> i32 {
        0
    }
    /// `G_GET_SOUND_LENGTH`: return the playback duration of `sfx_handle` in milliseconds (`0` if
    /// unknown).
    fn get_sound_length(&self, _sfx_handle: i32) -> i32 {
        0
    }
    /// `G_CVAR_SETDESCRIPTION`: attach a human-readable description to a cvar (ET:Legacy
    /// `vm_ext.h`).
    fn cvar_set_description(&mut self, _name: &str, _description: &str) {}
    /// `vm_ext.h` `trap_GetValue`: query ET:Legacy server engine extension trap IDs by name.
    fn vm_ext_get_value(&self, key: &str) -> Option<String> {
        match key {
            "trap_GetValue" => Some(game_import::TRAP_GETVALUE.to_string()),
            "trap_DemoSupport_Game" => Some(game_import::G_DEMOSUPPORT.to_string()),
            "trap_SnapshotCallbackExt_Game" => {
                Some(game_import::G_SNAPSHOT_CALLBACK_EXT.to_string())
            }
            "trap_SnapshotSetClientMask_Game" => {
                Some(game_import::G_SNAPSHOT_SETCLIENTMASK.to_string())
            }
            "trap_Cvar_SetDescription_Game" => Some(game_import::G_CVAR_SETDESCRIPTION.to_string()),
            "engine_version" => Some(format!(
                "ET Legacy v2.83.2 ETGold/{}",
                env!("CARGO_PKG_VERSION")
            )),
            "trap_FS_Seek" => Some(game_import::TRAP_FS_SEEK.to_string()),
            "trap_FS_Tell" => Some(game_import::TRAP_FS_TELL.to_string()),
            _ => None,
        }
    }
    /// Direct typed lookup of a client's current [`TerritoryClientSync`] state, avoiding
    /// string-encoded `vm_ext_get_value` round-trips across the in-process Rust bridge (#132).
    fn territory_client_sync(&self, _client_num: i32) -> Option<TerritoryClientSync> {
        None
    }
    /// Drain dirty `(client_num, TerritoryClientSync)` updates into `out` when supported by the
    /// bridge implementation (#132). Returns `true` if dirty tracking is supported (even when
    /// `out` is empty because nothing changed this tick), or `false` if the caller should fall
    /// back to per-client polling via [`Self::territory_client_sync`].
    fn take_dirty_territory_client_syncs(
        &mut self,
        _out: &mut Vec<(i32, TerritoryClientSync)>,
    ) -> bool {
        false
    }
    /// Direct immutable access to the active [`CollisionWorld`] for pure-Rust hosts.
    fn collision_world(&self) -> &dyn CollisionWorld;
    /// Return any fatal error raised via [`Self::error`].
    fn fatal_error(&self) -> Option<&str>;
}

/// Abstract game logic host driven by [`crate::DedicatedServer`].
pub trait GameHost {
    /// `GAME_INIT`.
    fn init(
        &mut self,
        level_time: i32,
        random_seed: i32,
        restart: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// `GAME_SHUTDOWN`.
    fn shutdown(&mut self, restart: bool, engine: &mut dyn GameEngineBridge);
    /// `GAME_CLIENT_CONNECT` (returns `Ok(None)` to accept, `Ok(Some(reason))` to reject).
    fn client_connect(
        &mut self,
        client_num: i32,
        first_time: bool,
        is_bot: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<Option<String>, ServerError>;
    /// `GAME_CLIENT_BEGIN`.
    fn client_begin(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// `GAME_CLIENT_USERINFO_CHANGED`.
    fn client_userinfo_changed(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// `GAME_CLIENT_DISCONNECT`.
    fn client_disconnect(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// `GAME_CLIENT_COMMAND`.
    fn client_command(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// `GAME_CLIENT_THINK`.
    fn client_think(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// `GAME_RUN_FRAME`.
    fn run_frame(
        &mut self,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError>;
    /// `GAME_CONSOLE_COMMAND`.
    fn console_command(&mut self, engine: &mut dyn GameEngineBridge) -> Result<bool, ServerError>;
    /// Build the current `PlayerState` for `client_num` to embed in an `svc_snapshot`.
    fn client_player_state(&self, client_num: i32) -> PlayerState;
    /// Collect current active `EntityState`s sorted by ascending entity number.
    fn snapshot_entities(&self) -> Vec<EntityState>;
    /// Collect current active entities paired with server visibility metadata (`SVF_*`, AABB
    /// bounds, client masks, and `snapshotCallback` flag) sorted by ascending entity number.
    fn snapshot_entities_with_meta(&self) -> Vec<SnapshotEntityEntry> {
        self.snapshot_entities()
            .into_iter()
            .map(|entity| {
                let origin = entity.pos.tr_base;
                SnapshotEntityEntry {
                    entity,
                    sv_flags: 0,
                    single_client: 0,
                    client_mask: 0,
                    absmin: origin,
                    absmax: origin,
                    snapshot_callback: false,
                }
            })
            .collect()
    }
    /// `GAME_SNAPSHOT_CALLBACK` / `GAME_SNAPSHOT_CALLBACK_EXT`: ask the game module whether
    /// `entity_num` should be included in `client_num`'s snapshot.
    fn snapshot_callback(
        &mut self,
        _entity_num: i32,
        _client_num: i32,
        _engine: &mut dyn GameEngineBridge,
    ) -> bool {
        true
    }
    /// Extended snapshot callback passing both `view_client_num` (`ps.client_num`) and
    /// `real_client_num` (receiving client slot) for ET:Legacy `GAME_SNAPSHOT_CALLBACK_EXT`.
    fn snapshot_callback_ext(
        &mut self,
        entity_num: i32,
        view_client_num: i32,
        _real_client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        self.snapshot_callback(entity_num, view_client_num, engine)
    }
    /// Return any per-client visibility bitmask set via `G_SNAPSHOT_SETCLIENTMASK` for the
    /// current frame (`0` if unset).
    fn snapshot_client_mask(&self, _client_num: i32) -> u64 {
        0
    }
    /// Write a client's measured ping in milliseconds into `playerState_t::ping` (`SV_UpdatePing`).
    fn set_client_ping(&mut self, _client_num: i32, _ping_ms: i32) {}
    /// Collect entities visible to `client_num` at `observer_origin`, honoring server visibility
    /// flags (`SVF_BROADCAST`, `SVF_SINGLECLIENT`, `SVF_NOTSINGLECLIENT`, `SVF_CLIENTMASK`) and
    /// PVS/area checks.
    fn snapshot_entities_for_client(
        &self,
        client_num: i32,
        observer_origin: Vec3,
        world: &dyn CollisionWorld,
    ) -> Vec<EntityState> {
        self.snapshot_entities()
            .into_iter()
            .filter(|e| e.number != client_num && world.in_pvs(observer_origin, e.pos.tr_base))
            .collect()
    }
    /// Export tracked entities (with team, player/vehicle flags, bounds, and exposed vehicle
    /// occupants) for [`crate::interest::SpatialGrid`] and LOS interest management (#71).
    fn tracked_entities(&self) -> Vec<TrackedEntity> {
        Vec::new()
    }
    /// Export spatial sound events emitted on the most recent frame for LOS-aware coarse audio
    /// quantization (#71).
    fn last_sound_events(&self) -> Vec<VehicleSoundEvent> {
        Vec::new()
    }
    /// Drain server-observed combat events recorded since the last call so
    /// [`crate::DedicatedServer`] can feed [`crate::SuspicionTracker`] (#81).
    fn drain_combat_events(&mut self) -> Vec<HostCombatEvent> {
        Vec::new()
    }
    /// Export active drivable vehicle positions and seated client slots for server-side
    /// [`crate::world_bounds::WorldBoundsTracker`] enforcement (#150).
    fn bounds_vehicle_observations(&self) -> Vec<BoundsVehicleObservation> {
        Vec::new()
    }
    /// Enforce an out-of-bounds lethal kill on `client_num` (#150).
    ///
    /// Returns `true` when the host handled the kill directly; `false` instructs
    /// [`crate::DedicatedServer`] to issue a `kill` client command (for C `qagame`).
    fn enforce_out_of_bounds_kill(
        &mut self,
        _client_num: i32,
        _level_time: i32,
        _engine: &mut dyn GameEngineBridge,
    ) -> bool {
        false
    }
    /// Eject occupants and destroy/respawn an out-of-bounds drivable vehicle (#150).
    fn enforce_out_of_bounds_vehicle(
        &mut self,
        _vehicle_id: i32,
        _level_time: i32,
        _engine: &mut dyn GameEngineBridge,
    ) -> bool {
        false
    }
    /// Export live drivable vehicle snapshots for multi-crew bot AI (#160).
    fn bot_vehicle_snapshots(
        &self,
        _is_human_client: &dyn Fn(i32) -> bool,
    ) -> Vec<crate::bots::BotVehicleSnapshot> {
        Vec::new()
    }
    /// Export active `WP_SMOKE_BOMB` occlusion spheres for bot perception (#157).
    fn bot_smoke_clouds(&self) -> Vec<crate::bots::SmokeCloud> {
        Vec::new()
    }
    /// Export active explosive/strike world hazards for bot evasion (#157).
    fn bot_world_hazards(&self) -> Vec<crate::bots::WorldHazard> {
        Vec::new()
    }
    /// Export dropped health/ammo supply packs for bot sustain detours (#158).
    fn bot_world_pickups(&self) -> Vec<crate::bots::WorldPickup> {
        Vec::new()
    }
    /// Return a player's active vehicle seat binding for multi-crew bot AI (#160).
    fn bot_player_seat(&self, _client_num: i32) -> Option<etgold_net::PlayerVehicleSeat> {
        None
    }
    /// Count active landmines owned by `team` for Engineer `team_maxLandmines` capping (#158).
    fn bot_team_active_landmines(&self, _team: EntityTeam) -> usize {
        0
    }
    /// Export currently armed dynamite charges for Engineer defuse / guard AI (#158, #162).
    fn bot_armed_dynamite(&self) -> Vec<crate::bots::ArmedDynamite> {
        Vec::new()
    }
    /// Export `.egw` map objectives engineers can build or destroy now (S2).
    fn bot_map_objectives(&self) -> Vec<crate::objectives::BotMapObjective> {
        Vec::new()
    }
}

/// Platform filename for the native ET / ET:Legacy `qagame` shared library.
#[must_use]
pub const fn qagame_library_name() -> &'static str {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "qagame.mp.x86_64.so"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "qagame.mp.aarch64.so"
    }
    #[cfg(all(
        target_os = "linux",
        not(any(target_arch = "x86_64", target_arch = "aarch64"))
    ))]
    {
        "qagame.mp.i386.so"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "qagame_mp_x64.dll"
    }
    #[cfg(all(target_os = "windows", not(target_arch = "x86_64")))]
    {
        "qagame_mp_x86.dll"
    }
    #[cfg(target_os = "macos")]
    {
        "qagame.mp.mac.dylib"
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        "qagame.mp.so"
    }
}

/// Ordered candidate relative paths for the native W:ET / ET:Legacy `qagame` shared library on
/// the current platform (including `qagame_mac` and `.bundle` layouts on macOS).
#[must_use]
pub const fn qagame_library_candidates() -> &'static [&'static str] {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        &["qagame.mp.x86_64.so"]
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        &["qagame.mp.aarch64.so"]
    }
    #[cfg(all(
        target_os = "linux",
        not(any(target_arch = "x86_64", target_arch = "aarch64"))
    ))]
    {
        &["qagame.mp.i386.so"]
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        &["qagame_mp_x64.dll"]
    }
    #[cfg(all(target_os = "windows", not(target_arch = "x86_64")))]
    {
        &["qagame_mp_x86.dll"]
    }
    #[cfg(target_os = "macos")]
    {
        &[
            "qagame_mac",
            "qagame_mac.bundle/Contents/MacOS/qagame_mac",
            "qagame.mp.mac.dylib",
        ]
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        &["qagame.mp.so"]
    }
}

/// True C variadic syscall function pointer signature supplied to `qagame`'s `dllEntry`.
///
/// Matches id Tech 3 / W:ET / ET:Legacy `intptr_t (QDECL *syscall)(intptr_t arg, ...)`.
pub type SyscallFn = unsafe extern "C" fn(isize, ...) -> isize;

type DllEntryFn = unsafe extern "C" fn(SyscallFn);
type VmMainFn = unsafe extern "C" fn(
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
    c_int,
) -> isize;

unsafe extern "C" {
    /// True C variadic syscall trampoline compiled from `src/qagame_trampoline.c`.
    pub fn etgold_qagame_syscall(cmd: isize, ...) -> isize;

    /// Guarded `vmMain` invocation wrapper compiled from `src/qagame_trampoline.c` using a
    /// thread-local `sigsetjmp`/`setjmp` frame stack so `G_ERROR` unwinds cleanly without
    /// returning into `[[noreturn]]` C code.
    ///
    /// Returns `1` on normal completion (writing the return value to `*out_result`) or `0` if
    /// `G_ERROR` unwound via `longjmp` (or arguments / nesting depth were invalid).
    fn etgold_vm_call_guarded(
        vm_main: VmMainFn,
        cmd: c_int,
        args: *const c_int,
        out_result: *mut isize,
    ) -> c_int;
}

/// Stored `G_LOCATE_GAME_DATA` shared entity table pointers for a loaded `qagame` module.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocatedGameData {
    pub gentities: usize,
    pub num_gentities: usize,
    pub gentity_size: usize,
    pub clients: usize,
    pub client_size: usize,
}

/// C-compatible `pc_token_t` (1048 bytes) returned by `BOTLIB_PC_READ_TOKEN`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CPcToken {
    pub token_type: i32,
    pub subtype: i32,
    pub intvalue: i32,
    pub floatvalue: f32,
    pub string: [u8; 1024],
    pub line: i32,
    pub linescrossed: i32,
}

impl Default for CPcToken {
    fn default() -> Self {
        Self {
            token_type: 0,
            subtype: 0,
            intvalue: 0,
            floatvalue: 0.0,
            string: [0; 1024],
            line: 0,
            linescrossed: 0,
        }
    }
}

#[derive(Debug, Clone)]
struct PcTokenEntry {
    token_type: i32,
    subtype: i32,
    intvalue: i32,
    floatvalue: f32,
    text: String,
    line: i32,
}

#[derive(Debug)]
struct PcSource {
    filename: String,
    tokens: Vec<PcTokenEntry>,
    cursor: usize,
    last_line: i32,
}

#[derive(Debug, Default)]
struct PcSourceTable {
    sources: HashMap<i32, PcSource>,
    next_handle: i32,
}

/// Canonical id Tech 3 / W:ET BotLib preprocessor token types and punctuation subtypes
/// (`src/botlib/l_script.h`).
#[allow(missing_docs, dead_code)]
pub mod pc_token {
    pub const TT_STRING: i32 = 1;
    pub const TT_LITERAL: i32 = 2;
    pub const TT_NUMBER: i32 = 3;
    pub const TT_NAME: i32 = 4;
    pub const TT_PUNCTUATION: i32 = 5;

    pub const TT_DECIMAL: i32 = 0x0008;
    pub const TT_HEX: i32 = 0x0100;
    pub const TT_OCTAL: i32 = 0x0200;
    pub const TT_BINARY: i32 = 0x0400;
    pub const TT_FLOAT: i32 = 0x0800;
    pub const TT_INTEGER: i32 = 0x1000;
    pub const TT_LONG: i32 = 0x2000;
    pub const TT_UNSIGNED: i32 = 0x4000;

    pub const P_RSHIFT_ASSIGN: i32 = 1;
    pub const P_LSHIFT_ASSIGN: i32 = 2;
    pub const P_PARMS: i32 = 3;
    pub const P_PRECOMPMERGE: i32 = 4;
    pub const P_LOGIC_AND: i32 = 5;
    pub const P_LOGIC_OR: i32 = 6;
    pub const P_LOGIC_GEQ: i32 = 7;
    pub const P_LOGIC_LEQ: i32 = 8;
    pub const P_LOGIC_EQ: i32 = 9;
    pub const P_LOGIC_UNEQ: i32 = 10;
    pub const P_MUL_ASSIGN: i32 = 11;
    pub const P_DIV_ASSIGN: i32 = 12;
    pub const P_MOD_ASSIGN: i32 = 13;
    pub const P_ADD_ASSIGN: i32 = 14;
    pub const P_SUB_ASSIGN: i32 = 15;
    pub const P_INC: i32 = 16;
    pub const P_DEC: i32 = 17;
    pub const P_BIN_AND_ASSIGN: i32 = 18;
    pub const P_BIN_OR_ASSIGN: i32 = 19;
    pub const P_BIN_XOR_ASSIGN: i32 = 20;
    pub const P_RSHIFT: i32 = 21;
    pub const P_LSHIFT: i32 = 22;
    pub const P_POINTERREF: i32 = 23;
    pub const P_CPP1: i32 = 24;
    pub const P_CPP2: i32 = 25;
    pub const P_MUL: i32 = 26;
    pub const P_DIV: i32 = 27;
    pub const P_MOD: i32 = 28;
    pub const P_ADD: i32 = 29;
    pub const P_SUB: i32 = 30;
    pub const P_ASSIGN: i32 = 31;
    pub const P_BIN_AND: i32 = 32;
    pub const P_BIN_OR: i32 = 33;
    pub const P_BIN_XOR: i32 = 34;
    pub const P_BIN_NOT: i32 = 35;
    pub const P_LOGIC_NOT: i32 = 36;
    pub const P_LOGIC_GREATER: i32 = 37;
    pub const P_LOGIC_LESS: i32 = 38;
    pub const P_REF: i32 = 39;
    pub const P_COMMA: i32 = 40;
    pub const P_SEMICOLON: i32 = 41;
    pub const P_COLON: i32 = 42;
    pub const P_QUESTIONMARK: i32 = 43;
    pub const P_PARENTHESESOPEN: i32 = 44;
    pub const P_PARENTHESESCLOSE: i32 = 45;
    pub const P_BRACEOPEN: i32 = 46;
    pub const P_BRACECLOSE: i32 = 47;
    pub const P_SQBRACKETOPEN: i32 = 48;
    pub const P_SQBRACKETCLOSE: i32 = 49;
    pub const P_BACKSLASH: i32 = 50;
    pub const P_PRECOMP: i32 = 51;
    pub const P_DOLLAR: i32 = 52;
}

const PC_MAX_INCLUDE_DEPTH: usize = 16;
const PC_MAX_MACRO_DEPTH: usize = 16;
const PC_MAX_TOKENS: usize = 262_144;

impl PcSourceTable {
    fn load_with_includes<F>(
        &mut self,
        filename: String,
        content: &str,
        read_include: &mut F,
    ) -> i32
    where
        F: FnMut(&str) -> Option<String>,
    {
        let tokens = preprocess_and_tokenize_pc_source(&filename, content, read_include);
        self.next_handle = self.next_handle.wrapping_add(1).max(1);
        let handle = self.next_handle;
        self.sources.insert(
            handle,
            PcSource {
                filename,
                tokens,
                cursor: 0,
                last_line: 1,
            },
        );
        handle
    }

    fn free(&mut self, handle: i32) -> i32 {
        i32::from(self.sources.remove(&handle).is_some())
    }

    fn read_token(&mut self, handle: i32) -> Option<CPcToken> {
        let src = self.sources.get_mut(&handle)?;
        let tok = src.tokens.get(src.cursor)?;
        src.cursor += 1;
        let linescrossed = (tok.line - src.last_line).max(0);
        src.last_line = tok.line;
        let mut out = CPcToken {
            token_type: tok.token_type,
            subtype: tok.subtype,
            intvalue: tok.intvalue,
            floatvalue: tok.floatvalue,
            string: [0; 1024],
            line: tok.line,
            linescrossed,
        };
        let bytes = tok.text.as_bytes();
        let copy_len = bytes.len().min(1023);
        out.string[..copy_len].copy_from_slice(&bytes[..copy_len]);
        Some(out)
    }

    fn unread_token(&mut self, handle: i32) -> i32 {
        if let Some(src) = self.sources.get_mut(&handle)
            && src.cursor > 0
        {
            src.cursor -= 1;
            return 1;
        }
        0
    }

    fn file_and_line(&self, handle: i32) -> Option<(&str, i32)> {
        let src = self.sources.get(&handle)?;
        Some((src.filename.as_str(), src.last_line))
    }

    fn clear(&mut self) {
        self.sources.clear();
        self.next_handle = 0;
    }
}

#[derive(Debug, Clone, Copy)]
struct PcCondFrame {
    parent_active: bool,
    branch_taken: bool,
    active: bool,
    seen_else: bool,
}

#[inline]
fn pc_cond_is_active(stack: &[PcCondFrame]) -> bool {
    stack.last().is_none_or(|f| f.active)
}

#[cfg(test)]
fn tokenize_pc_source(input: &str) -> Vec<PcTokenEntry> {
    preprocess_and_tokenize_pc_source("", input, &mut |_| None)
}

fn preprocess_and_tokenize_pc_source<F>(
    filename: &str,
    input: &str,
    read_include: &mut F,
) -> Vec<PcTokenEntry>
where
    F: FnMut(&str) -> Option<String>,
{
    let mut defines: HashMap<String, Vec<PcTokenEntry>> = HashMap::new();
    let mut out = Vec::new();
    preprocess_pc_file(filename, input, 0, &mut defines, read_include, &mut out);
    out
}

fn read_pc_directive_line(bytes: &[u8], i: &mut usize, line: &mut i32) -> String {
    let len = bytes.len();
    let mut out = String::new();
    while *i < len {
        let b = bytes[*i];
        if b == b'\n' {
            *i += 1;
            *line += 1;
            break;
        }
        if b == b'\r' {
            *i += 1;
            continue;
        }
        // Backslash line continuation (`\` + `\n` or `\` + `\r\n`).
        if b == b'\\' {
            if *i + 1 < len && bytes[*i + 1] == b'\n' {
                *i += 2;
                *line += 1;
                out.push(' ');
                continue;
            }
            if *i + 2 < len && bytes[*i + 1] == b'\r' && bytes[*i + 2] == b'\n' {
                *i += 3;
                *line += 1;
                out.push(' ');
                continue;
            }
        }
        // Preserve quoted string contents verbatim so `//` inside `"..."` is not stripped.
        if b == b'"' {
            out.push('"');
            *i += 1;
            while *i < len && bytes[*i] != b'\n' {
                let ch = bytes[*i];
                out.push(ch as char);
                *i += 1;
                if ch == b'\\' && *i < len && bytes[*i] != b'\n' {
                    out.push(bytes[*i] as char);
                    *i += 1;
                } else if ch == b'"' {
                    break;
                }
            }
            continue;
        }
        // Line comment `//` ends directive content at the newline.
        if b == b'/' && *i + 1 < len && bytes[*i + 1] == b'/' {
            *i += 2;
            while *i < len && bytes[*i] != b'\n' {
                *i += 1;
            }
            continue;
        }
        // Block comment `/* ... */` inside a directive line.
        if b == b'/' && *i + 1 < len && bytes[*i + 1] == b'*' {
            *i += 2;
            while *i + 1 < len && !(bytes[*i] == b'*' && bytes[*i + 1] == b'/') {
                if bytes[*i] == b'\n' {
                    *line += 1;
                }
                *i += 1;
            }
            *i = (*i + 2).min(len);
            out.push(' ');
            continue;
        }
        out.push(b as char);
        *i += 1;
    }
    out
}

fn split_first_ident(input: &str) -> Option<(&str, &str)> {
    let trimmed = input.trim_start();
    let bytes = trimmed.as_bytes();
    let first = *bytes.first()?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let mut end = 1usize;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }
    Some((&trimmed[..end], &trimmed[end..]))
}

fn parse_include_path(rest: &str) -> Option<String> {
    let trimmed = rest.trim();
    if let Some(after_quote) = trimmed.strip_prefix('"') {
        let end = after_quote.find('"')?;
        let path = after_quote[..end].trim();
        return (!path.is_empty()).then(|| path.to_owned());
    }
    if let Some(after_lt) = trimmed.strip_prefix('<') {
        let end = after_lt.find('>')?;
        let path = after_lt[..end].trim();
        return (!path.is_empty()).then(|| path.to_owned());
    }
    None
}

fn eval_pc_if_expr(expr: &str, defines: &HashMap<String, Vec<PcTokenEntry>>) -> bool {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some(inner) = trimmed.strip_prefix('!') {
        return !eval_pc_if_expr(inner, defines);
    }
    if let Some(after_def) = trimmed.strip_prefix("defined") {
        let after = after_def.trim_start();
        let name = if let Some(paren) = after.strip_prefix('(') {
            paren.split_once(')').map_or("", |(n, _)| n.trim())
        } else {
            split_first_ident(after).map_or("", |(n, _)| n)
        };
        return !name.is_empty() && defines.contains_key(name);
    }
    let mut toks = Vec::new();
    lex_pc_raw_tokens(trimmed, 1, &mut toks);
    let Some(first) = toks.first() else {
        return false;
    };
    match first.token_type {
        pc_token::TT_NUMBER => first.intvalue != 0,
        pc_token::TT_NAME => defines.get(&first.text).is_some_and(|rep| {
            rep.first()
                .is_none_or(|tok| tok.token_type != pc_token::TT_NUMBER || tok.intvalue != 0)
        }),
        _ => false,
    }
}

fn match_pc_punctuation(bytes: &[u8]) -> Option<(&'static str, i32)> {
    const MULTI: &[(&[u8], &str, i32)] = &[
        (b">>=", ">>=", pc_token::P_RSHIFT_ASSIGN),
        (b"<<=", "<<=", pc_token::P_LSHIFT_ASSIGN),
        (b"...", "...", pc_token::P_PARMS),
        (b"##", "##", pc_token::P_PRECOMPMERGE),
        (b"&&", "&&", pc_token::P_LOGIC_AND),
        (b"||", "||", pc_token::P_LOGIC_OR),
        (b">=", ">=", pc_token::P_LOGIC_GEQ),
        (b"<=", "<=", pc_token::P_LOGIC_LEQ),
        (b"==", "==", pc_token::P_LOGIC_EQ),
        (b"!=", "!=", pc_token::P_LOGIC_UNEQ),
        (b"*=", "*=", pc_token::P_MUL_ASSIGN),
        (b"/=", "/=", pc_token::P_DIV_ASSIGN),
        (b"%=", "%=", pc_token::P_MOD_ASSIGN),
        (b"+=", "+=", pc_token::P_ADD_ASSIGN),
        (b"-=", "-=", pc_token::P_SUB_ASSIGN),
        (b"++", "++", pc_token::P_INC),
        (b"--", "--", pc_token::P_DEC),
        (b"&=", "&=", pc_token::P_BIN_AND_ASSIGN),
        (b"|=", "|=", pc_token::P_BIN_OR_ASSIGN),
        (b"^=", "^=", pc_token::P_BIN_XOR_ASSIGN),
        (b">>", ">>", pc_token::P_RSHIFT),
        (b"<<", "<<", pc_token::P_LSHIFT),
        (b"->", "->", pc_token::P_POINTERREF),
    ];
    for &(pat, text, subtype) in MULTI {
        if bytes.starts_with(pat) {
            return Some((text, subtype));
        }
    }
    let first = *bytes.first()?;
    let (text, subtype) = match first {
        b'*' => ("*", pc_token::P_MUL),
        b'/' => ("/", pc_token::P_DIV),
        b'%' => ("%", pc_token::P_MOD),
        b'+' => ("+", pc_token::P_ADD),
        b'-' => ("-", pc_token::P_SUB),
        b'=' => ("=", pc_token::P_ASSIGN),
        b'&' => ("&", pc_token::P_BIN_AND),
        b'|' => ("|", pc_token::P_BIN_OR),
        b'^' => ("^", pc_token::P_BIN_XOR),
        b'~' => ("~", pc_token::P_BIN_NOT),
        b'!' => ("!", pc_token::P_LOGIC_NOT),
        b'>' => (">", pc_token::P_LOGIC_GREATER),
        b'<' => ("<", pc_token::P_LOGIC_LESS),
        b'.' => (".", pc_token::P_REF),
        b',' => (",", pc_token::P_COMMA),
        b';' => (";", pc_token::P_SEMICOLON),
        b':' => (":", pc_token::P_COLON),
        b'?' => ("?", pc_token::P_QUESTIONMARK),
        b'(' => ("(", pc_token::P_PARENTHESESOPEN),
        b')' => (")", pc_token::P_PARENTHESESCLOSE),
        b'{' => ("{", pc_token::P_BRACEOPEN),
        b'}' => ("}", pc_token::P_BRACECLOSE),
        b'[' => ("[", pc_token::P_SQBRACKETOPEN),
        b']' => ("]", pc_token::P_SQBRACKETCLOSE),
        b'\\' => ("\\", pc_token::P_BACKSLASH),
        b'#' => ("#", pc_token::P_PRECOMP),
        b'$' => ("$", pc_token::P_DOLLAR),
        _ => return None,
    };
    Some((text, subtype))
}

fn lex_one_pc_token(bytes: &[u8], i: &mut usize, line: &mut i32) -> PcTokenEntry {
    let len = bytes.len();
    let b = bytes[*i];
    let start_line = *line;

    // Quoted string `"..."`
    if b == b'"' {
        *i += 1;
        let mut s = String::new();
        while *i < len && bytes[*i] != b'"' {
            if bytes[*i] == b'\\' && *i + 1 < len {
                *i += 1;
                match bytes[*i] {
                    b'n' => s.push('\n'),
                    b'r' => s.push('\r'),
                    b't' => s.push('\t'),
                    other => s.push(other as char),
                }
                *i += 1;
            } else {
                if bytes[*i] == b'\n' {
                    *line += 1;
                }
                s.push(bytes[*i] as char);
                *i += 1;
            }
        }
        if *i < len && bytes[*i] == b'"' {
            *i += 1;
        }
        return PcTokenEntry {
            token_type: pc_token::TT_STRING,
            subtype: s.len() as i32,
            intvalue: 0,
            floatvalue: 0.0,
            text: s,
            line: start_line,
        };
    }

    // Character literal `'a'`
    if b == b'\'' {
        *i += 1;
        let mut s = String::new();
        while *i < len && bytes[*i] != b'\'' {
            if bytes[*i] == b'\\' && *i + 1 < len {
                *i += 1;
                match bytes[*i] {
                    b'n' => s.push('\n'),
                    b'r' => s.push('\r'),
                    b't' => s.push('\t'),
                    other => s.push(other as char),
                }
                *i += 1;
            } else {
                if bytes[*i] == b'\n' {
                    *line += 1;
                }
                s.push(bytes[*i] as char);
                *i += 1;
            }
        }
        if *i < len && bytes[*i] == b'\'' {
            *i += 1;
        }
        let ch_val = s.bytes().next().map_or(0, i32::from);
        return PcTokenEntry {
            token_type: pc_token::TT_LITERAL,
            subtype: ch_val,
            intvalue: ch_val,
            floatvalue: ch_val as f32,
            text: s,
            line: start_line,
        };
    }

    // Hexadecimal integer `0x...` / `0X...`
    if b == b'0' && *i + 1 < len && (bytes[*i + 1] == b'x' || bytes[*i + 1] == b'X') {
        let start = *i;
        *i += 2;
        let digits_start = *i;
        while *i < len && bytes[*i].is_ascii_hexdigit() {
            *i += 1;
        }
        let digits_end = *i;
        let mut suffix_flags = 0i32;
        while *i < len {
            match bytes[*i] {
                b'u' | b'U' => {
                    suffix_flags |= pc_token::TT_UNSIGNED;
                    *i += 1;
                }
                b'l' | b'L' => {
                    suffix_flags |= pc_token::TT_LONG;
                    *i += 1;
                }
                _ => break,
            }
        }
        let digits = std::str::from_utf8(&bytes[digits_start..digits_end]).unwrap_or("");
        let val = u64::from_str_radix(digits, 16).unwrap_or(0);
        let intvalue = val as u32 as i32;
        let floatvalue = (val as u32) as f32;
        let text = String::from_utf8_lossy(&bytes[start..*i]).into_owned();
        return PcTokenEntry {
            token_type: pc_token::TT_NUMBER,
            subtype: pc_token::TT_HEX | pc_token::TT_INTEGER | suffix_flags,
            intvalue,
            floatvalue,
            text,
            line: start_line,
        };
    }

    // Binary integer `0b...` / `0B...`
    if b == b'0' && *i + 1 < len && (bytes[*i + 1] == b'b' || bytes[*i + 1] == b'B') {
        let start = *i;
        *i += 2;
        let digits_start = *i;
        while *i < len && matches!(bytes[*i], b'0' | b'1') {
            *i += 1;
        }
        let digits_end = *i;
        let mut suffix_flags = 0i32;
        while *i < len {
            match bytes[*i] {
                b'u' | b'U' => {
                    suffix_flags |= pc_token::TT_UNSIGNED;
                    *i += 1;
                }
                b'l' | b'L' => {
                    suffix_flags |= pc_token::TT_LONG;
                    *i += 1;
                }
                _ => break,
            }
        }
        let digits = std::str::from_utf8(&bytes[digits_start..digits_end]).unwrap_or("");
        let val = u64::from_str_radix(digits, 2).unwrap_or(0);
        let intvalue = val as u32 as i32;
        let floatvalue = (val as u32) as f32;
        let text = String::from_utf8_lossy(&bytes[start..*i]).into_owned();
        return PcTokenEntry {
            token_type: pc_token::TT_NUMBER,
            subtype: pc_token::TT_BINARY | pc_token::TT_INTEGER | suffix_flags,
            intvalue,
            floatvalue,
            text,
            line: start_line,
        };
    }

    // Decimal, octal, or floating-point number
    if b.is_ascii_digit() || (b == b'.' && *i + 1 < len && bytes[*i + 1].is_ascii_digit()) {
        let start = *i;
        let mut is_float = false;
        if b == b'.' {
            is_float = true;
            *i += 1;
            while *i < len && bytes[*i].is_ascii_digit() {
                *i += 1;
            }
        } else {
            while *i < len && bytes[*i].is_ascii_digit() {
                *i += 1;
            }
            if *i < len && bytes[*i] == b'.' {
                is_float = true;
                *i += 1;
                while *i < len && bytes[*i].is_ascii_digit() {
                    *i += 1;
                }
            }
        }
        // Optional scientific exponent `e[+-]?digits`
        if *i < len && (bytes[*i] == b'e' || bytes[*i] == b'E') {
            let mut exp_i = *i + 1;
            if exp_i < len && (bytes[exp_i] == b'+' || bytes[exp_i] == b'-') {
                exp_i += 1;
            }
            if exp_i < len && bytes[exp_i].is_ascii_digit() {
                is_float = true;
                *i = exp_i;
                while *i < len && bytes[*i].is_ascii_digit() {
                    *i += 1;
                }
            }
        }
        let num_end = *i;
        let mut suffix_flags = 0i32;
        if is_float {
            if *i < len && (bytes[*i] == b'f' || bytes[*i] == b'F') {
                *i += 1;
            }
        } else {
            while *i < len {
                match bytes[*i] {
                    b'u' | b'U' => {
                        suffix_flags |= pc_token::TT_UNSIGNED;
                        *i += 1;
                    }
                    b'l' | b'L' => {
                        suffix_flags |= pc_token::TT_LONG;
                        *i += 1;
                    }
                    b'f' | b'F' => {
                        is_float = true;
                        *i += 1;
                        break;
                    }
                    _ => break,
                }
            }
        }
        let text = String::from_utf8_lossy(&bytes[start..*i]).into_owned();
        let num_str = std::str::from_utf8(&bytes[start..num_end]).unwrap_or("0");
        let (subtype, intvalue, floatvalue) = if is_float {
            let f = num_str.parse::<f32>().unwrap_or(0.0);
            (pc_token::TT_DECIMAL | pc_token::TT_FLOAT, f as i32, f)
        } else if num_str.len() > 1
            && num_str.starts_with('0')
            && num_str.bytes().all(|d| matches!(d, b'0'..=b'7'))
        {
            let val = u64::from_str_radix(num_str, 8).unwrap_or(0);
            (
                pc_token::TT_OCTAL | pc_token::TT_INTEGER | suffix_flags,
                val as u32 as i32,
                (val as u32) as f32,
            )
        } else {
            let val = num_str.parse::<i64>().unwrap_or(0);
            (
                pc_token::TT_DECIMAL | pc_token::TT_INTEGER | suffix_flags,
                val as i32,
                val as f32,
            )
        };
        return PcTokenEntry {
            token_type: pc_token::TT_NUMBER,
            subtype,
            intvalue,
            floatvalue,
            text,
            line: start_line,
        };
    }

    // Identifier / name
    if b.is_ascii_alphabetic() || b == b'_' {
        let start = *i;
        *i += 1;
        while *i < len && (bytes[*i].is_ascii_alphanumeric() || bytes[*i] == b'_') {
            *i += 1;
        }
        let text = String::from_utf8_lossy(&bytes[start..*i]).into_owned();
        return PcTokenEntry {
            token_type: pc_token::TT_NAME,
            subtype: text.len() as i32,
            intvalue: 0,
            floatvalue: 0.0,
            text,
            line: start_line,
        };
    }

    // Punctuation (multi-character or single-character with id Tech 3 `P_*` subtypes)
    if let Some((text, subtype)) = match_pc_punctuation(&bytes[*i..]) {
        *i += text.len();
        return PcTokenEntry {
            token_type: pc_token::TT_PUNCTUATION,
            subtype,
            intvalue: 0,
            floatvalue: 0.0,
            text: text.to_owned(),
            line: start_line,
        };
    }

    *i += 1;
    PcTokenEntry {
        token_type: pc_token::TT_PUNCTUATION,
        subtype: i32::from(b),
        intvalue: 0,
        floatvalue: 0.0,
        text: (b as char).to_string(),
        line: start_line,
    }
}

fn lex_pc_raw_tokens(input: &str, start_line: i32, out: &mut Vec<PcTokenEntry>) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut line = start_line;
    while i < len {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        out.push(lex_one_pc_token(bytes, &mut i, &mut line));
    }
}

fn emit_pc_token_with_macros(
    tok: PcTokenEntry,
    line: i32,
    defines: &HashMap<String, Vec<PcTokenEntry>>,
    expanding: &mut Vec<String>,
    out: &mut Vec<PcTokenEntry>,
) {
    if out.len() >= PC_MAX_TOKENS {
        return;
    }
    if tok.token_type == pc_token::TT_NAME
        && expanding.len() < PC_MAX_MACRO_DEPTH
        && !expanding.iter().any(|n| n == &tok.text)
        && let Some(replacement) = defines.get(&tok.text)
    {
        expanding.push(tok.text);
        for rep in replacement {
            let mut rep_tok = rep.clone();
            rep_tok.line = line;
            emit_pc_token_with_macros(rep_tok, line, defines, expanding, out);
        }
        expanding.pop();
        return;
    }
    out.push(tok);
}

fn preprocess_pc_file<F>(
    current_file: &str,
    input: &str,
    depth: usize,
    defines: &mut HashMap<String, Vec<PcTokenEntry>>,
    read_include: &mut F,
    out: &mut Vec<PcTokenEntry>,
) where
    F: FnMut(&str) -> Option<String>,
{
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut line = 1i32;
    let mut at_line_start = true;
    let mut cond_stack: Vec<PcCondFrame> = Vec::new();
    let mut expanding: Vec<String> = Vec::new();

    while i < len && out.len() < PC_MAX_TOKENS {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            at_line_start = true;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment `//`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment `/* ... */`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }

        // Preprocessor directive at logical line start (`#include`, `#define`, `#undef`,
        // `#ifdef`, `#ifndef`, `#if`, `#elif`, `#else`, `#endif`).
        if at_line_start && b == b'#' {
            let dir_line = line;
            i += 1;
            let raw_dir = read_pc_directive_line(bytes, &mut i, &mut line);
            at_line_start = true;
            let Some((directive, rest)) = split_first_ident(&raw_dir) else {
                continue;
            };
            match directive {
                "ifdef" => {
                    let parent_active = pc_cond_is_active(&cond_stack);
                    let cond =
                        split_first_ident(rest).is_some_and(|(name, _)| defines.contains_key(name));
                    let active = parent_active && cond;
                    cond_stack.push(PcCondFrame {
                        parent_active,
                        branch_taken: active,
                        active,
                        seen_else: false,
                    });
                }
                "ifndef" => {
                    let parent_active = pc_cond_is_active(&cond_stack);
                    let cond = split_first_ident(rest)
                        .is_some_and(|(name, _)| !defines.contains_key(name));
                    let active = parent_active && cond;
                    cond_stack.push(PcCondFrame {
                        parent_active,
                        branch_taken: active,
                        active,
                        seen_else: false,
                    });
                }
                "if" => {
                    let parent_active = pc_cond_is_active(&cond_stack);
                    let active = parent_active && eval_pc_if_expr(rest, defines);
                    cond_stack.push(PcCondFrame {
                        parent_active,
                        branch_taken: active,
                        active,
                        seen_else: false,
                    });
                }
                "elif" => {
                    if let Some(frame) = cond_stack.last_mut()
                        && !frame.seen_else
                    {
                        if frame.parent_active
                            && !frame.branch_taken
                            && eval_pc_if_expr(rest, defines)
                        {
                            frame.active = true;
                            frame.branch_taken = true;
                        } else {
                            frame.active = false;
                        }
                    }
                }
                "else" => {
                    if let Some(frame) = cond_stack.last_mut()
                        && !frame.seen_else
                    {
                        frame.seen_else = true;
                        frame.active = frame.parent_active && !frame.branch_taken;
                        frame.branch_taken = true;
                    }
                }
                "endif" => {
                    cond_stack.pop();
                }
                "define" if pc_cond_is_active(&cond_stack) => {
                    if let Some((name, body)) = split_first_ident(rest) {
                        let mut body_tokens = Vec::new();
                        lex_pc_raw_tokens(body, dir_line, &mut body_tokens);
                        defines.insert(name.to_owned(), body_tokens);
                    }
                }
                "undef" if pc_cond_is_active(&cond_stack) => {
                    if let Some((name, _)) = split_first_ident(rest) {
                        defines.remove(name);
                    }
                }
                "include" if pc_cond_is_active(&cond_stack) => {
                    if depth < PC_MAX_INCLUDE_DEPTH
                        && let Some(inc_name) = parse_include_path(rest)
                    {
                        let loaded = read_include(&inc_name).or_else(|| {
                            let dir = current_file.rsplit_once('/').map_or("", |(d, _)| d);
                            if dir.is_empty() {
                                None
                            } else {
                                read_include(&format!("{dir}/{inc_name}"))
                            }
                        });
                        if let Some(inc_content) = loaded {
                            preprocess_pc_file(
                                &inc_name,
                                &inc_content,
                                depth + 1,
                                defines,
                                read_include,
                                out,
                            );
                        }
                    }
                }
                _ => {}
            }
            continue;
        }

        if !pc_cond_is_active(&cond_stack) {
            at_line_start = false;
            if b == b'"' || b == b'\'' {
                let quote = b;
                i += 1;
                while i < len && bytes[i] != quote {
                    if bytes[i] == b'\\' && i + 1 < len {
                        i += 2;
                    } else {
                        if bytes[i] == b'\n' {
                            line += 1;
                        }
                        i += 1;
                    }
                }
                if i < len && bytes[i] == quote {
                    i += 1;
                }
            } else {
                i += 1;
            }
            continue;
        }

        at_line_start = false;
        let tok_line = line;
        let tok = lex_one_pc_token(bytes, &mut i, &mut line);
        emit_pc_token_with_macros(tok, tok_line, defines, &mut expanding, out);
    }
}

/// W:ET / ET:Legacy `SVF_CAPSULE` (`entityShared_t::svFlags`, `src/qcommon/q_shared.h`).
const SVF_CAPSULE: i32 = 0x0000_0200;

/// Per-[`NativeGameHost`] mutable syscall state scoped to a single host instance so multiple
/// hosts on the same thread never leak `LocatedGameData`, `PcSourceTable`, or cached entity areas.
#[derive(Debug, Default)]
struct NativeHostContext {
    located: LocatedGameData,
    pc_sources: PcSourceTable,
    entity_areas: HashMap<i32, (i32, i32)>,
    linked_entities: BTreeSet<i32>,
    snapshot_callback_ext: bool,
    entity_client_masks: HashMap<i32, u64>,
    entities_in_box_scratch: Vec<i32>,
}

impl NativeHostContext {
    fn reset(&mut self) {
        self.located = LocatedGameData::default();
        self.pc_sources.clear();
        self.entity_areas.clear();
        self.linked_entities.clear();
        self.snapshot_callback_ext = false;
        self.entity_client_masks.clear();
        self.entities_in_box_scratch.clear();
    }

    const fn has_located_entities(&self) -> bool {
        self.located.gentities != 0
            && self.located.gentity_size >= std::mem::size_of::<CSharedEntity>()
            && self.located.num_gentities > 0
    }
}

#[derive(Clone, Copy)]
struct ActiveCallContext {
    engine: *mut (dyn GameEngineBridge + 'static),
    host: *mut NativeHostContext,
}

thread_local! {
    static ACTIVE_CALL_CONTEXT: RefCell<Option<ActiveCallContext>> =
        const { RefCell::new(None) };
}

struct ActiveCallGuard {
    prev: Option<ActiveCallContext>,
}

impl ActiveCallGuard {
    /// Install `engine` and `host` as the scoped thread-local syscall context for the duration of
    /// a single `vmMain` call, restoring any previous context automatically on drop.
    fn install(engine: &mut dyn GameEngineBridge, host: &mut NativeHostContext) -> Self {
        let raw_engine: *mut dyn GameEngineBridge = engine;
        // Erase lifetime strictly while this guard is live on the current thread stack; `Drop`
        // unconditionally restores the TLS slot before `engine` or `host` can be moved or dropped.
        // SAFETY: `transmute` only erases the trait-object lifetime while `ActiveCallGuard` keeps
        // `engine` borrowed on the stack and restores TLS in `Drop`.
        let static_engine: *mut (dyn GameEngineBridge + 'static) =
            unsafe { std::mem::transmute(raw_engine) };
        let ctx = ActiveCallContext {
            engine: static_engine,
            host: std::ptr::from_mut(host),
        };
        let prev = ACTIVE_CALL_CONTEXT.with(|cell| cell.borrow_mut().replace(ctx));
        Self { prev }
    }
}

impl Drop for ActiveCallGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        ACTIVE_CALL_CONTEXT.with(|cell| {
            *cell.borrow_mut() = prev;
        });
    }
}

/// Safely borrow raw C string bytes from a game-module pointer, scanning at most `max_len` bytes
/// before stopping (never performs an unbounded `strlen` / `CStr::from_ptr`).
///
/// # Safety
/// `ptr` must either be null or point to readable memory valid for lifetime `'a` up to the first
/// NUL byte or `max_len` bytes, whichever comes first.
unsafe fn read_c_bytes<'a>(ptr: isize, max_len: usize) -> &'a [u8] {
    if ptr == 0 || max_len == 0 {
        return &[];
    }
    let base = ptr as *const u8;
    let mut len = 0usize;
    while len < max_len {
        // SAFETY: Caller guarantees `base` is readable up to the first NUL byte or `max_len`
        // bytes, whichever comes first.
        let byte = unsafe { *base.add(len) };
        if byte == 0 {
            break;
        }
        len += 1;
    }
    // SAFETY: All `len` bytes starting at `base` were verified readable and non-NUL above and
    // remain valid for `'a`.
    unsafe { std::slice::from_raw_parts(base, len) }
}

/// Safely read a bounded C NUL-terminated string from a game-module pointer, borrowing zero-copy
/// when the bytes are valid UTF-8 and decoding legacy Latin-1 / Windows-1252 bytes via
/// [`etgold_vfs::decode_et_wire_text`].
///
/// # Safety
/// `ptr` must either be null or point to readable memory valid for lifetime `'a` up to the first
/// NUL byte or `max_len` bytes, whichever comes first.
unsafe fn read_c_str<'a>(ptr: isize, max_len: usize) -> Cow<'a, str> {
    // SAFETY: Caller upholds the bounded readable C string precondition of `read_c_bytes`.
    let bytes = unsafe { read_c_bytes(ptr, max_len) };
    etgold_vfs::decode_et_wire_text(bytes)
}

/// Safely copy a Rust string into a game-module output buffer of `buf_size` bytes with trailing NUL.
///
/// # Safety
/// `dst` must be null or point to a writable buffer of at least `buf_size` bytes.
unsafe fn write_c_str(dst: isize, buf_size: usize, text: &str) {
    if dst == 0 || buf_size == 0 {
        return;
    }
    let out = dst as *mut u8;
    let bytes = text.as_bytes();
    let copy_len = bytes.len().min(buf_size - 1);
    // SAFETY: Caller guarantees `dst` has at least `buf_size` writable bytes and `copy_len < buf_size`.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, copy_len);
        *out.add(copy_len) = 0;
    }
}

/// Validate that `raw` is a non-null, properly aligned `*const T`.
#[inline]
fn aligned_const_ptr<T>(raw: isize) -> Option<*const T> {
    if raw == 0 {
        return None;
    }
    let ptr = raw as *const T;
    ptr.is_aligned().then_some(ptr)
}

/// Validate that `raw` is a non-null, properly aligned `*mut T`.
#[inline]
fn aligned_mut_ptr<T>(raw: isize) -> Option<*mut T> {
    if raw == 0 {
        return None;
    }
    let ptr = raw as *mut T;
    ptr.is_aligned().then_some(ptr)
}

/// Compute a validated, aligned pointer to element `idx` in a stride-indexed C array.
///
/// Returns `None` if `base == 0`, `stride < size_of::<T>()`, `idx * stride` or `base + offset`
/// overflows `usize`, or the resulting address is not aligned to `align_of::<T>()`.
#[inline]
fn validated_strided_ptr<T>(base: usize, stride: usize, idx: usize) -> Option<*const T> {
    if base == 0 || stride < std::mem::size_of::<T>() {
        return None;
    }
    let offset = idx.checked_mul(stride)?;
    let addr = base.checked_add(offset)?;
    let ptr = addr as *const T;
    if ptr.is_null() || !ptr.is_aligned() {
        return None;
    }
    Some(ptr)
}

/// Compute a validated, aligned mutable pointer to element `idx` in a stride-indexed C array.
#[inline]
fn validated_strided_mut_ptr<T>(base: usize, stride: usize, idx: usize) -> Option<*mut T> {
    validated_strided_ptr::<T>(base, stride, idx).map(<*const T>::cast_mut)
}

/// Decode an id Tech 3 VM float-as-int syscall argument (`_vmf`).
#[inline]
fn vmf(raw: isize) -> f32 {
    f32::from_bits(raw as u32)
}

/// Encode an `f32` return value using id Tech 3's `FloatAsInt` convention.
#[inline]
fn float_as_int(value: f32) -> isize {
    (value.to_bits() as i32) as isize
}

/// Safely read an optional `const vec3_t` (`*const [f32; 3]`), returning `Vec3::ZERO` if null or
/// misaligned.
///
/// # Safety
/// `ptr` must be null or point to three aligned readable `f32` values.
unsafe fn read_opt_vec3(ptr: isize) -> Vec3 {
    let Some(p) = aligned_const_ptr::<[f32; 3]>(ptr) else {
        return Vec3::ZERO;
    };
    // SAFETY: `p` is non-null, aligned for `[f32; 3]`, and caller guarantees 3 readable `f32`s.
    let arr = unsafe { *p };
    Vec3::from_array(arr)
}

#[inline]
fn arg(args: &[isize], idx: usize) -> isize {
    args.get(idx).copied().unwrap_or(0)
}

/// Rust syscall dispatcher invoked by the C variadic trampoline `etgold_qagame_syscall` in
/// `src/qagame_trampoline.c`.
///
/// On `G_ERROR`, records the error via `engine.error`, writes `*out_fatal = 1`, and returns
/// normally so all Rust locals drop cleanly before the C trampoline executes `longjmp` back to
/// `etgold_vm_call_guarded`.
///
/// # Safety
/// Invoked across the C FFI boundary by `src/qagame_trampoline.c` with `args_ptr` pointing to at
/// least `nargs` initialized `intptr_t` entries and `out_fatal` pointing to a writable `c_int`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn etgold_qagame_dispatch(
    cmd: isize,
    args_ptr: *const isize,
    nargs: usize,
    out_fatal: *mut c_int,
) -> isize {
    if !out_fatal.is_null() {
        // SAFETY: `src/qagame_trampoline.c` passes a valid writable `*mut c_int`.
        unsafe { *out_fatal = 0 };
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        let Some(ctx) = ACTIVE_CALL_CONTEXT.with(|cell| *cell.borrow()) else {
            return (0isize, false);
        };
        let args: &[isize] = if args_ptr.is_null() || nargs == 0 {
            &[]
        } else {
            // SAFETY: `src/qagame_trampoline.c` passes a stack array with at least `nargs`
            // initialized `intptr_t` elements (capped at 16).
            unsafe { std::slice::from_raw_parts(args_ptr, nargs.min(16)) }
        };
        // SAFETY: `ActiveCallGuard` guarantees `ctx.engine` and `ctx.host` remain valid and
        // uniquely accessible on the calling thread for the duration of `vmMain`.
        let engine = unsafe { &mut *ctx.engine };
        // SAFETY: `ctx.host` is disjoint from `ctx.engine` and uniquely borrowed via
        // `ActiveCallGuard` for the duration of this synchronous `vmMain` call.
        let host = unsafe { &mut *ctx.host };
        // SAFETY: Pointers inside `args` follow the id Tech 3 / ET:Legacy `gameImport_t` ABI.
        unsafe { dispatch_game_import(engine, host, cmd, args) }
    }));
    match result {
        Ok((ret, fatal)) => {
            if fatal && !out_fatal.is_null() {
                // SAFETY: `src/qagame_trampoline.c` passes a valid writable `*mut c_int`.
                unsafe { *out_fatal = 1 };
            }
            ret
        }
        Err(_) => {
            tracing::error!(cmd, "panic caught at qagame syscall FFI boundary");
            0
        }
    }
}

/// Dispatch one `gameImport_t` / `BOTLIB_*` / `vm_ext.h` syscall, returning `(retval, is_fatal)`.
///
/// # Safety
/// Pointer arguments inside `args` must follow the id Tech 3 / W:ET / ET:Legacy syscall ABI.
unsafe fn dispatch_game_import(
    engine: &mut dyn GameEngineBridge,
    host: &mut NativeHostContext,
    cmd: isize,
    args: &[isize],
) -> (isize, bool) {
    let a0 = arg(args, 0);
    let a1 = arg(args, 1);
    let a2 = arg(args, 2);
    let a3 = arg(args, 3);
    let a4 = arg(args, 4);
    let a5 = arg(args, 5);
    let a6 = arg(args, 6);

    let ret = match cmd {
        game_import::G_PRINT => {
            // SAFETY: `a0` is a C string pointer per `G_PRINT`.
            let text = unsafe { read_c_str(a0, 16_384) };
            engine.print(&text);
            0
        }
        game_import::G_ERROR => {
            // SAFETY: `a0` is a C string pointer per `G_ERROR`.
            let text = unsafe { read_c_str(a0, 4096) };
            engine.error(&text);
            return (0, true);
        }
        game_import::G_MILLISECONDS => engine.milliseconds() as isize,
        game_import::G_CVAR_REGISTER => {
            // SAFETY: `a1` (name) and `a2` (default) are C strings; `a0` is optional `*mut CVmCvar`.
            let name = unsafe { read_c_str(a1, 256) };
            // SAFETY: `a2` is a C string per `G_CVAR_REGISTER`.
            let default_val = unsafe { read_c_str(a2, 1024) };
            let (handle, mod_count, fval, ival, sval) =
                engine.cvar_register(&name, &default_val, a3 as u32);
            if let Some(dst) = aligned_mut_ptr::<CVmCvar>(a0) {
                // SAFETY: `dst` is non-null, aligned, and points to caller's `vmCvar_t`.
                unsafe {
                    (*dst).write_fields(handle, mod_count, fval, ival, &sval);
                }
            }
            0
        }
        game_import::G_CVAR_UPDATE => {
            if let Some(dst) = aligned_mut_ptr::<CVmCvar>(a0) {
                // SAFETY: `dst` is non-null, aligned, and points to caller's `vmCvar_t`.
                let vm_cvar = unsafe { &mut *dst };
                if engine.cvar_modification_count(vm_cvar.handle)
                    == Some(vm_cvar.modification_count)
                {
                    return (0, false);
                }
                if let Some((mod_count, fval, ival, sval)) = engine.cvar_update(vm_cvar.handle) {
                    vm_cvar.write_fields(vm_cvar.handle, mod_count, fval, ival, &sval);
                }
            }
            0
        }
        game_import::G_CVAR_SET => {
            // SAFETY: `a0` (name) and `a1` (value) are C strings per `G_CVAR_SET`.
            let name = unsafe { read_c_str(a0, 256) };
            // SAFETY: `a1` is a C string per `G_CVAR_SET`.
            let val = unsafe { read_c_str(a1, 1024) };
            engine.cvar_set(&name, &val);
            0
        }
        game_import::G_CVAR_VARIABLE_INTEGER_VALUE => {
            // SAFETY: `a0` is a C string cvar name.
            let name = unsafe { read_c_str(a0, 256) };
            engine.cvar_integer(&name) as isize
        }
        game_import::G_CVAR_VARIABLE_STRING_BUFFER => {
            // SAFETY: `a0` is cvar name, `a1` is output buffer of length `a2`.
            let name = unsafe { read_c_str(a0, 256) };
            let val = engine.cvar_string(&name);
            drop(name);
            let buf_len = usize::try_from(a2).unwrap_or(0).min(16_384);
            // SAFETY: `a1` is writable for `buf_len` bytes per `G_CVAR_VARIABLE_STRING_BUFFER`.
            unsafe { write_c_str(a1, buf_len, &val) };
            0
        }
        game_import::G_CVAR_LATCHED_VARIABLE_STRING_BUFFER => {
            // SAFETY: `a0` is cvar name, `a1` is output buffer of length `a2`.
            let name = unsafe { read_c_str(a0, 256) };
            let val = engine.cvar_latched_string(&name);
            drop(name);
            let buf_len = usize::try_from(a2).unwrap_or(0).min(16_384);
            // SAFETY: `a1` is writable for `buf_len` bytes per
            // `G_CVAR_LATCHED_VARIABLE_STRING_BUFFER`.
            unsafe { write_c_str(a1, buf_len, &val) };
            0
        }
        game_import::G_ARGC => engine.argc() as isize,
        game_import::G_ARGV => {
            let idx = usize::try_from(a0).unwrap_or(usize::MAX);
            let val = engine.argv(idx);
            let buf_len = usize::try_from(a2).unwrap_or(0).min(16_384);
            // SAFETY: `a1` is writable for `buf_len` bytes per `G_ARGV`.
            unsafe { write_c_str(a1, buf_len, &val) };
            0
        }
        game_import::G_FS_FOPEN_FILE => {
            // SAFETY: `a0` is VFS path, `a1` is `*mut i32` file handle output, `a2` is mode.
            let path = unsafe { read_c_str(a0, 512) };
            let handle_out = aligned_mut_ptr::<i32>(a1);
            match a2 {
                // `FS_READ`
                0 => {
                    if let Some((handle, len)) = engine.fs_open_read(&path) {
                        if let Some(dst) = handle_out {
                            // SAFETY: `dst` is non-null, aligned, and points to caller's
                            // `fileHandle_t` (`i32`).
                            unsafe { *dst = handle };
                        } else {
                            // Existence/length probe (`f == NULL`): do not leak the handle.
                            engine.fs_close(handle);
                        }
                        return (len as isize, false);
                    }
                }
                // `FS_WRITE` (1), `FS_APPEND` (2), `FS_APPEND_SYNC` (3)
                1..=3 if handle_out.is_some() => {
                    let append = a2 >= 2;
                    let sync = a2 == 3;
                    if let Some(handle) = engine.fs_open_write(&path, append, sync) {
                        if let Some(dst) = handle_out {
                            // SAFETY: `dst` is non-null, aligned, and points to caller's
                            // `fileHandle_t` (`i32`).
                            unsafe { *dst = handle };
                        }
                        return (0, false);
                    }
                }
                _ => {}
            }
            if let Some(dst) = handle_out {
                // SAFETY: `dst` is non-null, aligned, and points to caller's `fileHandle_t`.
                unsafe { *dst = 0 };
            }
            -1
        }
        game_import::G_FS_READ => {
            let len = usize::try_from(a1).unwrap_or(0).min(16 * 1024 * 1024);
            let handle = a2 as i32;
            let data = engine.fs_read(handle, len);
            if a0 != 0 && !data.is_empty() {
                let copy_len = data.len().min(len);
                // SAFETY: `a0` is a writable caller buffer of at least `len` bytes.
                unsafe {
                    std::ptr::copy_nonoverlapping(data.as_ptr(), a0 as *mut u8, copy_len);
                }
            }
            data.len() as isize
        }
        game_import::G_FS_WRITE => {
            let len = usize::try_from(a1).unwrap_or(0).min(16 * 1024 * 1024);
            if a0 == 0 || len == 0 {
                return (0, false);
            }
            // SAFETY: `a0` is a readable caller buffer of at least `len` bytes per `G_FS_WRITE`.
            let bytes = unsafe { std::slice::from_raw_parts(a0 as *const u8, len) };
            engine.fs_write(a2 as i32, bytes) as isize
        }
        game_import::G_FS_RENAME => {
            // SAFETY: `a0` and `a1` are C path strings per `G_FS_RENAME`.
            let from = unsafe { read_c_str(a0, 512) };
            // SAFETY: `a1` is destination C path string.
            let to = unsafe { read_c_str(a1, 512) };
            let _ = engine.fs_rename(&from, &to);
            0
        }
        game_import::G_FS_FCLOSE_FILE => {
            engine.fs_close(a0 as i32);
            0
        }
        game_import::G_SEND_CONSOLE_COMMAND => {
            // SAFETY: `a1` is a C command string per `G_SEND_CONSOLE_COMMAND`.
            let text = unsafe { read_c_str(a1, 4096) };
            engine.send_console_command(a0 as i32, &text);
            0
        }
        game_import::G_LOCATE_GAME_DATA => {
            host.located = LocatedGameData {
                gentities: a0 as usize,
                num_gentities: usize::try_from(a1).unwrap_or(0),
                gentity_size: usize::try_from(a2).unwrap_or(0),
                clients: a3 as usize,
                client_size: usize::try_from(a4).unwrap_or(0),
            };
            0
        }
        game_import::G_DROP_CLIENT => {
            // SAFETY: `a1` is a C reason string per `G_DROP_CLIENT`.
            let reason = unsafe { read_c_str(a1, 512) };
            engine.drop_client(a0 as i32, &reason);
            0
        }
        game_import::G_SEND_SERVER_COMMAND => {
            // SAFETY: `a1` is a bounded C command string per `G_SEND_SERVER_COMMAND`.
            let raw = unsafe { read_c_bytes(a1, 4096) };
            engine.send_server_command_bytes(a0 as i32, raw);
            0
        }
        game_import::G_SET_CONFIGSTRING => {
            if let Ok(idx) = u16::try_from(a0) {
                // SAFETY: `a1` is a C string per `G_SET_CONFIGSTRING`.
                let val = unsafe { read_c_str(a1, 8192) };
                engine.set_configstring(idx, &val);
            }
            0
        }
        game_import::G_GET_CONFIGSTRING => {
            let val = u16::try_from(a0)
                .map(|idx| engine.get_configstring(idx))
                .unwrap_or_default();
            let buf_len = usize::try_from(a2).unwrap_or(0).min(8192);
            // SAFETY: `a1` is writable for `buf_len` bytes per `G_GET_CONFIGSTRING`.
            unsafe { write_c_str(a1, buf_len, &val) };
            0
        }
        game_import::G_GET_USERINFO => {
            let val = engine.get_userinfo(a0 as i32);
            let buf_len = usize::try_from(a2).unwrap_or(0).min(4096);
            // SAFETY: `a1` is writable for `buf_len` bytes per `G_GET_USERINFO`.
            unsafe { write_c_str(a1, buf_len, &val) };
            0
        }
        game_import::G_SET_USERINFO => {
            // SAFETY: `a1` is a C string per `G_SET_USERINFO`.
            let val = unsafe { read_c_str(a1, 4096) };
            engine.set_userinfo(a0 as i32, &val);
            0
        }
        game_import::G_GET_SERVERINFO => {
            let val = engine.get_serverinfo();
            let buf_len = usize::try_from(a1).unwrap_or(0).min(4096);
            // SAFETY: `a0` is writable for `buf_len` bytes per `G_GET_SERVERINFO`.
            unsafe { write_c_str(a0, buf_len, &val) };
            0
        }
        game_import::G_SET_BRUSH_MODEL => {
            if let Some(ent_ptr) = aligned_mut_ptr::<CSharedEntity>(a0)
                && a1 != 0
            {
                // SAFETY: `ent_ptr` is non-null, aligned, and points to `gentity_t`.
                let ent = unsafe { &mut *ent_ptr };
                // SAFETY: `a1` is a C string per `G_SET_BRUSH_MODEL`.
                let model_name = unsafe { read_c_str(a1, 256) };
                if let Some((idx, mins, maxs)) = engine.set_brush_model(ent.s.number, &model_name) {
                    ent.s.modelindex = idx;
                    ent.r.bmodel = 1;
                    // Match `SV_SetBrushModel`: solid brush entities (`func_explosive`,
                    // `func_constructible`, `func_door`, `func_static`, `script_mover`) rely on
                    // the engine setting `r.contents = -1`; triggers override it afterwards.
                    ent.r.contents = -1;
                    ent.r.mins = mins.to_array();
                    ent.r.maxs = maxs.to_array();
                    link_shared_entity(ent, engine, host);
                }
            }
            0
        }
        game_import::G_LINKENTITY => {
            if let Some(ent_ptr) = aligned_mut_ptr::<CSharedEntity>(a0) {
                // SAFETY: `ent_ptr` is non-null, aligned, and points to `gentity_t`.
                let ent = unsafe { &mut *ent_ptr };
                link_shared_entity(ent, engine, host);
            }
            0
        }
        game_import::G_UNLINKENTITY => {
            if let Some(ent_ptr) = aligned_mut_ptr::<CSharedEntity>(a0) {
                // SAFETY: `ent_ptr` is non-null, aligned, and points to `gentity_t`.
                let ent = unsafe { &mut *ent_ptr };
                ent.r.linked = 0;
                host.linked_entities.remove(&ent.s.number);
                engine.unlink_entity(ent.s.number);
            }
            0
        }
        game_import::G_GET_USERCMD => {
            if let Some(dst) = aligned_mut_ptr::<CUserCmd>(a1) {
                let cmd = engine.get_usercmd(a0 as i32);
                // SAFETY: `dst` is non-null, aligned, and points to caller's `usercmd_t`.
                unsafe { *dst = CUserCmd::from(cmd) };
            }
            0
        }
        game_import::G_TRACE | game_import::G_TRACECAPSULE => {
            let capsule = cmd == game_import::G_TRACECAPSULE;
            // SAFETY: `a1..a4` are optional `const vec3_t` pointers per `G_TRACE`.
            let start = unsafe { read_opt_vec3(a1) };
            // SAFETY: `a2` is optional `const vec3_t`.
            let mins = unsafe { read_opt_vec3(a2) };
            // SAFETY: `a3` is optional `const vec3_t`.
            let maxs = unsafe { read_opt_vec3(a3) };
            // SAFETY: `a4` is `const vec3_t` end point.
            let end = unsafe { read_opt_vec3(a4) };
            let pass_ent = a5 as i32;
            let mask = a6 as u32;
            let tr = if host.has_located_entities() {
                sv_trace_live(
                    host,
                    engine.collision_world(),
                    start,
                    end,
                    mins,
                    maxs,
                    pass_ent,
                    mask,
                    capsule,
                )
            } else {
                engine.trace(start, end, mins, maxs, pass_ent, mask, capsule)
            };
            if let Some(dst) = aligned_mut_ptr::<CTrace>(a0) {
                // SAFETY: `dst` is non-null, aligned, and points to caller's `trace_t`.
                unsafe { *dst = CTrace::from(tr) };
            }
            0
        }
        game_import::G_POINT_CONTENTS => {
            // SAFETY: `a0` points to `const vec3_t`.
            let point = unsafe { read_opt_vec3(a0) };
            let pass_ent = a1 as i32;
            let contents = if host.has_located_entities() {
                sv_point_contents_live(host, engine.collision_world(), point, pass_ent)
            } else {
                engine.point_contents(point, pass_ent)
            };
            contents as isize
        }
        game_import::G_IN_PVS => {
            // SAFETY: `a0` and `a1` point to `const vec3_t`.
            let p1 = unsafe { read_opt_vec3(a0) };
            // SAFETY: `a1` points to `const vec3_t`.
            let p2 = unsafe { read_opt_vec3(a1) };
            isize::from(engine.in_pvs(p1, p2))
        }
        game_import::G_IN_PVS_IGNORE_PORTALS => {
            // SAFETY: `a0` and `a1` point to `const vec3_t`.
            let p1 = unsafe { read_opt_vec3(a0) };
            // SAFETY: `a1` points to `const vec3_t`.
            let p2 = unsafe { read_opt_vec3(a1) };
            isize::from(engine.in_pvs_ignore_portals(p1, p2))
        }
        game_import::G_ADJUST_AREA_PORTAL_STATE => {
            if let Some(ent_ptr) = aligned_const_ptr::<CSharedEntity>(a0) {
                // SAFETY: `ent_ptr` is non-null, aligned, and points to `gentity_t`.
                let ent = unsafe { &*ent_ptr };
                let (area1, area2) = match host.entity_areas.get(&ent.s.number).copied() {
                    Some((a1_cached, a2_cached)) if a1_cached >= 0 && a2_cached >= 0 => {
                        (a1_cached, a2_cached)
                    }
                    _ => {
                        let absmin = Vec3::from_array(ent.r.absmin);
                        let absmax = Vec3::from_array(ent.r.absmax);
                        compute_entity_areas(engine.collision_world(), absmin, absmax)
                    }
                };
                if area1 >= 0 && area2 >= 0 {
                    engine.adjust_area_portal_state(area1, area2, a1 != 0);
                }
            }
            0
        }
        game_import::G_AREAS_CONNECTED => isize::from(engine.areas_connected(a0 as i32, a1 as i32)),
        game_import::G_ENTITY_CONTACT | game_import::G_ENTITY_CONTACTCAPSULE => {
            let Some(ent_ptr) = aligned_const_ptr::<CSharedEntity>(a2) else {
                return (0, false);
            };
            let capsule = cmd == game_import::G_ENTITY_CONTACTCAPSULE;
            // SAFETY: `a0` and `a1` are `const vec3_t` bounds.
            let mins = unsafe { read_opt_vec3(a0) };
            // SAFETY: `a1` is `const vec3_t` upper bound.
            let maxs = unsafe { read_opt_vec3(a1) };
            // SAFETY: `ent_ptr` is non-null, aligned, and points to caller's `gentity_t`.
            let ent = unsafe { &*ent_ptr };

            let ent_origin = Vec3::from_array(ent.r.current_origin);
            let ent_angles = Vec3::from_array(ent.r.current_angles);

            let tr = if ent.r.bmodel != 0 && ent.s.modelindex > 0 {
                let model_idx = ent.s.modelindex as usize;
                if capsule {
                    engine.collision_world().transformed_capsule_trace(
                        Vec3::ZERO,
                        Vec3::ZERO,
                        mins,
                        maxs,
                        model_idx,
                        u32::MAX,
                        ent_origin,
                        ent_angles,
                    )
                } else {
                    engine.collision_world().transformed_box_trace(
                        Vec3::ZERO,
                        Vec3::ZERO,
                        mins,
                        maxs,
                        model_idx,
                        u32::MAX,
                        ent_origin,
                        ent_angles,
                    )
                }
            } else {
                let ent_mins = Vec3::from_array(ent.r.mins);
                let ent_maxs = Vec3::from_array(ent.r.maxs);
                if (ent.r.sv_flags & SVF_CAPSULE) != 0 {
                    ClipMap::trace_temp_capsule(
                        Vec3::ZERO,
                        Vec3::ZERO,
                        mins,
                        maxs,
                        ent_origin,
                        ent_mins,
                        ent_maxs,
                        u32::MAX,
                        u32::MAX,
                        capsule,
                    )
                } else if capsule {
                    ClipMap::trace_temp_box_capsule(
                        Vec3::ZERO,
                        Vec3::ZERO,
                        mins,
                        maxs,
                        ent_origin,
                        ent_mins,
                        ent_maxs,
                        u32::MAX,
                    )
                } else {
                    ClipMap::trace_temp_box(
                        Vec3::ZERO,
                        Vec3::ZERO,
                        mins,
                        maxs,
                        ent_origin,
                        ent_mins,
                        ent_maxs,
                        u32::MAX,
                    )
                }
            };
            isize::from(tr.start_solid)
        }
        game_import::G_BOT_ALLOCATE_CLIENT => -1,
        game_import::G_BOT_FREE_CLIENT => 0,
        game_import::G_ENTITIES_IN_BOX => {
            // SAFETY: `a0` and `a1` point to `const vec3_t`, `a2` is `*mut i32` of length `a3`.
            let mins = unsafe { read_opt_vec3(a0) };
            // SAFETY: `a1` points to `const vec3_t`.
            let maxs = unsafe { read_opt_vec3(a1) };
            let max_count = usize::try_from(a3).unwrap_or(0).min(8192);
            if host.has_located_entities() {
                sv_entities_in_box_live_into(
                    host.located,
                    &host.linked_entities,
                    mins,
                    maxs,
                    max_count,
                    &mut host.entities_in_box_scratch,
                );
            } else {
                engine.entities_in_box_into(
                    mins,
                    maxs,
                    &mut host.entities_in_box_scratch,
                    max_count,
                );
            }
            let count = host.entities_in_box_scratch.len().min(max_count);
            if let Some(dst) = aligned_mut_ptr::<i32>(a2) {
                for (i, &ent) in host.entities_in_box_scratch[..count].iter().enumerate() {
                    // SAFETY: `count <= max_count` and `dst` is aligned and holds `max_count`
                    // `i32` entries per `G_ENTITIES_IN_BOX`.
                    unsafe { *dst.add(i) = ent };
                }
            }
            count as isize
        }
        game_import::G_GET_ENTITY_TOKEN => {
            let buf_len = usize::try_from(a1).unwrap_or(0).min(4096);
            if let Some(tok) = engine.next_entity_token() {
                // SAFETY: `a0` is writable for `buf_len` bytes per `G_GET_ENTITY_TOKEN`.
                unsafe { write_c_str(a0, buf_len, &tok) };
                1
            } else {
                0
            }
        }
        game_import::G_FS_GETFILELIST => {
            // SAFETY: `a0` (path) and `a1` (extension) are C strings; `a2` is output buffer of `a3` bytes.
            let dir = unsafe { read_c_str(a0, 512) };
            // SAFETY: `a1` is extension C string.
            let ext = unsafe { read_c_str(a1, 64) };
            let list = engine.fs_get_file_list(&dir, &ext);
            let buf_size = usize::try_from(a3).unwrap_or(0).min(1_048_576);
            if a2 == 0 || buf_size == 0 {
                return (0, false);
            }
            let dst = a2 as *mut u8;
            let mut offset = 0usize;
            let mut count = 0isize;
            for entry in list {
                let bytes = entry.as_bytes();
                if offset + bytes.len() + 1 > buf_size {
                    break;
                }
                // SAFETY: Checked `offset + bytes.len() + 1 <= buf_size`.
                unsafe {
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.add(offset), bytes.len());
                    *dst.add(offset + bytes.len()) = 0;
                }
                offset += bytes.len() + 1;
                count += 1;
            }
            count
        }
        game_import::G_SNAPVECTOR => {
            if let Some(dst) = aligned_mut_ptr::<[f32; 3]>(a0) {
                // SAFETY: `dst` is non-null, aligned, and points to mutable `vec3_t`.
                let v = unsafe { &mut *dst };
                let mut snapped = Vec3::from_array(*v);
                snap_vector(&mut snapped);
                *v = snapped.to_array();
            }
            0
        }
        game_import::G_REGISTERTAG => {
            // SAFETY: `a0` is a C filename string per `G_REGISTERTAG`.
            let filename = unsafe { read_c_str(a0, 512) };
            engine.register_tag(&filename) as isize
        }
        game_import::G_GETTAG => {
            let Some(dst) = aligned_mut_ptr::<COrientation>(a3) else {
                return (0, false);
            };
            if a2 == 0 {
                return (0, false);
            }
            // SAFETY: `a2` is a C tag name string per `G_GETTAG`.
            let tag_name = unsafe { read_c_str(a2, 128) };
            if let Some((origin, axis)) = engine.get_tag(a0 as i32, a1 as i32, &tag_name) {
                // SAFETY: `dst` is non-null, aligned, and points to caller's `orientation_t`.
                unsafe { *dst = COrientation { origin, axis } };
                1
            } else {
                0
            }
        }
        game_import::G_REGISTERSOUND => {
            // SAFETY: `a0` is a C sound path string per `G_REGISTERSOUND`.
            let sample = unsafe { read_c_str(a0, 512) };
            engine.register_sound(&sample, a1 != 0) as isize
        }
        game_import::G_GET_SOUND_LENGTH => engine.get_sound_length(a0 as i32) as isize,
        game_import::G_REAL_TIME => {
            let (unix_secs, qtime) = CQTime::now();
            if let Some(dst) = aligned_mut_ptr::<CQTime>(a0) {
                // SAFETY: `dst` is non-null, aligned, and points to caller's `qtime_t`.
                unsafe { *dst = qtime };
            }
            unix_secs as isize
        }
        game_import::G_MEMSET => {
            if a0 != 0 && a2 > 0 {
                // SAFETY: Caller provides valid destination pointer and byte count per `G_MEMSET`.
                unsafe { std::ptr::write_bytes(a0 as *mut u8, a1 as u8, a2 as usize) };
            }
            a0
        }
        game_import::G_MEMCPY => {
            if a0 != 0 && a1 != 0 && a2 > 0 {
                // SAFETY: Caller provides valid non-overlapping pointers per `G_MEMCPY`.
                unsafe {
                    std::ptr::copy_nonoverlapping(a1 as *const u8, a0 as *mut u8, a2 as usize);
                }
            }
            a0
        }
        game_import::G_STRNCPY => {
            if a0 != 0 && a1 != 0 && a2 > 0 {
                let count = a2 as usize;
                let dst = a0 as *mut u8;
                let src = a1 as *const u8;
                let mut i = 0usize;
                while i < count {
                    // SAFETY: Caller provides valid readable `src` (up to NUL or `count` bytes)
                    // and writable `dst` of `count` bytes per C `strncpy` / `G_STRNCPY`.
                    let byte = unsafe { *src.add(i) };
                    // SAFETY: `i < count` and `dst` is writable for `count` bytes.
                    unsafe { *dst.add(i) = byte };
                    i += 1;
                    if byte == 0 {
                        break;
                    }
                }
                if i < count {
                    // SAFETY: Zero-pad remaining `count - i` bytes of `dst` per C `strncpy`.
                    unsafe { std::ptr::write_bytes(dst.add(i), 0, count - i) };
                }
            }
            a0
        }
        game_import::G_SIN => float_as_int(vmf(a0).sin()),
        game_import::G_COS => float_as_int(vmf(a0).cos()),
        game_import::G_ATAN2 => float_as_int(vmf(a0).atan2(vmf(a1))),
        game_import::G_SQRT => float_as_int(vmf(a0).sqrt()),
        game_import::G_MATRIXMULTIPLY => {
            if let (Some(p1), Some(p2), Some(p_out)) = (
                aligned_const_ptr::<[[f32; 3]; 3]>(a0),
                aligned_const_ptr::<[[f32; 3]; 3]>(a1),
                aligned_mut_ptr::<[[f32; 3]; 3]>(a2),
            ) {
                // SAFETY: `p1` and `p2` are non-null, aligned `float[3][3]` inputs per
                // `G_MATRIXMULTIPLY`; reading by value handles aliasing with `p_out`.
                let (m1, m2) = unsafe { (*p1, *p2) };
                let mut out = [[0.0f32; 3]; 3];
                for (out_row, m1_row) in out.iter_mut().zip(m1.iter()) {
                    for (c, cell) in out_row.iter_mut().enumerate() {
                        *cell = m1_row[0] * m2[0][c] + m1_row[1] * m2[1][c] + m1_row[2] * m2[2][c];
                    }
                }
                // SAFETY: `p_out` is non-null, aligned, and points to caller's `float[3][3]`.
                unsafe { *p_out = out };
            }
            0
        }
        game_import::G_ANGLEVECTORS => {
            // SAFETY: `a0` points to `const vec3_t` Euler angles `(pitch, yaw, roll)` in degrees.
            let angles = unsafe { read_opt_vec3(a0) };
            let (sp, cp) = angles.x.to_radians().sin_cos();
            let (sy, cy) = angles.y.to_radians().sin_cos();
            let (sr, cr) = angles.z.to_radians().sin_cos();
            if let Some(fwd) = aligned_mut_ptr::<[f32; 3]>(a1) {
                // SAFETY: `fwd` is non-null, aligned, and points to caller's `vec3_t`.
                unsafe { *fwd = [cp * cy, cp * sy, -sp] };
            }
            if let Some(right) = aligned_mut_ptr::<[f32; 3]>(a2) {
                // SAFETY: `right` is non-null, aligned, and points to caller's `vec3_t`.
                unsafe {
                    *right = [-sr * sp * cy + cr * sy, -sr * sp * sy - cr * cy, -sr * cp];
                }
            }
            if let Some(up) = aligned_mut_ptr::<[f32; 3]>(a3) {
                // SAFETY: `up` is non-null, aligned, and points to caller's `vec3_t`.
                unsafe {
                    *up = [cr * sp * cy + sr * sy, cr * sp * sy - sr * cy, cr * cp];
                }
            }
            0
        }
        game_import::G_PERPENDICULARVECTOR => {
            if let Some(dst) = aligned_mut_ptr::<[f32; 3]>(a0) {
                // SAFETY: `a1` points to `const vec3_t` per `G_PERPENDICULARVECTOR`.
                let src = unsafe { read_opt_vec3(a1) };
                let src_arr = src.to_array();
                let mut pos = 0usize;
                let mut min_elem = 1.0f32;
                for (idx, &comp) in src_arr.iter().enumerate() {
                    if comp.abs() < min_elem {
                        pos = idx;
                        min_elem = comp.abs();
                    }
                }
                let mut axis = [0.0f32; 3];
                axis[pos] = 1.0;
                let temp = Vec3::from_array(axis);
                let n2 = src.length_squared();
                let perp = if n2 > 0.0 {
                    (temp - src * (src.dot(temp) / n2)).normalize_or_zero()
                } else {
                    Vec3::ZERO
                };
                // SAFETY: `dst` is non-null, aligned, and points to caller's `vec3_t`.
                unsafe { *dst = perp.to_array() };
            }
            0
        }
        game_import::G_FLOOR => float_as_int(vmf(a0).floor()),
        game_import::G_CEIL => float_as_int(vmf(a0).ceil()),
        game_import::BOTLIB_PC_LOAD_SOURCE => {
            // SAFETY: `a0` is a C filename string per `BOTLIB_PC_LOAD_SOURCE`.
            let path = unsafe { read_c_str(a0, 512) };
            let Some((fh, len)) = engine.fs_open_read(&path) else {
                return (0, false);
            };
            let bytes = engine.fs_read(fh, usize::try_from(len).unwrap_or(0));
            engine.fs_close(fh);
            let content = etgold_vfs::decode_et_text(&bytes);
            let mut include_loader = |inc_path: &str| -> Option<String> {
                let (inc_fh, inc_len) = engine.fs_open_read(inc_path)?;
                let inc_bytes = engine.fs_read(inc_fh, usize::try_from(inc_len).unwrap_or(0));
                engine.fs_close(inc_fh);
                Some(etgold_vfs::decode_et_text(&inc_bytes).into_owned())
            };
            host.pc_sources
                .load_with_includes(path.into_owned(), &content, &mut include_loader)
                as isize
        }
        game_import::BOTLIB_PC_FREE_SOURCE => host.pc_sources.free(a0 as i32) as isize,
        game_import::BOTLIB_PC_READ_TOKEN => {
            let Some(dst) = aligned_mut_ptr::<CPcToken>(a1) else {
                return (0, false);
            };
            if let Some(tok) = host.pc_sources.read_token(a0 as i32) {
                // SAFETY: `dst` is non-null, aligned, and points to caller's `pc_token_t`.
                unsafe { *dst = tok };
                1
            } else {
                0
            }
        }
        game_import::BOTLIB_PC_SOURCE_FILE_AND_LINE => {
            if let Some((file, line)) = host.pc_sources.file_and_line(a0 as i32) {
                // SAFETY: `a1` is filename output buffer (MAX_QPATH=64).
                unsafe { write_c_str(a1, 64, file) };
                if let Some(line_dst) = aligned_mut_ptr::<i32>(a2) {
                    // SAFETY: `line_dst` is non-null, aligned, and points to caller's `int *line`.
                    unsafe { *line_dst = line };
                }
                1
            } else {
                0
            }
        }
        game_import::BOTLIB_PC_UNREAD_TOKEN => host.pc_sources.unread_token(a0 as i32) as isize,
        game_import::TRAP_GETVALUE => {
            // ET:Legacy `vm_ext.h`: `qboolean trap_GetValue(char *value, int valueSize, const char *key)`
            let buf_len = usize::try_from(a1).unwrap_or(0).min(4096);
            // SAFETY: `a2` is a C key string per `TRAP_GETVALUE`.
            let key = unsafe { read_c_str(a2, 256) };
            let value = engine.vm_ext_get_value(&key);
            drop(key);
            if let Some(val) = value {
                // SAFETY: `a0` is writable for `buf_len` bytes per `TRAP_GETVALUE`.
                unsafe { write_c_str(a0, buf_len, &val) };
                1
            } else {
                0
            }
        }
        game_import::G_DEMOSUPPORT => {
            // SAFETY: `a0` is an optional C command string per `G_DEMOSUPPORT`.
            let cmd_text = unsafe { read_c_str(a0, 512) };
            if !cmd_text.is_empty() {
                tracing::debug!(cmd = %cmd_text, "qagame G_DEMOSUPPORT");
            }
            0
        }
        game_import::G_SNAPSHOT_CALLBACK_EXT => {
            host.snapshot_callback_ext = a0 != 0;
            1
        }
        game_import::G_SNAPSHOT_SETCLIENTMASK => {
            let entity_num = a0 as i32;
            let mask = a1 as u64;
            if mask == 0 {
                host.entity_client_masks.remove(&entity_num);
            } else {
                host.entity_client_masks.insert(entity_num, mask);
            }
            0
        }
        game_import::G_CVAR_SETDESCRIPTION => {
            // SAFETY: `a0` (cvar name) and `a1` (description) are C strings per
            // `G_CVAR_SETDESCRIPTION`.
            let name = unsafe { read_c_str(a0, 256) };
            // SAFETY: `a1` is description C string.
            let description = unsafe { read_c_str(a1, 1024) };
            engine.cvar_set_description(&name, &description);
            0
        }
        game_import::TRAP_FS_SEEK => engine.fs_seek(a0 as i32, a1 as i64, a2 as i32) as isize,
        game_import::TRAP_FS_TELL => engine.fs_tell(a0 as i32) as isize,
        _ => {
            tracing::trace!(cmd, "unhandled qagame syscall returning 0");
            0
        }
    };
    (ret, false)
}

/// Active loaded `qagame` dynamic library handle and its `vmMain` entry point.
struct LoadedQagame {
    _library: libloading::Library,
    vm_main: VmMainFn,
}

impl LoadedQagame {
    fn open(path: &Path) -> Result<Self, ServerError> {
        // SAFETY: Loading a dynamic game module shared library (`qagame.mp.*`) explicitly
        // configured or discovered from the server installation. Lifetime is bound to `Self`.
        let library = unsafe { libloading::Library::new(path) }.map_err(|err| {
            ServerError::GameAbi(format!("failed to load {}: {err}", path.display()))
        })?;

        // SAFETY: `dllEntry` is the standard id Tech 3 / W:ET game module entry symbol.
        let dll_entry: DllEntryFn = unsafe {
            let sym: libloading::Symbol<'_, DllEntryFn> =
                library.get(b"dllEntry\0").map_err(|err| {
                    ServerError::GameAbi(format!("missing dllEntry in {}: {err}", path.display()))
                })?;
            *sym
        };

        // SAFETY: `vmMain` is the standard id Tech 3 / W:ET game module dispatch symbol.
        let vm_main: VmMainFn = unsafe {
            let sym: libloading::Symbol<'_, VmMainFn> =
                library.get(b"vmMain\0").map_err(|err| {
                    ServerError::GameAbi(format!("missing vmMain in {}: {err}", path.display()))
                })?;
            *sym
        };

        // SAFETY: Registering our true C variadic `etgold_qagame_syscall` trampoline via
        // `dllEntry` per the id Tech 3 / W:ET ABI.
        unsafe {
            dll_entry(etgold_qagame_syscall);
        }

        tracing::info!(path = %path.display(), "loaded native qagame module");

        Ok(Self {
            _library: library,
            vm_main,
        })
    }
}

/// Native dynamic library host for `qagame.mp.*` (`dllEntry` + `vmMain`).
///
/// Unloads the shared library on [`GameHost::shutdown`] and reloads it fresh on [`GameHost::init`]
/// (matching id Tech 3 / ET:Legacy `VM_Free` + `VM_Create`) so map changes and Classic ↔ Native
/// host switches always start with clean C static/BSS state.
pub struct NativeGameHost {
    path: PathBuf,
    loaded: Option<LoadedQagame>,
    host_ctx: NativeHostContext,
    fatal_error: Option<String>,
}

impl NativeGameHost {
    /// Load a native `qagame.mp.*` shared library from `path` and bind its `dllEntry` / `vmMain`.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ServerError> {
        let path = path.as_ref().to_path_buf();
        let loaded = LoadedQagame::open(&path)?;

        Ok(Self {
            path,
            loaded: Some(loaded),
            host_ctx: NativeHostContext::default(),
            fatal_error: None,
        })
    }

    /// Invoke `vmMain` with an installed [`ActiveCallGuard`] and C `setjmp`/`longjmp` `G_ERROR`
    /// containment (`etgold_vm_call_guarded`).
    fn call_vm(
        &mut self,
        export: GameExport,
        args: [c_int; 12],
        engine: &mut dyn GameEngineBridge,
    ) -> Result<isize, ServerError> {
        if let Some(ref err) = self.fatal_error {
            return Err(ServerError::GameAbi(err.clone()));
        }
        let vm_main = self
            .loaded
            .as_ref()
            .ok_or_else(|| ServerError::GameAbi("qagame module is not loaded".to_owned()))?
            .vm_main;
        let _guard = ActiveCallGuard::install(engine, &mut self.host_ctx);
        let mut ret: isize = 0;
        // SAFETY: `vm_main` was resolved from `self.loaded._library` (kept alive by `self`),
        // `args` contains 12 initialized `c_int` values, `ret` is writable, and `ActiveCallGuard`
        // provides the scoped thread-local engine + host context for any syscall callbacks.
        let ok =
            unsafe { etgold_vm_call_guarded(vm_main, export as c_int, args.as_ptr(), &mut ret) };
        drop(_guard);
        if let Some(err) = engine.fatal_error() {
            let owned = err.to_owned();
            self.fatal_error = Some(owned.clone());
            return Err(ServerError::GameAbi(owned));
        }
        if ok == 0 {
            let owned = "qagame vmMain unwound via G_ERROR or exceeded call depth".to_owned();
            self.fatal_error = Some(owned.clone());
            return Err(ServerError::GameAbi(owned));
        }
        Ok(ret)
    }

    /// Last entity/client buffer metadata registered via `G_LOCATE_GAME_DATA`.
    #[must_use]
    pub const fn located_game_data(&self) -> LocatedGameData {
        self.host_ctx.located
    }
}

impl GameHost for NativeGameHost {
    fn init(
        &mut self,
        level_time: i32,
        random_seed: i32,
        restart: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        if self.loaded.is_none() {
            self.loaded = Some(LoadedQagame::open(&self.path)?);
        }
        self.fatal_error = None;
        self.host_ctx.reset();

        let mut args = [0 as c_int; 12];
        args[0] = level_time as c_int;
        args[1] = random_seed as c_int;
        args[2] = c_int::from(restart);
        // ET:Legacy `G_InitGame(levelTime, randomSeed, restart, etLegacyServer, etLegacyVersion)`.
        // Vanilla ET 2.60b mods ignore extra args beyond `restart`.
        args[3] = 1;
        args[4] = ET_LEGACY_SERVER_VERSION_INT as c_int;
        self.call_vm(GameExport::Init, args, engine)?;
        Ok(())
    }

    fn shutdown(&mut self, restart: bool, engine: &mut dyn GameEngineBridge) {
        if self.loaded.is_some() {
            let mut args = [0 as c_int; 12];
            args[0] = c_int::from(restart);
            let _ = self.call_vm(GameExport::Shutdown, args, engine);
        }
        self.host_ctx.reset();
        self.fatal_error = None;
        if !restart {
            self.loaded = None;
        }
    }

    fn client_connect(
        &mut self,
        client_num: i32,
        first_time: bool,
        is_bot: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<Option<String>, ServerError> {
        let mut args = [0 as c_int; 12];
        args[0] = client_num as c_int;
        args[1] = c_int::from(first_time);
        args[2] = c_int::from(is_bot);
        let ptr = self.call_vm(GameExport::ClientConnect, args, engine)?;
        if ptr == 0 {
            Ok(None)
        } else {
            // SAFETY: Non-zero return from `GAME_CLIENT_CONNECT` is a static C rejection reason.
            let msg = unsafe { read_c_str(ptr, 512) }.into_owned();
            Ok(Some(msg))
        }
    }

    fn client_begin(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let mut args = [0 as c_int; 12];
        args[0] = client_num as c_int;
        self.call_vm(GameExport::ClientBegin, args, engine)?;
        Ok(())
    }

    fn client_userinfo_changed(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let mut args = [0 as c_int; 12];
        args[0] = client_num as c_int;
        self.call_vm(GameExport::ClientUserinfoChanged, args, engine)?;
        Ok(())
    }

    fn client_disconnect(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let mut args = [0 as c_int; 12];
        args[0] = client_num as c_int;
        self.call_vm(GameExport::ClientDisconnect, args, engine)?;
        Ok(())
    }

    fn client_command(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let mut args = [0 as c_int; 12];
        args[0] = client_num as c_int;
        self.call_vm(GameExport::ClientCommand, args, engine)?;
        Ok(())
    }

    fn client_think(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let mut args = [0 as c_int; 12];
        args[0] = client_num as c_int;
        self.call_vm(GameExport::ClientThink, args, engine)?;
        Ok(())
    }

    fn run_frame(
        &mut self,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.host_ctx.entity_client_masks.clear();
        let mut args = [0 as c_int; 12];
        args[0] = level_time as c_int;
        self.call_vm(GameExport::RunFrame, args, engine)?;
        Ok(())
    }

    fn console_command(&mut self, engine: &mut dyn GameEngineBridge) -> Result<bool, ServerError> {
        let ret = self.call_vm(GameExport::ConsoleCommand, [0 as c_int; 12], engine)?;
        Ok(ret != 0)
    }

    fn client_player_state(&self, client_num: i32) -> PlayerState {
        let loc = self.host_ctx.located;
        let idx = usize::try_from(client_num).unwrap_or(usize::MAX);
        if idx < CLASSIC_MAX_CLIENTS
            && let Some(ptr) =
                validated_strided_ptr::<CPlayerState>(loc.clients, loc.client_size, idx)
        {
            // SAFETY: `G_LOCATE_GAME_DATA` registered the `gclient_t` table owned by
            // `self.loaded` with stride `loc.client_size >= size_of::<CPlayerState>()`, whose
            // prefix is `playerState_t`, and `validated_strided_ptr` verified alignment and
            // overflow-free indexing within `CLASSIC_MAX_CLIENTS`.
            let raw = unsafe { &*ptr };
            return PlayerState::from(raw);
        }
        PlayerState {
            client_num,
            ..Default::default()
        }
    }

    fn snapshot_entities(&self) -> Vec<EntityState> {
        self.snapshot_entities_with_meta()
            .into_iter()
            .map(|entry| entry.entity)
            .collect()
    }

    fn snapshot_entities_with_meta(&self) -> Vec<SnapshotEntityEntry> {
        let loc = self.host_ctx.located;
        if loc.gentities == 0 || loc.gentity_size < std::mem::size_of::<CSharedEntity>() {
            return Vec::new();
        }
        let count = loc.num_gentities.min(8192);
        let mut ents = Vec::new();
        for idx in 0..count {
            let Some(ptr) =
                validated_strided_ptr::<CSharedEntity>(loc.gentities, loc.gentity_size, idx)
            else {
                break;
            };
            // SAFETY: `G_LOCATE_GAME_DATA` registered the `gentity_t` table owned by
            // `self.loaded` with `num_gentities` entries and stride
            // `gentity_size >= size_of::<CSharedEntity>()`, and `validated_strided_ptr` verified
            // alignment and overflow-free address arithmetic.
            let ent = unsafe { &*ptr };
            if ent.r.linked == 0 || (ent.r.sv_flags & SVF_NOCLIENT) != 0 {
                continue;
            }
            let ent_num = idx as i32;
            let mut es = EntityState::from(&ent.s);
            es.number = ent_num;
            let client_mask = self
                .host_ctx
                .entity_client_masks
                .get(&ent_num)
                .copied()
                .unwrap_or_else(|| {
                    if (ent.r.sv_flags & SVF_CLIENTMASK) != 0 {
                        u64::from(ent.r.single_client as u32)
                    } else {
                        0
                    }
                });
            ents.push(SnapshotEntityEntry {
                entity: es,
                sv_flags: ent.r.sv_flags,
                single_client: ent.r.single_client,
                client_mask,
                absmin: Vec3::from_array(ent.r.absmin),
                absmax: Vec3::from_array(ent.r.absmax),
                snapshot_callback: ent.r.snapshot_callback != 0,
            });
        }
        ents
    }

    fn snapshot_callback(
        &mut self,
        entity_num: i32,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        self.snapshot_callback_ext(entity_num, client_num, client_num, engine)
    }

    fn snapshot_callback_ext(
        &mut self,
        entity_num: i32,
        view_client_num: i32,
        real_client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        if self.loaded.is_none() {
            return true;
        }
        let mut args = [0 as c_int; 12];
        args[0] = entity_num as c_int;
        args[1] = view_client_num as c_int;
        let export = if self.host_ctx.snapshot_callback_ext {
            args[2] = real_client_num as c_int;
            GameExport::SnapshotCallbackExt
        } else {
            GameExport::SnapshotCallback
        };
        match self.call_vm(export, args, engine) {
            Ok(ret) => ret != 0,
            Err(_) => false,
        }
    }

    fn snapshot_client_mask(&self, client_num: i32) -> u64 {
        self.host_ctx
            .entity_client_masks
            .get(&client_num)
            .copied()
            .unwrap_or(0)
    }

    fn set_client_ping(&mut self, client_num: i32, ping_ms: i32) {
        let loc = self.host_ctx.located;
        let idx = usize::try_from(client_num).unwrap_or(usize::MAX);
        if idx < CLASSIC_MAX_CLIENTS
            && let Some(ptr) =
                validated_strided_mut_ptr::<CPlayerState>(loc.clients, loc.client_size, idx)
        {
            // SAFETY: `G_LOCATE_GAME_DATA` registered the writable `gclient_t` table owned by
            // `self.loaded` with stride `loc.client_size >= size_of::<CPlayerState>()`, whose
            // prefix is `playerState_t`. `validated_strided_mut_ptr` verified alignment and
            // overflow-free indexing within `CLASSIC_MAX_CLIENTS`, and `&mut self` ensures
            // exclusive access.
            unsafe {
                (*ptr).ping = ping_ms;
            }
        }
    }

    fn snapshot_entities_for_client(
        &self,
        client_num: i32,
        observer_origin: Vec3,
        world: &dyn CollisionWorld,
    ) -> Vec<EntityState> {
        let loc = self.host_ctx.located;
        if loc.gentities == 0 || loc.gentity_size < std::mem::size_of::<CSharedEntity>() {
            return Vec::new();
        }

        let obs_leaf = world.point_leafnum(observer_origin);
        let obs_cluster = world.leaf_cluster(obs_leaf);
        let obs_area = world.leaf_area(obs_leaf);
        let obs_pvs = world.cluster_pvs(obs_cluster);

        let count = loc.num_gentities.min(8192);
        let mut ents = Vec::new();
        for idx in 0..count {
            if idx as i32 == client_num {
                continue;
            }
            let Some(ptr) =
                validated_strided_ptr::<CSharedEntity>(loc.gentities, loc.gentity_size, idx)
            else {
                break;
            };
            // SAFETY: `G_LOCATE_GAME_DATA` registered the `gentity_t` table owned by `self.loaded`
            // with `num_gentities` entries and stride `gentity_size >= size_of::<CSharedEntity>()`,
            // and `validated_strided_ptr` verified alignment and overflow-free address arithmetic.
            let ent = unsafe { &*ptr };
            if ent.r.linked == 0 || (ent.r.sv_flags & SVF_NOCLIENT) != 0 {
                continue;
            }
            if (ent.r.sv_flags & SVF_SINGLECLIENT) != 0 && ent.r.single_client != client_num {
                continue;
            }
            if (ent.r.sv_flags & SVF_NOTSINGLECLIENT) != 0 && ent.r.single_client == client_num {
                continue;
            }
            if (ent.r.sv_flags & SVF_CLIENTMASK) != 0 {
                let mask = self
                    .host_ctx
                    .entity_client_masks
                    .get(&(idx as i32))
                    .copied()
                    .unwrap_or_else(|| u64::from(ent.r.single_client as u32));
                if !(0..64).contains(&client_num) || (mask & (1u64 << client_num)) == 0 {
                    continue;
                }
            }

            let visible = if (ent.r.sv_flags & SVF_BROADCAST) != 0 {
                true
            } else if let Some(pvs) = obs_pvs {
                let absmin = Vec3::from_array(ent.r.absmin);
                let absmax = Vec3::from_array(ent.r.absmax);
                let leaves = world.box_leafnums(absmin, absmax, 128);
                if leaves.is_empty() {
                    world.in_pvs(observer_origin, Vec3::from_array(ent.r.current_origin))
                } else {
                    leaves.into_iter().any(|leaf| {
                        let cluster = world.leaf_cluster(leaf);
                        if cluster < 0 {
                            return false;
                        }
                        let area = world.leaf_area(leaf);
                        if obs_area >= 0 && area >= 0 && !world.areas_connected(obs_area, area) {
                            return false;
                        }
                        let byte_idx = (cluster as usize) >> 3;
                        let bit = 1u8 << ((cluster as usize) & 7);
                        pvs.get(byte_idx).is_some_and(|&b| (b & bit) != 0)
                    })
                }
            } else {
                true
            };

            if !visible {
                continue;
            }
            let mut es = EntityState::from(&ent.s);
            es.number = idx as i32;
            ents.push(es);
        }
        ents
    }
}

/// Compute the first two distinct BSP area indices touched by `[absmin, absmax]` matching
/// `SV_LinkEntity` (`areanum`, `areanum2`).
fn compute_entity_areas(world: &dyn CollisionWorld, absmin: Vec3, absmax: Vec3) -> (i32, i32) {
    let leaves = world.box_leafnums(absmin, absmax, 128);
    let mut area1 = -1i32;
    let mut area2 = -1i32;
    for leaf in leaves {
        let area = world.leaf_area(leaf);
        if area < 0 {
            continue;
        }
        if area1 < 0 {
            area1 = area;
        } else if area != area1 {
            area2 = area;
            break;
        }
    }
    if area1 >= 0 && area2 >= 0 {
        (area1.min(area2), area1.max(area2))
    } else {
        (area1, area2)
    }
}

fn link_shared_entity(
    ent: &mut CSharedEntity,
    engine: &mut dyn GameEngineBridge,
    host: &mut NativeHostContext,
) {
    let origin = Vec3::from_array(ent.r.current_origin);
    let angles = Vec3::from_array(ent.r.current_angles);
    let mins = Vec3::from_array(ent.r.mins);
    let maxs = Vec3::from_array(ent.r.maxs);

    // Match `SV_LinkEntity` in ET:Legacy `sv_world.c`: compute world AABB (radius-expanded if rotated).
    let (absmin, absmax) = if ent.r.bmodel != 0 && angles != Vec3::ZERO {
        let r = mins.abs().max(maxs.abs()).length();
        (origin - Vec3::splat(r + 1.0), origin + Vec3::splat(r + 1.0))
    } else {
        (origin + mins - Vec3::ONE, origin + maxs + Vec3::ONE)
    };
    ent.r.absmin = absmin.to_array();
    ent.r.absmax = absmax.to_array();
    ent.r.linked = 1;
    ent.r.linkcount = ent.r.linkcount.wrapping_add(1);

    // Cache `(areanum, areanum2)` per entity on link for `G_ADJUST_AREA_PORTAL_STATE` (preserved
    // across `G_UNLINKENTITY` so destructible walls can open portals right after unlinking).
    let areas = compute_entity_areas(engine.collision_world(), absmin, absmax);
    host.entity_areas.insert(ent.s.number, areas);
    host.linked_entities.insert(ent.s.number);

    // Encode `s.solid` for client prediction (`SV_LinkEntity`: `SOLID_BMODEL` for brush models,
    // packed bbox only when `CONTENTS_SOLID | CONTENTS_BODY` is set).
    if ent.r.bmodel != 0 {
        ent.s.solid = 0x00ff_ffff; // SOLID_BMODEL
    } else if (ent.r.contents as u32 & (CONTENTS_SOLID | CONTENTS_BODY)) != 0 {
        let x = (maxs.x as i32).clamp(1, 255);
        let zd = ((-mins.z) as i32).clamp(1, 255);
        let zu = ((maxs.z + 32.0) as i32).clamp(1, 255);
        ent.s.solid = (zu << 16) | (zd << 8) | x;
    } else {
        ent.s.solid = 0;
    }

    let bmodel_index =
        (ent.r.bmodel != 0 && ent.s.modelindex > 0).then_some(ent.s.modelindex as usize);
    let linked = LinkedEntity {
        entity_num: ent.s.number,
        origin,
        angles_deg: angles,
        mins,
        maxs,
        abs_mins: absmin,
        abs_maxs: absmax,
        contents: ent.r.contents as u32,
        inline_model: bmodel_index,
        owner_num: ent.r.owner_num,
        linked: true,
    };
    engine.link_entity(linked);
}

fn live_shared_entity_from_located(
    loc: LocatedGameData,
    ent_num: i32,
) -> Option<&'static CSharedEntity> {
    let idx = usize::try_from(ent_num).ok()?;
    if loc.gentities == 0
        || loc.gentity_size < std::mem::size_of::<CSharedEntity>()
        || idx >= loc.num_gentities.min(8192)
    {
        return None;
    }
    let ptr = validated_strided_ptr::<CSharedEntity>(loc.gentities, loc.gentity_size, idx)?;
    // SAFETY: `G_LOCATE_GAME_DATA` registered `gentities` with `num_gentities` entries of stride
    // `gentity_size >= size_of::<CSharedEntity>()` in the loaded `qagame` module's static array,
    // which stays valid and unaliased for the duration of this synchronous `syscall` invocation.
    Some(unsafe { &*ptr })
}

fn live_shared_entity(host: &NativeHostContext, ent_num: i32) -> Option<&CSharedEntity> {
    live_shared_entity_from_located(host.located, ent_num)
}

/// Live `SV_AreaEntities` query reading `ent->r.linked` and `ent->r.absmin`/`absmax` directly
/// from `qagame`'s `g_entities` memory into a reusable scratch buffer so in-place toggles
/// (e.g. `G_TempTraceIgnoreEntities`) take effect immediately without per-call heap allocations.
fn sv_entities_in_box_live_into(
    loc: LocatedGameData,
    linked_entities: &BTreeSet<i32>,
    mins: Vec3,
    maxs: Vec3,
    max_count: usize,
    out: &mut Vec<i32>,
) {
    out.clear();
    if max_count == 0 {
        return;
    }
    for &ent_num in linked_entities {
        let Some(ent) = live_shared_entity_from_located(loc, ent_num) else {
            continue;
        };
        if ent.r.linked == 0 {
            continue;
        }
        if maxs.x < ent.r.absmin[0]
            || mins.x > ent.r.absmax[0]
            || maxs.y < ent.r.absmin[1]
            || mins.y > ent.r.absmax[1]
            || maxs.z < ent.r.absmin[2]
            || mins.z > ent.r.absmax[2]
        {
            continue;
        }
        out.push(ent_num);
        if out.len() >= max_count {
            break;
        }
    }
}

/// Live `SV_Trace` / `SV_ClipMoveToEntities` matching ET:Legacy `sv_world.c`: traces world `*0`
/// first, honors `pass_entity_num == -2` (world-only), and clips against linked entities using
/// their live `sharedEntity_t` fields (`r.linked`, `r.contents`, `r.ownerNum`, `r.absmin`/`absmax`,
/// `r.currentOrigin`/`currentAngles`, `r.mins`/`maxs`, `r.bmodel`, `r.svFlags & SVF_CAPSULE`).
#[allow(clippy::too_many_arguments)]
fn sv_trace_live(
    host: &NativeHostContext,
    world: &dyn CollisionWorld,
    start: Vec3,
    end: Vec3,
    mins: Vec3,
    maxs: Vec3,
    pass_entity_num: i32,
    content_mask: u32,
    capsule: bool,
) -> TraceResult {
    let mut best = if capsule {
        world.capsule_trace(start, end, mins, maxs, 0, content_mask)
    } else {
        world.box_trace(start, end, mins, maxs, 0, content_mask)
    };
    if best.all_solid
        || best.fraction == 0.0
        || pass_entity_num == -2
        || host.linked_entities.is_empty()
        || content_mask == 0
    {
        return best;
    }

    let pass_owner_num = if pass_entity_num >= 0 && pass_entity_num != ENTITYNUM_NONE {
        live_shared_entity(host, pass_entity_num).map_or(ENTITYNUM_NONE, |e| e.r.owner_num)
    } else {
        ENTITYNUM_NONE
    };

    let offset = (mins + maxs) * 0.5;
    let sym_mins = mins - offset;
    let sym_maxs = maxs - offset;
    let radius = sym_maxs.x.min(sym_maxs.z);
    let half_ext = sym_mins
        .abs()
        .max(sym_maxs.abs())
        .max(Vec3::new(radius, radius, sym_maxs.z));
    let start_c = start + offset;
    let end_c = end + offset;
    let trace_mins = start_c.min(end_c) - half_ext - Vec3::splat(2.0);
    let trace_maxs = start_c.max(end_c) + half_ext + Vec3::splat(2.0);

    for &ent_num in &host.linked_entities {
        let Some(ent) = live_shared_entity(host, ent_num) else {
            continue;
        };
        if ent.r.linked == 0 {
            continue;
        }
        if trace_maxs.x < ent.r.absmin[0]
            || trace_mins.x > ent.r.absmax[0]
            || trace_maxs.y < ent.r.absmin[1]
            || trace_mins.y > ent.r.absmax[1]
            || trace_maxs.z < ent.r.absmin[2]
            || trace_mins.z > ent.r.absmax[2]
        {
            continue;
        }
        if pass_entity_num != ENTITYNUM_NONE {
            if ent_num == pass_entity_num || ent.r.owner_num == pass_entity_num {
                continue;
            }
            if pass_owner_num >= 0
                && pass_owner_num != ENTITYNUM_NONE
                && (ent_num == pass_owner_num || ent.r.owner_num == pass_owner_num)
            {
                continue;
            }
        }

        let ent_contents = ent.r.contents as u32;
        if (ent_contents & content_mask) == 0 {
            continue;
        }

        let ent_origin = Vec3::from_array(ent.r.current_origin);
        let mut candidate = if ent.r.bmodel != 0 && ent.s.modelindex > 0 {
            let model_idx = ent.s.modelindex as usize;
            let ent_angles = Vec3::from_array(ent.r.current_angles);
            // `SV_SetBrushModel` sets `r.contents = -1` so mixed-brush models filter each brush by
            // `content_mask`. When `qagame` explicitly overrides `r.contents` (e.g.
            // `CONTENTS_TRIGGER` on `trigger_objective_info` whose `textures/common/trigger` BSP
            // brush only carries `CONTENTS_SOLID | CONTENTS_TRANSLUCENT`), the entity gate above
            // already matched `content_mask`, so trace its brushes with `u32::MAX` and report
            // `ent_contents` on hit.
            let bmodel_mask = if ent.r.contents == -1 {
                content_mask
            } else {
                u32::MAX
            };
            let mut tr = if capsule {
                world.transformed_capsule_trace(
                    start,
                    end,
                    mins,
                    maxs,
                    model_idx,
                    bmodel_mask,
                    ent_origin,
                    ent_angles,
                )
            } else {
                world.transformed_box_trace(
                    start,
                    end,
                    mins,
                    maxs,
                    model_idx,
                    bmodel_mask,
                    ent_origin,
                    ent_angles,
                )
            };
            if ent.r.contents != -1 && (tr.fraction < 1.0 || tr.all_solid) {
                tr.contents = ent_contents;
            }
            tr
        } else {
            let ent_mins = Vec3::from_array(ent.r.mins);
            let ent_maxs = Vec3::from_array(ent.r.maxs);
            if (ent.r.sv_flags & SVF_CAPSULE) != 0 {
                ClipMap::trace_temp_capsule(
                    start,
                    end,
                    mins,
                    maxs,
                    ent_origin,
                    ent_mins,
                    ent_maxs,
                    ent_contents,
                    content_mask,
                    capsule,
                )
            } else if capsule {
                ClipMap::trace_temp_box_capsule(
                    start,
                    end,
                    mins,
                    maxs,
                    ent_origin,
                    ent_mins,
                    ent_maxs,
                    ent_contents,
                )
            } else {
                ClipMap::trace_temp_box(
                    start,
                    end,
                    mins,
                    maxs,
                    ent_origin,
                    ent_mins,
                    ent_maxs,
                    ent_contents,
                )
            }
        };

        if candidate.all_solid {
            candidate.start_solid = true;
            candidate.entity_num = ent_num;
            return candidate;
        }
        if candidate.start_solid {
            best.start_solid = true;
        }
        if candidate.fraction < best.fraction {
            let old_start_solid = best.start_solid;
            candidate.entity_num = ent_num;
            best = candidate;
            best.start_solid |= old_start_solid;
        }
    }

    best
}

/// Live `SV_PointContents` matching ET:Legacy `sv_world.c`, honoring live `ent->r.linked` and
/// entity transforms in `g_entities`.
fn sv_point_contents_live(
    host: &NativeHostContext,
    world: &dyn CollisionWorld,
    point: Vec3,
    pass_entity_num: i32,
) -> u32 {
    let mut contents = world.point_contents(point, 0);
    for &ent_num in &host.linked_entities {
        if ent_num == pass_entity_num {
            continue;
        }
        let Some(ent) = live_shared_entity(host, ent_num) else {
            continue;
        };
        if ent.r.linked == 0 {
            continue;
        }
        if point.x < ent.r.absmin[0]
            || point.x > ent.r.absmax[0]
            || point.y < ent.r.absmin[1]
            || point.y > ent.r.absmax[1]
            || point.z < ent.r.absmin[2]
            || point.z > ent.r.absmax[2]
        {
            continue;
        }
        let ent_origin = Vec3::from_array(ent.r.current_origin);
        if ent.r.bmodel != 0 && ent.s.modelindex > 0 {
            if ent.r.contents == 0 {
                continue;
            }
            let ent_angles = Vec3::from_array(ent.r.current_angles);
            let bmodel_contents = world.transformed_point_contents(
                point,
                ent.s.modelindex as usize,
                ent_origin,
                ent_angles,
            );
            if bmodel_contents != 0 {
                contents |= if ent.r.contents == -1 {
                    bmodel_contents
                } else {
                    ent.r.contents as u32
                };
            }
        } else {
            let bmin = ent_origin + Vec3::from_array(ent.r.mins);
            let bmax = ent_origin + Vec3::from_array(ent.r.maxs);
            if point.x >= bmin.x
                && point.x <= bmax.x
                && point.y >= bmin.y
                && point.y <= bmax.y
                && point.z >= bmin.z
                && point.z <= bmax.z
            {
                contents |= ent.r.contents as u32;
            }
        }
    }
    contents
}

/// First entity slot used by pure-Rust hosts when linking static inline BSP brush models (`*1..`).
pub(crate) const INLINE_BMODEL_ENTITY_BASE: i32 = 128;

/// Parse `{ "key" "value" ... }` entity blocks from a pre-tokenized id Tech 3 entity lump.
pub(crate) fn parse_entity_blocks_from_tokens(tokens: &[String]) -> Vec<HashMap<String, String>> {
    let mut blocks = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if tokens[i] != "{" {
            i += 1;
            continue;
        }
        i += 1;
        let mut map = HashMap::new();
        while i < tokens.len() && tokens[i] != "}" {
            let key = tokens[i].to_ascii_lowercase();
            i += 1;
            if i < tokens.len() && tokens[i] != "}" {
                let val = tokens[i].clone();
                i += 1;
                map.insert(key, val);
            }
        }
        if i < tokens.len() && tokens[i] == "}" {
            i += 1;
        }
        if !map.is_empty() {
            blocks.push(map);
        }
    }
    blocks
}

fn parse_entity_vec3(raw: &str) -> Option<Vec3> {
    let mut parts = raw.split_whitespace();
    let x = parts.next()?.parse::<f32>().ok()?;
    let y = parts.next()?.parse::<f32>().ok()?;
    let z = parts.next()?.parse::<f32>().ok()?;
    (x.is_finite() && y.is_finite() && z.is_finite()).then_some(Vec3::new(x, y, z))
}

/// Link static solid inline brush models (`*1..num_inline_models`) into [`CollisionWorld`] for
/// pure-Rust game hosts, skipping non-solid trigger volumes (`trigger_*`, `func_invisible_user`).
pub(crate) fn link_static_inline_models(
    engine: &mut dyn GameEngineBridge,
    entity_blocks: &[HashMap<String, String>],
    entity_base: i32,
    max_entity_num: i32,
) -> Vec<i32> {
    let num_models = engine.collision_world().num_inline_models();
    if num_models <= 1 {
        return Vec::new();
    }

    let mut meta: HashMap<usize, (bool, Vec3, Vec3)> = HashMap::new();
    for block in entity_blocks {
        let Some(model) = block.get("model").and_then(|m| m.strip_prefix('*')) else {
            continue;
        };
        let Ok(model_idx) = model.parse::<usize>() else {
            continue;
        };
        if model_idx == 0 || model_idx >= num_models {
            continue;
        }
        let classname = block.get("classname").map_or("", String::as_str);
        let is_non_solid = classname.to_ascii_lowercase().starts_with("trigger_")
            || classname.eq_ignore_ascii_case("func_invisible_user");
        let origin = block
            .get("origin")
            .and_then(|s| parse_entity_vec3(s))
            .unwrap_or(Vec3::ZERO);
        let angles = block
            .get("angles")
            .and_then(|s| parse_entity_vec3(s))
            .or_else(|| {
                block
                    .get("angle")
                    .and_then(|s| s.trim().parse::<f32>().ok())
                    .filter(|v| v.is_finite())
                    .map(|yaw| Vec3::new(0.0, yaw, 0.0))
            })
            .unwrap_or(Vec3::ZERO);
        meta.insert(model_idx, (is_non_solid, origin, angles));
    }

    let mut linked_nums = Vec::new();
    for model_idx in 1..num_models {
        let (is_non_solid, origin, angles) =
            meta.get(&model_idx)
                .copied()
                .unwrap_or((false, Vec3::ZERO, Vec3::ZERO));
        if is_non_solid {
            continue;
        }
        let ent_num = entity_base + (model_idx as i32 - 1);
        if ent_num >= max_entity_num {
            break;
        }
        if let Some((mins, maxs)) = engine.collision_world().inline_model_bounds(model_idx) {
            let linked = LinkedEntity::with_world_bounds(
                ent_num,
                origin,
                angles,
                mins,
                maxs,
                CONTENTS_SOLID,
                Some(model_idx),
                ENTITYNUM_NONE,
            );
            engine.link_entity(linked);
            linked_nums.push(ent_num);
        }
    }
    linked_nums
}

/// Extract a sanitized display name for `client_num` from `userinfo`, falling back to
/// `"Player{client_num}"` when empty.
pub(crate) fn sanitized_player_name(engine: &dyn GameEngineBridge, client_num: i32) -> String {
    let userinfo = engine.get_userinfo(client_num);
    let name: String = etgold_cvar::info_value(&userinfo, "name")
        .unwrap_or("")
        .chars()
        .filter(|c| !matches!(c, '\\' | '"' | ';') && !c.is_control())
        .take(36)
        .collect();
    if name.trim().is_empty() {
        format!("Player{client_num}")
    } else {
        name
    }
}

/// Pure-Rust Classic game host used when no external C `qagame.mp.*` library is present (and for
/// deterministic loopback integration tests).
///
/// Runs exact `etgold-physics::pmove` movement against the server's [`CollisionWorld`] so client
/// prediction matches server authority.
#[derive(Debug, Default)]
pub struct BuiltinClassicGameHost {
    players: HashMap<i32, BuiltinPlayer>,
    spawns: Vec<ClassicSpawnPoint>,
    inline_model_entities: Vec<i32>,
    pmove_config: PmoveConfig,
    spawn_origin: Vec3,
    last_frame_time: i32,
    votes: CallVoteManager,
}

#[derive(Debug, Clone, Copy)]
struct ClassicSpawnPoint {
    team: EntityTeam,
    origin: Vec3,
    yaw_deg: f32,
}

#[derive(Debug, Clone)]
struct BuiltinPlayer {
    pm_ps: PmovePlayerState,
    wire_ps: PlayerState,
    team: EntityTeam,
}

struct CollisionWorldPmoveAdapter<'a> {
    world: &'a dyn CollisionWorld,
    pass_entity_num: i32,
}

impl PmoveWorld for CollisionWorldPmoveAdapter<'_> {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.world.trace_world_and_entities(
            start,
            end,
            mins,
            maxs,
            self.pass_entity_num,
            content_mask,
            true,
        )
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        self.world
            .point_contents_world_and_entities(point, self.pass_entity_num)
    }
}

fn classic_team_to_wire(team: EntityTeam) -> i32 {
    match team {
        EntityTeam::Neutral => 0,
        EntityTeam::Axis => 1,
        EntityTeam::Allies => 2,
    }
}

fn publish_classic_player_info(
    engine: &mut dyn GameEngineBridge,
    client_num: i32,
    team: EntityTeam,
) {
    let Some(cs_idx) = usize::try_from(client_num)
        .ok()
        .and_then(player_configstring_index)
    else {
        return;
    };
    let name = sanitized_player_name(engine, client_num);
    let value = format!("n\\{name}\\t\\{}\\c\\0", classic_team_to_wire(team));
    engine.set_configstring(cs_idx, &value);
}

fn build_classic_player_linked_entity(
    client_num: i32,
    origin: Vec3,
    viewheight: i32,
) -> LinkedEntity {
    let (mins, maxs) = if viewheight <= CROUCH_VIEWHEIGHT {
        (CROUCH_MINS, CROUCH_MAXS)
    } else {
        (STAND_MINS, STAND_MAXS)
    };
    LinkedEntity::with_world_bounds(
        client_num,
        origin,
        Vec3::ZERO,
        mins,
        maxs,
        CONTENTS_BODY,
        None,
        ENTITYNUM_NONE,
    )
}

fn parse_classic_spawns(blocks: &[HashMap<String, String>]) -> Vec<ClassicSpawnPoint> {
    let mut primary = Vec::new();
    let mut fallback = Vec::new();
    for props in blocks {
        let Some(classname) = props.get("classname") else {
            continue;
        };
        let (is_fallback, team) = if classname.eq_ignore_ascii_case("team_CTF_redspawn") {
            (false, EntityTeam::Axis)
        } else if classname.eq_ignore_ascii_case("team_CTF_bluespawn") {
            (false, EntityTeam::Allies)
        } else if classname.eq_ignore_ascii_case("info_player_deathmatch") {
            (false, EntityTeam::Neutral)
        } else if classname.eq_ignore_ascii_case("info_player_start") {
            (true, EntityTeam::Neutral)
        } else {
            continue;
        };
        let Some(origin) = props.get("origin").and_then(|s| parse_entity_vec3(s)) else {
            continue;
        };
        let yaw_deg = props
            .get("angle")
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let spawn = ClassicSpawnPoint {
            team,
            origin,
            yaw_deg,
        };
        if is_fallback {
            fallback.push(spawn);
        } else {
            primary.push(spawn);
        }
    }
    if primary.is_empty() {
        fallback
    } else {
        primary
    }
}

impl BuiltinClassicGameHost {
    /// Create a new [`BuiltinClassicGameHost`] spawning players at `spawn_origin` when the map
    /// entity lump provides no spawn points.
    #[must_use]
    pub fn new(spawn_origin: Vec3) -> Self {
        Self {
            players: HashMap::new(),
            spawns: Vec::new(),
            inline_model_entities: Vec::new(),
            pmove_config: PmoveConfig::default(),
            spawn_origin,
            last_frame_time: 0,
            votes: CallVoteManager::default(),
        }
    }

    /// Expose a player's current `PmovePlayerState` for assertions in tests.
    #[must_use]
    pub fn player_pmove_state(&self, client_num: i32) -> Option<&PmovePlayerState> {
        self.players.get(&client_num).map(|p| &p.pm_ps)
    }

    fn pick_spawn_for(&self, client_num: i32, team: EntityTeam) -> (Vec3, f32) {
        let team_matches: Vec<&ClassicSpawnPoint> =
            self.spawns.iter().filter(|s| s.team == team).collect();
        if !team_matches.is_empty() {
            let idx = (client_num.max(0) as usize) % team_matches.len();
            return (team_matches[idx].origin, team_matches[idx].yaw_deg);
        }
        if !self.spawns.is_empty() {
            let idx = (client_num.max(0) as usize) % self.spawns.len();
            return (self.spawns[idx].origin, self.spawns[idx].yaw_deg);
        }
        (self.spawn_origin, 0.0)
    }

    fn player_entity_state(client_num: i32, player: &BuiltinPlayer) -> EntityState {
        let mut es = EntityState {
            number: client_num,
            e_type: 1, // ET_PLAYER
            client_num,
            team_num: classic_team_to_wire(player.team),
            solid: encode_player_solid(player.pm_ps.view_height),
            ..Default::default()
        };
        es.pos.tr_base = player.wire_ps.origin;
        es.pos.tr_delta = player.wire_ps.velocity;
        es.apos.tr_base = player.wire_ps.viewangles;
        es
    }
}

impl GameHost for BuiltinClassicGameHost {
    fn init(
        &mut self,
        level_time: i32,
        _random_seed: i32,
        _restart: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        for &cid in self.players.keys() {
            engine.unlink_entity(cid);
        }
        for ent_num in self.inline_model_entities.drain(..) {
            engine.unlink_entity(ent_num);
        }
        self.players.clear();
        self.last_frame_time = level_time;
        self.votes.reset(engine);

        let mut tokens = Vec::new();
        while let Some(tok) = engine.next_entity_token() {
            tokens.push(tok);
        }
        if tokens.is_empty() {
            let raw = engine.collision_world().entity_string();
            if !raw.is_empty() {
                tokens = tokenize_entity_string(raw);
            }
        }
        let blocks = parse_entity_blocks_from_tokens(&tokens);
        self.spawns = parse_classic_spawns(&blocks);
        self.inline_model_entities = link_static_inline_models(
            engine,
            &blocks,
            INLINE_BMODEL_ENTITY_BASE,
            etgold_net::ENTITYNUM_NONE,
        );
        tracing::info!(
            spawns = self.spawns.len(),
            inline_models = self.inline_model_entities.len(),
            "initialized BuiltinClassicGameHost fallback"
        );
        Ok(())
    }

    fn shutdown(&mut self, _restart: bool, engine: &mut dyn GameEngineBridge) {
        for &cid in self.players.keys() {
            engine.unlink_entity(cid);
        }
        for ent_num in self.inline_model_entities.drain(..) {
            engine.unlink_entity(ent_num);
        }
        self.players.clear();
        self.spawns.clear();
        self.last_frame_time = 0;
        self.votes.clear_local();
    }

    fn client_connect(
        &mut self,
        _client_num: i32,
        _first_time: bool,
        _is_bot: bool,
        _engine: &mut dyn GameEngineBridge,
    ) -> Result<Option<String>, ServerError> {
        Ok(None)
    }

    fn client_begin(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let team = if client_num % 2 == 0 {
            EntityTeam::Axis
        } else {
            EntityTeam::Allies
        };
        let (spawn_origin, yaw_deg) = self.pick_spawn_for(client_num, team);
        let target_angles = Vec3::new(0.0, yaw_deg, 0.0);
        let delta_wire = [0, i32::from(angle2short(yaw_deg)), 0];
        let delta_deg = Vec3::new(0.0, short2angle(delta_wire[1] as i16), 0.0);

        let pm_ps = PmovePlayerState {
            origin: spawn_origin,
            view_angles: target_angles,
            delta_angles: delta_deg,
            command_time: self.last_frame_time,
            view_height: STAND_VIEWHEIGHT,
            ..Default::default()
        };

        let mut wire_ps = PlayerState {
            client_num,
            origin: pm_ps.origin,
            viewangles: target_angles,
            delta_angles: delta_wire,
            command_time: pm_ps.command_time,
            viewheight: STAND_VIEWHEIGHT,
            team_num: classic_team_to_wire(team),
            ..Default::default()
        };
        wire_ps.stats[STAT_HEALTH] = 100;
        wire_ps.persistant[PERS_TEAM] = classic_team_to_wire(team) as i16;
        // `PERS_RESPAWNS_LEFT` (`7`): `-1` = unlimited lives (default `0` means no lives left).
        wire_ps.persistant[7] = -1;

        self.players.insert(
            client_num,
            BuiltinPlayer {
                pm_ps,
                wire_ps,
                team,
            },
        );
        publish_classic_player_info(engine, client_num, team);
        engine.link_entity(build_classic_player_linked_entity(
            client_num,
            spawn_origin,
            STAND_VIEWHEIGHT,
        ));
        Ok(())
    }

    fn client_userinfo_changed(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        if let Some(team) = self.players.get(&client_num).map(|p| p.team) {
            publish_classic_player_info(engine, client_num, team);
        }
        Ok(())
    }

    fn client_disconnect(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.players.remove(&client_num);
        engine.unlink_entity(client_num);
        if let Some(cs_idx) = usize::try_from(client_num)
            .ok()
            .and_then(player_configstring_index)
        {
            engine.set_configstring(cs_idx, "");
        }
        self.votes
            .client_disconnected(client_num, self.players.len(), engine);
        Ok(())
    }

    fn client_command(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        if self.votes.handle_client_command(
            client_num,
            self.players.len(),
            self.last_frame_time,
            engine,
        ) {
            return Ok(());
        }
        let cmd = engine.argv(0);
        if (cmd.eq_ignore_ascii_case("say") || cmd.eq_ignore_ascii_case("say_team"))
            && engine.argc() > 1
        {
            let mut msg = String::new();
            for i in 1..engine.argc() {
                if i > 1 {
                    msg.push(' ');
                }
                msg.push_str(&engine.argv(i));
            }
            let safe: String = msg
                .chars()
                .filter(|c| !c.is_control())
                .map(|c| if c == '"' { '\'' } else { c })
                .collect();
            let name = sanitized_player_name(engine, client_num);
            if cmd.eq_ignore_ascii_case("say_team") {
                let sender_team = self
                    .players
                    .get(&client_num)
                    .map_or(EntityTeam::Neutral, |p| p.team);
                let line = format!("tchat \"{name}: {safe}\"");
                let recipients: Vec<i32> = self
                    .players
                    .iter()
                    .filter(|(_, p)| sender_team == EntityTeam::Neutral || p.team == sender_team)
                    .map(|(&cid, _)| cid)
                    .collect();
                for cid in recipients {
                    engine.send_server_command(cid, &line);
                }
            } else {
                engine.send_server_command(-1, &format!("chat \"{name}: {safe}\""));
            }
        }
        Ok(())
    }

    fn client_think(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let cmd = engine.get_usercmd(client_num);
        let (new_origin, new_viewheight) = {
            let Some(player) = self.players.get_mut(&client_num) else {
                return Ok(());
            };
            let input = PmoveInput {
                server_time: cmd.server_time,
                angles: Vec3::new(
                    short2angle(cmd.angles[0] as i16),
                    short2angle(cmd.angles[1] as i16),
                    short2angle(cmd.angles[2] as i16),
                ),
                buttons: Buttons::from_bits_truncate(u32::from(cmd.buttons)),
                wbuttons: WButtons::from_bits_truncate(u32::from(cmd.wbuttons)),
                forward_move: cmd.forward_move,
                right_move: cmd.right_move,
                up_move: cmd.up_move,
                double_tap: i32::from(cmd.double_tap),
                weapon: i32::from(cmd.weapon),
            };
            let world_adapter = CollisionWorldPmoveAdapter {
                world: engine.collision_world(),
                pass_entity_num: client_num,
            };
            pmove(
                &mut player.pm_ps,
                &input,
                &world_adapter,
                &self.pmove_config,
            );
            player.wire_ps.command_time = player.pm_ps.command_time;
            player.wire_ps.origin = player.pm_ps.origin;
            player.wire_ps.velocity = player.pm_ps.velocity;
            player.wire_ps.viewangles = player.pm_ps.view_angles;
            player.wire_ps.viewheight = player.pm_ps.view_height;
            player.wire_ps.ground_entity_num = player.pm_ps.ground_entity_num;
            player.wire_ps.pm_flags = player.pm_ps.pm_flags.bits() as i32;
            (player.pm_ps.origin, player.pm_ps.view_height)
        };
        engine.link_entity(build_classic_player_linked_entity(
            client_num,
            new_origin,
            new_viewheight,
        ));
        Ok(())
    }

    fn run_frame(
        &mut self,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.last_frame_time = level_time;
        self.votes.tick(level_time, self.players.len(), engine);
        Ok(())
    }

    fn console_command(&mut self, _engine: &mut dyn GameEngineBridge) -> Result<bool, ServerError> {
        Ok(false)
    }

    fn client_player_state(&self, client_num: i32) -> PlayerState {
        self.players
            .get(&client_num)
            .map(|p| p.wire_ps.clone())
            .unwrap_or_else(|| PlayerState {
                client_num,
                ..Default::default()
            })
    }

    fn snapshot_entities(&self) -> Vec<EntityState> {
        let mut ents: Vec<EntityState> = self
            .players
            .iter()
            .map(|(&client_num, player)| Self::player_entity_state(client_num, player))
            .collect();
        ents.sort_by_key(|e| e.number);
        ents
    }

    fn tracked_entities(&self) -> Vec<TrackedEntity> {
        let mut out: Vec<TrackedEntity> = self
            .players
            .iter()
            .map(|(&client_num, player)| {
                let es = Self::player_entity_state(client_num, player);
                let (mins, maxs) = if player.pm_ps.view_height <= CROUCH_VIEWHEIGHT {
                    (CROUCH_MINS, CROUCH_MAXS)
                } else {
                    (STAND_MINS, STAND_MAXS)
                };
                TrackedEntity::new(es, player.team, true, mins, maxs)
            })
            .collect();
        out.sort_by_key(|t| t.state.number);
        out
    }

    fn enforce_out_of_bounds_kill(
        &mut self,
        client_num: i32,
        _level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        let Some((spawn_origin, yaw_deg)) = self
            .players
            .get(&client_num)
            .map(|p| self.pick_spawn_for(client_num, p.team))
        else {
            return false;
        };
        if let Some(p) = self.players.get_mut(&client_num) {
            p.pm_ps.origin = spawn_origin;
            p.pm_ps.velocity = Vec3::ZERO;
            p.wire_ps.origin = spawn_origin;
            p.wire_ps.velocity = Vec3::ZERO;
            p.wire_ps.stats[STAT_HEALTH] = 100;
            p.wire_ps.viewangles = Vec3::new(0.0, yaw_deg, 0.0);
        }
        engine.link_entity(build_classic_player_linked_entity(
            client_num,
            spawn_origin,
            STAND_VIEWHEIGHT,
        ));
        true
    }
}

fn encode_player_solid(viewheight: i32) -> i32 {
    let (mins, maxs) = if viewheight <= CROUCH_VIEWHEIGHT {
        (CROUCH_MINS, CROUCH_MAXS)
    } else {
        (STAND_MINS, STAND_MAXS)
    };
    let x = (maxs.x as i32).clamp(1, 255);
    let zd = ((-mins.z) as i32).clamp(1, 255);
    let zu = ((maxs.z + 32.0) as i32).clamp(1, 255);
    (zu << 16) | (zd << 8) | x
}

/// Helper to make a NUL-safe [`CString`] without panicking on interior NULs (strips NULs).
#[must_use]
pub fn sanitize_c_string(text: &str) -> CString {
    let clean: Vec<u8> = text.bytes().filter(|&b| b != 0).collect();
    CString::new(clean).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspMap, BspModel,
        BspNode, BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };
    use etgold_physics::{CONTENTS_TRIGGER, IbspCollisionWorld, MASK_SOLID};

    use super::*;

    struct MockEngine {
        world: IbspCollisionWorld,
        now_ms: i32,
        printed: Vec<String>,
        fatal: Option<String>,
        server_cmds_raw: Vec<(i32, Vec<u8>)>,
        cvars: HashMap<String, String>,
        latched_cvars: HashMap<String, String>,
        portal_adjustments: Vec<(i32, i32, bool)>,
        vfs_files: HashMap<String, Vec<u8>>,
        open_files: HashMap<i32, (Vec<u8>, usize)>,
        next_fh: i32,
        linked: Vec<LinkedEntity>,
        unlinked: Vec<i32>,
        cvar_descriptions: HashMap<String, String>,
        sounds: Vec<(String, bool, i32)>,
    }

    impl MockEngine {
        fn new(world: IbspCollisionWorld) -> Self {
            Self {
                world,
                now_ms: 1234,
                printed: Vec::new(),
                fatal: None,
                server_cmds_raw: Vec::new(),
                cvars: HashMap::new(),
                latched_cvars: HashMap::new(),
                portal_adjustments: Vec::new(),
                vfs_files: HashMap::new(),
                open_files: HashMap::new(),
                next_fh: 1,
                linked: Vec::new(),
                unlinked: Vec::new(),
                cvar_descriptions: HashMap::new(),
                sounds: Vec::new(),
            }
        }
    }

    impl GameEngineBridge for MockEngine {
        fn print(&mut self, text: &str) {
            self.printed.push(text.to_owned());
        }
        fn error(&mut self, text: &str) {
            self.fatal = Some(text.to_owned());
        }
        fn milliseconds(&self) -> i32 {
            self.now_ms
        }
        fn cvar_set(&mut self, name: &str, value: &str) {
            self.cvars.insert(name.to_owned(), value.to_owned());
        }
        fn cvar_integer(&self, name: &str) -> i32 {
            self.cvars
                .get(name)
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(0)
        }
        fn cvar_string(&self, name: &str) -> String {
            self.cvars.get(name).cloned().unwrap_or_default()
        }
        fn cvar_latched_string(&self, name: &str) -> String {
            self.latched_cvars
                .get(name)
                .cloned()
                .unwrap_or_else(|| self.cvar_string(name))
        }
        fn argc(&self) -> usize {
            0
        }
        fn argv(&self, _index: usize) -> String {
            String::new()
        }
        fn send_console_command(&mut self, _exec_when: i32, _text: &str) {}
        fn drop_client(&mut self, _client_num: i32, _reason: &str) {}
        fn send_server_command(&mut self, _client_num: i32, _text: &str) {}
        fn send_server_command_bytes(&mut self, client_num: i32, raw: &[u8]) {
            self.server_cmds_raw.push((client_num, raw.to_vec()));
        }
        fn set_configstring(&mut self, _index: u16, _value: &str) {}
        fn get_configstring(&self, _index: u16) -> String {
            String::new()
        }
        fn get_userinfo(&self, _client_num: i32) -> String {
            String::new()
        }
        fn set_userinfo(&mut self, _client_num: i32, _value: &str) {}
        fn get_serverinfo(&self) -> String {
            String::new()
        }
        fn trace(
            &self,
            start: Vec3,
            end: Vec3,
            _mins: Vec3,
            _maxs: Vec3,
            pass_entity_num: i32,
            content_mask: u32,
            capsule: bool,
        ) -> TraceResult {
            let mut tr = TraceResult::clear(end);
            tr.entity_num = pass_entity_num;
            tr.contents = content_mask;
            tr.fraction = if capsule { 0.25 } else { 0.5 };
            tr.end_pos = start.lerp(end, tr.fraction);
            tr
        }
        fn point_contents(&self, point: Vec3, pass_entity_num: i32) -> u32 {
            self.world
                .point_contents_world_and_entities(point, pass_entity_num)
        }
        fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool {
            self.world.in_pvs(p1, p2)
        }
        fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool {
            self.world.in_pvs_ignore_portals(p1, p2)
        }
        fn adjust_area_portal_state(&mut self, area1: i32, area2: i32, open: bool) {
            self.portal_adjustments.push((area1, area2, open));
            self.world.adjust_area_portal_state(area1, area2, open);
        }
        fn areas_connected(&self, area1: i32, area2: i32) -> bool {
            self.world.areas_connected(area1, area2)
        }
        fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32> {
            self.world.entities_in_box(mins, maxs, max_count)
        }
        fn get_usercmd(&self, _client_num: i32) -> UserCmd {
            UserCmd::default()
        }
        fn next_entity_token(&mut self) -> Option<String> {
            None
        }
        fn fs_get_file_list(&self, _dir: &str, _ext: &str) -> Vec<String> {
            Vec::new()
        }
        fn fs_open_read(&mut self, path: &str) -> Option<(i32, i32)> {
            let data = self.vfs_files.get(path)?.clone();
            let len = data.len() as i32;
            let fh = self.next_fh;
            self.next_fh += 1;
            self.open_files.insert(fh, (data, 0));
            Some((fh, len))
        }
        fn fs_read(&mut self, handle: i32, len: usize) -> Vec<u8> {
            let Some((data, cursor)) = self.open_files.get_mut(&handle) else {
                return Vec::new();
            };
            let take = data.len().saturating_sub(*cursor).min(len);
            let out = data[*cursor..*cursor + take].to_vec();
            *cursor += take;
            out
        }
        fn fs_close(&mut self, handle: i32) {
            self.open_files.remove(&handle);
        }
        fn set_brush_model(
            &mut self,
            _entity_num: i32,
            model_name: &str,
        ) -> Option<(i32, Vec3, Vec3)> {
            let idx = model_name.strip_prefix('*')?.parse::<usize>().ok()?;
            let (mins, maxs) = self.world.inline_model_bounds(idx)?;
            Some((idx as i32, mins, maxs))
        }
        fn link_entity(&mut self, entity: LinkedEntity) {
            self.linked.push(entity);
            self.world.link_entity(entity);
        }
        fn unlink_entity(&mut self, entity_num: i32) {
            self.unlinked.push(entity_num);
            self.world.unlink_entity(entity_num);
        }
        fn register_sound(&mut self, sample: &str, compressed: bool) -> i32 {
            let duration_ms = (sample.len() as i32) * 100;
            self.sounds
                .push((sample.to_owned(), compressed, duration_ms));
            self.sounds.len() as i32
        }
        fn get_sound_length(&self, sfx_handle: i32) -> i32 {
            usize::try_from(sfx_handle)
                .ok()
                .and_then(|h| h.checked_sub(1))
                .and_then(|idx| self.sounds.get(idx))
                .map_or(0, |&(_, _, ms)| ms)
        }
        fn cvar_set_description(&mut self, name: &str, description: &str) {
            self.cvar_descriptions
                .insert(name.to_owned(), description.to_owned());
        }
        fn collision_world(&self) -> &dyn CollisionWorld {
            &self.world
        }
        fn fatal_error(&self) -> Option<&str> {
            self.fatal.as_deref()
        }
    }

    fn make_two_area_bmodel_world() -> IbspCollisionWorld {
        let shaders = vec![BspShader {
            name: "textures/test/solid".to_owned(),
            surface_flags: 0,
            content_flags: CONTENTS_SOLID as i32,
        }];
        let mut planes = vec![BspPlane {
            normal: Vec3::X,
            dist: 0.0,
        }];
        let mut brush_sides = Vec::new();
        let mut brushes = Vec::new();

        let bmodel_mins = Vec3::new(-16.0, -16.0, -16.0);
        let bmodel_maxs = Vec3::new(16.0, 16.0, 16.0);
        let faces = [
            (Vec3::X, bmodel_maxs.x),
            (-Vec3::X, -bmodel_mins.x),
            (Vec3::Y, bmodel_maxs.y),
            (-Vec3::Y, -bmodel_mins.y),
            (Vec3::Z, bmodel_maxs.z),
            (-Vec3::Z, -bmodel_mins.z),
        ];
        let first_side = brush_sides.len() as i32;
        for (normal, dist) in faces {
            let plane_num = planes.len() as i32;
            planes.push(BspPlane { normal, dist });
            brush_sides.push(BspBrushSide {
                plane_num,
                shader_num: 0,
            });
        }
        brushes.push(BspBrush {
            first_side,
            num_sides: 6,
            shader_num: 0,
        });

        let nodes = vec![BspNode {
            plane: 0,
            children: [-2, -1], // x >= 0 -> leaf 1 (area 1), x < 0 -> leaf 0 (area 0)
            mins: [-256, -256, -256],
            maxs: [256, 256, 256],
        }];
        let leaves = vec![
            BspLeaf {
                cluster: 0,
                area: 0,
                mins: [-256, -256, -256],
                maxs: [0, 256, 256],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: 0,
            },
            BspLeaf {
                cluster: 1,
                area: 1,
                mins: [0, -256, -256],
                maxs: [256, 256, 256],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: 0,
            },
        ];
        let models = vec![
            BspModel {
                mins: Vec3::splat(-256.0),
                maxs: Vec3::splat(256.0),
                first_face: 0,
                num_faces: 0,
                first_brush: 0,
                num_brushes: 0,
            },
            BspModel {
                mins: bmodel_mins,
                maxs: bmodel_maxs,
                first_face: 0,
                num_faces: 0,
                first_brush: 0,
                num_brushes: 1,
            },
        ];
        let bsp = BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders,
            planes,
            nodes,
            leaves,
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models,
            brushes,
            brush_sides,
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        };
        IbspCollisionWorld::from_bsp(&bsp, "")
    }

    fn zeroed_shared_entity() -> CSharedEntity {
        // SAFETY: `CSharedEntity` is a `#[repr(C)]` POD struct of integer/float primitives where
        // all-zero bytes are a valid state.
        unsafe { std::mem::zeroed() }
    }

    static AFTER_G_ERROR_EXECUTED: AtomicBool = AtomicBool::new(false);

    #[allow(clippy::too_many_arguments)]
    unsafe extern "C" fn fake_vm_main(
        cmd: c_int,
        a0: c_int,
        a1: c_int,
        _a2: c_int,
        _a3: c_int,
        _a4: c_int,
        _a5: c_int,
        _a6: c_int,
        a7: c_int,
        a8: c_int,
        _a9: c_int,
        _a10: c_int,
        a11: c_int,
    ) -> isize {
        if cmd == 0 {
            return (a0 + a1 + a7 + a8 + a11) as isize;
        }
        let msg = b"fatal qagame boom\0";
        // SAFETY: Called under `ActiveCallGuard` + `etgold_vm_call_guarded` with a valid C string.
        unsafe {
            etgold_qagame_syscall(game_import::G_ERROR, msg.as_ptr());
        }
        AFTER_G_ERROR_EXECUTED.store(true, Ordering::SeqCst);
        99
    }

    #[test]
    fn variadic_trampoline_dispatches_multi_arg_syscalls() {
        let mut engine = MockEngine::new(IbspCollisionWorld::empty());
        engine.now_ms = 4321;
        engine.cvars.insert("g_gametype".to_owned(), "2".to_owned());
        engine
            .latched_cvars
            .insert("g_gametype".to_owned(), "4".to_owned());
        let mut host = NativeHostContext::default();
        let guard = ActiveCallGuard::install(&mut engine, &mut host);

        // 0-arg syscall: G_MILLISECONDS
        // SAFETY: `ActiveCallGuard` is installed and arg count matches `G_MILLISECONDS`.
        let ms = unsafe { etgold_qagame_syscall(game_import::G_MILLISECONDS) };
        assert_eq!(ms, 4321);

        // 1-arg syscall: G_PRINT with Latin-1 bytes (no U+FFFD corruption)
        let msg = b"W\xfcrzburg\0";
        // SAFETY: Valid NUL-terminated C string for `G_PRINT`.
        unsafe { etgold_qagame_syscall(game_import::G_PRINT, msg.as_ptr()) };

        // 2-arg syscall: G_SEND_SERVER_COMMAND preserves raw Latin-1 bytes
        let cmd = b"chat \"J\xf6rg\"\0";
        // SAFETY: Valid `int` clientNum and NUL-terminated C string for `G_SEND_SERVER_COMMAND`.
        unsafe {
            etgold_qagame_syscall(
                game_import::G_SEND_SERVER_COMMAND,
                -1 as c_int,
                cmd.as_ptr(),
            );
        }

        // 3-arg syscall: G_CVAR_LATCHED_VARIABLE_STRING_BUFFER returns latched value ("4")
        let cname = b"g_gametype\0";
        let mut buf = [0u8; 32];
        // SAFETY: Valid C string name and writable 32-byte buffer.
        unsafe {
            etgold_qagame_syscall(
                game_import::G_CVAR_LATCHED_VARIABLE_STRING_BUFFER,
                cname.as_ptr(),
                buf.as_mut_ptr(),
                buf.len() as c_int,
            );
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        assert_eq!(&buf[..end], b"4");

        // 7-arg syscall: G_TRACE (exercises register + stack variadic args)
        let mut tr = CTrace::default();
        let start = [0.0f32, 0.0, 0.0];
        let mins = [-16.0f32, -16.0, -24.0];
        let maxs = [16.0f32, 16.0, 48.0];
        let end_pt = [100.0f32, 0.0, 0.0];
        // SAFETY: All 5 pointers and 2 `c_int` args match `G_TRACE`.
        unsafe {
            etgold_qagame_syscall(
                game_import::G_TRACE,
                std::ptr::from_mut(&mut tr),
                start.as_ptr(),
                mins.as_ptr(),
                maxs.as_ptr(),
                end_pt.as_ptr(),
                42 as c_int,
                MASK_SOLID as c_int,
            );
        }
        assert_eq!(tr.entity_num, 42);
        assert_eq!(tr.contents, MASK_SOLID as i32);
        assert_eq!(tr.fraction, 0.5);

        drop(guard);
        assert_eq!(engine.printed, vec!["Würzburg"]);
        assert_eq!(
            engine.server_cmds_raw,
            vec![(-1, b"chat \"J\xf6rg\"".to_vec())]
        );
    }

    #[test]
    fn guarded_vm_call_unwinds_on_g_error_without_returning_to_caller() {
        AFTER_G_ERROR_EXECUTED.store(false, Ordering::SeqCst);
        let mut engine = MockEngine::new(IbspCollisionWorld::empty());
        let mut host = NativeHostContext::default();
        let guard = ActiveCallGuard::install(&mut engine, &mut host);

        let mut args = [0 as c_int; 12];
        args[0] = 10;
        args[1] = 20;
        args[7] = 3;
        args[8] = 4;
        args[11] = 5;
        let mut out: isize = 0;
        // SAFETY: `fake_vm_main` matches `VmMainFn` and `args` has 12 `c_int` entries.
        let ok = unsafe { etgold_vm_call_guarded(fake_vm_main, 0, args.as_ptr(), &mut out) };
        assert_eq!(ok, 1);
        assert_eq!(out, 42);

        // SAFETY: `fake_vm_main(1, ...)` triggers `G_ERROR`, which must longjmp out cleanly.
        let ok_err = unsafe { etgold_vm_call_guarded(fake_vm_main, 1, args.as_ptr(), &mut out) };
        assert_eq!(ok_err, 0);
        assert_eq!(out, 0);
        assert!(
            !AFTER_G_ERROR_EXECUTED.load(Ordering::SeqCst),
            "code after G_ERROR inside vmMain must never execute"
        );
        drop(guard);
        assert_eq!(engine.fatal_error(), Some("fatal qagame boom"));
    }

    #[test]
    fn read_c_str_is_bounded_and_preserves_latin1() {
        let non_nul_buf: [u8; 5] = [b'A', b'B', 0xFC, b'C', b'D'];
        let ptr = non_nul_buf.as_ptr() as isize;
        // SAFETY: `non_nul_buf` has 5 readable bytes; capping to 3 stops before reading out of bounds.
        let raw = unsafe { read_c_bytes(ptr, 3) };
        assert_eq!(raw, b"AB\xfc");
        // SAFETY: Same 3-byte bounded read.
        let decoded = unsafe { read_c_str(ptr, 3) };
        assert_eq!(decoded, "ABü");
    }

    #[test]
    fn host_context_is_scoped_per_instance_and_resets_cleanly() {
        let mut engine = MockEngine::new(IbspCollisionWorld::empty());
        engine
            .vfs_files
            .insert("scripts/test.script".to_owned(), b"alpha 123".to_vec());

        let mut host_a = NativeHostContext::default();
        let mut host_b = NativeHostContext::default();
        let fake_ents = 0u64;
        let fake_clients = 0u64;

        let handle_a = {
            let _guard = ActiveCallGuard::install(&mut engine, &mut host_a);
            let path = b"scripts/test.script\0";
            // SAFETY: Valid syscall arguments under `ActiveCallGuard` for `host_a`.
            unsafe {
                etgold_qagame_syscall(
                    game_import::G_LOCATE_GAME_DATA,
                    std::ptr::from_ref(&fake_ents),
                    32 as c_int,
                    512 as c_int,
                    std::ptr::from_ref(&fake_clients),
                    2048 as c_int,
                );
                etgold_qagame_syscall(game_import::BOTLIB_PC_LOAD_SOURCE, path.as_ptr()) as c_int
            }
        };
        assert!(handle_a > 0);
        assert_eq!(host_a.located.num_gentities, 32);
        assert_eq!(host_b.located.num_gentities, 0);

        // `host_b` must NOT see `host_a`'s PC source handle.
        {
            let _guard = ActiveCallGuard::install(&mut engine, &mut host_b);
            let mut tok = CPcToken::default();
            // SAFETY: Valid `CPcToken` pointer under `ActiveCallGuard` for `host_b`.
            let read_ok = unsafe {
                etgold_qagame_syscall(
                    game_import::BOTLIB_PC_READ_TOKEN,
                    handle_a,
                    std::ptr::from_mut(&mut tok),
                )
            };
            assert_eq!(read_ok, 0);
        }

        // `reset()` clears located data, pc sources, and cached entity areas.
        host_a.entity_areas.insert(7, (0, 1));
        host_a.reset();
        assert_eq!(host_a.located.num_gentities, 0);
        assert!(host_a.entity_areas.is_empty());
        assert!(host_a.pc_sources.read_token(handle_a).is_none());
    }

    #[test]
    fn brush_model_solid_gating_entity_contact_and_area_portals() {
        let mut engine = MockEngine::new(make_two_area_bmodel_world());
        let mut host = NativeHostContext::default();

        let mut door = zeroed_shared_entity();
        door.s.number = 40;
        let model_name = b"*1\0";

        let mut trigger = zeroed_shared_entity();
        trigger.s.number = 41;
        trigger.r.mins = [-10.0, -10.0, -10.0];
        trigger.r.maxs = [10.0, 10.0, 10.0];
        trigger.r.contents = CONTENTS_TRIGGER as i32;

        let mut body = zeroed_shared_entity();
        body.s.number = 42;
        body.r.mins = [-18.0, -18.0, -24.0];
        body.r.maxs = [18.0, 18.0, 48.0];
        body.r.contents = CONTENTS_BODY as i32;

        {
            let _guard = ActiveCallGuard::install(&mut engine, &mut host);

            // `G_SET_BRUSH_MODEL` sets `r.contents = -1`, links, and caches `(0, 1)` areas.
            // SAFETY: Valid `CSharedEntity` and `"*1"` C string.
            unsafe {
                etgold_qagame_syscall(
                    game_import::G_SET_BRUSH_MODEL,
                    std::ptr::from_mut(&mut door),
                    model_name.as_ptr(),
                );
            }
            assert_eq!(door.r.contents, -1);
            assert_eq!(door.r.bmodel, 1);
            assert_eq!(door.s.solid, 0x00ff_ffff);

            // Unlink the door (e.g. destructible wall), then open its area portal via cached areas.
            // SAFETY: Valid `CSharedEntity` pointer.
            unsafe {
                etgold_qagame_syscall(game_import::G_UNLINKENTITY, std::ptr::from_mut(&mut door));
                etgold_qagame_syscall(
                    game_import::G_ADJUST_AREA_PORTAL_STATE,
                    std::ptr::from_mut(&mut door),
                    1 as c_int,
                );
            }

            // Non-bmodel trigger must NOT encode `s.solid`; `CONTENTS_BODY` MUST encode `s.solid`.
            // SAFETY: Valid `CSharedEntity` pointers.
            unsafe {
                etgold_qagame_syscall(game_import::G_LINKENTITY, std::ptr::from_mut(&mut trigger));
                etgold_qagame_syscall(game_import::G_LINKENTITY, std::ptr::from_mut(&mut body));
            }
            assert_eq!(trigger.s.solid, 0);
            assert_ne!(body.s.solid, 0);

            // `G_ENTITY_CONTACT` & `G_ENTITY_CONTACTCAPSULE` on inline bmodel `*1` ([-16..16]^3).
            let hit_mins = [-4.0f32, -4.0, -4.0];
            let hit_maxs = [4.0f32, 4.0, 4.0];
            let miss_mins = [50.0f32, 50.0, 50.0];
            let miss_maxs = [60.0f32, 60.0, 60.0];
            // SAFETY: Valid `vec3_t` and `CSharedEntity` pointers.
            let (bmodel_hit, bmodel_miss, bmodel_cap_hit, box_hit, box_cap_miss) = unsafe {
                (
                    etgold_qagame_syscall(
                        game_import::G_ENTITY_CONTACT,
                        hit_mins.as_ptr(),
                        hit_maxs.as_ptr(),
                        std::ptr::from_ref(&door),
                    ),
                    etgold_qagame_syscall(
                        game_import::G_ENTITY_CONTACT,
                        miss_mins.as_ptr(),
                        miss_maxs.as_ptr(),
                        std::ptr::from_ref(&door),
                    ),
                    etgold_qagame_syscall(
                        game_import::G_ENTITY_CONTACTCAPSULE,
                        hit_mins.as_ptr(),
                        hit_maxs.as_ptr(),
                        std::ptr::from_ref(&door),
                    ),
                    etgold_qagame_syscall(
                        game_import::G_ENTITY_CONTACT,
                        hit_mins.as_ptr(),
                        hit_maxs.as_ptr(),
                        std::ptr::from_ref(&trigger),
                    ),
                    etgold_qagame_syscall(
                        game_import::G_ENTITY_CONTACTCAPSULE,
                        miss_mins.as_ptr(),
                        miss_maxs.as_ptr(),
                        std::ptr::from_ref(&trigger),
                    ),
                )
            };
            assert_eq!(bmodel_hit, 1);
            assert_eq!(bmodel_miss, 0);
            assert_eq!(bmodel_cap_hit, 1);
            assert_eq!(box_hit, 1);
            assert_eq!(box_cap_miss, 0);
        }

        assert_eq!(host.entity_areas.get(&40), Some(&(0, 1)));
        assert_eq!(engine.linked.len(), 3);
        assert_eq!(engine.unlinked, vec![40]);
        assert_eq!(engine.portal_adjustments, vec![(0, 1, true)]);
        assert!(engine.areas_connected(0, 1));
    }

    #[test]
    fn trigger_bmodel_override_contents_hits_trigger_trace_and_skips_solid_trace() {
        let mut engine = MockEngine::new(make_two_area_bmodel_world());
        let mut host = NativeHostContext::default();
        let mut ents = [zeroed_shared_entity(); 44];
        ents[43].s.number = 43;
        ents[43].r.owner_num = etgold_net::ENTITYNUM_NONE;

        {
            let _guard = ActiveCallGuard::install(&mut engine, &mut host);
            // SAFETY: `ents` lives across the `G_LOCATE_GAME_DATA`, `G_SET_BRUSH_MODEL`,
            // `G_LINKENTITY`, and `G_TRACE` calls below.
            unsafe {
                etgold_qagame_syscall(
                    game_import::G_LOCATE_GAME_DATA,
                    ents.as_mut_ptr(),
                    ents.len() as c_int,
                    std::mem::size_of::<CSharedEntity>() as c_int,
                    std::ptr::null_mut::<u8>(),
                    0 as c_int,
                );
                etgold_qagame_syscall(
                    game_import::G_SET_BRUSH_MODEL,
                    std::ptr::from_mut(&mut ents[43]),
                    c"*1".as_ptr(),
                );
                // Match `SP_trigger_objective_info`: override `r.contents = CONTENTS_TRIGGER` on
                // an inline bmodel whose BSP brush shader only has `CONTENTS_SOLID`.
                ents[43].r.contents = CONTENTS_TRIGGER as i32;
                etgold_qagame_syscall(game_import::G_LINKENTITY, std::ptr::from_mut(&mut ents[43]));

                let start = [-40.0f32, 0.0, 0.0];
                let end = [0.0f32, 0.0, 0.0];
                let mut tr_trigger = CTrace::default();
                etgold_qagame_syscall(
                    game_import::G_TRACE,
                    std::ptr::from_mut(&mut tr_trigger),
                    start.as_ptr(),
                    std::ptr::null::<f32>(),
                    std::ptr::null::<f32>(),
                    end.as_ptr(),
                    0 as c_int,
                    CONTENTS_TRIGGER as c_int,
                );
                assert_eq!(tr_trigger.entity_num, 43);
                assert!(tr_trigger.fraction < 1.0);
                assert_eq!(tr_trigger.contents as u32, CONTENTS_TRIGGER);

                let mut tr_solid = CTrace::default();
                etgold_qagame_syscall(
                    game_import::G_TRACE,
                    std::ptr::from_mut(&mut tr_solid),
                    start.as_ptr(),
                    std::ptr::null::<f32>(),
                    std::ptr::null::<f32>(),
                    end.as_ptr(),
                    0 as c_int,
                    MASK_SOLID as c_int,
                );
                assert_ne!(tr_solid.entity_num, 43);

                let inside = [0.0f32, 0.0, 0.0];
                let pc = etgold_qagame_syscall(
                    game_import::G_POINT_CONTENTS,
                    inside.as_ptr(),
                    0 as c_int,
                ) as u32;
                assert_ne!(pc & CONTENTS_TRIGGER, 0);
            }
        }
    }

    #[test]
    fn bot_alloc_returns_minus_one_and_bot_free_returns_zero() {
        let mut engine = MockEngine::new(IbspCollisionWorld::empty());
        let mut host = NativeHostContext::default();
        let _guard = ActiveCallGuard::install(&mut engine, &mut host);

        // SAFETY: Valid `c_int` argument matching `G_BOT_ALLOCATE_CLIENT` / `G_BOT_FREE_CLIENT`.
        let (alloc_ret, free_ret) = unsafe {
            (
                etgold_qagame_syscall(game_import::G_BOT_ALLOCATE_CLIENT, 0 as c_int),
                etgold_qagame_syscall(game_import::G_BOT_FREE_CLIENT, 0 as c_int),
            )
        };
        assert_eq!(alloc_ret, -1);
        assert_eq!(free_ret, 0);
    }

    #[test]
    fn real_time_calendar_breakdown_and_trap() {
        let epoch = CQTime::from_unix_secs(0);
        assert_eq!(
            epoch,
            CQTime {
                tm_sec: 0,
                tm_min: 0,
                tm_hour: 0,
                tm_mday: 1,
                tm_mon: 0,
                tm_year: 70,
                tm_wday: 4,
                tm_yday: 0,
                tm_isdst: 0,
            }
        );

        // 2000-02-29 00:00:00 UTC (leap day, Tuesday)
        let leap_2000 = CQTime::from_unix_secs(951_782_400);
        assert_eq!(leap_2000.tm_year, 100);
        assert_eq!(leap_2000.tm_mon, 1);
        assert_eq!(leap_2000.tm_mday, 29);
        assert_eq!(leap_2000.tm_wday, 2);
        assert_eq!(leap_2000.tm_yday, 59);

        // 2024-03-01 00:00:00 UTC (day after leap day, Friday)
        let mar_2024 = CQTime::from_unix_secs(1_709_251_200);
        assert_eq!(mar_2024.tm_year, 124);
        assert_eq!(mar_2024.tm_mon, 2);
        assert_eq!(mar_2024.tm_mday, 1);
        assert_eq!(mar_2024.tm_wday, 5);
        assert_eq!(mar_2024.tm_yday, 60);

        let mut engine = MockEngine::new(IbspCollisionWorld::empty());
        let mut host = NativeHostContext::default();
        let _guard = ActiveCallGuard::install(&mut engine, &mut host);

        let mut qtime = CQTime::default();
        // SAFETY: Valid writable `CQTime` pointer and null pointer probe.
        let (secs, secs_null) = unsafe {
            (
                etgold_qagame_syscall(game_import::G_REAL_TIME, std::ptr::from_mut(&mut qtime)),
                etgold_qagame_syscall(game_import::G_REAL_TIME, std::ptr::null_mut::<CQTime>()),
            )
        };
        assert!(secs > 1_700_000_000);
        assert!(secs_null >= secs);
        assert!(qtime.tm_year >= 123);
        assert!((0..=11).contains(&qtime.tm_mon));
        assert!((1..=31).contains(&qtime.tm_mday));
    }

    #[test]
    fn builtin_classic_host_uses_level_time_not_milliseconds() {
        let mut engine = MockEngine::new(IbspCollisionWorld::empty());
        engine.now_ms = 500_000;

        let mut host = BuiltinClassicGameHost::new(Vec3::new(0.0, 0.0, 32.0));
        host.init(100, 1, false, &mut engine).expect("init");
        host.run_frame(250, &mut engine).expect("run_frame");
        host.client_begin(0, &mut engine).expect("client_begin");

        let ps = host.client_player_state(0);
        assert_eq!(ps.command_time, 250);
    }

    #[test]
    fn validated_strided_ptr_and_client_slot_clamp() {
        let stride = std::mem::size_of::<CPlayerState>();
        let mut buf: [CPlayerState; 2] = [
            // SAFETY: `CPlayerState` is a `#[repr(C)]` POD struct of integer/float primitives.
            unsafe { std::mem::zeroed() },
            // SAFETY: Same POD invariant.
            unsafe { std::mem::zeroed() },
        ];
        buf[0].client_num = 7;
        buf[1].client_num = 8;
        let base = buf.as_ptr() as usize;

        assert!(validated_strided_ptr::<CPlayerState>(0, stride, 0).is_none());
        assert!(validated_strided_ptr::<CPlayerState>(base, stride - 1, 0).is_none());
        assert!(validated_strided_ptr::<CPlayerState>(base, stride, usize::MAX).is_none());
        assert!(validated_strided_ptr::<CPlayerState>(usize::MAX - 4, stride, 1).is_none());
        assert!(validated_strided_ptr::<CPlayerState>(base + 1, stride, 0).is_none());
        assert!(validated_strided_ptr::<CPlayerState>(base, stride, 1).is_some());

        // `NativeGameHost::client_player_state` clamps at `CLASSIC_MAX_CLIENTS` (64).
        let mut host = NativeGameHost {
            path: PathBuf::new(),
            loaded: None,
            host_ctx: NativeHostContext {
                located: LocatedGameData {
                    gentities: 0,
                    num_gentities: 0,
                    gentity_size: 0,
                    clients: base,
                    client_size: stride,
                },
                ..NativeHostContext::default()
            },
            fatal_error: None,
        };
        assert_eq!(host.client_player_state(0).client_num, 7);
        assert_eq!(host.client_player_state(1).client_num, 8);
        let oob = host.client_player_state(CLASSIC_MAX_CLIENTS as i32);
        assert_eq!(oob.client_num, CLASSIC_MAX_CLIENTS as i32);
        assert_eq!(oob.origin, Vec3::ZERO);

        // `set_client_ping` writes `CPlayerState::ping` safely within `CLASSIC_MAX_CLIENTS`.
        host.set_client_ping(1, 42);
        host.set_client_ping(CLASSIC_MAX_CLIENTS as i32, 999);
        assert_eq!(buf[0].ping, 0);
        assert_eq!(buf[1].ping, 42);
    }

    #[test]
    fn et_legacy_version_encoding_and_vm_ext_discovery_traps() {
        assert_eq!(etl_version(2, 83, 2, 0), 0x0253_0200);
        assert_eq!(ET_LEGACY_SERVER_VERSION_INT, 0x0253_0200);

        let mut engine = MockEngine::new(IbspCollisionWorld::empty());
        engine.cvars.insert("g_warmup".to_owned(), "20".to_owned());
        let mut host = NativeHostContext::default();

        {
            let _guard = ActiveCallGuard::install(&mut engine, &mut host);

            let query_ext = |key: &[u8]| -> Option<String> {
                let mut buf = [0u8; 128];
                // SAFETY: Valid writable buffer and NUL-terminated key string under
                // `ActiveCallGuard`.
                let found = unsafe {
                    etgold_qagame_syscall(
                        game_import::TRAP_GETVALUE,
                        buf.as_mut_ptr(),
                        buf.len() as c_int,
                        key.as_ptr(),
                    )
                };
                if found == 0 {
                    return None;
                }
                let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                Some(String::from_utf8_lossy(&buf[..end]).into_owned())
            };

            assert_eq!(
                query_ext(b"trap_DemoSupport_Game\0").as_deref(),
                Some("701")
            );
            assert_eq!(
                query_ext(b"trap_SnapshotCallbackExt_Game\0").as_deref(),
                Some("702")
            );
            assert_eq!(
                query_ext(b"trap_SnapshotSetClientMask_Game\0").as_deref(),
                Some("703")
            );
            assert_eq!(
                query_ext(b"trap_Cvar_SetDescription_Game\0").as_deref(),
                Some("704")
            );
            let ver = query_ext(b"engine_version\0").expect("engine_version");
            assert!(ver.starts_with("ET Legacy v2.83.2 ETGold/"));

            let demo_cmd = b"status\0";
            let cvar_name = b"g_warmup\0";
            let cvar_desc = b"Warmup duration in seconds\0";
            // SAFETY: Valid variadic syscall arguments matching traps 701..704.
            let (demo_ret, cb_ret) = unsafe {
                let r1 = etgold_qagame_syscall(game_import::G_DEMOSUPPORT, demo_cmd.as_ptr());
                let r2 = etgold_qagame_syscall(game_import::G_SNAPSHOT_CALLBACK_EXT, 1 as c_int);
                etgold_qagame_syscall(
                    game_import::G_SNAPSHOT_SETCLIENTMASK,
                    12 as c_int,
                    0x0000_0005_0000_000Au64 as isize,
                );
                etgold_qagame_syscall(
                    game_import::G_CVAR_SETDESCRIPTION,
                    cvar_name.as_ptr(),
                    cvar_desc.as_ptr(),
                );
                (r1, r2)
            };
            assert_eq!(demo_ret, 0);
            assert_eq!(cb_ret, 1);
        }

        let expected_mask = (0x0000_0005_0000_000Au64 as isize) as u64;
        assert!(host.snapshot_callback_ext);
        assert_eq!(
            host.entity_client_masks.get(&12).copied(),
            Some(expected_mask)
        );
        // `G_CVAR_SETDESCRIPTION` must record description without clobbering the cvar value.
        assert_eq!(engine.cvar_string("g_warmup"), "20");
        assert_eq!(
            engine.cvar_descriptions.get("g_warmup").map(String::as_str),
            Some("Warmup duration in seconds")
        );
    }

    #[test]
    fn secondary_math_string_and_sound_traps() {
        let mut engine = MockEngine::new(IbspCollisionWorld::empty());
        let mut host = NativeHostContext::default();
        let _guard = ActiveCallGuard::install(&mut engine, &mut host);

        // `G_REGISTERSOUND` (49) & `G_GET_SOUND_LENGTH` (50)
        let sample = b"sound/weapons/mp40.wav\0";
        // SAFETY: Valid C string and `c_int` arguments for traps 49/50.
        let sfx = unsafe {
            etgold_qagame_syscall(game_import::G_REGISTERSOUND, sample.as_ptr(), 1 as c_int)
        };
        assert_eq!(sfx, 1);
        // SAFETY: Valid handle argument for trap 50.
        let duration =
            unsafe { etgold_qagame_syscall(game_import::G_GET_SOUND_LENGTH, sfx as c_int) };
        assert_eq!(duration, 2200);

        // `G_STRNCPY` (102) copies and NUL-pads remainder
        let src = b"abc\0";
        let mut dst = [b'X'; 8];
        // SAFETY: Valid readable `src`, writable `dst`, and `size_t` count.
        let ret_ptr = unsafe {
            etgold_qagame_syscall(
                game_import::G_STRNCPY,
                dst.as_mut_ptr(),
                src.as_ptr(),
                dst.len(),
            )
        };
        assert_eq!(ret_ptr, dst.as_mut_ptr() as isize);
        assert_eq!(&dst, b"abc\0\0\0\0\0");

        // Float-as-int math traps: `G_SIN`, `G_COS`, `G_ATAN2`, `G_SQRT`, `G_FLOOR`, `G_CEIL`
        let f_bits = |v: f32| -> c_int { v.to_bits() as c_int };
        let from_ret = |r: isize| -> f32 { f32::from_bits(r as u32) };
        // SAFETY: Valid `c_int` float-bit arguments for traps 103..106, 110..111.
        unsafe {
            let sin_val = from_ret(etgold_qagame_syscall(
                game_import::G_SIN,
                f_bits(std::f32::consts::FRAC_PI_2),
            ));
            let cos_val = from_ret(etgold_qagame_syscall(game_import::G_COS, f_bits(0.0)));
            let atan_val = from_ret(etgold_qagame_syscall(
                game_import::G_ATAN2,
                f_bits(1.0),
                f_bits(1.0),
            ));
            let sqrt_val = from_ret(etgold_qagame_syscall(game_import::G_SQRT, f_bits(9.0)));
            let floor_val = from_ret(etgold_qagame_syscall(game_import::G_FLOOR, f_bits(2.7)));
            let ceil_val = from_ret(etgold_qagame_syscall(game_import::G_CEIL, f_bits(2.2)));
            assert!((sin_val - 1.0).abs() < 1e-5);
            assert!((cos_val - 1.0).abs() < 1e-5);
            assert!((atan_val - std::f32::consts::FRAC_PI_4).abs() < 1e-5);
            assert!((sqrt_val - 3.0).abs() < 1e-5);
            assert_eq!(floor_val, 2.0);
            assert_eq!(ceil_val, 3.0);
        }

        // `G_MATRIXMULTIPLY` (107)
        let m1 = [[1.0f32, 2.0, 0.0], [0.0, 1.0, 3.0], [0.0, 0.0, 1.0]];
        let m2 = [[2.0f32, 0.0, 0.0], [0.0, 2.0, 0.0], [1.0, 0.0, 2.0]];
        let mut m_out = [[0.0f32; 3]; 3];
        // SAFETY: Valid `float[3][3]` pointers for `G_MATRIXMULTIPLY`.
        unsafe {
            etgold_qagame_syscall(
                game_import::G_MATRIXMULTIPLY,
                std::ptr::from_ref(&m1),
                std::ptr::from_ref(&m2),
                std::ptr::from_mut(&mut m_out),
            );
        }
        assert_eq!(m_out[0], [2.0, 4.0, 0.0]);
        assert_eq!(m_out[1], [3.0, 2.0, 6.0]);
        assert_eq!(m_out[2], [1.0, 0.0, 2.0]);

        // `G_ANGLEVECTORS` (108) with yaw=90 deg -> forward=(0,1,0), right=(1,0,0), up=(0,0,1)
        let angles = [0.0f32, 90.0, 0.0];
        let mut fwd = [0.0f32; 3];
        let mut right = [0.0f32; 3];
        let mut up = [0.0f32; 3];
        // SAFETY: Valid `vec3_t` pointers for `G_ANGLEVECTORS`.
        unsafe {
            etgold_qagame_syscall(
                game_import::G_ANGLEVECTORS,
                angles.as_ptr(),
                fwd.as_mut_ptr(),
                right.as_mut_ptr(),
                up.as_mut_ptr(),
            );
        }
        assert!((Vec3::from_array(fwd) - Vec3::Y).length() < 1e-5);
        assert!((Vec3::from_array(right) - Vec3::X).length() < 1e-5);
        assert!((Vec3::from_array(up) - Vec3::Z).length() < 1e-5);

        // `G_PERPENDICULARVECTOR` (109)
        let src_vec = [0.6f32, 0.8, 0.0];
        let mut perp = [0.0f32; 3];
        // SAFETY: Valid `vec3_t` pointers for `G_PERPENDICULARVECTOR`.
        unsafe {
            etgold_qagame_syscall(
                game_import::G_PERPENDICULARVECTOR,
                perp.as_mut_ptr(),
                src_vec.as_ptr(),
            );
        }
        let p = Vec3::from_array(perp);
        assert!((p.length() - 1.0).abs() < 1e-5);
        assert!(p.dot(Vec3::from_array(src_vec)).abs() < 1e-5);
    }

    #[test]
    fn pc_tokenizer_supports_hex_octal_punctuation_and_preprocessor() {
        let mut engine = MockEngine::new(IbspCollisionWorld::empty());
        engine.vfs_files.insert(
            "weapons/defs.h".to_owned(),
            b"#define BASE_DAMAGE 0x1A\n#define OCT_MASK 077\n#define FEATURE_ON\n".to_vec(),
        );
        engine.vfs_files.insert(
            "weapons/self.h".to_owned(),
            b"#include \"weapons/self.h\"\nreached\n".to_vec(),
        );
        engine.vfs_files.insert(
            "weapons/mp40.weap".to_owned(),
            concat!(
                "#include \"weapons/defs.h\"\n",
                "#ifdef FEATURE_ON\n",
                "damage BASE_DAMAGE\n",
                "mask OCT_MASK\n",
                "#else\n",
                "damage 999\n",
                "#endif\n",
                "#undef FEATURE_ON\n",
                "#ifndef FEATURE_ON\n",
                "rate 1.5f\n",
                "#endif\n",
                "a == b != c <= d >= e && f || g += h -> i\n",
                "#include \"weapons/self.h\"\n",
            )
            .as_bytes()
            .to_vec(),
        );

        let mut host = NativeHostContext::default();
        let _guard = ActiveCallGuard::install(&mut engine, &mut host);

        let path = b"weapons/mp40.weap\0";
        // SAFETY: Valid C filename under `ActiveCallGuard`.
        let handle = unsafe {
            etgold_qagame_syscall(game_import::BOTLIB_PC_LOAD_SOURCE, path.as_ptr()) as c_int
        };
        assert!(handle > 0);

        let mut tokens = Vec::new();
        loop {
            let mut tok = CPcToken::default();
            // SAFETY: Valid writable `CPcToken` pointer under `ActiveCallGuard`.
            let ok = unsafe {
                etgold_qagame_syscall(
                    game_import::BOTLIB_PC_READ_TOKEN,
                    handle,
                    std::ptr::from_mut(&mut tok),
                )
            };
            if ok == 0 {
                break;
            }
            let end = tok
                .string
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(tok.string.len());
            let text = String::from_utf8_lossy(&tok.string[..end]).into_owned();
            tokens.push((
                tok.token_type,
                tok.subtype,
                tok.intvalue,
                tok.floatvalue,
                text,
            ));
        }

        // `damage 0x1A`
        assert_eq!(tokens[0].4, "damage");
        assert_eq!(tokens[1].0, pc_token::TT_NUMBER);
        assert_eq!(tokens[1].1, pc_token::TT_HEX | pc_token::TT_INTEGER);
        assert_eq!(tokens[1].2, 26);
        assert_eq!(tokens[1].3, 26.0);

        // `mask 077`
        assert_eq!(tokens[2].4, "mask");
        assert_eq!(tokens[3].0, pc_token::TT_NUMBER);
        assert_eq!(tokens[3].1, pc_token::TT_OCTAL | pc_token::TT_INTEGER);
        assert_eq!(tokens[3].2, 63);
        assert_eq!(tokens[3].3, 63.0);

        // `rate 1.5f` (proves `#undef FEATURE_ON` + `#ifndef FEATURE_ON` + float suffix)
        assert_eq!(tokens[4].4, "rate");
        assert_eq!(tokens[5].0, pc_token::TT_NUMBER);
        assert_eq!(tokens[5].1, pc_token::TT_DECIMAL | pc_token::TT_FLOAT);
        assert!((tokens[5].3 - 1.5).abs() < 1e-6);

        // Multi-character punctuation with canonical id Tech 3 `P_*` subtypes
        let puncts: Vec<(&str, i32)> = tokens
            .iter()
            .filter(|t| t.0 == pc_token::TT_PUNCTUATION)
            .map(|t| (t.4.as_str(), t.1))
            .collect();
        assert_eq!(
            puncts,
            vec![
                ("==", pc_token::P_LOGIC_EQ),
                ("!=", pc_token::P_LOGIC_UNEQ),
                ("<=", pc_token::P_LOGIC_LEQ),
                (">=", pc_token::P_LOGIC_GEQ),
                ("&&", pc_token::P_LOGIC_AND),
                ("||", pc_token::P_LOGIC_OR),
                ("+=", pc_token::P_ADD_ASSIGN),
                ("->", pc_token::P_POINTERREF),
            ]
        );
        // Recursive self-include terminated cleanly within `PC_MAX_INCLUDE_DEPTH`.
        assert!(tokens.iter().any(|t| t.4 == "reached"));

        // Standalone `tokenize_pc_source` handles self-referential `#define` without looping.
        let direct = tokenize_pc_source("#define LOOP LOOP\nLOOP << 2");
        assert_eq!(direct.len(), 3);
        assert_eq!(direct[0].text, "LOOP");
        assert_eq!(direct[1].subtype, pc_token::P_LSHIFT);
        assert_eq!(direct[2].intvalue, 2);
    }

    #[test]
    fn snapshot_entities_with_meta_exposes_sv_flags_bounds_and_client_masks() {
        let mut ents = [
            zeroed_shared_entity(),
            zeroed_shared_entity(),
            zeroed_shared_entity(),
            zeroed_shared_entity(),
        ];
        // Entity 0: unlinked -> skipped
        ents[0].r.linked = 0;
        // Entity 1: SVF_NOCLIENT -> skipped
        ents[1].r.linked = 1;
        ents[1].r.sv_flags = SVF_NOCLIENT;
        // Entity 2: SVF_BROADCAST + snapshot_callback + bmodel bounds
        ents[2].r.linked = 1;
        ents[2].r.sv_flags = SVF_BROADCAST;
        ents[2].r.absmin = [-10.0, -20.0, -30.0];
        ents[2].r.absmax = [10.0, 20.0, 30.0];
        ents[2].r.snapshot_callback = 1;
        // Entity 3: SVF_CLIENTMASK with 64-bit mask overridden via `G_SNAPSHOT_SETCLIENTMASK`
        ents[3].r.linked = 1;
        ents[3].r.sv_flags = SVF_CLIENTMASK;
        ents[3].r.single_client = 0b0010;

        let mut host_ctx = NativeHostContext {
            located: LocatedGameData {
                gentities: ents.as_ptr() as usize,
                num_gentities: ents.len(),
                gentity_size: std::mem::size_of::<CSharedEntity>(),
                clients: 0,
                client_size: 0,
            },
            ..NativeHostContext::default()
        };
        host_ctx.entity_client_masks.insert(3, 1u64 << 40);

        let host = NativeGameHost {
            path: PathBuf::new(),
            loaded: None,
            host_ctx,
            fatal_error: None,
        };

        let meta = host.snapshot_entities_with_meta();
        assert_eq!(meta.len(), 2);

        assert_eq!(meta[0].entity.number, 2);
        assert_eq!(meta[0].sv_flags, SVF_BROADCAST);
        assert_eq!(meta[0].absmin, Vec3::new(-10.0, -20.0, -30.0));
        assert_eq!(meta[0].absmax, Vec3::new(10.0, 20.0, 30.0));
        assert!(meta[0].snapshot_callback);

        assert_eq!(meta[1].entity.number, 3);
        assert_eq!(meta[1].sv_flags, SVF_CLIENTMASK);
        assert_eq!(meta[1].single_client, 0b0010);
        assert_eq!(meta[1].client_mask, 1u64 << 40);
        assert!(!meta[1].snapshot_callback);
    }

    #[test]
    fn qagame_library_candidates_contains_primary_name() {
        let candidates = qagame_library_candidates();
        assert!(!candidates.is_empty());
        assert!(candidates.contains(&qagame_library_name()));
    }
}
