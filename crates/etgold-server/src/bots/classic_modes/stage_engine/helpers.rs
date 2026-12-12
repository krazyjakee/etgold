use glam::Vec3;

use super::StageApplyTargets;
use crate::bots::classic_modes::events::BotTriggerEvent;
use crate::bots::classic_modes::gm_runtime::GmTriggerInfo;
use crate::bots::classic_modes::hints::{NavGateTargetSpec, SpawnTargetSpec, TriggerEventKind};
use crate::bots::classic_modes::map_script::{MapScriptEntityState, normalize_match_text};
use crate::bots::classic_modes::mutations::goal_name_matches_pattern;
use crate::bots::classic_modes::types::{ClassicMapGoals, GoalTeamMask};
use crate::bots::path::{BotTeam, DynamicGateKind};

const NAV_GATE_QUERY_PAD: Vec3 = Vec3::new(16.0, 16.0, 32.0);

#[inline]
pub(super) const fn team_slot(team: BotTeam) -> Option<usize> {
    match team {
        BotTeam::Axis => Some(0),
        BotTeam::Allies => Some(1),
        BotTeam::Spectator => None,
    }
}

pub(super) fn resolve_spawn_spec(
    spec: &SpawnTargetSpec,
    team: BotTeam,
    goals: &ClassicMapGoals,
) -> Option<u8> {
    match spec {
        SpawnTargetSpec::Index(idx) => Some(*idx),
        SpawnTargetSpec::Name(name) => {
            let norm = normalize_match_text(name);
            if norm.is_empty() {
                return None;
            }
            goals
                .spawns
                .iter()
                .find(|sp| sp.active && sp.owner == team && spawn_names_match(&sp.name, &norm))
                .or_else(|| {
                    goals
                        .spawns
                        .iter()
                        .find(|sp| sp.owner == team && spawn_names_match(&sp.name, &norm))
                })
                .and_then(|sp| u8::try_from(sp.entity_index).ok().filter(|&n| n > 0))
        }
    }
}

fn spawn_names_match(spawn_name: &str, norm_query: &str) -> bool {
    let sp_norm = normalize_match_text(spawn_name);
    !sp_norm.is_empty()
        && (sp_norm == norm_query || sp_norm.contains(norm_query) || norm_query.contains(&sp_norm))
}

pub(super) fn set_spawn_active_by_name(
    goals: &mut ClassicMapGoals,
    raw_name: &str,
    owner_override: Option<BotTeam>,
    active: bool,
) {
    let clean = strip_script_entity_suffixes(raw_name);
    if clean.is_empty() {
        return;
    }
    for sp in &mut goals.spawns {
        if spawn_names_match(&sp.name, &clean) {
            sp.active = active;
            if let Some(team) = owner_override {
                sp.owner = team;
            }
        }
    }
}

pub(super) fn apply_script_setstate(
    goals: &mut ClassicMapGoals,
    target: &str,
    state: MapScriptEntityState,
) {
    let clean_target = strip_script_entity_suffixes(target);
    if clean_target.is_empty() {
        return;
    }
    let available = !matches!(state, MapScriptEntityState::Invisible);

    for goal in &mut goals.goals {
        let g_norm = normalize_match_text(&goal.name);
        if g_norm.is_empty() {
            continue;
        }
        if g_norm == clean_target
            || g_norm.contains(&clean_target)
            || clean_target.contains(&g_norm)
        {
            goal.props.set_available_for(BotTeam::Axis, available);
            goal.props.set_available_for(BotTeam::Allies, available);
            goal.active = available;
        }
    }
    set_spawn_active_by_name(goals, target, None, available);
}

pub(super) fn boost_matching_goal_priority(
    goals: &mut ClassicMapGoals,
    oid_name: &str,
    team: GoalTeamMask,
    priority: f32,
) {
    let norm = normalize_match_text(oid_name);
    if norm.is_empty() {
        return;
    }
    for goal in &mut goals.goals {
        let g_norm = normalize_match_text(&goal.name);
        if !g_norm.is_empty()
            && (g_norm == norm || g_norm.contains(&norm) || norm.contains(&g_norm))
        {
            match team {
                GoalTeamMask::AxisOnly => goal.props.set_priority_for(BotTeam::Axis, priority),
                GoalTeamMask::AlliesOnly => goal.props.set_priority_for(BotTeam::Allies, priority),
                GoalTeamMask::Both => {
                    goal.props.set_priority_for(BotTeam::Axis, priority);
                    goal.props.set_priority_for(BotTeam::Allies, priority);
                }
            }
        }
    }
}

fn strip_script_entity_suffixes(raw: &str) -> String {
    let mut s = normalize_match_text(raw);
    for suffix in [
        " toi",
        " wobj",
        " spawns",
        " spawn",
        " materials",
        " script",
        " trigger",
    ] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            s = stripped.trim().to_owned();
        }
    }
    s
}

