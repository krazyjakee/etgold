//! Territory / Frontline / Conquest command-map overlay, hit-testing, tooltips, and capture
//! progress bars.

use bevy_egui::egui;
use etgold_cgame::territory::TerritoryMapOverlayRef;
use etgold_cgame::{ActiveCaptureZoneHud, Team as CgTeam, TerritoryRegionView};
use glam::Vec2;

use super::super::icons::MapIconPriority;
use super::super::projection::{ConvexClip, MapProjection};
use super::icons::{
    color_with_alpha, objective_breathe_alpha, objective_pulse_ring, priority_accent_color,
};
use super::textures::{
    MapPaintScratch, MapShape, disc_fits_unscissored, fits_unscissored, pos, vec,
};
use crate::ui::theme::egui_colors;

/// Dense lookup ceiling for region indices in [`paint_territory_overlay`] (matches cgame's
/// `MAX_DECODED_REGIONS = 128` with headroom; larger test indices fall back to a scan).
pub(super) const MAX_TERRITORY_INDEX_SLOTS: usize = 256;

impl MapPaintScratch {
    /// Paints the Territory / Frontline / Conquest overlay onto a command map or automap view,
    /// reusing this scratch buffer's dense region lookup table and polygon clip buffers across
    /// frames.
    pub fn paint_territory_overlay<'a>(
        &mut self,
        painter: &egui::Painter,
        shape: MapShape,
        proj: &MapProjection,
        overlay: impl Into<TerritoryMapOverlayRef<'a>>,
        now_secs: f64,
        show_labels: bool,
    ) -> TerritoryOverlayPaintStats {
        paint_territory_overlay_into(
            painter,
            shape,
            proj,
            overlay.into(),
            now_secs,
            show_labels,
            self,
        )
    }
}

/// Visual classification for a territory adjacency link on the command map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerritoryLinkStyle {
    /// Both linked regions are owned by the same team and supplied from HQ.
    Supplied(CgTeam),
    /// Link sits on an active contested or opposing-team frontier.
    Frontline,
    /// Link touches a cut-off region (broken HQ supply line).
    CutOff,
    /// Neutral link between unowned regions.
    Neutral,
}

/// Summary of shapes emitted by [`paint_territory_overlay`] (used by tests and diagnostics).
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TerritoryOverlayPaintStats {
    /// Number of adjacency links painted.
    pub links_painted: usize,
    /// Number of region markers painted.
    pub regions_painted: usize,
    /// Number of cut-off warning badges painted.
    pub cut_off_badges: usize,
    /// Number of contested pulse rings painted.
    pub contested_pulses: usize,
    /// Number of per-region capture progress bars painted.
    pub progress_bars: usize,
    /// Number of inactive (small-population layout) region markers painted.
    pub inactive_regions: usize,
}

/// Colour for a territory region node based on owning team (Axis crimson, Allies blue, Neutral
/// muted gray).
#[must_use]
pub fn territory_owner_color(owner: CgTeam) -> egui::Color32 {
    match owner {
        CgTeam::Axis => egui_colors::ACCENT_CRIMSON,
        CgTeam::Allies => egui_colors::ACCENT_ALLIES,
        CgTeam::Free | CgTeam::Spectator => egui_colors::TEXT_MUTED,
    }
}

/// Classify an undirected adjacency link between regions `a` and `b` for command-map styling.
#[must_use]
pub const fn classify_territory_link(
    a: &TerritoryRegionView,
    b: &TerritoryRegionView,
) -> TerritoryLinkStyle {
    if a.cut_off || b.cut_off {
        return TerritoryLinkStyle::CutOff;
    }
    if a.contested || b.contested {
        return TerritoryLinkStyle::Frontline;
    }
    match (a.owner, b.owner) {
        (CgTeam::Axis, CgTeam::Axis) => TerritoryLinkStyle::Supplied(CgTeam::Axis),
        (CgTeam::Allies, CgTeam::Allies) => TerritoryLinkStyle::Supplied(CgTeam::Allies),
        (CgTeam::Axis | CgTeam::Allies, _) | (_, CgTeam::Axis | CgTeam::Allies) => {
            TerritoryLinkStyle::Frontline
        }
        _ => TerritoryLinkStyle::Neutral,
    }
}

/// Stroke style for a territory adjacency link on the command map.
#[must_use]
pub fn territory_link_stroke(style: TerritoryLinkStyle) -> egui::Stroke {
    match style {
        TerritoryLinkStyle::Supplied(team) => {
            egui::Stroke::new(2.2, color_with_alpha(territory_owner_color(team), 0.72))
        }
        TerritoryLinkStyle::Frontline => {
            egui::Stroke::new(2.0, color_with_alpha(egui_colors::ACCENT_GOLD, 0.85))
        }
        TerritoryLinkStyle::CutOff => egui::Stroke::new(
            1.6,
            color_with_alpha(egui::Color32::from_rgb(0xe8, 0x5c, 0x3f), 0.75),
        ),
        TerritoryLinkStyle::Neutral => {
            egui::Stroke::new(1.4, color_with_alpha(egui_colors::TEXT_MUTED, 0.50))
        }
    }
}

