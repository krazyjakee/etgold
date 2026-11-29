//! Interactive tactical controller schematic, live response-curve visualizer, and controller
//! configuration panel for the ETGold Options window.
//!
//! All controls perform live two-way sync with [`CvarRegistry`], [`InputSettings`], and
//! [`KeyBindTable`] while leaving keyboard and mouse bindings untouched.

use bevy_egui::egui::{self, Color32, CornerRadius, FontId, Pos2, Rect, Stroke, StrokeKind, Vec2};
use etgold_cvar::CvarRegistry;

use crate::input::movement::{JOY_AXIS_MAX, JOY_OUTER_BOOST_START, response_curve_sample};
use crate::input::{
    ControllerButtonPreset, ControllerGlyphStyle, ControllerRumbleQueue, GamepadTelemetry,
    InputKey, InputSettings, KeyBindTable, PadKey, StickLayout, apply_controller_button_preset,
    apply_stick_layout, friendly_action_label,
};
use crate::ui::settings::KEYBIND_CATEGORIES;
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_primary_button, et_subwindow,
    et_subwindow_with_header,
};

/// UI-only transient interaction state for the Controller tab.
#[derive(Debug, Clone, Default)]
pub struct ControllerUiState {
    /// Currently selected button on the visual controller schematic for inspection/remapping.
    pub selected_pad_key: Option<PadKey>,
    /// Currently hovered button (synced between schematic, callouts, and binding rows).
    pub hovered_pad_key: Option<PadKey>,
    /// Command currently waiting for the user to press a physical controller button.
    pub listening_pad_command: Option<String>,
    /// Whether clicking "Bind to Selected Button" is waiting for a physical press to pick a button.
    pub listening_for_select: bool,
}

impl ControllerUiState {
    /// Returns `true` if any remap listener is active.
    #[must_use]
    pub const fn is_listening(&self) -> bool {
        self.listening_pad_command.is_some() || self.listening_for_select
    }

    /// Cancels all active remap listeners.
    pub fn cancel_listening(&mut self) {
        self.listening_pad_command = None;
        self.listening_for_select = false;
    }
}

/// Baseline `j_yaw` / `j_pitch` magnitude corresponding to intuitive sensitivity `1.0` (~720°/s * 0.022).
/// At `0.022`, full stick turns at `0.022 * 32767 = 720.8 deg/s`; we scale `1.0` sensitivity to `0.008`
/// (~262 deg/s, comfortable modern FPS speed) while allowing `0.2..=4.0` (`~52..1050 deg/s`).
const BASE_LOOK_J_SCALE: f32 = 0.008;

/// Recessed dark slate surface matching W:ET tactical panels (`#111511`).
const SCHEMATIC_BG: Color32 = Color32::from_rgb(0x11, 0x15, 0x11);
/// Subtle recessed inset strip fill (`#151a15`).
const STRIP_BG: Color32 = Color32::from_rgb(0x15, 0x1a, 0x15);

/// Converts stored `j_yaw` / `j_pitch` magnitude into an intuitive `0.2..=4.0` slider value.
#[must_use]
pub fn j_to_look_sens(j_val: f32) -> f32 {
    (j_val.abs() / BASE_LOOK_J_SCALE).clamp(0.2, 4.0)
}

/// Converts intuitive `0.2..=4.0` look sensitivity + inversion flag back to `j_yaw` / `j_pitch`.
#[must_use]
pub fn look_sens_to_j(sens: f32, negative: bool) -> f32 {
    let mag = sens.clamp(0.2, 4.0) * BASE_LOOK_J_SCALE;
    if negative { -mag } else { mag }
}

/// Renders the full **CONTROLS > CONTROLLER** Options page.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn render_controller_tab(
    ui: &mut egui::Ui,
    ui_state: &mut ControllerUiState,
    input: &mut InputSettings,
    binds: &mut KeyBindTable,
    cvars: &mut CvarRegistry,
    telemetry: &GamepadTelemetry,
    rumble_queue: Option<&mut ControllerRumbleQueue>,
) {
    let glyph_pref = ControllerGlyphStyle::from_cvar(input.joy.glyph_style);
    let active_glyph = telemetry.effective_glyph_style(glyph_pref);

    // 1. Device status & quick configuration.
    render_device_header_section(ui, input, cvars, telemetry, glyph_pref, active_glyph);
    ui.add_space(6.0);

    // 2. Tactical Controller Schematic & Selected Control Inspector.
    render_visual_controller_section(ui, ui_state, input, binds, telemetry, active_glyph);
    ui.add_space(6.0);

    // 3. Button Presets & Stick Layout.
    render_presets_section(ui, ui_state, input, binds, cvars);
    ui.add_space(6.0);

    // 4. Aim Sensitivity, Response Curve & Live Curve Visualizer.
    render_aim_and_curve_section(ui, input, cvars, telemetry);
    ui.add_space(6.0);

    // 5. Deadzones, Triggers & Vibration / Haptics.
    render_deadzones_and_rumble_section(ui, input, cvars, telemetry, rumble_queue);
    ui.add_space(6.0);

    // 6. Full Controller Action Bindings table (synced with controller schematic).
    render_controller_bindings_section(ui, ui_state, binds, active_glyph);
    ui.add_space(6.0);

    // 7. Collapsible Advanced Axis Mapping (`j_*_axis`, `j_forward`, `j_side`, `j_up`).
    render_advanced_axes_section(ui, input, cvars);
}

fn render_device_header_section(
    ui: &mut egui::Ui,
    input: &mut InputSettings,
    cvars: &mut CvarRegistry,
    telemetry: &GamepadTelemetry,
    glyph_pref: ControllerGlyphStyle,
    active_glyph: ControllerGlyphStyle,
) {
    let joy_enabled = input.joy.enabled;
    et_subwindow_with_header(
        ui,
        "CONTROLLER DEVICE",
        |ui| {
            let (pip_color, status_text) = if !joy_enabled {
                (egui_colors::TEXT_MUTED, "DISABLED")
            } else if telemetry.active_info().is_some() {
                (egui_colors::ACCENT_COMPATIBLE, "CONNECTED")
            } else {
                (egui_colors::ACCENT_GOLD, "NO DEVICE DETECTED")
            };
            ui.label(
                egui::RichText::new(status_text)
                    .monospace()
                    .size(10.5)
                    .strong()
                    .color(pip_color),
            );
            let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
            let pip_rect = Rect::from_center_size(rect.center(), Vec2::splat(7.0));
            ui.painter()
                .rect_filled(pip_rect, CornerRadius::ZERO, pip_color);
            ui.painter().rect_stroke(
                pip_rect,
                CornerRadius::ZERO,
                Stroke::new(1.0, egui_colors::ET_BUTTON_BORDER),
                StrokeKind::Inside,
            );
        },
        |ui| {
            let combo_w = (ui.available_width() - 210.0).clamp(160.0, 270.0);
            egui::Grid::new("controller_device_grid")
                .num_columns(2)
                .spacing([18.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Enable Controller").on_hover_text(
                        "in_joystick: enable plug-and-play USB / Bluetooth gamepads.",
                    );
                    if ui
                        .checkbox(&mut input.joy.enabled, "Enabled (Plug-and-Play)")
                        .changed()
                    {
                        let _ = cvars.set_bool("in_joystick", input.joy.enabled);
                    }
                    ui.end_row();

                    ui.label("Active Device").on_hover_text(
                        "in_joystickNo: selects which connected controller is active.",
                    );
                    let selected_device_text = telemetry
                        .active_info()
                        .map(|info| {
                            format!(
                                "[{}] {} ({})",
                                info.index,
                                info.name,
                                info.detected_style.label()
                            )
                        })
                        .unwrap_or_else(|| {
                            if telemetry.connected.is_empty() {
                                "None detected (connect USB / Bluetooth)".to_owned()
                            } else {
                                format!("Device #{}", input.joy.device)
                            }
                        });
                    egui::ComboBox::from_id_salt("controller_device_combo")
                        .selected_text(selected_device_text)
                        .width(combo_w)
                        .show_ui(ui, |ui| {
                            if telemetry.connected.is_empty() {
                                ui.label(
                                    egui::RichText::new("No controllers connected")
                                        .color(egui_colors::TEXT_MUTED),
                                );
                            }
                            for dev in &telemetry.connected {
                                let label = format!(
                                    "[{}] {} ({})",
                                    dev.index,
                                    dev.name,
                                    dev.detected_style.label()
                                );
                                if ui
                                    .selectable_label(input.joy.device == dev.index, label)
                                    .clicked()
                                {
                                    input.joy.device = dev.index;
                                    let _ = cvars.set_i32("in_joystickNo", dev.index as i32);
                                }
                            }
                        });
                    ui.end_row();

                    ui.label("Button Prompt Style").on_hover_text(
                        "in_joyGlyphStyle: Auto, Xbox / XInput, PlayStation, or Nintendo.",
                    );
                    let style_label = if glyph_pref == ControllerGlyphStyle::Auto {
                        format!("Auto ({})", active_glyph.label())
                    } else {
                        glyph_pref.label().to_owned()
                    };
                    egui::ComboBox::from_id_salt("controller_glyph_combo")
                        .selected_text(style_label)
                        .width(combo_w.min(220.0))
                        .show_ui(ui, |ui| {
                            for style in ControllerGlyphStyle::ALL {
                                if ui
                                    .selectable_label(glyph_pref == style, style.label())
                                    .clicked()
                                {
                                    input.joy.glyph_style = style.to_cvar();
                                    let _ = cvars.set_i32("in_joyGlyphStyle", style.to_cvar());
                                }
                            }
                        });
                    ui.end_row();

                    ui.label("Analog Sticks")
                        .on_hover_text(
                            "in_joystickUseAnalog: smooth proportional stick movement & aiming.",
                        );
                    if ui
                        .checkbox(&mut input.joy.use_analog, "Proportional Movement & Aim")
                        .changed()
                    {
                        let _ = cvars.set_bool("in_joystickUseAnalog", input.joy.use_analog);
                    }
                    ui.end_row();
                });
        },
    );
}

