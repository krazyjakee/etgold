//! Interactive Limbo command map (`limbo_command_map` / `limbo_command_map_with_territory` /
//! `limbo_command_map_interactive`).

use bevy_egui::egui;
use etgold_cgame::territory::TerritoryMapOverlayRef;
use etgold_cgame::{ActiveCaptureZoneHud, Team as CgTeam, TerritoryRegionView};
use glam::Vec2;

use super::super::icons::{MapIcon, MapIconKind, MapIconPriority};
use super::super::projection::{MapProjection, hit_spawn};
use super::super::{FLAGSIZE_NORMAL, MapCoords};
use super::icons::{MapPaintOptions, color_with_alpha, objective_breathe_alpha, paint_map_icons};
use super::territory::{
    TerritoryMapHitKind, TerritoryMapTarget, format_territory_target_tooltip, hit_territory_target,
    paint_active_capture_zone_bar, territory_target_deployable,
};
use super::textures::{MapPaintScratch, MapShape, MapTextures, paint_map_background, pos, vec};
use crate::audio::{UiAudioCue, queue_egui_ui_audio};
use crate::ui::theme::egui_colors;

/// Duration (seconds) of the expanding click-confirmation ripple ring on the Limbo map.
pub const SPAWN_RIPPLE_SECS: f32 = 0.55;
/// Duration (seconds) of the top confirmation/rejection status banner on the Limbo map.
pub const SPAWN_BANNER_SECS: f32 = 2.6;

/// `egui::Context` temp-data key storing the last hovered Limbo map spawn target key so hover
/// audio ticks once per target entry rather than every frame.
const LIMBO_MAP_HOVER_KEY: &str = "etgold_limbo_map_hover_target";

/// Result of clicking on the interactive Limbo command map.
#[derive(Debug, Clone, PartialEq)]
pub enum LimboMapClick {
    /// Player clicked a valid, deployable spawn flag or territory deploy target.
    Selected {
        /// `setspawnpt` spawn ID (`1..=192`).
        spawn_id: u8,
        /// Clean human-readable label of the selected spawn area.
        label: String,
        /// World-space XY position of the selected spawn target.
        world_pos: Vec2,
    },
    /// Player clicked an unavailable spawn area (enemy, neutral, cut off, or inactive).
    Rejected {
        /// Human-readable reason shown in the map banner.
        reason: String,
        /// World-space XY position of the clicked target.
        world_pos: Vec2,
    },
}

/// Active click-confirmation ripple animation and status banner shown briefly after clicking.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimboRecentClick<'a> {
    /// Seconds elapsed since the click (`>= 0.0`).
    pub age_secs: f32,
    /// Status banner message displayed near the top of the command map.
    pub message: &'a str,
    /// `true` when the click was rejected (denied styling).
    pub rejected: bool,
    /// Optional world-space XY position for the expanding click ripple ring.
    pub world_pos: Option<Vec2>,
}

/// Visual spawn-selection state rendered on top of the interactive Limbo command map.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LimboMapFeedback<'a> {
    /// Currently selected spawn ID (`0` = auto, `1..=192` = explicit spawn target).
    pub selected_spawn_id: u8,
    /// Optional recent click confirmation/rejection animation and banner.
    pub recent_click: Option<LimboRecentClick<'a>>,
}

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
    match limbo_command_map_interactive(
        ui,
        size,
        coords,
        textures,
        icons,
        territory,
        active_zone,
        now_secs,
        LimboMapFeedback::default(),
        scratch,
    ) {
        Some(LimboMapClick::Selected { spawn_id, .. }) => Some(spawn_id),
        _ => None,
    }
}

