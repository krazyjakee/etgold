//! Device header, schematic section, telemetry strip, control inspector and presets.

use bevy_egui::egui::{self, CornerRadius, Rect, Stroke, StrokeKind, Vec2};
use etgold_cvar::CvarRegistry;

use crate::input::{
    ControllerButtonPreset, ControllerGlyphStyle, GamepadTelemetry, InputKey, InputSettings,
    KeyBindTable, StickLayout, apply_controller_button_preset, apply_stick_layout,
    friendly_action_label,
};
use crate::ui::settings::KEYBIND_CATEGORIES;
use crate::ui::theme::{
    egui_colors, et_button, et_cancel_button, et_primary_button, et_subwindow_with_header,
};

use super::schematic::paint_visual_controller;
use super::{ControllerUiState, STRIP_BG};

pub(super) fn render_device_header_section(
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
                        "Auto follows the last controller used. Select a device to lock it.",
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
                    let selected_device_text = if input.joy.auto_device {
                        format!("Auto: {selected_device_text}")
                    } else {
                        selected_device_text
                    };
                    egui::ComboBox::from_id_salt("controller_device_combo")
                        .selected_text(selected_device_text)
                        .width(combo_w)
                        .show_ui(ui, |ui| {
                            if ui
                                .selectable_label(input.joy.auto_device, "Auto (last used)")
                                .clicked()
                            {
                                input.joy.auto_device = true;
                                let _ = cvars.set_i32("in_joystickNo", -1);
                            }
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
                                    .selectable_label(
                                        !input.joy.auto_device && input.joy.device == dev.index,
                                        label,
                                    )
                                    .clicked()
                                {
                                    input.joy.auto_device = false;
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

                    ui.label("Analog Sticks").on_hover_text(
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

pub(super) fn render_visual_controller_section(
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

pub(super) fn render_presets_section(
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
