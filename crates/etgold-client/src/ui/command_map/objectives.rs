//! Primary objective resolution (`oidInfo` / `entnfo`) for map highlights and compass captions.

use bevy::prelude::*;
use etgold_cgame::objectives::{MAX_OBJECTIVES, ObjectiveStatus, OidInfo};
use etgold_cgame::territory::TerritoryMapOverlayRef;
use etgold_cgame::{
    CGameState, CapturePointView, MAX_OID_TRIGGERS, MapEntityInfo, ObjectiveState, Team as CgTeam,
    TerritoryPreset, TerritoryRegionView,
};
use glam::{Vec2, Vec3};

use super::icons::{MapIcon, MapIconKind, MapIconPriority};
use super::{
    ET_CONSTRUCTIBLE_INDICATOR, ET_EXPLOSIVE_INDICATOR, ET_TANK_INDICATOR, ET_TANK_INDICATOR_DEAD,
    UNIT_TO_FEET, UNIT_TO_METER,
};

/// Returns `true` if `oid` is an active (non-destroyed, non-cabinet) objective slot.
fn is_eligible_primary_oid(oid: &OidInfo, marker: Option<&etgold_cgame::ObjectiveMarker>) -> bool {
    !oid.is_destroyed()
        && !oid.is_cabinet()
        && marker.is_none_or(|m| m.state != ObjectiveState::Destroyed)
}

/// Resolves a bitmask of `CS_OID_DATA` indices (`0..MAX_OID_TRIGGERS`) representing the active
/// primary / next mission objective(s) for `viewer_team`.
///
/// Resolution order:
/// 1. Explicit `CS_MAIN_AXIS_OBJECTIVE` / `CS_MAIN_ALLIES_OBJECTIVE` matched against non-destroyed
///    `OidInfo::matches_objective_bit` (excluding health/ammo cabinets), falling back to direct
///    1-based OID slot lookup when `objflags` are unset.
/// 2. First unresolved (`ObjectiveStatus::Default`) objective in `CS_MULTI_OBJECTIVE`
///    (`1..=num_objectives`) matched via `objflags`.
/// 3. Active non-destroyed OIDs flagged with `OID_IS_OBJECTIVE` or `OID_TANK` (excluding
///    health/ammo cabinets and command posts).
#[must_use]
pub fn primary_objective_oids(state: &CGameState, viewer_team: CgTeam) -> u32 {
    let oid_info = &state.objective_cs.oid_info;
    let main_obj = match viewer_team {
        CgTeam::Axis => state.match_info.main_axis_objective,
        CgTeam::Allies => state.match_info.main_allies_objective,
        CgTeam::Spectator | CgTeam::Free => state
            .match_info
            .main_allies_objective
            .max(state.match_info.main_axis_objective),
    };

    if main_obj > 0 {
        let mut mask = 0_u32;
        for (&idx, oid) in oid_info {
            if idx < MAX_OID_TRIGGERS as u8
                && is_eligible_primary_oid(oid, state.objectives.get(&idx))
                && oid.matches_objective_bit(main_obj)
            {
                mask |= 1_u32 << idx;
            }
        }
        if mask != 0 {
            return mask;
        }
        let direct = main_obj - 1;
        if direct < MAX_OID_TRIGGERS as u8 {
            if let Some(oid) = oid_info.get(&direct) {
                if is_eligible_primary_oid(oid, state.objectives.get(&direct)) {
                    return 1_u32 << direct;
                }
            } else if state
                .objectives
                .get(&direct)
                .is_some_and(|m| m.state != ObjectiveState::Destroyed && m.origin != Vec3::ZERO)
            {
                return 1_u32 << direct;
            }
        }
    }

    if matches!(viewer_team, CgTeam::Axis | CgTeam::Allies) && !oid_info.is_empty() {
        let count = usize::from(state.match_info.num_objectives).min(MAX_OBJECTIVES);
        for slot in 0..count {
            if state.objective_cs.multi_objective.status(viewer_team, slot)
                == ObjectiveStatus::Default
            {
                let mut mask = 0_u32;
                let obj_num = (slot + 1) as u8;
                for (&idx, oid) in oid_info {
                    if idx < MAX_OID_TRIGGERS as u8
                        && is_eligible_primary_oid(oid, state.objectives.get(&idx))
                        && oid.matches_objective_bit(obj_num)
                    {
                        mask |= 1_u32 << idx;
                    }
                }
                if mask != 0 {
                    return mask;
                }
            }
        }
    }

    let mut fallback = 0_u32;
    for (&idx, oid) in oid_info {
        if idx < MAX_OID_TRIGGERS as u8
            && is_eligible_primary_oid(oid, state.objectives.get(&idx))
            && !oid.is_command_post()
            && (oid.is_mission_objective() || oid.is_tank())
        {
            fallback |= 1_u32 << idx;
        }
    }
    fallback
}