/// Paints the Territory / Frontline / Conquest overlay onto a command map or automap view:
/// - translucent region territory footprints,
/// - undirected adjacency link lines (colored/styled for supplied vs frontline vs cut-off vs
///   neutral links),
/// - per-region ownership markers (Axis crimson, Allies blue, Neutral gray) with HQ badges,
/// - cut-off warning badges (`!`) when disconnected from HQ supply,
/// - animated contested pulse rings when under capture pressure, and
/// - compact capture progress bars for active/partial capture states.
pub fn paint_territory_overlay<'a>(
    painter: &egui::Painter,
    shape: MapShape,
    proj: &MapProjection,
    overlay: impl Into<TerritoryMapOverlayRef<'a>>,
    now_secs: f64,
    show_labels: bool,
) -> TerritoryOverlayPaintStats {
    let mut scratch = MapPaintScratch::default();
    scratch.paint_territory_overlay(painter, shape, proj, overlay, now_secs, show_labels)
}

/// Spawn ID base for territory forward spawns (`65..=128`, matches `limbo/map.rs`).
pub const TERRITORY_FORWARD_SPAWN_ID_BASE: u8 = 65;
/// Spawn ID base for territory squad rally points (`129..=192`, matches `limbo/map.rs`).
pub const TERRITORY_RALLY_SPAWN_ID_BASE: u8 = 129;

/// Kind of interactive territory hit target recorded during [`paint_territory_overlay`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerritoryMapHitKind {
    /// Sector center node (HQ or captured sector).
    Sector,
    /// Engineer-constructed forward spawn pip (`[FWD]`).
    ForwardSpawn,
    /// Active fireteam squad rally point pip (`[RALLY]`).
    RallyPoint,
}

/// One interactive territory hit target in screen space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerritoryMapTarget {
    /// Region index in [`TerritoryMapOverlayRef::regions`].
    pub region_index: usize,
    /// Target kind (sector node, `[FWD]` pip, or `[RALLY]` pip).
    pub kind: TerritoryMapHitKind,
    /// Screen-space center position.
    pub pos: Vec2,
    /// Hit radius in screen pixels.
    pub radius: f32,
    /// `setspawnpt` numeric ID (`1..=64` sector, `65..=128` forward spawn, `129..=192` rally).
    pub spawn_id: u8,
    /// `true` when the region is cut off from HQ supply.
    pub cut_off: bool,
    /// Current owning team of the region.
    pub owner: CgTeam,
    /// Permanent HQ team, if this is an HQ sector.
    pub is_hq_team: Option<CgTeam>,
}

/// Hit-tests `cursor` against recorded territory map targets, prioritizing smaller `[FWD]` /
/// `[RALLY]` pips over parent sector nodes.
#[must_use]
pub fn hit_territory_target(
    targets: &[TerritoryMapTarget],
    cursor: Vec2,
) -> Option<TerritoryMapTarget> {
    let pick = |is_pip: bool| {
        targets
            .iter()
            .filter(|t| (t.kind != TerritoryMapHitKind::Sector) == is_pip)
            .filter_map(|t| {
                let d2 = t.pos.distance_squared(cursor);
                (d2 <= t.radius * t.radius).then_some((*t, d2))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(t, _)| t)
    };
    pick(true).or_else(|| pick(false))
}

/// Returns `Ok(spawn_id)` when `target` is a valid, supplied spawn target for `viewer_team`, or
/// `Err(reason)` when deploying there is rejected (cut off from HQ supply or enemy/neutral).
pub fn territory_target_deployable(
    target: TerritoryMapTarget,
    viewer_team: CgTeam,
) -> Result<u8, &'static str> {
    let active_team = matches!(viewer_team, CgTeam::Axis | CgTeam::Allies);
    let is_hq = target.is_hq_team == Some(target.owner)
        || (active_team && target.is_hq_team == Some(viewer_team));
    if active_team {
        if target.owner != viewer_team && target.is_hq_team != Some(viewer_team) {
            return Err("Sector not controlled by your team");
        }
    } else if !matches!(target.owner, CgTeam::Axis | CgTeam::Allies) {
        return Err("Neutral sector — no team spawn available");
    }
    if !is_hq && target.cut_off {
        return Err("Cut off from HQ supply — spawning & resupply disabled");
    }
    Ok(target.spawn_id)
}