/// Limbo command map with territory overlay, full-area click/hover selection, clear selected-spawn
/// indicators, click confirmation ripple + banner, and stock W:ET UI audio cues.
#[allow(clippy::too_many_arguments)]
pub fn limbo_command_map_interactive(
    ui: &mut egui::Ui,
    size: egui::Vec2,
    coords: Option<&MapCoords>,
    textures: &MapTextures,
    icons: &[MapIcon],
    territory: Option<TerritoryMapOverlayRef<'_>>,
    active_zone: Option<&ActiveCaptureZoneHud>,
    now_secs: f64,
    feedback: LimboMapFeedback<'_>,
    scratch: &mut MapPaintScratch,
) -> Option<LimboMapClick> {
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

    let half = FLAGSIZE_NORMAL * 0.5 * (rect.width() / 352.0).max(0.5);
    let viewer_team = icons
        .iter()
        .find(|ic| ic.kind == MapIconKind::LocalPlayer)
        .map_or(CgTeam::Spectator, |ic| ic.team);

    // Highlight the currently selected spawn area / flag unmistakably on the map.
    if feedback.selected_spawn_id > 0 {
        paint_selected_spawn_indicator(
            &painter,
            rect,
            &proj,
            territory,
            scratch,
            feedback.selected_spawn_id,
            half,
            now_secs,
        );
    }

    let mut hover_tip: Option<(String, bool)> = None;
    let mut hovered_deploy_key: u32 = 0;
    let mut hover_cursor: Option<egui::CursorIcon> = None;

    if let Some(hp) = response.hover_pos() {
        let hp_v = vec(hp);
        if let Some(spawn_id) = hit_spawn(&scratch.flags, hp_v, half)
            && let Some((_, flag_pos)) = scratch.flags.iter().find(|(id, _)| *id == spawn_id)
        {
            hovered_deploy_key = u32::from(spawn_id);
            hover_cursor = Some(egui::CursorIcon::PointingHand);
            painter.circle_stroke(
                pos(*flag_pos),
                half * 0.85,
                egui::Stroke::new(1.8, egui_colors::ACCENT_GOLD),
            );
            if let Some(flag_icon) = icons.iter().find(|ic| ic.spawn_id == Some(spawn_id)) {
                let clean = etgold_cvar::strip_colors(&flag_icon.label);
                let status = if feedback.selected_spawn_id == spawn_id {
                    "Selected spawn point"
                } else {
                    "Click to deploy here"
                };
                hover_tip = Some((
                    format!("Spawn #{spawn_id}: {}\n{status}", clean.trim()),
                    false,
                ));
            }
        } else if let Some(overlay) = territory
            && let Some(target) = hit_territory_target(&scratch.territory_targets, hp_v)
        {
            let deployable = territory_target_deployable(target, viewer_team).is_ok();
            if deployable {
                hovered_deploy_key = 1000 + u32::from(target.spawn_id);
                hover_cursor = Some(egui::CursorIcon::PointingHand);
            } else {
                hover_cursor = Some(egui::CursorIcon::NotAllowed);
            }
            paint_territory_hover(
                &painter,
                &proj,
                overlay,
                target,
                deployable,
                feedback.selected_spawn_id == target.spawn_id,
            );
            let mut tip = format_territory_target_tooltip(overlay, target, viewer_team);
            if deployable && feedback.selected_spawn_id == target.spawn_id {
                tip.push_str("\n[CURRENTLY SELECTED SPAWN]");
            }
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
        } else if let Some(overlay) = territory
            && let Some(target) = hit_territory_footprint(overlay, &proj, hp)
        {
            let deployable = territory_target_deployable(target, viewer_team).is_ok();
            if deployable {
                hovered_deploy_key = 1000 + u32::from(target.spawn_id);
                hover_cursor = Some(egui::CursorIcon::PointingHand);
            } else {
                hover_cursor = Some(egui::CursorIcon::NotAllowed);
            }
            paint_territory_hover(
                &painter,
                &proj,
                overlay,
                target,
                deployable,
                feedback.selected_spawn_id == target.spawn_id,
            );
            let mut tip = format_territory_target_tooltip(overlay, target, viewer_team);
            if deployable && feedback.selected_spawn_id == target.spawn_id {
                tip.push_str("\n[CURRENTLY SELECTED SPAWN]");
            }
            if !tip.is_empty() {
                hover_tip = Some((tip, target.cut_off && !deployable));
            }
        } else if let Some(overlay) = territory
            && let Some(inactive) = hit_inactive_territory_region(overlay, &proj, hp)
        {
            hover_cursor = Some(egui::CursorIcon::NotAllowed);
            let name = clean_region_name(inactive);
            hover_tip = Some((
                format!(
                    "{name} [INACTIVE]\n\
                     Disabled this round (small-population layout — requires more players)"
                ),
                false,
            ));
        }
        ui.ctx()
            .set_cursor_icon(hover_cursor.unwrap_or(egui::CursorIcon::Default));
    }

    // Play stock W:ET hover tick once when pointer enters a new deployable spawn target.
    let hover_id = egui::Id::new(LIMBO_MAP_HOVER_KEY);
    let entered_deploy_target = ui.ctx().data_mut(|data| {
        let prev = data.get_temp::<u32>(hover_id).unwrap_or(0);
        if hovered_deploy_key != prev {
            data.insert_temp(hover_id, hovered_deploy_key);
            hovered_deploy_key != 0
        } else {
            false
        }
    });
    if entered_deploy_target {
        queue_egui_ui_audio(ui.ctx(), UiAudioCue::Hover);
    }

    // Expanding click-confirmation ripple ring & top status banner.
    if let Some(recent) = feedback.recent_click {
        paint_click_confirmation(&painter, rect, &proj, recent);
    }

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

    let click_pos_px = click?;
    let click_pos = vec(click_pos_px);

    if let Some(id) = hit_spawn(&scratch.flags, click_pos, half) {
        queue_egui_ui_audio(ui.ctx(), UiAudioCue::Select);
        let flag_icon = icons.iter().find(|ic| ic.spawn_id == Some(id));
        let label = flag_icon
            .map(|ic| etgold_cvar::strip_colors(&ic.label).trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("Spawn #{id}"));
        let world_pos = flag_icon.map_or(Vec2::ZERO, |ic| ic.world);
        return Some(LimboMapClick::Selected {
            spawn_id: id,
            label,
            world_pos,
        });
    }

    if let Some(overlay) = territory {
        if let Some(target) = hit_territory_target(&scratch.territory_targets, click_pos)
            .or_else(|| hit_territory_footprint(overlay, &proj, click_pos_px))
        {
            let region = overlay
                .regions
                .iter()
                .find(|r| r.index == target.region_index);
            let world_pos = region.map_or(Vec2::ZERO, |r| r.center.truncate());
            let label = territory_target_label(overlay, target);
            return match territory_target_deployable(target, viewer_team) {
                Ok(spawn_id) => {
                    queue_egui_ui_audio(ui.ctx(), UiAudioCue::Select);
                    Some(LimboMapClick::Selected {
                        spawn_id,
                        label,
                        world_pos,
                    })
                }
                Err(reason) => {
                    queue_egui_ui_audio(ui.ctx(), UiAudioCue::Cancel);
                    Some(LimboMapClick::Rejected {
                        reason: format!("{label}: {reason}"),
                        world_pos,
                    })
                }
            };
        }
        if let Some(inactive) = hit_inactive_territory_region(overlay, &proj, click_pos_px) {
            queue_egui_ui_audio(ui.ctx(), UiAudioCue::Cancel);
            let name = clean_region_name(inactive);
            return Some(LimboMapClick::Rejected {
                reason: format!("{name}: inactive this round (low player count)"),
                world_pos: inactive.center.truncate(),
            });
        }
    }

    None
}