/// Resolves the `CS_OID_DATA` / `state.objectives` slot for an objective `entnfo` entry.
pub(super) fn resolve_map_entity_oid(state: &CGameState, e: &MapEntityInfo) -> Option<u8> {
    if e.data >= 0 && e.data < i32::from(MAX_OID_TRIGGERS) {
        let cand = e.data as u8;
        if state.objective_cs.oid_info.contains_key(&cand) || state.objectives.contains_key(&cand) {
            return Some(cand);
        }
    }
    if e.origin == Vec3::ZERO {
        return None;
    }
    let pos = e.origin.truncate();
    const MAX_DIST_SQ: f32 = 256.0 * 256.0;
    state
        .objectives
        .values()
        .filter(|o| o.origin != Vec3::ZERO && o.state != ObjectiveState::Destroyed)
        .filter_map(|o| {
            let d2 = o.origin.truncate().distance_squared(pos);
            (d2 <= MAX_DIST_SQ).then_some((o.index, d2))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(idx, _)| idx)
}

/// Objective name for OID slot `idx`, preferring `OidInfo::name` over `ObjectiveMarker::name`.
pub(super) fn oid_display_name(state: &CGameState, idx: u8) -> Option<&str> {
    state
        .objective_cs
        .oid_info
        .get(&idx)
        .map(|o| o.name.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            state
                .objectives
                .get(&idx)
                .map(|o| o.name.as_str())
                .filter(|s| !s.is_empty())
        })
}

/// Exact objective origin for OID slot `idx`, when non-zero.
pub(super) fn oid_origin(state: &CGameState, idx: u8) -> Option<Vec2> {
    state
        .objective_cs
        .oid_info
        .get(&idx)
        .map(|o| o.origin)
        .filter(|p| *p != Vec3::ZERO)
        .or_else(|| {
            state
                .objectives
                .get(&idx)
                .map(|o| o.origin)
                .filter(|p| *p != Vec3::ZERO)
        })
        .map(Vec3::truncate)
}

