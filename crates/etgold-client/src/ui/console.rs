//! Classic Drop-Down Console (`~`), Lagometer / Netgraph, and `bevy_egui` Dev Tools,
//! with ET:Legacy console UX (`src/client/cl_console.c` / `cl_keys.c`):
//!
//! - persistent per-profile history (`etl-history`, [`ConsoleState::set_history_file`]);
//! - argument-aware Tab completion with cycling ([`crate::cmd::complete_line`]); Shift+Tab
//!   cycles backwards, matches are listed with their cvar values, `cvar<space><Tab>` prints
//!   the value and default;
//! - Ctrl+L clear, Ctrl+P/N history, PgUp/PgDn and (Ctrl+)mouse wheel scrollback,
//!   Shift+PgUp/PgDn and Ctrl/Shift+Home/End jump to top/bottom, Shift+Ins paste;
//! - Ctrl+toggle opens a short console, Alt+toggle a full-height one (`Con_ToggleConsole_f`);
//!   Shift+Esc and the keys in `cl_consoleKeys` also toggle it;
//! - plain text is sent as `say` while connected (`con_autochat`), commands need `/` or `\`;
//! - `con_openspeed`, `con_defaultHeight`, `con_scale`, `con_background`, `con_autoclear`.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::Sender;

use bevy::prelude::*;
use bevy_egui::egui;
use etgold_cvar::{CvarRegistry, strip_colors};

use crate::cmd::{CompletionContext, complete_line};
use crate::input::InputKey;

mod devtools;
mod redact;
mod render;

pub use redact::redact_sensitive_command;
use redact::is_sensitive_cvar;
pub use render::{ConsoleOverlayContext, render_console_and_devtools_system};

/// Default scrollback length in lines (`con_scrollback`).
pub const DEFAULT_SCROLLBACK_LINES: usize = 4096;

/// Default seconds a notify line stays visible (`con_notifytime`).
pub const DEFAULT_NOTIFY_TIME: f32 = 7.0;

/// Default number of notify lines shown while the console is closed (`con_numNotifies`).
pub const DEFAULT_NUM_NOTIFIES: usize = 4;

/// Most notify lines ever kept (`NUM_CON_TIMES`).
pub const MAX_NOTIFY_LINES: usize = 32;

/// Command history length (`COMMAND_HISTORY`).
pub const MAX_HISTORY_LINES: usize = 32;

/// Default console slide speed in screen heights per second (`con_openspeed`).
pub const DEFAULT_OPEN_SPEED: f32 = 5.0;

/// Default console height as a fraction of the screen (`con_defaultHeight`).
pub const DEFAULT_CONSOLE_HEIGHT: f32 = 0.5;

/// Default `cl_consoleKeys`.
pub const DEFAULT_CONSOLE_KEYS: &str = "~ ` 0x7e 0x60";

/// Console font size in points at `con_scale 1`.
const BASE_FONT_SIZE: f32 = 12.5;

/// Pixels used by the header, separators, input line and margins.
const CONSOLE_CHROME_PX: f32 = 92.0;

/// Most completion matches printed at once.
const MAX_PRINTED_MATCHES: usize = 256;

/// Text for the console scrollback from engine subsystems: server `print`, chat and
/// centerprint, or anything else that should appear like `Com_Printf`.
///
/// Multi-line text is split on `\n`. A leading `[skipnotify]` keeps the text out of the
/// notify overlay (as in ET's cgame), and `[cgnotify]` is stripped.
#[derive(Message, Debug, Clone, PartialEq, Eq)]
pub struct ConsolePrintEvent(pub String);

/// A console line with the time it was printed, for the notify overlay.
#[derive(Debug, Clone, PartialEq)]
pub struct NotifyLine {
    /// Line text with colour codes.
    pub text: String,
    /// [`ConsoleState::now`] when printed.
    pub time: f64,
}

