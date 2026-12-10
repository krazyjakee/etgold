//! Drop-down console and notify-line rendering (`Con_DrawConsole`, `Con_DrawNotify`).

use bevy::prelude::*;
use bevy_egui::{EguiClipboard, EguiContexts, egui};
use etgold_cvar::CvarRegistry;

use crate::bridge::ClientGameSession;
use crate::cmd::{CommandRegistry, CompletionContext};
use crate::i18n::tr;
use crate::input::ConsoleCommandEvent;
use crate::render::CrosshairShaderInfo;
use crate::ui::state::{CvarStore, DevToolsState, NetGraphHistory, UiOverlays, UiScreen};
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_tab_button, monospace_quake_colored,
};

use super::devtools::{render_dev_tools_window, render_netgraph_window, render_shader_overlay_hud};
use super::{
    BASE_FONT_SIZE, ConsoleState, DEFAULT_CONSOLE_HEIGHT, DEFAULT_NOTIFY_TIME,
    DEFAULT_NUM_NOTIFIES, DEFAULT_OPEN_SPEED, MAX_NOTIFY_LINES, parse_console_background,
    toggle_console,
};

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

#[derive(PartialEq, Eq)]
struct OverlaysMutationKey {
    show_limbo: bool,
    show_join_flow: bool,
    show_scoreboard: bool,
    show_console: bool,
    show_settings: bool,
    show_netgraph: bool,
    show_dev_tools: bool,
    show_chat_input: bool,
    chat_channel: crate::ui::state::ChatChannel,
}

impl OverlaysMutationKey {
    fn from_state(o: &UiOverlays) -> Self {
        Self {
            show_limbo: o.show_limbo,
            show_join_flow: o.show_join_flow,
            show_scoreboard: o.show_scoreboard,
            show_console: o.show_console,
            show_settings: o.show_settings,
            show_netgraph: o.show_netgraph,
            show_dev_tools: o.show_dev_tools,
            show_chat_input: o.show_chat_input,
            chat_channel: o.chat_channel,
        }
    }
}

#[derive(PartialEq, Eq)]
struct ConsoleUiMutationKey {
    generation: u64,
    scroll_offset: usize,
    input_line: String,
    focus_input_next_frame: bool,
    history_index: Option<usize>,
    history_len: usize,
    completion_index: Option<usize>,
    completion_candidates_len: usize,
}

impl ConsoleUiMutationKey {
    fn from_state(c: &ConsoleState) -> Self {
        Self {
            generation: c.generation(),
            scroll_offset: c.scroll_offset,
            input_line: c.input_line.clone(),
            focus_input_next_frame: c.focus_input_next_frame,
            history_index: c.history_index,
            history_len: c.history.len(),
            completion_index: c.completion_index,
            completion_candidates_len: c.completion_candidates.len(),
        }
    }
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
        let console_before = ConsoleUiMutationKey::from_state(&console);
        let overlays_before = OverlaysMutationKey::from_state(&overlays);
        let console_mut = console.bypass_change_detection();
        let overlays_mut = overlays.bypass_change_detection();
        render_dropdown_console(
            ctx,
            console_mut,
            overlays_mut,
            &view,
            &completion,
            clipboard.as_deref_mut(),
            &mut cmd_writer,
        );
        if ConsoleUiMutationKey::from_state(console_mut) != console_before {
            console.set_changed();
        }
        if OverlaysMutationKey::from_state(overlays_mut) != overlays_before {
            overlays.set_changed();
        }
    }

    if overlays.show_netgraph {
        let mut show_netgraph = overlays.show_netgraph;
        render_netgraph_window(ctx, &netgraph, &mut show_netgraph);
        if show_netgraph != overlays.show_netgraph {
            overlays.show_netgraph = show_netgraph;
        }
    }

    if overlays.show_dev_tools {
        let gen_before = cvars.0.generation();
        let mut show_dev_tools = overlays.show_dev_tools;
        render_dev_tools_window(
            ctx,
            &mut devtools,
            &mut cvars.bypass_change_detection().0,
            crosshair_shader.as_deref(),
            &mut show_dev_tools,
            &mut dev_matched,
        );
        if show_dev_tools != overlays.show_dev_tools {
            overlays.show_dev_tools = show_dev_tools;
        }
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
                            if et_cancel_button(ui, &tr("CLOSE (~)"), egui::vec2(78.0, 20.0))
                                .clicked()
                            {
                                overlays.show_console = false;
                            }
                            let dev_label = if overlays.show_dev_tools {
                                tr("DEV TOOLS: ON")
                            } else {
                                tr("DEV TOOLS")
                            };
                            if et_tab_button(
                                ui,
                                &dev_label,
                                overlays.show_dev_tools,
                                egui::vec2(104.0, 20.0),
                            )
                            .clicked()
                            {
                                overlays.show_dev_tools = !overlays.show_dev_tools;
                            }
                            let net_label = if overlays.show_netgraph {
                                tr("NETGRAPH: ON")
                            } else {
                                tr("NETGRAPH")
                            };
                            if et_tab_button(
                                ui,
                                &net_label,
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
                            tr("Chat, or /command (Tab to complete)...")
                        } else {
                            tr("Enter command or cvar (Tab to complete)...")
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
                        if submit_enter
                            || et_button(ui, &tr("RUN"), egui::vec2(54.0, 20.0)).clicked()
                        {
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
