//! Command execution (`Cmd_ExecuteString`) and the built-in command set.

use std::path::Path;

use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry, atoi};
use etgold_vfs::Vfs;

use super::buffer::CommandBuffer;
use super::complete::{
    complete_bind, complete_cfg_name, complete_cvar_name, complete_key_name, complete_map_name,
};
use super::registry::{CommandHandler, CommandRegistry, dispatch_local_command};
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
    (
        "scene_shot",
        "Prints and copies a [[shot]] TOML block for the current camera: scene_shot [name]",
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

/// Maximum `.cfg` script size accepted by `exec` (4 MiB).
const MAX_CONFIG_SCRIPT_BYTES: u64 = 4 * 1024 * 1024;

/// Reads a regular file (never a FIFO/device/symlink) bounded to `max_bytes`.
fn read_bounded_regular_file(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > max_bytes {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let cap = usize::try_from(meta.len().min(64 * 1024)).unwrap_or(0);
    let mut buf = Vec::with_capacity(cap);
    file.take(max_bytes + 1).read_to_end(&mut buf).ok()?;
    if (buf.len() as u64) > max_bytes {
        return None;
    }
    Some(buf)
}

/// Reads a script for `exec`: `fs_homepath/<fs_game>/<filename>` first, then loose files in
/// the VFS game folders, then the stock base paks.
///
/// Executed scripts run with full local console trust (binds, `seta`, update feed, rcon), so
/// they may only come from the player's own files ([`Vfs::read_loose_bytes`]) or the
/// stock/client-managed base paks ([`Vfs::read_base_bytes`]). Community map paks installed in
/// `etmain/` and server-referenced `dlcache` downloads would otherwise win pak precedence and
/// run their own `default.cfg` / `autoexec.cfg` on every launch. Only `.cfg` files of at most
/// [`MAX_CONFIG_SCRIPT_BYTES`] are accepted, so `exec` cannot read other files (for example
/// `etkey.`, which Windows resolves to `etkey`) and echo them to a server, nor block on a FIFO.
#[must_use]
pub fn read_script(cvars: &CvarRegistry, vfs: Option<&Vfs>, filename: &str) -> Option<String> {
    // Reject traversal, absolute paths, control chars, and drive prefixes.
    let normalized = etgold_vfs::normalize_vfs_path(filename).ok()?;
    if !normalized.ends_with(".cfg") {
        return None;
    }
    let rel = filename.replace('\\', "/");
    if rel.ends_with(['.', ' ']) {
        return None;
    }
    if let Some(dir) = home_game_dir(cvars)
        && let Some(bytes) = read_bounded_regular_file(&dir.join(&rel), MAX_CONFIG_SCRIPT_BYTES)
    {
        return Some(etgold_vfs::decode_et_text_owned(bytes));
    }
    let bytes = vfs.and_then(|v| {
        v.read_loose_bytes(&rel)
            .or_else(|_| v.read_base_bytes(&rel))
            .ok()
    })?;
    if (bytes.len() as u64) > MAX_CONFIG_SCRIPT_BYTES {
        return None;
    }
    Some(etgold_vfs::decode_et_text_owned(bytes))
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
    // `NET_Restart_f`: the latched `net_*` cvars were applied by `apply_restart_latches`; the
    // browser / connection sockets read them on their next open.
    reg.add_local(
        "net_restart",
        "Restarts the network, applying latched net_* cvars.",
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
        let handler: CommandHandler = match *name {
            "map" | "devmap" => cmd_map,
            _ => dispatch_local_command,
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
        let mut reg = Self::default();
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

#[cfg(test)]
mod tests;
