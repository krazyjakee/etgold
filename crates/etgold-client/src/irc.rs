//! In-client IRC chat (#107), after ET:Legacy `src/irc/irc_client.c` (`irc_server`,
//! `irc_channel`, `irc_nickname`, `IRC_Connect`, `IRC_InitiateShutdown`, `IRC_Say`).
//!
//! A minimal RFC 1459 client over TCP (TLS with `irc_tls 1` or on port 6697) on a background
//! thread: `NICK` / `USER` registration, `JOIN` after the `001` welcome, `PING` -> `PONG`, bounded
//! nick-in-use retries and `PRIVMSG` / `ACTION` chat. Messages are printed to the console
//! (`^5IRC`) and kept for the chat pane (`ui/irc.rs`).
//!
//! The thread has write and idle (`PING`) timeouts, discards oversized lines whole, throttles
//! CTCP replies, and hands events to the frame loop through a bounded queue (chat lines are
//! dropped, not buffered without limit, when the UI falls behind).
//!
//! Cvars: `irc_server`, `irc_port`, `irc_channel`, `irc_nickname`, `irc_mode`, `irc_tls`, and
//! ETGold's older `irc_nick`. `irc_mode` is ET:Legacy's bitmask (`IRCM_*`): `1` connects to IRC
//! when connecting to a game server, `2` uses `irc_nickname` instead of the player name, `4`
//! keeps channel traffic out of the console (the chat pane still shows it).
//! Commands: `irc_connect`, `irc_quit` (alias `irc_disconnect`), `irc_say <text>`, `irc_chat`.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
/// Default `irc_nickname` (`irc_client.c`).
pub const DEFAULT_NICKNAME: &str = "ETLClient";
/// `irc_mode` bit: connect to IRC when connecting to a server (`IRCM_AUTO_CONNECT`).
pub const IRCM_AUTO_CONNECT: i32 = 1;
/// `irc_mode` bit: use `irc_nickname` instead of the player name
/// (`IRCM_AUTO_OVERRIDE_NICKNAME`).
pub const IRCM_AUTO_OVERRIDE_NICKNAME: i32 = 2;
/// `irc_mode` bit: don't print channel traffic (`IRCM_MUTE_CHANNEL`).
pub const IRCM_MUTE_CHANNEL: i32 = 4;

/// `irc_mode`.
#[must_use]
pub fn irc_mode(cvars: &CvarRegistry) -> i32 {
    cvars.get_i32("irc_mode").unwrap_or(0)
}
/// Longest nickname sent (`NICKLEN` on most networks).
pub const MAX_NICK_LEN: usize = 16;
/// Longest chat line sent; IRC lines are capped at 512 bytes including the prefix.
pub const MAX_SAY_LEN: usize = 400;
/// Lines kept for the chat pane.
pub const MAX_PANE_LINES: usize = 500;
/// Console prefix of IRC lines.
pub const CONSOLE_PREFIX: &str = "^5IRC^7 ";
/// Standard IRC-over-TLS port; TLS is always used on it.
pub const TLS_PORT: u16 = 6697;
/// Nick retries (`433` / `432`) before giving up on registration.
pub const MAX_NICK_RETRIES: u32 = 5;
/// Minimum interval between CTCP `VERSION` replies.
pub const CTCP_REPLY_INTERVAL: Duration = Duration::from_secs(10);
/// Events queued between the IRC thread and the frame loop.
pub const EVENT_QUEUE_LEN: usize = 1024;
/// Longest line accepted (IRCv3 tags included); longer lines are discarded whole.
pub const MAX_LINE_BYTES: usize = 16 * 1024;
/// Connect and TLS handshake timeout.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Socket write timeout; a peer that stops reading for this long is dropped.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Silence from the server after which the client sends a `PING`.
pub const IDLE_PING_AFTER: Duration = Duration::from_secs(120);
/// Further silence after that `PING` before the connection is considered dead.
pub const PING_TIMEOUT: Duration = Duration::from_secs(60);
/// Socket read poll interval (how often queued commands are serviced).
const POLL_INTERVAL: Duration = Duration::from_millis(100);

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
    /// Connect over TLS (`irc_tls`, or always on [`TLS_PORT`]).
    pub tls: bool,
}

