use std::ffi::c_int;
use std::panic::{AssertUnwindSafe, catch_unwind};

use etgold_cvar::CmdArgs;
use etgold_net::UserCmd;
use etgold_physics::{ClipMap, snap_vector};
use glam::Vec3;

use super::world_trace::{
    compute_entity_areas, link_shared_entity, sv_entities_in_box_live_into, sv_point_contents_live,
    sv_trace_live,
};
use super::{
    ActiveCallContext, LocatedGameData, NativeHostContext, SVF_CAPSULE, active_call_context,
    aligned_const_ptr, aligned_mut_ptr, arg, etgold_vm_call_guarded, float_as_int, read_c_bytes,
    read_c_str, read_opt_vec3, vmf, write_c_str,
};
use crate::game_abi::ffi_types::{
    COrientation, CQTime, CSharedEntity, CTrace, CUserCmd, CVmCvar, GameExport, game_import,
};
use crate::game_abi::pc_lexer::CPcToken;
use crate::game_abi::traits::GameEngineBridge;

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
        let Some(ctx) = active_call_context() else {
            return (0isize, false);
        };
        let args: &[isize] = if args_ptr.is_null() || nargs == 0 {
            &[]
        } else {
            // SAFETY: `src/qagame_trampoline.c` passes a stack array with at least `nargs`
            // initialized `intptr_t` elements (capped at 16).
            unsafe { std::slice::from_raw_parts(args_ptr, nargs.min(16)) }
        };
        if cmd == game_import::BOTLIB_USER_COMMAND {
            // SAFETY: `args` follows the `BOTLIB_USER_COMMAND(clientNum, usercmd_t *)` ABI.
            return unsafe { dispatch_bot_user_command(ctx, args) };
        }
        if cmd == game_import::BOTLIB_EA_COMMAND {
            // SAFETY: `args` follows the `BOTLIB_EA_COMMAND(clientNum, const char *)` ABI.
            return unsafe { dispatch_bot_ea_command(ctx, args) };
        }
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

/// Handle `BOTLIB_USER_COMMAND(clientNum, usercmd_t *)` (`SV_ClientThink`): stores the bot's
/// `usercmd_t` on the client slot, releases all Rust borrows of `ctx.engine`/`ctx.host`, and
/// re-entrantly invokes `GAME_CLIENT_THINK(clientNum)` when the bot is active.
///
/// # Safety
/// `args[1]` must be null or point to a valid aligned `CUserCmd`.
unsafe fn dispatch_bot_user_command(ctx: ActiveCallContext, args: &[isize]) -> (isize, bool) {
    let client_num = arg(args, 0) as i32;
    let Some(cmd_ptr) = aligned_const_ptr::<CUserCmd>(arg(args, 1)) else {
        return (0, false);
    };
    // SAFETY: `cmd_ptr` is non-null, aligned, and points to caller's `usercmd_t`.
    let usercmd = UserCmd::from(unsafe { *cmd_ptr });
    let should_think = {
        // SAFETY: Exclusive borrow is strictly scoped and dropped before any re-entrant `vm_main`.
        let engine = unsafe { &mut *ctx.engine };
        engine.bot_user_command(client_num, usercmd)
    };
    if should_think && let Some(vm_main) = ctx.vm_main {
        let mut vm_args = [0 as c_int; 12];
        vm_args[0] = client_num as c_int;
        let mut ret: isize = 0;
        // SAFETY: No Rust references to `ctx.engine` or `ctx.host` exist across this re-entrant
        // `vm_main(GAME_CLIENT_THINK, client_num)` call; `etgold_vm_call_guarded` maintains a
        // bounded thread-local `setjmp` stack.
        let ok = unsafe {
            etgold_vm_call_guarded(
                vm_main,
                GameExport::ClientThink as c_int,
                vm_args.as_ptr(),
                &mut ret,
            )
        };
        let is_fatal = ok == 0 || {
            // SAFETY: Re-entrant `vm_main` has returned; reading `ctx.engine` is again valid.
            let engine = unsafe { &*ctx.engine };
            engine.fatal_error().is_some()
        };
        return (0, is_fatal);
    }
    (0, false)
}

