//! Command execution (`Cmd_ExecuteString`) and the built-in command set.

use std::path::Path;

use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry};
use etgold_vfs::Vfs;

use super::buffer::CommandBuffer;
use super::complete::{
    complete_bind, complete_cfg_name, complete_cvar_name, complete_key_name, complete_map_name,
};
use super::registry::CommandRegistry;
use crate::input::{InputKey, KBUTTON_NAMES, KButtons, KeyBindTable};
use crate::ui::ConsoleState;

/// Upper bound on commands run in one frame; the rest is deferred so runaway
/// `vstr` loops cannot hang the client.
pub const MAX_COMMANDS_PER_FRAME: usize = 10_000;

/// Commands handled by client subsystems (UI, bridge, future cgame) rather than here.
/// They are emitted as [`super::LocalCommandEvent`]s.
pub const LOCAL_COMMANDS: &[(&str, &str)] = &[
    ("toggleconsole", "Opens or closes the console."),
    ("openlimbomenu", "Opens the limbo menu."),
    ("+scores", "Shows the scoreboard while held."),
    ("-scores", "Hides the scoreboard."),
    ("+mapexpand", "Expands the compass map while held."),
    ("-mapexpand", "Restores the compass map."),
    ("mp_quickmessage", "Opens the voice chat menu."),
    ("messagemode", "Opens the global chat prompt."),
    ("messagemode2", "Opens the team chat prompt."),
    ("messagemode3", "Opens the fireteam chat prompt."),
    ("netgraph", "Toggles the lagometer / netgraph window."),
    (
        "toggle_netgraph",
        "Toggles the lagometer / netgraph window.",
    ),
    ("devtools", "Toggles the developer tools window."),
    ("toggle_devtools", "Toggles the developer tools window."),
    ("open_settings", "Opens the settings window."),
    ("connect", "Connects to a server: connect <host[:port]>"),
    ("reconnect", "Reconnects to the last server."),
    ("rcon", "Sends a remote console command: rcon <command>"),
    (
        "serverstatus",
        "Queries a server's status: serverstatus [host[:port]]",
    ),
    ("ping", "Pings a server: ping <host[:port]>"),
    ("clientinfo", "Prints client connection info."),
    ("configstrings", "Lists the current config strings."),
    ("disconnect", "Disconnects from the current server."),
    ("map", "Loads a map: map <name>"),
    ("devmap", "Loads a map with cheats enabled: devmap <name>"),
    ("quit", "Exits the game."),
    ("weaponbank", "Selects a weapon bank."),
    ("weapnext", "Selects the next weapon."),
    ("weapprev", "Selects the previous weapon."),
    ("weapalt", "Switches to the alternate weapon mode."),
    ("weapon", "Selects a weapon bank: weapon <bank>"),
    (
        "weapnextinbank",
        "Selects the next weapon in the current bank.",
    ),
    (
        "weapprevinbank",
        "Selects the previous weapon in the current bank.",
    ),
    ("weaplastused", "Switches back to the last used weapon."),
    ("zoomin", "Zooms the sniper scope in."),
    ("zoomout", "Zooms the sniper scope out."),
    ("spechelp", "Toggles the spectator key help."),
    (
        "screenshot",
        "Saves a screenshot: screenshot [silent|levelshot|<name>]",
    ),
    (
        "screenshotJPEG",
        "Saves a JPEG screenshot: screenshotJPEG [silent|<name>]",
    ),
    (
        "screenshotPNG",
        "Saves a PNG screenshot: screenshotPNG [silent|<name>]",
    ),
    (
        "autoscreenshot",
        "Saves a screenshot named after the date and map.",
    ),
    ("profiles", "Opens the player profile manager."),
];

/// Everything a command handler may touch while the buffer executes.
pub struct CmdContext<'a> {
    /// The buffer being executed (`exec`/`vstr` insert into it, `wait` delays it).
    pub buffer: &'a mut CommandBuffer,
    /// Registered commands.
    pub registry: &'a CommandRegistry,
    /// Console variables.
    pub cvars: &'a mut CvarRegistry,
    /// Key bindings.
    pub binds: &'a mut KeyBindTable,
    /// `+action` button state.
    pub buttons: &'a mut KButtons,
    /// Console output.
    pub console: &'a mut ConsoleState,
    /// Mounted VFS used by `exec` after `fs_homepath`.
    pub vfs: Option<&'a Vfs>,
    /// Whether unknown commands may be forwarded to a server.
    pub connected: bool,
    /// Commands for client subsystems, in execution order.
    pub dispatched: Vec<CmdArgs>,
    /// Reliable commands to send to the server, in execution order.
    pub forwarded: Vec<String>,
}

impl CmdContext<'_> {
    /// Prints a line to the console.
    pub fn print(&mut self, line: impl Into<String>) {
        self.console.push_line(line);
    }
}

/// Runs buffered commands for one frame (`Cbuf_Execute`).
pub fn execute_frame(ctx: &mut CmdContext<'_>) {
    for _ in 0..MAX_COMMANDS_PER_FRAME {
        let Some(line) = ctx.buffer.next_command() else {
            return;
        };
        execute_string(ctx, &line);
    }
    if !ctx.buffer.is_empty() {
        tracing::warn!(
            limit = MAX_COMMANDS_PER_FRAME,
            "command buffer limit reached; deferring the rest to the next frame"
        );
    }
}

