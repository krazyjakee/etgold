//! In-client IRC chat (#107), after ET:Legacy `src/irc/irc_client.c` (`irc_server`,
//! `irc_channel`, `irc_nickname`, `IRC_Connect`, `IRC_InitiateShutdown`, `IRC_Say`).
//!
//! A minimal RFC 1459 client over plain TCP on a background thread: `NICK` / `USER`
//! registration, `JOIN` after the `001` welcome, `PING` -> `PONG`, nick-in-use retries and
//! `PRIVMSG` / `ACTION` chat. Messages are printed to the console (`^5IRC`) and kept for the chat
//! pane (`ui/irc.rs`).
//!
//! Cvars: `irc_server`, `irc_port`, `irc_channel`, `irc_nick` (empty = the player name).
//! Commands: `irc_connect`, `irc_quit` (alias `irc_disconnect`), `irc_say <text>`, `irc_chat`.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::Duration;

use bevy::prelude::*;
use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry, strip_colors};

use crate::cmd::{CmdContext, CmdSystems, CommandRegistry, LocalCommandEvent};
use crate::ui::{ConsoleState, CvarStore};

/// Default server (`irc_server`).
pub const DEFAULT_SERVER: &str = "irc.libera.chat";
/// Default port (`irc_port`).
pub const DEFAULT_PORT: u16 = 6667;
/// Default channel (`irc_channel`, `#` optional).
pub const DEFAULT_CHANNEL: &str = "etlegacy";
/// Fallback nickname when neither `irc_nick` nor `name` give one.
pub const FALLBACK_NICK: &str = "ETGoldPlayer";
/// Longest nickname sent (`NICKLEN` on most networks).
pub const MAX_NICK_LEN: usize = 16;
/// Longest chat line sent; IRC lines are capped at 512 bytes including the prefix.
pub const MAX_SAY_LEN: usize = 400;
/// Lines kept for the chat pane.
pub const MAX_PANE_LINES: usize = 500;
/// Console prefix of IRC lines.
pub const CONSOLE_PREFIX: &str = "^5IRC^7 ";

// ---------------------------------------------------------------------------------------------
// Protocol
// ---------------------------------------------------------------------------------------------

/// One parsed IRC line: `[:prefix] COMMAND params... [:trailing]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrcMessage {
    /// Source (`nick!user@host` or a server name).
    pub prefix: Option<String>,
    /// Command or numeric, upper-cased.
    pub command: String,
    /// Parameters, the trailing one last.
    pub params: Vec<String>,
}

impl IrcMessage {
    /// Parses a line (without CR LF). IRCv3 `@tags` are skipped.
    #[must_use]
    pub fn parse(line: &str) -> Option<Self> {
        let mut rest = line.trim_end_matches(['\r', '\n']);
        if let Some(tagged) = rest.strip_prefix('@') {
            rest = tagged.split_once(' ').map_or("", |(_, r)| r).trim_start();
        }
        let prefix = if let Some(p) = rest.strip_prefix(':') {
            let (prefix, r) = p.split_once(' ')?;
            rest = r.trim_start();
            Some(prefix.to_owned())
        } else {
            None
        };
        let (command, mut rest) = match rest.split_once(' ') {
            Some((c, r)) => (c, r),
            None => (rest, ""),
        };
        if command.is_empty() {
            return None;
        }
        let mut params = Vec::new();
        loop {
            rest = rest.trim_start_matches(' ');
            if rest.is_empty() {
                break;
            }
            if let Some(trailing) = rest.strip_prefix(':') {
                params.push(trailing.to_owned());
                break;
            }
            match rest.split_once(' ') {
                Some((p, r)) => {
                    params.push(p.to_owned());
                    rest = r;
                }
                None => {
                    params.push(rest.to_owned());
                    break;
                }
            }
        }
        Some(Self {
            prefix,
            command: command.to_ascii_uppercase(),
            params,
        })
    }

    /// Nick part of the prefix.
    #[must_use]
    pub fn nick(&self) -> Option<&str> {
        self.prefix
            .as_deref()
            .map(|p| p.split(['!', '@']).next().unwrap_or(p))
    }

