//! Limbo command map: live (`CG_DrawMap` with spawn selection) and offline grid fallback.

use bevy::prelude::*;
use bevy_egui::egui;
use etgold_cgame::Team as CgTeam;

use crate::ui::command_map::{MapPaintScratch, limbo_command_map_with_territory};
use crate::ui::state::{LimboActionEvent, LimboViewModel, MapMarkerKind};
use crate::ui::theme::egui_colors;

use super::panels::spawn_chip_button;
use super::selection::{grid_col_label, grid_row_label, map_norm_to_screen, team_egui_color};
use super::{GRID_COL_LABELS, GRID_ROW_LABELS, LiveMap};

/// Live command map (`CG_DrawMap` interactive) + compact spawnpoint selector buttons.
pub(super) fn render_live_command_map(
    ui: &mut egui::Ui,
    map: &LiveMap<'_>,
    limbo: &LimboViewModel,
    now_secs: f64,
    scratch: &mut MapPaintScratch,
) -> Option<u32> {
    let side = ui.available_width().clamp(220.0, 352.0);
    let coords = map.data.effective_coords(map.state);
    let mut picked = None;

    let territory_overlay = map
        .state
        .territory
        .is_active()
        .then(|| map.state.territory.map_overlay());

    ui.vertical_centered(|ui| {
        picked = limbo_command_map_with_territory(
            ui,
            egui::vec2(side, side),
            coords.as_ref(),
            map.textures,
            map.icons,
            territory_overlay.as_ref(),
            map.state.active_capture_zone.as_ref(),
            now_secs,
            scratch,
        )
        .map(u32::from);
    });

    ui.add_space(5.0);
    let selected = u32::from(map.state.limbo.selected_spawn_point);
    let spectator = matches!(map.live.team, CgTeam::Spectator | CgTeam::Free);
    ui.horizontal_wrapped(|ui| {
        if spawn_chip_button(ui, "Auto (0)", selected == 0) {
            picked = Some(0);
        }
        for s in map.state.spawn_points.values() {
            if !s.active || (!spectator && s.team != map.live.team) {
                continue;
            }
            let id = u32::from(s.index);
            let label = format!("#{id} {}", etgold_cvar::strip_colors(&s.name));
            let is_sel = selected == id || (limbo.selected_spawn_id == id && selected == 0);
            if spawn_chip_button(ui, &label, is_sel) {
                picked = Some(id);
            }
        }
    });
    picked
}