impl IrcConfig {
    /// Reads `irc_server`, `irc_port`, `irc_channel`, `irc_tls` and the nickname
    /// (`IRC_InitialiseUser`): `irc_nickname` when `irc_mode & 2`, else ETGold's `irc_nick` when
    /// set, else the player `name`.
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
        let non_empty = |name: &str| cvars.get_str(name).filter(|n| !n.trim().is_empty());
        let nick_raw = (irc_mode(cvars) & IRCM_AUTO_OVERRIDE_NICKNAME != 0)
            .then(|| non_empty("irc_nickname"))
            .flatten()
            .or_else(|| non_empty("irc_nick"))
            .or_else(|| cvars.get_str("name"))
            .unwrap_or(FALLBACK_NICK);
        let tls = port == TLS_PORT || cvars.get_i32("irc_tls").is_some_and(|v| v != 0);
        Self {
            server,
            port,
            channel,
            nick: sanitize_nick(nick_raw),
            tls,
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
    /// Left the channel (own `PART`, or kicked).
    Parted(String),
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
    /// Base the nick-in-use retries are derived from.
    nick_base: String,
    /// `433` / `432` replies seen during registration.
    nick_retries: u32,
    /// Last CTCP reply sent (throttle).
    last_ctcp_reply: Option<Instant>,
}

impl IrcSession {
    /// A session for `config`.
    #[must_use]
    pub fn new(config: IrcConfig) -> Self {
        let nick = config.nick.clone();
        Self {
            config,
            nick_base: nick.clone(),
            nick,
            registered: false,
            joined: false,
            nick_retries: 0,
            last_ctcp_reply: None,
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
        self.handle_at(msg, Instant::now())
    }

    /// [`Self::handle`] at time `now` (for the CTCP throttle).
    pub fn handle_at(&mut self, msg: &IrcMessage, now: Instant) -> (Vec<String>, Vec<IrcEvent>) {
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
                self.nick_retries += 1;
                if self.nick_retries > MAX_NICK_RETRIES {
                    out.push(format_line("QUIT", &[], Some("ETGold")));
                    events.push(IrcEvent::Disconnected(format!(
                        "no usable nickname after {MAX_NICK_RETRIES} retries"
                    )));
                } else {
                    if msg.command == "432" && self.nick_base != FALLBACK_NICK {
                        // Erroneous nickname: switch to the fallback.
                        FALLBACK_NICK.clone_into(&mut self.nick_base);
                        self.nick = FALLBACK_NICK.to_owned();
                    } else {
                        // In use: one more `_` per retry, so every attempt is a new nickname
                        // even at `MAX_NICK_LEN`.
                        let suffix = "_".repeat(self.nick_retries as usize);
                        let keep = MAX_NICK_LEN.saturating_sub(suffix.len());
                        self.nick = format!("{}{suffix}", truncate_bytes(&self.nick_base, keep));
                    }
                    out.push(format_line("NICK", &[self.nick.as_str()], None));
                }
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
            "PART" => {
                let target = msg.param(0);
                if from.eq_ignore_ascii_case(&self.nick) {
                    self.joined = false;
                    events.push(IrcEvent::Parted(target.to_owned()));
                }
                events.push(IrcEvent::Line(format!("^9{from} left {target}")));
            }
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
                    events.push(IrcEvent::Parted(msg.param(0).to_owned()));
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
                    } else if ctcp == "VERSION"
                        && msg.command == "PRIVMSG"
                        && private
                        && !from.is_empty()
                        && self
                            .last_ctcp_reply
                            .is_none_or(|t| now.duration_since(t) >= CTCP_REPLY_INTERVAL)
                    {
                        // Only direct requests, at most one reply per interval (no flood
                        // amplification via channel broadcasts).
                        self.last_ctcp_reply = Some(now);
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

/// Splits a byte stream into `\n`-terminated lines. A line longer than [`MAX_LINE_BYTES`] is
/// discarded whole, up to and including its `\n`, so its tail is never parsed as a command.
#[derive(Debug, Default)]
pub struct LineFramer {
    pending: Vec<u8>,
    /// Dropping the rest of an oversized line.
    discarding: bool,
}

impl LineFramer {
    /// Feeds received bytes; returns the complete lines (with their line endings).
    pub fn push(&mut self, mut data: &[u8]) -> Vec<Vec<u8>> {
        let mut lines = Vec::new();
        while let Some(pos) = data.iter().position(|b| *b == b'\n') {
            let (line, rest) = data.split_at(pos + 1);
            data = rest;
            if std::mem::take(&mut self.discarding) {
                // Tail of an oversized line.
                continue;
            }
            if self.pending.len() + line.len() <= MAX_LINE_BYTES {
                let mut full = std::mem::take(&mut self.pending);
                full.extend_from_slice(line);
                lines.push(full);
            } else {
                self.pending.clear();
            }
        }
        if !self.discarding {
            if self.pending.len() + data.len() > MAX_LINE_BYTES {
                self.pending.clear();
                self.discarding = true;
            } else {
                self.pending.extend_from_slice(data);
            }
        }
        lines
    }
}

/// Bounded event queue to the frame loop. Chat lines are dropped (and counted) while it is
/// full; state changes (`Joined` / `Parted` / `Disconnected`) wait for room.
struct EventSink<'a> {
    tx: &'a SyncSender<IrcEvent>,
    dropped: u64,
}

impl<'a> EventSink<'a> {
    fn new(tx: &'a SyncSender<IrcEvent>) -> Self {
        Self { tx, dropped: 0 }
    }

    /// Queues a line without blocking; `false` when the queue is full (or closed).
    fn try_line(&self, text: String) -> bool {
        self.tx.try_send(IrcEvent::Line(text)).is_ok()
    }

    fn send(&mut self, event: IrcEvent) {
        match event {
            IrcEvent::Line(text) => {
                if self.dropped > 0 {
                    let notice = format!("^3({} lines dropped: too much traffic)", self.dropped);
                    if !self.try_line(notice) {
                        // Still full: this line is dropped too.
                        self.dropped += 1;
                        return;
                    }
                    self.dropped = 0;
                }
                if !self.try_line(text) {
                    self.dropped += 1;
                }
            }
            other => {
                let _ = self.tx.send(other);
            }
        }
    }
}

/// Plain or TLS connection.
enum IrcStream {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for IrcStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(s) => s.read(buf),
        }
    }
}

impl Write for IrcStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(s) => s.flush(),
        }
    }
}