/// Formats a W:ET field-dossier hover tooltip for a Limbo map territory node, `[FWD]` pip, or
/// `[RALLY]` pip.
#[must_use]
pub fn format_territory_target_tooltip(
    overlay: TerritoryMapOverlayRef<'_>,
    target: TerritoryMapTarget,
    viewer_team: CgTeam,
) -> String {
    let Some(region) = overlay
        .regions
        .iter()
        .find(|r| r.index == target.region_index)
    else {
        return String::new();
    };
    let clean_name = etgold_cvar::strip_colors(&region.name);
    let name = if clean_name.trim().is_empty() {
        format!("Sector {}", region.index + 1)
    } else {
        clean_name.trim().to_owned()
    };
    let kind_badge = match target.kind {
        TerritoryMapHitKind::ForwardSpawn => " [FWD SPAWN]",
        TerritoryMapHitKind::RallyPoint => " [SQUAD RALLY]",
        TerritoryMapHitKind::Sector if region.is_hq_team.is_some() => " [HQ]",
        TerritoryMapHitKind::Sector => "",
    };
    let owner_word = match region.owner {
        CgTeam::Axis => "Axis",
        CgTeam::Allies => "Allies",
        CgTeam::Free | CgTeam::Spectator => "Neutral",
    };
    let supply = if region.is_hq_team.is_some() {
        "HQ SUPPLIED"
    } else if region.cut_off {
        "CUT OFF"
    } else if matches!(region.owner, CgTeam::Axis | CgTeam::Allies) {
        "SUPPLIED"
    } else {
        "UNOWNED"
    };

    let mut lines = vec![
        format!("{name}{kind_badge}"),
        format!("Owner: {owner_word}  |  Supply: {supply}"),
    ];
    if region.points_total > 1 {
        let pts: Vec<String> = overlay
            .capture_points
            .iter()
            .filter(|pt| pt.region_index == region.index)
            .map(|pt| {
                let pt_owner = match pt.owner {
                    CgTeam::Axis => "Axis",
                    CgTeam::Allies => "Allies",
                    CgTeam::Free | CgTeam::Spectator => "Neutral",
                };
                format!("{}: {pt_owner}", pt.name.trim())
            })
            .collect();
        if !pts.is_empty() {
            lines.push(format!("Points: {}", pts.join(", ")));
        } else {
            lines.push(format!(
                "Points: Axis {} / Allies {} (of {})",
                region.points_axis, region.points_allies, region.points_total
            ));
        }
    }
    if region.has_forward_spawn || region.has_rally_point {
        let mut tags = Vec::new();
        if region.has_forward_spawn {
            tags.push("[FWD]");
        }
        if region.has_rally_point {
            tags.push("[RALLY]");
        }
        lines.push(format!("Deploy points: {}", tags.join(" ")));
    }
    match territory_target_deployable(target, viewer_team) {
        Ok(_) => {
            let cta = match target.kind {
                TerritoryMapHitKind::ForwardSpawn => "Click to deploy at Forward Spawn",
                TerritoryMapHitKind::RallyPoint => "Click to deploy at Squad Rally",
                TerritoryMapHitKind::Sector => "Click to deploy here",
            };
            lines.push(cta.to_owned());
        }
        Err(reason) => {
            lines.push(format!("Unavailable: {reason}"));
        }
    }
    lines.join("\n")
}