fn render_visual_controller_section(
    ui: &mut egui::Ui,
    ui_state: &mut ControllerUiState,
    input: &InputSettings,
    binds: &mut KeyBindTable,
    telemetry: &GamepadTelemetry,
    glyph: ControllerGlyphStyle,
) {
    let stick_layout = StickLayout::detect(&input.joy);
    let ls_caption = stick_layout.map_or("Custom", StickLayout::left_stick_caption);
    let rs_caption = stick_layout.map_or("Custom", StickLayout::right_stick_caption);

    et_subwindow_with_header(
        ui,
        "CONTROLLER LAYOUT",
        |ui| {
            let hint = if telemetry.active_entity.is_some() {
                "LIVE • CLICK CONTROL TO BIND"
            } else {
                "CLICK CONTROL TO BIND"
            };
            ui.label(
                egui::RichText::new(hint)
                    .monospace()
                    .size(10.0)
                    .color(egui_colors::TEXT_MUTED),
            );
        },
        |ui| {
            let canvas_w = ui.available_width().max(320.0);
            let canvas_h = 264.0;
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(canvas_w, canvas_h), egui::Sense::hover());

            paint_visual_controller(ui, rect, ui_state, input, binds, telemetry, glyph);

            ui.add_space(5.0);

            // Recessed live telemetry + stick assignment strip.
            render_telemetry_strip(ui, input, telemetry, ls_caption, rs_caption);

            ui.add_space(5.0);

            // Selected control quick-bind inspector.
            render_selected_control_inspector(ui, ui_state, binds, glyph);
        },
    );
}

/// Interactive face-button node on the controller schematic.
#[derive(Clone, Copy)]
struct PadNode {
    key: PadKey,
    pos: Pos2,
    radius: f32,
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn paint_visual_controller(
    ui: &mut egui::Ui,
    rect: Rect,
    ui_state: &mut ControllerUiState,
    input: &InputSettings,
    binds: &KeyBindTable,
    telemetry: &GamepadTelemetry,
    glyph: ControllerGlyphStyle,
) {
    let painter = ui.painter_at(rect);

    // Crisp recessed tactical blueprint background (`CornerRadius::ZERO`).
    painter.rect_filled(rect, CornerRadius::ZERO, SCHEMATIC_BG);
    painter.rect_stroke(
        rect,
        CornerRadius::ZERO,
        Stroke::new(1.0, egui_colors::ET_BORDER),
        StrokeKind::Inside,
    );
    let grid_col = Color32::from_rgba_unmultiplied(92, 108, 92, 16);
    let step = 24.0;
    let mut gx = rect.left() + step;
    while gx < rect.right() {
        painter.line_segment(
            [Pos2::new(gx, rect.top() + 1.0), Pos2::new(gx, rect.bottom() - 1.0)],
            Stroke::new(1.0, grid_col),
        );
        gx += step;
    }
    let mut gy = rect.top() + step;
    while gy < rect.bottom() {
        painter.line_segment(
            [Pos2::new(rect.left() + 1.0, gy), Pos2::new(rect.right() - 1.0, gy)],
            Stroke::new(1.0, grid_col),
        );
        gy += step;
    }

    // Center gamepad coordinate space (`cx`, `cy`, `s` = scale).
    let callout_w = (rect.width() * 0.275).clamp(112.0, 174.0);
    let center_rect = Rect::from_min_max(
        Pos2::new(rect.left() + callout_w, rect.top()),
        Pos2::new(rect.right() - callout_w, rect.bottom()),
    );
    let cx = center_rect.center().x;
    let cy = center_rect.center().y + 12.0;
    let s = (center_rect.width() / 276.0)
        .min(center_rect.height() / 224.0)
        .clamp(0.72, 1.12);
    let pt = |dx: f32, dy: f32| Pos2::new(cx + dx * s, cy + dy * s);

    // Key anchor positions on the gamepad body.
    let lt_rect = Rect::from_center_size(pt(-74.0, -94.0), Vec2::new(56.0 * s, 17.0 * s));
    let rt_rect = Rect::from_center_size(pt(74.0, -94.0), Vec2::new(56.0 * s, 17.0 * s));
    let lb_rect = Rect::from_center_size(pt(-74.0, -72.0), Vec2::new(62.0 * s, 15.0 * s));
    let rb_rect = Rect::from_center_size(pt(74.0, -72.0), Vec2::new(62.0 * s, 15.0 * s));

    let ls_center = pt(-70.0, -14.0);
    let ls_radius = 24.0 * s;
    let rs_center = pt(34.0, 32.0);
    let rs_radius = 24.0 * s;

    let dpad_center = pt(-34.0, 32.0);
    let dpad_arm = 13.5 * s;
    let dpad_thick = 11.0 * s;

    let face_center = pt(72.0, -14.0);
    let face_spread = 19.5 * s;
    let face_r = 9.0 * s;

    let back_pos = pt(-21.0, -24.0);
    let guide_pos = pt(0.0, -34.0);
    let start_pos = pt(21.0, -24.0);

    let dpad_up_pos = dpad_center + Vec2::new(0.0, -dpad_arm);
    let dpad_down_pos = dpad_center + Vec2::new(0.0, dpad_arm);
    let dpad_left_pos = dpad_center + Vec2::new(-dpad_arm, 0.0);
    let dpad_right_pos = dpad_center + Vec2::new(dpad_arm, 0.0);

    let face_y_pos = face_center + Vec2::new(0.0, -face_spread);
    let face_a_pos = face_center + Vec2::new(0.0, face_spread);
    let face_x_pos = face_center + Vec2::new(-face_spread, 0.0);
    let face_b_pos = face_center + Vec2::new(face_spread, 0.0);

    let mut new_hover: Option<PadKey> = None;
    let mut clicked_key: Option<PadKey> = None;

    // ------------------------------------------------------------------
    // 1. Tactical angular controller chassis silhouette
    // ------------------------------------------------------------------
    let body_pts = [
        pt(-92.0, -56.0),
        pt(-54.0, -62.0),
        pt(-22.0, -58.0),
        pt(22.0, -58.0),
        pt(54.0, -62.0),
        pt(92.0, -56.0),
        pt(112.0, -32.0),
        pt(122.0, 12.0),
        pt(124.0, 54.0),
        pt(114.0, 82.0),
        pt(94.0, 88.0),
        pt(74.0, 78.0),
        pt(58.0, 52.0),
        pt(34.0, 56.0),
        pt(-34.0, 56.0),
        pt(-58.0, 52.0),
        pt(-74.0, 78.0),
        pt(-94.0, 88.0),
        pt(-114.0, 82.0),
        pt(-124.0, 54.0),
        pt(-122.0, 12.0),
        pt(-112.0, -32.0),
    ];
    let shadow_pts: Vec<Pos2> = body_pts
        .iter()
        .map(|p| *p + Vec2::new(0.0, 4.0 * s))
        .collect();
    painter.add(egui::Shape::convex_polygon(
        shadow_pts,
        Color32::from_rgba_unmultiplied(0, 0, 0, 110),
        Stroke::NONE,
    ));

    let chassis_fill = Color32::from_rgb(0x1f, 0x25, 0x1f);
    let chassis_inner = Color32::from_rgb(0x17, 0x1c, 0x17);
    let chassis_stroke = Stroke::new(1.2, egui_colors::ET_BORDER);

    let left_grip = vec![
        pt(-94.0, -54.0),
        pt(-44.0, -58.0),
        pt(-44.0, 50.0),
        pt(-74.0, 78.0),
        pt(-94.0, 88.0),
        pt(-114.0, 82.0),
        pt(-124.0, 54.0),
        pt(-122.0, 12.0),
        pt(-112.0, -32.0),
    ];
    let right_grip = vec![
        pt(44.0, -58.0),
        pt(94.0, -54.0),
        pt(112.0, -32.0),
        pt(122.0, 12.0),
        pt(124.0, 54.0),
        pt(114.0, 82.0),
        pt(94.0, 88.0),
        pt(74.0, 78.0),
        pt(44.0, 50.0),
    ];
    let center_bridge = vec![
        pt(-54.0, -60.0),
        pt(54.0, -60.0),
        pt(58.0, 52.0),
        pt(-58.0, 52.0),
    ];
    painter.add(egui::Shape::convex_polygon(
        left_grip,
        chassis_fill,
        Stroke::NONE,
    ));
    painter.add(egui::Shape::convex_polygon(
        right_grip,
        chassis_fill,
        Stroke::NONE,
    ));
    painter.add(egui::Shape::convex_polygon(
        center_bridge,
        chassis_fill,
        Stroke::NONE,
    ));

    // Sharp recessed face plate (`CornerRadius::ZERO`).
    let inner_plate = Rect::from_center_size(pt(0.0, -2.0), Vec2::new(182.0 * s, 92.0 * s));
    painter.rect_filled(inner_plate, CornerRadius::ZERO, chassis_inner);
    painter.rect_stroke(
        inner_plate,
        CornerRadius::ZERO,
        Stroke::new(1.0, egui_colors::BORDER_GUNMETAL),
        StrokeKind::Inside,
    );

    // Outer tactical silhouette stroke.
    painter.add(egui::Shape::closed_line(body_pts.to_vec(), chassis_stroke));

    // Grip knurling lines.
    for side in [-1.0_f32, 1.0_f32] {
        for i in 0..3 {
            let y = 40.0 + i as f32 * 8.5;
            painter.line_segment(
                [pt(side * 100.0, y), pt(side * 114.0, y - 3.0)],
                Stroke::new(1.0, egui_colors::BORDER_GUNMETAL),
            );
        }
    }

    let state_colors =
        |key: PadKey, is_hovered: bool, is_selected: bool, is_pressed: bool| -> (Color32, Stroke) {
            if is_pressed {
                (
                    Color32::from_rgba_unmultiplied(0x4e, 0xa6, 0x4e, 210),
                    Stroke::new(1.5, egui_colors::ACCENT_GOLD),
                )
            } else if is_selected {
                (
                    Color32::from_rgba_unmultiplied(0xd8, 0xae, 0x48, 60),
                    Stroke::new(1.5, egui_colors::ACCENT_GOLD),
                )
            } else if is_hovered {
                (
                    egui_colors::ET_BUTTON_HOVER,
                    Stroke::new(1.2, egui_colors::ACCENT_GOLD),
                )
            } else if binds.get(InputKey::Pad(key)).is_some() {
                (
                    Color32::from_rgb(0x2a, 0x31, 0x2b),
                    Stroke::new(1.0, egui_colors::ET_BORDER),
                )
            } else {
                (
                    Color32::from_rgb(0x1c, 0x20, 0x1c),
                    Stroke::new(1.0, egui_colors::BORDER_GUNMETAL),
                )
            }
        };

    // ------------------------------------------------------------------
    // 2. Sharp Analog Triggers (LT / RT) with live pull bar & threshold tick
    // ------------------------------------------------------------------
    for (idx, (key, trect)) in [
        (PadKey::LeftTrigger, lt_rect),
        (PadKey::RightTrigger, rt_rect),
    ]
    .into_iter()
    .enumerate()
    {
        let resp = ui.interact(
            trect,
            ui.id().with(("vpad_trig", key)),
            egui::Sense::click(),
        );
        let hov = resp.hovered() || ui_state.hovered_pad_key == Some(key);
        if resp.hovered() {
            new_hover = Some(key);
        }
        if resp.clicked() {
            clicked_key = Some(key);
        }
        let sel = ui_state.selected_pad_key == Some(key);
        let pressed = telemetry.is_pressed(key);
        let pull = telemetry.raw_triggers[idx].clamp(0.0, 1.0);
        let (fill, stroke) = state_colors(key, hov, sel, pressed);

        painter.rect_filled(trect, CornerRadius::ZERO, fill);
        if pull > 0.01 {
            let fill_w = trect.width() * pull;
            let fill_rect = if idx == 0 {
                Rect::from_min_size(trect.min, Vec2::new(fill_w, trect.height()))
            } else {
                Rect::from_min_size(
                    Pos2::new(trect.right() - fill_w, trect.top()),
                    Vec2::new(fill_w, trect.height()),
                )
            };
            let bar_col = if pressed {
                egui_colors::ACCENT_COMPATIBLE
            } else {
                egui_colors::ACCENT_GOLD
            };
            painter.rect_filled(fill_rect, CornerRadius::ZERO, bar_col);
        }
        let thr = input.joy.trigger_threshold.clamp(0.02, 0.95);
        let tick_x = if idx == 0 {
            trect.left() + trect.width() * thr
        } else {
            trect.right() - trect.width() * thr
        };
        painter.line_segment(
            [
                Pos2::new(tick_x, trect.top() + 1.0),
                Pos2::new(tick_x, trect.bottom() - 1.0),
            ],
            Stroke::new(1.2, egui_colors::ACCENT_CRIMSON),
        );
        painter.rect_stroke(trect, CornerRadius::ZERO, stroke, StrokeKind::Inside);
        painter.text(
            trect.center(),
            egui::Align2::CENTER_CENTER,
            glyph.short_label(key),
            FontId::monospace(10.0 * s),
            egui_colors::ET_TEXT_HOVER,
        );
    }

    // ------------------------------------------------------------------
    // 3. Sharp Shoulder Bumpers (LB / RB)
    // ------------------------------------------------------------------
    for (key, brect) in [
        (PadKey::LeftShoulder, lb_rect),
        (PadKey::RightShoulder, rb_rect),
    ] {
        let resp = ui.interact(brect, ui.id().with(("vpad_bmp", key)), egui::Sense::click());
        let hov = resp.hovered() || ui_state.hovered_pad_key == Some(key);
        if resp.hovered() {
            new_hover = Some(key);
        }
        if resp.clicked() {
            clicked_key = Some(key);
        }
        let sel = ui_state.selected_pad_key == Some(key);
        let pressed = telemetry.is_pressed(key);
        let (fill, stroke) = state_colors(key, hov, sel, pressed);
        painter.rect_filled(brect, CornerRadius::ZERO, fill);
        painter.rect_stroke(brect, CornerRadius::ZERO, stroke, StrokeKind::Inside);
        painter.text(
            brect.center(),
            egui::Align2::CENTER_CENTER,
            glyph.short_label(key),
            FontId::monospace(10.0 * s),
            egui_colors::ET_TEXT_HOVER,
        );
    }

    // ------------------------------------------------------------------
    // 4. Left & Right Analog Sticks (deadzone, boost ring & live thumbcap)
    // ------------------------------------------------------------------
    let left_is_look = matches!(input.joy.yaw_axis, 0 | 1) || matches!(input.joy.pitch_axis, 0 | 1);
    let right_is_look =
        matches!(input.joy.yaw_axis, 2 | 3) || matches!(input.joy.pitch_axis, 2 | 3);

    for (click_key, center, radius, deadzone, is_look, raw, processed) in [
        (
            PadKey::LeftStickClick,
            ls_center,
            ls_radius,
            input.joy.left_deadzone,
            left_is_look,
            telemetry.raw_left_stick,
            telemetry.processed_left_stick,
        ),
        (
            PadKey::RightStickClick,
            rs_center,
            rs_radius,
            input.joy.right_deadzone,
            right_is_look,
            telemetry.raw_right_stick,
            telemetry.processed_right_stick,
        ),
    ] {
        let stick_rect = Rect::from_center_size(center, Vec2::splat(radius * 2.1));
        let resp = ui.interact(
            stick_rect,
            ui.id().with(("vpad_stick", click_key)),
            egui::Sense::click(),
        );
        let hov = resp.hovered() || ui_state.hovered_pad_key == Some(click_key);
        if resp.hovered() {
            new_hover = Some(click_key);
        }
        if resp.clicked() {
            clicked_key = Some(click_key);
        }
        let sel = ui_state.selected_pad_key == Some(click_key);
        let clicked_now = telemetry.is_pressed(click_key);

        painter.circle_filled(center, radius, egui_colors::ET_FLAP_BG);
        let cross_col = Color32::from_rgba_unmultiplied(120, 134, 118, 48);
        painter.line_segment(
            [
                center - Vec2::new(radius * 0.85, 0.0),
                center + Vec2::new(radius * 0.85, 0.0),
            ],
            Stroke::new(1.0, cross_col),
        );
        painter.line_segment(
            [
                center - Vec2::new(0.0, radius * 0.85),
                center + Vec2::new(0.0, radius * 0.85),
            ],
            Stroke::new(1.0, cross_col),
        );

        if is_look && input.joy.turn_accel > 1.01 {
            let dz = deadzone.clamp(0.0, 0.6);
            let boost_r = radius * (dz + (1.0 - dz) * JOY_OUTER_BOOST_START);
            painter.circle_stroke(
                center,
                boost_r,
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(0xd8, 0xae, 0x48, 72)),
            );
        }

        let dz_r = (radius * deadzone.clamp(0.0, 0.6)).max(1.5);
        painter.circle_filled(
            center,
            dz_r,
            Color32::from_rgba_unmultiplied(0xb8, 0x22, 0x1e, 38),
        );
        painter.circle_stroke(
            center,
            dz_r,
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(0xb8, 0x44, 0x3a, 110)),
        );