/// Executes one command line (`Cmd_ExecuteString`).
///
/// Resolution order: registered command, then cvar get/set, then forward to the server.
pub fn execute_string(ctx: &mut CmdContext<'_>, text: &str) {
    let args = CmdArgs::tokenize(text);
    if args.is_empty() {
        return;
    }
    let registry = ctx.registry;
    if let Some(def) = registry.get(args.argv(0)) {
        apply_restart_latches(ctx.cvars, args.argv(0));
        (def.handler)(ctx, &args);
        return;
    }
    if cvar_command(ctx, &args) {
        return;
    }
    forward_to_server(ctx, &args);
}

/// `Cvar_Command`: prints or sets the cvar named by `argv(0)`.
fn cvar_command(ctx: &mut CmdContext<'_>, args: &CmdArgs) -> bool {
    let name = args.argv(0);
    if ctx.cvars.get(name).is_none() {
        return false;
    }
    if args.argc() == 1 {
        print_cvar(ctx, name);
    } else {
        set_cvar(ctx, name, &args.args(), SetKind::Plain);
    }
    true
}

/// Whether `name` belongs to the network subsystem (`NET_GetCvars`), applied by `net_restart`.
fn is_net_cvar(name: &str) -> bool {
    name.get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case("net_"))
}

/// Whether `name` belongs to the filesystem (`FS_Startup`), which no client restart re-reads.
fn is_fs_cvar(name: &str) -> bool {
    name.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("fs_"))
}

/// Applies the `CVAR_LATCH` values a subsystem restart picks up before its handler runs.
///
/// `vid_restart` (and `snd_restart`, which ends in `CL_Vid_Restart_f`) restarts the renderer,
/// sound, UI and cgame, whose `Cvar_Get` calls apply every latched value except the network
/// (`net_restart`) and filesystem ones. `net_restart` (`NET_Restart_f` -> `NET_GetCvars`)
/// applies only the `net_*` cvars. Returns the cvars whose values changed.
pub fn apply_restart_latches(cvars: &mut CvarRegistry, command: &str) -> Vec<String> {
    if command.eq_ignore_ascii_case("vid_restart") || command.eq_ignore_ascii_case("snd_restart") {
        cvars.apply_latched_matching(|n| !is_net_cvar(n) && !is_fs_cvar(n))
    } else if command.eq_ignore_ascii_case("net_restart") {
        cvars.apply_latched_matching(is_net_cvar)
    } else {
        Vec::new()
    }
}

/// `CL_Disconnect` / `SV_Map_f` cheat state: `/devmap` runs with `sv_cheats 1` and unlocks every
/// `CVAR_CHEAT` cvar, `/map` runs with `sv_cheats 0` and resets them (`Cvar_SetCheatState`).
pub fn set_local_cheats(cvars: &mut CvarRegistry, enabled: bool) {
    cvars.set_cheats_enabled(enabled);
    if cvars
        .force_set("sv_cheats", if enabled { "1" } else { "0" })
        .is_ok()
    {
        // Mirrors the cheat state like the server's `CVAR_ROM | CVAR_SYSTEMINFO` cvar.
        cvars.add_flags("sv_cheats", CvarFlags::ROM);
    }
}

/// `CL_ForwardCommandToServer`.
fn forward_to_server(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    let cmd = args.argv(0);
    if cmd.starts_with('-') {
        return; // ignore key up commands
    }
    if !ctx.connected || cmd.starts_with('+') {
        ctx.print(format!("Unknown command \"{cmd}\""));
        return;
    }
    let text = if args.argc() > 1 {
        args.raw().trim().to_owned()
    } else {
        cmd.to_owned()
    };
    ctx.forwarded.push(text);
}

/// How a console/config assignment treats the cvar's flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SetKind {
    /// `set` / `<cvar> <value>`.
    Plain,
    /// `seta` / `sets` / `setu`: merges the flag.
    Flags(CvarFlags),
    /// `setl`: sets, then marks the cvar `CVAR_LATCH`.
    Latch,
}

/// Sets a cvar from the console or a config (`Cvar_Set2(.., qfalse)`), printing the error or
/// the `CVAR_LATCH` "will be changed upon restarting" notice.
///
/// While `com_crashed` is set (crash safe mode), `CVAR_UNSAFE` cvars keep their defaults.
fn set_cvar(ctx: &mut CmdContext<'_>, name: &str, value: &str, kind: SetKind) {
    let cvars = &mut *ctx.cvars;
    if cvars.get_bool("com_crashed") == Some(true)
        && cvars
            .get(name)
            .is_some_and(|c| c.flags().contains(CvarFlags::UNSAFE))
    {
        ctx.print(format!("^1{name} is unsafe. Check com_crashed."));
        return;
    }
    let latched_before = cvars
        .get(name)
        .and_then(|c| c.latched_value().map(str::to_owned));
    let result = match kind {
        SetKind::Plain => cvars.set(name, value).map(|_| ()),
        SetKind::Flags(flags) => cvars.set_with_flags(name, value, flags).map(|_| ()),
        SetKind::Latch => cvars.set_latched(name, value).map(|_| ()),
    };
    if let Err(err) = result {
        ctx.print(format!("^1{err}"));
        return;
    }
    let notice = cvars
        .get(name)
        .and_then(|c| c.latched_value())
        .filter(|l| latched_before.as_deref() != Some(*l))
        .map(|l| format!("{name} will be changed upon restarting. New value: '{l}'"));
    if let Some(line) = notice {
        ctx.print(line);
    }
}

pub(super) fn print_cvar(ctx: &mut CmdContext<'_>, name: &str) {
    let line = match ctx.cvars.get(name) {
        Some(cvar) => {
            let latched = cvar
                .latched_value()
                .map(|l| format!(" ^9latched:\"{l}^9\""))
                .unwrap_or_default();
            format!(
                "^7\"{}\" is:\"{}^7\" ^9default:\"{}^9\"{latched}",
                cvar.name(),
                cvar.value(),
                cvar.reset_value()
            )
        }
        None => format!("Cvar {name} does not exist."),
    };
    ctx.print(line);
}