fn paint_territory_overlay_into(
    painter: &egui::Painter,
    shape: MapShape,
    proj: &MapProjection,
    overlay: TerritoryMapOverlayRef<'_>,
    now_secs: f64,
    show_labels: bool,
    scratch: &mut MapPaintScratch,
) -> TerritoryOverlayPaintStats {
    let mut stats = TerritoryOverlayPaintStats::default();
    scratch.territory_targets.clear();
    if overlay.regions.is_empty() {
        return stats;
    }
    // Nothing leaves the view shape: region footprints on large `.egw` worlds project far larger
    // than the compass, whose layer painter has no clip of its own. Geometry is clipped to the
    // shape outline, the painter is scissored to its bounds, and on round views node decorations
    // that would cross the rim are culled.
    let Some(clip) = shape.convex_clip() else {
        return stats;
    };
    let painter = &painter.with_clip_rect(shape.bounds());

    // Pass 1: subtle translucent territory zone footprints, clipped to the view.
    for region in overlay.regions {
        let center_w = region.center.truncate();
        let [hx, hy] = region.half_extents_xy;
        if !center_w.is_finite() || !hx.is_finite() || !hy.is_finite() || hx <= 0.0 || hy <= 0.0 {
            continue;
        }
        let corners_world = [
            Vec2::new(center_w.x - hx, center_w.y - hy),
            Vec2::new(center_w.x + hx, center_w.y - hy),
            Vec2::new(center_w.x + hx, center_w.y + hy),
            Vec2::new(center_w.x - hx, center_w.y + hy),
        ];
        let corners = corners_world.map(|w| proj.world_to_screen(w));
        // Clipping (not a centre / corner test) also keeps a region that covers the whole view.
        clip.clip_polygon_into(
            &corners,
            &mut scratch.territory_clipped,
            &mut scratch.territory_clip_tmp,
        );
        if scratch.territory_clipped.len() < 3 {
            continue;
        }
        if region.inactive {
            // Disabled for this round (small-population layout): grey hatched footprint with a
            // dashed outline, so it never reads as a neutral, capturable sector.
            let muted = egui_colors::TEXT_MUTED;
            let poly = scratch.territory_clipped.iter().copied().map(pos).collect();
            let fill = color_with_alpha(muted, 0.06);
            painter.add(egui::Shape::convex_polygon(poly, fill, egui::Stroke::NONE));
            let hatch = egui::Stroke::new(1.0, color_with_alpha(muted, 0.22));
            paint_hatch(painter, &scratch.territory_clipped, hatch);
            let edge = egui::Stroke::new(1.0, color_with_alpha(muted, 0.55));
            for i in 0..corners.len() {
                let (a, b) = (corners[i], corners[(i + 1) % corners.len()]);
                if let Some(range) = clip.clip_segment(a, b) {
                    paint_dashed_segment(painter, a, b, range, edge);
                }
            }
            continue;
        }
        let is_active_front = overlay.active_front_index == Some(region.index);
        let owner_col = territory_owner_color(region.owner);
        let fill_alpha = if is_active_front {
            0.20
        } else if matches!(region.owner, CgTeam::Axis | CgTeam::Allies) {
            0.14
        } else {
            0.08
        };
        let border_col = if region.cut_off {
            egui::Color32::from_rgb(0xe8, 0x5c, 0x3f)
        } else if is_active_front || region.contested {
            egui_colors::ACCENT_GOLD
        } else {
            owner_col
        };
        let fill = color_with_alpha(owner_col, fill_alpha);
        let stroke = egui::Stroke::new(
            if is_active_front { 1.4 } else { 0.9 },
            color_with_alpha(border_col, 0.45),
        );
        if corners.iter().all(|&c| clip.contains(c)) {
            // Fully visible: unchanged footprint with its own outline.
            let poly = corners.map(pos).to_vec();
            painter.add(egui::Shape::convex_polygon(poly, fill, stroke));
        } else {
            // Cut by the view: fill the visible part and stroke only the real region edges, never
            // the clip seam along the rim.
            let poly = scratch.territory_clipped.iter().copied().map(pos).collect();
            painter.add(egui::Shape::convex_polygon(poly, fill, egui::Stroke::NONE));
            paint_clipped_outline(
                painter,
                &clip,
                &corners,
                stroke,
                &mut scratch.territory_outline_run,
            );
        }
    }

    // Pass 2: adjacency link lines between connected regions, clipped to the view.
    if !overlay.links.is_empty() {
        let slots = &mut scratch.territory_region_slots;
        slots.clear();
        if let Some(max_idx) = overlay
            .regions
            .iter()
            .filter(|r| r.index < MAX_TERRITORY_INDEX_SLOTS)
            .map(|r| r.index)
            .max()
        {
            slots.resize(max_idx + 1, None);
            for (region_pos, region) in overlay.regions.iter().enumerate() {
                if let Some(slot) = slots.get_mut(region.index) {
                    *slot = Some(region_pos);
                }
            }
        }
        let lookup_region = |idx: usize| -> Option<&TerritoryRegionView> {
            if let Some(&Some(region_pos)) = slots.get(idx) {
                overlay.regions.get(region_pos)
            } else if idx >= slots.len() {
                overlay.regions.iter().find(|r| r.index == idx)
            } else {
                None
            }
        };

        for link in overlay.links {
            let (Some(a), Some(b)) = (lookup_region(link.from), lookup_region(link.to)) else {
                continue;
            };
            if a.inactive || b.inactive {
                continue;
            }
            let pa = proj.world_to_screen(a.center.truncate());
            let pb = proj.world_to_screen(b.center.truncate());
            // Non-finite ends are rejected; links crossing the view between two off-view regions
            // still draw their visible part.
            let Some((t0, t1)) = clip.clip_segment(pa, pb) else {
                continue;
            };
            let style = classify_territory_link(a, b);
            let stroke = territory_link_stroke(style);
            if style == TerritoryLinkStyle::CutOff {
                paint_dashed_segment(painter, pa, pb, (t0, t1), stroke);
            } else {
                painter.line_segment([pos(pa.lerp(pb, t0)), pos(pa.lerp(pb, t1))], stroke);
            }
            stats.links_painted += 1;
        }
    }

    // Pass 3: per-region ownership markers, contested pulses, cut-off badges, and progress bars.
    // Each decoration is culled by its centre plus its reach (stroke included) on round views.
    let fits = |c: egui::Pos2, r: f32| disc_fits_unscissored(shape, c, r);
    for region in overlay.regions {
        let p = pos(proj.world_to_screen(region.center.truncate()));
        if !p.x.is_finite() || !p.y.is_finite() || !shape.contains(p) {
            continue;
        }
        let owner_col = territory_owner_color(region.owner);
        let is_hq = region.is_hq_team.is_some();
        let node_r = if is_hq { 9.0 } else { 7.0 };
        // The marker itself: backing disc (`node_r + 1.6`) plus anti-aliasing.
        if !fits(p, node_r + 2.2) {
            continue;
        }

        if region.inactive {
            // Inactive: muted hollow marker, no hit target (never deployable or capturable), no
            // spawn pips, badges or progress bar.
            let inactive_r = node_r - 1.5;
            painter.circle_filled(
                p,
                inactive_r + 1.6,
                egui::Color32::from_rgba_unmultiplied(10, 14, 10, 170),
            );
            painter.circle_filled(p, inactive_r, egui::Color32::from_gray(58));
            painter.circle_stroke(
                p,
                inactive_r,
                egui::Stroke::new(1.0, color_with_alpha(egui_colors::TEXT_MUTED, 0.8)),
            );
            let d = inactive_r * 0.5;
            painter.line_segment(
                [p + egui::vec2(-d, d), p + egui::vec2(d, -d)],
                egui::Stroke::new(1.2, egui_colors::TEXT_MUTED),
            );
            if show_labels && !region.name.is_empty() {
                let top = egui::pos2(p.x, p.y + inactive_r + 3.0);
                paint_territory_region_label(painter, shape, top, region);
            }
            stats.inactive_regions += 1;
            stats.regions_painted += 1;
            continue;
        }

        if region.contested {
            let urgent_col = priority_accent_color(MapIconPriority::Urgent);
            let (ring_r, ring_a) = objective_pulse_ring(now_secs, true);
            let pulse_r = node_r * (1.0 + ring_r);
            if ring_a > 0.01 && fits(p, pulse_r + 0.8) {
                painter.circle_stroke(
                    p,
                    pulse_r,
                    egui::Stroke::new(1.6, color_with_alpha(urgent_col, ring_a)),
                );
            }
            let breathe = objective_breathe_alpha(now_secs, true);
            if fits(p, node_r + 3.25) {
                painter.circle_stroke(
                    p,
                    node_r + 2.5,
                    egui::Stroke::new(1.5, color_with_alpha(egui_colors::ACCENT_GOLD, breathe)),
                );
            }
            stats.contested_pulses += 1;
        }

        if overlay.active_front_index == Some(region.index) && fits(p, node_r + 4.7) {
            painter.circle_stroke(
                p,
                node_r + 4.0,
                egui::Stroke::new(1.4, egui_colors::ACCENT_GOLD),
            );
        }

        // Dark backing ring + team-colored region marker.
        painter.circle_filled(
            p,
            node_r + 1.6,
            egui::Color32::from_rgba_unmultiplied(10, 14, 10, 215),
        );
        painter.circle_filled(p, node_r, owner_col);
        let rim_stroke = if is_hq {
            egui::Stroke::new(1.6, egui::Color32::WHITE)
        } else if region.contested {
            egui::Stroke::new(1.4, egui_colors::ACCENT_GOLD)
        } else {
            egui::Stroke::new(1.0, egui::Color32::from_black_alpha(210))
        };
        painter.circle_stroke(p, node_r, rim_stroke);

        if is_hq {
            let font = egui::FontId::monospace(7.5);
            paint_fitted_node_text(painter, shape, p, "HQ".to_owned(), font);
        } else if region.points_total > 1 {
            let owned_pts = match region.owner {
                CgTeam::Axis => region.points_axis,
                CgTeam::Allies => region.points_allies,
                CgTeam::Free | CgTeam::Spectator => region.points_axis.max(region.points_allies),
            };
            let text = format!("{owned_pts}/{}", region.points_total);
            paint_fitted_node_text(painter, shape, p, text, egui::FontId::monospace(7.0));
        }

        scratch.territory_targets.push(TerritoryMapTarget {
            region_index: region.index,
            kind: TerritoryMapHitKind::Sector,
            pos: vec(p),
            radius: node_r + 3.0,
            spawn_id: (region.index as u32 + 1).min(64) as u8,
            cut_off: region.cut_off,
            owner: region.owner,
            is_hq_team: region.is_hq_team,
        });

        if region.has_forward_spawn {
            let pip = p + egui::vec2(-(node_r + 2.0), -node_r * 0.55);
            if fits(pip, 3.0) {
                painter.circle_filled(pip, 2.6, egui_colors::ACCENT_GOLD);
                painter.circle_stroke(pip, 2.6, egui::Stroke::new(0.8, egui::Color32::BLACK));
                scratch.territory_targets.push(TerritoryMapTarget {
                    region_index: region.index,
                    kind: TerritoryMapHitKind::ForwardSpawn,
                    pos: vec(pip),
                    radius: 6.5,
                    spawn_id: (u32::from(TERRITORY_FORWARD_SPAWN_ID_BASE) + region.index as u32)
                        .min(128) as u8,
                    cut_off: region.cut_off,
                    owner: region.owner,
                    is_hq_team: region.is_hq_team,
                });
            }
        }
        if region.has_rally_point {
            let pip = p + egui::vec2(-(node_r + 2.0), node_r * 0.55);
            if fits(pip, 3.0) {
                painter.circle_filled(pip, 2.6, egui_colors::ACCENT_COMPATIBLE);
                painter.circle_stroke(pip, 2.6, egui::Stroke::new(0.8, egui::Color32::BLACK));
                scratch.territory_targets.push(TerritoryMapTarget {
                    region_index: region.index,
                    kind: TerritoryMapHitKind::RallyPoint,
                    pos: vec(pip),
                    radius: 6.5,
                    spawn_id: (u32::from(TERRITORY_RALLY_SPAWN_ID_BASE) + region.index as u32)
                        .min(192) as u8,
                    cut_off: region.cut_off,
                    owner: region.owner,
                    is_hq_team: region.is_hq_team,
                });
            }
        }

        let badge_p = p + egui::vec2(node_r * 0.85, -node_r * 0.85);
        if region.cut_off && fits(badge_p, 5.6) {
            let warn_col = egui::Color32::from_rgb(0xe8, 0x5c, 0x3f);
            painter.circle_filled(
                badge_p,
                5.4,
                egui::Color32::from_rgba_unmultiplied(10, 14, 10, 230),
            );
            painter.circle_filled(badge_p, 4.4, warn_col);
            let font = egui::FontId::monospace(7.5);
            paint_fitted_node_text(painter, shape, badge_p, "!".to_owned(), font);
            stats.cut_off_badges += 1;
        }

        let show_bar = region.contested || (region.progress_pct > 0 && region.progress_pct < 100);
        let mut next_y = p.y + node_r + 3.0;
        if show_bar {
            let bar = territory_progress_bar_rect(egui::pos2(p.x, next_y));
            if fits_unscissored(shape, bar) {
                paint_territory_progress_bar(
                    painter,
                    bar,
                    region.progress_pct,
                    region.capturing_team,
                    region.contested,
                );
                stats.progress_bars += 1;
            }
            next_y += 7.0;
        }

        if show_labels && !region.name.is_empty() {
            paint_territory_region_label(painter, shape, egui::pos2(p.x, next_y), region);
        }

        stats.regions_painted += 1;
    }

    stats
}

