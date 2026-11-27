//! Classic Drop-Down Console (`~`), Lagometer / Netgraph, and `bevy_egui` Dev Tools (Issue #33),
//! with ET:Legacy console UX (#86, `src/client/cl_console.c` / `cl_keys.c`):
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
use bevy_egui::{EguiClipboard, EguiContexts, egui};
use etgold_cvar::{CmdArgs, CvarRegistry, strip_colors};

use crate::bridge::ClientGameSession;
use crate::cmd::{CommandRegistry, CompletionContext, complete_line};
use crate::input::{ConsoleCommandEvent, InputKey};
use crate::render::CrosshairShaderInfo;
use crate::ui::state::{CvarStore, DevToolsState, NetGraphHistory, UiOverlays, UiScreen};
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_close_x_button, et_ingame_frame, et_subwindow,
    et_tab_button, et_titlebar, monospace_quake_colored,
};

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
/// centerprint (#41 bridge), or anything else that should appear like `Com_Printf`.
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

fn is_sensitive_cvar(name: &str) -> bool {
    name.eq_ignore_ascii_case("rconPassword") || name.eq_ignore_ascii_case("password")
}

fn split_command_segments(input: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let mut in_quotes = false;
    let mut start = 0;
    for (idx, ch) in input.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ';' | '\r' | '\n' if !in_quotes => {
                segments.push(&input[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    segments.push(&input[start..]);
    segments
}

fn redact_single_command(segment: &str) -> Option<String> {
    let trimmed = segment.trim();
    let (prefix, body) = match trimmed.chars().next() {
        Some(c @ ('/' | '\\')) => (
            &trimmed[..c.len_utf8()],
            trimmed[c.len_utf8()..].trim_start(),
        ),
        _ => ("", trimmed),
    };
    let args = CmdArgs::tokenize(body);
    if args.is_empty() {
        return None;
    }
    let cmd = args.argv(0);
    if cmd.eq_ignore_ascii_case("auth")
        && args.argc() >= 3
        && args.argv(1).eq_ignore_ascii_case("login")
    {
        return Some(format!("{prefix}{cmd} {} <redacted>", args.argv(1)));
    }
    if is_sensitive_cvar(cmd) && args.argc() >= 2 {
        return Some(format!("{prefix}{cmd} <redacted>"));
    }
    let is_cvar_mutator = ["set", "seta", "setu", "sets", "setl", "toggle", "cycle"]
        .iter()
        .any(|k| cmd.eq_ignore_ascii_case(k));
    if is_cvar_mutator && args.argc() >= 3 && is_sensitive_cvar(args.argv(1)) {
        return Some(format!("{prefix}{cmd} {} <redacted>", args.argv(1)));
    }
    if cmd.eq_ignore_ascii_case("connect") && args.argc() >= 2 {
        let target = args.argv(1);
        if target
            .get(..5)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("et://"))
            && let Some((host, pass)) = target[5..].split_once('/')
            && !pass.is_empty()
        {
            return Some(format!("{prefix}{cmd} {}{host}/<redacted>", &target[..5]));
        }
    }
    None
}

/// Detects console commands carrying plaintext credentials (`auth login ...`,
/// `rconPassword <val>`, `password <val>`, `set/seta/setu/sets/setl rconPassword|password <val>`,
/// and `connect et://.../password`) and returns a redacted display form when sensitive.
#[must_use]
pub fn redact_sensitive_command(line: &str) -> Option<String> {
    let segments = split_command_segments(line);
    let mut any_sensitive = false;
    let mut out = Vec::with_capacity(segments.len());
    for seg in segments {
        if let Some(redacted) = redact_single_command(seg) {
            any_sensitive = true;
            out.push(redacted);
        } else {
            out.push(seg.trim().to_owned());
        }
    }
    any_sensitive.then(|| out.join("; "))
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

/// Optional UI/gameplay resources inspected by the console notify overlay to suppress or hand off
/// notify lines cleanly when modal menus or the combat HUD chat feed are active.
#[derive(bevy::ecs::system::SystemParam)]
pub struct ConsoleOverlayContext<'w> {
    ingame_menu: Option<Res<'w, crate::ui::ingame_menu::IngameMenuState>>,
    debriefing: Option<Res<'w, crate::ui::debriefing::DebriefingState>>,
    live_frame: Option<Res<'w, crate::bridge::net_loop::LiveFrame>>,
    hud: Option<Res<'w, crate::ui::HudViewModel>>,
    hud_layout: Option<Res<'w, crate::ui::hud_layout::HudLayout>>,
}

/// Renders the drop-down console (`~`), Lagometer / Netgraph, and BSP/Entity Dev Tools.
#[allow(clippy::too_many_arguments)]
pub fn render_console_and_devtools_system(
    mut contexts: EguiContexts,
    time: Res<Time>,
    keys: Res<ButtonInput<KeyCode>>,
    screen: Res<State<UiScreen>>,
    overlay_ctx: ConsoleOverlayContext<'_>,
    mut overlays: ResMut<UiOverlays>,
    mut console: ResMut<ConsoleState>,
    mut cvars: ResMut<CvarStore>,
    commands: Res<CommandRegistry>,
    session: Res<ClientGameSession>,
    netgraph: Res<NetGraphHistory>,
    (mut devtools, mut dev_matched): (ResMut<DevToolsState>, Local<Vec<usize>>),
    crosshair_shader: Option<Res<CrosshairShaderInfo>>,
    mut clipboard: Option<ResMut<EguiClipboard>>,
    mut cmd_writer: MessageWriter<ConsoleCommandEvent>,
) {
    // `Con_ToggleConsole_f`: Ctrl opens a short console, Alt a full one, and toggling an
    // open console with a modifier resizes it instead of closing it.
    if overlays.show_console != console.was_open {
        let ctrl = keys.any_pressed([KeyCode::ControlLeft, KeyCode::ControlRight]);
        let alt = keys.any_pressed([KeyCode::AltLeft, KeyCode::AltRight]);
        let current = console.was_open.then_some(console.size);
        match toggle_console(current, ctrl, alt) {
            Some(size) => {
                if current.is_none() && cvars.0.get_bool("con_autoclear").unwrap_or(true) {
                    console.input_line.clear();
                    console.reset_completion();
                }
                console.size = size;
                overlays.show_console = true;
                console.focus_input_next_frame = true;
            }
            None => overlays.show_console = false,
        }
        console.was_open = overlays.show_console;
    }

    // Expired notify lines are popped so the early-out below holds once they fade.
    let now = time.elapsed_secs_f64();
    let notify_time = cvars
        .0
        .get_f32("con_notifytime")
        .unwrap_or(DEFAULT_NOTIFY_TIME);
    if console
        .notify
        .front()
        .is_some_and(|n| now - n.time >= f64::from(notify_time))
    {
        console.prune_notify(now, notify_time);
    }

    let draw_notify = cvars.0.get_bool("con_drawnotify").unwrap_or(false);
    let console_active = overlays.show_console || console.open_fraction > 0.01;
    let shader_hud_active = devtools.show_shader_names && crosshair_shader.is_some();
    let offline_explorer =
        crate::ui::hud::is_offline_map_explorer(Some(&session), overlay_ctx.live_frame.as_deref())
            && !overlay_ctx
                .hud
                .as_deref()
                .is_some_and(|h| h.feedback.playing);
    let ui_menu_open = *screen.get() != UiScreen::InGame
        || overlays.show_limbo
        || overlays.show_scoreboard
        || overlays.show_settings
        || overlay_ctx.ingame_menu.as_deref().is_some_and(|m| m.open)
        || overlay_ctx.debriefing.as_deref().is_some_and(|d| d.show);
    let chat_hud_active = !offline_explorer
        && overlay_ctx
            .hud_layout
            .as_deref()
            .is_none_or(|l| l.draws("chat"));
    // During live gameplay the bottom-middle HUD chat feed (`HudChatLogContainer`) renders
    // console notify lines alongside chat; keep the egui fallback only when that feed is hidden
    // (offline Map Explorer, `cg_draw2D 0`, or a custom HUD with `chat` disabled).
    let draw_egui_notify = draw_notify
        && !overlays.show_console
        && console.open_fraction <= 0.01
        && !console.notify.is_empty()
        && !ui_menu_open
        && !chat_hud_active;
    if !console_active
        && !draw_egui_notify
        && !overlays.show_netgraph
        && !overlays.show_dev_tools
        && !shader_hud_active
    {
        if console.open_fraction > 0.0 {
            console.open_fraction = 0.0;
        }
        return;
    }

    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    let mut console_font_size = BASE_FONT_SIZE;
    let mut console_row_height = BASE_FONT_SIZE;
    if console_active {
        let scale = cvars.0.get_f32("con_scale").unwrap_or(1.0).clamp(0.5, 4.0);
        console_font_size = BASE_FONT_SIZE * scale;
        console_row_height =
            ctx.fonts_mut(|f| f.row_height(&egui::FontId::monospace(console_font_size)));
        let viewport_height = ctx.viewport_rect().height();

        // Slide toward the target height at `con_openspeed` screens per second.
        let target = if overlays.show_console {
            let default_height = cvars
                .0
                .get_f32("con_defaultHeight")
                .unwrap_or(DEFAULT_CONSOLE_HEIGHT);
            console
                .size
                .fraction(default_height, viewport_height, console_row_height)
        } else {
            0.0
        };
        let speed = cvars
            .0
            .get_f32("con_openspeed")
            .unwrap_or(DEFAULT_OPEN_SPEED)
            .max(0.1)
            * time.delta_secs();
        if console.open_fraction < target {
            console.open_fraction = (console.open_fraction + speed).min(target);
        } else if console.open_fraction > target {
            console.open_fraction = (console.open_fraction - speed).max(target);
        }
    }

    if overlays.show_console {
        // `Con_ToggleConsole_f` clears the notify lines.
        if !console.notify.is_empty() {
            console.clear_notify();
        }
    } else if draw_egui_notify {
        let bottom_offset = if offline_explorer { 44.0 } else { 14.0 };
        render_notify_lines(
            ctx,
            &console,
            &cvars.0,
            time.elapsed_secs_f64(),
            bottom_offset,
        );
    }

    if console.open_fraction > 0.01 {
        let view = ConsoleView {
            font_size: console_font_size,
            row_height: console_row_height,
            background: cvars
                .0
                .get_str("con_background")
                .and_then(parse_console_background)
                .unwrap_or(egui_colors::BG_CONSOLE),
            connected: session.is_connected(),
            chat: session.is_connected() && cvars.0.get_bool("con_autochat").unwrap_or(true),
        };
        let completion = CompletionContext {
            cvars: &cvars.0,
            vfs: session.vfs.as_deref(),
            commands: &commands,
        };
        render_dropdown_console(
            ctx,
            &mut console,
            &mut overlays,
            &view,
            &completion,
            clipboard.as_deref_mut(),
            &mut cmd_writer,
        );
    }

    if overlays.show_netgraph {
        render_netgraph_window(ctx, &netgraph, &mut overlays.show_netgraph);
    }

    if overlays.show_dev_tools {
        let gen_before = cvars.0.generation();
        render_dev_tools_window(
            ctx,
            &mut devtools,
            &mut cvars.bypass_change_detection().0,
            crosshair_shader.as_deref(),
            &mut overlays.show_dev_tools,
            &mut dev_matched,
        );
        if cvars.0.generation() != gen_before {
            cvars.set_changed();
        }
    }

    if shader_hud_active && let Some(shader_info) = crosshair_shader.as_deref() {
        render_shader_overlay_hud(ctx, shader_info);
    }
}

/// Fallback `Con_DrawNotify` overlay drawn bottom-middle while the console is closed and the
/// combat HUD's bottom-middle chat feed is hidden (e.g. offline Map Explorer or `cg_draw2D 0`).
fn render_notify_lines(
    ctx: &egui::Context,
    console: &ConsoleState,
    cvars: &CvarRegistry,
    now: f64,
    bottom_offset: f32,
) {
    let notify_time = cvars
        .get_f32("con_notifytime")
        .unwrap_or(DEFAULT_NOTIFY_TIME);
    let max_lines = cvars
        .get_i32("con_numNotifies")
        .map_or(DEFAULT_NUM_NOTIFIES, |n| usize::try_from(n).unwrap_or(0))
        .min(MAX_NOTIFY_LINES);
    let lines = console.notify_lines(now, notify_time, max_lines);
    if lines.is_empty() {
        return;
    }
    let width = (ctx.viewport_rect().width() * 0.56).clamp(320.0, 760.0);
    egui::Area::new(egui::Id::new("etgold_console_notify"))
        .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -bottom_offset))
        .default_width(width)
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(egui::Color32::from_black_alpha(145))
                .inner_margin(egui::Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.set_width(width);
                    for line in lines {
                        let mut job = crate::ui::theme::quake_colored_layout_job(
                            line,
                            egui::FontId::monospace(12.0),
                            egui_colors::TEXT_PARCHMENT,
                        );
                        job.wrap.max_width = width;
                        ui.add(egui::Label::new(job).wrap_mode(egui::TextWrapMode::Wrap));
                    }
                });
        });
}