fn clean_region_name(region: &TerritoryRegionView) -> String {
    let stripped = etgold_cvar::strip_colors(&region.name);
    if stripped.trim().is_empty() {
        format!("Sector {}", region.index + 1)
    } else {
        stripped.trim().to_owned()
    }
}

fn territory_target_label(
    overlay: TerritoryMapOverlayRef<'_>,
    target: TerritoryMapTarget,
) -> String {
    let name = overlay
        .regions
        .iter()
        .find(|r| r.index == target.region_index)
        .map_or_else(
            || format!("Sector {}", target.region_index + 1),
            clean_region_name,
        );
    match target.kind {
        TerritoryMapHitKind::ForwardSpawn => format!("{name} [FWD]"),
        TerritoryMapHitKind::RallyPoint => format!("{name} [RALLY]"),
        TerritoryMapHitKind::Sector if target.is_hq_team.is_some() => format!("{name} [HQ]"),
        TerritoryMapHitKind::Sector => name,
    }
}

/// Screen-space bounding rect of a territory region footprint under north-up full-map projection.
fn region_screen_rect(proj: &MapProjection, region: &TerritoryRegionView) -> Option<egui::Rect> {
    let c = region.center.truncate();
    let [hx, hy] = region.half_extents_xy;
    if !c.is_finite() || !hx.is_finite() || !hy.is_finite() || hx <= 0.0 || hy <= 0.0 {
        return None;
    }
    let pts = [
        pos(proj.world_to_screen(Vec2::new(c.x - hx, c.y - hy))),
        pos(proj.world_to_screen(Vec2::new(c.x + hx, c.y - hy))),
        pos(proj.world_to_screen(Vec2::new(c.x + hx, c.y + hy))),
        pos(proj.world_to_screen(Vec2::new(c.x - hx, c.y + hy))),
    ];
    if pts.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
        return None;
    }
    let min_x = pts.iter().map(|p| p.x).fold(f32::INFINITY, f32::min);
    let max_x = pts.iter().map(|p| p.x).fold(f32::NEG_INFINITY, f32::max);
    let min_y = pts.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
    let max_y = pts.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max);
    Some(egui::Rect::from_min_max(
        egui::pos2(min_x, min_y),
        egui::pos2(max_x, max_y),
    ))
}

