//! Classic Drop-Down Console (`~`), Lagometer / Netgraph, and `bevy_egui` Dev Tools (Issue #33).

use std::collections::VecDeque;
use std::sync::mpsc::Sender;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cvar::{CmdArgs, CvarRegistry, strip_colors};

use crate::cmd::CommandRegistry;
use crate::input::ConsoleCommandEvent;
use crate::ui::state::{CvarStore, DevToolsState, NetGraphHistory, UiOverlays};
use crate::ui::theme::{egui_colors, monospace_quake_colored};

/// Default scrollback length in lines (`con_scrollback`).
pub const DEFAULT_SCROLLBACK_LINES: usize = 4096;

/// Default seconds a notify line stays visible (`con_notifytime`).
pub const DEFAULT_NOTIFY_TIME: f32 = 7.0;

/// Default number of notify lines shown while the console is closed (`con_numNotifies`).
pub const DEFAULT_NUM_NOTIFIES: usize = 4;

/// Most notify lines ever kept (`NUM_CON_TIMES`).
pub const MAX_NOTIFY_LINES: usize = 32;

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
    /// Smooth drop-down open fraction (`0.0` closed .. `1.0` fully deployed).
    pub open_fraction: f32,
    /// Request keyboard focus on the command input box on the next frame.
    pub focus_input_next_frame: bool,
    /// Most recent Tab-completion candidate list.
    pub completion_candidates: Vec<String>,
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
            open_fraction: 0.0,
            focus_input_next_frame: false,
            completion_candidates: Vec::new(),
        }
    }
}

impl ConsoleState {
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

    /// Performs interactive Tab completion: the first token completes against
    /// [`CommandRegistry`] commands and cvars, later tokens use the command's completion hook.
    pub fn complete_input(&mut self, cvars: &CvarRegistry, commands: &CommandRegistry) {
        let raw = self.input_line.trim_start();
        let line = raw.strip_prefix(['/', '\\']).unwrap_or(raw).to_owned();

        let (head, prefix, mut matches) = if line.contains(char::is_whitespace) {
            // Argument completion for the last token of `<command> ... <partial>`.
            let args = CmdArgs::tokenize(&line);
            let partial = if line.ends_with(char::is_whitespace) {
                ""
            } else {
                args.tokens().last().map(String::as_str).unwrap_or("")
            };
            if !line.ends_with(partial) {
                // Trailing comment or unbalanced quote: nothing sensible to complete.
                self.completion_candidates.clear();
                return;
            }
            let head = line[..line.len() - partial.len()].to_owned();
            let matches = commands.complete_argument(args.argv(0), partial, cvars);
            (head, partial.to_owned(), matches)
        } else {
            let mut matches: Vec<String> = commands
                .complete_prefix(&line)
                .into_iter()
                .map(str::to_owned)
                .collect();
            for name in cvars.complete_prefix(&line) {
                if !matches.iter().any(|m| m.eq_ignore_ascii_case(name)) {
                    matches.push(name.to_owned());
                }
            }
            (String::new(), line, matches)
        };
        matches.sort_by_key(|m| m.to_ascii_lowercase());

        match matches.len() {
            0 => {
                self.completion_candidates.clear();
            }
            1 => {
                self.input_line = format!("{head}{} ", matches[0]);
                self.completion_candidates.clear();
            }
            _ => {
                let common = longest_common_prefix(&matches);
                if common.len() > prefix.len() {
                    self.input_line = format!("{head}{common}");
                }
                self.completion_candidates = matches.clone();
                let preview = matches
                    .iter()
                    .take(12)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("  ");
                let suffix = if matches.len() > 12 {
                    format!("  ^9(+{} more)", matches.len() - 12)
                } else {
                    String::new()
                };
                self.push_line(format!("^3Matches: ^7{preview}{suffix}"));
            }
        }
    }

    /// Records a submitted console line (scrollback echo + history) and returns the text to
    /// append to the command buffer, with the optional leading `/` or `\` stripped.
    pub fn submit_line(&mut self, raw_line: &str) -> Option<String> {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            return None;
        }