/// Per-frame console look and mode from the `con_*` cvars and connection state.
struct ConsoleView {
    font_size: f32,
    row_height: f32,
    background: egui::Color32,
    connected: bool,
    chat: bool,
}

/// Console hotkeys (`Console_Key`) pressed this frame.
#[derive(Default)]
struct ConsoleKeys {
    tab: bool,
    shift_tab: bool,
    history_prev: bool,
    history_next: bool,
    clear: bool,
    page_up: bool,
    page_down: bool,
    top: bool,
    bottom: bool,
    paste: bool,
    wheel: f32,
    ctrl: bool,
}

fn read_console_keys(ui: &egui::Ui) -> ConsoleKeys {
    use egui::Key;
    ui.input(|i| {
        let m = i.modifiers;
        let tab = i.key_pressed(Key::Tab);
        let home_end = m.ctrl || m.shift;
        ConsoleKeys {
            tab: tab && !m.shift,
            shift_tab: tab && m.shift,
            history_prev: i.key_pressed(Key::ArrowUp) || (m.ctrl && i.key_pressed(Key::P)),
            history_next: i.key_pressed(Key::ArrowDown) || (m.ctrl && i.key_pressed(Key::N)),
            clear: m.ctrl && i.key_pressed(Key::L),
            page_up: i.key_pressed(Key::PageUp) && !m.shift,
            page_down: i.key_pressed(Key::PageDown) && !m.shift,
            top: (m.shift && i.key_pressed(Key::PageUp)) || (home_end && i.key_pressed(Key::Home)),
            bottom: (m.shift && i.key_pressed(Key::PageDown))
                || (home_end && i.key_pressed(Key::End)),
            paste: m.shift && i.key_pressed(Key::Insert),
            wheel: i
                .events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::MouseWheel { delta, .. } => Some(delta.y.signum()),
                    _ => None,
                })
                .sum(),
            ctrl: m.ctrl || m.command,
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn render_dropdown_console(
    ctx: &egui::Context,
    console: &mut ConsoleState,
    overlays: &mut UiOverlays,
    view: &ConsoleView,
    completion: &CompletionContext<'_>,
    clipboard: Option<&mut EguiClipboard>,
    cmd_writer: &mut MessageWriter<ConsoleCommandEvent>,
) {
    let viewport = ctx.viewport_rect();
    let height = (viewport.height() * console.open_fraction - 20.0).max(40.0);

    egui::Area::new(egui::Id::new("etgold_dropdown_console"))
        .fixed_pos(egui::pos2(0.0, 0.0))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            egui::Frame::default()
                .fill(view.background)
                .stroke(egui::Stroke::new(1.0, egui_colors::ET_CONSOLE_DIVIDER))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_min_size(egui::vec2(viewport.width() - 20.0, height));
                    ui.set_max_size(egui::vec2(viewport.width() - 20.0, height));

                    // Header bar
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new(format!(
                                "ETGOLD CONSOLE  v{}",
                                env!("CARGO_PKG_VERSION")
                            ))
                            .monospace()
                            .strong()
                            .color(egui_colors::ET_TEXT_HEADER),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if et_cancel_button(ui, "CLOSE (~)", egui::vec2(78.0, 20.0)).clicked() {
                                overlays.show_console = false;
                            }
                            if et_tab_button(
                                ui,
                                if overlays.show_dev_tools {
                                    "DEV TOOLS: ON"
                                } else {
                                    "DEV TOOLS"
                                },
                                overlays.show_dev_tools,
                                egui::vec2(104.0, 20.0),
                            )
                            .clicked()
                            {
                                overlays.show_dev_tools = !overlays.show_dev_tools;
                            }
                            if et_tab_button(
                                ui,
                                if overlays.show_netgraph {
                                    "NETGRAPH: ON"
                                } else {
                                    "NETGRAPH"
                                },
                                overlays.show_netgraph,
                                egui::vec2(98.0, 20.0),
                            )
                            .clicked()
                            {
                                overlays.show_netgraph = !overlays.show_netgraph;
                            }
                        });
                    });
                    ui.separator();

                    // Scrollback: the rows ending `scroll_offset` lines before the newest,
                    // drawn bottom-up and clipped at the top (`Con_DrawSolidConsole`).
                    let show_matches = console.completion_active();
                    let reserved = if show_matches {
                        72.0 + view.row_height
                    } else {
                        72.0
                    };
                    let scroll_height = (height - reserved).max(view.row_height);
                    let rows = (scroll_height / view.row_height).floor().max(1.0) as usize;
                    let (rect, response) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), scroll_height),
                        egui::Sense::hover(),
                    );
                    let mut lines = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(rect)
                            .layout(egui::Layout::bottom_up(egui::Align::Min)),
                    );
                    lines.set_clip_rect(rect.intersect(ui.clip_rect()));
                    // Keep console scrollback lines selectable for copy/paste even though
                    // menu labels disable selection globally in the ET theme.
                    lines.style_mut().interaction.selectable_labels = true;
                    let scrolled = console.scroll_offset > 0;
                    if scrolled {
                        // Quake's "^ ^ ^" marker for scrolled-back output.
                        monospace_quake_colored(&mut lines, "^3^   ^   ^   ^   ^", view.font_size);
                    }
                    let visible = rows.saturating_sub(usize::from(scrolled));
                    for line in console.visible_lines(visible).into_iter().rev() {
                        monospace_quake_colored(&mut lines, line, view.font_size);
                    }

                    let keys = read_console_keys(ui);
                    let page = rows.saturating_sub(2).max(1);
                    if response.hovered() && keys.wheel != 0.0 {
                        let step = if keys.ctrl { rows } else { (rows / 4).max(1) };
                        if keys.wheel > 0.0 {
                            console.scroll_up(step);
                        } else {
                            console.scroll_down(step);
                        }
                    }
                    if keys.page_up {
                        console.scroll_up(page);
                    }
                    if keys.page_down {
                        console.scroll_down(page);
                    }
                    if keys.top {
                        console.scroll_to_top();
                    }
                    if keys.bottom {
                        console.scroll_to_bottom();
                    }

                    // Tab-cycling candidates, the current one highlighted.
                    if show_matches {
                        ui.horizontal(|ui| {
                            for (i, cand) in console.completion_candidates.iter().enumerate() {
                                let selected = console.completion_index == Some(i);
                                let text =
                                    egui::RichText::new(cand).monospace().color(if selected {
                                        egui_colors::ET_TEXT_HOVER
                                    } else {
                                        egui_colors::TEXT_MUTED
                                    });
                                let text = if selected {
                                    text.background_color(egui_colors::ET_COLUMN_ACTIVE_HOVER)
                                } else {
                                    text
                                };
                                ui.label(text);
                            }
                        });
                    }

                    ui.separator();

                    // Prompt & input line
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("]")
                                .monospace()
                                .strong()
                                .color(egui_colors::ET_TEXT_HOVER),
                        );
                        let hint = if view.connected {
                            "Chat, or /command (Tab to complete)..."
                        } else {
                            "Enter command or cvar (Tab to complete)..."
                        };
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut console.input_line)
                                .font(egui::FontId::monospace(view.font_size))
                                .lock_focus(true)
                                .desired_width(ui.available_width() - 70.0)
                                .hint_text(hint),
                        );

                        if console.focus_input_next_frame {
                            resp.request_focus();
                            console.focus_input_next_frame = false;
                        }

                        if resp.has_focus() {
                            if keys.history_prev {
                                console.history_prev();
                            }
                            if keys.history_next {
                                console.history_next();
                            }
                            if keys.tab || keys.shift_tab {
                                console.complete_input(completion, keys.shift_tab, view.connected);
                                set_cursor_to_end(ui, resp.id, &console.input_line);
                            }
                            if keys.clear {
                                cmd_writer.write(ConsoleCommandEvent("clear".to_owned()));
                            }
                            let pasted = if keys.paste {
                                clipboard.and_then(EguiClipboard::get_text)
                            } else {
                                None
                            };
                            if let Some(text) = pasted {
                                console
                                    .input_line
                                    .push_str(text.lines().next().unwrap_or(""));
                                set_cursor_to_end(ui, resp.id, &console.input_line);
                            }
                        }

                        let submit_enter =
                            resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if submit_enter || et_button(ui, "RUN", egui::vec2(54.0, 20.0)).clicked() {
                            let line = std::mem::take(&mut console.input_line);
                            if let Some(text) = console.submit_line(&line, view.chat) {
                                cmd_writer.write(ConsoleCommandEvent(text));
                            }
                            console.focus_input_next_frame = true;
                        }
                    });
                });
        });
}