/// Nearest live indicator position matching `kind` within `max_dist` XY units.
pub(super) fn nearest_live_indicator(
    indicators: &[(i32, Vec3)],
    kind: MapIconKind,
    approx: Vec2,
    max_dist: f32,
) -> Option<Vec2> {
    let max_d2 = max_dist * max_dist;
    indicators
        .iter()
        .filter(|(et, _)| match kind {
            MapIconKind::Tank => matches!(*et, ET_TANK_INDICATOR | ET_TANK_INDICATOR_DEAD),
            MapIconKind::Destruct => *et == ET_EXPLOSIVE_INDICATOR,
            MapIconKind::Construct => *et == ET_CONSTRUCTIBLE_INDICATOR,
            _ => false,
        })
        .filter_map(|(_, pos)| {
            let p = pos.truncate();
            let d2 = p.distance_squared(approx);
            (d2 <= max_d2).then_some((p, d2))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(p, _)| p)
}

/// Resolved active / next objective for compact map captions (compass & expanded automap).
#[derive(Debug, Clone, PartialEq)]
pub struct PrimaryObjectiveSummary {
    /// Clean objective name (Quake color codes stripped).
    pub name: String,
    /// Concise tactical action tag (`"CARRIER"`, `"DYNAMITE"`, `"ESCORT"`, `"BUILD"`, `"DESTROY"`,
    /// `"OBJ"`).
    pub tag: &'static str,
    /// World XY position.
    pub world: Vec2,
    /// 2D world distance from the viewer (Quake units).
    pub distance_units: f32,
    /// Priority (`Primary` or `Urgent`).
    pub priority: MapIconPriority,
}

/// Selects the highest-priority active objective from `icons` (urgent before primary, ties broken
/// by proximity to `viewer_pos`).
#[must_use]
pub fn primary_objective_summary(
    icons: &[MapIcon],
    viewer_pos: Vec2,
) -> Option<PrimaryObjectiveSummary> {
    let best = icons
        .iter()
        .filter(|icon| {
            icon.priority >= MapIconPriority::Primary
                && !matches!(
                    icon.kind,
                    MapIconKind::SpottedEnemy | MapIconKind::EnemyVehicle
                )
        })
        .min_by(|a, b| {
            // Higher priority first, then nearer to the viewer.
            b.priority.cmp(&a.priority).then_with(|| {
                a.world
                    .distance_squared(viewer_pos)
                    .total_cmp(&b.world.distance_squared(viewer_pos))
            })
        })?;
    let stripped = etgold_cvar::strip_colors(&best.label);
    let clean = stripped.trim();
    let (default_tag, fallback_name) = match best.kind {
        MapIconKind::ObjectiveCarrier => ("CARRIER", "Objective Carrier"),
        MapIconKind::Destruct if best.priority == MapIconPriority::Urgent => {
            ("DYNAMITE", "Armed Dynamite")
        }
        MapIconKind::Destruct => ("DESTROY", "Destroy Objective"),
        MapIconKind::Construct => ("BUILD", "Construct Objective"),
        MapIconKind::Tank => ("ESCORT", "Escort Vehicle"),
        _ => ("OBJ", "Primary Objective"),
    };
    let tag = best.tag_override.unwrap_or(default_tag);
    let name = if clean.is_empty() {
        fallback_name.to_owned()
    } else {
        clean.to_owned()
    };
    Some(PrimaryObjectiveSummary {
        name,
        tag,
        world: best.world,
        distance_units: best.world.distance(viewer_pos),
        priority: best.priority,
    })
}

/// Tactical directive for a prioritized Territory / Frontline / Conquest objective (#165).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerritoryDirective {
    /// Defend a friendly sector under active enemy capture pressure.
    Defend,
    /// Reconnect a friendly sector disconnected from HQ supply.
    ReconnectSupply,
    /// Capture the active Frontline sector or nearest attackable sector.
    Capture,
}

impl TerritoryDirective {
    /// Compact tactical tag for compass captions and expanded automap headers.
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Defend => "DEFEND",
            Self::ReconnectSupply => "CUT OFF",
            Self::Capture => "CAPTURE",
        }
    }

    /// Full directive verb for the Limbo aged-parchment dossier sitrep.
    #[must_use]
    pub const fn dossier_verb(self) -> &'static str {
        match self {
            Self::Defend => "DEFEND",
            Self::ReconnectSupply => "RECONNECT SUPPLY",
            Self::Capture => "CAPTURE",
        }
    }
}

/// Prioritized territory objective target resolved for the viewer's team (#165).
#[derive(Debug, Clone, PartialEq)]
pub struct TerritoryObjectiveTarget {
    /// Target region index.
    pub region_index: usize,
    /// Clean display label (e.g., `"Millford Crossing [B]"` for multi-point sectors).
    pub label: String,
    /// Tactical directive (`Defend` / `ReconnectSupply` / `Capture`).
    pub directive: TerritoryDirective,
    /// World XY coordinates (nearest unowned capture point or region center).
    pub world: Vec2,
    /// Visual priority (`Urgent` for friendly contested / cut-off, `Primary` for attack targets).
    pub priority: MapIconPriority,
    /// Team color hint for the objective icon.
    pub team: CgTeam,
}

const fn is_attackable_by(region: &TerritoryRegionView, team: CgTeam) -> bool {
    if region.inactive {
        return false;
    }
    match team {
        CgTeam::Axis => region.attackable_by_axis,
        CgTeam::Allies => region.attackable_by_allies,
        CgTeam::Spectator | CgTeam::Free => {
            region.attackable_by_axis || region.attackable_by_allies
        }
    }
}

