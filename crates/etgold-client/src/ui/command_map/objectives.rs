//! Primary objective resolution (`oidInfo` / `entnfo`) for map highlights and compass captions.

use bevy::prelude::*;
use etgold_cgame::{CGameState, MAX_OID_TRIGGERS, MapEntityInfo, ObjectiveState, Team as CgTeam};
use etgold_cgame::objectives::{MAX_OBJECTIVES, ObjectiveStatus, OidInfo};
use glam::{Vec2, Vec3};

use super::{
    ET_CONSTRUCTIBLE_INDICATOR, ET_EXPLOSIVE_INDICATOR, ET_TANK_INDICATOR, ET_TANK_INDICATOR_DEAD,
    UNIT_TO_FEET, UNIT_TO_METER,
};
use super::icons::{MapIcon, MapIconKind, MapIconPriority};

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
        .filter(|icon| icon.priority >= MapIconPriority::Primary)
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
    let (tag, fallback_name) = match best.kind {
        MapIconKind::ObjectiveCarrier => ("CARRIER", "Objective Carrier"),
        MapIconKind::Destruct if best.priority == MapIconPriority::Urgent => {
            ("DYNAMITE", "Armed Dynamite")
        }
        MapIconKind::Destruct => ("DESTROY", "Destroy Objective"),
        MapIconKind::Construct => ("BUILD", "Construct Objective"),
        MapIconKind::Tank => ("ESCORT", "Escort Vehicle"),
        _ => ("OBJ", "Primary Objective"),
    };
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

/// Human-readable map distance for compass captions (`cg_drawUnit`: `2` = feet, otherwise metres).
#[must_use]
pub fn format_map_distance(units: f32, draw_unit: i32) -> String {
    let d = units.max(0.0);
    if draw_unit == 2 {
        format!("{:.0}ft", (d * UNIT_TO_FEET).round())
    } else {
        format!("{:.0}m", (d * UNIT_TO_METER).round())
    }
}