/// Moves the text cursor of the console input to the end after completion / paste.
fn set_cursor_to_end(ui: &egui::Ui, id: egui::Id, text: &str) {
    if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), id) {
        let end = egui::text::CCursor::new(text.chars().count());
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::one(end)));
        state.store(ui.ctx(), id);
    }
}

fn render_netgraph_window(ctx: &egui::Context, history: &NetGraphHistory, open: &mut bool) {
    let mut close = false;
    egui::Window::new("LAGOMETER / NETGRAPH")
        .id(egui::Id::new("etgold_netgraph"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .collapsible(false)
        .resizable(true)
        .default_size([360.0, 220.0])
        .show(ctx, |ui| {
            et_titlebar(ui, "LAGOMETER / NETGRAPH", |ui| {
                if et_close_x_button(ui).clicked() {
                    close = true;
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!("Avg Ping: {:.1} ms", history.avg_latency_ms()))
                        .monospace()
                        .color(egui_colors::ACCENT_GOLD),
                );
                ui.separator();
                ui.label(
                    egui::RichText::new(format!("Loss: {:.1}%", history.avg_packet_loss_pct()))
                        .monospace()
                        .color(if history.avg_packet_loss_pct() > 1.0 {
                            egui_colors::ACCENT_CRIMSON
                        } else {
                            egui_colors::ACCENT_COMPATIBLE
                        }),
                );
                ui.separator();
                ui.label(
                    egui::RichText::new(format!("Max Err: {:.2}u", history.max_prediction_error()))
                        .monospace()
                        .color(egui_colors::ACCENT_ALLIES),
                );
            });
            ui.add_space(4.0);

            let graph_size = egui::vec2(ui.available_width().max(260.0), 120.0);
            let (rect, _) = ui.allocate_exact_size(graph_size, egui::Sense::hover());
            let painter = ui.painter_at(rect);

            painter.rect_filled(rect, egui::CornerRadius::ZERO, egui_colors::BG_DARK);
            painter.rect_stroke(
                rect,
                egui::CornerRadius::ZERO,
                egui::Stroke::new(1.0, egui_colors::ET_BORDER),
                egui::StrokeKind::Inside,
            );

            // Reference horizontal lines (50ms / 100ms / 150ms)
            let max_ms = history.max_latency_ms().max(150.0);
            let ref_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(0x24, 0x2b, 0x22));
            for ms in [50.0_f32, 100.0, 150.0] {
                let y = rect.bottom() - (ms / max_ms).clamp(0.0, 1.0) * rect.height();
                painter.line_segment(
                    [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
                    ref_stroke,
                );
            }

            let cap = history.capacity().max(1) as f32;
            let mut latency_pts = Vec::with_capacity(history.len());
            let mut pred_pts = Vec::with_capacity(history.len());

            for (idx, sample) in history.iter().enumerate() {
                let x = rect.left() + (idx as f32 / cap) * rect.width();

                // Packet loss crimson vertical bars
                if sample.packet_loss_pct > 0.0 {
                    let loss_h = (sample.packet_loss_pct / 100.0).clamp(0.0, 1.0) * rect.height();
                    painter.line_segment(
                        [
                            egui::pos2(x, rect.bottom()),
                            egui::pos2(x, rect.bottom() - loss_h),
                        ],
                        egui::Stroke::new(2.0, egui_colors::ACCENT_CRIMSON),
                    );
                }

                let lat_y = rect.bottom()
                    - (sample.snapshot_latency_ms / max_ms).clamp(0.0, 1.0) * rect.height();
                latency_pts.push(egui::pos2(x, lat_y));

                let pred_y = rect.bottom()
                    - (sample.prediction_error_units / 16.0).clamp(0.0, 1.0) * rect.height();
                pred_pts.push(egui::pos2(x, pred_y));
            }

            if latency_pts.len() >= 2 {
                painter.add(egui::Shape::line(
                    latency_pts,
                    egui::Stroke::new(1.8, egui_colors::ACCENT_GOLD),
                ));
            }
            if pred_pts.len() >= 2 {
                painter.add(egui::Shape::line(
                    pred_pts,
                    egui::Stroke::new(1.4, egui_colors::ACCENT_ALLIES),
                ));
            }

            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new("■ Latency")
                        .size(11.0)
                        .color(egui_colors::ACCENT_GOLD),
                );
                ui.label(
                    egui::RichText::new("■ Packet Loss")
                        .size(11.0)
                        .color(egui_colors::ACCENT_CRIMSON),
                );
                ui.label(
                    egui::RichText::new("■ Prediction Err")
                        .size(11.0)
                        .color(egui_colors::ACCENT_ALLIES),
                );
            });
        });
    if close {
        *open = false;
    }
}