/// `Q_atoi`: leading optional sign and digits, `0` otherwise.
pub(super) fn atoi(s: &str) -> i64 {
    let s = s.trim_start();
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    let value = digits[..end].parse::<i64>().unwrap_or(0);
    if neg { -value } else { value }
}

/// `COM_DefaultExtension`: appends `ext` when the file name has no extension.
#[must_use]
pub fn default_extension(name: &str, ext: &str) -> String {
    let file = name.rsplit(['/', '\\']).next().unwrap_or(name);
    if file.contains('.') {
        name.to_owned()
    } else {
        format!("{name}{ext}")
    }
}

/// `fs_homepath/<fs_game>`, where configs, `condump` and `etconsole.log` are written.
#[must_use]
pub fn home_game_dir(cvars: &CvarRegistry) -> Option<std::path::PathBuf> {
    let home = cvars
        .get_str("fs_homepath")
        .map(str::trim)
        .filter(|h| !h.is_empty())?;
    let game = cvars
        .get_str("fs_game")
        .map(str::trim)
        .filter(|g| !g.is_empty())
        .unwrap_or("etmain");
    etgold_vfs::normalize_vfs_path(game).ok()?;
    Some(Path::new(home).join(game))
}

/// `fs_homepath/etmain`, used for client-owned menu/UI files that must not be overridden by game
/// mods (`fs_game`).
#[must_use]
pub fn home_base_dir(cvars: &CvarRegistry) -> Option<std::path::PathBuf> {
    let home = cvars
        .get_str("fs_homepath")
        .map(str::trim)
        .filter(|h| !h.is_empty())?;
    Some(Path::new(home).join("etmain"))
}

/// Reads a script for `exec`: `fs_homepath/<fs_game>/<filename>` first, then the VFS.
#[must_use]
pub fn read_script(cvars: &CvarRegistry, vfs: Option<&Vfs>, filename: &str) -> Option<String> {
    // Reject traversal, absolute paths and drive prefixes.
    etgold_vfs::normalize_vfs_path(filename).ok()?;
    let rel = filename.replace('\\', "/");
    if let Some(dir) = home_game_dir(cvars)
        && let Ok(bytes) = std::fs::read(dir.join(&rel))
    {
        return Some(String::from_utf8_lossy(&bytes).into_owned());
    }
    vfs.and_then(|v| v.read_string(&rel).ok())
}

/// Registers the built-in commands, `+`/`-` buttons and local subsystem commands.
pub fn register_builtins(reg: &mut CommandRegistry) {
    reg.add(
        "wait",
        "Delays the rest of the command buffer: wait [frames]",
        cmd_wait,
    );
    reg.add_with_completion(
        "exec",
        "Executes a script file: exec <file[.cfg]>",
        cmd_exec,
        Some(complete_cfg_name),
    );
    reg.add_with_completion(
        "execq",
        "Executes a script file quietly: execq <file[.cfg]>",
        cmd_exec,
        Some(complete_cfg_name),
    );
    reg.add_with_completion(
        "vstr",
        "Inserts the value of a cvar as command text: vstr <cvar>",
        cmd_vstr,
        Some(complete_cvar_name),
    );
    reg.add("echo", "Prints text to the console.", cmd_echo);
    for (name, desc) in [
        ("set", "Sets a cvar: set <cvar> <value>"),
        ("seta", "Sets an archived cvar: seta <cvar> <value>"),
        ("sets", "Sets a serverinfo cvar: sets <cvar> <value>"),
        ("setu", "Sets a userinfo cvar: setu <cvar> <value>"),
        ("setl", "Sets a latched cvar: setl <cvar> <value>"),
    ] {
        reg.add_with_completion(name, desc, cmd_set, Some(complete_cvar_name));
    }
    reg.add_with_completion(
        "reset",
        "Resets a cvar to its default: reset <cvar>",
        cmd_reset,
        Some(complete_cvar_name),
    );
    reg.add_with_completion(
        "bind",
        "Binds a command to a key: bind <key> [command]",
        cmd_bind,
        Some(complete_bind),
    );
    reg.add_with_completion(
        "unbind",
        "Removes a key binding: unbind <key>",
        cmd_unbind,
        Some(complete_key_name),
    );
    reg.add("unbindall", "Removes all key bindings.", cmd_unbindall);
    reg.add(
        "net_restart",
        "Restarts the network, applying latched net_* cvars.",
        cmd_net_restart,
    );
    reg.add("bindlist", "Lists all key bindings.", cmd_bindlist);
    reg.add("cmdlist", "Lists commands: cmdlist [filter*]", cmd_cmdlist);
    super::cvars::register(reg);
    super::files::register(reg);
    super::profiles::register(reg);
    reg.add("clear", "Clears the console.", cmd_clear);
    reg.add("help", "Shows console help.", cmd_help);
    reg.add(
        "cmd",
        "Sends a command to the server: cmd <command> [args]",
        cmd_forward,
    );
    reg.add(
        "vote",
        "Votes on the active callvote: vote <yes|no>",
        cmd_vote,
    );

    for name in KBUTTON_NAMES {
        reg.add(&format!("+{name}"), "Button press.", cmd_button_down);
        reg.add(&format!("-{name}"), "Button release.", cmd_button_up);
    }
    for (name, desc) in LOCAL_COMMANDS {
        let handler: super::CommandHandler = match *name {
            "map" | "devmap" => cmd_map,
            _ => cmd_dispatch_local,
        };
        reg.add(name, desc, handler);
    }
    reg.set_completion("map", Some(complete_map_name));
    reg.set_completion("devmap", Some(complete_map_name));
}