        self.push_line(format!("^3] ^7{trimmed}"));
        if self.history.last().map(String::as_str) != Some(trimmed) {
            self.history.push(trimmed.to_owned());
        }
        self.history_index = None;
        self.completion_candidates.clear();

        let normalized = trimmed.strip_prefix(['/', '\\']).unwrap_or(trimmed).trim();
        (!normalized.is_empty()).then(|| normalized.to_owned())
    }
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

/// Renders the drop-down console (`~`), Lagometer / Netgraph, and BSP/Entity Dev Tools.
#[allow(clippy::too_many_arguments)]
pub fn render_console_and_devtools_system(
    mut contexts: EguiContexts,
    time: Res<Time>,
    mut overlays: ResMut<UiOverlays>,
    mut console: ResMut<ConsoleState>,
    mut cvars: ResMut<CvarStore>,
    commands: Res<CommandRegistry>,
    netgraph: Res<NetGraphHistory>,
    mut devtools: ResMut<DevToolsState>,
    mut cmd_writer: MessageWriter<ConsoleCommandEvent>,
) {
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };

    // Animate smooth drop-down slide.
    let target = if overlays.show_console { 1.0 } else { 0.0 };
    let speed = 8.0 * time.delta_secs();
    if console.open_fraction < target {
        console.open_fraction = (console.open_fraction + speed).min(target);
    } else if console.open_fraction > target {
        console.open_fraction = (console.open_fraction - speed).max(target);
    }

    if overlays.show_console {
        // `Con_ToggleConsole_f` clears the notify lines.
        if !console.notify.is_empty() {
            console.clear_notify();
        }
    } else if console.open_fraction <= 0.01 {
        render_notify_lines(ctx, &console, &cvars.0, time.elapsed_secs_f64());
    }

    if console.open_fraction > 0.01 {
        render_dropdown_console(
            ctx,
            &mut console,
            &mut overlays,
            &cvars.0,
            &commands,
            &mut cmd_writer,
        );
    }

    if overlays.show_netgraph {
        render_netgraph_window(ctx, &netgraph, &mut overlays.show_netgraph);
    }

    if overlays.show_dev_tools {
        render_dev_tools_window(
            ctx,
            &mut devtools,
            &mut cvars.0,
            &mut overlays.show_dev_tools,
        );
    }
}

/// `Con_DrawNotify`: the last `con_numNotifies` lines younger than `con_notifytime` seconds,
/// drawn top-left while the console is closed.
fn render_notify_lines(
    ctx: &egui::Context,
    console: &ConsoleState,
    cvars: &CvarRegistry,
    now: f64,
) {
    let notify_time = cvars.get_f32("con_notifytime").unwrap_or(DEFAULT_NOTIFY_TIME);
    let max_lines = cvars
        .get_i32("con_numNotifies")
        .map_or(DEFAULT_NUM_NOTIFIES, |n| usize::try_from(n).unwrap_or(0))
        .min(MAX_NOTIFY_LINES);
    let lines = console.notify_lines(now, notify_time, max_lines);
    if lines.is_empty() {
        return;
    }
    egui::Area::new(egui::Id::new("etgold_console_notify"))
        .fixed_pos(egui::pos2(8.0, 4.0))
        .order(egui::Order::Foreground)
        .interactable(false)
        .show(ctx, |ui| {
            for line in lines {
                monospace_quake_colored(ui, line, 12.5);
            }
        });
}