        let ring_stroke = if clicked_now {
            Stroke::new(1.8, egui_colors::ACCENT_COMPATIBLE)
        } else if sel || hov {
            Stroke::new(1.5, egui_colors::ACCENT_GOLD)
        } else {
            Stroke::new(1.0, egui_colors::ET_BORDER)
        };
        painter.circle_stroke(center, radius, ring_stroke);

        let raw_vec = Vec2::new(raw[0], raw[1]);
        let raw_clamped = if raw_vec.length() > 1.0 {
            raw_vec.normalized()
        } else {
            raw_vec
        };
        let raw_pos = center + raw_clamped * (radius * 0.82);
        if raw_vec.length() > 0.02 {
            painter.circle_filled(
                raw_pos,
                3.0 * s,
                Color32::from_rgba_unmultiplied(180, 185, 175, 120),
            );
        }

        let proc_vec = Vec2::new(processed[0], processed[1]);
        let proc_clamped = if proc_vec.length() > 1.0 {
            proc_vec.normalized()
        } else {
            proc_vec
        };
        let thumb_pos = center + proc_clamped * (radius * 0.72);
        if proc_vec.length() > 0.01 {
            painter.line_segment(
                [center, thumb_pos],
                Stroke::new(1.6, egui_colors::ACCENT_GOLD),
            );
        }
        let cap_fill = if clicked_now {
            egui_colors::ACCENT_COMPATIBLE
        } else if proc_vec.length() > 0.02 {
            Color32::from_rgb(0x44, 0x52, 0x41)
        } else {
            Color32::from_rgb(0x28, 0x2f, 0x29)
        };
        let cap_stroke = if sel || hov || proc_vec.length() > 0.02 {
            Stroke::new(1.2, egui_colors::ACCENT_GOLD)
        } else {
            Stroke::new(1.0, egui_colors::ET_BORDER)
        };
        painter.circle_filled(thumb_pos, 9.0 * s, cap_fill);
        painter.circle_stroke(thumb_pos, 9.0 * s, cap_stroke);
        painter.text(
            thumb_pos,
            egui::Align2::CENTER_CENTER,
            glyph.short_label(click_key),
            FontId::monospace(8.5 * s),
            egui_colors::ET_TEXT_HOVER,
        );
    }

    // ------------------------------------------------------------------
    // 5. Sharp 4-Way D-Pad
    // ------------------------------------------------------------------
    let dpad_well = Rect::from_center_size(dpad_center, Vec2::splat((dpad_arm + 6.0 * s) * 2.0));
    painter.rect_filled(dpad_well, CornerRadius::ZERO, egui_colors::ET_FLAP_BG);
    painter.rect_stroke(
        dpad_well,
        CornerRadius::ZERO,
        Stroke::new(1.0, egui_colors::BORDER_GUNMETAL),
        StrokeKind::Inside,
    );
    painter.rect_filled(
        Rect::from_center_size(dpad_center, Vec2::splat(dpad_thick)),
        CornerRadius::ZERO,
        Color32::from_rgb(0x23, 0x29, 0x23),
    );
    for (key, pos, size, arrow) in [
        (
            PadKey::DpadUp,
            dpad_up_pos,
            Vec2::new(dpad_thick, dpad_arm),
            "^",
        ),
        (
            PadKey::DpadDown,
            dpad_down_pos,
            Vec2::new(dpad_thick, dpad_arm),
            "v",
        ),
        (
            PadKey::DpadLeft,
            dpad_left_pos,
            Vec2::new(dpad_arm, dpad_thick),
            "<",
        ),
        (
            PadKey::DpadRight,
            dpad_right_pos,
            Vec2::new(dpad_arm, dpad_thick),
            ">",
        ),
    ] {
        let arm_rect = Rect::from_center_size(pos, size);
        let resp = ui.interact(
            arm_rect,
            ui.id().with(("vpad_dpad", key)),
            egui::Sense::click(),
        );
        let hov = resp.hovered() || ui_state.hovered_pad_key == Some(key);
        if resp.hovered() {
            new_hover = Some(key);
        }
        if resp.clicked() {
            clicked_key = Some(key);
        }
        let sel = ui_state.selected_pad_key == Some(key);
        let pressed = telemetry.is_pressed(key);
        let (fill, stroke) = state_colors(key, hov, sel, pressed);
        painter.rect_filled(arm_rect, CornerRadius::ZERO, fill);
        painter.rect_stroke(arm_rect, CornerRadius::ZERO, stroke, StrokeKind::Inside);
        painter.text(
            pos,
            egui::Align2::CENTER_CENTER,
            arrow,
            FontId::monospace(9.5 * s),
            egui_colors::ET_TEXT_HOVER,
        );
    }

    // ------------------------------------------------------------------
    // 6. Center System Buttons (Back / Guide / Start — sharp tactical tiles)
    // ------------------------------------------------------------------
    for (key, pos, size, tiny) in [
        (PadKey::Back, back_pos, Vec2::new(22.0 * s, 12.0 * s), "<>"),
        (PadKey::Start, start_pos, Vec2::new(22.0 * s, 12.0 * s), "="),
    ] {
        let brect = Rect::from_center_size(pos, size);
        let resp = ui.interact(brect, ui.id().with(("vpad_sys", key)), egui::Sense::click());
        let hov = resp.hovered() || ui_state.hovered_pad_key == Some(key);
        if resp.hovered() {
            new_hover = Some(key);
        }
        if resp.clicked() {
            clicked_key = Some(key);
        }
        let sel = ui_state.selected_pad_key == Some(key);
        let pressed = telemetry.is_pressed(key);
        let (fill, stroke) = state_colors(key, hov, sel, pressed);
        painter.rect_filled(brect, CornerRadius::ZERO, fill);
        painter.rect_stroke(brect, CornerRadius::ZERO, stroke, StrokeKind::Inside);
        painter.text(
            pos,
            egui::Align2::CENTER_CENTER,
            tiny,
            FontId::monospace(8.5 * s),
            egui_colors::ET_TEXT_HOVER,
        );
    }

    // Guide / Home square tactical badge.
    {
        let key = PadKey::Guide;
        let grect = Rect::from_center_size(guide_pos, Vec2::splat(16.0 * s));
        let resp = ui.interact(grect, ui.id().with("vpad_guide"), egui::Sense::click());
        let hov = resp.hovered() || ui_state.hovered_pad_key == Some(key);
        if resp.hovered() {
            new_hover = Some(key);
        }
        if resp.clicked() {
            clicked_key = Some(key);
        }
        let sel = ui_state.selected_pad_key == Some(key);
        let pressed = telemetry.is_pressed(key);
        let (fill, _) = state_colors(key, hov, sel, pressed);
        painter.rect_filled(grect, CornerRadius::ZERO, fill);
        painter.rect_stroke(
            grect,
            CornerRadius::ZERO,
            Stroke::new(
                if sel || hov || pressed { 1.5 } else { 1.0 },
                if sel || hov {
                    egui_colors::ACCENT_GOLD
                } else {
                    egui_colors::ET_BORDER
                },
            ),
            StrokeKind::Inside,
        );
        painter.text(
            guide_pos,
            egui::Align2::CENTER_CENTER,
            "ET",
            FontId::monospace(7.5 * s),
            if sel || hov {
                egui_colors::ACCENT_GOLD
            } else {
                egui_colors::ET_TEXT_HEADER
            },
        );
    }

    // ------------------------------------------------------------------
    // 7. Face Buttons (restrained tactical discs with muted glyph ring)
    // ------------------------------------------------------------------
    let face_nodes = [
        PadNode {
            key: PadKey::Y,
            pos: face_y_pos,
            radius: face_r,
        },
        PadNode {
            key: PadKey::B,
            pos: face_b_pos,
            radius: face_r,
        },
        PadNode {
            key: PadKey::A,
            pos: face_a_pos,
            radius: face_r,
        },
        PadNode {
            key: PadKey::X,
            pos: face_x_pos,
            radius: face_r,
        },
    ];
    for node in face_nodes {
        let frect = Rect::from_center_size(node.pos, Vec2::splat(node.radius * 2.2));
        let resp = ui.interact(
            frect,
            ui.id().with(("vpad_face", node.key)),
            egui::Sense::click(),
        );
        let hov = resp.hovered() || ui_state.hovered_pad_key == Some(node.key);
        if resp.hovered() {
            new_hover = Some(node.key);
        }
        if resp.clicked() {
            clicked_key = Some(node.key);
        }
        let sel = ui_state.selected_pad_key == Some(node.key);
        let pressed = telemetry.is_pressed(node.key);
        let accent = face_button_accent(glyph, node.key);

        let fill = if pressed {
            egui_colors::ACCENT_COMPATIBLE
        } else if sel {
            Color32::from_rgba_unmultiplied(0xd8, 0xae, 0x48, 65)
        } else if hov {
            egui_colors::ET_BUTTON_HOVER
        } else {
            Color32::from_rgb(0x21, 0x26, 0x21)
        };
        let stroke = if pressed || sel || hov {
            Stroke::new(1.5, egui_colors::ACCENT_GOLD)
        } else {
            Stroke::new(1.2, accent)
        };
        painter.circle_filled(node.pos, node.radius, fill);
        painter.circle_stroke(node.pos, node.radius, stroke);

        let fg = if pressed {
            Color32::from_rgb(0x10, 0x13, 0x0f)
        } else {
            egui_colors::ET_TEXT_HOVER
        };
        if glyph == ControllerGlyphStyle::PlayStation {
            paint_playstation_symbol(&painter, node.pos, node.radius * 0.46, node.key, fg);
        } else {
            painter.text(
                node.pos,
                egui::Align2::CENTER_CENTER,
                glyph.short_label(node.key),
                FontId::monospace(9.5 * s),
                fg,
            );
        }
    }

    // ------------------------------------------------------------------
    // 8. Left & Right Binding Callout Columns (sharp ET tiles; pointer line
    //    drawn only for hovered / selected / actively pressed controls)
    // ------------------------------------------------------------------
    let left_callouts: &[(PadKey, Pos2)] = &[
        (
            PadKey::LeftTrigger,
            Pos2::new(lt_rect.left(), lt_rect.center().y),
        ),
        (
            PadKey::LeftShoulder,
            Pos2::new(lb_rect.left(), lb_rect.center().y),
        ),
        (
            PadKey::LeftStickClick,
            ls_center - Vec2::new(ls_radius, 0.0),
        ),
        (PadKey::DpadUp, dpad_up_pos),
        (PadKey::DpadLeft, dpad_left_pos),
        (PadKey::DpadRight, dpad_right_pos),
        (PadKey::DpadDown, dpad_down_pos),
        (PadKey::Back, back_pos),
    ];
    let right_callouts: &[(PadKey, Pos2)] = &[
        (
            PadKey::RightTrigger,
            Pos2::new(rt_rect.right(), rt_rect.center().y),
        ),
        (
            PadKey::RightShoulder,
            Pos2::new(rb_rect.right(), rb_rect.center().y),
        ),
        (PadKey::Y, face_y_pos + Vec2::new(face_r, 0.0)),
        (PadKey::B, face_b_pos + Vec2::new(face_r, 0.0)),
        (PadKey::A, face_a_pos + Vec2::new(face_r, 0.0)),
        (PadKey::X, face_x_pos),
        (
            PadKey::RightStickClick,
            rs_center + Vec2::new(rs_radius, 0.0),
        ),
        (PadKey::Start, start_pos),
    ];

    let row_pad_y = 7.0;
    let usable_h = rect.height() - row_pad_y * 2.0;
    let pill_h = 24.0;
    let margin_x = 7.0;
    let pill_w = (callout_w - margin_x * 2.0).max(96.0);
    let badge_w = 40.0;
    let max_label_chars = ((pill_w - badge_w - 10.0) / 6.3).floor().max(8.0) as usize;

    let mut active_connectors: Vec<(Pos2, Pos2, Pos2, Color32)> = Vec::new();

    for (is_right, entries) in [(false, left_callouts), (true, right_callouts)] {
        let count = entries.len().max(1) as f32;
        let step_y = usable_h / count;
        for (i, &(key, anchor)) in entries.iter().enumerate() {
            let cy_row = rect.top() + row_pad_y + step_y * (i as f32 + 0.5);
            let min_x = if is_right {
                rect.right() - margin_x - pill_w
            } else {
                rect.left() + margin_x
            };
            let pill_rect = Rect::from_min_size(
                Pos2::new(min_x, cy_row - pill_h * 0.5),
                Vec2::new(pill_w, pill_h),
            );
            let resp = ui.interact(
                pill_rect,
                ui.id().with(("vpad_callout", key)),
                egui::Sense::click(),
            );
            let hov = resp.hovered() || ui_state.hovered_pad_key == Some(key);
            if resp.hovered() {
                new_hover = Some(key);
            }
            if resp.clicked() {
                clicked_key = Some(key);
            }
            let sel = ui_state.selected_pad_key == Some(key);
            let pressed = telemetry.is_pressed(key);

            let cmd = binds.get(InputKey::Pad(key));
            let action_text = cmd.map_or_else(|| "---".to_owned(), friendly_action_label);

            // Queue clean highlight connector only when hovered, selected, or pressed.
            if pressed || sel || hov {
                let leader_start = if is_right {
                    Pos2::new(pill_rect.left(), pill_rect.center().y)
                } else {
                    Pos2::new(pill_rect.right(), pill_rect.center().y)
                };
                let elbow_x = if is_right {
                    leader_start.x - 10.0
                } else {
                    leader_start.x + 10.0
                };
                let elbow = Pos2::new(elbow_x, leader_start.y);
                let col = if pressed {
                    egui_colors::ACCENT_COMPATIBLE
                } else {
                    egui_colors::ACCENT_GOLD
                };
                active_connectors.push((leader_start, elbow, anchor, col));
            }

            let bg = if pressed {
                Color32::from_rgba_unmultiplied(0x4e, 0xa6, 0x4e, 145)
            } else if sel {
                Color32::from_rgba_unmultiplied(0xd8, 0xae, 0x48, 48)
            } else if hov {
                egui_colors::ET_BUTTON_HOVER
            } else if i % 2 == 0 {
                Color32::from_rgb(0x18, 0x1d, 0x18)
            } else {
                Color32::from_rgb(0x15, 0x19, 0x15)
            };
            let border = if pressed {
                Stroke::new(1.2, egui_colors::ACCENT_COMPATIBLE)
            } else if sel || hov {
                Stroke::new(1.2, egui_colors::ACCENT_GOLD)
            } else {
                Stroke::new(1.0, egui_colors::BORDER_GUNMETAL)
            };
            painter.rect_filled(pill_rect, CornerRadius::ZERO, bg);
            painter.rect_stroke(pill_rect, CornerRadius::ZERO, border, StrokeKind::Inside);

            // Key tag cell inside callout row.
            let badge_rect = if is_right {
                Rect::from_min_size(pill_rect.min, Vec2::new(badge_w, pill_rect.height()))
            } else {
                Rect::from_min_size(
                    Pos2::new(pill_rect.right() - badge_w, pill_rect.top()),
                    Vec2::new(badge_w, pill_rect.height()),
                )
            };
            let badge_bg = if sel || hov {
                egui_colors::ET_HEADER_OLIVE
            } else {
                Color32::from_rgb(0x21, 0x28, 0x22)
            };
            painter.rect_filled(badge_rect, CornerRadius::ZERO, badge_bg);
            let sep_x = if is_right {
                badge_rect.right()
            } else {
                badge_rect.left()
            };
            painter.line_segment(
                [
                    Pos2::new(sep_x, pill_rect.top() + 1.0),
                    Pos2::new(sep_x, pill_rect.bottom() - 1.0),
                ],
                Stroke::new(1.0, egui_colors::BORDER_GUNMETAL),
            );
            let badge_fg = if sel || hov {
                egui_colors::ACCENT_GOLD
            } else if cmd.is_some() {
                egui_colors::ET_TEXT_HOVER
            } else {
                egui_colors::ET_TEXT_HEADER
            };
            painter.text(
                badge_rect.center(),
                egui::Align2::CENTER_CENTER,
                glyph.short_label(key),
                FontId::monospace(9.5),
                badge_fg,
            );

            // Action text.
            let text_pos = if is_right {
                Pos2::new(badge_rect.right() + 6.0, pill_rect.center().y)
            } else {
                Pos2::new(badge_rect.left() - 6.0, pill_rect.center().y)
            };
            let text_align = if is_right {
                egui::Align2::LEFT_CENTER
            } else {
                egui::Align2::RIGHT_CENTER
            };
            let text_col = if cmd.is_some() {
                egui_colors::TEXT_PARCHMENT
            } else {
                egui_colors::TEXT_MUTED
            };
            painter.text(
                text_pos,
                text_align,
                truncate_label(&action_text, max_label_chars),
                FontId::proportional(10.5),
                text_col,
            );
        }
    }

    // Paint active connector lines on top so the highlighted control stands out cleanly.
    for (start, elbow, anchor, col) in active_connectors {
        painter.line_segment([start, elbow], Stroke::new(1.4, col));
        painter.line_segment([elbow, anchor], Stroke::new(1.4, col));
        painter.rect_filled(
            Rect::from_center_size(anchor, Vec2::splat(4.5)),
            CornerRadius::ZERO,
            col,
        );
    }

    ui_state.hovered_pad_key = new_hover;
    if let Some(key) = clicked_key {
        ui_state.selected_pad_key = Some(key);
        ui_state.cancel_listening();
    }
}

