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
use crate::input::{BindKeyInput, ConsoleCommandEvent, GameplayKeyGate};
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_ingame_frame, et_primary_button, et_subwindow,
    et_tab_button, et_titlebar,
};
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

/// `Update`, after [`crate::input::InputSets::Gate`]: ET:Legacy demo keys while a demo plays,
/// read from the layout-aware [`BindKeyInput`] and gated like the binds, so nothing
/// typed into the console, chat, Esc menu (Rcon / Ref fields), IRC pane, a modal or the
/// quick-message menu pauses or seeks the demo.
pub fn demo_keys_system(
    bind_keys: Res<BindKeyInput>,
    gate: GameplayKeyGate<'_>,
    demo: Res<DemoPlayback>,
    cvars: Res<CvarStore>,
    mut commands: MessageWriter<ConsoleCommandEvent>,
) {
    if demo.phase != DemoPhase::Playing || !gate.keys_free() {
        return;
    }
    let keys = &bind_keys.keys;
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

/// `EguiPrimaryContextPass`: the timeline / control bar (hidden while capturing video or when a
/// blocking in-game menu/overlay is open).
#[allow(clippy::too_many_arguments)]
pub fn demo_timeline_system(
    mut contexts: EguiContexts,
    demo: Res<DemoPlayback>,
    capture: Res<VideoCapture>,
    cvars: Res<CvarStore>,
    overlays: Option<Res<UiOverlays>>,
    ingame_menu: Option<Res<crate::ui::ingame_menu::IngameMenuState>>,
    debriefing: Option<Res<crate::ui::debriefing::DebriefingState>>,
    mut ui_state: ResMut<DemoUiState>,
    mut commands: MessageWriter<ConsoleCommandEvent>,
) {
    let blocked = overlays
        .as_deref()
        .is_some_and(|o| o.show_limbo || o.show_scoreboard || o.show_settings || o.show_console)
        || ingame_menu.as_deref().is_some_and(|m| m.open)
        || debriefing.as_deref().is_some_and(|d| d.show);
    if demo.phase != DemoPhase::Playing
        || capture.recording()
        || blocked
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
    let duration_s = demo.duration_ms() as f32 / 1000.0;
    let position_s = demo.position_ms() as f32 / 1000.0;
    let timescale = clamp_timescale(cvars.0.get_f32("timescale").unwrap_or(1.0));
    let mut out: Vec<String> = Vec::new();

    egui::Area::new(egui::Id::new("etgold_demo_timeline"))
        .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -6.0))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            et_ingame_frame().show(ui, |ui| {
                ui.set_width(ui.ctx().content_rect().width().min(900.0) - 40.0);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(&demo.name)
                            .strong()
                            .color(egui_colors::ACCENT_GOLD),
                    );
                    ui.label(format!(
                        "{} — {}",
                        info.map,
                        if demo.paused { "paused" } else { "playing" }
                    ));
                    if demo.freecam {
                        ui.label(egui::RichText::new("freecam").italics());
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if et_cancel_button(ui, "STOP", egui::vec2(58.0, 20.0)).clicked() {
                            out.push("disconnect".to_owned());
                        }
                        if et_tab_button(ui, "FREECAM", demo.freecam, egui::vec2(76.0, 20.0))
                            .clicked()
                        {
                            out.push("freecam".to_owned());
                        }
                        if et_button(ui, "+", egui::vec2(24.0, 20.0)).clicked() {
                            out.push(format!("timescale {:.2}", (timescale * 2.0).min(16.0)));
                        }
                        ui.label(egui::RichText::new(format!("x{timescale:.2}")).monospace());
                        if et_button(ui, "-", egui::vec2(24.0, 20.0)).clicked() {
                            out.push(format!("timescale {:.2}", (timescale * 0.5).max(0.05)));
                        }
                    });
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if et_button(ui, "<<", egui::vec2(34.0, 22.0))
                        .on_hover_text("rewind 10")
                        .clicked()
                    {
                        out.push("rewind 10".to_owned());
                    }
                    let label = if demo.paused { "PLAY" } else { "PAUSE" };
                    if et_primary_button(ui, label, egui::vec2(64.0, 22.0)).clicked() {
                        out.push("pausedemo".to_owned());
                    }
                    if et_button(ui, ">>", egui::vec2(34.0, 22.0))
                        .on_hover_text("fastforward 10")
                        .clicked()
                    {
                        out.push("fastforward 10".to_owned());
                    }
                    ui.label(
                        egui::RichText::new(format!(
                            "{} / {}",
                            format_clock(demo.position_ms()),
                            format_clock(demo.duration_ms())
                        ))
                        .monospace(),
                    );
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
    let mut open = !ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let mut out: Vec<String> = Vec::new();
    let viewport = ctx.content_rect().size();
    let win_w = (viewport.x - 24.0).clamp(360.0, 500.0);
    let win_h = (viewport.y - 80.0).clamp(300.0, 440.0);
    let state = &mut *ui_state;
    egui::Window::new("DEMOS")
        .id(egui::Id::new("etgold_demo_browser"))
        .title_bar(false)
        .frame(et_ingame_frame())
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .default_size(egui::vec2(win_w, win_h))
        .max_size(egui::vec2(win_w, win_h))
        .show(ctx, |ui| {
            et_titlebar(ui, "REPLAYS / DEMOS", |ui| {
                if et_cancel_button(ui, "X", egui::vec2(22.0, 18.0)).clicked() {
                    open = false;
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("Filter:");
                ui.add(
                    egui::TextEdit::singleline(&mut state.filter)
                        .desired_width((ui.available_width() - 94.0).max(120.0)),
                );
                if et_button(ui, "REFRESH", egui::vec2(82.0, 22.0)).clicked() {
                    state.dirty = true;
                }
            });
            ui.add_space(6.0);
            let filter = state.filter.trim().to_ascii_lowercase();
            et_subwindow(ui, "RECORDED DEMOS", |ui| {
                egui::ScrollArea::vertical()
                    .max_height((win_h - 150.0).max(140.0))
                    .show(ui, |ui| {
                        let matching: Vec<&String> = state
                            .entries
                            .iter()
                            .filter(|n| {
                                filter.is_empty() || n.to_ascii_lowercase().contains(&filter)
                            })
                            .collect();
                        if state.entries.is_empty() {
                            ui.label(
                                egui::RichText::new(format!(
                                    "No .{} files in {DEMO_DIR}/",
                                    demo_extension()
                                ))
                                .color(egui_colors::TEXT_MUTED),
                            );
                        } else if matching.is_empty() {
                            ui.label(
                                egui::RichText::new("No demos match the filter.")
                                    .color(egui_colors::TEXT_MUTED),
                            );
                        }
                        for name in matching {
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
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let can_play = state.selected.is_some();
                if ui
                    .add_enabled_ui(can_play, |ui| {
                        et_primary_button(ui, "PLAY", egui::vec2(96.0, 24.0))
                    })
                    .inner
                    .clicked()
                    && let Some(name) = &state.selected
                {
                    out.push(format!("demo {}", quoted(name)));
                }
                if ui
                    .add_enabled_ui(can_play, |ui| {
                        et_button(ui, "TIMEDEMO", egui::vec2(104.0, 24.0))
                    })
                    .inner
                    .clicked()
                    && let Some(name) = &state.selected
                {
                    out.push(format!("timedemo 1; demo {}", quoted(name)));
                }
                if et_cancel_button(ui, "CLOSE", egui::vec2(88.0, 24.0)).clicked() {
                    open = false;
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
    fn demo_keys_are_ignored_behind_menus_and_modals() {
        use crate::input::InputState;
        use crate::ui::quickmessage::QuickMessageMenu;

        let demo = DemoPlayback {
            phase: DemoPhase::Playing,
            ..Default::default()
        };
        let mut app = App::new();
        app.init_resource::<BindKeyInput>()
            .init_resource::<InputState>()
            .init_resource::<QuickMessageMenu>()
            .init_resource::<CvarStore>()
            .insert_resource(demo)
            .add_message::<ConsoleCommandEvent>()
            .add_systems(Update, demo_keys_system);
        let press_p = |app: &mut App| -> Vec<String> {
            let mut input = app.world_mut().resource_mut::<BindKeyInput>();
            input.keys.release(KeyCode::KeyP);
            input.keys.clear();
            input.keys.press(KeyCode::KeyP);
            app.update();
            app.world()
                .resource::<Messages<ConsoleCommandEvent>>()
                .iter_current_update_messages()
                .map(|ev| ev.0.clone())
                .collect()
        };
        // Esc menu (Rcon / Ref text fields), console, IRC pane or another modal is open.
        assert!(press_p(&mut app).is_empty());
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        assert_eq!(press_p(&mut app), vec!["pausedemo".to_owned()]);
        app.world_mut().resource_mut::<QuickMessageMenu>().open = Some("main".to_owned());
        assert!(press_p(&mut app).is_empty());
    }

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