fn render_dropdown_console(
    ctx: &egui::Context,
    console: &mut ConsoleState,
    overlays: &mut UiOverlays,
    cvars: &CvarRegistry,
    commands: &CommandRegistry,
    cmd_writer: &mut MessageWriter<ConsoleCommandEvent>,
) {
    let viewport = ctx.viewport_rect();
    let full_height = (viewport.height() * 0.44).clamp(240.0, 480.0);
    let height = full_height * console.open_fraction;

    egui::Area::new(egui::Id::new("etgold_dropdown_console"))
        .fixed_pos(egui::pos2(0.0, 0.0))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            egui::Frame::default()
                .fill(egui_colors::BG_CONSOLE)
                .stroke(egui::Stroke::new(1.5, egui_colors::BORDER_GUNMETAL))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_min_size(egui::vec2(viewport.width() - 20.0, height));
                    ui.set_max_size(egui::vec2(viewport.width() - 20.0, height));

                    // Header bar
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("ETGOLD CONSOLE")
                                .monospace()
                                .strong()
                                .color(egui_colors::ACCENT_GOLD),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Close (~)").clicked() {
                                overlays.show_console = false;
                            }
                            if ui
                                .small_button(if overlays.show_dev_tools {
                                    "Dev Tools: ON"
                                } else {
                                    "Dev Tools"
                                })
                                .clicked()
                            {
                                overlays.show_dev_tools = !overlays.show_dev_tools;
                            }
                            if ui
                                .small_button(if overlays.show_netgraph {
                                    "Netgraph: ON"
                                } else {
                                    "Netgraph"
                                })
                                .clicked()
                            {
                                overlays.show_netgraph = !overlays.show_netgraph;
                            }
                        });
                    });
                    ui.separator();

                    // Scrollback output with Quake colored spans
                    let scroll_height = (height - 72.0).max(80.0);
                    // Only visible rows are laid out, so a long scrollback stays cheap.
                    let row_height = ui.text_style_height(&egui::TextStyle::Monospace);
                    egui::ScrollArea::vertical()
                        .max_height(scroll_height)
                        .stick_to_bottom(true)
                        .show_rows(ui, row_height, console.scrollback.len(), |ui, rows| {
                            ui.set_width(ui.available_width());
                            for line in console.scrollback.range(rows) {
                                monospace_quake_colored(ui, line, 12.5);
                            }
                        });

                    ui.separator();

                    // Prompt & input line
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("]")
                                .monospace()
                                .strong()
                                .color(egui_colors::ACCENT_GOLD),
                        );
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut console.input_line)
                                .font(egui::TextStyle::Monospace)
                                .desired_width(ui.available_width() - 70.0)
                                .hint_text("Enter command or cvar (Tab to complete)..."),
                        );

                        if console.focus_input_next_frame {
                            resp.request_focus();
                            console.focus_input_next_frame = false;
                        }

                        if resp.has_focus() {
                            if ui.input(|i| i.key_pressed(egui::Key::ArrowUp)) {
                                console.history_prev();
                            }
                            if ui.input(|i| i.key_pressed(egui::Key::ArrowDown)) {
                                console.history_next();
                            }
                            if ui.input(|i| i.key_pressed(egui::Key::Tab)) {
                                console.complete_input(cvars, commands);
                            }
                        }

                        let submit_enter =
                            resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if submit_enter || ui.button("Run").clicked() {
                            let line = std::mem::take(&mut console.input_line);
                            if let Some(text) = console.submit_line(&line) {
                                cmd_writer.write(ConsoleCommandEvent(text));
                            }
                            console.focus_input_next_frame = true;
                        }
                    });
                });
        });
}