/// Restrained, muted tactical ring tints for face buttons so they harmonize with W:ET's palette.
fn face_button_accent(glyph: ControllerGlyphStyle, key: PadKey) -> Color32 {
    match (glyph, key) {
        (ControllerGlyphStyle::PlayStation, PadKey::A) => Color32::from_rgb(0x52, 0x74, 0x9c),
        (ControllerGlyphStyle::PlayStation, PadKey::B) => Color32::from_rgb(0xa4, 0x4b, 0x48),
        (ControllerGlyphStyle::PlayStation, PadKey::X) => Color32::from_rgb(0x9a, 0x5c, 0x86),
        (ControllerGlyphStyle::PlayStation, PadKey::Y) => Color32::from_rgb(0x4c, 0x8d, 0x72),
        (ControllerGlyphStyle::Nintendo, _) => egui_colors::ET_BORDER,
        (_, PadKey::A) => Color32::from_rgb(0x4c, 0x8a, 0x52),
        (_, PadKey::B) => Color32::from_rgb(0xa4, 0x44, 0x3e),
        (_, PadKey::X) => Color32::from_rgb(0x4a, 0x74, 0xa2),
        (_, PadKey::Y) => Color32::from_rgb(0xb2, 0x92, 0x42),
        _ => egui_colors::ET_BORDER,
    }
}