/// Strokes the closed outline `corners` (screen space) clipped to `clip`. Runs of consecutive
/// visible edges become one path so corners keep clean joins; the clip seam is never stroked.
fn paint_clipped_outline(
    painter: &egui::Painter,
    clip: &ConvexClip,
    corners: &[Vec2],
    stroke: egui::Stroke,
    run: &mut Vec<egui::Pos2>,
) {
    let n = corners.len();
    // Start on a corner outside the view so no visible run wraps around the end of the loop.
    let Some(start) = corners.iter().position(|&c| !clip.contains(c)) else {
        let points = corners.iter().copied().map(pos).collect();
        painter.add(egui::Shape::closed_line(points, stroke));
        return;
    };
    run.clear();
    for k in 0..n {
        let a = corners[(start + k) % n];
        let b = corners[(start + k + 1) % n];
        let Some((t0, t1)) = clip.clip_segment(a, b) else {
            flush_outline_run(painter, run, stroke);
            continue;
        };
        // A run only continues through an unclipped (inside) corner.
        if run.is_empty() || t0 > 0.0 {
            flush_outline_run(painter, run, stroke);
            run.push(pos(a.lerp(b, t0)));
        }
        run.push(pos(a.lerp(b, t1)));
        if t1 < 1.0 {
            flush_outline_run(painter, run, stroke);
        }
    }
    flush_outline_run(painter, run, stroke);
}