impl CommandRegistry {
    /// Creates a registry holding [`register_builtins`].
    #[must_use]
    pub fn with_builtins() -> Self {
        let mut reg = Self::new();
        register_builtins(&mut reg);
        reg
    }
}

/// `map` / `devmap <name>`: sets the local cheat state (`SV_Map_f`), then hands the map load to
/// the bridge.
fn cmd_map(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if !args.argv(1).is_empty() {
        set_local_cheats(ctx.cvars, args.argv(0).eq_ignore_ascii_case("devmap"));
    }
    ctx.dispatched.push(args.clone());
}

/// `NET_Restart_f`: the latched `net_*` cvars were applied by [`apply_restart_latches`]; the
/// browser / connection sockets read them on their next open.
fn cmd_net_restart(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.dispatched.push(args.clone());
}

fn cmd_wait(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    let frames = if args.argc() == 2 {
        u32::try_from(atoi(args.argv(1))).unwrap_or(1)
    } else {
        1
    };
    ctx.buffer.set_wait(frames);
}

fn cmd_exec(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    let quiet = args.argv(0).eq_ignore_ascii_case("execq");
    if args.argc() != 2 {
        let q = if quiet { "q" } else { "" };
        ctx.print(format!("exec{q} <filename> : execute a script file"));
        return;
    }
    let filename = default_extension(args.argv(1), ".cfg");
    match read_script(ctx.cvars, ctx.vfs, &filename) {
        Some(text) => {
            if !quiet {
                ctx.print(format!("execing {filename}"));
            }
            ctx.buffer.insert_text(&text);
        }
        None => ctx.print(format!("couldn't exec {filename}")),
    }
}

fn cmd_vstr(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if args.argc() != 2 {
        ctx.print("vstr <variablename> : execute a variable command");
        return;
    }
    let text = ctx.cvars.get_str(args.argv(1)).unwrap_or("").to_owned();
    ctx.buffer.insert_text(&text);
}

fn cmd_echo(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.print(args.args());
}

fn cmd_set(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    let cmd = args.argv(0).to_ascii_lowercase();
    if args.argc() < 2 {
        ctx.print(format!("usage: {cmd} <variable> <value>"));
        return;
    }
    if args.argc() == 2 {
        print_cvar(ctx, args.argv(1));
        return;
    }
    let kind = match cmd.as_str() {
        "seta" => SetKind::Flags(CvarFlags::ARCHIVE),
        "sets" => SetKind::Flags(CvarFlags::SERVERINFO),
        "setu" => SetKind::Flags(CvarFlags::USERINFO),
        "setl" => SetKind::Latch,
        _ => SetKind::Plain,
    };
    // `seta r_mode "4" unsafe` as written for CVAR_UNSAFE cvars.
    let value = etgold_cvar::parser::set_value(args.tokens());
    set_cvar(ctx, args.argv(1), &value, kind);
}

fn cmd_reset(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if args.argc() != 2 {
        ctx.print("usage: reset <variable>");
        return;
    }
    if let Err(err) = ctx.cvars.reset(args.argv(1)).map(|_| ()) {
        ctx.print(format!("^1{err}"));
    }
}

fn cmd_bind(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if args.argc() < 2 {
        ctx.print("bind <key> [command] : attach a command to a key");
        return;
    }
    let key = args.argv(1);
    if args.argc() == 2 {
        let line = match ctx.binds.get_by_name(key) {
            Some(bound) => format!("^7\"{key}\" = ^3\"{bound}\""),
            None => format!("^9\"{key}\" is not bound"),
        };
        ctx.print(line);
        return;
    }
    let command = crate::input::binds::join_bind_command(args.tokens().get(2..).unwrap_or(&[]));
    if !ctx.binds.bind_name(key, command) {
        ctx.print(format!("^1\"{key}\" isn't a valid key"));
    }
}

fn cmd_unbind(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if args.argc() != 2 {
        ctx.print("unbind <key> : remove commands from a key");
        return;
    }
    let key = args.argv(1);
    if InputKey::from_quake_name(key).is_some() {
        ctx.binds.unbind_name(key);
    } else {
        ctx.print(format!("^1\"{key}\" isn't a valid key"));
    }
}

fn cmd_unbindall(ctx: &mut CmdContext<'_>, _args: &CmdArgs) {
    ctx.binds.unbind_all();
}

fn cmd_bindlist(ctx: &mut CmdContext<'_>, _args: &CmdArgs) {
    let lines = ctx.binds.bindlist_lines();
    ctx.print("key             bind");
    ctx.print("-----------------------------------");
    let count = lines.len();
    for line in lines {
        ctx.print(line);
    }
    ctx.print(format!("{count} bind(s)"));
}

fn cmd_cmdlist(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    let filter = (args.argc() > 1).then(|| args.argv(1).to_owned());
    let registry = ctx.registry;
    let mut count = 0usize;
    for def in registry.iter() {
        if filter
            .as_ref()
            .is_some_and(|f| !super::cvars::com_filter(f, &def.name))
        {
            continue;
        }
        ctx.print(format!("  ^7{} ^9{}", def.name, def.description));
        count += 1;
    }
    ctx.print(format!("^2{count} commands"));
}

fn cmd_clear(ctx: &mut CmdContext<'_>, _args: &CmdArgs) {
    ctx.console.scrollback.clear();
    ctx.console.scroll_to_bottom();
}