fn paint_playstation_symbol(
    painter: &egui::Painter,
    center: Pos2,
    r: f32,
    key: PadKey,
    color: Color32,
) {
    let stroke = Stroke::new(1.5, color);
    match key {
        PadKey::A => {
            painter.line_segment(
                [center + Vec2::new(-r, -r), center + Vec2::new(r, r)],
                stroke,
            );
            painter.line_segment(
                [center + Vec2::new(r, -r), center + Vec2::new(-r, r)],
                stroke,
            );
        }
        PadKey::B => {
            painter.circle_stroke(center, r, stroke);
        }
        PadKey::X => {
            painter.rect_stroke(
                Rect::from_center_size(center, Vec2::splat(r * 1.85)),
                CornerRadius::ZERO,
                stroke,
                StrokeKind::Middle,
            );
        }
        PadKey::Y => {
            let top = center + Vec2::new(0.0, -r * 1.05);
            let bl = center + Vec2::new(-r * 1.05, r * 0.85);
            let br = center + Vec2::new(r * 1.05, r * 0.85);
            painter.add(egui::Shape::closed_line(vec![top, br, bl], stroke));
        }
        _ => {}
    }
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn render_telemetry_strip(
    ui: &mut egui::Ui,
    input: &InputSettings,
    telemetry: &GamepadTelemetry,
    ls_caption: &str,
    rs_caption: &str,
) {
    let lx = telemetry.raw_left_stick[0];
    let ly = telemetry.raw_left_stick[1];
    let rx = telemetry.raw_right_stick[0];
    let ry = telemetry.raw_right_stick[1];
    let lt = (telemetry.raw_triggers[0] * 100.0).round() as i32;
    let rt = (telemetry.raw_triggers[1] * 100.0).round() as i32;
    let l_mag = lx.hypot(ly);
    let r_mag = rx.hypot(ry);
    let drift_note = (l_mag > 0.03 && l_mag <= input.joy.left_deadzone)
        || (r_mag > 0.03 && r_mag <= input.joy.right_deadzone);

    let frame = egui::Frame::new()
        .fill(STRIP_BG)
        .stroke(Stroke::new(1.0, egui_colors::BORDER_GUNMETAL))
        .corner_radius(CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(8, 4));

    frame.show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            ui.label(
                egui::RichText::new(format!("LS [{ls_caption}] ({lx:+.2}, {ly:+.2})"))
                    .monospace()
                    .size(10.5)
                    .color(egui_colors::ET_TEXT_BUTTON),
            );
            ui.label(
                egui::RichText::new(format!("RS [{rs_caption}] ({rx:+.2}, {ry:+.2})"))
                    .monospace()
                    .size(10.5)
                    .color(egui_colors::ET_TEXT_BUTTON),
            );
            ui.label(
                egui::RichText::new(format!("LT {lt:>3}%  RT {rt:>3}%"))
                    .monospace()
                    .size(10.5)
                    .color(egui_colors::TEXT_MUTED),
            );
            if drift_note {
                ui.label(
                    egui::RichText::new("DRIFT FILTERED")
                        .monospace()
                        .size(10.0)
                        .strong()
                        .color(egui_colors::ACCENT_COMPATIBLE),
                );
            }
        });
    });
}

fn render_selected_control_inspector(
    ui: &mut egui::Ui,
    ui_state: &mut ControllerUiState,
    binds: &mut KeyBindTable,
    glyph: ControllerGlyphStyle,
) {
    let frame = egui::Frame::new()
        .fill(STRIP_BG)
        .stroke(Stroke::new(1.0, egui_colors::BORDER_GUNMETAL))
        .corner_radius(CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(8, 5));

    frame.show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        if let Some(cmd) = ui_state.listening_pad_command.clone() {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new(format!(
                        "Press any controller button or trigger to bind '{}' ({cmd}) — Esc to cancel.",
                        friendly_action_label(&cmd)
                    ))
                    .size(11.5)
                    .strong()
                    .color(egui_colors::ACCENT_GOLD),
                );
                if et_cancel_button(ui, "CANCEL", egui::vec2(68.0, 20.0)).clicked() {
                    ui_state.cancel_listening();
                }
            });
            return;
        }

        let Some(selected) = ui_state.selected_pad_key else {
            ui.label(
                egui::RichText::new(
                    "Click any control or binding row above to inspect or customize its action.",
                )
                .size(11.0)
                .color(egui_colors::TEXT_MUTED),
            );
            return;
        };

        let current_cmd = binds.get(InputKey::Pad(selected)).map(str::to_owned);
        let current_friendly = current_cmd
            .as_deref()
            .map_or_else(|| "Unbound".to_owned(), friendly_action_label);

        ui.horizontal_wrapped(|ui| {
            ui.label(
                egui::RichText::new(format!(
                    "{} [{}]",
                    glyph.full_label(selected),
                    selected.name().trim_start_matches("PAD0_")
                ))
                .monospace()
                .size(11.5)
                .strong()
                .color(egui_colors::ACCENT_GOLD),
            );
            ui.separator();
            ui.label("Action:");

            egui::ComboBox::from_id_salt("controller_selected_action_combo")
                .selected_text(&current_friendly)
                .width(170.0)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(current_cmd.is_none(), "— Unbound —")
                        .clicked()
                    {
                        binds.unbind(InputKey::Pad(selected));
                    }
                    for (cat_name, actions) in KEYBIND_CATEGORIES {
                        ui.separator();
                        ui.label(
                            egui::RichText::new(*cat_name)
                                .size(10.5)
                                .strong()
                                .color(egui_colors::ACCENT_GOLD),
                        );
                        for &(label, cmd) in *actions {
                            let is_cur = current_cmd
                                .as_deref()
                                .is_some_and(|c| c.eq_ignore_ascii_case(cmd));
                            if ui
                                .selectable_label(is_cur, format!("{label}  ({cmd})"))
                                .clicked()
                            {
                                binds.bind(InputKey::Pad(selected), cmd);
                            }
                        }
                    }
                });

            if let Some(cmd) = &current_cmd {
                if et_button(ui, "REMAP BTN", egui::vec2(88.0, 20.0)).clicked() {
                    ui_state.listening_pad_command = Some(cmd.clone());
                }
                if et_cancel_button(ui, "UNBIND", egui::vec2(64.0, 20.0)).clicked() {
                    binds.unbind(InputKey::Pad(selected));
                }
            }
        });
    });
}

