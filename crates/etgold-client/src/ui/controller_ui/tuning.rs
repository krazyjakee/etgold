//! Aim sensitivity / response curve, deadzones, rumble, bindings and advanced axis mapping.

use bevy_egui::egui::{self, Color32, CornerRadius, FontId, Pos2, Rect, Stroke, StrokeKind, Vec2};
use etgold_cvar::CvarRegistry;

use crate::input::movement::{JOY_AXIS_MAX, response_curve_sample};
use crate::input::{
    ControllerGlyphStyle, ControllerRumbleQueue, GamepadTelemetry, InputSettings, KeyBindTable,
};
use crate::ui::settings::KEYBIND_CATEGORIES;
use crate::ui::theme::{egui_colors, et_button, et_cancel_button, et_primary_button, et_subwindow};

use super::{
    ControllerUiState, SCHEMATIC_BG, clear_pad_command, j_to_look_sens, look_sens_to_j,
    pad_key_for_command,
};

pub(super) fn render_aim_and_curve_section(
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
                let _ = cvars.set("in_joyZoomScale", &format!("{:.2}", input.joy.zoom_scale));
            }
            ui.end_row();

            ui.label("Response Curve").on_hover_text(
                "in_joyResponseCurve: 1.0 = Linear, 1.8 = Precision FPS, 2.5+ = Fine Aim.",
            );
            if ui
                .add(egui::Slider::new(&mut input.joy.response_curve, 1.0..=3.5).fixed_decimals(2))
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

pub(super) fn render_deadzones_and_rumble_section(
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

pub(super) fn render_controller_bindings_section(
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

pub(super) fn render_advanced_axes_section(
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