fn render_netgraph_window(ctx: &egui::Context, history: &NetGraphHistory, open: &mut bool) {
    egui::Window::new("LAGOMETER / NETGRAPH")
        .open(open)
        .resizable(true)
        .default_size([340.0, 210.0])
        .show(ctx, |ui| {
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

            let graph_size = egui::vec2(ui.available_width().max(260.0), 120.0);
            let (rect, _) = ui.allocate_exact_size(graph_size, egui::Sense::hover());
            let painter = ui.painter_at(rect);

            painter.rect_filled(rect, 2.0, egui_colors::BG_DARK);
            painter.rect_stroke(
                rect,
                2.0,
                egui::Stroke::new(1.0, egui_colors::BORDER_GUNMETAL),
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
}

fn render_dev_tools_window(
    ctx: &egui::Context,
    devtools: &mut DevToolsState,
    cvars: &mut CvarRegistry,
    open: &mut bool,
) {
    egui::Window::new("DEV TOOLS — BSP / SHADER & ENTITY INSPECTOR")
        .open(open)
        .resizable(true)
        .default_size([440.0, 420.0])
        .show(ctx, |ui| {
            ui.label(
                egui::RichText::new("BSP & SHADER DEBUG SWITCHES")
                    .strong()
                    .color(egui_colors::ACCENT_GOLD),
            );
            ui.horizontal_wrapped(|ui| {
                if ui
                    .checkbox(&mut devtools.wireframe, "r_wireframe")
                    .changed()
                {
                    let _ =
                        cvars.force_set("r_wireframe", if devtools.wireframe { "1" } else { "0" });
                }
                if ui.checkbox(&mut devtools.show_tris, "r_showtris").changed() {
                    let _ =
                        cvars.force_set("r_showtris", if devtools.show_tris { "1" } else { "0" });
                }
                if ui
                    .checkbox(&mut devtools.show_bboxes, "r_showbboxes")
                    .changed()
                {
                    let _ = cvars
                        .force_set("r_showbboxes", if devtools.show_bboxes { "1" } else { "0" });
                }
                if ui.checkbox(&mut devtools.lock_pvs, "r_lockpvs").changed() {
                    let _ = cvars.force_set("r_lockpvs", if devtools.lock_pvs { "1" } else { "0" });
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

            ui.separator();
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(format!(
                        "ENTITY INSPECTOR ({})",
                        devtools.inspected_entities.len()
                    ))
                    .strong()
                    .color(egui_colors::ACCENT_GOLD),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut devtools.entity_filter)
                        .desired_width(150.0)
                        .hint_text("filter id / type"),
                );
            });

            let filter = devtools.entity_filter.trim().to_ascii_lowercase();
            egui::ScrollArea::vertical()
                .max_height(180.0)
                .show(ui, |ui| {
                    for ent in &devtools.inspected_entities {
                        if !filter.is_empty()
                            && !ent.entity_num.to_string().contains(&filter)
                            && !ent.entity_type.to_ascii_lowercase().contains(&filter)
                            && !ent.model_info.to_ascii_lowercase().contains(&filter)
                        {
                            continue;
                        }
                        let selected = devtools.selected_entity_num == Some(ent.entity_num);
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
                });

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
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn console_completion_and_submission() {
        let mut console = ConsoleState::default();
        let cvars = CvarStore::default().0;
        let commands = CommandRegistry::with_builtins();

        // Tab-complete unique cvar prefix and unique command prefix.
        console.input_line = "cg_hudS".to_owned();
        console.complete_input(&cvars, &commands);
        assert_eq!(console.input_line, "cg_hudScale ");
        console.input_line = "/unbinda".to_owned();
        console.complete_input(&cvars, &commands);
        assert_eq!(console.input_line, "unbindall ");

        // Argument completion through the command's hook.
        console.input_line = "seta cg_hudS".to_owned();
        console.complete_input(&cvars, &commands);
        assert_eq!(console.input_line, "seta cg_hudScale ");

        // Submission strips the leading slash and records history.
        assert_eq!(
            console.submit_line("  /vstr my_alias; echo \"a;b\" "),
            Some("vstr my_alias; echo \"a;b\"".to_owned())
        );
        assert_eq!(console.submit_line("   "), None);
        console.history_prev();
        assert!(console.input_line.contains("vstr my_alias"));
    }

    #[test]
    fn notify_lines_expire_after_notify_time() {
        let mut console = ConsoleState::default();
        assert!(console.notify_lines(0.0, 7.0, 4).is_empty(), "banner is not notify text");
        console.now = 10.0;
        console.push_line("^2first");
        console.now = 12.0;
        console.print_text("second\nthird\n");
        console.print_text("[skipnotify]hidden");

        assert_eq!(console.notify_lines(12.5, 3.0, 4), vec!["^2first", "second", "third"]);
        // Only the last `con_numNotifies` lines are candidates.
        assert_eq!(console.notify_lines(12.5, 3.0, 2), vec!["second", "third"]);
        // `first` expires after con_notifytime seconds, the rest a bit later.
        assert_eq!(console.notify_lines(13.5, 3.0, 4), vec!["second", "third"]);
        assert!(console.notify_lines(15.0, 3.0, 4).is_empty());
        assert_eq!(console.scrollback.back().map(String::as_str), Some("hidden"));

        console.clear_notify();
        assert!(console.notify_lines(12.5, 3.0, 4).is_empty());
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
}
