use bevy_egui::egui;
use etgold_cgame::vehicles::{VehicleHudSeat, VehicleHudState};

use crate::i18n::tr_shared;

use super::super::theme::egui_colors;

/// Sharp-cornered recessed W:ET tactical gauge bar (`ET_FLAP_BG` track, 1px `ET_BORDER` frame,
/// centered bold monospace readout).
pub(super) fn paint_tactical_gauge(
    ui: &mut egui::Ui,
    fraction: f32,
    height: f32,
    fill: egui::Color32,
    label: &str,
    font_size: f32,
) {
    let width = ui.available_width().max(80.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::ZERO, egui_colors::ET_FLAP_BG);

    let clamped = fraction.clamp(0.0, 1.0);
    if clamped > 0.0 {
        let fill_rect = egui::Rect::from_min_size(
            rect.min + egui::vec2(1.0, 1.0),
            egui::vec2(
                (rect.width() - 2.0) * clamped,
                (rect.height() - 2.0).max(1.0),
            ),
        );
        painter.rect_filled(fill_rect, egui::CornerRadius::ZERO, fill);
        painter.line_segment(
            [fill_rect.left_top(), fill_rect.right_top()],
            egui::Stroke::new(
                1.0,
                egui::Color32::from_rgba_unmultiplied(255, 255, 255, 42),
            ),
        );
    }

    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, egui_colors::ET_BORDER),
        egui::StrokeKind::Inside,
    );

    let font = egui::FontId::monospace(font_size);
    let shadow_pos = rect.center() + egui::vec2(1.0, 1.0);
    painter.text(
        shadow_pos,
        egui::Align2::CENTER_CENTER,
        label,
        font.clone(),
        egui::Color32::from_rgba_unmultiplied(0, 0, 0, 185),
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        font,
        egui_colors::ET_TEXT_HOVER,
    );
}

/// Top-down tactical Tank hull-vs-turret orientation schematic.
///
/// Up (`-Y` on screen) is always the current turret/gun direction; the hull box and tracks rotate
/// by `turret_rel_yaw_deg` so the driver can tell at a glance where the chassis will move when
/// pressing W/S.
pub(super) fn paint_tank_orientation_schematic(
    ui: &mut egui::Ui,
    turret_rel_yaw_deg: f32,
    turret_yaw_limits_deg: Option<(f32, f32)>,
    cannon_ready: bool,
    size: f32,
) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, egui::CornerRadius::ZERO, egui_colors::ET_FLAP_BG);
    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.0, egui_colors::ET_BORDER),
        egui::StrokeKind::Inside,
    );

    let center = rect.center();
    let tick = egui::Stroke::new(1.0, egui_colors::BORDER_GUNMETAL);
    painter.line_segment(
        [
            egui::pos2(center.x, rect.top() + 2.0),
            egui::pos2(center.x, rect.top() + 6.0),
        ],
        tick,
    );
    painter.line_segment(
        [
            egui::pos2(center.x, rect.bottom() - 2.0),
            egui::pos2(center.x, rect.bottom() - 6.0),
        ],
        tick,
    );

    // If turret is rotated +theta left of hull, hull points +theta right (clockwise) on screen.
    let rad = turret_rel_yaw_deg.to_radians();
    let (sin_a, cos_a) = rad.sin_cos();
    let rot = |x: f32, y: f32| -> egui::Pos2 {
        egui::pos2(
            center.x + x * cos_a - y * sin_a,
            center.y + x * sin_a + y * cos_a,
        )
    };

    let hw = size * 0.21;
    let hl = size * 0.32;
    let hull_pts = vec![rot(-hw, -hl), rot(hw, -hl), rot(hw, hl), rot(-hw, hl)];
    painter.add(egui::Shape::convex_polygon(
        hull_pts,
        egui::Color32::from_rgba_unmultiplied(62, 74, 65, 190),
        egui::Stroke::new(1.2, egui_colors::ET_TEXT_HEADER),
    ));

    let track_stroke = egui::Stroke::new(2.2, egui_colors::TEXT_MUTED);
    painter.line_segment([rot(-hw - 2.0, -hl), rot(-hw - 2.0, hl)], track_stroke);
    painter.line_segment([rot(hw + 2.0, -hl), rot(hw + 2.0, hl)], track_stroke);

    let front_stroke = egui::Stroke::new(1.4, egui_colors::TEXT_PARCHMENT);
    painter.line_segment(
        [rot(-hw * 0.55, -hl + 4.0), rot(0.0, -hl - 1.5)],
        front_stroke,
    );
    painter.line_segment(
        [rot(hw * 0.55, -hl + 4.0), rot(0.0, -hl - 1.5)],
        front_stroke,
    );

    if let Some((yaw_min, yaw_max)) = turret_yaw_limits_deg {
        let arc_r = size * 0.44;
        let arc_stroke = egui::Stroke::new(
            1.0,
            egui::Color32::from_rgba_unmultiplied(0xd4, 0xb0, 0x5c, 130),
        );
        for limit_deg in [yaw_min, yaw_max] {
            let (s, c) = limit_deg.to_radians().sin_cos();
            let tip = rot(-arc_r * s, -arc_r * c);
            painter.line_segment([center, tip], arc_stroke);
        }
    }

    let turret_color = if cannon_ready {
        egui_colors::ACCENT_GOLD
    } else {
        egui::Color32::from_rgb(0xb8, 0x86, 0x3b)
    };
    let turret_r = size * 0.13;
    painter.circle_filled(center, turret_r, egui_colors::ET_LIMBO_PLATE);
    painter.circle_stroke(center, turret_r, egui::Stroke::new(1.3, turret_color));
    painter.line_segment(
        [
            egui::pos2(center.x, center.y - turret_r),
            egui::pos2(center.x, rect.top() + 5.0),
        ],
        egui::Stroke::new(2.2, turret_color),
    );
}

