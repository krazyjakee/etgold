//! `mv*` console commands (`cg_multiview.c` `CG_mv*_f`, server `G_smv*_cmd`) and the
//! per-frame merged-client list (`CG_mvProcessClientList`).

use bevy::prelude::*;
use etgold_cgame::multiview::find_client_num;
use etgold_cgame::{MultiviewState, mv_client_list};
use etgold_cvar::{CmdArgs, CvarFlags};

use super::{MultiviewViews, now_ms};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::cmd::{CmdContext, CommandRegistry, ForwardToServerCommand, LocalCommandEvent};
use crate::ui::CvarStore;
use crate::ui::command_map::register_local_command;
use crate::ui::console::ConsolePrintEvent;

/// Server-side multiview commands forwarded verbatim (`G_smvAdd*_cmd`, `G_smvDisable_cmd`).
pub(super) const MV_SERVER_COMMANDS: &[(&str, &str)] = &[
    ("mvadd", "Adds a player to multiview: mvadd <client>"),
    ("mvall", "Adds every player of both teams to multiview."),
    ("mvallies", "Adds every Allied player to multiview."),
    ("mvaxis", "Adds every Axis player to multiview."),
    ("mvnone", "Removes every multiview view."),
];

/// Client-side multiview commands (`cg_multiview.c`).
pub(super) const MV_LOCAL_COMMANDS: &[(&str, &str)] = &[
    ("mvactivate", "Toggles multiview mode (mvall / mvnone)."),
    ("mvnew", "Adds a player view: mvnew <client number or name>"),
    (
        "mvdel",
        "Removes a player view: mvdel [client number or name] (default: selected)",
    ),
    ("mvhide", "Closes the selected multiview window."),
    (
        "mvshow",
        "Opens a window for the next merged player without one.",
    ),
    (
        "mvswap",
        "Swaps the selected multiview window with the main view.",
    ),
    (
        "mvtoggle",
        "Shows the next hidden view or hides the selected window.",
    ),
    ("mvselect", "Selects the next multiview window."),
];

/// `(name, default)` multiview cvars. `cg_mvAutoWindows` (ETGold): PIP windows opened
/// automatically for newly merged players (`0` = ET:Legacy, main view only).
pub(super) const MV_CVARS: &[(&str, &str)] = &[("cg_mvAutoWindows", "4")];

pub(super) fn cmd_mv_server(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if ctx.connected {
        ctx.forwarded.push(args.raw().trim().to_owned());
    } else {
        ctx.print(format!("Unknown command \"{}\"", args.argv(0)));
    }
}

pub(super) fn register_multiview_system(
    registry: Option<ResMut<CommandRegistry>>,
    cvars: Option<ResMut<CvarStore>>,
) {
    if let Some(mut reg) = registry {
        for (name, desc) in MV_SERVER_COMMANDS {
            reg.remove(name);
            reg.add(name, desc, cmd_mv_server);
        }
        for (name, desc) in MV_LOCAL_COMMANDS {
            register_local_command(&mut reg, name, desc);
        }
    }
    if let Some(mut cvars) = cvars {
        for &(name, default) in MV_CVARS {
            let _ = cvars.0.register(name, default, CvarFlags::ARCHIVE);
        }
    }
}

/// Result of a client-side `mv*` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum MvCommandResult {
    /// Reliable command for the server.
    Send(String),
    /// Console message.
    Print(String),
    /// Handled locally (or nothing to do).
    Done,
}

/// Runs a client-side `mv*` command against the window state (`CG_mv*_f`).
pub(super) fn run_mv_command(
    mv: &mut MultiviewState,
    session: &ClientGameSession,
    args: &CmdArgs,
    now_ms: i64,
) -> MvCommandResult {
    let state = &session.cgame.state;
    if state.server_etgold_native || !state.cast.mv_allowed {
        return MvCommandResult::Print("Info: Multiview is disabled by server.".to_owned());
    }
    let name = args.argv(0).to_ascii_lowercase();
    let send = |text: Option<String>| text.map_or(MvCommandResult::Done, MvCommandResult::Send);
    match name.as_str() {
        "mvactivate" => MvCommandResult::Send(mv.toggle_all_command().to_owned()),
        "mvnew" => {
            if args.argc() < 2 {
                return MvCommandResult::Done;
            }
            send(find_client_num(&state.players, &args.args()).and_then(|p| mv.add_command(p)))
        }
        "mvdel" => {
            let pid = if args.argc() > 1 {
                match find_client_num(&state.players, &args.args()) {
                    Some(p) => Some(p),
                    None => return MvCommandResult::Done,
                }
            } else {
                None
            };
            send(mv.del_command(pid))
        }
        "mvhide" => {
            mv.hide_active(now_ms);
            MvCommandResult::Done
        }
        "mvshow" => {
            mv.show_next(now_ms);
            MvCommandResult::Done
        }
        "mvtoggle" => {
            mv.toggle(now_ms);
            MvCommandResult::Done
        }
        "mvswap" => {
            mv.swap();
            MvCommandResult::Done
        }
        "mvselect" => {
            mv.select_next();
            MvCommandResult::Done
        }
        _ => MvCommandResult::Done,
    }
}

pub(super) fn handle_mv_commands_system(
    mut reader: MessageReader<LocalCommandEvent>,
    session: Res<ClientGameSession>,
    time: Res<Time<Real>>,
    mut views: ResMut<MultiviewViews>,
    mut forward: MessageWriter<ForwardToServerCommand>,
    mut console: MessageWriter<ConsolePrintEvent>,
) {
    let now = now_ms(&time);
    for ev in reader.read() {
        if !MV_LOCAL_COMMANDS
            .iter()
            .any(|(n, _)| n.eq_ignore_ascii_case(&ev.name()))
        {
            continue;
        }
        match run_mv_command(&mut views.state, &session, &ev.0, now) {
            MvCommandResult::Send(text) => {
                if session.is_connected() {
                    forward.write(ForwardToServerCommand(text));
                }
            }
            MvCommandResult::Print(text) => {
                console.write(ConsolePrintEvent(text));
            }
            MvCommandResult::Done => {}
        }
    }
}

/// `CG_mvProcessClientList` once per frame from the latest snapshot.
pub(super) fn process_client_list_system(
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    time: Res<Time<Real>>,
    mut views: ResMut<MultiviewViews>,
    mut cached_auto: Local<(Option<u64>, usize)>,
) {
    let snap = session.cgame.interpolator.snap();
    let Some(snap) = snap.filter(|_| frame.active && session.is_connected()) else {
        if views.state.is_active() || views.state.client_list != 0 {
            views.state = MultiviewState::default();
        }
        return;
    };
    let list = mv_client_list(&snap.player_state);
    if list == 0 && !views.state.is_active() && views.state.client_list == 0 {
        return;
    }
    let cvar_gen = cvars.0.generation();
    if cached_auto.0 != Some(cvar_gen) {
        cached_auto.1 = cvars.0.get_i32("cg_mvAutoWindows").unwrap_or(4).max(0) as usize;
        cached_auto.0 = Some(cvar_gen);
    }
    let now = now_ms(&time);
    let state = &mut views.state;
    state.process_client_list(list, now, cached_auto.1);
    state.tick(now);
}