    /// Parameter `i`, or `""`.
    #[must_use]
    pub fn param(&self, i: usize) -> &str {
        self.params.get(i).map_or("", String::as_str)
    }
}

/// Removes CR, LF and NUL so user text can't inject extra commands.
#[must_use]
pub fn sanitize_text(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\r' | '\n' | '\0'))
        .collect()
}

/// Truncates to at most `max` bytes on a char boundary.
#[must_use]
pub fn truncate_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Formats `COMMAND p1 p2 :trailing\r\n`; the trailing parameter is sanitized.
#[must_use]
pub fn format_line(command: &str, params: &[&str], trailing: Option<&str>) -> String {
    let mut line = command.to_owned();
    for p in params {
        line.push(' ');
        line.push_str(&sanitize_text(p).replace(' ', ""));
    }
    if let Some(t) = trailing {
        line.push_str(" :");
        line.push_str(&sanitize_text(t));
    }
    line.push_str("\r\n");
    line
}

/// `#etlegacy` from `etlegacy` / `#etlegacy`.
#[must_use]
pub fn normalize_channel(raw: &str) -> String {
    let raw = sanitize_text(raw.trim()).replace([' ', ','], "");
    if raw.is_empty() {
        format!("#{DEFAULT_CHANNEL}")
    } else if raw.starts_with(['#', '&']) {
        raw
    } else {
        format!("#{raw}")
    }
}

/// A valid IRC nickname from a (colour-coded) player name.
#[must_use]
pub fn sanitize_nick(raw: &str) -> String {
    let mut nick: String = strip_colors(raw)
        .chars()
        .map(|c| if c == ' ' { '_' } else { c })
        .filter(|c| c.is_ascii_alphanumeric() || "[]\\`_^{|}-".contains(*c))
        .collect();
    while nick.starts_with(|c: char| c.is_ascii_digit() || c == '-') {
        nick.remove(0);
    }
    nick.truncate(MAX_NICK_LEN);
    if nick.is_empty() {
        FALLBACK_NICK.to_owned()
    } else {
        nick
    }
}

/// Connection settings read from the cvars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IrcConfig {
    /// Host name.
    pub server: String,
    /// TCP port.
    pub port: u16,
    /// `#channel`.
    pub channel: String,
    /// Nickname.
    pub nick: String,
}

impl IrcConfig {
    /// Reads `irc_server`, `irc_port`, `irc_channel`, `irc_nick` (else `name`).
    #[must_use]
    pub fn from_cvars(cvars: &CvarRegistry) -> Self {
        let server = cvars
            .get_str("irc_server")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_SERVER)
            .to_owned();
        let port = cvars
            .get_i32("irc_port")
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p != 0)
            .unwrap_or(DEFAULT_PORT);
        let channel = normalize_channel(cvars.get_str("irc_channel").unwrap_or(DEFAULT_CHANNEL));
        let nick_raw = cvars
            .get_str("irc_nick")
            .filter(|n| !n.trim().is_empty())
            .or_else(|| cvars.get_str("name"))
            .unwrap_or(FALLBACK_NICK);
        Self {
            server,
            port,
            channel,
            nick: sanitize_nick(nick_raw),
        }
    }
}

/// What the session wants done after a line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IrcEvent {
    /// Text for the console / chat pane (Quake colour codes).
    Line(String),
    /// Joined the channel.
    Joined(String),
    /// The connection ended.
    Disconnected(String),
}

/// Protocol state machine shared by the thread and the tests (no I/O).
#[derive(Debug, Clone)]
pub struct IrcSession {
    config: IrcConfig,
    /// Current nickname (may differ after a nick-in-use retry).
    pub nick: String,
    /// Registration finished (`001`).
    pub registered: bool,
    /// Channel joined.
    pub joined: bool,
}

impl IrcSession {
    /// A session for `config`.
    #[must_use]
    pub fn new(config: IrcConfig) -> Self {
        let nick = config.nick.clone();
        Self {
            config,
            nick,
            registered: false,
            joined: false,
        }
    }