/// Console height chosen when it was opened (`Con_ToggleConsole_f`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConsoleSize {
    /// A few lines (Ctrl + toggle).
    Short,
    /// `con_defaultHeight` of the screen.
    #[default]
    Normal,
    /// The whole screen (Alt + toggle).
    Full,
}

impl ConsoleSize {
    /// Height as a fraction of a `viewport_height` screen with text rows `row_height` high.
    #[must_use]
    pub fn fraction(self, default_height: f32, viewport_height: f32, row_height: f32) -> f32 {
        let short = ((4.0 * row_height + CONSOLE_CHROME_PX) / viewport_height.max(1.0)).min(1.0);
        match self {
            Self::Short => short,
            Self::Normal => default_height.clamp(short, 1.0),
            Self::Full => 1.0,
        }
    }
}

/// `Con_ToggleConsole_f`: the size after a toggle with Ctrl / Alt held, `None` to close.
/// An open console is resized instead of closed when the modifier asks for another size.
#[must_use]
pub fn toggle_console(open: Option<ConsoleSize>, ctrl: bool, alt: bool) -> Option<ConsoleSize> {
    match open {
        Some(current) if ctrl && current != ConsoleSize::Short => Some(ConsoleSize::Short),
        Some(current) if alt && current != ConsoleSize::Full => Some(ConsoleSize::Full),
        Some(_) => None,
        None if ctrl => Some(ConsoleSize::Short),
        None if alt => Some(ConsoleSize::Full),
        None => Some(ConsoleSize::Normal),
    }
}

/// Parses `con_background` (`"r g b a"`, normalized floats; alpha optional).
#[must_use]
pub fn parse_console_background(value: &str) -> Option<egui::Color32> {
    let parts: Vec<f32> = value
        .split_whitespace()
        .map(str::parse::<f32>)
        .collect::<Result<_, _>>()
        .ok()?;
    if !(3..=4).contains(&parts.len()) {
        return None;
    }
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let alpha = parts.get(3).copied().unwrap_or(1.0);
    Some(egui::Color32::from_rgba_unmultiplied(
        byte(parts[0]),
        byte(parts[1]),
        byte(parts[2]),
        byte(alpha),
    ))
}

/// Parses `cl_consoleKeys`: key names, single characters or `0x`-prefixed character codes.
#[must_use]
pub fn parse_console_keys(value: &str) -> Vec<KeyCode> {
    let mut out = Vec::new();
    for token in value.split_whitespace() {
        let name = match token.strip_prefix("0x").map(|h| u32::from_str_radix(h, 16)) {
            Some(Ok(code)) => char::from_u32(code).map(String::from),
            Some(Err(_)) => None,
            None => Some(token.to_owned()),
        };
        if let Some(InputKey::Key(code)) = name.as_deref().and_then(InputKey::from_quake_name)
            && !out.contains(&code)
        {
            out.push(code);
        }
    }
    out
}

/// `cl_consoleKeys` parsed once per cvar generation instead of on every key press.
#[derive(Debug, Default)]
pub struct ConsoleKeysCache {
    /// Registry generation the keys were parsed for (`Some(None)`: no registry).
    parsed_for: Option<Option<u64>>,
    keys: Vec<KeyCode>,
}

impl ConsoleKeysCache {
    /// The `cl_consoleKeys` keys ([`DEFAULT_CONSOLE_KEYS`] without a registry), re-parsed only
    /// when the cvar registry changed.
    pub fn get(&mut self, reg: Option<&CvarRegistry>) -> &[KeyCode] {
        let generation = reg.map(CvarRegistry::generation);
        if self.parsed_for != Some(generation) {
            let value = reg
                .and_then(|r| r.get_str("cl_consoleKeys"))
                .unwrap_or(DEFAULT_CONSOLE_KEYS);
            self.keys = parse_console_keys(value);
            self.parsed_for = Some(generation);
        }
        &self.keys
    }
}

