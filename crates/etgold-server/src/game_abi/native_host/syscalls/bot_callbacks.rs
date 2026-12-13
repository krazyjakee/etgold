//! Re-entrant bot syscall callbacks (`BOTLIB_USER_COMMAND`, `BOTLIB_EA_COMMAND`) that release
//! Rust engine/host references before re-entering `vmMain`.

use std::ffi::c_int;

use etgold_cvar::CmdArgs;
use etgold_net::UserCmd;

use super::super::{ActiveCallContext, aligned_const_ptr, arg, etgold_vm_call_guarded, read_c_str};
use crate::game_abi::ffi_types::{CUserCmd, GameExport};

/// Handle `BOTLIB_USER_COMMAND(clientNum, usercmd_t *)` (`SV_ClientThink`): stores the bot's
/// `usercmd_t` on the client slot, releases all Rust borrows of `ctx.engine`/`ctx.host`, and
/// re-entrantly invokes `GAME_CLIENT_THINK(clientNum)` when the bot is active.
///
/// # Safety
/// `args[1]` must be null or point to a valid aligned `CUserCmd`.
pub(super) unsafe fn dispatch_bot_user_command(
    ctx: ActiveCallContext,
    args: &[isize],
) -> (isize, bool) {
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
pub(super) unsafe fn dispatch_bot_ea_command(
    ctx: ActiveCallContext,
    args: &[isize],
) -> (isize, bool) {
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
