use std::time::{SystemTime, UNIX_EPOCH};

use etgold_net::{EntityState, PlayerState, Trajectory, TrajectoryType, UserCmd};
use etgold_physics::TraceResult;
use glam::Vec3;

/// Server entity visibility flag: never send entity to clients (`SVF_NOCLIENT`).
pub const SVF_NOCLIENT: i32 = 0x0000_0001;
/// Server entity visibility flag: filter visibility via client bitmask (`SVF_CLIENTMASK`,
/// Q3A bit `0x0000_0002`, unused by W:ET / ET:Legacy `qagame` so it never collides with
/// `SVF_NOTSINGLECLIENT`).
pub const SVF_CLIENTMASK: i32 = 0x0000_0002;
/// Server entity visibility flag: send entity to all clients regardless of PVS (`SVF_BROADCAST`).
pub const SVF_BROADCAST: i32 = 0x0000_0020;
/// Server entity visibility flag: send entity only to `single_client` (`SVF_SINGLECLIENT`,
/// W:ET / ET:Legacy `q_shared.h` `0x0000_0800`; `0x0000_0100` is `SVF_NOFOOTSTEPS`).
pub const SVF_SINGLECLIENT: i32 = 0x0000_0800;
/// Server entity visibility flag: send to all clients except `single_client`
/// (`SVF_NOTSINGLECLIENT`, W:ET / ET:Legacy `q_shared.h` `0x0000_2000`).
pub const SVF_NOTSINGLECLIENT: i32 = 0x0000_2000;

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
/// [`super::GameHost::snapshot_entities_with_meta`].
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

/// Lightweight server-observed combat event exported via [`super::GameHost::drain_combat_events`] so
/// [`crate::DedicatedServer`] can feed [`crate::SuspicionTracker`].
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

    // BotLib / Omni-Bot traps (`src/game/g_public.h`).
    pub const BOTLIB_SETUP: isize = 200;
    pub const BOTLIB_SHUTDOWN: isize = 201;
    pub const BOTLIB_LIBVAR_SET: isize = 202;
    pub const BOTLIB_LIBVAR_GET: isize = 203;
    pub const BOTLIB_GET_CONSOLE_MESSAGE: isize = 210;
    pub const BOTLIB_USER_COMMAND: isize = 211;
    pub const BOTLIB_EA_COMMAND: isize = 407;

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
    pub(super) fn write_fields(
        &mut self,
        handle: i32,
        mod_count: i32,
        value: f32,
        integer: i32,
        text: &str,
    ) {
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

impl From<CUserCmd> for UserCmd {
    fn from(cmd: CUserCmd) -> Self {
        Self {
            server_time: cmd.server_time,
            buttons: cmd.buttons,
            wbuttons: cmd.wbuttons,
            weapon: cmd.weapon,
            flags: cmd.flags,
            angles: cmd.angles,
            forward_move: cmd.forwardmove,
            right_move: cmd.rightmove,
            up_move: cmd.upmove,
            double_tap: cmd.double_tap,
            ident_client: cmd.ident_client,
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
