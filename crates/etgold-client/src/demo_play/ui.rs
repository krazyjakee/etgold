//! Demo control bar, keys and demo browser (ET:Legacy `CG_DemoClick`, `demo_infoWindow`,
//! `etmain/ui/viewreplay.menu`).
//!
//! Every control issues the same console command a user could type (`pausedemo`, `seek`,
//! `rewind`, `fastforward`, `timescale`, `freecam`, `demo`, `disconnect`), so binds, the bar and
//! the browser share one code path.

use std::collections::BTreeSet;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_net::{DEMO_DIR, demo_extension, list_demos};

use super::player::{DemoPhase, DemoPlayback, clamp_timescale};
use super::video::VideoCapture;
use crate::bridge::ClientGameSession;
use crate::cmd::home_game_dir;
use crate::input::ConsoleCommandEvent;
use crate::ui::{CvarStore, UiOverlays};

/// Demo browser / control bar state.
#[derive(Resource, Debug, Default)]
pub struct DemoUiState {
    /// Browser window open (`demobrowser`).
    pub show_browser: bool,
    /// Listed demo names (relative to `demos/`, without extension).
    pub entries: Vec<String>,
    /// Browser name filter.
    pub filter: String,
    /// Selected entry.
    pub selected: Option<String>,
    /// Timeline position being dragged, in seconds.
    scrub: Option<f32>,
    /// The list must be rebuilt.
    pub dirty: bool,
}

/// `mm:ss` (or `h:mm:ss`).
#[must_use]
pub fn format_clock(ms: i32) -> String {
    let secs = ms.max(0) / 1000;
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Demo names from `<homepath>/<fs_game>/demos` and the VFS `demos/`, sorted, deduplicated.
#[must_use]
pub fn collect_demo_names(
    home_demos: Option<&std::path::Path>,
    vfs_files: &[String],
) -> Vec<String> {
    let ext = format!(".{}", demo_extension());
    let mut names: BTreeSet<String> = home_demos
        .map(list_demos)
        .unwrap_or_default()
        .into_iter()
        .collect();
    let prefix = format!("{DEMO_DIR}/");
    for file in vfs_files {
        let lower = file.to_ascii_lowercase();
        if !lower.starts_with(&prefix) || !lower.ends_with(&ext) {
            continue;
        }
        if let Some(name) = file.get(prefix.len()..file.len() - ext.len()) {
            names.insert(name.to_owned());
        }
    }
    let mut out: Vec<String> = names.into_iter().collect();
    out.sort_by_key(|n| n.to_ascii_lowercase());
    out
}

/// Quotes a demo name for the command line.
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', ""))
}

/// `Update`: ET:Legacy demo keys while a demo plays and no overlay has the keyboard.
pub fn demo_keys_system(
    keys: Res<ButtonInput<KeyCode>>,
    demo: Res<DemoPlayback>,
    overlays: Res<UiOverlays>,
    cvars: Res<CvarStore>,
    mut commands: MessageWriter<ConsoleCommandEvent>,
) {
    if demo.phase != DemoPhase::Playing || overlays.captures_cursor_or_keys() {
        return;
    }
    let mut send = |text: String| {
        commands.write(ConsoleCommandEvent(text));
    };
    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    let timescale = clamp_timescale(cvars.0.get_f32("timescale").unwrap_or(1.0));
    if keys.just_pressed(KeyCode::KeyP) || (keys.just_pressed(KeyCode::Space) && !demo.freecam) {
        send("pausedemo".to_owned());
    }
    if keys.just_pressed(KeyCode::Numpad5) {
        send("timescale 1".to_owned());
    }
    if keys.just_pressed(KeyCode::Numpad4) && timescale > 0.1 {
        send(format!("timescale {:.2}", timescale - 0.1));
    }
    if keys.just_pressed(KeyCode::Numpad6) {
        send(format!("timescale {:.2}", timescale + 0.1));
    }
    if keys.just_pressed(KeyCode::Numpad8) {
        send(format!("timescale {:.2}", timescale + 1.0));
    }
    if keys.just_pressed(KeyCode::Numpad2) {
        let next = if timescale > 1.0 {
            timescale - 1.0
        } else {
            timescale * 0.5
        };
        send(format!("timescale {:.2}", next.max(0.05)));
    }
    let jump = if shift { 60 } else { 10 };
    if keys.just_pressed(KeyCode::ArrowLeft) && !demo.freecam {
        send(format!("rewind {jump}"));
    }
    if keys.just_pressed(KeyCode::ArrowRight) && !demo.freecam {
        send(format!("fastforward {jump}"));
    }
    if keys.just_pressed(KeyCode::Home) {
        send("seek 0".to_owned());
    }
    if keys.just_pressed(KeyCode::NumpadEnter) {
        send("freecam".to_owned());
    }
}