/// Hit-tests `cursor` against active territory region footprints (picking closest center if
/// overlapping), returning a [`TerritoryMapTarget`] for the sector.
pub(crate) fn hit_territory_footprint(
    overlay: TerritoryMapOverlayRef<'_>,
    proj: &MapProjection,
    cursor: egui::Pos2,
) -> Option<TerritoryMapTarget> {
    let cursor_v = vec(cursor);
    overlay
        .regions
        .iter()
        .filter(|r| !r.inactive)
        .filter_map(|r| {
            let footprint = region_screen_rect(proj, r)?;
            if !footprint.contains(cursor) {
                return None;
            }
            let center = proj.world_to_screen(r.center.truncate());
            let d2 = center.distance_squared(cursor_v);
            let node_r = if r.is_hq_team.is_some() { 9.0 } else { 7.0 };
            let target = TerritoryMapTarget {
                region_index: r.index,
                kind: TerritoryMapHitKind::Sector,
                pos: center,
                radius: node_r + 3.0,
                spawn_id: (r.index as u32 + 1).min(64) as u8,
                cut_off: r.cut_off,
                owner: r.owner,
                is_hq_team: r.is_hq_team,
            };
            Some((target, d2))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(t, _)| t)
}

/// Hit-tests `cursor` against inactive (small-population) territory regions so hovering/clicking
/// them can explain why they are disabled this round.
fn hit_inactive_territory_region<'a>(
    overlay: TerritoryMapOverlayRef<'a>,
    proj: &MapProjection,
    cursor: egui::Pos2,
) -> Option<&'a TerritoryRegionView> {
    let cursor_v = vec(cursor);
    overlay
        .regions
        .iter()
        .filter(|r| r.inactive)
        .filter_map(|r| {
            let center = proj.world_to_screen(r.center.truncate());
            let inside_footprint =
                region_screen_rect(proj, r).is_some_and(|rc| rc.contains(cursor));
            let near_node = center.distance_squared(cursor_v) <= 12.0 * 12.0;
            (inside_footprint || near_node).then(|| (r, center.distance_squared(cursor_v)))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(r, _)| r)
}