/// Handle `BOTLIB_EA_COMMAND(clientNum, const char *)` (`SV_ExecuteClientCommand`): tokenizes the
/// bot command string, handles server-level `disconnect`/`userinfo`, and otherwise installs the
/// tokenized command args and re-entrantly invokes `GAME_CLIENT_COMMAND(clientNum)` while
/// preserving the outer `cmd_args` buffer.
///
/// # Safety
/// `args[1]` must be null or point to a readable NUL-terminated C string.
unsafe fn dispatch_bot_ea_command(ctx: ActiveCallContext, args: &[isize]) -> (isize, bool) {
    enum BotEaAction {
        None,
        UserinfoChanged,
        ClientCommand(CmdArgs),
    }

    let client_num = arg(args, 0) as i32;
    // SAFETY: `args[1]` is a C command string per `BOTLIB_EA_COMMAND`.
    let raw_cmd = unsafe { read_c_str(arg(args, 1), 4096) }.into_owned();
    let tokenized = CmdArgs::tokenize(&raw_cmd);
    if tokenized.argv(0).is_empty() {
        return (0, false);
    }
    let is_disconnect = tokenized.argv(0).eq_ignore_ascii_case("disconnect");
    let userinfo_arg = (tokenized.argv(0).eq_ignore_ascii_case("userinfo")
        && tokenized.argc() >= 2)
        .then(|| tokenized.argv(1).to_owned());

    let action = {
        // SAFETY: Exclusive borrow is strictly scoped and dropped before any re-entrant `vm_main`.
        let engine = unsafe { &mut *ctx.engine };
        if !engine.bot_command_target_ready(client_num) {
            BotEaAction::None
        } else if is_disconnect {
            engine.drop_client(client_num, "disconnected");
            BotEaAction::None
        } else if let Some(userinfo) = userinfo_arg.as_deref() {
            engine.set_userinfo(client_num, userinfo);
            BotEaAction::UserinfoChanged
        } else {
            let prev = engine.replace_cmd_args(tokenized);
            BotEaAction::ClientCommand(prev)
        }
    };

    match action {
        BotEaAction::None => (0, false),
        BotEaAction::UserinfoChanged => {
            if let Some(vm_main) = ctx.vm_main {
                let mut vm_args = [0 as c_int; 12];
                vm_args[0] = client_num as c_int;
                let mut ret: isize = 0;
                // SAFETY: No Rust references to `ctx.engine` or `ctx.host` exist across this
                // re-entrant `vm_main(GAME_CLIENT_USERINFO_CHANGED, client_num)` call.
                let ok = unsafe {
                    etgold_vm_call_guarded(
                        vm_main,
                        GameExport::ClientUserinfoChanged as c_int,
                        vm_args.as_ptr(),
                        &mut ret,
                    )
                };
                let is_fatal = ok == 0 || {
                    // SAFETY: Re-entrant `vm_main` has returned.
                    let engine = unsafe { &*ctx.engine };
                    engine.fatal_error().is_some()
                };
                return (0, is_fatal);
            }
            (0, false)
        }
        BotEaAction::ClientCommand(prev_args) => {
            let mut is_fatal = false;
            if let Some(vm_main) = ctx.vm_main {
                let mut vm_args = [0 as c_int; 12];
                vm_args[0] = client_num as c_int;
                let mut ret: isize = 0;
                // SAFETY: No Rust references to `ctx.engine` or `ctx.host` exist across this
                // re-entrant `vm_main(GAME_CLIENT_COMMAND, client_num)` call.
                let ok = unsafe {
                    etgold_vm_call_guarded(
                        vm_main,
                        GameExport::ClientCommand as c_int,
                        vm_args.as_ptr(),
                        &mut ret,
                    )
                };
                is_fatal = ok == 0;
            }
            // SAFETY: Re-entrant `vm_main` has returned; restoring `cmd_args` is safe.
            let engine = unsafe { &mut *ctx.engine };
            let _ = engine.replace_cmd_args(prev_args);
            if engine.fatal_error().is_some() {
                is_fatal = true;
            }
            (0, is_fatal)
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
        game_import::G_BOT_ALLOCATE_CLIENT => engine.bot_allocate_client(a0 as i32) as isize,
        game_import::G_BOT_FREE_CLIENT => {
            engine.bot_free_client(a0 as i32);
            0
        }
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
                // SAFETY: Caller provides valid readable `a1` and writable `a0` buffers of `a2`
                // bytes per `G_MEMCPY`; `ptr::copy` (`memmove` semantics) also avoids UB if a
                // legacy `qagame` module passes overlapping ranges.
                unsafe {
                    std::ptr::copy(a1 as *const u8, a0 as *mut u8, a2 as usize);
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
        game_import::BOTLIB_SETUP
        | game_import::BOTLIB_LIBVAR_SET
        | game_import::BOTLIB_LIBVAR_GET => 0,
        game_import::BOTLIB_SHUTDOWN => -1,
        game_import::BOTLIB_GET_CONSOLE_MESSAGE => {
            let buf_len = usize::try_from(a2).unwrap_or(0).min(4096);
            if buf_len > 0 {
                // SAFETY: `a1` is writable for `buf_len` bytes per `BOTLIB_GET_CONSOLE_MESSAGE`.
                unsafe { write_c_str(a1, buf_len, "") };
            }
            0
        }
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
        game_import::G_PB_STAT_REPORT => {
            // `trap_PbStat(int clientNum, char *category, char *values)`
            // SAFETY: `a1` and `a2` are NUL-terminated C strings per `G_PB_STAT_REPORT`.
            let category = unsafe { read_c_str(a1, 256) }.into_owned();
            // SAFETY: `a2` is a NUL-terminated C string per `G_PB_STAT_REPORT`.
            let values = unsafe { read_c_str(a2, 1024) }.into_owned();
            engine.pb_stat_report(a0 as i32, &category, &values);
            0
        }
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
