//! Classic Drop-Down Console (`~`), Lagometer / Netgraph, and `bevy_egui` Dev Tools (Issue #33).

use std::collections::VecDeque;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_cvar::{ConfigCommand, CvarRegistry};

use crate::input::{ConsoleCommandEvent, KeyBindTable};
use crate::ui::state::{CvarStore, DevToolsState, NetGraphHistory, UiOverlays};
use crate::ui::theme::{egui_colors, monospace_quake_colored};

/// Built-in console command names included alongside `CvarRegistry` entries during Tab completion.
const BUILTIN_COMMANDS: &[&str] = &[
    "bind",
    "clear",
    "connect",
    "cvarlist",
    "disconnect",
    "echo",
    "exec",
    "help",
    "map",
    "netgraph",
    "quit",
    "reset",
    "set",
    "seta",
    "sets",
    "setu",
    "toggleconsole",
    "devtools",
    "unbind",
    "unbindall",
    "vstr",
];

/// State for the classic translucent drop-down Quake / W:ET console (`~`).
#[derive(Resource, Debug, Clone)]
pub struct ConsoleState {
    /// Scrollback ring buffer of console output lines (Quake `^0`–`^z` color codes supported).
    pub scrollback: VecDeque<String>,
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
        scrollback.push_back(
            "^3ETGold Console ^7— Wolfenstein: Enemy Territory (Protocol 84)".to_owned(),
        );
        scrollback.push_back(
            "^9Type ^7help^9 for commands, ^7cvarlist^9 for cvars, or press ^7Tab^9 to auto-complete."
                .to_owned(),
        );
        Self {
            scrollback,
            max_lines: 500,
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
    /// Appends a colored line to the console scrollback buffer.
    pub fn push_line(&mut self, line: impl Into<String>) {
        if self.scrollback.len() >= self.max_lines {
            self.scrollback.pop_front();
        }
        self.scrollback.push_back(line.into());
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

    /// Performs interactive Tab completion against built-in commands and [`CvarRegistry::complete_prefix`].
    pub fn complete_input(&mut self, cvars: &CvarRegistry) {
        let raw = self.input_line.trim_start();
        let prefix = raw.strip_prefix('/').unwrap_or(raw);
        // Only auto-complete the first token (command or cvar name).
        if prefix.contains(char::is_whitespace) {
            return;
        }

        let lower = prefix.to_ascii_lowercase();
        let mut matches: Vec<String> = BUILTIN_COMMANDS
            .iter()
            .filter(|cmd| cmd.starts_with(&lower))
            .map(|s| (*s).to_owned())
            .collect();

        for name in cvars.complete_prefix(prefix) {
            if !matches.iter().any(|m| m.eq_ignore_ascii_case(name)) {
                matches.push(name.to_owned());
            }
        }
        matches.sort_by_key(|m| m.to_ascii_lowercase());

        match matches.len() {
            0 => {
                self.completion_candidates.clear();
            }
            1 => {
                self.input_line = format!("{} ", matches[0]);
                self.completion_candidates.clear();
            }
            _ => {
                let common = longest_common_prefix(&matches);
                if common.len() > prefix.len() {
                    self.input_line = common;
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

    /// Executes the submitted console line (supporting `;` chaining, `vstr` expansion, cvar queries,
    /// `bind`/`unbind`, and built-ins), returning any external engine commands to broadcast.
    pub fn execute_line(
        &mut self,
        raw_line: &str,
        cvars: &mut CvarRegistry,
        binds: &mut KeyBindTable,
    ) -> Vec<String> {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }

        self.push_line(format!("^3] ^7{trimmed}"));
        if self.history.last().map(String::as_str) != Some(trimmed) {
            self.history.push(trimmed.to_owned());
        }
        self.history_index = None;
        self.completion_candidates.clear();

        // Strip optional leading `/` (classic Quake console convention).
        let normalized = trimmed.strip_prefix('/').unwrap_or(trimmed);

        // Apply `set`/`seta`/`sets`/`setu` and expand `vstr` via `CvarRegistry::apply_cfg`.
        let remaining = cvars.apply_cfg(normalized);
        let mut forwarded_commands = Vec::new();

        for cmd in remaining {
            match cmd {
                ConfigCommand::Bind { key, command } => {
                    if command.is_empty() {
                        match binds.get_by_name(&key) {
                            Some(bound) => {
                                self.push_line(format!("^7\"{key}\" = ^3\"{bound}\""));
                            }
                            None => {
                                self.push_line(format!("^9\"{key}\" is not bound."));
                            }
                        }
                    } else if binds.bind_name(&key, command.clone()) {
                        self.push_line(format!("^2Bound ^7{key} ^2-> ^3\"{command}\""));
                    } else {
                        self.push_line(format!("^1Unknown key name: ^7{key}"));
                    }
                }
                ConfigCommand::Unbind { key } => {
                    if binds.unbind_name(&key).is_some() {
                        self.push_line(format!("^3Unbound ^7{key}"));
                    } else {
                        self.push_line(format!("^9\"{key}\" was not bound."));
                    }
                }
                ConfigCommand::UnbindAll => {
                    binds.unbind_all();
                    self.push_line("^3All keybindings cleared.");
                }
                ConfigCommand::Exec { filename } => {
                    self.push_line(format!("^3Exec queued: ^7{filename}"));
                    forwarded_commands.push(format!("exec {filename}"));
                }
                ConfigCommand::Generic { name, args } => {
                    let lower = name.to_ascii_lowercase();
                    match lower.as_str() {
                        "clear" => {
                            self.scrollback.clear();
                        }
                        "help" => {
                            self.push_line(
                                "^3Commands: ^7set/seta, vstr, bind, unbind, cvarlist, echo, clear, netgraph, devtools, connect <ip:port>, map <name>",
                            );
                        }
                        "echo" => {
                            self.push_line(args.join(" "));
                        }
                        "cvarlist" => {
                            let filter = args.first().map(|s| s.to_ascii_lowercase());
                            let mut count = 0usize;
                            for cvar in cvars.iter() {
                                if let Some(ref f) = filter
                                    && !cvar.name().to_ascii_lowercase().contains(f)
                                {
                                    continue;
                                }
                                self.push_line(format!(
                                    "  ^7{} ^9= ^3\"{}\"",
                                    cvar.name(),
                                    cvar.value()
                                ));
                                count += 1;
                                if count >= 40 {
                                    self.push_line("^9... (narrow with `cvarlist <prefix>`)");
                                    break;
                                }
                            }
                            self.push_line(format!("^2Listed {count} cvars."));
                        }
                        "reset" => {
                            if let Some(target) = args.first() {
                                match cvars.reset(target) {
                                    Ok(c) => self.push_line(format!(
                                        "^2Reset ^7{} ^2-> ^3\"{}\"",
                                        c.name(),
                                        c.value()
                                    )),
                                    Err(err) => self.push_line(format!("^1{err}")),
                                }
                            }
                        }
                        "netgraph" => {
                            forwarded_commands.push("toggle_netgraph".to_owned());
                        }
                        "devtools" => {
                            forwarded_commands.push("toggle_devtools".to_owned());
                        }
                        _ => {
                            // Direct cvar inspection or mutation (`cg_fov` or `cg_fov 105`).
                            if let Some(existing) = cvars.get(&name) {
                                if args.is_empty() {
                                    let latched = existing
                                        .latched_value()
                                        .map(|l| format!(" ^9(latched: \"{l}\")"))
                                        .unwrap_or_default();
                                    self.push_line(format!(
                                        "^7\"{}\" is ^3\"{}\" ^9default:\"{}\"{latched}",
                                        existing.name(),
                                        existing.value(),
                                        existing.reset_value()
                                    ));
                                } else {
                                    let new_val = args.join(" ");
                                    match cvars.set(&name, &new_val) {
                                        Ok(updated) => self.push_line(format!(
                                            "^7{} ^9-> ^3\"{}\"",
                                            updated.name(),
                                            updated.value()
                                        )),
                                        Err(err) => self.push_line(format!("^1{err}")),
                                    }
                                }
                            } else {
                                let full = if args.is_empty() {
                                    name
                                } else {
                                    format!("{name} {}", args.join(" "))
                                };
                                forwarded_commands.push(full);
                            }
                        }
                    }
                }
                // `Set`/`SetA`/`SetS`/`SetU`/`Vstr` are already applied inside `CvarRegistry::apply_cfg`.
                ConfigCommand::Set { .. }
                | ConfigCommand::SetA { .. }
                | ConfigCommand::SetS { .. }
                | ConfigCommand::SetU { .. }
                | ConfigCommand::Vstr { .. } => {}
            }
        }

        forwarded_commands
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
    mut binds: ResMut<KeyBindTable>,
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

    if console.open_fraction > 0.01 {
        render_dropdown_console(
            ctx,
            &mut console,
            &mut overlays,
            &mut cvars.0,
            &mut binds,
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

fn render_dropdown_console(
    ctx: &egui::Context,
    console: &mut ConsoleState,
    overlays: &mut UiOverlays,
    cvars: &mut CvarRegistry,
    binds: &mut KeyBindTable,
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
                    egui::ScrollArea::vertical()
                        .max_height(scroll_height)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            for line in &console.scrollback {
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
                                console.complete_input(cvars);
                            }
                        }

                        let submit_enter =
                            resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if submit_enter || ui.button("Run").clicked() {
                            let line = std::mem::take(&mut console.input_line);
                            let forwarded = console.execute_line(&line, cvars, binds);
                            for cmd in forwarded {
                                cmd_writer.write(ConsoleCommandEvent(cmd));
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
    fn console_tab_completion_and_vstr_execution() {
        let mut console = ConsoleState::default();
        let mut cvars = CvarStore::default().0;
        let mut binds = KeyBindTable::default_et();

        // Tab-complete unique cvar prefix
        console.input_line = "cg_hudS".to_owned();
        console.complete_input(&cvars);
        assert_eq!(console.input_line, "cg_hudScale ");

        // Execute chained `set` + `vstr`
        let forwarded = console.execute_line(
            "set my_alias \"seta cg_fov 110; bind k kill\"; vstr my_alias",
            &mut cvars,
            &mut binds,
        );
        assert!(forwarded.is_empty());
        assert_eq!(cvars.get_i32("cg_fov"), Some(110));
        assert_eq!(binds.get_by_name("k"), Some("kill"));

        // History recall
        console.history_prev();
        assert!(console.input_line.contains("vstr my_alias"));
    }
}