fn render_presets_section(
    ui: &mut egui::Ui,
    ui_state: &mut ControllerUiState,
    input: &mut InputSettings,
    binds: &mut KeyBindTable,
    cvars: &mut CvarRegistry,
) {
    let mut reset_controller = false;
    et_subwindow_with_header(
        ui,
        "PRESETS & STICK LAYOUT",
        |ui| {
            if et_button(ui, "RESET DEFAULTS", egui::vec2(124.0, 16.0)).clicked() {
                reset_controller = true;
            }
        },
        |ui| {
            let active_preset = ControllerButtonPreset::from_cvar(input.joy.preset);
            ui.label(
                egui::RichText::new(
                    "Button Layout Preset (updates controller binds only; keyboard & mouse stay intact):",
                )
                .size(11.0)
                .color(egui_colors::TEXT_MUTED),
            );
            ui.add_space(4.0);

            // Uniform sharp rectangular preset grid that never overflows button labels.
            let avail = ui.available_width().max(260.0);
            let cols = if avail >= 600.0 { 3 } else { 2 };
            let gap = 6.0;
            let btn_w = ((avail - gap * (cols as f32 - 1.0)) / cols as f32)
                .floor()
                .max(130.0);
            for row in ControllerButtonPreset::ALL.chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for &preset in row {
                        let is_active = active_preset == preset;
                        let size = egui::vec2(btn_w, 22.0);
                        let resp = if is_active {
                            et_primary_button(ui, preset.label(), size)
                        } else {
                            et_button(ui, preset.label(), size)
                        };
                        if resp.clicked() {
                            apply_controller_button_preset(binds, preset);
                            input.joy.preset = preset.to_cvar();
                            let _ = cvars.set_i32("in_joyPreset", preset.to_cvar());
                            ui_state.cancel_listening();
                        }
                    }
                });
                ui.add_space(4.0);
            }

            ui.label(
                egui::RichText::new(active_preset.description())
                    .size(11.0)
                    .color(egui_colors::ET_TEXT_BUTTON),
            );

            ui.add_space(6.0);
            let combo_w = (ui.available_width() - 160.0).clamp(160.0, 260.0);
            ui.horizontal(|ui| {
                ui.label("Analog Stick Layout:");
                let detected = StickLayout::detect(&input.joy);
                let current_label = detected.map_or("Custom (Advanced)", StickLayout::label);
                egui::ComboBox::from_id_salt("controller_stick_layout_combo")
                    .selected_text(current_label)
                    .width(combo_w)
                    .show_ui(ui, |ui| {
                        for layout in StickLayout::ALL {
                            if ui
                                .selectable_label(detected == Some(layout), layout.label())
                                .clicked()
                            {
                                apply_stick_layout(&mut input.joy, cvars, layout);
                            }
                        }
                    });
            });
        },
    );

    if reset_controller {
        apply_controller_button_preset(binds, ControllerButtonPreset::StandardFps);
        input.joy.preset = ControllerButtonPreset::StandardFps.to_cvar();
        let _ = cvars.set_i32("in_joyPreset", input.joy.preset);
        apply_stick_layout(&mut input.joy, cvars, StickLayout::Default);
        input.joy.left_deadzone = 0.15;
        input.joy.right_deadzone = 0.15;
        input.joy.trigger_threshold = 0.15;
        input.joy.response_curve = 1.8;
        input.joy.turn_accel = 1.5;
        input.joy.zoom_scale = 0.6;
        input.joy.yaw = -0.022;
        input.joy.pitch = 0.022;
        input.joy.rumble = true;
        input.joy.rumble_strength = 0.75;
        let _ = cvars.set("in_joyLeftDeadzone", "0.15");
        let _ = cvars.set("in_joyRightDeadzone", "0.15");
        let _ = cvars.set("in_joyTriggerThreshold", "0.15");
        let _ = cvars.set("in_joyResponseCurve", "1.80");
        let _ = cvars.set("in_joyTurnAccel", "1.50");
        let _ = cvars.set("in_joyZoomScale", "0.60");
        let _ = cvars.set("j_yaw", "-0.022");
        let _ = cvars.set("j_pitch", "0.022");
        let _ = cvars.set_bool("in_joyRumble", true);
        let _ = cvars.set("in_joyRumbleStrength", "0.75");
        ui_state.cancel_listening();
    }
}

fn render_aim_and_curve_section(
    ui: &mut egui::Ui,
    input: &mut InputSettings,
    cvars: &mut CvarRegistry,
    telemetry: &GamepadTelemetry,
) {
    et_subwindow(ui, "AIM SENSITIVITY & RESPONSE CURVE", |ui| {
        let avail = ui.available_width().max(260.0);
        let look_dz = if matches!(input.joy.yaw_axis, 0 | 1) {
            input.joy.left_deadzone
        } else {
            input.joy.right_deadzone
        };
        let live_raw_mag = if matches!(input.joy.yaw_axis, 0 | 1) {
            telemetry.raw_left_stick[0].hypot(telemetry.raw_left_stick[1])
        } else {
            telemetry.raw_right_stick[0].hypot(telemetry.raw_right_stick[1])
        };

        if avail >= 500.0 {
            let gap = 10.0;
            let left_w = ((avail - gap) * 0.58).floor().max(270.0);
            let right_w = (avail - gap - left_w).max(170.0);
            let default_spacing_x = ui.spacing().item_spacing.x;

            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.allocate_ui_with_layout(
                    egui::vec2(left_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = default_spacing_x;
                        ui.set_min_width(left_w);
                        ui.set_max_width(left_w);
                        render_aim_sliders(ui, input, cvars, left_w);
                    },
                );
                ui.add_space(gap);
                ui.allocate_ui_with_layout(
                    egui::vec2(right_w, 0.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = default_spacing_x;
                        ui.set_min_width(right_w);
                        ui.set_max_width(right_w);
                        paint_response_curve(
                            ui,
                            right_w,
                            164.0,
                            look_dz,
                            input.joy.response_curve,
                            input.joy.turn_accel,
                            live_raw_mag.min(1.0),
                            input.joy.yaw.abs() * JOY_AXIS_MAX,
                        );
                    },
                );
            });
        } else {
            render_aim_sliders(ui, input, cvars, avail);
            ui.add_space(6.0);
            paint_response_curve(
                ui,
                avail,
                148.0,
                look_dz,
                input.joy.response_curve,
                input.joy.turn_accel,
                live_raw_mag.min(1.0),
                input.joy.yaw.abs() * JOY_AXIS_MAX,
            );
        }
    });
}

