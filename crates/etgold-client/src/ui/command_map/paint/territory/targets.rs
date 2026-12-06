//! Territory overlay styling, hit-test targets, deployability checks, and hover tooltips.

use bevy_egui::egui;
use etgold_cgame::territory::TerritoryMapOverlayRef;
use etgold_cgame::{Team as CgTeam, TerritoryRegionView};
use glam::Vec2;

use super::super::icons::color_with_alpha;
use crate::ui::theme::egui_colors;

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

/// Summary of shapes emitted by [`super::paint_territory_overlay`] (used by tests and diagnostics).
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
        TerritoryLinkStyle::CutOff => {
            egui::Stroke::new(1.6, color_with_alpha(egui_colors::ACCENT_URGENT, 0.75))
        }
        TerritoryLinkStyle::Neutral => {
            egui::Stroke::new(1.4, color_with_alpha(egui_colors::TEXT_MUTED, 0.50))
        }
    }
}

/// Kind of interactive territory hit target recorded during [`super::paint_territory_overlay`].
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