/// Offline tactical Command Map with `A`–`H` / `1`–`8` grid coordinates and clickable spawn pins.
pub(super) fn render_offline_command_map(
    ui: &mut egui::Ui,
    levelshot: Option<egui::TextureId>,
    limbo: &mut LimboViewModel,
    actions: &mut MessageWriter<LimboActionEvent>,
) {
    let side = ui.available_width().clamp(220.0, 340.0);
    let mut clicked_spawn: Option<u32> = None;

    ui.vertical_centered(|ui| {
        let (outer, response) =
            ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::click());
        let painter = ui.painter_at(outer);

        // Reserve 16px top/left strips for A-H and 1-8 tactical grid labels.
        let axis_pad = 16.0;
        let map_rect = egui::Rect::from_min_max(
            egui::pos2(outer.left() + axis_pad, outer.top() + axis_pad),
            outer.max,
        );

        // Backdrop and grid header bars.
        painter.rect_filled(outer, egui::CornerRadius::ZERO, egui_colors::ET_TAB_BG);
        painter.rect_filled(
            map_rect,
            egui::CornerRadius::ZERO,
            egui::Color32::from_rgb(0x16, 0x1d, 0x14),
        );
        if let Some(tex) = levelshot {
            painter.image(
                tex,
                map_rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }

        let cols = GRID_COL_LABELS.len();
        let rows = GRID_ROW_LABELS.len();
        let col_w = map_rect.width() / cols as f32;
        let row_h = map_rect.height() / rows as f32;
        let grid_stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(0x25, 0x30, 0x22));

        for col in 0..cols {
            let x = map_rect.left() + col as f32 * col_w;
            if col > 0 {
                painter.line_segment(
                    [
                        egui::pos2(x, map_rect.top()),
                        egui::pos2(x, map_rect.bottom()),
                    ],
                    grid_stroke,
                );
            }
            if let Some(label) = grid_col_label(col) {
                painter.text(
                    egui::pos2(x + col_w * 0.5, outer.top() + axis_pad * 0.5),
                    egui::Align2::CENTER_CENTER,
                    label,
                    egui::FontId::monospace(9.5),
                    egui_colors::ET_TEXT_HEADER,
                );
            }
        }

        for row in 0..rows {
            let y = map_rect.top() + row as f32 * row_h;
            if row > 0 {
                painter.line_segment(
                    [
                        egui::pos2(map_rect.left(), y),
                        egui::pos2(map_rect.right(), y),
                    ],
                    grid_stroke,
                );
            }
            if let Some(label) = grid_row_label(row) {
                painter.text(
                    egui::pos2(outer.left() + axis_pad * 0.5, y + row_h * 0.5),
                    egui::Align2::CENTER_CENTER,
                    label,
                    egui::FontId::monospace(9.5),
                    egui_colors::ET_TEXT_HEADER,
                );
            }
        }

        painter.rect_stroke(
            map_rect,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, egui_colors::ET_BORDER),
            egui::StrokeKind::Inside,
        );
        painter.rect_stroke(
            outer,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(1.0, egui_colors::ET_BORDER),
            egui::StrokeKind::Inside,
        );

        // Helper to draw a legible tactical tag pill behind map labels, clamped inside `map_rect`.
        let paint_map_tag =
            |pos: egui::Pos2, text: String, font: egui::FontId, fg: egui::Color32| {
                let galley = painter.layout_no_wrap(text, font, fg);
                let pad = egui::vec2(4.0, 1.5);
                let sz = galley.size() + pad * 2.0;
                let cx = pos.x.clamp(
                    map_rect.left() + sz.x * 0.5 + 2.0,
                    map_rect.right() - sz.x * 0.5 - 2.0,
                );
                let cy = pos.y.clamp(
                    map_rect.top() + sz.y * 0.5 + 2.0,
                    map_rect.bottom() - sz.y * 0.5 - 2.0,
                );
                let pill = egui::Rect::from_center_size(egui::pos2(cx, cy), sz);
                painter.rect_filled(
                    pill,
                    egui::CornerRadius::ZERO,
                    egui::Color32::from_rgba_unmultiplied(10, 14, 10, 195),
                );
                painter.galley(pill.min + pad, galley, fg);
            };

        // Objective, hazard, and teammate markers.
        for marker in &limbo.markers {
            let pos = map_norm_to_screen(map_rect, marker.norm_pos);
            let (color, glyph, radius) = match marker.kind {
                MapMarkerKind::Objective => (egui_colors::ACCENT_GOLD, "OBJ", 7.5),
                MapMarkerKind::Teammate => (team_egui_color(marker.team), "•", 4.5),
                MapMarkerKind::LocalPlayer => (egui_colors::ACCENT_COMPATIBLE, "YOU", 6.0),
                MapMarkerKind::Hazard => (egui_colors::ACCENT_CRIMSON, "!", 7.0),
            };
            painter.circle_filled(pos, radius, color);
            painter.circle_stroke(
                pos,
                radius + 1.0,
                egui::Stroke::new(1.0, egui::Color32::from_black_alpha(180)),
            );
            // Offset label above marker, shifting further up if a spawn pin sits right above it.
            let near_spawn_above = limbo.spawn_points.iter().any(|p| {
                let sp = map_norm_to_screen(map_rect, p.norm_pos);
                (sp.x - pos.x).abs() < 64.0 && sp.y <= pos.y && (pos.y - sp.y) < 34.0
            });
            let label_y = if near_spawn_above {
                pos.y + radius + 11.0
            } else {
                pos.y - radius - 10.5
            };
            paint_map_tag(
                egui::pos2(pos.x, label_y),
                format!("{glyph}: {}", marker.label),
                egui::FontId::proportional(10.0),
                egui_colors::TEXT_PARCHMENT,
            );
        }

        // Clickable spawnpoint pins.
        let click_pos = response
            .clicked()
            .then(|| response.interact_pointer_pos())
            .flatten();

        for pin in &limbo.spawn_points {
            let pos = map_norm_to_screen(map_rect, pin.norm_pos);
            let is_selected = limbo.selected_spawn_id == pin.id;
            let pin_color = team_egui_color(pin.team);
            let radius = if is_selected { 10.5 } else { 8.0 };

            painter.circle_filled(pos, radius, pin_color);
            painter.circle_stroke(
                pos,
                radius + 2.0,
                egui::Stroke::new(
                    if is_selected { 2.0 } else { 1.0 },
                    if is_selected {
                        egui_colors::ACCENT_GOLD
                    } else {
                        egui_colors::TEXT_PARCHMENT
                    },
                ),
            );
            painter.text(
                pos,
                egui::Align2::CENTER_CENTER,
                format!("{}", pin.id),
                egui::FontId::monospace(10.0),
                egui_colors::TEXT_PARCHMENT,
            );
            paint_map_tag(
                pos + egui::vec2(0.0, radius + 11.0),
                pin.name.clone(),
                egui::FontId::proportional(10.0),
                if is_selected {
                    egui_colors::ACCENT_GOLD
                } else {
                    egui_colors::TEXT_PARCHMENT
                },
            );

            if let Some(cp) = click_pos
                && cp.distance(pos) <= 18.0
            {
                clicked_spawn = Some(pin.id);
            }
        }
    });

    if let Some(spawn_id) = clicked_spawn {
        limbo.selected_spawn_id = spawn_id;
        actions.write(LimboActionEvent::SelectSpawn(spawn_id));
    }

    ui.add_space(5.0);
    // Compact spawnpoint selector buttons right below the Command Map.
    ui.horizontal_wrapped(|ui| {
        if spawn_chip_button(ui, "Auto (0)", limbo.selected_spawn_id == 0) {
            limbo.selected_spawn_id = 0;
            actions.write(LimboActionEvent::SelectSpawn(0));
        }
        let pins: Vec<(u32, String)> = limbo
            .spawn_points
            .iter()
            .map(|p| (p.id, p.name.clone()))
            .collect();
        for (id, name) in pins {
            let label = format!("#{id} {name}");
            if spawn_chip_button(ui, &label, limbo.selected_spawn_id == id) {
                limbo.selected_spawn_id = id;
                actions.write(LimboActionEvent::SelectSpawn(id));
            }
        }
    });
}
