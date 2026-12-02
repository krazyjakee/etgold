//! Game module ABI host: native `qagame.mp.*` `dllEntry` / `vmMain` FFI host with ET:Legacy
//! `vm_ext.h` extensions, plus a pure-Rust [`BuiltinClassicGameHost`] fallback for tests and
//! mod-free Classic servers (#49).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use etgold_net::{EntityState, PlayerState, UserCmd, short2angle};
use etgold_physics::{
    Buttons, CROUCH_MAXS, CROUCH_MINS, CROUCH_VIEWHEIGHT, CollisionWorld, ENTITYNUM_NONE,
    PmoveConfig, PmoveInput, PmovePlayerState, PmoveWorld, STAND_MAXS, STAND_MINS,
    STAND_VIEWHEIGHT, TraceResult, WButtons, pmove, snap_vector,
};
use glam::Vec3;

use crate::error::ServerError;

/// Canonical id Tech 3 / ET:Legacy `gameExport_t` command opcodes (`src/game/g_public.h`).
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
    BotAiStartFrame = 11,
    MessageReceived = 12,
}

/// Canonical id Tech 3 / W:ET / ET:Legacy `gameImport_t` engine syscall numbers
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
    pub const G_ARGC: isize = 8;
    pub const G_ARGV: isize = 9;
    pub const G_FS_FOPEN_FILE: isize = 10;
    pub const G_FS_READ: isize = 11;
    pub const G_FS_WRITE: isize = 12;
    pub const G_FS_RENAME: isize = 13;
    pub const G_FS_FCLOSE_FILE: isize = 14;
    pub const G_SEND_CONSOLE_COMMAND: isize = 15;
    pub const G_LOCATE_GAME_DATA: isize = 16;
    pub const G_DROP_CLIENT: isize = 17;
    pub const G_SEND_SERVER_COMMAND: isize = 18;
    pub const G_SET_CONFIGSTRING: isize = 19;
    pub const G_GET_CONFIGSTRING: isize = 20;
    pub const G_GET_USERINFO: isize = 21;
    pub const G_SET_USERINFO: isize = 22;
    pub const G_GET_SERVERINFO: isize = 23;
    pub const G_SET_BRUSH_MODEL: isize = 24;
    pub const G_TRACE: isize = 25;
    pub const G_POINT_CONTENTS: isize = 26;
    pub const G_IN_PVS: isize = 27;
    pub const G_IN_PVS_IGNORE_PORTALS: isize = 28;
    pub const G_ADJUST_AREA_PORTAL_STATE: isize = 29;
    pub const G_AREAS_CONNECTED: isize = 30;
    pub const G_LINKENTITY: isize = 31;
    pub const G_UNLINKENTITY: isize = 32;
    pub const G_ENTITIES_IN_BOX: isize = 33;
    pub const G_ENTITY_CONTACT: isize = 34;
    pub const G_BOT_ALLOCATE_CLIENT: isize = 35;
    pub const G_BOT_FREE_CLIENT: isize = 36;
    pub const G_GET_USERCMD: isize = 37;
    pub const G_GET_ENTITY_TOKEN: isize = 38;
    pub const G_FS_GETFILELIST: isize = 39;
    pub const G_DEBUG_POLYGON_CREATE: isize = 40;
    pub const G_DEBUG_POLYGON_DELETE: isize = 41;
    pub const G_REAL_TIME: isize = 42;
    pub const G_SNAPVECTOR: isize = 43;
    pub const G_TRACECAPSULE: isize = 44;
    pub const G_ENTITY_CONTACTCAPSULE: isize = 45;
    pub const G_GETTAG: isize = 46;
    pub const G_REGISTERTAG: isize = 47;
    pub const G_REGISTERSOUND: isize = 48;
    pub const G_GET_SOUND_LENGTH: isize = 49;
    pub const G_GET_CONFIGSTRING_LEN: isize = 50;
    pub const G_CVAR_LATCHED_VARIABLE_STRING_BUFFER: isize = 51;
    pub const G_SENDMESSAGE: isize = 52;
    pub const G_MESSAGESTATUS: isize = 53;
    pub const G_PB_STAT_REPORT: isize = 54;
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

    // ET:Legacy `vm_ext.h` extension discovery traps.
    pub const TRAP_GETVALUE: isize = 700;
    pub const TRAP_R_ADDREFENTITYTOSCENE2: isize = 701;
    pub const TRAP_FORCE_CVAR: isize = 702;
    pub const TRAP_SET_USERCMD_VALUE: isize = 703;
    pub const TRAP_FS_SEEK: isize = 704;
    pub const TRAP_FS_TELL: isize = 705;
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