fn cmd_help(ctx: &mut CmdContext<'_>, _args: &CmdArgs) {
    ctx.print(
        "^3Commands: ^7cmdlist, cvarlist, set/seta, toggle, cycle, vstr, +vstr, exec, wait, bind, \
         bindlist, writeconfig, condump, echo, clear, netgraph, devtools, connect <ip:port>, \
         map <name>, cmd <server command>",
    );
}

/// `CL_ForwardToServer_f` (`cmd`).
fn cmd_forward(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if !ctx.connected {
        ctx.print("Not connected to a server.");
        return;
    }
    if args.argc() > 1 {
        ctx.forwarded.push(args.args());
    }
}

/// `vote` updates the local callvote HUD and is sent to the server when connected.
fn cmd_vote(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.dispatched.push(args.clone());
    if ctx.connected {
        ctx.forwarded.push(args.raw().trim().to_owned());
    }
}

fn key_arg(args: &CmdArgs) -> Option<&str> {
    let key = args.argv(1);
    (!key.is_empty()).then_some(key)
}

fn cmd_button_down(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.buttons.key_down(args.argv(0), key_arg(args));
}

fn cmd_button_up(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.buttons.key_up(args.argv(0), key_arg(args));
}

fn cmd_dispatch_local(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.dispatched.push(args.clone());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{bind_press_commands, bind_release_commands};

    struct Harness {
        buffer: CommandBuffer,
        registry: CommandRegistry,
        cvars: CvarRegistry,
        binds: KeyBindTable,
        buttons: KButtons,
        console: ConsoleState,
        connected: bool,
    }

    impl Harness {
        fn new() -> Self {
            let mut cv = CvarRegistry::new();
            cv.register_i32("cg_fov", 90, CvarFlags::ARCHIVE).unwrap();
            cv.register("fs_homepath", "", CvarFlags::ARCHIVE).unwrap();
            cv.register("fs_game", "etmain", CvarFlags::INIT).unwrap();
            let mut console = ConsoleState::default();
            console.scrollback.clear();
            Self {
                buffer: CommandBuffer::new(),
                registry: CommandRegistry::with_builtins(),
                cvars: cv,
                binds: KeyBindTable::empty(),
                buttons: KButtons::default(),
                console,
                connected: false,
            }
        }

        /// Runs one frame, returning `(dispatched, forwarded)`.
        fn frame(&mut self) -> (Vec<CmdArgs>, Vec<String>) {
            let mut ctx = CmdContext {
                buffer: &mut self.buffer,
                registry: &self.registry,
                cvars: &mut self.cvars,
                binds: &mut self.binds,
                buttons: &mut self.buttons,
                console: &mut self.console,
                vfs: None,
                connected: self.connected,
                dispatched: Vec::new(),
                forwarded: Vec::new(),
            };
            execute_frame(&mut ctx);
            (ctx.dispatched, ctx.forwarded)
        }

        fn run(&mut self, text: &str) -> (Vec<CmdArgs>, Vec<String>) {
            self.buffer.add_line(text);
            self.frame()
        }

        fn queue_all(&mut self, lines: Vec<String>) {
            for line in lines {
                self.buffer.add_line(&line);
            }
        }

        fn printed(&self) -> Vec<String> {
            self.console.scrollback.iter().cloned().collect()
        }
    }

    #[test]
    fn bound_cvar_and_echo_run_when_key_pressed() {
        let mut h = Harness::new();
        h.run("bind x \"cg_fov 100; echo hi\"");
        let binding = h.binds.get_by_name("x").unwrap().to_owned();
        assert_eq!(binding, "cg_fov 100; echo hi");

        h.queue_all(bind_press_commands(&binding, "X"));
        h.frame();
        assert_eq!(h.cvars.get_i32("cg_fov"), Some(100));
        assert_eq!(h.printed(), vec!["hi"]);

        // Releasing a down-only bind queues nothing.
        assert!(bind_release_commands(&binding, "X").is_empty());
    }

    #[test]
    fn multi_token_bind_keeps_quoted_semicolon_in_one_command() {
        let mut h = Harness::new();
        h.run("bind k echo \"hello; world\"");
        let binding = h.binds.get_by_name("k").unwrap().to_owned();
        assert_eq!(binding, "echo \"hello; world\"");
        h.queue_all(bind_press_commands(&binding, "K"));
        h.frame();
        assert_eq!(h.printed(), vec!["hello; world"]);
    }

    #[test]
    fn commented_plus_bind_keeps_its_key_on_release() {
        let mut h = Harness::new();
        h.run("bind w \"+forward // walk\"");
        let binding = h.binds.get_by_name("w").unwrap().to_owned();
        h.queue_all(bind_press_commands(&binding, "W"));
        h.queue_all(bind_press_commands("+forward", "UPARROW"));
        h.frame();
        // Releasing W must only release W's hold, not clear UPARROW's as well.
        h.queue_all(bind_release_commands(&binding, "W"));
        h.frame();
        assert!(
            h.buttons.is_active("+forward"),
            "UPARROW still holds +forward"
        );
        h.queue_all(bind_release_commands("+forward", "UPARROW"));
        h.frame();
        assert!(!h.buttons.is_active("+forward"));
    }

    #[test]
    fn wait_delays_rest_of_buffer_by_n_frames() {
        let mut h = Harness::new();
        h.run("echo a; wait 5; echo b");
        assert_eq!(h.printed(), vec!["a"]);
        for frame in 2..=5 {
            h.frame();
            assert_eq!(h.printed(), vec!["a"], "frame {frame} must still wait");
        }
        h.frame();
        assert_eq!(h.printed(), vec!["a", "b"]);

        // Bare `wait` defers to the next frame.
        h.run("echo c; wait; echo d");
        assert_eq!(h.printed().last().map(String::as_str), Some("c"));
        h.frame();
        assert_eq!(h.printed().last().map(String::as_str), Some("d"));
    }

    #[test]
    fn two_keys_on_one_button_and_compound_release() {
        let mut h = Harness::new();
        h.queue_all(bind_press_commands("+movedown", "C"));
        h.queue_all(bind_press_commands("+movedown", "CTRL"));
        h.frame();
        h.queue_all(bind_release_commands("+movedown", "C"));
        h.frame();
        assert!(h.buttons.is_active("+movedown"), "CTRL keeps crouch held");
        h.queue_all(bind_release_commands("+movedown", "CTRL"));
        h.frame();
        assert!(!h.buttons.is_active("+movedown"));

        h.queue_all(bind_press_commands("+forward;+sprint", "W"));
        h.frame();
        assert!(h.buttons.is_active("+forward"));
        assert!(h.buttons.is_active("+sprint"));
        h.queue_all(bind_release_commands("+forward;+sprint", "W"));
        h.frame();
        assert!(!h.buttons.is_active("+forward"));
        assert!(!h.buttons.is_active("+sprint"));
        assert!(h.printed().is_empty(), "button commands print nothing");
    }

    #[test]
    fn resolution_order_command_then_cvar_then_server() {
        let mut h = Harness::new();
        // A cvar named like a command never shadows the command.
        h.cvars.set("echo", "shadowed").unwrap();
        h.run("echo hello");
        assert_eq!(h.printed(), vec!["hello"]);
        assert_eq!(h.cvars.get_str("echo"), Some("shadowed"));

        // Cvar set and print.
        h.run("cg_fov 110");
        assert_eq!(h.cvars.get_i32("cg_fov"), Some(110));
        h.run("cg_fov");
        assert!(h.printed().last().unwrap().contains("\"cg_fov\" is:\"110"));

        // vstr inserts ahead of the rest of the line.
        h.run("set a \"echo from_a\"; vstr a; echo after");
        assert_eq!(h.printed()[h.printed().len() - 2..], ["from_a", "after"]);

        // Unknown commands are not sent while disconnected.
        let (_, fwd) = h.run("team s");
        assert!(fwd.is_empty());
        assert_eq!(h.printed().last().unwrap(), "Unknown command \"team\"");
        h.run("cmd say hi");
        assert_eq!(h.printed().last().unwrap(), "Not connected to a server.");

        // Connected: unknown commands and `cmd` become reliable server commands,
        // `-cmd` is ignored, `+cmd` is never sent, local commands are dispatched.
        h.connected = true;
        let script = "team s; -foo; +foo; cmd say \"hi there\"; vote yes; toggleconsole";
        let (local, fwd) = h.run(script);
        assert_eq!(fwd, vec!["team s", "say hi there", "vote yes"]);
        let local: Vec<&str> = local.iter().map(|a| a.argv(0)).collect();
        assert_eq!(local, vec!["vote", "toggleconsole"]);
        assert_eq!(h.printed().last().unwrap(), "Unknown command \"+foo\"");
    }

    #[test]
    fn exec_reads_homepath_cfg_in_file_order() {
        let name = format!("etgold-cmd-exec-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        std::fs::create_dir_all(dir.join("etmain")).unwrap();
        std::fs::write(
            dir.join("etmain/autoexec.cfg"),
            "seta cg_fov 100\nreset cg_fov\nbind k \"+attack\"\nunbind k\n\
             bind j \"echo jump\"\nseta cg_fov 120\necho loaded\n",
        )
        .unwrap();

        let mut h = Harness::new();
        h.cvars.set("fs_homepath", dir.to_str().unwrap()).unwrap();
        h.run("exec autoexec; echo after");
        // Lines applied strictly in file order (the `seta` after `reset` wins), and the
        // script runs before commands that were queued after `exec`.
        assert_eq!(h.cvars.get_i32("cg_fov"), Some(120));
        assert_eq!(h.binds.get_by_name("k"), None);
        assert_eq!(h.binds.get_by_name("j"), Some("echo jump"));
        assert_eq!(h.printed(), vec!["execing autoexec.cfg", "loaded", "after"]);

        h.run("execq autoexec.cfg");
        assert_eq!(h.printed().last().unwrap(), "loaded");
        h.run("exec missing");
        assert_eq!(h.printed().last().unwrap(), "couldn't exec missing.cfg");
        h.run("exec ../escape");
        assert_eq!(h.printed().last().unwrap(), "couldn't exec ../escape.cfg");

        let ctx = super::super::CompletionContext {
            cvars: &h.cvars,
            vfs: None,
            commands: &h.registry,
        };
        assert_eq!(
            complete_cfg_name(&ctx, 1, "auto"),
            vec!["autoexec.cfg".to_owned()]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn registry_lookup_completion_and_duplicates() {
        let mut reg = CommandRegistry::with_builtins();
        assert!(reg.contains("EXEC"));
        assert!(!reg.add("exec", "dup", cmd_echo));
        assert_eq!(reg.complete_prefix("unb"), vec!["unbind", "unbindall"]);
        let mut cv = CvarRegistry::new();
        cv.register_i32("cg_fov", 90, CvarFlags::ARCHIVE).unwrap();
        let ctx = super::super::CompletionContext {
            cvars: &cv,
            vfs: None,
            commands: &reg,
        };
        assert_eq!(
            reg.complete_argument(&ctx, "seta", 1, "cg_f"),
            vec!["cg_fov".to_owned()]
        );
        assert!(reg.complete_argument(&ctx, "seta", 2, "cg_f").is_empty());
        assert!(reg.complete_argument(&ctx, "echo", 1, "x").is_empty());
        assert_eq!(default_extension("a/b", ".cfg"), "a/b.cfg");
        assert_eq!(default_extension("a.b/c.txt", ".cfg"), "a.b/c.txt");
        assert_eq!(atoi(" 12abc"), 12);
        assert_eq!(atoi("-3"), -3);
        assert_eq!(atoi("x"), 0);
    }

    fn temp_home(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("etgold-cmd-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn toggle_cycles_value_lists_and_booleans() {
        let mut h = Harness::new();
        h.run("toggle cg_fov 90 100 110");
        assert_eq!(h.cvars.get_i32("cg_fov"), Some(100));
        h.run("toggle cg_fov 90 100 110");
        assert_eq!(h.cvars.get_i32("cg_fov"), Some(110));
        h.run("toggle cg_fov 90 100 110");
        assert_eq!(h.cvars.get_i32("cg_fov"), Some(90));
        // No match falls back to the first value.
        h.run("cg_fov 95; toggle cg_fov 90 100 110");
        assert_eq!(h.cvars.get_i32("cg_fov"), Some(90));

        h.run("toggle r_x");
        assert_eq!(h.cvars.get_str("r_x"), Some("1"));
        h.run("toggle r_x");
        assert_eq!(h.cvars.get_str("r_x"), Some("0"));
        h.run("toggle r_x 1");
        assert_eq!(h.printed().last().unwrap(), "toggle: nothing to toggle to");
    }

    #[test]
    fn cycle_wraps_both_directions() {
        let mut h = Harness::new();
        h.run("set c 1");
        let mut seen = Vec::new();
        for _ in 0..4 {
            h.run("cycle c 1 3");
            seen.push(h.cvars.get_i32("c").unwrap());
        }
        assert_eq!(seen, vec![2, 3, 1, 2]);
        h.run("set c 0");
        h.run("cycle c 4 0 2");
        assert_eq!(
            h.cvars.get_i32("c"),
            Some(3),
            "Cvar_Cycle_f wrap arithmetic"
        );
        h.run("cycle c 4 0 2");
        assert_eq!(h.cvars.get_i32("c"), Some(1));
    }

    #[test]
    fn plus_vstr_runs_press_and_release_cvars() {
        let mut h = Harness::new();
        h.run("set a \"echo pressed\"; set b \"echo released\"; bind k \"+vstr a b\"");
        let binding = h.binds.get_by_name("k").unwrap().to_owned();
        h.queue_all(bind_press_commands(&binding, "K"));
        h.frame();
        assert_eq!(h.printed(), vec!["pressed"]);
        h.queue_all(bind_release_commands(&binding, "K"));
        h.frame();
        assert_eq!(h.printed(), vec!["pressed", "released"]);
    }

    #[test]
    fn writeconfig_round_trips_through_exec() {
        let dir = temp_home("writeconfig");
        let mut h = Harness::new();
        h.cvars.set("fs_homepath", dir.to_str().unwrap()).unwrap();
        h.run("seta cg_fov 120; seta my_cfg_var \"a b\"; bind k \"say hi; echo x\"");
        h.run("bind MOUSE1 +attack; writeconfig foo");
        assert_eq!(h.printed().last().unwrap(), "Writing foo.cfg.");
        let written = std::fs::read_to_string(dir.join("etmain/foo.cfg")).unwrap();
        assert!(written.starts_with(crate::cmd::CONFIG_HEADER));
        assert!(written.contains("unbindall\n"));

        let mut fresh = Harness::new();
        fresh
            .cvars
            .set("fs_homepath", dir.to_str().unwrap())
            .unwrap();
        fresh.binds.bind_name("j", "+jump");
        fresh.run("exec foo.cfg");
        assert_eq!(fresh.cvars.get_i32("cg_fov"), Some(120));
        assert_eq!(fresh.cvars.get_str("my_cfg_var"), Some("a b"));
        assert_eq!(fresh.binds.get_by_name("MOUSE1"), Some("+attack"));
        assert_eq!(fresh.binds.get_by_name("k"), Some("say hi; echo x"));
        assert_eq!(
            fresh.binds.get_by_name("j"),
            None,
            "unbindall clears stale binds"
        );
        assert_eq!(fresh.binds, h.binds);

        // `-nd` omits cvars at their default; reserved and non-.cfg names are refused.
        h.run("cg_fov 90; writeconfig -nd nd.cfg");
        let nd = std::fs::read_to_string(dir.join("etmain/nd.cfg")).unwrap();
        assert!(!nd.contains("cg_fov"));
        assert!(
            !nd.contains("my_cfg_var"),
            "user cvars default to their first value"
        );
        assert!(nd.contains("seta fs_homepath"));
        h.run("writeconfig default");
        assert!(h.printed().last().unwrap().contains("is reserved"));
        h.run("writeconfig x.txt");
        assert!(h.printed().last().unwrap().contains("Only the '.cfg'"));
        h.run("writeconfig ../escape");
        assert!(h.printed().last().unwrap().starts_with("^1Couldn't write"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn condump_writes_plain_text() {
        let dir = temp_home("condump");
        let mut h = Harness::new();
        h.cvars.set("fs_homepath", dir.to_str().unwrap()).unwrap();
        h.run("echo ^1red ^7and ^3yellow");
        h.run("condump test.txt");
        let text = std::fs::read_to_string(dir.join("etmain/test.txt")).unwrap();
        assert_eq!(text, "red and yellow\nDumped console text to test.txt.\n");
        assert!(!text.contains('^'));
        h.run("condump test.log");
        assert!(h.printed().last().unwrap().contains("Only the '.txt'"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cvar_utilities_list_unset_trim_restart_and_unsafe() {
        let mut h = Harness::new();
        for i in 0..60 {
            h.cvars.set(&format!("zz_{i:02}"), "1").unwrap();
        }
        h.run("cvarlist zz_*");
        let printed = h.printed();
        assert_eq!(printed.last().unwrap(), "63 total cvars, 60 selected cvars");
        assert!(
            printed[0].starts_with("          ? "),
            "flag columns: {}",
            printed[0]
        );

        h.run("unset cg_fov");
        assert!(h.printed().last().unwrap().contains("is not user created"));
        h.run("unset zz_00");
        assert!(!h.cvars.contains("zz_00"));
        h.run("cvar_trim");
        assert!(h.cvars.contains("zz_01"), "cvar_trim needs -f");
        h.run("cvar_trim -fs");
        assert!(!h.cvars.contains("zz_01"));

        h.cvars.set("fs_homepath", "/tmp/keep").unwrap();
        h.run("set tmp 1; cg_fov 110; cvar_restart");
        assert!(!h.cvars.contains("tmp"));
        assert_eq!(h.cvars.get_i32("cg_fov"), Some(90));
        assert_eq!(h.cvars.get_str("fs_homepath"), Some("/tmp/keep"));

        h.run("seta r_mode \"4\" unsafe; print r_mode");
        assert_eq!(h.cvars.get_str("r_mode"), Some("4"));
        assert!(h.printed().last().unwrap().contains("\"r_mode\" is:\"4"));
    }

    #[test]
    fn setl_latches_and_restart_commands_apply_their_latched_cvars() {
        let mut h = Harness::new();
        h.cvars
            .register("r_picmip", "1", CvarFlags::ARCHIVE | CvarFlags::LATCH)
            .unwrap();
        h.cvars
            .register("net_enabled", "1", CvarFlags::ARCHIVE | CvarFlags::LATCH)
            .unwrap();
        // Stand-in for the renderer's `vid_restart` handler.
        h.registry.add("vid_restart", "", cmd_dispatch_local);

        h.run("r_picmip 2");
        assert_eq!(h.cvars.get_i32("r_picmip"), Some(1));
        assert_eq!(
            h.printed().last().map(String::as_str),
            Some("r_picmip will be changed upon restarting. New value: '2'")
        );
        h.run("r_picmip");
        assert!(h.printed().last().unwrap().contains("latched:\"2"));

        // `setl` creates a cvar immediately, then later edits latch.
        h.run("setl my_latched first; setl my_latched second");
        assert_eq!(h.cvars.get_str("my_latched"), Some("first"));
        let cvar = h.cvars.get("my_latched").unwrap();
        assert!(cvar.flags().contains(CvarFlags::LATCH));
        assert_eq!(cvar.latched_value(), Some("second"));

        h.run("net_enabled 3");
        assert_eq!(h.cvars.get_i32("net_enabled"), Some(1));

        // `vid_restart` applies renderer / script latches, not the network ones.
        let (dispatched, _) = h.run("vid_restart");
        assert_eq!(dispatched[0].argv(0), "vid_restart");
        assert_eq!(h.cvars.get_i32("r_picmip"), Some(2));
        assert_eq!(h.cvars.get_str("my_latched"), Some("second"));
        assert_eq!(h.cvars.get_i32("net_enabled"), Some(1));

        // `net_restart` applies `net_enabled`.
        let (dispatched, forwarded) = h.run("net_restart");
        assert_eq!(dispatched[0].argv(0), "net_restart");
        assert!(forwarded.is_empty());
        assert_eq!(h.cvars.get_i32("net_enabled"), Some(3));
        assert!(
            h.cvars
                .get("net_enabled")
                .unwrap()
                .latched_value()
                .is_none()
        );
    }

    #[test]
    fn devmap_unlocks_cheat_cvars_and_map_relocks_them() {
        let mut h = Harness::new();
        for name in ["r_wireframe", "r_showtris", "cg_nopredict"] {
            h.cvars.register(name, "0", CvarFlags::CHEAT).unwrap();
        }
        h.run("r_wireframe 1");
        assert_eq!(h.cvars.get_i32("r_wireframe"), Some(0));
        assert!(h.printed().last().unwrap().contains("cheat-protected"));

        let (dispatched, _) = h.run("devmap oasis");
        assert_eq!(dispatched[0].argv(0), "devmap");
        assert!(h.cvars.cheats_enabled());
        assert_eq!(h.cvars.get_str("sv_cheats"), Some("1"));
        h.run("r_wireframe 1; r_showtris 1; cg_nopredict 1");
        for name in ["r_wireframe", "r_showtris", "cg_nopredict"] {
            assert_eq!(h.cvars.get_i32(name), Some(1), "{name} writable in devmap");
        }
        // `sv_cheats` mirrors the state and is read-only.
        h.run("sv_cheats 0");
        assert_eq!(h.cvars.get_str("sv_cheats"), Some("1"));

        let (dispatched, _) = h.run("map oasis");
        assert_eq!(dispatched[0].argv(0), "map");
        assert!(!h.cvars.cheats_enabled());
        assert_eq!(h.cvars.get_str("sv_cheats"), Some("0"));
        for name in ["r_wireframe", "r_showtris", "cg_nopredict"] {
            assert_eq!(h.cvars.get_i32(name), Some(0), "{name} reset by /map");
        }
        h.run("r_showtris 1");
        assert_eq!(h.cvars.get_i32("r_showtris"), Some(0));

        // `map` without a name changes nothing.
        h.run("devmap oasis");
        h.run("map");
        assert!(h.cvars.cheats_enabled());
    }
}