/// Render the seat number, status, role, occupant and exposure on one line.
pub(super) fn render_crew_seat_row(
    ui: &mut egui::Ui,
    seat: &VehicleHudSeat,
    occupant: Option<&str>,
    row_idx: usize,
    ts: f32,
) {
    let row_bg = if seat.is_local_player {
        egui_colors::ET_SCOREBOARD_SELF_ROW
    } else if row_idx.is_multiple_of(2) {
        egui_colors::ET_ROW_DARK
    } else {
        egui_colors::ET_ROW_ALT
    };
    let row_border = if seat.is_local_player {
        egui_colors::ACCENT_GOLD.gamma_multiply(0.55)
    } else {
        egui::Color32::TRANSPARENT
    };

    egui::Frame::new()
        .fill(row_bg)
        .stroke(egui::Stroke::new(1.0, row_border))
        .corner_radius(egui::CornerRadius::ZERO)
        .inner_margin(egui::Margin::symmetric(5, 2))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0 * ts;

                let badge_sz = (15.0 * ts).clamp(13.0, 20.0);
                let (badge_rect, _) =
                    ui.allocate_exact_size(egui::vec2(badge_sz, badge_sz), egui::Sense::hover());
                let bp = ui.painter();
                bp.rect_filled(
                    badge_rect,
                    egui::CornerRadius::ZERO,
                    if seat.is_local_player {
                        egui::Color32::from_rgb(0x2d, 0x34, 0x28)
                    } else {
                        egui_colors::ET_FLAP_BG
                    },
                );
                bp.rect_stroke(
                    badge_rect,
                    egui::CornerRadius::ZERO,
                    egui::Stroke::new(
                        1.0,
                        if seat.is_local_player {
                            egui_colors::ACCENT_GOLD
                        } else {
                            egui_colors::ET_BORDER
                        },
                    ),
                    egui::StrokeKind::Inside,
                );
                bp.text(
                    badge_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    format!("{}", seat.index + 1),
                    egui::FontId::monospace(10.0 * ts),
                    if seat.is_local_player {
                        egui_colors::ACCENT_GOLD
                    } else if seat.occupied {
                        egui_colors::TEXT_PARCHMENT
                    } else {
                        egui_colors::TEXT_MUTED
                    },
                );

                let led_sz = (8.0 * ts).clamp(7.0, 11.0);
                let (led_rect, _) =
                    ui.allocate_exact_size(egui::vec2(led_sz, led_sz), egui::Sense::hover());
                let lp = ui.painter();
                let c = led_rect.center();
                let r = led_sz * 0.45;
                lp.circle_filled(c, r + 0.8, egui_colors::ET_LIMBO_BEVEL_DARK);
                let led_color = if seat.is_local_player {
                    egui_colors::ET_LED_GREEN_ON
                } else if seat.occupied {
                    egui_colors::ACCENT_GOLD
                } else {
                    egui::Color32::from_rgb(0x2c, 0x31, 0x2d)
                };
                lp.circle_filled(c, r, led_color);

                let name_color = if seat.is_local_player {
                    egui_colors::ET_TEXT_HOVER
                } else if seat.occupied {
                    egui_colors::TEXT_PARCHMENT
                } else {
                    egui_colors::TEXT_MUTED
                };
                let mut label_text = egui::RichText::new(seat.label.to_ascii_uppercase())
                    .size(10.5 * ts)
                    .color(name_color);
                if seat.is_local_player {
                    label_text = label_text.strong();
                }
                // Leave room for the occupant even with long custom seat labels.
                ui.scope(|ui| {
                    if occupant.is_some() {
                        let fraction = if seat.exposed { 0.44 } else { 0.5 };
                        ui.set_max_width(ui.available_width() * fraction);
                    }
                    ui.add(egui::Label::new(label_text).truncate());
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if seat.exposed {
                        egui::Frame::new()
                            .fill(egui::Color32::from_rgba_unmultiplied(0xb8, 0x22, 0x1e, 48))
                            .stroke(egui::Stroke::new(
                                1.0,
                                egui_colors::ACCENT_CRIMSON.gamma_multiply(0.8),
                            ))
                            .corner_radius(egui::CornerRadius::ZERO)
                            .inner_margin(egui::Margin::symmetric(4, 0))
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new(tr_shared("EXPOSED").as_ref())
                                        .size(8.5 * ts)
                                        .strong()
                                        .color(egui::Color32::from_rgb(0xe8, 0x7c, 0x74)),
                                );
                            });
                    }
                    if let Some(name) = occupant {
                        let color = if seat.is_local_player {
                            egui_colors::ACCENT_GOLD
                        } else {
                            egui_colors::ET_TEXT_HOVER
                        };
                        let text = egui::RichText::new(name).size(11.0 * ts).color(color);
                        ui.add(egui::Label::new(text).truncate());
                    }
                });
            });
        });
}

/// First-Person Tank Gunner Optic overlay: just the cannon reload caption under the standard
/// crosshair (no stadia lines, so the circle crosshair alone marks the shell's flat trajectory).
pub(super) fn render_tank_optic_reticle(ctx: &egui::Context, state: &VehicleHudState, ts: f32) {
    let rect = ctx.content_rect();
    let center = rect.center();
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::new("etgold_tank_optic_reticle"),
    ));
    let span = 92.0 * ts;

    let status = if state.cannon_ready {
        tr_shared("READY").to_string()
    } else {
        format!("{:.1}S", state.cannon_reload_remaining_secs)
    };
    let status_color = if state.cannon_ready {
        egui_colors::ACCENT_GOLD
    } else {
        egui_colors::ACCENT_CRIMSON
    };
    painter.text(
        egui::pos2(center.x, center.y + span * 0.85),
        egui::Align2::CENTER_TOP,
        status,
        egui::FontId::monospace(10.5 * ts),
        status_color,
    );
}