/// Paints hover highlight around a territory target node and its parent region footprint.
fn paint_territory_hover(
    painter: &egui::Painter,
    proj: &MapProjection,
    overlay: TerritoryMapOverlayRef<'_>,
    target: TerritoryMapTarget,
    deployable: bool,
    already_selected: bool,
) {
    let center = pos(target.pos);
    let ring_r = target.radius.max(7.0);
    if deployable {
        let ring_col = match target.kind {
            TerritoryMapHitKind::ForwardSpawn => egui_colors::ACCENT_GOLD,
            TerritoryMapHitKind::RallyPoint => egui_colors::ACCENT_COMPATIBLE,
            TerritoryMapHitKind::Sector => egui_colors::TEXT_PARCHMENT,
        };
        if target.kind == TerritoryMapHitKind::Sector
            && !already_selected
            && let Some(region) = overlay
                .regions
                .iter()
                .find(|r| r.index == target.region_index)
            && let Some(footprint) = region_screen_rect(proj, region)
        {
            painter.rect_filled(
                footprint,
                egui::CornerRadius::ZERO,
                color_with_alpha(egui_colors::ACCENT_GOLD, 0.08),
            );
            painter.rect_stroke(
                footprint,
                egui::CornerRadius::ZERO,
                egui::Stroke::new(1.5, color_with_alpha(egui_colors::ACCENT_GOLD, 0.72)),
                egui::StrokeKind::Inside,
            );
        }
        painter.circle_stroke(center, ring_r, egui::Stroke::new(1.8, ring_col));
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
}

/// Paints an unmistakable tactical spawn-lock reticle (footprint glow, breathing gold halo,
/// corner brackets, and `SPAWN` badge) on the currently selected territory target or spawn flag.
#[allow(clippy::too_many_arguments)]
fn paint_selected_spawn_indicator(
    painter: &egui::Painter,
    map_rect: egui::Rect,
    proj: &MapProjection,
    territory: Option<TerritoryMapOverlayRef<'_>>,
    scratch: &MapPaintScratch,
    selected_spawn_id: u8,
    flag_half: f32,
    now_secs: f64,
) {
    let breathe = 0.65 + 0.35 * objective_breathe_alpha(now_secs, false);

    if let Some(overlay) = territory
        && let Some(target) = scratch
            .territory_targets
            .iter()
            .copied()
            .find(|t| t.spawn_id == selected_spawn_id)
    {
        // Highlight the selected sector's entire footprint so the chosen deploy area pops.
        if let Some(region) = overlay
            .regions
            .iter()
            .find(|r| r.index == target.region_index)
            && let Some(footprint) = region_screen_rect(proj, region)
        {
            painter.rect_filled(
                footprint,
                egui::CornerRadius::ZERO,
                color_with_alpha(egui_colors::ACCENT_GOLD, 0.12),
            );
            painter.rect_stroke(
                footprint,
                egui::CornerRadius::ZERO,
                egui::Stroke::new(2.0, color_with_alpha(egui_colors::ACCENT_GOLD, breathe)),
                egui::StrokeKind::Inside,
            );
        }
        let badge = match target.kind {
            TerritoryMapHitKind::ForwardSpawn => "FWD SPAWN",
            TerritoryMapHitKind::RallyPoint => "RALLY",
            TerritoryMapHitKind::Sector => "SPAWN",
        };
        let accent = match target.kind {
            TerritoryMapHitKind::RallyPoint => egui_colors::ACCENT_COMPATIBLE,
            _ => egui_colors::ACCENT_GOLD,
        };
        let base_r = match target.kind {
            TerritoryMapHitKind::Sector => target.radius.max(10.0),
            TerritoryMapHitKind::ForwardSpawn | TerritoryMapHitKind::RallyPoint => 7.5,
        };
        paint_spawn_reticle(
            painter,
            map_rect,
            pos(target.pos),
            base_r,
            accent,
            breathe,
            badge,
        );
        return;
    }

    if let Some((_, flag_pos)) = scratch
        .flags
        .iter()
        .find(|(id, _)| *id == selected_spawn_id)
    {
        paint_spawn_reticle(
            painter,
            map_rect,
            pos(*flag_pos),
            (flag_half * 0.78).max(10.0),
            egui_colors::ACCENT_GOLD,
            breathe,
            "SPAWN",
        );
    }
}

/// Draws a high-contrast tactical selection reticle (dark backing ring, breathing accent ring,
/// four corner brackets, and a clamped badge pill above the marker).
pub(crate) fn paint_spawn_reticle(
    painter: &egui::Painter,
    map_rect: egui::Rect,
    center: egui::Pos2,
    radius: f32,
    accent: egui::Color32,
    breathe: f32,
    badge_text: &str,
) {
    let ring_r = radius + 2.0;
    painter.circle_stroke(
        center,
        ring_r,
        egui::Stroke::new(3.6, egui::Color32::from_rgba_unmultiplied(10, 14, 10, 215)),
    );
    painter.circle_stroke(
        center,
        ring_r,
        egui::Stroke::new(2.0, color_with_alpha(accent, breathe)),
    );

    // Four military corner brackets framing the spawn point.
    let br = ring_r + 3.5;
    let arm = (radius * 0.45).clamp(4.0, 6.5);
    let bracket_stroke =
        egui::Stroke::new(1.6, color_with_alpha(egui_colors::TEXT_PARCHMENT, 0.92));
    for (sx, sy) in [(-1.0_f32, -1.0_f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        let corner = center + egui::vec2(sx * br, sy * br);
        painter.line_segment(
            [corner, corner + egui::vec2(-sx * arm, 0.0)],
            bracket_stroke,
        );
        painter.line_segment(
            [corner, corner + egui::vec2(0.0, -sy * arm)],
            bracket_stroke,
        );
    }

    // Compact "SPAWN" tag pill anchored above the reticle, clamped inside the map rect.
    let galley =
        painter.layout_no_wrap(badge_text.to_owned(), egui::FontId::monospace(8.5), accent);
    let pad = egui::vec2(4.0, 1.5);
    let sz = galley.size() + pad * 2.0;
    let desired_y = center.y - br - sz.y * 0.5 - 2.0;
    let clamped_x = center.x.clamp(
        map_rect.left() + sz.x * 0.5 + 3.0,
        (map_rect.right() - sz.x * 0.5 - 3.0).max(map_rect.left() + sz.x * 0.5 + 3.0),
    );
    let clamped_y = desired_y.clamp(
        map_rect.top() + sz.y * 0.5 + 3.0,
        (map_rect.bottom() - sz.y * 0.5 - 3.0).max(map_rect.top() + sz.y * 0.5 + 3.0),
    );
    let pill = egui::Rect::from_center_size(egui::pos2(clamped_x, clamped_y), sz);
    painter.rect_filled(
        pill,
        egui::CornerRadius::ZERO,
        egui::Color32::from_rgba_unmultiplied(12, 16, 11, 235),
    );
    painter.rect_stroke(
        pill,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.1, color_with_alpha(accent, breathe)),
        egui::StrokeKind::Inside,
    );
    painter.galley(pill.min + pad, galley, accent);
}

/// Paints the transient expanding click ripple and top confirmation/rejection banner.
fn paint_click_confirmation(
    painter: &egui::Painter,
    map_rect: egui::Rect,
    proj: &MapProjection,
    recent: LimboRecentClick<'_>,
) {
    if recent.age_secs < 0.0 {
        return;
    }

    if recent.age_secs < SPAWN_RIPPLE_SECS
        && let Some(world) = recent.world_pos
    {
        let center = pos(proj.world_to_screen(world));
        if map_rect.contains(center) {
            paint_click_ripple_at(painter, center, recent.age_secs, recent.rejected);
        }
    }

    if recent.age_secs < SPAWN_BANNER_SECS && !recent.message.is_empty() {
        paint_spawn_status_banner(
            painter,
            map_rect,
            recent.message,
            recent.age_secs,
            recent.rejected,
        );
    }
}

/// Paints an expanding confirmation ripple (or crimson-orange denied X flash) at screen `center`.
pub(crate) fn paint_click_ripple_at(
    painter: &egui::Painter,
    center: egui::Pos2,
    age_secs: f32,
    rejected: bool,
) {
    let t = (age_secs / SPAWN_RIPPLE_SECS).clamp(0.0, 1.0);
    let ease = 1.0 - (1.0 - t).powi(3);
    let alpha = (1.0 - t).powi(2);
    if alpha <= 0.01 {
        return;
    }
    if rejected {
        let warn = egui::Color32::from_rgb(0xe8, 0x5c, 0x3f);
        painter.circle_stroke(
            center,
            9.0 + ease * 16.0,
            egui::Stroke::new(2.2, color_with_alpha(warn, alpha * 0.9)),
        );
        let d = 6.5;
        let x_stroke = egui::Stroke::new(2.0, color_with_alpha(warn, alpha));
        painter.line_segment(
            [center + egui::vec2(-d, -d), center + egui::vec2(d, d)],
            x_stroke,
        );
        painter.line_segment(
            [center + egui::vec2(-d, d), center + egui::vec2(d, -d)],
            x_stroke,
        );
    } else {
        painter.circle_stroke(
            center,
            10.0 + ease * 28.0,
            egui::Stroke::new(
                2.6 * (1.0 - 0.45 * t),
                color_with_alpha(egui_colors::ACCENT_GOLD, alpha * 0.95),
            ),
        );
        painter.circle_stroke(
            center,
            7.0 + ease * 14.0,
            egui::Stroke::new(
                1.6,
                color_with_alpha(egui_colors::TEXT_PARCHMENT, alpha * 0.85),
            ),
        );
    }
}

/// Paints a crisp military status banner near the top of the command map confirming or rejecting
/// a spawn-area selection.
pub(crate) fn paint_spawn_status_banner(
    painter: &egui::Painter,
    map_rect: egui::Rect,
    message: &str,
    age_secs: f32,
    rejected: bool,
) {
    let fade_start = (SPAWN_BANNER_SECS - 0.5).max(0.0);
    let alpha = if age_secs <= fade_start {
        1.0
    } else {
        (1.0 - (age_secs - fade_start) / (SPAWN_BANNER_SECS - fade_start)).clamp(0.0, 1.0)
    };
    if alpha <= 0.02 {
        return;
    }
    let accent = if rejected {
        egui::Color32::from_rgb(0xe8, 0x5c, 0x3f)
    } else {
        egui_colors::ACCENT_GOLD
    };
    let fg = color_with_alpha(
        if rejected {
            egui::Color32::from_rgb(0xff, 0xb8, 0xa8)
        } else {
            egui_colors::TEXT_PARCHMENT
        },
        alpha,
    );
    let max_text_w = (map_rect.width() - 28.0).max(80.0);
    let galley = painter.layout(
        message.to_owned(),
        egui::FontId::monospace(10.0),
        fg,
        max_text_w,
    );
    let pad = egui::vec2(8.0, 4.0);
    let sz = galley.size() + pad * 2.0;
    let banner = egui::Rect::from_center_size(
        egui::pos2(map_rect.center().x, map_rect.top() + sz.y * 0.5 + 6.0),
        sz,
    );
    painter.rect_filled(
        banner,
        egui::CornerRadius::ZERO,
        color_with_alpha(egui::Color32::from_rgb(12, 16, 11), 0.92 * alpha),
    );
    painter.rect_stroke(
        banner,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.4, color_with_alpha(accent, alpha)),
        egui::StrokeKind::Inside,
    );
    // Left accent bar inside the banner for immediate visual punch.
    let bar =
        egui::Rect::from_min_max(banner.min, egui::pos2(banner.left() + 3.0, banner.bottom()));
    painter.rect_filled(
        bar,
        egui::CornerRadius::ZERO,
        color_with_alpha(accent, alpha),
    );
    painter.galley(banner.min + pad, galley, fg);
}