/// Paints and clears one open outline run of [`paint_clipped_outline`].
fn flush_outline_run(painter: &egui::Painter, run: &mut Vec<egui::Pos2>, stroke: egui::Stroke) {
    if run.len() >= 2 {
        painter.add(egui::Shape::line(run.clone(), stroke));
    }
    run.clear();
}

/// White text centred on `at` inside a territory node / badge, skipped on round views when its
/// box would cross the rim.
fn paint_fitted_node_text(
    painter: &egui::Painter,
    shape: MapShape,
    at: egui::Pos2,
    text: String,
    font: egui::FontId,
) {
    let galley = painter.layout_no_wrap(text, font, egui::Color32::WHITE);
    let rect = egui::Align2::CENTER_CENTER.anchor_size(at, galley.size());
    if fits_unscissored(shape, rect) {
        painter.galley(rect.min, galley, egui::Color32::WHITE);
    }
}

/// Paints 45° screen-space hatching across the convex screen polygon `poly` (inactive territory
/// regions). Bounded per call so a region covering a 4K view stays cheap.
fn paint_hatch(painter: &egui::Painter, poly: &[Vec2], stroke: egui::Stroke) {
    const SPACING_PX: f32 = 8.0;
    const MAX_LINES: usize = 1024;
    if poly.len() < 3 {
        return;
    }
    let centroid = poly.iter().copied().sum::<Vec2>() / poly.len() as f32;
    let Some(hatch_clip) = ConvexClip::from_convex_polygon(poly, centroid) else {
        return;
    };
    let (lo, hi) = poly.iter().fold(
        (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
        |(lo, hi), &p| (lo.min(p), hi.max(p)),
    );
    // Lines `x - y = c`, swept across the bounding box.
    let (c0, c1) = (lo.x - hi.y, hi.x - lo.y);
    if !c0.is_finite() || !c1.is_finite() {
        return;
    }
    let mut c = (c0 / SPACING_PX).ceil() * SPACING_PX;
    for _ in 0..MAX_LINES {
        if c > c1 {
            break;
        }
        let a = Vec2::new(lo.y + c, lo.y);
        let b = Vec2::new(hi.y + c, hi.y);
        if let Some((t0, t1)) = hatch_clip.clip_segment(a, b) {
            painter.line_segment([pos(a.lerp(b, t0)), pos(a.lerp(b, t1))], stroke);
        }
        c += SPACING_PX;
    }
}

/// Dashed `a → b` drawn only over the visible parameter `range` (from
/// [`ConvexClip::clip_segment`]). The dash phase stays anchored at `a`, so dashes do not crawl as
/// the clip window moves with the player.
fn paint_dashed_segment(
    painter: &egui::Painter,
    a: Vec2,
    b: Vec2,
    range: (f32, f32),
    stroke: egui::Stroke,
) {
    const DASH_PX: f32 = 5.0;
    const STEP_PX: f32 = 9.0;
    // Bound per link (a 4K full-screen map diagonal needs ~250).
    const MAX_DASHES: usize = 512;
    let delta = b - a;
    let len = delta.length();
    if !len.is_finite() || len < 1.0 {
        return;
    }
    let dir = delta / len;
    let start = range.0.clamp(0.0, 1.0) * len;
    let end = range.1.clamp(0.0, 1.0) * len;
    let mut dist = (start / STEP_PX).floor() * STEP_PX;
    for _ in 0..MAX_DASHES {
        if dist >= end {
            break;
        }
        let (s, e) = (dist.max(start), (dist + DASH_PX).min(end));
        if e > s {
            painter.line_segment([pos(a + dir * s), pos(a + dir * e)], stroke);
        }
        dist += STEP_PX;
    }
}

/// Screen rect of a region capture progress bar hanging below `top_center`.
fn territory_progress_bar_rect(top_center: egui::Pos2) -> egui::Rect {
    const BAR_W: f32 = 28.0;
    const BAR_H: f32 = 4.5;
    egui::Rect::from_min_size(
        egui::pos2(top_center.x - BAR_W * 0.5, top_center.y),
        egui::vec2(BAR_W, BAR_H),
    )
}

fn paint_territory_progress_bar(
    painter: &egui::Painter,
    rect: egui::Rect,
    progress_pct: u8,
    capturing_team: CgTeam,
    contested: bool,
) {
    painter.rect_filled(
        rect,
        egui::CornerRadius::ZERO,
        egui::Color32::from_rgba_unmultiplied(10, 14, 10, 225),
    );
    let frac = (f32::from(progress_pct.min(100)) / 100.0).clamp(0.0, 1.0);
    if frac > 0.0 {
        let fill_col = match capturing_team {
            CgTeam::Axis | CgTeam::Allies => territory_owner_color(capturing_team),
            CgTeam::Free | CgTeam::Spectator => egui_colors::ACCENT_GOLD,
        };
        let fill_rect =
            egui::Rect::from_min_size(rect.min, egui::vec2(rect.width() * frac, rect.height()));
        painter.rect_filled(fill_rect, egui::CornerRadius::ZERO, fill_col);
    }
    let border_col = if contested {
        egui_colors::ACCENT_GOLD
    } else {
        egui_colors::BORDER_GUNMETAL
    };
    painter.rect_stroke(
        rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(0.9, border_col),
        egui::StrokeKind::Inside,
    );
}

fn paint_territory_region_label(
    painter: &egui::Painter,
    shape: MapShape,
    top_center: egui::Pos2,
    region: &TerritoryRegionView,
) {
    let label = if region.name.contains('^') {
        let stripped = etgold_cvar::strip_colors(&region.name);
        let trimmed = stripped.trim();
        if trimmed.is_empty() {
            return;
        }
        if trimmed.len() == stripped.len() {
            stripped
        } else {
            trimmed.to_owned()
        }
    } else {
        let trimmed = region.name.trim();
        if trimmed.is_empty() {
            return;
        }
        trimmed.to_owned()
    };
    let label = if region.inactive {
        format!("{label} (inactive)")
    } else {
        label
    };
    let fg = if region.inactive {
        egui_colors::TEXT_MUTED
    } else if region.cut_off {
        egui::Color32::from_rgb(0xe8, 0x5c, 0x3f)
    } else if region.contested {
        egui_colors::ACCENT_GOLD
    } else {
        egui_colors::TEXT_PARCHMENT
    };
    let galley = painter.layout_no_wrap(label, egui::FontId::proportional(9.5), fg);
    let pad = egui::vec2(3.5, 1.0);
    let sz = galley.size() + pad * 2.0;
    let desired = egui::pos2(top_center.x, top_center.y + sz.y * 0.5);
    let center = match shape {
        MapShape::Rect(r) => egui::pos2(
            desired.x.clamp(
                r.left() + sz.x * 0.5 + 2.0,
                (r.right() - sz.x * 0.5 - 2.0).max(r.left() + sz.x * 0.5 + 2.0),
            ),
            desired.y.clamp(
                r.top() + sz.y * 0.5 + 2.0,
                (r.bottom() - sz.y * 0.5 - 2.0).max(r.top() + sz.y * 0.5 + 2.0),
            ),
        ),
        MapShape::Circle { .. } => desired,
    };
    let pill = egui::Rect::from_center_size(center, sz);
    if !fits_unscissored(shape, pill) {
        return;
    }
    painter.rect_filled(
        pill,
        egui::CornerRadius::ZERO,
        egui::Color32::from_rgba_unmultiplied(10, 14, 10, 200),
    );
    painter.galley(pill.min + pad, galley, fg);
}

/// Paints the local player's active capture zone progress bar inside `bar_rect` (used by the
/// in-game HUD and expanded command map footer when standing inside a capture zone).
pub fn paint_active_capture_zone_bar(
    painter: &egui::Painter,
    bar_rect: egui::Rect,
    zone: &ActiveCaptureZoneHud,
    now_secs: f64,
) {
    if !bar_rect.width().is_finite()
        || !bar_rect.height().is_finite()
        || bar_rect.width() < 8.0
        || bar_rect.height() < 8.0
    {
        return;
    }

    let accent = if zone.cut_off {
        egui::Color32::from_rgb(0xe8, 0x5c, 0x3f)
    } else if zone.contested {
        color_with_alpha(
            egui_colors::ACCENT_GOLD,
            0.55 + 0.45 * objective_breathe_alpha(now_secs, true),
        )
    } else {
        match zone.capturing_team {
            CgTeam::Axis | CgTeam::Allies => territory_owner_color(zone.capturing_team),
            CgTeam::Free | CgTeam::Spectator => territory_owner_color(zone.owner),
        }
    };

    painter.rect_filled(
        bar_rect,
        egui::CornerRadius::ZERO,
        egui::Color32::from_rgba_unmultiplied(12, 16, 12, 220),
    );
    painter.rect_stroke(
        bar_rect,
        egui::CornerRadius::ZERO,
        egui::Stroke::new(1.2, accent),
        egui::StrokeKind::Inside,
    );

    let pad_x = 6.0_f32.min(bar_rect.width() * 0.15);
    let pad_y = 3.0_f32.min(bar_rect.height() * 0.15);
    let title = format!("{} [{}]", zone.region_name.trim(), zone.point_name.trim());
    let status = if zone.cut_off {
        "CUT OFF".to_owned()
    } else if zone.contested {
        format!("CONTESTED {}%", zone.progress_pct.min(100))
    } else if zone.rate_pct_per_sec > 0.1 {
        format!("{}% >>", zone.progress_pct.min(100))
    } else if zone.rate_pct_per_sec < -0.1 {
        format!("<< {}%", zone.progress_pct.min(100))
    } else {
        format!("{}%", zone.progress_pct.min(100))
    };

    let header_y = bar_rect.top() + pad_y + 6.0;
    painter.text(
        egui::pos2(bar_rect.left() + pad_x, header_y),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::proportional(10.5),
        egui_colors::TEXT_PARCHMENT,
    );
    painter.text(
        egui::pos2(bar_rect.right() - pad_x, header_y),
        egui::Align2::RIGHT_CENTER,
        status,
        egui::FontId::monospace(9.5),
        accent,
    );

    let track_h = 6.0_f32
        .min((bar_rect.height() - pad_y * 2.0) * 0.35)
        .max(2.0);
    let track = egui::Rect::from_min_max(
        egui::pos2(bar_rect.left() + pad_x, bar_rect.bottom() - pad_y - track_h),
        egui::pos2(bar_rect.right() - pad_x, bar_rect.bottom() - pad_y),
    );
    if track.width() > 1.0 && track.height() > 1.0 {
        painter.rect_filled(
            track,
            egui::CornerRadius::ZERO,
            egui::Color32::from_rgba_unmultiplied(6, 8, 6, 235),
        );
        let fill_frac = if zone.progress.is_finite() {
            zone.progress.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if fill_frac > 0.0 {
            let fill_col = match zone.capturing_team {
                CgTeam::Axis | CgTeam::Allies => territory_owner_color(zone.capturing_team),
                CgTeam::Free | CgTeam::Spectator => match zone.owner {
                    CgTeam::Axis | CgTeam::Allies => territory_owner_color(zone.owner),
                    CgTeam::Free | CgTeam::Spectator => egui_colors::ACCENT_GOLD,
                },
            };
            let fill_rect = egui::Rect::from_min_size(
                track.min,
                egui::vec2(track.width() * fill_frac, track.height()),
            );
            painter.rect_filled(fill_rect, egui::CornerRadius::ZERO, fill_col);
        }
        painter.rect_stroke(
            track,
            egui::CornerRadius::ZERO,
            egui::Stroke::new(0.8, egui_colors::BORDER_GUNMETAL),
            egui::StrokeKind::Inside,
        );
    }
}