/// History lines from an `etl-history` file: trailing spaces trimmed, blank lines and
/// repeated lines dropped, the newest [`MAX_HISTORY_LINES`] kept (`Con_LoadConsoleHistory`).
#[must_use]
pub fn parse_history(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() || lines.last().is_some_and(|l| l == line) {
            continue;
        }
        lines.push(line.to_owned());
    }
    let skip = lines.len().saturating_sub(MAX_HISTORY_LINES);
    lines.split_off(skip)
}

/// `Con_SaveConsoleHistory` file text: one line each, oldest first.
#[must_use]
pub fn history_text(lines: &[String]) -> String {
    let skip = lines.len().saturating_sub(MAX_HISTORY_LINES);
    let mut out = String::new();
    for line in &lines[skip..] {
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

/// State for the classic translucent drop-down Quake / W:ET console (`~`).
#[derive(Resource, Debug, Clone)]
pub struct ConsoleState {
    /// Scrollback ring buffer of console output lines (Quake `^0`–`^z` color codes supported).
    pub scrollback: VecDeque<String>,
    /// Recent lines with print times, drawn while the console is closed (`con.times`).
    pub notify: VecDeque<NotifyLine>,
    /// Current time in seconds, refreshed every frame; stamps [`Self::notify`] lines.
    pub now: f64,
    /// `logfile` sink: every printed line is sent here when set (`etconsole.log`).
    pub log_sink: Option<Sender<String>>,
    /// Maximum lines retained in [`Self::scrollback`].
    pub max_lines: usize,
    /// Current editable command input buffer.
    pub input_line: String,
    /// Submitted command history (oldest first).
    pub history: Vec<String>,
    /// Active cursor inside [`Self::history`] while pressing Up / Down.
    pub history_index: Option<usize>,
    /// `etl-history` file the history is loaded from and saved to (per profile).
    pub history_path: Option<PathBuf>,
    /// Current height as a fraction of the screen (`con.displayFrac`, `0.0` = closed).
    pub open_fraction: f32,
    /// Height chosen when the console was opened.
    pub size: ConsoleSize,
    /// Request keyboard focus on the command input box on the next frame.
    pub focus_input_next_frame: bool,
    /// Candidates of the last ambiguous Tab completion, cycled by further Tab presses.
    pub completion_candidates: Vec<String>,
    /// Candidate currently cycled into the input line (highlighted).
    pub completion_index: Option<usize>,
    /// Lines scrolled back from the newest output (`0` = following new output).
    pub scroll_offset: usize,
    completion_head: String,
    completion_applied: Option<String>,
    was_open: bool,
    generation: u64,
}

impl Default for ConsoleState {
    fn default() -> Self {
        let mut scrollback = VecDeque::with_capacity(512);
        // The banner is not routed through `push_line`, so it never shows as notify text.
        scrollback.push_back(
            "^3ETGold Console ^7— Wolfenstein: Enemy Territory (Protocol 84)".to_owned(),
        );
        scrollback.push_back(
            "^9Type ^7help^9 for commands, ^7cvarlist^9 for cvars, or press ^7Tab^9 to auto-complete."
                .to_owned(),
        );
        Self {
            scrollback,
            notify: VecDeque::new(),
            now: 0.0,
            log_sink: None,
            max_lines: DEFAULT_SCROLLBACK_LINES,
            input_line: String::new(),
            history: Vec::new(),
            history_index: None,
            history_path: None,
            open_fraction: 0.0,
            size: ConsoleSize::Normal,
            focus_input_next_frame: false,
            completion_candidates: Vec::new(),
            completion_index: None,
            scroll_offset: 0,
            completion_head: String::new(),
            completion_applied: None,
            was_open: false,
            generation: 0,
        }
    }
}

impl ConsoleState {
    /// Monotonic counter incremented when console output or notify lines change.
    #[must_use]
    pub(crate) const fn generation(&self) -> u64 {
        self.generation
    }

    /// Appends a colored line to the scrollback, the notify overlay and the `logfile`.
    pub fn push_line(&mut self, line: impl Into<String>) {
        let line = line.into();
        self.push_notify(line.clone());
        self.push_line_skip_notify(line);
    }

    /// Appends a line to the scrollback and `logfile` only (`[skipnotify]`).
    pub fn push_line_skip_notify(&mut self, line: impl Into<String>) {
        let line = line.into();
        if let Some(sink) = &self.log_sink
            && sink.send(line.clone()).is_err()
        {
            self.log_sink = None;
        }
        while self.scrollback.len() >= self.max_lines.max(1) {
            self.scrollback.pop_front();
        }
        self.scrollback.push_back(line);
        self.generation = self.generation.wrapping_add(1);
        if self.scroll_offset > 0 {
            // Keep the lines being read in place while new output arrives.
            self.scroll_up(1);
        }
    }

    /// Prints possibly multi-line text (`CL_ConsolePrint`), honouring `[skipnotify]`.
    pub fn print_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let mut text = text.strip_prefix("[cgnotify]").unwrap_or(text);
        let skip_notify = match text.strip_prefix("[skipnotify]") {
            Some(rest) => {
                text = rest;
                true
            }
            None => false,
        };
        let text = text.strip_suffix('\n').unwrap_or(text);
        for line in text.split('\n') {
            let line = line.trim_end_matches('\r');
            if skip_notify {
                self.push_line_skip_notify(line);
            } else {
                self.push_line(line);
            }
        }
    }

    /// Changes the scrollback length, dropping the oldest lines when shrinking.
    pub fn set_max_lines(&mut self, max_lines: usize) {
        self.max_lines = max_lines.max(1);
        while self.scrollback.len() > self.max_lines {
            self.scrollback.pop_front();
        }
        self.scroll_up(0);
    }

    fn push_notify(&mut self, text: String) {
        if self.notify.len() >= MAX_NOTIFY_LINES {
            self.notify.pop_front();
        }
        self.notify.push_back(NotifyLine {
            text,
            time: self.now,
        });
    }

    /// Drops notify lines at least `notify_time` seconds old at `now` (oldest first), so an
    /// idle notify queue empties and the console overlay can early-out. Returns whether any
    /// line was dropped; [`Self::notify_lines`] output is unchanged.
    pub fn prune_notify(&mut self, now: f64, notify_time: f32) -> bool {
        let expired = |n: &NotifyLine| now - n.time >= f64::from(notify_time);
        if !self.notify.front().is_some_and(expired) {
            return false;
        }
        while self.notify.front().is_some_and(expired) {
            self.notify.pop_front();
        }
        self.generation = self.generation.wrapping_add(1);
        true
    }

    /// `Con_ClearNotify`.
    pub fn clear_notify(&mut self) {
        self.notify.clear();
    }

    /// `Con_DrawNotify`: of the last `max_lines` printed lines, those younger than
    /// `notify_time` seconds at `now`, oldest first.
    #[must_use]
    pub fn notify_lines(&self, now: f64, notify_time: f32, max_lines: usize) -> Vec<&str> {
        let skip = self.notify.len().saturating_sub(max_lines);
        self.notify
            .iter()
            .skip(skip)
            .filter(|n| now - n.time < f64::from(notify_time))
            .map(|n| n.text.as_str())
            .collect()
    }

    /// The scrollback as plain text with colour codes stripped (`condump`).
    #[must_use]
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for line in &self.scrollback {
            out.push_str(strip_colors(line).trim_end());
            out.push('\n');
        }
        out
    }

    /// `Con_ScrollUp`: moves the view `lines` back, stopping at the oldest line.
    pub fn scroll_up(&mut self, lines: usize) {
        let max = self.scrollback.len().saturating_sub(1);
        self.scroll_offset = self.scroll_offset.saturating_add(lines).min(max);
    }

    /// `Con_ScrollDown`.
    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll_offset = self.scroll_offset.saturating_sub(lines);
    }

    /// `Con_ScrollTop`.
    pub fn scroll_to_top(&mut self) {
        self.scroll_up(usize::MAX);
    }

    /// `Con_ScrollBottom`: follow new output again.
    pub fn scroll_to_bottom(&mut self) {
        self.scroll_offset = 0;
    }

    /// The scrollback lines ending `scroll_offset` lines before the newest, at most `rows`.
    #[must_use]
    pub fn visible_lines(&self, rows: usize) -> Vec<&str> {
        let end = self.scrollback.len().saturating_sub(self.scroll_offset);
        let start = end.saturating_sub(rows);
        self.scrollback
            .range(start..end)
            .map(String::as_str)
            .collect()
    }

    /// Uses `path` as the `etl-history` file and loads it (`Con_LoadConsoleHistory`).
    pub fn set_history_file(&mut self, path: Option<PathBuf>) {
        self.history_path = path;
        self.history_index = None;
        if let Some(path) = &self.history_path {
            self.history = std::fs::read_to_string(path)
                .map(|text| parse_history(&text))
                .unwrap_or_default();
        }
    }

    /// Writes the history to [`Self::history_path`] (`Con_SaveConsoleHistory`).
    pub fn save_history(&self) {
        let Some(path) = &self.history_path else {
            return;
        };
        let result = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| write_history_file(path, &history_text(&self.history)));
        if let Err(err) = result {
            warn!(path = %path.display(), "Couldn't write console history: {err}");
        }
    }

    /// Recalls the previous entry in command history (`ArrowUp`).
    pub fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let next_idx = match self.history_index {
            None => self.history.len() - 1,
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.history_index = Some(next_idx);
        self.input_line = self.history[next_idx].clone();
    }

    /// Recalls the next entry in command history (`ArrowDown`).
    pub fn history_next(&mut self) {
        let Some(idx) = self.history_index else {
            return;
        };
        if idx + 1 >= self.history.len() {
            self.history_index = None;
            self.input_line.clear();
        } else {
            let next_idx = idx + 1;
            self.history_index = Some(next_idx);
            self.input_line = self.history[next_idx].clone();
        }
    }

    /// Whether [`Self::completion_candidates`] belong to the current input (still cycling).
    #[must_use]
    pub fn completion_active(&self) -> bool {
        !self.completion_candidates.is_empty()
            && self.completion_applied.as_deref() == Some(self.input_line.as_str())
    }

    fn reset_completion(&mut self) {
        self.completion_candidates.clear();
        self.completion_index = None;
        self.completion_head.clear();
        self.completion_applied = None;
    }

    /// Tab completion (`Field_AutoComplete`). A unique match is completed with a trailing
    /// space; several matches complete their common prefix and are listed (cvars with their
    /// values). Pressing Tab again on the unchanged line cycles through the matches
    /// (`backwards` for Shift+Tab). While `connected`, a completed command gets a leading `\`
    /// so it is not sent as chat.
    pub fn complete_input(
        &mut self,
        ctx: &CompletionContext<'_>,
        backwards: bool,
        connected: bool,
    ) {
        if self.completion_active() {
            let n = self.completion_candidates.len();
            let next = match (self.completion_index, backwards) {
                (None, false) => 0,
                (None, true) => n - 1,
                (Some(i), false) => (i + 1) % n,
                (Some(i), true) => (i + n - 1) % n,
            };
            self.completion_index = Some(next);
            let candidate = &self.completion_candidates[next];
            self.input_line = format!("{}{candidate}", self.completion_head);
            self.completion_applied = Some(self.input_line.clone());
            return;
        }
        self.reset_completion();

        let slash = match self.input_line.trim_start().chars().next() {
            Some(c @ ('/' | '\\')) => Some(c),
            _ => connected.then_some('\\'),
        };
        let result = complete_line(&self.input_line, ctx);
        if let Some(info) = result.info {
            self.push_line_skip_notify(info);
            return;
        }
        let head = format!(
            "{}{}",
            slash.map(String::from).unwrap_or_default(),
            result.head
        );
        match result.matches.len() {
            0 => {}
            1 => self.input_line = format!("{head}{} ", result.matches[0]),
            _ => {
                let common = longest_common_prefix(&result.matches);
                if common.len() >= result.partial.len() {
                    self.input_line = format!("{head}{common}");
                }
                self.push_line_skip_notify(format!("^3]^7{}", self.input_line));
                for line in match_lines(&result.matches, ctx.cvars) {
                    self.push_line_skip_notify(line);
                }
                self.completion_head = head;
                self.completion_candidates = result.matches;
                self.completion_applied = Some(self.input_line.clone());
            }
        }
    }

    /// Records a submitted console line (scrollback echo + history) and returns the text to
    /// append to the command buffer, with the optional leading `/` or `\` stripped.
    ///
    /// With `chat` (connected and `con_autochat 1`), a line without a leading `/` or `\` is
    /// sent as `say` like ET:Legacy's `SLASH_COMMAND` console.
    ///
    /// Commands carrying plaintext credentials (`auth login`, `rconPassword`, `password`,
    /// `connect et://.../password`) are echoed in redacted form and omitted from command history.
    pub fn submit_line(&mut self, raw_line: &str, chat: bool) -> Option<String> {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            return None;
        }

        let is_chat = chat && !trimmed.starts_with(['/', '\\']);
        let redacted = if is_chat {
            None
        } else {
            redact_sensitive_command(trimmed)
        };

        match &redacted {
            Some(safe) => self.push_line(format!("^3] ^7{safe}")),
            None => {
                self.push_line(format!("^3] ^7{trimmed}"));
                if self.history.last().map(String::as_str) != Some(trimmed) {
                    self.history.push(trimmed.to_owned());
                    let excess = self.history.len().saturating_sub(MAX_HISTORY_LINES);
                    self.history.drain(..excess);
                }
                self.save_history();
            }
        }
        self.history_index = None;
        self.reset_completion();
        self.scroll_to_bottom();

        if is_chat {
            return Some(format!("cmd say \"{}\"", trimmed.replace('"', "'")));
        }
        let normalized = trimmed.strip_prefix(['/', '\\']).unwrap_or(trimmed).trim();
        (!normalized.is_empty()).then(|| normalized.to_owned())
    }
}