fn render_shader_overlay_hud(ctx: &egui::Context, info: &CrosshairShaderInfo) {
    let viewport = ctx.viewport_rect();
    egui::Area::new(egui::Id::new("etgold_shader_overlay_hud"))
        .fixed_pos(egui::pos2((viewport.width() * 0.5 - 210.0).max(8.0), 36.0))
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            et_ingame_frame().show(ui, |ui| {
                ui.set_min_width(400.0);
                let name = info.shader_name.as_deref().unwrap_or("(no BSP face hit)");
                ui.label(
                    egui::RichText::new(format!("SHADER: {name}"))
                        .monospace()
                        .strong()
                        .size(12.5)
                        .color(egui_colors::ACCENT_GOLD),
                );
                let lm_str = info
                    .lightmap_num
                    .map_or_else(|| "none".to_owned(), |n| n.to_string());
                ui.label(
                    egui::RichText::new(format!(
                        "Dist: {:.1}u  |  Face: {}  |  LM: {}  |  Cluster: {}  |  Surf: 0x{:x}  Cont: 0x{:x}",
                        info.distance,
                        info.face_type.unwrap_or("-"),
                        lm_str,
                        info.cluster,
                        info.surface_flags,
                        info.contents,
                    ))
                    .monospace()
                    .size(11.0)
                    .color(egui_colors::TEXT_MUTED),
                );
            });
        });
}