    /// Registration lines sent after connecting.
    #[must_use]
    pub fn registration(&self) -> Vec<String> {
        vec![
            format_line("NICK", &[self.nick.as_str()], None),
            format_line(
                "USER",
                &[self.nick.as_str(), "0", "*"],
                Some("ETGold player"),
            ),
        ]
    }

    /// `PRIVMSG` for `irc_say`; `None` until the channel is joined or for empty text.
    #[must_use]
    pub fn say(&self, text: &str) -> Option<(String, IrcEvent)> {
        let text = sanitize_text(text.trim());
        let text = truncate_bytes(&text, MAX_SAY_LEN);
        if text.is_empty() || !self.joined {
            return None;
        }
        Some((
            format_line("PRIVMSG", &[self.config.channel.as_str()], Some(text)),
            IrcEvent::Line(format!("^3<{}>^7 {}", self.nick, text)),
        ))
    }

    /// Handles one server line: returns lines to send and events for the UI.
    pub fn handle(&mut self, msg: &IrcMessage) -> (Vec<String>, Vec<IrcEvent>) {
        let mut out = Vec::new();
        let mut events = Vec::new();
        let from = msg.nick().unwrap_or("").to_owned();
        let channel = &self.config.channel;
        match msg.command.as_str() {
            "PING" => out.push(format_line("PONG", &[], Some(msg.param(0)))),
            "001" => {
                self.registered = true;
                if let Some(nick) = msg.params.first() {
                    self.nick.clone_from(nick);
                }
                events.push(IrcEvent::Line(format!("Connected as {}", self.nick)));
                out.push(format_line("JOIN", &[channel.as_str()], None));
            }
            "433" | "432" if !self.registered => {
                // Nickname in use / erroneous: retry with a suffix.
                let base = truncate_bytes(&self.nick, MAX_NICK_LEN - 1).to_owned();
                self.nick = if msg.command == "432" {
                    FALLBACK_NICK.to_owned()
                } else {
                    format!("{base}_")
                };
                out.push(format_line("NICK", &[self.nick.as_str()], None));
            }
            "332" => events.push(IrcEvent::Line(format!("Topic: {}", msg.param(2)))),
            "JOIN" => {
                let target = msg.param(0);
                if from.eq_ignore_ascii_case(&self.nick) {
                    self.joined = true;
                    events.push(IrcEvent::Joined(target.to_owned()));
                    events.push(IrcEvent::Line(format!("Joined {target}")));
                } else {
                    events.push(IrcEvent::Line(format!("^9{from} joined {target}")));
                }
            }
            "PART" => events.push(IrcEvent::Line(format!("^9{from} left {}", msg.param(0)))),
            "QUIT" => events.push(IrcEvent::Line(format!("^9{from} quit ({})", msg.param(0)))),
            "NICK" => {
                let new = msg.param(0);
                if from.eq_ignore_ascii_case(&self.nick) {
                    self.nick = new.to_owned();
                }
                events.push(IrcEvent::Line(format!("^9{from} is now known as {new}")));
            }
            "KICK" => {
                let victim = msg.param(1);
                if victim.eq_ignore_ascii_case(&self.nick) {
                    self.joined = false;
                }
                events.push(IrcEvent::Line(format!(
                    "^1{victim} was kicked by {from} ({})",
                    msg.param(2)
                )));
            }
            "PRIVMSG" | "NOTICE" => {
                let target = msg.param(0);
                let text = msg.param(1);
                let private = target.eq_ignore_ascii_case(&self.nick);
                if let Some(ctcp) = text.strip_prefix('\u{1}') {
                    let ctcp = ctcp.trim_end_matches('\u{1}');
                    if let Some(action) = ctcp.strip_prefix("ACTION ") {
                        events.push(IrcEvent::Line(format!("^6* {from} {action}")));
                    } else if ctcp == "VERSION" && msg.command == "PRIVMSG" && !from.is_empty() {
                        let reply = format!("\u{1}VERSION {}\u{1}", crate::crash::version_string());
                        out.push(format_line("NOTICE", &[from.as_str()], Some(&reply)));
                    }
                } else if from.is_empty() || (msg.command == "NOTICE" && !private && !self.joined) {
                    // Server notices during registration.
                    events.push(IrcEvent::Line(format!("^9{text}")));
                } else if private {
                    events.push(IrcEvent::Line(format!("^6*{from}*^7 {text}")));
                } else {
                    events.push(IrcEvent::Line(format!("^2<{from}>^7 {text}")));
                }
            }
            "ERROR" => events.push(IrcEvent::Disconnected(msg.param(0).to_owned())),
            cmd if cmd.len() == 3 && cmd.starts_with(['4', '5']) => {
                // Error numerics: the last parameter is human-readable.
                let text = msg.params.last().map_or("", String::as_str);
                events.push(IrcEvent::Line(format!("^3{text}")));
            }
            _ => {}
        }
        (out, events)
    }
}

