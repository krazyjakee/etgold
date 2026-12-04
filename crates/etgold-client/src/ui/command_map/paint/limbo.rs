//! Interactive Limbo command map (`limbo_command_map` / `limbo_command_map_with_territory`).

use bevy_egui::egui;
use etgold_cgame::territory::TerritoryMapOverlayRef;
use etgold_cgame::{ActiveCaptureZoneHud, Team as CgTeam};
use glam::Vec2;

use super::super::icons::{MapIcon, MapIconKind, MapIconPriority};
use super::super::projection::{MapProjection, hit_spawn};
use super::super::{FLAGSIZE_NORMAL, MapCoords};
use super::icons::{MapPaintOptions, paint_map_icons};
use super::territory::{
    TerritoryMapHitKind, format_territory_target_tooltip, hit_territory_target,
    paint_active_capture_zone_bar, territory_target_deployable,
};
use super::textures::{MapPaintScratch, MapShape, MapTextures, paint_map_background, pos, vec};
use crate::ui::theme::egui_colors;

/// Limbo command map (`CG_DrawMap` interactive): whole map north-up, objectives, spawn flags and
/// teammates, with primary-objective animations and hover feedback. Returns the clicked spawn id
/// (`setspawnpt N`).
pub fn limbo_command_map(
    ui: &mut egui::Ui,
    size: egui::Vec2,
    coords: Option<&MapCoords>,
    textures: &MapTextures,
    icons: &[MapIcon],
    now_secs: f64,
    scratch: &mut MapPaintScratch,
) -> Option<u8> {
    limbo_command_map_with_territory(
        ui, size, coords, textures, icons, None, None, now_secs, scratch,
    )
}