fn render_aim_sliders(
    ui: &mut egui::Ui,
    input: &mut InputSettings,
    cvars: &mut CvarRegistry,
    col_w: f32,
) {
    ui.spacing_mut().slider_width = (col_w - 196.0).clamp(80.0, 150.0);
    egui::Grid::new("controller_aim_grid")
        .num_columns(2)
        .spacing([10.0, 6.0])
        .show(ui, |ui| {
            ui.label("Horizontal Look")
                .on_hover_text("j_yaw: horizontal look turn speed.");
            let mut yaw_sens = j_to_look_sens(input.joy.yaw);
            let yaw_neg = input.joy.yaw <= 0.0;
            if ui
                .add(
                    egui::Slider::new(&mut yaw_sens, 0.2..=4.0)
                        .fixed_decimals(2)
                        .suffix("x"),
                )
                .changed()
            {
                input.joy.yaw = look_sens_to_j(yaw_sens, yaw_neg);
                let _ = cvars.set("j_yaw", &format!("{:.4}", input.joy.yaw));
            }
            ui.end_row();

            ui.label("Vertical Look")
                .on_hover_text("j_pitch: vertical look pitch speed.");
            let mut pitch_sens = j_to_look_sens(input.joy.pitch);
            let pitch_neg = input.joy.pitch < 0.0;
            if ui
                .add(
                    egui::Slider::new(&mut pitch_sens, 0.2..=4.0)
                        .fixed_decimals(2)
                        .suffix("x"),
                )
                .changed()
            {
                input.joy.pitch = look_sens_to_j(pitch_sens, pitch_neg);
                let _ = cvars.set("j_pitch", &format!("{:.4}", input.joy.pitch));
            }
            ui.end_row();

            ui.label("Invert Look");
            ui.horizontal(|ui| {
                let mut inv_y = input.joy.pitch < 0.0;
                if ui.checkbox(&mut inv_y, "Invert Y").changed() {
                    let mag = input.joy.pitch.abs().max(0.002);
                    input.joy.pitch = if inv_y { -mag } else { mag };
                    let _ = cvars.set("j_pitch", &format!("{:.4}", input.joy.pitch));
                }
                let mut inv_x = input.joy.yaw > 0.0;
                if ui.checkbox(&mut inv_x, "Invert X").changed() {
                    let mag = input.joy.yaw.abs().max(0.002);
                    input.joy.yaw = if inv_x { mag } else { -mag };
                    let _ = cvars.set("j_yaw", &format!("{:.4}", input.joy.yaw));
                }
            });
            ui.end_row();

            ui.label("Scoped / Zoom Scale").on_hover_text(
                "in_joyZoomScale: extra sensitivity damping while zoomed or scoped.",
            );
            if ui
                .add(
                    egui::Slider::new(&mut input.joy.zoom_scale, 0.15..=1.50)
                        .fixed_decimals(2)
                        .suffix("x"),
                )
                .changed()
            {
                let _ = cvars.set(
                    "in_joyZoomScale",
                    &format!("{:.2}", input.joy.zoom_scale),
                );
            }
            ui.end_row();

            ui.label("Response Curve").on_hover_text(
                "in_joyResponseCurve: 1.0 = Linear, 1.8 = Precision FPS, 2.5+ = Fine Aim.",
            );
            if ui
                .add(
                    egui::Slider::new(&mut input.joy.response_curve, 1.0..=3.5).fixed_decimals(2),
                )
                .changed()
            {
                let _ = cvars.set(
                    "in_joyResponseCurve",
                    &format!("{:.2}", input.joy.response_curve),
                );
            }
            ui.end_row();

            ui.label("Outer-Ring Boost").on_hover_text(
                "in_joyTurnAccel: extra turn speed when deflecting the look stick past 85%.",
            );
            if ui
                .add(
                    egui::Slider::new(&mut input.joy.turn_accel, 1.0..=2.5)
                        .fixed_decimals(2)
                        .suffix("x"),
                )
                .changed()
            {
                let _ = cvars.set("in_joyTurnAccel", &format!("{:.2}", input.joy.turn_accel));
            }
            ui.end_row();
        });

    ui.add_space(6.0);
    let btn_gap = 4.0;
    let btn_w = ((col_w - btn_gap * 3.0) / 4.0).floor().max(60.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = btn_gap;
        for (label, curve) in [
            ("Linear", 1.0_f32),
            ("Dynamic", 1.6),
            ("Precision", 2.2),
            ("Sniper", 2.8),
        ] {
            let is_cur = (input.joy.response_curve - curve).abs() < 0.06;
            let resp = if is_cur {
                et_primary_button(ui, label, egui::vec2(btn_w, 20.0))
            } else {
                et_button(ui, label, egui::vec2(btn_w, 20.0))
            };
            if resp.clicked() {
                input.joy.response_curve = curve;
                let _ = cvars.set("in_joyResponseCurve", &format!("{curve:.2}"));
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn paint_response_curve(
    ui: &mut egui::Ui,
    width: f32,
    height: f32,
    deadzone: f32,
    curve: f32,
    turn_accel: f32,
    live_raw_mag: f32,
    base_deg_per_sec: f32,
) {
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(width.max(150.0), height), egui::Sense::hover());
    let painter = ui.painter_at(rect);

    painter.rect_filled(rect, CornerRadius::ZERO, SCHEMATIC_BG);
    painter.rect_stroke(
        rect,
        CornerRadius::ZERO,
        Stroke::new(1.0, egui_colors::ET_BORDER),
        StrokeKind::Inside,
    );

    let plot = rect.shrink2(Vec2::new(14.0, 20.0));
    let max_y = turn_accel.clamp(1.0, 2.5);

    for step in [0.25_f32, 0.5, 0.75, 1.0] {
        let x = plot.left() + plot.width() * step;
        let y = plot.bottom() - plot.height() * (step / max_y).min(1.0);
        painter.line_segment(
            [Pos2::new(x, plot.top()), Pos2::new(x, plot.bottom())],
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(90, 102, 86, 30)),
        );
        painter.line_segment(
            [Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)],
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(90, 102, 86, 30)),
        );
    }

    let dz = deadzone.clamp(0.0, 0.6);
    let dz_rect = Rect::from_min_max(
        plot.min,
        Pos2::new(plot.left() + plot.width() * dz, plot.bottom()),
    );
    painter.rect_filled(
        dz_rect,
        CornerRadius::ZERO,
        Color32::from_rgba_unmultiplied(0xb8, 0x22, 0x1e, 40),
    );

    painter.line_segment(
        [
            Pos2::new(plot.left() + plot.width() * dz, plot.bottom()),
            Pos2::new(plot.right(), plot.bottom() - plot.height() * (1.0 / max_y)),
        ],
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(150, 155, 145, 65)),
    );

    let samples = 48;
    let mut pts = Vec::with_capacity(samples + 1);
    for i in 0..=samples {
        let x_norm = i as f32 / samples as f32;
        let y_val = response_curve_sample(x_norm, dz, curve, turn_accel);
        let px = plot.left() + plot.width() * x_norm;
        let py = plot.bottom() - plot.height() * (y_val / max_y).clamp(0.0, 1.0);
        pts.push(Pos2::new(px, py));
    }
    painter.add(egui::Shape::line(
        pts,
        Stroke::new(1.8, egui_colors::ACCENT_GOLD),
    ));

    let live_y = response_curve_sample(live_raw_mag, dz, curve, turn_accel);
    let dot_pos = Pos2::new(
        plot.left() + plot.width() * live_raw_mag.clamp(0.0, 1.0),
        plot.bottom() - plot.height() * (live_y / max_y).clamp(0.0, 1.0),
    );
    let dot_col = if live_y > 0.001 {
        egui_colors::ACCENT_COMPATIBLE
    } else {
        egui_colors::TEXT_MUTED
    };
    painter.circle_filled(dot_pos, 3.8, dot_col);
    painter.circle_stroke(dot_pos, 4.2, Stroke::new(1.0, egui_colors::ET_TEXT_HOVER));

    let peak_dps = (base_deg_per_sec * max_y).round() as i32;
    painter.text(
        Pos2::new(rect.left() + 6.0, rect.top() + 9.0),
        egui::Align2::LEFT_CENTER,
        "RESPONSE CURVE",
        FontId::monospace(9.5),
        egui_colors::ET_TEXT_HEADER,
    );
    painter.text(
        Pos2::new(rect.right() - 6.0, rect.top() + 9.0),
        egui::Align2::RIGHT_CENTER,
        format!("Peak ~{peak_dps}°/s"),
        FontId::monospace(9.0),
        egui_colors::TEXT_MUTED,
    );
    painter.text(
        Pos2::new(rect.center().x, rect.bottom() - 8.0),
        egui::Align2::CENTER_CENTER,
        "Stick Deflection (0% → 100%)",
        FontId::proportional(9.0),
        egui_colors::TEXT_MUTED,
    );
}

fn render_deadzones_and_rumble_section(
    ui: &mut egui::Ui,
    input: &mut InputSettings,
    cvars: &mut CvarRegistry,
    telemetry: &GamepadTelemetry,
    rumble_queue: Option<&mut ControllerRumbleQueue>,
) {
    let avail = ui.available_width().max(260.0);
    if avail >= 520.0 {
        let gap = 6.0;
        let col_w = ((avail - gap) * 0.5).floor();
        let default_spacing_x = ui.spacing().item_spacing.x;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            ui.allocate_ui_with_layout(
                egui::vec2(col_w, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.x = default_spacing_x;
                    ui.set_min_width(col_w);
                    ui.set_max_width(col_w);
                    render_deadzones_box(ui, input, cvars, col_w);
                },
            );
            ui.add_space(gap);
            ui.allocate_ui_with_layout(
                egui::vec2(col_w, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.x = default_spacing_x;
                    ui.set_min_width(col_w);
                    ui.set_max_width(col_w);
                    render_rumble_box(ui, input, cvars, telemetry, rumble_queue);
                },
            );
        });
    } else {
        render_deadzones_box(ui, input, cvars, avail);
        ui.add_space(6.0);
        render_rumble_box(ui, input, cvars, telemetry, rumble_queue);
    }
}

fn render_deadzones_box(
    ui: &mut egui::Ui,
    input: &mut InputSettings,
    cvars: &mut CvarRegistry,
    col_w: f32,
) {
    et_subwindow(ui, "DEADZONES & TRIGGERS", |ui| {
        ui.spacing_mut().slider_width = (col_w - 190.0).clamp(64.0, 120.0);
        egui::Grid::new("controller_dz_grid")
            .num_columns(2)
            .spacing([10.0, 6.0])
            .show(ui, |ui| {
                ui.label("Left Deadzone").on_hover_text(
                    "in_joyLeftDeadzone: circular inner deadzone shown in red on the left stick.",
                );
                if ui
                    .add(
                        egui::Slider::new(&mut input.joy.left_deadzone, 0.0..=0.50)
                            .fixed_decimals(2),
                    )
                    .changed()
                {
                    let _ = cvars.set(
                        "in_joyLeftDeadzone",
                        &format!("{:.2}", input.joy.left_deadzone),
                    );
                }
                ui.end_row();

                ui.label("Right Deadzone").on_hover_text(
                    "in_joyRightDeadzone: circular inner deadzone shown in red on the right stick.",
                );
                if ui
                    .add(
                        egui::Slider::new(&mut input.joy.right_deadzone, 0.0..=0.50)
                            .fixed_decimals(2),
                    )
                    .changed()
                {
                    let _ = cvars.set(
                        "in_joyRightDeadzone",
                        &format!("{:.2}", input.joy.right_deadzone),
                    );
                }
                ui.end_row();

                ui.label("Trigger Threshold").on_hover_text(
                    "in_joyTriggerThreshold: pull depth needed to actuate LT/RT (red tick on triggers).",
                );
                if ui
                    .add(
                        egui::Slider::new(&mut input.joy.trigger_threshold, 0.05..=0.80)
                            .fixed_decimals(2),
                    )
                    .changed()
                {
                    let _ = cvars.set(
                        "in_joyTriggerThreshold",
                        &format!("{:.2}", input.joy.trigger_threshold),
                    );
                }
                ui.end_row();
            });
    });
}

