//! Demo control bar, keys and demo browser (ET:Legacy `CG_DemoClick`, `demo_infoWindow`,
//! `etmain/ui/viewreplay.menu`).
//!
//! Every control issues the same console command a user could type (`pausedemo`, `seek`,
//! `rewind`, `fastforward`, `timescale`, `freecam`, `demo`, `disconnect`), so binds, the bar and
//! the browser share one code path. The demo view switch (ET:Legacy's bar `BUTTON_VIEW` and
//! `K_ENTER`) leaves `freecam` and toggles `cg_thirdPerson`, i.e. `toggle cg_thirdPerson`.

use std::collections::BTreeSet;

use bevy::prelude::*;
use bevy_egui::{EguiContexts, egui};
use etgold_net::{DEMO_DIR, demo_extension, list_demos};

use super::player::{DemoPhase, DemoPlayback, clamp_timescale};
use super::video::VideoCapture;
use crate::bridge::ClientGameSession;
use crate::cmd::home_game_dir;
use crate::input::{
    BindKeyInput, ConsoleCommandEvent, GameplayKeyGate, InputKey, InputState, KeyBindTable,
    bind_press_commands,
};
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_close_x_button, et_danger_button, et_ingame_frame,
    et_modal_scrim, et_primary_button, et_subwindow, et_tab_button, et_titlebar,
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
    /// The mouse cursor is released for the control bar (`CGAME_EVENT_DEMO`): set by
    /// [`release_cursor_for_demo_bar_system`] while a demo plays outside freecam with no menu
    /// or modal open. Demo keys and the other keys' binds (`CG_RunBinding`) keep working
    /// through [`demo_keys_system`].
    pub demo_cursor: bool,
    /// Demo awaiting delete confirmation.
    pub confirm_delete: Option<String>,
    /// Last delete failure, shown in the browser.
    pub delete_error: Option<String>,
}

/// Whether demo playback wants a free cursor for the control bar (`CG_DemoClick`): a demo is
/// playing outside freecam and the bar is drawn (not hidden by `demo_drawTimeline 0`, video
/// capture or `cl_avidemo`).
#[must_use]
pub fn demo_wants_cursor(demo: &DemoPlayback, capture: &VideoCapture, cvars: &CvarStore) -> bool {
    demo.phase == DemoPhase::Playing
        && !demo.freecam
        && !capture.recording()
        && cvars.0.get_i32("cl_avidemo").unwrap_or(0) == 0
        && cvars.0.get_i32("demo_drawTimeline").unwrap_or(1) != 0
}

/// `Update`, after every system finalizing [`InputState::capture_gameplay_input`] and before
/// [`crate::input::InputSets::Gate`]: while a demo plays outside freecam and nothing else took
/// the input, releases the cursor so the control bar and timeline scrubber can be clicked and
/// dragged (`CG_EventHandling(CGAME_EVENT_DEMO)` draws a cursor in ET:Legacy).
pub fn release_cursor_for_demo_bar_system(
    demo: Res<DemoPlayback>,
    capture: Res<VideoCapture>,
    cvars: Res<CvarStore>,
    mut input: ResMut<InputState>,
    mut ui_state: ResMut<DemoUiState>,
) {
    let release = input.capture_gameplay_input && demo_wants_cursor(&demo, &capture, &cvars);
    if release {
        input.capture_gameplay_input = false;
    }
    if ui_state.demo_cursor != release {
        ui_state.demo_cursor = release;
    }
}

/// Keys [`demo_keys_system`] handles itself (`CG_DemoClick`) instead of their binds.
fn is_demo_control_key(code: KeyCode) -> bool {
    matches!(
        code,
        KeyCode::KeyP
            | KeyCode::Space
            | KeyCode::Numpad2
            | KeyCode::Numpad4
            | KeyCode::Numpad5
            | KeyCode::Numpad6
            | KeyCode::Numpad8
            | KeyCode::ArrowLeft
            | KeyCode::ArrowRight
            | KeyCode::Home
            | KeyCode::NumpadEnter
            | KeyCode::Enter
            | KeyCode::Escape
    )
}

/// Commands for the demo view switch (`BUTTON_VIEW` / `K_ENTER` in `CG_DemoClick`): back to
/// the recorded player's camera, then first / third person.
#[must_use]
pub fn demo_view_commands(freecam: bool) -> Vec<String> {
    let mut out = Vec::with_capacity(2);
    if freecam {
        out.push("freecam".to_owned());
    }
    out.push("toggle cg_thirdPerson".to_owned());
    out
}