fn write_history_file(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(text.as_bytes())?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, text)
    }
}

/// Completion match lines: names padded to one column, cvars followed by their value.
fn match_lines(matches: &[String], cvars: &CvarRegistry) -> Vec<String> {
    let width = matches.iter().map(String::len).max().unwrap_or(0);
    let mut lines: Vec<String> = matches
        .iter()
        .take(MAX_PRINTED_MATCHES)
        .map(|m| match cvars.get(m) {
            Some(cvar) => {
                let value = if is_sensitive_cvar(cvar.name()) && !cvar.value().is_empty() {
                    "<redacted>"
                } else {
                    cvar.value()
                };
                format!("    ^7{m:<width$}  ^9\"{value}^9\"")
            }
            None => format!("    ^7{m}"),
        })
        .collect();
    if matches.len() > MAX_PRINTED_MATCHES {
        lines.push(format!(
            "    ^9... {} more",
            matches.len() - MAX_PRINTED_MATCHES
        ));
    }
    lines
}

fn longest_common_prefix(items: &[String]) -> String {
    let Some(first) = items.first() else {
        return String::new();
    };
    let mut prefix_len = first.len();
    for item in &items[1..] {
        let matched = first
            .chars()
            .zip(item.chars())
            .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
            .map(|(a, _)| a.len_utf8())
            .sum::<usize>();
        prefix_len = prefix_len.min(matched);
    }
    first[..prefix_len].to_owned()
}

#[cfg(test)]
mod tests;