fn render_rumble_box(
    ui: &mut egui::Ui,
    input: &mut InputSettings,
    cvars: &mut CvarRegistry,
    telemetry: &GamepadTelemetry,
    mut rumble_queue: Option<&mut ControllerRumbleQueue>,
) {
    et_subwindow(ui, "VIBRATION & HAPTICS", |ui| {
        let inner_w = ui.available_width().max(200.0);
        ui.spacing_mut().slider_width = (inner_w - 170.0).clamp(64.0, 120.0);
        egui::Grid::new("controller_rumble_grid")
            .num_columns(2)
            .spacing([10.0, 6.0])
            .show(ui, |ui| {
                ui.label("Vibration")
                    .on_hover_text("in_joyRumble: enable controller haptic feedback.");
                if ui.checkbox(&mut input.joy.rumble, "Enabled").changed() {
                    let _ = cvars.set_bool("in_joyRumble", input.joy.rumble);
                }
                ui.end_row();

                ui.label("Strength")
                    .on_hover_text("in_joyRumbleStrength: vibration motor intensity scale.");
                ui.add_enabled_ui(input.joy.rumble, |ui| {
                    if ui
                        .add(
                            egui::Slider::new(&mut input.joy.rumble_strength, 0.0..=1.0)
                                .fixed_decimals(2),
                        )
                        .changed()
                    {
                        let _ = cvars.set(
                            "in_joyRumbleStrength",
                            &format!("{:.2}", input.joy.rumble_strength),
                        );
                    }
                });
                ui.end_row();
            });

        ui.add_space(6.0);
        let can_test = input.joy.enabled && input.joy.rumble && telemetry.active_entity.is_some();
        let btn_w = ((inner_w - 6.0) * 0.5).floor().max(96.0);
        ui.add_enabled_ui(can_test, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if et_button(ui, "LIGHT PULSE", egui::vec2(btn_w, 20.0)).clicked()
                    && let Some(q) = rumble_queue.as_mut()
                {
                    q.push(0.25, 0.65, 0.16);
                }
                if et_button(ui, "HEAVY RUMBLE", egui::vec2(btn_w, 20.0)).clicked()
                    && let Some(q) = rumble_queue.as_mut()
                {
                    q.push(1.0, 0.55, 0.35);
                }
            });
        });
        if telemetry.active_entity.is_none() {
            ui.add_space(3.0);
            ui.label(
                egui::RichText::new("Connect a controller to test vibration motors.")
                    .size(10.5)
                    .color(egui_colors::TEXT_MUTED),
            );
        }
    });
}

fn render_controller_bindings_section(
    ui: &mut egui::Ui,
    ui_state: &mut ControllerUiState,
    binds: &mut KeyBindTable,
    glyph: ControllerGlyphStyle,
) {
    et_subwindow(ui, "CONTROLLER BUTTON BINDINGS", |ui| {
        for (category, actions) in KEYBIND_CATEGORIES {
            egui::CollapsingHeader::new(*category)
                .id_salt(format!("ctrl_bind_cat_{category}"))
                .default_open(*category == "Move")
                .show(ui, |ui| {
                    egui::Grid::new(format!("ctrl_bind_grid_{category}"))
                        .num_columns(3)
                        .striped(true)
                        .spacing([14.0, 4.0])
                        .show(ui, |ui| {
                            for &(label, command) in *actions {
                                let bound_pad = pad_key_for_command(binds, command);
                                let is_listening =
                                    ui_state.listening_pad_command.as_deref() == Some(command);

                                let lbl_resp = ui.label(label);
                                if lbl_resp.hovered()
                                    && let Some(pk) = bound_pad
                                {
                                    ui_state.hovered_pad_key = Some(pk);
                                }

                                let btn_text = if is_listening {
                                    "Press Button...".to_owned()
                                } else if let Some(pk) = bound_pad {
                                    format!(
                                        "{} ({})",
                                        glyph.short_label(pk),
                                        pk.name().trim_start_matches("PAD0_")
                                    )
                                } else {
                                    "---".to_owned()
                                };
                                let resp = et_button(ui, &btn_text, egui::vec2(150.0, 20.0))
                                    .on_hover_text(
                                        "Click, then press any controller button or trigger to bind",
                                    );
                                if resp.hovered()
                                    && let Some(pk) = bound_pad
                                {
                                    ui_state.hovered_pad_key = Some(pk);
                                }
                                if resp.clicked() {
                                    ui_state.listening_pad_command = Some(command.to_owned());
                                    if let Some(pk) = bound_pad {
                                        ui_state.selected_pad_key = Some(pk);
                                    }
                                }

                                ui.add_enabled_ui(bound_pad.is_some(), |ui| {
                                    if et_cancel_button(ui, "CLEAR", egui::vec2(54.0, 20.0))
                                        .clicked()
                                    {
                                        clear_pad_command(binds, command);
                                    }
                                });
                                ui.end_row();
                            }
                        });
                });
        }
    });
}

fn render_advanced_axes_section(
    ui: &mut egui::Ui,
    input: &mut InputSettings,
    cvars: &mut CvarRegistry,
) {
    const AXIS_CHOICES: &[(&str, i32)] = &[
        ("0: Left Stick X", 0),
        ("1: Left Stick Y", 1),
        ("2: Right Stick X", 2),
        ("3: Right Stick Y", 3),
        ("4: Left Trigger", 4),
        ("5: Right Trigger", 5),
        ("-1: Disabled", -1),
    ];

    egui::CollapsingHeader::new("Advanced Axis Mapping (ET:Legacy j_* Cvars)")
        .id_salt("controller_advanced_axes")
        .default_open(false)
        .show(ui, |ui| {
            et_subwindow(ui, "RAW AXIS ASSIGNMENT & SCALES", |ui| {
                egui::Grid::new("controller_adv_axes_grid")
                    .num_columns(3)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        axis_row(
                            ui,
                            cvars,
                            "Forward Axis",
                            "j_forward_axis",
                            &mut input.joy.forward_axis,
                            "j_forward",
                            &mut input.joy.forward,
                            AXIS_CHOICES,
                        );
                        axis_row(
                            ui,
                            cvars,
                            "Strafe Axis",
                            "j_side_axis",
                            &mut input.joy.side_axis,
                            "j_side",
                            &mut input.joy.side,
                            AXIS_CHOICES,
                        );
                        axis_row(
                            ui,
                            cvars,
                            "Yaw (Turn) Axis",
                            "j_yaw_axis",
                            &mut input.joy.yaw_axis,
                            "j_yaw",
                            &mut input.joy.yaw,
                            AXIS_CHOICES,
                        );
                        axis_row(
                            ui,
                            cvars,
                            "Pitch (Look) Axis",
                            "j_pitch_axis",
                            &mut input.joy.pitch_axis,
                            "j_pitch",
                            &mut input.joy.pitch,
                            AXIS_CHOICES,
                        );
                        axis_row(
                            ui,
                            cvars,
                            "Up / Vertical Axis",
                            "j_up_axis",
                            &mut input.joy.up_axis,
                            "j_up",
                            &mut input.joy.up,
                            AXIS_CHOICES,
                        );
                    });
            });
        });
}

#[allow(clippy::too_many_arguments)]
fn axis_row(
    ui: &mut egui::Ui,
    cvars: &mut CvarRegistry,
    label: &str,
    axis_cvar: &str,
    axis_val: &mut i32,
    scale_cvar: &str,
    scale_val: &mut f32,
    choices: &[(&str, i32)],
) {
    ui.label(label);
    let cur_label = choices
        .iter()
        .find(|(_, v)| *v == *axis_val)
        .map_or_else(|| format!("Axis {}", *axis_val), |(l, _)| (*l).to_owned());
    egui::ComboBox::from_id_salt(format!("adv_{axis_cvar}"))
        .selected_text(cur_label)
        .width(130.0)
        .show_ui(ui, |ui| {
            for &(name, idx) in choices {
                if ui.selectable_label(*axis_val == idx, name).clicked() {
                    *axis_val = idx;
                    let _ = cvars.set_i32(axis_cvar, idx);
                }
            }
        });
    if ui
        .add(
            egui::DragValue::new(scale_val)
                .speed(0.005)
                .range(-1.0..=1.0)
                .fixed_decimals(3),
        )
        .changed()
    {
        let _ = cvars.set(scale_cvar, &format!("{:.4}", *scale_val));
    }
    ui.end_row();
}

/// Finds the first `PAD0_*` key currently bound to `command`.
#[must_use]
pub fn pad_key_for_command(binds: &KeyBindTable, command: &str) -> Option<PadKey> {
    let mut best: Option<(PadKey, &'static str)> = None;
    for (k, cmd) in binds.iter() {
        if let InputKey::Pad(pk) = k
            && cmd.trim().eq_ignore_ascii_case(command)
        {
            let name = pk.name();
            if best.is_none_or(|(_, best_name)| name < best_name) {
                best = Some((pk, name));
            }
        }
    }
    best.map(|(pk, _)| pk)
}

/// Removes all `PAD0_*` bindings pointing to `command` without touching keyboard/mouse binds.
pub fn clear_pad_command(binds: &mut KeyBindTable, command: &str) {
    let to_remove: Vec<InputKey> = binds
        .iter()
        .filter_map(|(k, cmd)| {
            if matches!(k, InputKey::Pad(_)) && cmd.trim().eq_ignore_ascii_case(command) {
                Some(k)
            } else {
                None
            }
        })
        .collect();
    for key in to_remove {
        binds.unbind(key);
    }
}

/// Replaces any previous `PAD0_*` binding for `command` with `new_pad_key`.
pub fn rebind_pad_command(binds: &mut KeyBindTable, command: &str, new_pad_key: PadKey) {
    clear_pad_command(binds, command);
    binds.bind(InputKey::Pad(new_pad_key), command);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn look_sensitivity_conversion_preserves_sign_and_range() {
        let j_neg = look_sens_to_j(2.0, true);
        assert!(j_neg < 0.0);
        assert!((j_to_look_sens(j_neg) - 2.0).abs() < 1e-4);

        let j_pos = look_sens_to_j(1.5, false);
        assert!(j_pos > 0.0);
        assert!((j_to_look_sens(j_pos) - 1.5).abs() < 1e-4);
    }

    #[test]
    fn pad_rebind_and_clear_do_not_disturb_keyboard_binds() {
        let mut binds = KeyBindTable::default_et();
        assert_eq!(binds.get_by_name("SPACE"), Some("+moveup"));
        assert_eq!(pad_key_for_command(&binds, "+moveup"), Some(PadKey::A));

        rebind_pad_command(&mut binds, "+moveup", PadKey::LeftShoulder);
        assert_eq!(
            pad_key_for_command(&binds, "+moveup"),
            Some(PadKey::LeftShoulder)
        );
        assert_eq!(binds.get(InputKey::Pad(PadKey::A)), None);
        assert_eq!(
            binds.get_by_name("SPACE"),
            Some("+moveup"),
            "keyboard jump bind must remain intact"
        );

        clear_pad_command(&mut binds, "+moveup");
        assert_eq!(pad_key_for_command(&binds, "+moveup"), None);
        assert_eq!(binds.get_by_name("SPACE"), Some("+moveup"));
    }
}