fn target_point_in_region(
    overlay: TerritoryMapOverlayRef<'_>,
    region: &TerritoryRegionView,
    viewer_team: CgTeam,
    viewer_pos: Vec2,
) -> (Vec2, String) {
    let active_team = matches!(viewer_team, CgTeam::Axis | CgTeam::Allies);
    let pick_nearest = |pred: &dyn Fn(&CapturePointView) -> bool| -> Option<&CapturePointView> {
        overlay
            .capture_points
            .iter()
            .filter(|pt| pt.region_index == region.index && pred(pt))
            .min_by(|a, b| {
                a.origin
                    .truncate()
                    .distance_squared(viewer_pos)
                    .total_cmp(&b.origin.truncate().distance_squared(viewer_pos))
            })
    };

    let chosen = if active_team {
        pick_nearest(&|pt| pt.owner != viewer_team)
            .or_else(|| {
                pick_nearest(&|pt| {
                    pt.capturing_team != viewer_team || pt.rate_pct_per_sec.abs() > 0.1
                })
            })
            .or_else(|| pick_nearest(&|_| true))
    } else {
        pick_nearest(&|pt| pt.rate_pct_per_sec.abs() > 0.1 || pt.owner == CgTeam::Free)
            .or_else(|| pick_nearest(&|_| true))
    };

    match chosen {
        Some(pt) => {
            let label = if region.points_total > 1 && !pt.name.trim().is_empty() {
                format!("{} [{}]", region.name.trim(), pt.name.trim())
            } else {
                region.name.clone()
            };
            (pt.origin.truncate(), label)
        }
        None => (region.center.truncate(), region.name.clone()),
    }
}

/// Resolves the highest-priority active Territory / Frontline / Conquest objective for
/// `viewer_team` relative to `viewer_pos` (#165):
///
/// 1. **Urgent (`DEFEND` / `CUT OFF`):** Friendly sector currently contested or disconnected from
///    HQ supply (contested sectors first, ties broken by proximity).
/// 2. **Primary (`CAPTURE`):** Active Frontline sector (in Frontline mode) or nearest attackable
///    sector, targeting the nearest unowned capture point inside multi-point sectors.
/// 3. **Spectators:** Nearest contested sector -> active Frontline sector -> cut-off non-HQ
///    sector -> nearest attackable non-HQ sector.
#[must_use]
pub fn resolve_territory_objective(
    overlay: TerritoryMapOverlayRef<'_>,
    viewer_team: CgTeam,
    viewer_pos: Vec2,
) -> Option<TerritoryObjectiveTarget> {
    if overlay.regions.is_empty() {
        return None;
    }

    if matches!(viewer_team, CgTeam::Axis | CgTeam::Allies) {
        // 1. Urgent: friendly sector contested or cut off from HQ supply.
        let urgent = overlay
            .regions
            .iter()
            .filter(|r| r.owner == viewer_team && (r.contested || r.cut_off))
            .map(|r| {
                let (world, label) = target_point_in_region(overlay, r, viewer_team, viewer_pos);
                let dist_sq = world.distance_squared(viewer_pos);
                (r, world, label, dist_sq)
            })
            .min_by(|a, b| {
                // Actively contested friendly sectors precede supply cut-offs, then nearest.
                (!a.0.contested)
                    .cmp(&(!b.0.contested))
                    .then_with(|| a.3.total_cmp(&b.3))
            });
        if let Some((region, world, label, _)) = urgent {
            let directive = if region.contested {
                TerritoryDirective::Defend
            } else {
                TerritoryDirective::ReconnectSupply
            };
            return Some(TerritoryObjectiveTarget {
                region_index: region.index,
                label,
                directive,
                world,
                priority: MapIconPriority::Urgent,
                team: viewer_team,
            });
        }

        // 2a. Frontline mode: target the active Frontline sector when not yet owned by us.
        if overlay.mode == TerritoryPreset::Frontline
            && let Some(front_idx) = overlay.active_front_index
            && let Some(region) = overlay.regions.iter().find(|r| r.index == front_idx)
            && region.owner != viewer_team
            && !region.inactive
        {
            let (world, label) = target_point_in_region(overlay, region, viewer_team, viewer_pos);
            let team = if matches!(region.owner, CgTeam::Axis | CgTeam::Allies) {
                region.owner
            } else {
                viewer_team
            };
            return Some(TerritoryObjectiveTarget {
                region_index: region.index,
                label,
                directive: TerritoryDirective::Capture,
                world,
                priority: MapIconPriority::Primary,
                team,
            });
        }

        // 2b. Nearest attackable sector (targeting nearest unowned capture point inside it).
        let attack = overlay
            .regions
            .iter()
            .filter(|r| {
                r.owner != viewer_team
                    && r.is_hq_team != Some(viewer_team)
                    && is_attackable_by(r, viewer_team)
            })
            .map(|r| {
                let (world, label) = target_point_in_region(overlay, r, viewer_team, viewer_pos);
                let dist_sq = world.distance_squared(viewer_pos);
                (r, world, label, dist_sq)
            })
            .min_by(|a, b| a.3.total_cmp(&b.3));
        if let Some((region, world, label, _)) = attack {
            let team = if matches!(region.owner, CgTeam::Axis | CgTeam::Allies) {
                region.owner
            } else {
                viewer_team
            };
            return Some(TerritoryObjectiveTarget {
                region_index: region.index,
                label,
                directive: TerritoryDirective::Capture,
                world,
                priority: MapIconPriority::Primary,
                team,
            });
        }
        return None;
    }

    // Spectator / Free viewer: highlight active fight, active Frontline sector, cut-off, or open
    // capture point.
    let pick_spec = |pred: &dyn Fn(&TerritoryRegionView) -> bool| {
        overlay
            .regions
            .iter()
            .filter(|r| pred(r))
            .map(|r| {
                let (world, label) = target_point_in_region(overlay, r, viewer_team, viewer_pos);
                let dist_sq = world.distance_squared(viewer_pos);
                (r, world, label, dist_sq)
            })
            .min_by(|a, b| a.3.total_cmp(&b.3))
    };

    if let Some((region, world, label, _)) = pick_spec(&|r| r.contested) {
        return Some(TerritoryObjectiveTarget {
            region_index: region.index,
            label,
            directive: TerritoryDirective::Defend,
            world,
            priority: MapIconPriority::Urgent,
            team: region.owner,
        });
    }
    if overlay.mode == TerritoryPreset::Frontline
        && let Some(front_idx) = overlay.active_front_index
        && let Some(region) = overlay.regions.iter().find(|r| r.index == front_idx)
        && !region.inactive
    {
        let (world, label) = target_point_in_region(overlay, region, viewer_team, viewer_pos);
        return Some(TerritoryObjectiveTarget {
            region_index: region.index,
            label,
            directive: TerritoryDirective::Capture,
            world,
            priority: MapIconPriority::Primary,
            team: region.owner,
        });
    }
    if let Some((region, world, label, _)) = pick_spec(&|r| r.is_hq_team.is_none() && r.cut_off) {
        return Some(TerritoryObjectiveTarget {
            region_index: region.index,
            label,
            directive: TerritoryDirective::ReconnectSupply,
            world,
            priority: MapIconPriority::Urgent,
            team: region.owner,
        });
    }
    if let Some((region, world, label, _)) =
        pick_spec(&|r| r.is_hq_team.is_none() && is_attackable_by(r, viewer_team))
    {
        return Some(TerritoryObjectiveTarget {
            region_index: region.index,
            label,
            directive: TerritoryDirective::Capture,
            world,
            priority: MapIconPriority::Primary,
            team: region.owner,
        });
    }
    None
}