// ---------------------------------------------------------------------------------------------
// Background connection
// ---------------------------------------------------------------------------------------------

enum Outgoing {
    Say(String),
    Quit,
}

fn write(stream: &mut TcpStream, line: &str) -> io::Result<()> {
    stream.write_all(line.as_bytes())
}

fn run_connection(config: IrcConfig, commands: &Receiver<Outgoing>, events: &Sender<IrcEvent>) {
    let send_event = |e: IrcEvent| {
        let _ = events.send(e);
    };
    send_event(IrcEvent::Line(format!(
        "Connecting to {}:{}...",
        config.server, config.port
    )));
    let stream = (config.server.as_str(), config.port)
        .to_socket_addrs()
        .and_then(|mut addrs| {
            addrs
                .find_map(|a| TcpStream::connect_timeout(&a, Duration::from_secs(10)).ok())
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "no address reachable"))
        });
    let mut stream = match stream {
        Ok(s) => s,
        Err(err) => {
            send_event(IrcEvent::Disconnected(format!("couldn't connect: {err}")));
            return;
        }
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
    let mut session = IrcSession::new(config);
    for line in session.registration() {
        if let Err(err) = write(&mut stream, &line) {
            send_event(IrcEvent::Disconnected(err.to_string()));
            return;
        }
    }
    let mut pending = Vec::<u8>::new();
    let mut buf = [0u8; 4096];
    loop {
        loop {
            match commands.try_recv() {
                Ok(Outgoing::Say(text)) => {
                    if let Some((line, echo)) = session.say(&text) {
                        if write(&mut stream, &line).is_err() {
                            break;
                        }
                        send_event(echo);
                    } else {
                        send_event(IrcEvent::Line("^3Not in a channel yet.".to_owned()));
                    }
                }
                Ok(Outgoing::Quit) | Err(TryRecvError::Disconnected) => {
                    let _ = write(&mut stream, &format_line("QUIT", &[], Some("ETGold")));
                    send_event(IrcEvent::Disconnected("quit".to_owned()));
                    return;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        match stream.read(&mut buf) {
            Ok(0) => {
                send_event(IrcEvent::Disconnected("connection closed".to_owned()));
                return;
            }
            Ok(n) => pending.extend_from_slice(&buf[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(e) => {
                send_event(IrcEvent::Disconnected(e.to_string()));
                return;
            }
        }
        while let Some(pos) = pending.iter().position(|b| *b == b'\n') {
            let raw: Vec<u8> = pending.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&raw);
            let Some(msg) = IrcMessage::parse(&line) else {
                continue;
            };
            let (out, evs) = session.handle(&msg);
            for line in out {
                let _ = write(&mut stream, &line);
            }
            for ev in evs {
                let done = matches!(ev, IrcEvent::Disconnected(_));
                send_event(ev);
                if done {
                    return;
                }
            }
        }
        if pending.len() > 64 * 1024 {
            pending.clear();
        }
    }
}

struct Connection {
    commands: Sender<Outgoing>,
    events: Mutex<Receiver<IrcEvent>>,
}

/// IRC client state: the connection and the chat pane.
#[derive(Resource, Default)]
pub struct IrcClient {
    connection: Option<Connection>,
    /// Channel joined, if any.
    pub channel: Option<String>,
    /// Recent lines for the chat pane (Quake colour codes).
    pub lines: VecDeque<String>,
    /// Chat pane visible.
    pub show_pane: bool,
    /// Chat pane input.
    pub input: String,
    /// Lines received while the pane was hidden.
    pub unread: u64,
}

impl IrcClient {
    /// Whether a connection (or attempt) is active.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.connection.is_some()
    }

    /// Starts a connection on a background thread.
    pub fn connect(&mut self, config: IrcConfig) -> Result<(), String> {
        if self.connection.is_some() {
            return Err("already connected; irc_quit first".to_owned());
        }
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("etgold-irc".to_owned())
            .spawn(move || run_connection(config, &cmd_rx, &ev_tx))
            .map_err(|e| e.to_string())?;
        self.connection = Some(Connection {
            commands: cmd_tx,
            events: Mutex::new(ev_rx),
        });
        Ok(())
    }

    /// Sends `QUIT` and drops the connection.
    pub fn quit(&mut self) {
        if let Some(conn) = &self.connection {
            let _ = conn.commands.send(Outgoing::Quit);
        }
    }

    /// Queues a channel message.
    pub fn say(&mut self, text: &str) -> bool {
        self.connection
            .as_ref()
            .is_some_and(|c| c.commands.send(Outgoing::Say(text.to_owned())).is_ok())
    }

    /// Appends a pane line.
    pub fn push_line(&mut self, line: String) {
        while self.lines.len() >= MAX_PANE_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(line);
        if !self.show_pane {
            self.unread += 1;
        }
    }

    /// Drains thread events.
    fn drain(&mut self) -> Vec<IrcEvent> {
        let Some(conn) = &self.connection else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut closed = false;
        if let Ok(rx) = conn.events.lock() {
            loop {
                match rx.try_recv() {
                    Ok(ev) => out.push(ev),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        closed = true;
                        break;
                    }
                }
            }
        }
        if closed || out.iter().any(|e| matches!(e, IrcEvent::Disconnected(_))) {
            self.connection = None;
            self.channel = None;
        }
        out
    }
}

// ---------------------------------------------------------------------------------------------
// Bevy
// ---------------------------------------------------------------------------------------------

/// IRC cvars, commands and the connection pump.
pub struct EtIrcPlugin;

impl Plugin for EtIrcPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<IrcClient>()
            .add_systems(Startup, register_irc_system)
            .add_systems(
                Update,
                (
                    irc_command_system.after(CmdSystems::Execute),
                    pump_irc_system,
                )
                    .chain(),
            );
    }
}