/// Writes and flushes a line (a TLS write only buffers until flushed).
fn write(stream: &mut IrcStream, line: &str) -> io::Result<()> {
    stream.write_all(line.as_bytes())?;
    stream.flush()
}

/// rustls client config (ring provider, Mozilla roots from `webpki-roots`).
fn tls_config() -> io::Result<Arc<rustls::ClientConfig>> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// Connects (and completes the TLS handshake) with timeouts set.
fn open_stream(config: &IrcConfig) -> io::Result<IrcStream> {
    let mut tcp = (config.server.as_str(), config.port)
        .to_socket_addrs()
        .and_then(|mut addrs| {
            addrs
                .find_map(|a| TcpStream::connect_timeout(&a, CONNECT_TIMEOUT).ok())
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "no address reachable"))
        })?;
    tcp.set_write_timeout(Some(WRITE_TIMEOUT))?;
    if !config.tls {
        tcp.set_read_timeout(Some(POLL_INTERVAL))?;
        return Ok(IrcStream::Plain(tcp));
    }
    let name = rustls::pki_types::ServerName::try_from(config.server.clone())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let mut conn = rustls::ClientConnection::new(tls_config()?, name).map_err(io::Error::other)?;
    tcp.set_read_timeout(Some(CONNECT_TIMEOUT))?;
    let started = Instant::now();
    while conn.is_handshaking() {
        let (read, written) = conn.complete_io(&mut tcp)?;
        if read == 0 && written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed during TLS handshake",
            ));
        }
        if started.elapsed() > CONNECT_TIMEOUT * 2 {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "TLS handshake timed out",
            ));
        }
    }
    tcp.set_read_timeout(Some(POLL_INTERVAL))?;
    Ok(IrcStream::Tls(Box::new(rustls::StreamOwned::new(
        conn, tcp,
    ))))
}