/// Limbo command map with optional [`TerritoryMapOverlayRef`] and [`ActiveCaptureZoneHud`] bar.
#[allow(clippy::too_many_arguments)]
pub fn limbo_command_map_with_territory(
    ui: &mut egui::Ui,
    size: egui::Vec2,
    coords: Option<&MapCoords>,
    textures: &MapTextures,
    icons: &[MapIcon],
    territory: Option<TerritoryMapOverlayRef<'_>>,
    active_zone: Option<&ActiveCaptureZoneHud>,
    now_secs: f64,
    scratch: &mut MapPaintScratch,
) -> Option<u8> {
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let painter = ui.painter_at(rect);
    let shape = MapShape::Rect(rect);
    let size_px = Vec2::new(rect.width(), rect.height());
    let Some(coords) = coords else {
        let proj = MapProjection::full_map(&MapCoords::default(), vec(rect.min), size_px);
        paint_map_background(&painter, shape, &proj, None, textures, 1.0, scratch);
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "No command map data",
            egui::FontId::proportional(13.0),
            egui_colors::TEXT_MUTED,
        );
        return None;
    };
    let proj = MapProjection::full_map(coords, vec(rect.min), size_px);
    paint_map_background(&painter, shape, &proj, Some(coords), textures, 1.0, scratch);
    if let Some(overlay) = territory
        && !overlay.regions.is_empty()
    {
        let _ = scratch.paint_territory_overlay(&painter, shape, &proj, overlay, now_secs, true);
    }
    let icon_px = (rect.width() / 352.0 * 6.0 * 2.0).max(8.0);
    paint_map_icons(
        &painter,
        shape,
        &proj,
        textures,
        icons,
        icon_px,
        None,
        MapPaintOptions {
            now_secs,
            draw_fov_cone: true,
            label_primary_objectives: true,
            labels: true,
        },
        scratch,
    );
    if let Some(zone) = active_zone {
        let bar_h = 26.0;
        let bar_rect = egui::Rect::from_min_max(
            egui::pos2(
                rect.left() + 6.0,
                (rect.bottom() - bar_h - 6.0).max(rect.top() + 4.0),
            ),
            egui::pos2(rect.right() - 6.0, rect.bottom() - 6.0),
        );
        paint_active_capture_zone_bar(&painter, bar_rect, zone, now_secs);
    }
    let half = FLAGSIZE_NORMAL * 0.5 * (rect.width() / 352.0).max(0.5);
    let viewer_team = icons
        .iter()
        .find(|ic| ic.kind == MapIconKind::LocalPlayer)
        .map_or(CgTeam::Spectator, |ic| ic.team);
    let mut hover_tip: Option<(String, bool)> = None;
    if let Some(hp) = response.hover_pos() {
        if let Some(spawn_id) = hit_spawn(&scratch.flags, vec(hp), half)
            && let Some((_, flag_pos)) = scratch.flags.iter().find(|(id, _)| *id == spawn_id)
        {
            painter.circle_stroke(
                pos(*flag_pos),
                half * 0.85,
                egui::Stroke::new(1.5, egui_colors::TEXT_PARCHMENT),
            );
            if let Some(flag_icon) = icons.iter().find(|ic| ic.spawn_id == Some(spawn_id)) {
                let clean = etgold_cvar::strip_colors(&flag_icon.label);
                hover_tip = Some((
                    format!("Spawn #{spawn_id}: {}\nClick to deploy here", clean.trim()),
                    false,
                ));
            }
        } else if let Some(overlay) = territory
            && let Some(target) = hit_territory_target(&scratch.territory_targets, vec(hp))
        {
            let deployable = territory_target_deployable(target, viewer_team).is_ok();
            let center = pos(target.pos);
            let ring_r = target.radius.max(7.0);
            if deployable {
                let ring_col = match target.kind {
                    TerritoryMapHitKind::ForwardSpawn => egui_colors::ACCENT_GOLD,
                    TerritoryMapHitKind::RallyPoint => egui_colors::ACCENT_COMPATIBLE,
                    TerritoryMapHitKind::Sector => egui_colors::TEXT_PARCHMENT,
                };
                painter.circle_stroke(center, ring_r, egui::Stroke::new(1.6, ring_col));
            } else if target.cut_off {
                let warn = egui::Color32::from_rgb(0xe8, 0x5c, 0x3f);
                painter.circle_stroke(center, ring_r, egui::Stroke::new(1.6, warn));
                let d = ring_r * 0.55;
                painter.line_segment(
                    [center + egui::vec2(-d, -d), center + egui::vec2(d, d)],
                    egui::Stroke::new(1.4, warn),
                );
                painter.line_segment(
                    [center + egui::vec2(-d, d), center + egui::vec2(d, -d)],
                    egui::Stroke::new(1.4, warn),
                );
            } else {
                painter.circle_stroke(
                    center,
                    ring_r,
                    egui::Stroke::new(1.2, egui_colors::ET_BORDER),
                );
            }
            let tip = format_territory_target_tooltip(overlay, target, viewer_team);
            if !tip.is_empty() {
                hover_tip = Some((tip, target.cut_off && !deployable));
            }
        } else if let Some(obj) = icons
            .iter()
            .filter(|ic| {
                !ic.label.is_empty()
                    && matches!(
                        ic.kind,
                        MapIconKind::Objective
                            | MapIconKind::Construct
                            | MapIconKind::Destruct
                            | MapIconKind::Tank
                            | MapIconKind::Marker
                            | MapIconKind::ObjectiveCarrier
                    )
            })
            .find(|ic| pos(proj.world_to_screen(ic.world)).distance(hp) <= half * 0.9)
        {
            let clean = etgold_cvar::strip_colors(&obj.label);
            let prefix = match obj.priority {
                MapIconPriority::Urgent => "[URGENT] ",
                MapIconPriority::Primary => "[PRIMARY OBJECTIVE] ",
                MapIconPriority::Normal => "",
            };
            hover_tip = Some((format!("{prefix}{}", clean.trim()), false));
        }
    }
    painter.rect_stroke(
        rect,
        2.0,
        egui::Stroke::new(1.5, egui_colors::BORDER_GUNMETAL),
        egui::StrokeKind::Inside,
    );
    let click = response
        .clicked()
        .then(|| response.interact_pointer_pos())
        .flatten();
    if let Some((tip, cut_off_warn)) = hover_tip {
        let border = if cut_off_warn {
            egui::Color32::from_rgb(0xe8, 0x5c, 0x3f)
        } else {
            egui_colors::ET_BORDER
        };
        let _ = response.on_hover_ui(|ui| {
            egui::Frame::new()
                .fill(egui_colors::ET_WINDOW_INGAME_BG)
                .stroke(egui::Stroke::new(1.0, border))
                .corner_radius(egui::CornerRadius::ZERO)
                .inner_margin(egui::Margin::symmetric(6, 4))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(&tip)
                            .monospace()
                            .size(10.5)
                            .color(egui_colors::TEXT_PARCHMENT),
                    );
                });
        });
    }
    let click_pos = vec(click?);
    if let Some(id) = hit_spawn(&scratch.flags, click_pos, half) {
        return Some(id);
    }
    if territory.is_some()
        && let Some(target) = hit_territory_target(&scratch.territory_targets, click_pos)
    {
        return territory_target_deployable(target, viewer_team).ok();
    }
    None
}