/// Registers the `irc_*` cvars.
pub fn register_irc_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register("irc_server", DEFAULT_SERVER, CvarFlags::ARCHIVE);
    let _ = reg.register("irc_port", &DEFAULT_PORT.to_string(), CvarFlags::ARCHIVE);
    let _ = reg.register("irc_channel", DEFAULT_CHANNEL, CvarFlags::ARCHIVE);
    let _ = reg.register("irc_nick", "", CvarFlags::ARCHIVE);
}

fn cmd_dispatch_local(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.dispatched.push(args.clone());
}

/// Registers the `irc_*` commands.
pub fn register_irc_commands(reg: &mut CommandRegistry) {
    for (name, desc) in [
        (
            "irc_connect",
            "Connects to the IRC server (irc_server / irc_channel / irc_nick).",
        ),
        ("irc_quit", "Disconnects from IRC."),
        ("irc_disconnect", "Disconnects from IRC."),
        (
            "irc_say",
            "Sends a message to the IRC channel: irc_say <text>",
        ),
        ("irc_chat", "Opens or closes the IRC chat pane."),
    ] {
        reg.add(name, desc, cmd_dispatch_local);
    }
}

fn register_irc_system(registry: Option<ResMut<CommandRegistry>>, mut cvars: ResMut<CvarStore>) {
    if let Some(mut registry) = registry {
        register_irc_commands(&mut registry);
    }
    register_irc_cvars(&mut cvars.0);
}