pub(super) fn event_matches_hint_rule(
    ev: &BotTriggerEvent,
    expected_kind: TriggerEventKind,
    target_pattern: Option<&str>,
    team_filter: Option<BotTeam>,
) -> bool {
    let (ev_kind, text, ev_team): (TriggerEventKind, &str, Option<BotTeam>) = match ev {
        BotTriggerEvent::ObjectiveDestroyed {
            target_text, team, ..
        } => (TriggerEventKind::ObjectiveDestroyed, target_text, *team),
        BotTriggerEvent::ConstructibleBuilt {
            target_text, team, ..
        } => (TriggerEventKind::ConstructibleBuilt, target_text, *team),
        BotTriggerEvent::ConstructibleDestroyed {
            target_text, team, ..
        } => (TriggerEventKind::ConstructibleDestroyed, target_text, *team),
        BotTriggerEvent::DynamitePlanted {
            target_text, team, ..
        } => (TriggerEventKind::DynamitePlanted, target_text, *team),
        BotTriggerEvent::DynamiteDefused {
            target_text, team, ..
        } => (TriggerEventKind::DynamiteDefused, target_text, *team),
        BotTriggerEvent::FlagStolen {
            item_text, team, ..
        } => (TriggerEventKind::FlagStolen, item_text, *team),
        BotTriggerEvent::FlagDropped {
            item_text, team, ..
        } => (TriggerEventKind::FlagDropped, item_text, *team),
        BotTriggerEvent::FlagReturned {
            item_text, team, ..
        } => (TriggerEventKind::FlagReturned, item_text, *team),
        BotTriggerEvent::FlagCaptured {
            item_text, team, ..
        } => (TriggerEventKind::FlagCaptured, item_text, *team),
        BotTriggerEvent::CheckpointCaptured {
            target_text, team, ..
        } => (TriggerEventKind::CheckpointCaptured, target_text, *team),
        BotTriggerEvent::MoverDamaged { target_text, .. } => {
            (TriggerEventKind::MoverDamaged, target_text, None)
        }
        BotTriggerEvent::MoverRepaired { target_text, .. } => {
            (TriggerEventKind::MoverRepaired, target_text, None)
        }
        _ => return false,
    };

    if ev_kind != expected_kind {
        return false;
    }
    if let Some(req_team) = team_filter
        && ev_team != Some(req_team)
    {
        return false;
    }
    if let Some(pat) = target_pattern {
        let norm_pat = normalize_match_text(pat);
        let norm_txt = normalize_match_text(text);
        if !norm_pat.is_empty()
            && !norm_txt.contains(&norm_pat)
            && !goal_name_matches_pattern(text, pat)
        {
            return false;
        }
    }
    true
}

pub(super) fn trigger_event_to_gm_text(ev: &BotTriggerEvent) -> Option<(String, GmTriggerInfo)> {
    match ev {
        BotTriggerEvent::ObjectiveAnnouncement { clean_text, .. } => Some((
            clean_text.clone(),
            GmTriggerInfo {
                entity_num: None,
                entity_name: None,
                action: clean_text.clone(),
            },
        )),
        BotTriggerEvent::ObjectiveDestroyed { target_text, .. }
        | BotTriggerEvent::ConstructibleBuilt { target_text, .. }
        | BotTriggerEvent::ConstructibleDestroyed { target_text, .. }
        | BotTriggerEvent::DynamitePlanted { target_text, .. }
        | BotTriggerEvent::DynamiteDefused { target_text, .. }
        | BotTriggerEvent::CheckpointCaptured { target_text, .. }
        | BotTriggerEvent::MoverDamaged { target_text, .. }
        | BotTriggerEvent::MoverRepaired { target_text, .. } => Some((
            target_text.clone(),
            GmTriggerInfo {
                entity_num: None,
                entity_name: Some(target_text.clone()),
                action: target_text.clone(),
            },
        )),
        BotTriggerEvent::FlagStolen { item_text, .. }
        | BotTriggerEvent::FlagDropped { item_text, .. }
        | BotTriggerEvent::FlagReturned { item_text, .. }
        | BotTriggerEvent::FlagCaptured { item_text, .. } => Some((
            item_text.clone(),
            GmTriggerInfo {
                entity_num: None,
                entity_name: Some(item_text.clone()),
                action: item_text.clone(),
            },
        )),
        _ => None,
    }
}

pub(super) fn apply_nav_gate_update(
    target: &NavGateTargetSpec,
    gate: DynamicGateKind,
    targets: &mut StageApplyTargets<'_>,
) {
    let (Some(nav), Some(dyn_nav)) = (targets.navmesh, targets.dynamic_nav.as_deref_mut()) else {
        return;
    };
    let bounds_opt: Option<(Vec3, Vec3)> = match target {
        NavGateTargetSpec::ByAabb { mins, maxs } => Some((*mins, *maxs)),
        NavGateTargetSpec::ByName(name) => targets.observer.and_then(|observer| {
            let norm = normalize_match_text(name);
            observer
                .inline_models
                .iter()
                .find_map(|(&model_idx, entry)| {
                    let entry_norm = normalize_match_text(&entry.name);
                    if entry_norm == norm
                        || entry_norm.contains(&norm)
                        || norm.contains(&entry_norm)
                    {
                        let tracked = observer.tracked_brushes.get(&model_idx)?;
                        (tracked.absmin.x < tracked.absmax.x
                            && tracked.absmin.y < tracked.absmax.y
                            && tracked.absmin.z < tracked.absmax.z)
                            .then_some((tracked.absmin, tracked.absmax))
                    } else {
                        None
                    }
                })
        }),
    };
    if let Some((mins, maxs)) = bounds_opt {
        let qmins = mins.min(maxs) - NAV_GATE_QUERY_PAD;
        let qmaxs = mins.max(maxs) + NAV_GATE_QUERY_PAD;
        for poly_ref in nav.query_polys_in_aabb(qmins, qmaxs) {
            dyn_nav.set_poly_gate(poly_ref, gate);
        }
    }
}

pub(super) fn point_in_aabb(pos: Vec3, mins: Vec3, maxs: Vec3) -> bool {
    (mins.x..=maxs.x).contains(&pos.x)
        && (mins.y..=maxs.y).contains(&pos.y)
        && (mins.z..=maxs.z).contains(&pos.z)
}