fn run_connection(config: IrcConfig, commands: &Receiver<Outgoing>, events: &SyncSender<IrcEvent>) {
    let mut sink = EventSink::new(events);
    sink.send(IrcEvent::Line(format!(
        "Connecting to {}:{}{}...",
        config.server,
        config.port,
        if config.tls { " (TLS)" } else { "" }
    )));
    let reason = match open_stream(&config) {
        Ok(mut stream) => session_loop(&mut stream, config, commands, &mut sink),
        Err(err) => format!("couldn't connect: {err}"),
    };
    sink.send(IrcEvent::Disconnected(reason));
}

/// Runs the session until it ends; returns the disconnect reason.
fn session_loop(
    stream: &mut IrcStream,
    config: IrcConfig,
    commands: &Receiver<Outgoing>,
    sink: &mut EventSink<'_>,
) -> String {
    let mut session = IrcSession::new(config);
    for line in session.registration() {
        if let Err(err) = write(stream, &line) {
            return format!("write failed: {err}");
        }
    }
    let mut framer = LineFramer::default();
    let mut buf = [0u8; 4096];
    let mut last_rx = Instant::now();
    let mut ping_sent = false;
    loop {
        loop {
            match commands.try_recv() {
                Ok(Outgoing::Say(text)) => {
                    if let Some((line, echo)) = session.say(&text) {
                        if let Err(err) = write(stream, &line) {
                            return format!("write failed: {err}");
                        }
                        sink.send(echo);
                    } else {
                        sink.send(IrcEvent::Line("^3Not in a channel yet.".to_owned()));
                    }
                }
                Ok(Outgoing::Quit) | Err(TryRecvError::Disconnected) => {
                    let _ = write(stream, &format_line("QUIT", &[], Some("ETGold")));
                    return "quit".to_owned();
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        match stream.read(&mut buf) {
            Ok(0) => return "connection closed".to_owned(),
            Ok(n) => {
                last_rx = Instant::now();
                ping_sent = false;
                for raw in framer.push(&buf[..n]) {
                    let line = String::from_utf8_lossy(&raw);
                    let Some(msg) = IrcMessage::parse(&line) else {
                        continue;
                    };
                    let (out, evs) = session.handle(&msg);
                    for line in out {
                        if let Err(err) = write(stream, &line) {
                            return format!("write failed: {err}");
                        }
                    }
                    for ev in evs {
                        if let IrcEvent::Disconnected(reason) = ev {
                            return reason;
                        }
                        sink.send(ev);
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                // Idle: probe half-open connections with a PING, then give up.
                let idle = last_rx.elapsed();
                if !ping_sent && idle >= IDLE_PING_AFTER {
                    if let Err(err) = write(stream, &format_line("PING", &[], Some("etgold"))) {
                        return format!("write failed: {err}");
                    }
                    ping_sent = true;
                } else if ping_sent && idle >= IDLE_PING_AFTER + PING_TIMEOUT {
                    return format!("ping timeout ({}s)", idle.as_secs());
                }
            }
            Err(e) => return e.to_string(),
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
        let (ev_tx, ev_rx) = mpsc::sync_channel(EVENT_QUEUE_LEN);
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

    /// Drains thread events without mutably borrowing `self`; returns `(events, disconnected)`.
    fn poll_events(&self) -> (Vec<IrcEvent>, bool) {
        let Some(conn) = &self.connection else {
            return (Vec::new(), false);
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
        let disconnected = closed || out.iter().any(|e| matches!(e, IrcEvent::Disconnected(_)));
        (out, disconnected)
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
    let _ = reg.register(
        "irc_server",
        DEFAULT_SERVER,
        CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
    );
    let _ = reg.register(
        "irc_port",
        &DEFAULT_PORT.to_string(),
        CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
    );
    let _ = reg.register(
        "irc_channel",
        DEFAULT_CHANNEL,
        CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
    );
    let _ = reg.register(
        "irc_nickname",
        DEFAULT_NICKNAME,
        CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
    );
    let _ = reg.register("irc_mode", "0", CvarFlags::ARCHIVE | CvarFlags::PROTECTED);
    // ETGold's pre-`irc_nickname` override, still honoured when set.
    let _ = reg.register("irc_nick", "", CvarFlags::ARCHIVE | CvarFlags::PROTECTED);
    let _ = reg.register("irc_tls", "0", CvarFlags::ARCHIVE | CvarFlags::PROTECTED);
}

fn cmd_dispatch_local(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.dispatched.push(args.clone());
}

/// Registers the `irc_*` commands.
pub fn register_irc_commands(reg: &mut CommandRegistry) {
    for (name, desc) in [
        (
            "irc_connect",
            "Connects to the IRC server (irc_server / irc_channel / irc_nickname).",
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
            // `CL_Connect_f`: `irc_mode & IRCM_AUTO_CONNECT` joins IRC with the game server.
            "connect" | "reconnect" => {
                if irc_mode(&cvars.0) & IRCM_AUTO_CONNECT != 0
                    && !irc.is_connected()
                    && let Err(err) = irc.connect(IrcConfig::from_cvars(&cvars.0))
                {
                    console.push_line(format!("{CONSOLE_PREFIX}{err}"));
                }
            }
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

fn pump_irc_system(
    mut irc: ResMut<IrcClient>,
    mut console: ResMut<ConsoleState>,
    cvars: Res<CvarStore>,
) {
    if !irc.is_connected() {
        return;
    }
    let (events, disconnected) = irc.poll_events();
    if events.is_empty() && !disconnected {
        return;
    }
    if disconnected {
        irc.connection = None;
        irc.channel = None;
    }
    let muted = irc_mode(&cvars.0) & IRCM_MUTE_CHANNEL != 0;
    for ev in events {
        let line = match ev {
            IrcEvent::Line(text) => text,
            IrcEvent::Joined(channel) => {
                irc.channel = Some(channel);
                continue;
            }
            IrcEvent::Parted(_) => {
                irc.channel = None;
                continue;
            }
            IrcEvent::Disconnected(reason) => {
                let line = format!("^1Disconnected: {reason}");
                console.push_line(format!("{CONSOLE_PREFIX}{line}"));
                irc.push_line(line);
                continue;
            }
        };
        // `IRCM_MUTE_CHANNEL` (`IRC_Display`): channel traffic stays in the chat pane only.
        if !muted {
            console.push_line(format!("{CONSOLE_PREFIX}{line}"));
        }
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
            tls: false,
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
        assert!(!cfg.tls);
        reg.set("irc_port", "6697").unwrap();
        assert!(IrcConfig::from_cvars(&reg).tls, "6697 is always TLS");
        reg.set("irc_port", "7000").unwrap();
        reg.set("irc_tls", "1").unwrap();
        assert!(IrcConfig::from_cvars(&reg).tls);
        assert!(tls_config().is_ok());
    }

    #[test]
    fn etlegacy_irc_nickname_and_mode_from_an_imported_config() {
        let mut reg = CvarRegistry::new();
        register_irc_cvars(&mut reg);
        reg.register("name", "^1Sni^7per", CvarFlags::ARCHIVE)
            .unwrap();
        assert_eq!(reg.get_str("irc_nickname"), Some(DEFAULT_NICKNAME));
        assert_eq!(reg.get_i32("irc_mode"), Some(0));
        // An ET:Legacy etconfig.cfg.
        let rest = reg.apply_cfg("seta irc_nickname \"LegacyNick\"\nseta irc_mode \"0\"\n");
        assert!(rest.is_empty());
        // Without IRCM_AUTO_OVERRIDE_NICKNAME the player name is used (`IRC_InitialiseUser`).
        assert_eq!(IrcConfig::from_cvars(&reg).nick, "Sniper");
        reg.set("irc_mode", "2").unwrap();
        assert_eq!(IrcConfig::from_cvars(&reg).nick, "LegacyNick");
        // ETGold's older `irc_nick` still overrides the player name.
        reg.set("irc_mode", "0").unwrap();
        reg.set("irc_nick", "Old").unwrap();
        assert_eq!(IrcConfig::from_cvars(&reg).nick, "Old");
        reg.set("irc_mode", "7").unwrap();
        assert_eq!(irc_mode(&reg) & IRCM_AUTO_CONNECT, IRCM_AUTO_CONNECT);
        assert_eq!(irc_mode(&reg) & IRCM_MUTE_CHANNEL, IRCM_MUTE_CHANNEL);
        assert_eq!(IrcConfig::from_cvars(&reg).nick, "LegacyNick");
    }

    #[test]
    fn irc_mode_auto_connect_follows_game_connect() {
        let mut app = App::new();
        app.add_message::<LocalCommandEvent>()
            .init_resource::<IrcClient>()
            .insert_resource(CvarStore::default())
            .insert_resource(ConsoleState::default())
            .add_systems(Update, irc_command_system);
        {
            let reg = &mut app.world_mut().resource_mut::<CvarStore>().0;
            register_irc_cvars(reg);
            // Refused at once: nothing reaches the network.
            reg.set("irc_server", "127.0.0.1").unwrap();
            reg.set("irc_port", "1").unwrap();
        }
        let connect = LocalCommandEvent(CmdArgs::tokenize("connect 127.0.0.1:27960"));
        app.world_mut().write_message(connect.clone());
        app.update();
        assert!(
            !app.world().resource::<IrcClient>().is_connected(),
            "irc_mode 0"
        );

        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("irc_mode", "1")
            .unwrap();
        app.world_mut().write_message(connect);
        app.update();
        assert!(
            app.world().resource::<IrcClient>().is_connected(),
            "IRCM_AUTO_CONNECT starts a connection with the game connect"
        );
        app.world_mut().resource_mut::<IrcClient>().quit();
    }

    #[test]
    fn irc_mode_mute_keeps_channel_lines_out_of_the_console() {
        let mut app = App::new();
        app.init_resource::<IrcClient>()
            .insert_resource(CvarStore::default())
            .insert_resource(ConsoleState::default())
            .add_systems(Update, pump_irc_system);
        register_irc_cvars(&mut app.world_mut().resource_mut::<CvarStore>().0);
        app.world_mut()
            .resource_mut::<ConsoleState>()
            .scrollback
            .clear();

        let (cmd_tx, _cmd_rx) = mpsc::channel();
        let (ev_tx, ev_rx) = mpsc::sync_channel(EVENT_QUEUE_LEN);
        app.world_mut().resource_mut::<IrcClient>().connection = Some(Connection {
            commands: cmd_tx,
            events: Mutex::new(ev_rx),
        });
        let console_lines = |app: &App| app.world().resource::<ConsoleState>().scrollback.len();

        ev_tx.send(IrcEvent::Line("<a> loud".to_owned())).unwrap();
        app.update();
        assert_eq!(console_lines(&app), 1);

        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("irc_mode", "4")
            .unwrap();
        ev_tx.send(IrcEvent::Line("<a> quiet".to_owned())).unwrap();
        app.update();
        assert_eq!(console_lines(&app), 1, "IRCM_MUTE_CHANNEL");
        let pane = &app.world().resource::<IrcClient>().lines;
        assert_eq!(pane.back().map(String::as_str), Some("<a> quiet"));
    }

    #[test]
    fn nick_retries_change_the_nick_and_terminate() {
        let mut s = IrcSession::new(IrcConfig {
            server: DEFAULT_SERVER.to_owned(),
            port: DEFAULT_PORT,
            channel: normalize_channel("etlegacy"),
            nick: "abcdefghijklmnop".to_owned(),
            tls: false,
        });
        assert_eq!(s.nick.len(), MAX_NICK_LEN);
        let mut tried = vec![s.nick.clone()];
        for _ in 0..MAX_NICK_RETRIES {
            let (out, ev) = handle(&mut s, ":srv 433 * x :Nickname is already in use");
            assert!(ev.is_empty());
            assert_eq!(out, vec![format!("NICK {}\r\n", s.nick)]);
            assert!(s.nick.len() <= MAX_NICK_LEN);
            assert!(!tried.contains(&s.nick), "{} was already tried", s.nick);
            tried.push(s.nick.clone());
        }
        let (out, ev) = handle(&mut s, ":srv 433 * x :Nickname is already in use");
        assert_eq!(out, vec!["QUIT :ETGold\r\n"]);
        assert!(matches!(ev.as_slice(), [IrcEvent::Disconnected(_)]));

        // Erroneous nicknames fall back once, then are bounded too.
        let mut s = session();
        let (out, _) = handle(&mut s, ":srv 432 * Tester :Erroneous Nickname");
        assert_eq!(out, vec![format!("NICK {FALLBACK_NICK}\r\n")]);
        let mut ended = false;
        for _ in 0..=MAX_NICK_RETRIES {
            let (_, ev) = handle(&mut s, ":srv 432 * x :Erroneous Nickname");
            ended |= ev.iter().any(|e| matches!(e, IrcEvent::Disconnected(_)));
        }
        assert!(ended, "432 loop must end");
    }

    #[test]
    fn framer_discards_oversized_lines_whole() {
        let mut f = LineFramer::default();
        assert_eq!(f.push(b"PING :a\r\nPRIV"), vec![b"PING :a\r\n".to_vec()]);
        assert_eq!(
            f.push(b"MSG #c :x\r\n"),
            vec![b"PRIVMSG #c :x\r\n".to_vec()]
        );
        // Oversized line split across reads: its tail must not become a command.
        assert!(f.push(&vec![b'a'; MAX_LINE_BYTES]).is_empty());
        assert!(f.push(b"aaaa QUIT :tail").is_empty());
        assert_eq!(
            f.push(b" more\r\nPING :b\r\n"),
            vec![b"PING :b\r\n".to_vec()]
        );
        // Oversized line within one read.
        let mut big = vec![b'x'; MAX_LINE_BYTES + 1];
        big.extend_from_slice(b"\r\nPING :c\r\n");
        assert_eq!(f.push(&big), vec![b"PING :c\r\n".to_vec()]);
    }

    #[test]
    fn part_and_kick_clear_the_channel() {
        let mut s = session();
        handle(&mut s, ":srv 001 Tester :Welcome");
        handle(&mut s, ":Tester!u@h JOIN #etlegacy");
        assert!(s.joined);
        let (_, ev) = handle(&mut s, ":bob!b@h PART #etlegacy");
        assert!(s.joined, "someone else left");
        assert!(!ev.iter().any(|e| matches!(e, IrcEvent::Parted(_))));
        let (_, ev) = handle(&mut s, ":Tester!u@h PART #etlegacy :bye");
        assert!(!s.joined);
        assert!(ev.contains(&IrcEvent::Parted("#etlegacy".to_owned())));

        handle(&mut s, ":Tester!u@h JOIN #etlegacy");
        let (_, ev) = handle(&mut s, ":op!o@h KICK #etlegacy Tester :spam");
        assert!(!s.joined);
        assert!(ev.contains(&IrcEvent::Parted("#etlegacy".to_owned())));
    }

    #[test]
    fn ctcp_version_is_throttled_and_private_only() {
        let mut s = session();
        let version = IrcMessage::parse(":bob!b@h PRIVMSG Tester :\u{1}VERSION\u{1}").unwrap();
        let channel = IrcMessage::parse(":bob!b@h PRIVMSG #etlegacy :\u{1}VERSION\u{1}").unwrap();
        let t0 = Instant::now();
        assert!(
            s.handle_at(&channel, t0).0.is_empty(),
            "channel requests are ignored"
        );
        assert_eq!(s.handle_at(&version, t0).0.len(), 1);
        assert!(
            s.handle_at(&version, t0 + Duration::from_secs(1))
                .0
                .is_empty()
        );
        assert_eq!(
            s.handle_at(&version, t0 + CTCP_REPLY_INTERVAL).0.len(),
            1,
            "allowed again after the interval"
        );
    }

    #[test]
    fn event_queue_drops_lines_but_keeps_state_events() {
        let (tx, rx) = mpsc::sync_channel(2);
        let mut sink = EventSink::new(&tx);
        for i in 0..5 {
            sink.send(IrcEvent::Line(i.to_string()));
        }
        assert_eq!(sink.dropped, 3);
        assert_eq!(rx.try_recv().unwrap(), IrcEvent::Line("0".to_owned()));
        assert_eq!(rx.try_recv().unwrap(), IrcEvent::Line("1".to_owned()));
        sink.send(IrcEvent::Line("5".to_owned()));
        assert_eq!(
            rx.try_recv().unwrap(),
            IrcEvent::Line("^3(3 lines dropped: too much traffic)".to_owned())
        );
        assert_eq!(rx.try_recv().unwrap(), IrcEvent::Line("5".to_owned()));
        sink.send(IrcEvent::Parted("#c".to_owned()));
        assert_eq!(rx.try_recv().unwrap(), IrcEvent::Parted("#c".to_owned()));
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