/// `EguiPrimaryContextPass`: the timeline / control bar (hidden while capturing video).
pub fn demo_timeline_system(
    mut contexts: EguiContexts,
    demo: Res<DemoPlayback>,
    capture: Res<VideoCapture>,
    cvars: Res<CvarStore>,
    mut ui_state: ResMut<DemoUiState>,
    mut commands: MessageWriter<ConsoleCommandEvent>,
) {
    if demo.phase != DemoPhase::Playing
        || capture.recording()
        || cvars.0.get_i32("cl_avidemo").unwrap_or(0) != 0
        || cvars.0.get_i32("demo_drawTimeline").unwrap_or(1) == 0
    {
        ui_state.scrub = None;
        return;
    }
    let Some(info) = demo.info() else {
        return;
    };
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let duration_s = info.duration_ms() as f32 / 1000.0;
    let position_s = demo.position_ms() as f32 / 1000.0;
    let timescale = clamp_timescale(cvars.0.get_f32("timescale").unwrap_or(1.0));
    let mut out: Vec<String> = Vec::new();

    egui::Area::new(egui::Id::new("etgold_demo_timeline"))
        .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -6.0))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            egui::Frame::window(ui.style()).show(ui, |ui| {
                ui.set_width(ui.ctx().content_rect().width().min(900.0) - 40.0);
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(&demo.name).strong());
                    ui.label(format!(
                        "{} — {}",
                        info.map,
                        if demo.paused { "paused" } else { "playing" }
                    ));
                    if demo.freecam {
                        ui.label(egui::RichText::new("freecam").italics());
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Stop").clicked() {
                            out.push("disconnect".to_owned());
                        }
                        if ui.selectable_label(demo.freecam, "Freecam").clicked() {
                            out.push("freecam".to_owned());
                        }
                        if ui.small_button("+").clicked() {
                            out.push(format!("timescale {:.2}", (timescale * 2.0).min(16.0)));
                        }
                        ui.label(format!("x{timescale:.2}"));
                        if ui.small_button("-").clicked() {
                            out.push(format!("timescale {:.2}", (timescale * 0.5).max(0.05)));
                        }
                    });
                });
                ui.horizontal(|ui| {
                    if ui.button("<<").on_hover_text("rewind 10").clicked() {
                        out.push("rewind 10".to_owned());
                    }
                    let label = if demo.paused { "Play" } else { "Pause" };
                    if ui.button(label).clicked() {
                        out.push("pausedemo".to_owned());
                    }
                    if ui.button(">>").on_hover_text("fastforward 10").clicked() {
                        out.push("fastforward 10".to_owned());
                    }
                    ui.label(format!(
                        "{} / {}",
                        format_clock(demo.position_ms()),
                        format_clock(info.duration_ms())
                    ));
                    let mut value = ui_state.scrub.unwrap_or(position_s);
                    let width = (ui.available_width() - 8.0).max(50.0);
                    ui.spacing_mut().slider_width = width;
                    let response = ui.add(
                        egui::Slider::new(&mut value, 0.0..=duration_s.max(0.001))
                            .show_value(false)
                            .trailing_fill(true),
                    );
                    if response.dragged() {
                        ui_state.scrub = Some(value);
                    } else if response.drag_stopped() || (response.changed() && !response.dragged())
                    {
                        ui_state.scrub = None;
                        out.push(format!("seek {value:.3}"));
                    } else {
                        ui_state.scrub = None;
                    }
                });
            });
        });
    for text in out {
        commands.write(ConsoleCommandEvent(text));
    }
}