/// C-compatible `qtime_t` layout returned by `G_REAL_TIME`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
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

/// Engine callback surface exposed to both native `qagame` libraries and pure-Rust game hosts.
pub trait GameEngineBridge {
    /// `G_PRINT`: log/print text from the game module.
    fn print(&mut self, text: &str);
    /// `G_ERROR`: record a fatal game-module error (must never silently corrupt server state).
    fn error(&mut self, text: &str);
    /// `G_MILLISECONDS`: monotonic server clock in milliseconds.
    fn milliseconds(&self) -> i32;
    /// `G_CVAR_SET`: set a server cvar.
    fn cvar_set(&mut self, name: &str, value: &str);
    /// `G_CVAR_VARIABLE_INTEGER_VALUE`: read an integer cvar value.
    fn cvar_integer(&self, name: &str) -> i32;
    /// `G_CVAR_VARIABLE_STRING_BUFFER`: read a string cvar value.
    fn cvar_string(&self, name: &str) -> String;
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
    /// `G_GET_USERCMD`: read the most recent `usercmd_t` for `client_num`.
    fn get_usercmd(&self, client_num: i32) -> UserCmd;
    /// `G_GET_ENTITY_TOKEN`: read the next token from the map's entity lump string.
    fn next_entity_token(&mut self) -> Option<String>;
    /// `G_FS_GETFILELIST`: list files in a VFS directory.
    fn fs_get_file_list(&self, dir: &str, ext: &str) -> Vec<String>;
    /// `G_FS_FOPEN_FILE` (read-only VFS open returning handle and byte length).
    fn fs_open_read(&mut self, path: &str) -> Option<(i32, i32)>;
    /// `G_FS_READ`: read bytes from an open VFS file handle.
    fn fs_read(&mut self, handle: i32, len: usize) -> Vec<u8>;
    /// `G_FS_FCLOSE_FILE`: close an open VFS file handle.
    fn fs_close(&mut self, handle: i32);
    /// `vm_ext.h` `trap_GetValue`: query ET:Legacy engine extension trap IDs by name.
    fn vm_ext_get_value(&self, key: &str) -> Option<String> {
        match key {
            "trap_GetValue" => Some(game_import::TRAP_GETVALUE.to_string()),
            "trap_R_AddRefEntityToScene2" => {
                Some(game_import::TRAP_R_ADDREFENTITYTOSCENE2.to_string())
            }
            "trap_ForceCvar" => Some(game_import::TRAP_FORCE_CVAR.to_string()),
            "trap_SetUserCmdValue" => Some(game_import::TRAP_SET_USERCMD_VALUE.to_string()),
            "trap_FS_Seek" => Some(game_import::TRAP_FS_SEEK.to_string()),
            "trap_FS_Tell" => Some(game_import::TRAP_FS_TELL.to_string()),
            _ => None,
        }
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
    #[cfg(all(target_os = "linux", not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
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

/// Syscall function pointer signature supplied to `qagame`'s `dllEntry`.
///
/// Matches ET:Legacy `g_syscalls.c` where all `trap_*` calls pass `isize` integers, pointers, or
/// bitcast `PASSFLOAT` values (up to 12 arguments).
pub type SyscallFn = unsafe extern "C" fn(
    isize,
    isize,
    isize,
    isize,
    isize,
    isize,
    isize,
    isize,
    isize,
    isize,
    isize,
    isize,
    isize,
) -> isize;

type DllEntryFn = unsafe extern "C" fn(SyscallFn);
type VmMainFn = unsafe extern "C" fn(
    c_int,
    isize,
    isize,
    isize,
    isize,
    isize,
    isize,
    isize,
    isize,
    isize,
    isize,
    isize,
    isize,
) -> isize;

/// Stored `G_LOCATE_GAME_DATA` shared entity table pointers for a loaded `qagame` module.
#[derive(Debug, Clone, Copy, Default)]
pub struct LocatedGameData {
    pub gentities: usize,
    pub num_gentities: usize,
    pub gentity_size: usize,
    pub clients: usize,
    pub client_size: usize,
}

thread_local! {
    static ACTIVE_ENGINE_BRIDGE: RefCell<Option<*mut dyn GameEngineBridge>> =
        const { RefCell::new(None) };
    static LOCATED_GAME_DATA: RefCell<LocatedGameData> = const { RefCell::new(LocatedGameData {
        gentities: 0,
        num_gentities: 0,
        gentity_size: 0,
        clients: 0,
        client_size: 0,
    }) };
}

struct ActiveBridgeGuard;

impl ActiveBridgeGuard {
    /// Install `engine` as the thread-local syscall bridge for the duration of a single `vmMain`
    /// call. Restored automatically on drop.
    fn install(engine: &mut dyn GameEngineBridge) -> Self {
        let raw: *mut dyn GameEngineBridge = engine;
        // Erase lifetime strictly while this guard is live on the current thread stack; `Drop`
        // unconditionally clears the TLS slot before `engine` can be moved or dropped.
        // SAFETY: `transmute` only erases the trait-object lifetime while `ActiveBridgeGuard`
        // keeps `engine` borrowed on the stack and clears TLS in `Drop`.
        let static_raw: *mut (dyn GameEngineBridge + 'static) =
            unsafe { std::mem::transmute(raw) };
        ACTIVE_ENGINE_BRIDGE.with(|cell| {
            *cell.borrow_mut() = Some(static_raw);
        });
        Self
    }
}

impl Drop for ActiveBridgeGuard {
    fn drop(&mut self) {
        ACTIVE_ENGINE_BRIDGE.with(|cell| {
            *cell.borrow_mut() = None;
        });
    }
}

/// Safely read a C NUL-terminated string from a game-module pointer (capped to `max_len`).
///
/// # Safety
/// `ptr` must either be null or point to a valid readable NUL-terminated C string.
unsafe fn read_c_str(ptr: isize, max_len: usize) -> String {
    if ptr == 0 {
        return String::new();
    }
    let cptr = ptr as *const c_char;
    // SAFETY: Caller guarantees `ptr` is a valid C string pointer from `qagame`.
    let bytes = unsafe { CStr::from_ptr(cptr).to_bytes() };
    let capped = &bytes[..bytes.len().min(max_len)];
    String::from_utf8_lossy(capped).into_owned()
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

/// Safely read an optional `const vec3_t` (`*const [f32; 3]`), returning `Vec3::ZERO` if null.
///
/// # Safety
/// `ptr` must be null or point to three aligned readable `f32` values.
unsafe fn read_opt_vec3(ptr: isize) -> Vec3 {
    if ptr == 0 {
        return Vec3::ZERO;
    }
    // SAFETY: Caller guarantees `ptr` points to 3 readable `f32`s.
    let arr = unsafe { *(ptr as *const [f32; 3]) };
    Vec3::from_array(arr)
}

/// Engine syscall trampoline passed to `qagame`'s `dllEntry`.
///
/// # Safety
/// Invoked across the C FFI boundary by a loaded `qagame.mp.*` module while an
/// [`ActiveBridgeGuard`] is active on the calling thread.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn qagame_syscall(
    cmd: isize,
    a0: isize,
    a1: isize,
    a2: isize,
    a3: isize,
    a4: isize,
    a5: isize,
    a6: isize,
    a7: isize,
    _a8: isize,
    _a9: isize,
    _a10: isize,
    _a11: isize,
) -> isize {
    let result = catch_unwind(AssertUnwindSafe(|| {
        ACTIVE_ENGINE_BRIDGE.with(|cell| {
            let Some(ptr) = *cell.borrow() else {
                return 0;
            };
            // SAFETY: `ActiveBridgeGuard` guarantees `ptr` is valid for the duration of `vmMain`
            // and this trampoline executes synchronously on the same thread.
            let engine = unsafe { &mut *ptr };
            // SAFETY: Pointers inside `a0..a7` follow the id Tech 3 / ET:Legacy `gameImport_t` ABI.
            unsafe { dispatch_game_import(engine, cmd, a0, a1, a2, a3, a4, a5, a6, a7) }
        })
    }));
    match result {
        Ok(v) => v,
        Err(_) => {
            tracing::error!(cmd, "panic caught at qagame syscall FFI boundary");
            0
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn dispatch_game_import(
    engine: &mut dyn GameEngineBridge,
    cmd: isize,
    a0: isize,
    a1: isize,
    a2: isize,
    a3: isize,
    a4: isize,
    a5: isize,
    a6: isize,
    _a7: isize,
) -> isize {
    match cmd {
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
            0
        }
        game_import::G_MILLISECONDS => engine.milliseconds() as isize,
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
        game_import::G_CVAR_VARIABLE_STRING_BUFFER
        | game_import::G_CVAR_LATCHED_VARIABLE_STRING_BUFFER => {
            // SAFETY: `a0` is cvar name, `a1` is output buffer of length `a2`.
            let name = unsafe { read_c_str(a0, 256) };
            let val = engine.cvar_string(&name);
            let buf_len = usize::try_from(a2).unwrap_or(0).min(16_384);
            // SAFETY: `a1` is writable for `buf_len` bytes per `G_CVAR_VARIABLE_STRING_BUFFER`.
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
            if a2 == 0 {
                if let Some((handle, len)) = engine.fs_open_read(&path) {
                    if a1 != 0 {
                        // SAFETY: `a1` points to caller's `fileHandle_t` (`i32`).
                        unsafe { *(a1 as *mut i32) = handle };
                    }
                    return len as isize;
                }
            }
            if a1 != 0 {
                // SAFETY: `a1` points to caller's `fileHandle_t` (`i32`).
                unsafe { *(a1 as *mut i32) = 0 };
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
            LOCATED_GAME_DATA.with(|cell| {
                *cell.borrow_mut() = LocatedGameData {
                    gentities: a0 as usize,
                    num_gentities: usize::try_from(a1).unwrap_or(0),
                    gentity_size: usize::try_from(a2).unwrap_or(0),
                    clients: a3 as usize,
                    client_size: usize::try_from(a4).unwrap_or(0),
                };
            });
            0
        }
        game_import::G_DROP_CLIENT => {
            // SAFETY: `a1` is a C reason string per `G_DROP_CLIENT`.
            let reason = unsafe { read_c_str(a1, 512) };
            engine.drop_client(a0 as i32, &reason);
            0
        }
        game_import::G_SEND_SERVER_COMMAND => {
            // SAFETY: `a1` is a C command string per `G_SEND_SERVER_COMMAND`.
            let text = unsafe { read_c_str(a1, 4096) };
            engine.send_server_command(a0 as i32, &text);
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
        game_import::G_GET_CONFIGSTRING_LEN => u16::try_from(a0)
            .map(|idx| engine.get_configstring(idx).len() as isize)
            .unwrap_or(0),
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
            let tr = engine.trace(start, end, mins, maxs, pass_ent, mask, capsule);
            if a0 != 0 {
                // SAFETY: `a0` points to caller-allocated `trace_t`.
                unsafe { *(a0 as *mut CTrace) = CTrace::from(tr) };
            }
            0
        }
        game_import::G_POINT_CONTENTS => {
            // SAFETY: `a0` points to `const vec3_t`.
            let point = unsafe { read_opt_vec3(a0) };
            engine.point_contents(point, a1 as i32) as isize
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
        game_import::G_AREAS_CONNECTED => {
            isize::from(engine.areas_connected(a0 as i32, a1 as i32))
        }
        game_import::G_ENTITIES_IN_BOX => {
            // SAFETY: `a0` and `a1` point to `const vec3_t`, `a2` is `*mut i32` of length `a3`.
            let mins = unsafe { read_opt_vec3(a0) };
            // SAFETY: `a1` points to `const vec3_t`.
            let maxs = unsafe { read_opt_vec3(a1) };
            let max_count = usize::try_from(a3).unwrap_or(0).min(8192);
            let hits = engine.entities_in_box(mins, maxs, max_count);
            if a2 != 0 {
                let dst = a2 as *mut i32;
                for (i, &ent) in hits.iter().enumerate() {
                    // SAFETY: `hits.len() <= max_count` and `dst` holds `max_count` `i32`s.
                    unsafe { *dst.add(i) = ent };
                }
            }
            hits.len() as isize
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
                return 0;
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
            if a0 != 0 {
                // SAFETY: `a0` points to mutable `vec3_t`.
                let v = unsafe { &mut *(a0 as *mut [f32; 3]) };
                let snapped = snap_vector(Vec3::from_array(*v));
                *v = snapped.to_array();
            }
            0
        }
        game_import::G_REAL_TIME => {
            if a0 != 0 {
                // SAFETY: `a0` points to caller's `qtime_t`.
                unsafe { *(a0 as *mut CQTime) = CQTime::default() };
            }
            0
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
        game_import::TRAP_GETVALUE => {
            // ET:Legacy `vm_ext.h`: `qboolean trap_GetValue(char *value, int valueSize, const char *key)`
            let buf_len = usize::try_from(a1).unwrap_or(0).min(4096);
            // SAFETY: `a2` is a C key string per `TRAP_GETVALUE`.
            let key = unsafe { read_c_str(a2, 256) };
            if let Some(val) = engine.vm_ext_get_value(&key) {
                // SAFETY: `a0` is writable for `buf_len` bytes per `TRAP_GETVALUE`.
                unsafe { write_c_str(a0, buf_len, &val) };
                1
            } else {
                0
            }
        }
        game_import::TRAP_FORCE_CVAR => {
            // SAFETY: `a0` and `a1` are C strings per `trap_ForceCvar`.
            let name = unsafe { read_c_str(a0, 256) };
            // SAFETY: `a1` is value C string.
            let val = unsafe { read_c_str(a1, 1024) };
            engine.cvar_set(&name, &val);
            1
        }
        _ => {
            tracing::trace!(cmd, "unhandled qagame syscall returning 0");
            0
        }
    }
}

/// Native dynamic library host for `qagame.mp.*` (`dllEntry` + `vmMain`).
pub struct NativeGameHost {
    _library: libloading::Library,
    vm_main: VmMainFn,
    last_located: LocatedGameData,
    fatal_error: Option<String>,
}

impl NativeGameHost {
    /// Load a native `qagame.mp.*` shared library from `path` and bind its `dllEntry` / `vmMain`.
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ServerError> {
        let path = path.as_ref();
        // SAFETY: Loading a dynamic game module shared library (`qagame.mp.*`) explicitly
        // configured by the server operator. Library lifetime is bound to `Self::_library`.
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

        // SAFETY: Registering our `qagame_syscall` trampoline via `dllEntry` per id Tech 3 ABI.
        unsafe {
            dll_entry(qagame_syscall);
        }

        tracing::info!(path = %path.display(), "loaded native qagame module");

        Ok(Self {
            _library: library,
            vm_main,
            last_located: LocatedGameData::default(),
            fatal_error: None,
        })
    }

    /// Invoke `vmMain` with an installed [`ActiveBridgeGuard`] and error containment.
    fn call_vm(
        &mut self,
        export: GameExport,
        args: [isize; 12],
        engine: &mut dyn GameEngineBridge,
    ) -> Result<isize, ServerError> {
        if let Some(ref err) = self.fatal_error {
            return Err(ServerError::GameAbi(err.clone()));
        }
        let _guard = ActiveBridgeGuard::install(engine);
        let vm_main = self.vm_main;
        // SAFETY: `vm_main` was resolved from `self._library` (kept alive by `self`), and
        // `ActiveBridgeGuard` provides the thread-local engine bridge for any callbacks.
        let ret = unsafe {
            vm_main(
                export as c_int,
                args[0],
                args[1],
                args[2],
                args[3],
                args[4],
                args[5],
                args[6],
                args[7],
                args[8],
                args[9],
                args[10],
                args[11],
            )
        };
        drop(_guard);
        self.last_located = LOCATED_GAME_DATA.with(|c| *c.borrow());
        if let Some(err) = engine.fatal_error() {
            let owned = err.to_owned();
            self.fatal_error = Some(owned.clone());
            return Err(ServerError::GameAbi(owned));
        }
        Ok(ret)
    }

    /// Last entity/client buffer metadata registered via `G_LOCATE_GAME_DATA`.
    #[must_use]
    pub const fn located_game_data(&self) -> LocatedGameData {
        self.last_located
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
        let mut args = [0isize; 12];
        args[0] = level_time as isize;
        args[1] = random_seed as isize;
        args[2] = isize::from(restart);
        self.call_vm(GameExport::Init, args, engine)?;
        Ok(())
    }

    fn shutdown(&mut self, restart: bool, engine: &mut dyn GameEngineBridge) {
        let mut args = [0isize; 12];
        args[0] = isize::from(restart);
        let _ = self.call_vm(GameExport::Shutdown, args, engine);
    }

    fn client_connect(
        &mut self,
        client_num: i32,
        first_time: bool,
        is_bot: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<Option<String>, ServerError> {
        let mut args = [0isize; 12];
        args[0] = client_num as isize;
        args[1] = isize::from(first_time);
        args[2] = isize::from(is_bot);
        let ptr = self.call_vm(GameExport::ClientConnect, args, engine)?;
        if ptr == 0 {
            Ok(None)
        } else {
            // SAFETY: Non-zero return from `GAME_CLIENT_CONNECT` is a static C rejection reason.
            let msg = unsafe { read_c_str(ptr, 512) };
            Ok(Some(msg))
        }
    }

    fn client_begin(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let mut args = [0isize; 12];
        args[0] = client_num as isize;
        self.call_vm(GameExport::ClientBegin, args, engine)?;
        Ok(())
    }

    fn client_userinfo_changed(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let mut args = [0isize; 12];
        args[0] = client_num as isize;
        self.call_vm(GameExport::ClientUserinfoChanged, args, engine)?;
        Ok(())
    }

    fn client_disconnect(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let mut args = [0isize; 12];
        args[0] = client_num as isize;
        self.call_vm(GameExport::ClientDisconnect, args, engine)?;
        Ok(())
    }

    fn client_command(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let mut args = [0isize; 12];
        args[0] = client_num as isize;
        self.call_vm(GameExport::ClientCommand, args, engine)?;
        Ok(())
    }

    fn client_think(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let mut args = [0isize; 12];
        args[0] = client_num as isize;
        self.call_vm(GameExport::ClientThink, args, engine)?;
        Ok(())
    }

    fn run_frame(
        &mut self,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let mut args = [0isize; 12];
        args[0] = level_time as isize;
        self.call_vm(GameExport::RunFrame, args, engine)?;
        Ok(())
    }

    fn console_command(&mut self, engine: &mut dyn GameEngineBridge) -> Result<bool, ServerError> {
        let ret = self.call_vm(GameExport::ConsoleCommand, [0; 12], engine)?;
        Ok(ret != 0)
    }

    fn client_player_state(&self, client_num: i32) -> PlayerState {
        let mut ps = PlayerState::default();
        ps.client_num = client_num;
        ps
    }

    fn snapshot_entities(&self) -> Vec<EntityState> {
        Vec::new()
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
    pmove_config: PmoveConfig,
    spawn_origin: Vec3,
}

#[derive(Debug, Clone)]
struct BuiltinPlayer {
    pm_ps: PmovePlayerState,
    wire_ps: PlayerState,
}

struct CollisionWorldPmoveAdapter<'a>(&'a dyn CollisionWorld);

impl PmoveWorld for CollisionWorldPmoveAdapter<'_> {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.0.trace_world_and_entities(
            start,
            end,
            mins,
            maxs,
            ENTITYNUM_NONE,
            content_mask,
            true,
        )
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        self.0
            .point_contents_world_and_entities(point, ENTITYNUM_NONE)
    }
}

impl BuiltinClassicGameHost {
    /// Create a new [`BuiltinClassicGameHost`] spawning players at `spawn_origin`.
    #[must_use]
    pub fn new(spawn_origin: Vec3) -> Self {
        Self {
            players: HashMap::new(),
            pmove_config: PmoveConfig::default(),
            spawn_origin,
        }
    }

    /// Expose a player's current `PmovePlayerState` for assertions in tests.
    #[must_use]
    pub fn player_pmove_state(&self, client_num: i32) -> Option<&PmovePlayerState> {
        self.players.get(&client_num).map(|p| &p.pm_ps)
    }
}

impl GameHost for BuiltinClassicGameHost {
    fn init(
        &mut self,
        _level_time: i32,
        _random_seed: i32,
        _restart: bool,
        _engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.players.clear();
        Ok(())
    }

    fn shutdown(&mut self, _restart: bool, _engine: &mut dyn GameEngineBridge) {
        self.players.clear();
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
        let mut pm_ps = PmovePlayerState::default();
        pm_ps.origin = self.spawn_origin;
        pm_ps.command_time = engine.milliseconds();
        pm_ps.view_height = STAND_VIEWHEIGHT;

        let mut wire_ps = PlayerState::default();
        wire_ps.client_num = client_num;
        wire_ps.origin = pm_ps.origin;
        wire_ps.command_time = pm_ps.command_time;
        wire_ps.viewheight = STAND_VIEWHEIGHT;

        self.players.insert(
            client_num,
            BuiltinPlayer { pm_ps, wire_ps },
        );
        Ok(())
    }

    fn client_userinfo_changed(
        &mut self,
        _client_num: i32,
        _engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        Ok(())
    }

    fn client_disconnect(
        &mut self,
        client_num: i32,
        _engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.players.remove(&client_num);
        Ok(())
    }

    fn client_command(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let cmd = engine.argv(0);
        if cmd.eq_ignore_ascii_case("say") && engine.argc() > 1 {
            let mut msg = String::new();
            for i in 1..engine.argc() {
                if i > 1 {
                    msg.push(' ');
                }
                msg.push_str(&engine.argv(i));
            }
            let safe = msg.replace('"', "'");
            engine.send_server_command(-1, &format!("chat \"client {client_num}: {safe}\""));
        }
        Ok(())
    }

    fn client_think(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let cmd = engine.get_usercmd(client_num);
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
        let world_adapter = CollisionWorldPmoveAdapter(engine.collision_world());
        pmove(&mut player.pm_ps, &input, &world_adapter, &self.pmove_config);
        player.wire_ps.command_time = player.pm_ps.command_time;
        player.wire_ps.origin = player.pm_ps.origin;
        player.wire_ps.velocity = player.pm_ps.velocity;
        player.wire_ps.viewangles = player.pm_ps.view_angles;
        player.wire_ps.viewheight = player.pm_ps.view_height;
        player.wire_ps.ground_entity_num = player.pm_ps.ground_entity_num;
        player.wire_ps.pm_flags = player.pm_ps.pm_flags.bits() as i32;
        Ok(())
    }

    fn run_frame(
        &mut self,
        _level_time: i32,
        _engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        Ok(())
    }

    fn console_command(&mut self, _engine: &mut dyn GameEngineBridge) -> Result<bool, ServerError> {
        Ok(false)
    }

    fn client_player_state(&self, client_num: i32) -> PlayerState {
        self.players
            .get(&client_num)
            .map(|p| p.wire_ps.clone())
            .unwrap_or_else(|| {
                let mut ps = PlayerState::default();
                ps.client_num = client_num;
                ps
            })
    }

    fn snapshot_entities(&self) -> Vec<EntityState> {
        let mut ents: Vec<EntityState> = self
            .players
            .iter()
            .map(|(&client_num, player)| {
                let mut es = EntityState::default();
                es.number = client_num;
                es.client_num = client_num;
                es.pos.tr_base = player.wire_ps.origin;
                es.apos.tr_base = player.wire_ps.viewangles;
                es.solid = encode_player_solid(player.pm_ps.view_height);
                es
            })
            .collect();
        ents.sort_by_key(|e| e.number);
        ents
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