/// Deletes the local replay `name` (relative to `home_demos`, without extension) from the
/// user's homepath `demos/` directory. Names leaving that directory (`..`, absolute paths) are
/// refused; the extension is matched case-insensitively like [`list_demos`].
pub fn delete_home_demo(home_demos: &std::path::Path, name: &str) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    let rel = std::path::Path::new(name);
    let safe = !name.is_empty()
        && rel
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    if !safe {
        return Err(Error::new(ErrorKind::InvalidInput, "invalid demo name"));
    }
    let ext = demo_extension();
    let exact = home_demos.join(format!("{name}.{ext}"));
    let path = if exact.is_file() {
        exact
    } else {
        let parent = exact.parent().unwrap_or(home_demos);
        let stem = rel.file_name().map(|f| f.to_string_lossy().into_owned());
        std::fs::read_dir(parent)?
            .flatten()
            .map(|e| e.path())
            .find(|p| {
                p.is_file()
                    && p.extension()
                        .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case(&ext))
                    && p.file_stem().map(|f| f.to_string_lossy().into_owned()) == stem
            })
            .ok_or_else(|| Error::new(ErrorKind::NotFound, "demo not found in homepath"))?
    };
    // Symlinks must not lead outside the demos directory.
    let root = home_demos.canonicalize()?;
    if !path.canonicalize()?.starts_with(&root) {
        return Err(Error::new(
            ErrorKind::PermissionDenied,
            "demo is outside the homepath demos directory",
        ));
    }
    std::fs::remove_file(path)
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

/// Whether `name` is a replay file in the homepath `demos/` directory (VFS / `.pk3` demos
/// cannot be deleted).
fn home_demo_exists(home_demos: &std::path::Path, name: &str) -> bool {
    let Some(parent) = home_demos
        .join(name)
        .parent()
        .map(std::path::Path::to_path_buf)
    else {
        return false;
    };
    let ext = demo_extension();
    let stem = std::path::Path::new(name)
        .file_name()
        .map(|f| f.to_string_lossy().into_owned());
    std::fs::read_dir(parent).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            let p = e.path();
            p.is_file()
                && p.extension()
                    .is_some_and(|x| x.to_string_lossy().eq_ignore_ascii_case(&ext))
                && p.file_stem().map(|f| f.to_string_lossy().into_owned()) == stem
        })
    })
}

/// Quotes a demo name for the command line, stripping quotes and line breaks so a crafted `.pk3`
/// entry name cannot split the console command buffer.
fn quoted(name: &str) -> String {
    // Quotes and control characters (a newline ends the command line even inside quotes) are
    // dropped so a hostile demo file name cannot append its own console commands.
    let clean: String = name
        .chars()
        .filter(|&c| c != '"' && !c.is_control())
        .collect();
    format!("\"{clean}\"")
}