fn irc_command_system(
    mut local: MessageReader<LocalCommandEvent>,
    cvars: Res<CvarStore>,
    mut irc: ResMut<IrcClient>,
    mut console: ResMut<ConsoleState>,
) {
    for ev in local.read() {
        match ev.name().as_str() {
            "irc_connect" => {
                if let Err(err) = irc.connect(IrcConfig::from_cvars(&cvars.0)) {
                    console.push_line(format!("{CONSOLE_PREFIX}{err}"));
                }
            }
            "irc_quit" | "irc_disconnect" => {
                if irc.is_connected() {
                    irc.quit();
                } else {
                    console.push_line(format!("{CONSOLE_PREFIX}not connected"));
                }
            }
            "irc_say" => {
                let text = ev.0.args();
                if text.trim().is_empty() {
                    console.push_line("usage: irc_say <text>");
                } else if !irc.say(&text) {
                    console.push_line(format!("{CONSOLE_PREFIX}not connected; use irc_connect"));
                }
            }
            "irc_chat" => {
                irc.show_pane = !irc.show_pane;
                if irc.show_pane {
                    irc.unread = 0;
                }
            }
            _ => {}
        }
    }
}

fn pump_irc_system(mut irc: ResMut<IrcClient>, mut console: ResMut<ConsoleState>) {
    for ev in irc.drain() {
        let line = match ev {
            IrcEvent::Line(text) => text,
            IrcEvent::Joined(channel) => {
                irc.channel = Some(channel);
                continue;
            }
            IrcEvent::Disconnected(reason) => format!("^1Disconnected: {reason}"),
        };
        console.push_line(format!("{CONSOLE_PREFIX}{line}"));
        irc.push_line(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> IrcSession {
        IrcSession::new(IrcConfig {
            server: DEFAULT_SERVER.to_owned(),
            port: DEFAULT_PORT,
            channel: normalize_channel("etlegacy"),
            nick: "Tester".to_owned(),
        })
    }

    fn handle(s: &mut IrcSession, line: &str) -> (Vec<String>, Vec<IrcEvent>) {
        s.handle(&IrcMessage::parse(line).unwrap())
    }

    #[test]
    fn parses_lines() {
        let m = IrcMessage::parse(":nick!user@host PRIVMSG #etlegacy :hello there\r\n").unwrap();
        assert_eq!(m.prefix.as_deref(), Some("nick!user@host"));
        assert_eq!(m.nick(), Some("nick"));
        assert_eq!(m.command, "PRIVMSG");
        assert_eq!(m.params, vec!["#etlegacy", "hello there"]);

        let m = IrcMessage::parse("PING :irc.libera.chat").unwrap();
        assert_eq!((m.prefix, m.command.as_str()), (None, "PING"));
        assert_eq!(m.params, vec!["irc.libera.chat"]);

        let m = IrcMessage::parse("@time=x :srv 001 Tester :Welcome  ").unwrap();
        assert_eq!(m.command, "001");
        assert_eq!(m.params, vec!["Tester", "Welcome  "]);

        let m = IrcMessage::parse(":srv  MODE  Tester  +i").unwrap();
        assert_eq!(m.params, vec!["Tester", "+i"]);
        assert_eq!(IrcMessage::parse(""), None);
        assert_eq!(IrcMessage::parse(":onlyprefix"), None);
    }

    #[test]
    fn formats_lines_without_injection() {
        assert_eq!(
            format_line("JOIN", &["#etlegacy"], None),
            "JOIN #etlegacy\r\n"
        );
        assert_eq!(
            format_line("PRIVMSG", &["#c"], Some("hi\r\nQUIT :x")),
            "PRIVMSG #c :hiQUIT :x\r\n"
        );
        assert_eq!(format_line("PONG", &[], Some("srv")), "PONG :srv\r\n");
        assert_eq!(normalize_channel("etlegacy"), "#etlegacy");
        assert_eq!(normalize_channel(" #ET Legacy "), "#ETLegacy");
        assert_eq!(normalize_channel(""), "#etlegacy");
        assert_eq!(sanitize_nick("^1Big ^7Boss!"), "Big_Boss");
        assert_eq!(sanitize_nick("123abc"), "abc");
        assert_eq!(sanitize_nick("^1"), FALLBACK_NICK);
        assert_eq!(
            sanitize_nick("averyveryverylongnickname").len(),
            MAX_NICK_LEN
        );
        assert_eq!(truncate_bytes("héllo", 2), "h");
    }

    #[test]
    fn registration_ping_join_and_chat() {
        let mut s = session();
        assert_eq!(
            s.registration(),
            vec!["NICK Tester\r\n", "USER Tester 0 * :ETGold player\r\n"]
        );
        // PING is answered with the same token, before and after registration.
        let (out, ev) = handle(&mut s, "PING :12345");
        assert_eq!(out, vec!["PONG :12345\r\n"]);
        assert!(ev.is_empty());

        // Nick in use before 001: retry with a suffix.
        let (out, _) = handle(&mut s, ":srv 433 * Tester :Nickname is already in use");
        assert_eq!(out, vec!["NICK Tester_\r\n"]);

        let (out, ev) = handle(&mut s, ":srv 001 Tester_ :Welcome to Libera");
        assert_eq!(out, vec!["JOIN #etlegacy\r\n"]);
        assert_eq!(ev, vec![IrcEvent::Line("Connected as Tester_".to_owned())]);
        assert!(s.say("too early").is_none(), "not joined yet");

        let (_, ev) = handle(&mut s, ":Tester_!u@h JOIN :#etlegacy");
        assert!(ev.contains(&IrcEvent::Joined("#etlegacy".to_owned())));
        assert!(s.joined);

        let (out, ev) = handle(&mut s, ":bob!b@h PRIVMSG #etlegacy :hi all");
        assert!(out.is_empty());
        assert_eq!(ev, vec![IrcEvent::Line("^2<bob>^7 hi all".to_owned())]);
        let (_, ev) = handle(&mut s, ":bob!b@h PRIVMSG #etlegacy :\u{1}ACTION waves\u{1}");
        assert_eq!(ev, vec![IrcEvent::Line("^6* bob waves".to_owned())]);
        let (out, _) = handle(&mut s, ":bob!b@h PRIVMSG Tester_ :\u{1}VERSION\u{1}");
        assert!(out[0].starts_with("NOTICE bob :\u{1}VERSION ETGold "));

        let (line, echo) = s.say("  hello\n#etlegacy  ").unwrap();
        assert_eq!(line, "PRIVMSG #etlegacy :hello#etlegacy\r\n");
        assert_eq!(
            echo,
            IrcEvent::Line("^3<Tester_>^7 hello#etlegacy".to_owned())
        );

        let (_, ev) = handle(&mut s, "ERROR :Closing Link: timeout");
        assert_eq!(
            ev,
            vec![IrcEvent::Disconnected("Closing Link: timeout".to_owned())]
        );
    }

    #[test]
    fn config_from_cvars() {
        let mut reg = CvarRegistry::new();
        register_irc_cvars(&mut reg);
        reg.register("name", "^1Sni^7per", CvarFlags::ARCHIVE)
            .unwrap();
        let cfg = IrcConfig::from_cvars(&reg);
        assert_eq!(cfg.server, DEFAULT_SERVER);
        assert_eq!(cfg.port, 6667);
        assert_eq!(cfg.channel, "#etlegacy");
        assert_eq!(cfg.nick, "Sniper", "falls back to the player name");
        reg.set("irc_nick", "Other").unwrap();
        reg.set("irc_port", "70000").unwrap();
        let cfg = IrcConfig::from_cvars(&reg);
        assert_eq!((cfg.nick.as_str(), cfg.port), ("Other", DEFAULT_PORT));
    }

    #[test]
    fn pane_is_bounded_and_counts_unread() {
        let mut irc = IrcClient::default();
        for i in 0..(MAX_PANE_LINES + 3) {
            irc.push_line(i.to_string());
        }
        assert_eq!(irc.lines.len(), MAX_PANE_LINES);
        assert_eq!(irc.unread, (MAX_PANE_LINES + 3) as u64);
        assert!(!irc.say("x"), "no connection");
    }
}