/// `EguiPrimaryContextPass`: the demo browser window (`demobrowser`).
pub fn demo_browser_system(
    mut contexts: EguiContexts,
    session: Res<ClientGameSession>,
    cvars: Res<CvarStore>,
    mut ui_state: ResMut<DemoUiState>,
    mut commands: MessageWriter<ConsoleCommandEvent>,
) {
    if !ui_state.show_browser {
        return;
    }
    if ui_state.dirty {
        ui_state.dirty = false;
        let home = home_game_dir(&cvars.0).map(|d| d.join(DEMO_DIR));
        let vfs_files = session
            .vfs
            .as_deref()
            .and_then(|vfs| {
                vfs.list_files_recursive(DEMO_DIR, Some(demo_extension().as_str()))
                    .ok()
            })
            .unwrap_or_default();
        ui_state.entries = collect_demo_names(home.as_deref(), &vfs_files);
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let mut open = true;
    let mut out: Vec<String> = Vec::new();
    let state = &mut *ui_state;
    egui::Window::new("DEMOS")
        .open(&mut open)
        .collapsible(false)
        .default_size(egui::vec2(480.0, 420.0))
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label("Filter:");
                ui.text_edit_singleline(&mut state.filter);
                if ui.button("Refresh").clicked() {
                    state.dirty = true;
                }
            });
            ui.separator();
            let filter = state.filter.to_ascii_lowercase();
            egui::ScrollArea::vertical()
                .max_height(320.0)
                .show(ui, |ui| {
                    if state.entries.is_empty() {
                        ui.label(format!("No .{} files in {DEMO_DIR}/", demo_extension()));
                    }
                    for name in state
                        .entries
                        .iter()
                        .filter(|n| filter.is_empty() || n.to_ascii_lowercase().contains(&filter))
                    {
                        let selected = state.selected.as_deref() == Some(name.as_str());
                        let response = ui.selectable_label(selected, name.as_str());
                        if response.clicked() {
                            state.selected = Some(name.clone());
                        }
                        if response.double_clicked() {
                            out.push(format!("demo {}", quoted(name)));
                        }
                    }
                });
            ui.separator();
            ui.horizontal(|ui| {
                let can_play = state.selected.is_some();
                if ui
                    .add_enabled(can_play, egui::Button::new("Play"))
                    .clicked()
                    && let Some(name) = &state.selected
                {
                    out.push(format!("demo {}", quoted(name)));
                }
                if ui
                    .add_enabled(can_play, egui::Button::new("Timedemo"))
                    .clicked()
                    && let Some(name) = &state.selected
                {
                    out.push(format!("timedemo 1; demo {}", quoted(name)));
                }
            });
        });
    if !out.is_empty() {
        state.show_browser = false;
    }
    if !open {
        state.show_browser = false;
    }
    for text in out {
        commands.write(ConsoleCommandEvent(text));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_text() {
        assert_eq!(format_clock(0), "00:00");
        assert_eq!(format_clock(125_400), "02:05");
        assert_eq!(format_clock(3_725_000), "1:02:05");
        assert_eq!(format_clock(-5), "00:00");
    }

    #[test]
    fn browser_merges_home_and_vfs_demos() {
        let vfs = vec![
            "demos/b.dm_84".to_owned(),
            "demos/2026-11/C.dm_84".to_owned(),
            "demos/old.dm_83".to_owned(),
            "maps/x.dm_84".to_owned(),
        ];
        assert_eq!(collect_demo_names(None, &vfs), vec!["2026-11/C", "b"]);
    }
}