/// Quantized distance key `(rounded_value_bits, is_feet)` matching [`format_map_distance`].
#[must_use]
pub fn map_distance_cache_key(units: f32, draw_unit: i32) -> (u32, bool) {
    let d = units.max(0.0);
    let feet = draw_unit == 2;
    let rounded = (d * if feet { UNIT_TO_FEET } else { UNIT_TO_METER }).round();
    let normalized = if rounded == 0.0 { 0.0 } else { rounded };
    (normalized.to_bits(), feet)
}

/// Writes the human-readable map distance (`cg_drawUnit`: `2` = feet, otherwise metres) into `out`
/// without allocating when `out` already has capacity.
pub fn write_map_distance(out: &mut String, units: f32, draw_unit: i32) {
    use std::fmt::Write as _;

    out.clear();
    let d = units.max(0.0);
    if draw_unit == 2 {
        let _ = write!(out, "{:.0}ft", (d * UNIT_TO_FEET).round());
    } else {
        let _ = write!(out, "{:.0}m", (d * UNIT_TO_METER).round());
    }
}

/// Human-readable map distance for compass captions (`cg_drawUnit`: `2` = feet, otherwise metres).
#[must_use]
pub fn format_map_distance(units: f32, draw_unit: i32) -> String {
    let mut out = String::new();
    write_map_distance(&mut out, units, draw_unit);
    out
}
