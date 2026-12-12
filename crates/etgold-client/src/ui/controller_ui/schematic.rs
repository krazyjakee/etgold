//! Painted tactical controller schematic with live input state.

use bevy_egui::egui::{self, Color32, CornerRadius, FontId, Pos2, Rect, Stroke, StrokeKind, Vec2};

use crate::input::movement::JOY_OUTER_BOOST_START;
use crate::input::{
    ControllerGlyphStyle, GamepadTelemetry, InputKey, InputSettings, KeyBindTable, PadKey,
    friendly_action_label,
};
use crate::ui::theme::egui_colors;

use super::{ControllerUiState, SCHEMATIC_BG};

/// Interactive face-button node on the controller schematic.
#[derive(Clone, Copy)]
struct PadNode {
    key: PadKey,
    pos: Pos2,
    radius: f32,
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) fn paint_visual_controller(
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
            [
                Pos2::new(gx, rect.top() + 1.0),
                Pos2::new(gx, rect.bottom() - 1.0),
            ],
            Stroke::new(1.0, grid_col),
        );
        gx += step;
    }
    let mut gy = rect.top() + step;
    while gy < rect.bottom() {
        painter.line_segment(
            [
                Pos2::new(rect.left() + 1.0, gy),
                Pos2::new(rect.right() - 1.0, gy),
            ],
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

    // Tactical angular controller chassis silhouette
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

    // Sharp Analog Triggers (LT / RT) with live pull bar & threshold tick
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

    // Sharp Shoulder Bumpers (LB / RB)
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

    // Left & Right Analog Sticks (deadzone, boost ring & live thumbcap)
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

    // Sharp 4-Way D-Pad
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

    // Center System Buttons (Back / Guide / Start — sharp tactical tiles)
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
        if let Some(id) = crate::ui::brand::small_emblem(ui.ctx()) {
            painter.image(
                id,
                grect.shrink(1.5),
                Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            painter.text(
                guide_pos,
                egui::Align2::CENTER_CENTER,
                "ET",
                FontId::monospace(7.5 * s),
                egui_colors::ET_TEXT_HEADER,
            );
        }
    }

    // Face Buttons (restrained tactical discs with muted glyph ring)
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

    // Left & right binding callout columns (pointer line only for hovered / selected / pressed
    // controls).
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