/// `Update`, after [`crate::input::InputSets::Gate`]: ET:Legacy demo keys while a demo plays,
/// read from the layout-aware [`BindKeyInput`] and gated like the binds, so nothing
/// typed into the console, chat, Esc menu (Rcon / Ref fields), a modal or the
/// quick-message menu pauses or seeks the demo.
///
/// While the cursor is released for the control bar ([`DemoUiState::demo_cursor`]) the binds
/// are not polled, so every other just-pressed key runs its bind here (`CG_RunBinding`: `TAB`
/// scores, screenshots, ...); releases are always dispatched by the bind poll.
#[allow(clippy::too_many_arguments)]
pub fn demo_keys_system(
    bind_keys: Res<BindKeyInput>,
    gate: GameplayKeyGate<'_>,
    demo: Res<DemoPlayback>,
    cvars: Res<CvarStore>,
    ui_state: Option<Res<DemoUiState>>,
    quick_message: Option<Res<crate::ui::quickmessage::QuickMessageMenu>>,
    binds: Option<Res<KeyBindTable>>,
    mut commands: MessageWriter<ConsoleCommandEvent>,
) {
    let demo_cursor = ui_state.as_deref().is_some_and(|u| u.demo_cursor)
        && quick_message.as_deref().is_none_or(|qm| qm.open.is_none());
    if demo.phase != DemoPhase::Playing || !(gate.keys_free() || demo_cursor) {
        return;
    }
    let keys = &bind_keys.keys;
    let mut send = |text: String| {
        commands.write(ConsoleCommandEvent(text));
    };
    if demo_cursor && let Some(binds) = binds.as_deref() {
        for &code in keys.get_just_pressed() {
            if is_demo_control_key(code) {
                continue;
            }
            let key = InputKey::Key(code);
            let Some(binding) = binds.get(key) else {
                continue;
            };
            // The console key toggles the console from the bind poll regardless of capture.
            if binding.trim().eq_ignore_ascii_case("toggleconsole") {
                continue;
            }
            for line in bind_press_commands(binding, key.to_quake_name()) {
                send(line);
            }
        }
    }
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
    if keys.just_pressed(KeyCode::Enter) {
        for line in demo_view_commands(demo.freecam) {
            send(line);
        }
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
                        let third = cvars.0.get_i32("cg_thirdPerson").unwrap_or(0) != 0;
                        let view = if third { "3RD PERSON" } else { "1ST PERSON" };
                        if et_button(ui, view, egui::vec2(88.0, 20.0))
                            .on_hover_text("Demo view (Enter)")
                            .clicked()
                        {
                            out.extend(demo_view_commands(demo.freecam));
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
                ui.add_space(3.0);
                crate::ui::input_hints::render_input_hint_row(
                    ui,
                    &[
                        ("SPACE", "Play / Pause"),
                        ("LEFTARROW", "-10s"),
                        ("RIGHTARROW", "+10s"),
                        ("ENTER", "View"),
                        ("KP_ENTER", "Freecam"),
                    ],
                    10.5,
                );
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
    let home_demos = home_game_dir(&cvars.0).map(|d| d.join(DEMO_DIR));
    if ui_state.dirty {
        ui_state.dirty = false;
        let home = home_demos.clone();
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
    et_modal_scrim(ctx, "etgold_demo_browser_scrim");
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
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .collapsible(false)
        .resizable(false)
        .default_size(egui::vec2(win_w, win_h))
        .max_size(egui::vec2(win_w, win_h))
        .show(ctx, |ui| {
            et_titlebar(ui, "REPLAYS / DEMOS", |ui| {
                if et_close_x_button(ui).clicked() {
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
                let can_delete = state.selected.as_ref().is_some_and(|n| {
                    home_demos
                        .as_deref()
                        .is_some_and(|h| home_demo_exists(h, n))
                });
                if ui
                    .add_enabled_ui(can_delete, |ui| {
                        et_danger_button(ui, "DELETE", egui::vec2(88.0, 24.0))
                    })
                    .inner
                    .on_disabled_hover_text("Only replays in your homepath demos/ can be deleted")
                    .clicked()
                {
                    state.confirm_delete.clone_from(&state.selected);
                    state.delete_error = None;
                }
                if et_cancel_button(ui, "CLOSE", egui::vec2(88.0, 24.0)).clicked() {
                    open = false;
                }
            });
            if let Some(name) = state.confirm_delete.clone() {
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new(format!("Delete \"{name}\" permanently?"))
                            .color(egui_colors::ET_TEXT_HOVER),
                    );
                    if et_danger_button(ui, "YES", egui::vec2(56.0, 22.0)).clicked() {
                        state.confirm_delete = None;
                        match home_demos.as_deref().map(|h| delete_home_demo(h, &name)) {
                            Some(Ok(())) => {
                                state.selected = None;
                                state.delete_error = None;
                                state.dirty = true;
                            }
                            Some(Err(e)) => {
                                state.delete_error = Some(format!("Could not delete {name}: {e}"));
                            }
                            None => state.delete_error = Some("No homepath set".to_owned()),
                        }
                    }
                    if et_cancel_button(ui, "NO", egui::vec2(56.0, 22.0)).clicked() {
                        state.confirm_delete = None;
                    }
                });
            }
            if let Some(err) = &state.delete_error {
                ui.label(egui::RichText::new(err).color(egui_colors::TEXT_MUTED));
            }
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
        // Esc menu (Rcon / Ref text fields), console or another modal is open.
        assert!(press_p(&mut app).is_empty());
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        assert_eq!(press_p(&mut app), vec!["pausedemo".to_owned()]);
        app.world_mut().resource_mut::<QuickMessageMenu>().open = Some("main".to_owned());
        assert!(press_p(&mut app).is_empty());
    }

    #[test]
    fn released_demo_cursor_keeps_demo_keys_and_runs_other_binds() {
        // #298: with the cursor free for the control bar the binds are not polled, so
        // `demo_keys_system` handles the demo keys and runs the rest (`CG_RunBinding`).
        let demo = DemoPlayback {
            phase: DemoPhase::Playing,
            ..Default::default()
        };
        let mut app = App::new();
        app.init_resource::<BindKeyInput>()
            .init_resource::<crate::input::InputState>()
            .init_resource::<crate::ui::quickmessage::QuickMessageMenu>()
            .init_resource::<CvarStore>()
            .insert_resource(KeyBindTable::default_et())
            .insert_resource(DemoUiState {
                demo_cursor: true,
                ..Default::default()
            })
            .insert_resource(demo)
            .add_message::<ConsoleCommandEvent>()
            .add_systems(Update, demo_keys_system);
        let press = |app: &mut App, code: KeyCode| -> Vec<String> {
            let mut input = app.world_mut().resource_mut::<BindKeyInput>();
            input.keys.release_all();
            input.keys.clear();
            input.keys.press(code);
            app.update();
            app.world()
                .resource::<Messages<ConsoleCommandEvent>>()
                .iter_current_update_messages()
                .map(|ev| ev.0.clone())
                .collect()
        };
        assert_eq!(press(&mut app, KeyCode::KeyP), vec!["pausedemo".to_owned()]);
        // Enter is the demo view switch (`K_ENTER`), not its bind.
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            vec!["toggle cg_thirdPerson".to_owned()]
        );
        assert_eq!(
            press(&mut app, KeyCode::Tab),
            vec!["+scores \"TAB\"".to_owned()]
        );
        // Escape is the Esc menu's; unbound keys send nothing.
        assert!(press(&mut app, KeyCode::Escape).is_empty());
        app.world_mut()
            .resource_mut::<crate::ui::quickmessage::QuickMessageMenu>()
            .open = Some("wm_quickmessage".to_owned());
        assert!(press(&mut app, KeyCode::Tab).is_empty());
    }

    #[test]
    fn demo_bar_releases_cursor_only_when_gameplay_had_it() {
        let mut app = App::new();
        app.init_resource::<InputState>()
            .init_resource::<CvarStore>()
            .init_resource::<VideoCapture>()
            .init_resource::<DemoUiState>()
            .insert_resource(DemoPlayback {
                phase: DemoPhase::Playing,
                ..Default::default()
            })
            .add_systems(Update, release_cursor_for_demo_bar_system);
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        app.update();
        assert!(!app.world().resource::<InputState>().capture_gameplay_input);
        assert!(app.world().resource::<DemoUiState>().demo_cursor);
        // A menu already released the input: the demo keys stay gated off behind it.
        app.update();
        assert!(!app.world().resource::<DemoUiState>().demo_cursor);
        // Freecam keeps mouse look.
        app.world_mut().resource_mut::<DemoPlayback>().freecam = true;
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        app.update();
        assert!(app.world().resource::<InputState>().capture_gameplay_input);
        assert!(!app.world().resource::<DemoUiState>().demo_cursor);
    }

    #[test]
    fn demo_cursor_only_outside_freecam_and_capture() {
        let cvars = CvarStore::default();
        let capture = VideoCapture::default();
        let mut demo = DemoPlayback {
            phase: DemoPhase::Playing,
            ..Default::default()
        };
        assert!(demo_wants_cursor(&demo, &capture, &cvars));
        demo.freecam = true;
        assert!(!demo_wants_cursor(&demo, &capture, &cvars));
        demo.freecam = false;
        let mut hidden = CvarStore::default();
        let _ = hidden
            .0
            .register("demo_drawTimeline", "0", etgold_cvar::CvarFlags::ARCHIVE);
        assert!(!demo_wants_cursor(&demo, &capture, &hidden));
        demo.phase = DemoPhase::Idle;
        assert!(!demo_wants_cursor(&demo, &capture, &cvars));
    }

    #[test]
    fn delete_home_demo_removes_only_homepath_replays() {
        let root = std::env::temp_dir().join(format!("etgold-demo-delete-{}", std::process::id()));
        let demos = root.join("demos");
        let ext = demo_extension();
        std::fs::create_dir_all(demos.join("2026-11")).unwrap();
        std::fs::write(demos.join(format!("a.{ext}")), b"x").unwrap();
        std::fs::write(
            demos
                .join("2026-11")
                .join(format!("B.{}", ext.to_ascii_uppercase())),
            b"x",
        )
        .unwrap();
        std::fs::write(root.join(format!("outside.{ext}")), b"x").unwrap();

        assert!(home_demo_exists(&demos, "a"));
        delete_home_demo(&demos, "a").unwrap();
        assert!(!demos.join(format!("a.{ext}")).exists());
        assert!(!home_demo_exists(&demos, "a"));
        // Upper-case extension in a sub-directory (as listed by `list_demos`).
        assert!(home_demo_exists(&demos, "2026-11/B"));
        delete_home_demo(&demos, "2026-11/B").unwrap();
        assert!(list_demos(&demos).is_empty());
        // Path escapes and missing files are refused.
        assert!(delete_home_demo(&demos, "../outside").is_err());
        assert!(delete_home_demo(&demos, "").is_err());
        assert!(delete_home_demo(&demos, "missing").is_err());
        assert!(root.join(format!("outside.{ext}")).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn demo_view_leaves_freecam_then_toggles_third_person() {
        assert_eq!(demo_view_commands(false), vec!["toggle cg_thirdPerson"]);
        assert_eq!(
            demo_view_commands(true),
            vec!["freecam", "toggle cg_thirdPerson"]
        );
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