/// Allocation-free ASCII case-insensitive substring check.
fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(n.len())
        .any(|w| w.eq_ignore_ascii_case(n))
}

/// Allocation-free check whether the decimal representation of `n` contains `needle`.
fn i32_contains_digits(n: i32, needle: &str) -> bool {
    let mut buf = [0u8; 12];
    let mut cursor = std::io::Cursor::new(&mut buf[..]);
    let _ = std::io::Write::write_fmt(&mut cursor, format_args!("{n}"));
    let len = cursor.position() as usize;
    let Ok(s) = std::str::from_utf8(&buf[..len]) else {
        return false;
    };
    contains_ascii_ignore_case(s, needle)
}

fn render_dev_tools_window(
    ctx: &egui::Context,
    devtools: &mut DevToolsState,
    cvars: &mut CvarRegistry,
    crosshair_shader: Option<&CrosshairShaderInfo>,
    open: &mut bool,
    matched_indices: &mut Vec<usize>,
) {
    let mut close = false;
    egui::Window::new("DEV TOOLS — BSP / SHADER & ENTITY INSPECTOR")
        .id(egui::Id::new("etgold_dev_tools"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .collapsible(false)
        .resizable(true)
        .default_size([480.0, 460.0])
        .show(ctx, |ui| {
            et_titlebar(ui, "DEV TOOLS — BSP / SHADER & ENTITY INSPECTOR", |ui| {
                if et_close_x_button(ui).clicked() {
                    close = true;
                }
            });
            ui.add_space(6.0);
            et_subwindow(ui, "BSP & SHADER DEBUG SWITCHES", |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .checkbox(&mut devtools.wireframe, "r_wireframe")
                        .changed()
                    {
                        let _ = cvars.force_set(
                            "r_wireframe",
                            if devtools.wireframe { "1" } else { "0" },
                        );
                    }
                    if ui.checkbox(&mut devtools.show_tris, "r_showtris").changed() {
                        let _ = cvars.force_set(
                            "r_showtris",
                            if devtools.show_tris { "1" } else { "0" },
                        );
                    }
                    if ui
                        .checkbox(&mut devtools.show_bboxes, "r_showbboxes")
                        .changed()
                    {
                        let _ = cvars.force_set(
                            "r_showbboxes",
                            if devtools.show_bboxes { "1" } else { "0" },
                        );
                    }
                    if ui.checkbox(&mut devtools.lock_pvs, "r_lockpvs").changed() {
                        let _ =
                            cvars.force_set("r_lockpvs", if devtools.lock_pvs { "1" } else { "0" });
                    }
                    if ui
                        .checkbox(&mut devtools.lightmaps_only, "r_lightmap")
                        .changed()
                    {
                        let _ = cvars.force_set(
                            "r_lightmap",
                            if devtools.lightmaps_only { "1" } else { "0" },
                        );
                    }
                    ui.checkbox(&mut devtools.show_shader_names, "Shader Overlay");
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if et_button(ui, "RESET ALL", egui::vec2(86.0, 20.0)).clicked() {
                        devtools.wireframe = false;
                        devtools.show_tris = false;
                        devtools.show_bboxes = false;
                        devtools.lock_pvs = false;
                        devtools.lightmaps_only = false;
                        devtools.show_shader_names = false;
                        for name in [
                            "r_wireframe",
                            "r_showtris",
                            "r_showbboxes",
                            "r_lockpvs",
                            "r_lightmap",
                        ] {
                            let _ = cvars.force_set(name, "0");
                        }
                    }
                    if devtools.show_shader_names
                        && let Some(info) = crosshair_shader
                    {
                        let hit = info.shader_name.as_deref().unwrap_or("(none)");
                        ui.label(
                            egui::RichText::new(format!("Aim: {hit} ({:.0}u)", info.distance))
                                .monospace()
                                .size(11.5)
                                .color(egui_colors::ACCENT_GOLD),
                        );
                    }
                });
            });

            ui.add_space(6.0);
            et_subwindow(
                ui,
                &format!("ENTITY INSPECTOR ({})", devtools.inspected_entities.len()),
                |ui| {
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut devtools.entity_filter)
                                .desired_width(180.0)
                                .hint_text("filter id / type / model"),
                        );
                        if et_button(ui, "CLEAR", egui::vec2(58.0, 20.0)).clicked() {
                            devtools.entity_filter.clear();
                            devtools.selected_entity_num = None;
                        }
                    });
                    ui.add_space(4.0);

                    let filter = devtools.entity_filter.trim();
                    matched_indices.clear();
                    for (idx, ent) in devtools.inspected_entities.iter().enumerate() {
                        if filter.is_empty()
                            || i32_contains_digits(ent.entity_num, filter)
                            || contains_ascii_ignore_case(&ent.entity_type, filter)
                            || contains_ascii_ignore_case(&ent.model_info, filter)
                        {
                            matched_indices.push(idx);
                        }
                    }
                    let scroll = egui::ScrollArea::vertical().max_height(180.0);
                    if devtools.inspected_entities.is_empty() {
                        scroll.show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(
                                    "No live snapshot entities (join a match or replay a .dm_84 demo).",
                                )
                                .size(11.5)
                                .color(egui_colors::TEXT_MUTED),
                            );
                        });
                    } else {
                        let row_height = ui
                            .text_style_height(&egui::TextStyle::Button)
                            .max(ui.spacing().interact_size.y);
                        scroll.show_rows(
                            ui,
                            row_height,
                            matched_indices.len(),
                            |ui, row_range| {
                                for &idx in &matched_indices[row_range] {
                                    let ent = &devtools.inspected_entities[idx];
                                    let selected =
                                        devtools.selected_entity_num == Some(ent.entity_num);
                                    let label = format!(
                                        "#{:04}  {}  ({:.0}, {:.0}, {:.0})",
                                        ent.entity_num,
                                        ent.entity_type,
                                        ent.origin[0],
                                        ent.origin[1],
                                        ent.origin[2]
                                    );
                                    if ui.selectable_label(selected, label).clicked() {
                                        devtools.selected_entity_num = Some(ent.entity_num);
                                    }
                                }
                            },
                        );
                    }

                    if let Some(sel) = devtools.selected_entity_num
                        && let Some(ent) = devtools
                            .inspected_entities
                            .iter()
                            .find(|e| e.entity_num == sel)
                    {
                        ui.separator();
                        ui.label(
                            egui::RichText::new(format!(
                                "Entity #{} — {}",
                                ent.entity_num, ent.entity_type
                            ))
                            .strong()
                            .color(egui_colors::ACCENT_GOLD),
                        );
                        ui.label(
                            egui::RichText::new(format!(
                                "Origin: [{:.1}, {:.1}, {:.1}]   Angles: [{:.1}, {:.1}, {:.1}]",
                                ent.origin[0],
                                ent.origin[1],
                                ent.origin[2],
                                ent.angles[0],
                                ent.angles[1],
                                ent.angles[2]
                            ))
                            .monospace()
                            .size(12.0),
                        );
                        ui.label(
                            egui::RichText::new(format!(
                                "Model/Shader: {}  |  {}",
                                ent.model_info, ent.detail
                            ))
                            .size(12.0)
                            .color(egui_colors::TEXT_MUTED),
                        );
                    }
                },
            );
        });
    if close {
        *open = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn completion_fixture() -> (CvarRegistry, CommandRegistry) {
        use etgold_cvar::CvarFlags;
        let mut cvars = CvarRegistry::new();
        cvars
            .register_f32("cg_hudScale", 1.0, CvarFlags::ARCHIVE)
            .unwrap();
        cvars
            .register_i32("cg_fov", 90, CvarFlags::ARCHIVE)
            .unwrap();
        cvars
            .register_i32("cg_fovMax", 120, CvarFlags::ARCHIVE)
            .unwrap();
        (cvars, CommandRegistry::with_builtins())
    }

    fn tab(console: &mut ConsoleState, cvars: &CvarRegistry, commands: &CommandRegistry) {
        let ctx = CompletionContext {
            cvars,
            vfs: None,
            commands,
        };
        console.complete_input(&ctx, false, false);
    }

    #[test]
    fn console_completion_and_submission() {
        let mut console = ConsoleState::default();
        let (cvars, commands) = completion_fixture();

        // Tab-complete unique cvar prefix and unique command prefix.
        console.input_line = "cg_hudS".to_owned();
        tab(&mut console, &cvars, &commands);
        assert_eq!(console.input_line, "cg_hudScale ");
        console.input_line = "/unbinda".to_owned();
        tab(&mut console, &cvars, &commands);
        assert_eq!(console.input_line, "/unbindall ");

        // Argument completion through the command's hook.
        console.input_line = "seta cg_hudS".to_owned();
        tab(&mut console, &cvars, &commands);
        assert_eq!(console.input_line, "seta cg_hudScale ");

        // Submission strips the leading slash and records history.
        assert_eq!(
            console.submit_line("  /vstr my_alias; echo \"a;b\" ", false),
            Some("vstr my_alias; echo \"a;b\"".to_owned())
        );
        assert_eq!(console.submit_line("   ", false), None);
        console.history_prev();
        assert!(console.input_line.contains("vstr my_alias"));
    }

    #[test]
    fn tab_cycles_matches_and_lists_cvar_values() {
        let mut console = ConsoleState::default();
        let (cvars, commands) = completion_fixture();
        let ctx = CompletionContext {
            cvars: &cvars,
            vfs: None,
            commands: &commands,
        };

        console.input_line = "bind MOU".to_owned();
        console.complete_input(&ctx, false, false);
        assert_eq!(console.input_line, "bind MOUSE");
        // MOUSE1..MOUSE16, in numeric order.
        let count = console.completion_candidates.len();
        assert!(count >= 5);
        for n in 1..=count {
            console.complete_input(&ctx, false, false);
            assert_eq!(console.input_line, format!("bind MOUSE{n}"));
            assert_eq!(
                console.completion_index,
                Some(n - 1),
                "highlighted candidate"
            );
        }
        console.complete_input(&ctx, false, false);
        assert_eq!(console.input_line, "bind MOUSE1", "wraps around");
        console.complete_input(&ctx, true, false);
        assert_eq!(
            console.input_line,
            format!("bind MOUSE{count}"),
            "Shift+Tab goes back"
        );

        // Editing the line starts a fresh completion.
        console.input_line = "cg_fo".to_owned();
        assert!(!console.completion_active());
        console.complete_input(&ctx, false, false);
        assert_eq!(console.input_line, "cg_fov");
        let listed: Vec<&String> = console.scrollback.iter().rev().take(2).collect();
        assert_eq!(listed[1], "    ^7cg_fov     ^9\"90^9\"");
        assert_eq!(listed[0], "    ^7cg_fovMax  ^9\"120^9\"");
        console.complete_input(&ctx, false, false);
        assert_eq!(console.input_line, "cg_fov");
        console.complete_input(&ctx, false, false);
        assert_eq!(console.input_line, "cg_fovMax");

        // `cvar<space><Tab>` prints value and default.
        console.input_line = "cg_fov ".to_owned();
        console.complete_input(&ctx, false, false);
        assert_eq!(
            console.scrollback.back().map(String::as_str),
            Some("^7\"cg_fov\" is:\"90^7\" ^9default:\"90^9\"")
        );

        // In game, completed commands get a `\` so they are not sent as chat.
        console.input_line = "unbinda".to_owned();
        console.complete_input(&ctx, false, true);
        assert_eq!(console.input_line, "\\unbindall ");
    }

    #[test]
    fn history_survives_restart() {
        let dir = std::env::temp_dir().join(format!("etgold-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("profiles/p").join(crate::profile::HISTORY_FILE);

        let mut first = ConsoleState::default();
        first.set_history_file(Some(path.clone()));
        assert!(first.history.is_empty());
        for i in 0..40 {
            first.submit_line(&format!("echo {i}"), false);
        }
        first.submit_line("echo 39", false);
        first.submit_line("/map oasis  ", false);
        assert_eq!(first.history.len(), MAX_HISTORY_LINES);

        let mut second = ConsoleState::default();
        second.set_history_file(Some(path.clone()));
        assert_eq!(second.history, first.history);
        assert_eq!(second.history.first().map(String::as_str), Some("echo 9"));
        second.history_prev();
        assert_eq!(second.input_line, "/map oasis");

        assert_eq!(
            parse_history("a  \n\na\nb\r\nb\nc"),
            vec!["a".to_owned(), "b".to_owned(), "c".to_owned()]
        );
        assert_eq!(history_text(&["x ".to_owned(), "y".to_owned()]), "x\ny\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plain_text_is_chat_while_connected() {
        let mut console = ConsoleState::default();
        assert_eq!(
            console.submit_line("hello; \"world\"", true),
            Some("cmd say \"hello; 'world'\"".to_owned())
        );
        assert_eq!(console.submit_line("\\kill", true), Some("kill".to_owned()));
        assert_eq!(console.submit_line("kill", false), Some("kill".to_owned()));
    }

    #[test]
    fn scrollback_scrolling_keeps_view_while_output_arrives() {
        let mut console = ConsoleState::default();
        console.scrollback.clear();
        for i in 0..10 {
            console.push_line(format!("l{i}"));
        }
        assert_eq!(console.visible_lines(3), vec!["l7", "l8", "l9"]);
        console.scroll_up(4);
        assert_eq!(console.visible_lines(3), vec!["l3", "l4", "l5"]);
        console.push_line("l10");
        assert_eq!(
            console.visible_lines(3),
            vec!["l3", "l4", "l5"],
            "view stays put"
        );
        console.scroll_to_top();
        assert_eq!(console.visible_lines(3), vec!["l0"]);
        console.scroll_down(2);
        assert_eq!(console.visible_lines(3), vec!["l0", "l1", "l2"]);
        console.scroll_to_bottom();
        assert_eq!(console.visible_lines(2), vec!["l9", "l10"]);
        console.submit_line("echo x", false);
        assert_eq!(console.scroll_offset, 0);
    }

    #[test]
    fn toggle_sizes_background_and_console_keys() {
        use ConsoleSize::{Full, Normal, Short};
        assert_eq!(toggle_console(None, false, false), Some(Normal));
        assert_eq!(toggle_console(None, true, false), Some(Short));
        assert_eq!(toggle_console(None, false, true), Some(Full));
        assert_eq!(toggle_console(Some(Normal), false, false), None);
        assert_eq!(
            toggle_console(Some(Normal), true, false),
            Some(Short),
            "resize"
        );
        assert_eq!(toggle_console(Some(Short), true, false), None);
        assert_eq!(toggle_console(Some(Short), false, true), Some(Full));
        assert_eq!(toggle_console(Some(Full), false, true), None);

        assert_eq!(Full.fraction(0.5, 1000.0, 15.0), 1.0);
        assert_eq!(Normal.fraction(0.5, 1000.0, 15.0), 0.5);
        let short = Short.fraction(0.5, 1000.0, 15.0);
        assert!((short - 0.152).abs() < 1e-4);
        assert_eq!(
            Normal.fraction(0.05, 1000.0, 15.0),
            short,
            "clamped to the short size"
        );

        assert_eq!(
            parse_console_background("0.2 0.2 0.2 0.8"),
            Some(egui::Color32::from_rgba_unmultiplied(51, 51, 51, 204))
        );
        assert_eq!(parse_console_background(""), None);
        assert_eq!(parse_console_background("1 x 0"), None);

        assert_eq!(
            parse_console_keys(DEFAULT_CONSOLE_KEYS),
            vec![KeyCode::Backquote]
        );
        assert_eq!(
            parse_console_keys("F1 0x7e bogus"),
            vec![KeyCode::F1, KeyCode::Backquote]
        );
    }

    #[test]
    fn notify_lines_expire_after_notify_time() {
        let mut console = ConsoleState::default();
        assert!(
            console.notify_lines(0.0, 7.0, 4).is_empty(),
            "banner is not notify text"
        );
        console.now = 10.0;
        console.push_line("^2first");
        console.now = 12.0;
        console.print_text("second\nthird\n");
        console.print_text("[skipnotify]hidden");

        assert_eq!(
            console.notify_lines(12.5, 3.0, 4),
            vec!["^2first", "second", "third"]
        );
        // Only the last `con_numNotifies` lines are candidates.
        assert_eq!(console.notify_lines(12.5, 3.0, 2), vec!["second", "third"]);
        // `first` expires after con_notifytime seconds, the rest a bit later.
        assert_eq!(console.notify_lines(13.5, 3.0, 4), vec!["second", "third"]);
        assert!(console.notify_lines(15.0, 3.0, 4).is_empty());
        assert_eq!(
            console.scrollback.back().map(String::as_str),
            Some("hidden")
        );

        console.clear_notify();
        assert!(console.notify_lines(12.5, 3.0, 4).is_empty());
    }

    #[test]
    fn expired_notify_lines_are_popped() {
        let mut console = ConsoleState {
            now: 10.0,
            ..ConsoleState::default()
        };
        console.push_line("first");
        console.now = 12.0;
        console.push_line("second");
        assert!(!console.prune_notify(12.5, 3.0));
        assert_eq!(console.notify.len(), 2);
        let generation = console.generation();
        assert!(console.prune_notify(13.0, 3.0));
        assert_eq!(console.notify_lines(13.0, 3.0, 4), vec!["second"]);
        assert_eq!(console.notify.len(), 1);
        assert_ne!(console.generation(), generation);
        assert!(console.prune_notify(15.0, 3.0));
        assert!(
            console.notify.is_empty(),
            "idle queue empties (overlay early-out)"
        );
    }

    #[test]
    fn console_keys_parse_once_per_cvar_generation() {
        let mut reg = CvarRegistry::new();
        let _ = reg.register("cl_consoleKeys", "F12", etgold_cvar::CvarFlags::ARCHIVE);
        let mut cache = ConsoleKeysCache::default();
        assert_eq!(cache.get(Some(&reg)), [KeyCode::F12]);
        let parsed_ptr = cache.keys.as_ptr();
        assert_eq!(cache.get(Some(&reg)), [KeyCode::F12]);
        assert_eq!(cache.keys.as_ptr(), parsed_ptr, "not re-parsed");
        let _ = reg.set("cl_consoleKeys", "F11");
        assert_eq!(cache.get(Some(&reg)), [KeyCode::F11]);
        assert_eq!(
            cache.get(None),
            parse_console_keys(DEFAULT_CONSOLE_KEYS).as_slice()
        );
    }

    #[test]
    fn scrollback_cap_plain_text_and_log_sink() {
        let mut console = ConsoleState::default();
        console.scrollback.clear();
        let (tx, rx) = std::sync::mpsc::channel();
        console.log_sink = Some(tx);
        for i in 0..5 {
            console.push_line(format!("^{i}line {i}"));
        }
        console.set_max_lines(3);
        assert_eq!(console.scrollback.len(), 3);
        assert_eq!(console.plain_text(), "line 2\nline 3\nline 4\n");
        assert_eq!(rx.try_iter().count(), 5, "every line reaches the logfile");
        drop(rx);
        console.push_line("after close");
        assert!(console.log_sink.is_none());
    }

    #[test]
    fn sensitive_commands_are_redacted_and_omitted_from_history() {
        assert_eq!(
            redact_sensitive_command("auth login alice hunter2"),
            Some("auth login <redacted>".to_owned())
        );
        assert_eq!(
            redact_sensitive_command("/AUTH LOGIN bob secret"),
            Some("/AUTH LOGIN <redacted>".to_owned())
        );
        assert_eq!(redact_sensitive_command("auth login"), None);
        assert_eq!(
            redact_sensitive_command("rconPassword topsecret"),
            Some("rconPassword <redacted>".to_owned())
        );
        assert_eq!(
            redact_sensitive_command("\\PASSWORD mypass"),
            Some("\\PASSWORD <redacted>".to_owned())
        );
        assert_eq!(
            redact_sensitive_command("/seta rconPassword \"secret pw\""),
            Some("/seta rconPassword <redacted>".to_owned())
        );
        assert_eq!(
            redact_sensitive_command("setu password scrim"),
            Some("setu password <redacted>".to_owned())
        );
        assert_eq!(
            redact_sensitive_command("sets password scrim"),
            Some("sets password <redacted>".to_owned())
        );
        assert_eq!(
            redact_sensitive_command("connect et://1.2.3.4:27960/scrim"),
            Some("connect et://1.2.3.4:27960/<redacted>".to_owned())
        );
        assert_eq!(
            redact_sensitive_command("/connect \"ET://[::1]:27960/pw\""),
            Some("/connect ET://[::1]:27960/<redacted>".to_owned())
        );
        assert_eq!(redact_sensitive_command("connect et://1.2.3.4:27960"), None);
        assert_eq!(
            redact_sensitive_command("echo hi; rconPassword secret"),
            Some("echo hi; rconPassword <redacted>".to_owned())
        );
        assert_eq!(redact_sensitive_command("set name ETPlayer"), None);

        let dir = std::env::temp_dir().join(format!("etgold-redact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("etl-history");

        let mut console = ConsoleState::default();
        console.set_history_file(Some(path.clone()));
        assert_eq!(
            console.submit_line("echo safe", false),
            Some("echo safe".to_owned())
        );
        assert_eq!(
            console.submit_line("/rconPassword hunter2", false),
            Some("rconPassword hunter2".to_owned())
        );
        assert_eq!(
            console.submit_line("auth login alice s3cr3t", false),
            Some("auth login alice s3cr3t".to_owned())
        );
        assert_eq!(
            console.submit_line("connect et://10.0.0.1:27960/pw123", false),
            Some("connect et://10.0.0.1:27960/pw123".to_owned())
        );

        assert_eq!(console.history, vec!["echo safe".to_owned()]);
        let all_scrollback = console.plain_text();
        assert!(all_scrollback.contains("/rconPassword <redacted>"));
        assert!(all_scrollback.contains("auth login <redacted>"));
        assert!(all_scrollback.contains("connect et://10.0.0.1:27960/<redacted>"));
        assert!(!all_scrollback.contains("hunter2"));
        assert!(!all_scrollback.contains("s3cr3t"));
        assert!(!all_scrollback.contains("pw123"));

        let saved = std::fs::read_to_string(&path).unwrap();
        assert_eq!(saved, "echo safe\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tab_completion_masks_sensitive_cvar_values() {
        use etgold_cvar::CvarFlags;
        let mut cvars = CvarRegistry::new();
        cvars
            .register("rconPassword", "supersecret", CvarFlags::TEMP)
            .unwrap();
        cvars
            .register("password", "scrimpass", CvarFlags::USERINFO)
            .unwrap();
        cvars
            .register("name", "ETPlayer", CvarFlags::ARCHIVE)
            .unwrap();

        let lines = match_lines(
            &[
                "rconPassword".to_owned(),
                "password".to_owned(),
                "name".to_owned(),
            ],
            &cvars,
        );
        assert!(lines[0].contains("<redacted>"));
        assert!(!lines[0].contains("supersecret"));
        assert!(lines[1].contains("<redacted>"));
        assert!(!lines[1].contains("scrimpass"));
        assert!(lines[2].contains("ETPlayer"));
    }
}
