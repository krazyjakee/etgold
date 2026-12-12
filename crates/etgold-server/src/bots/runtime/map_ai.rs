//! Per-map state shared by hosted matches and dedicated native bots.
use std::fs;
use std::io::Read;
use std::path::{Component, Path};

use etgold_bsp::{
    EgwNavMesh, NAV_AREA_CROUCH, NAV_AREA_DOORWAY, NAV_AREA_LADDER, NAV_AREA_PRONE,
    NAV_AREA_WALKABLE, NAV_AREA_WATER,
};
use etgold_nav::{
    MAX_WAY_BYTES, WayGraph, WayPathFilter, WaySearchScratch, find_way_path_with_scratch, way_flags,
};
use etgold_vfs::Vfs;
use glam::Vec3;

use super::observation::BotPlayerObservation;
use super::script_probe::read_map_text_candidate;
use super::{BotClass, BotRuntime, vfs_load};
use crate::bots::classic_modes::{
    BotTriggerEvent, ClassicBotHints, ClassicMapGoals, NavGateTargetSpec, StageApplyTargets,
    StageEntityObservation, StageFrameEffects, StageProgressionEngine, TriggerEntityState,
};
use crate::bots::path::{BotTeam, DynamicGateKind, NavPath, NavWaypoint, PathFilter};
use crate::bots::scheduler::BotScheduler;
use crate::bots::weapon_restrictions::WeaponRestrictions;

#[derive(Debug, Default)]
pub(super) struct MapAi {
    pub(super) stages: StageProgressionEngine,
    pub(super) way: Option<WayGraph>,
    way_scratch: WaySearchScratch,
    entity_obs_scratch: Vec<StageEntityObservation>,
    player_name_cache: Vec<String>,
    initial_flags: Vec<u64>,
    initial_goals: Option<ClassicMapGoals>,
    initial_limits: Option<WeaponRestrictions>,
    pending: bool,
    next_roles: u64,
    observe_entities: bool,
}

fn cached_player_name(cache: &mut Vec<String>, slot: usize) -> &str {
    if slot >= cache.len() {
        let start = cache.len();
        cache.reserve(slot + 1 - start);
        for idx in start..=slot {
            cache.push(format!("player_{idx}"));
        }
    }
    cache[slot].as_str()
}

#[allow(clippy::too_many_arguments)]
fn push_entity_obs(
    buf: &mut Vec<StageEntityObservation>,
    len: &mut usize,
    entity_num: i32,
    name: &str,
    team: BotTeam,
    class: Option<BotClass>,
    pos: Vec3,
    state: Option<TriggerEntityState>,
) {
    if let Some(entry) = buf.get_mut(*len) {
        entry.entity_num = entity_num;
        entry.name.clear();
        entry.name.push_str(name);
        entry.team = team;
        entry.class = class;
        entry.pos = pos;
        entry.state = state;
    } else {
        buf.push(StageEntityObservation {
            entity_num,
            name: name.to_owned(),
            team,
            class,
            pos,
            state,
        });
    }
    *len += 1;
}

fn disk_bytes(root: &Path, rel: &str, limit: usize) -> Option<(String, Vec<u8>)> {
    if root.as_os_str().is_empty() {
        return None;
    }
    let path = root.join(rel);
    let meta = fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > limit as u64 {
        return None;
    }
    let mut data = Vec::new();
    fs::File::open(&path)
        .ok()?
        .take(limit as u64 + 1)
        .read_to_end(&mut data)
        .ok()?;
    (data.len() <= limit).then(|| (path.display().to_string(), data))
}

pub(super) fn read_candidate(
    vfs: &Vfs,
    home: Option<&Path>,
    rel: &str,
    limit: usize,
) -> Option<(String, Vec<u8>)> {
    if rel.contains(['\\', ':', '\0'])
        || rel
            .split('/')
            .any(|p| p.is_empty() || p == ".." || p == ".")
        || !Path::new(rel)
            .components()
            .all(|p| matches!(p, Component::Normal(_)))
    {
        return None;
    }
    if let Some(file) = home.and_then(|root| disk_bytes(root, rel, limit)) {
        return Some(file);
    }
    if let Ok(data) = vfs
        .read_bytes(rel)
        .or_else(|_| vfs.read_discoverable_bytes(rel))
        && data.len() <= limit
    {
        return Some((format!("vfs:{rel}"), data));
    }
    // A local etmain game may share the Legacy install's nav directory. Read only
    // data files, without mounting another mod or loading its executable modules.
    if rel.starts_with("omni-bot/et/nav/") || !rel.contains('/') {
        let cfg = vfs.config();
        for root in [&cfg.home_path, &cfg.base_path] {
            if root.as_os_str().is_empty() {
                continue;
            }
            let dir = if rel.contains('/') {
                "legacy"
            } else {
                "etmain"
            };
            if let Some(file) = disk_bytes(&root.join(dir), rel, limit) {
                return Some(file);
            }
        }
    }
    None
}

impl BotRuntime {
    pub(super) fn reset_map_ai(&mut self) {
        if let Some(limits) = self.map_ai.initial_limits.take() {
            self.weapon_restrictions = limits;
        }
        self.map_ai = MapAi::default();
        self.invalidate_nav_caches();
    }

    pub(super) fn restart_map_ai(&mut self) {
        self.class_manager.clear_stage_limits();
        let ai = &mut self.map_ai;
        if let Some(ref limits) = ai.initial_limits {
            self.weapon_restrictions.clone_from(limits);
        }
        if let Some(ref goals) = ai.initial_goals {
            self.classic_goals = Some(goals.clone());
        }
        if let Some(graph) = &mut ai.way {
            for (wp, flags) in graph.waypoints.iter_mut().zip(&ai.initial_flags) {
                wp.flags = *flags;
            }
        }
        ai.stages.reset();
        ai.pending = true;
        ai.next_roles = 0;
        self.active_script_summary.stage_index = 0;
        self.active_script_summary.gm_running = false;
        self.active_script_summary.gm_triggers = 0;
    }

    pub(super) fn load_map_ai(
        &mut self,
        map: &str,
        vfs: &Vfs,
        home: Option<&Path>,
        hints: Option<ClassicBotHints>,
    ) {
        if map.is_empty() || map.contains(['/', '\\', ':', '\0']) || map.contains("..") {
            return;
        }
        let ai = &mut self.map_ai;
        let summary = &mut self.active_script_summary;
        if let Some(hints) = hints {
            ai.observe_entities = !hints.triggers.is_empty() || !hints.stages.is_empty();
            ai.stages.load_hints(hints);
        }
        if let Some((source, script)) =
            read_map_text_candidate(vfs, home, &format!("maps/{map}.script"))
        {
            ai.stages.load_map_script(&script);
            summary.map_script_path = Some(source);
        }
        for prefix in ["maps/", "nav/", "omni-bot/et/nav/", ""] {
            if ai.stages.gm_runtime().is_none()
                && let Some((source, script)) =
                    read_map_text_candidate(vfs, home, &format!("{prefix}{map}.gm"))
            {
                summary.map_gm_path = Some(source.clone());
                if let Err(err) = ai.stages.load_gm_script(&script) {
                    tracing::warn!(%source, %err, "could not load bot map script");
                }
            }
            if ai.way.is_none()
                && let Some((source, bytes)) =
                    read_candidate(vfs, home, &format!("{prefix}{map}.way"), MAX_WAY_BYTES)
            {
                match WayGraph::decode(&bytes) {
                    Ok(graph) if !graph.waypoints.is_empty() => {
                        summary.waypoint_count = graph.waypoints.len();
                        summary.way_path = Some(source);
                        ai.initial_flags = graph.waypoints.iter().map(|wp| wp.flags).collect();
                        ai.way = Some(graph);
                    }
                    Ok(_) => tracing::warn!(%source, "empty bot waypoint graph"),
                    Err(err) => tracing::warn!(%source, %err, "ignoring invalid waypoint graph"),
                }
            }
        }
        ai.initial_goals = self.classic_goals.clone();
        ai.pending = true;
        tracing::info!(map, script = ?summary.map_gm_path, goals = summary.goals_gm_imported,
            waypoints = summary.waypoint_count, "loaded bot map data");
    }

    /// Initialize stage class quotas before the server fills its first bot slots.
    pub(crate) fn initialize_map_ai(&mut self, now: i32, nav: Option<&EgwNavMesh>) {
        if self.map_ai.pending {
            self.advance_map_ai(now.max(0) as u64, &[], &[], nav);
            self.map_ai.next_roles = 0;
        }
    }

    /// Native BSP matches expose objective state through the game host, while
    /// external Classic hosts publish it through the shared-entity observer.
    pub(crate) fn sync_native_objectives(
        &mut self,
        objectives: &[crate::objectives::BotMapObjective],
        flags: &[crate::objectives::BotCaptureFlag],
    ) {
        use crate::bots::classic_modes::ClassicGoalKind;
        use crate::interest::EntityTeam;
        if self.egw_objective_map.is_some() {
            return;
        }
        let Some(goals) = &mut self.classic_goals else {
            return;
        };
        for goal in &mut goals.goals {
            match &mut goal.kind {
                ClassicGoalKind::CheckpointFlag { owner, .. } => {
                    if let Some(flag) = flags
                        .iter()
                        .find(|f| f.pos.distance_squared(goal.pos) < 96.0_f32.powi(2))
                    {
                        *owner = match flag.owner {
                            EntityTeam::Axis => Some(BotTeam::Axis),
                            EntityTeam::Allies => Some(BotTeam::Allies),
                            EntityTeam::Neutral => None,
                        };
                    }
                }
                ClassicGoalKind::PlantExplosive { destroyed, .. } => {
                    // A scripted PLANT and BUILD often share the same trigger.
                    // The opposing team can only attack it after it is built.
                    if let Some(o) = objectives
                        .iter()
                        .filter(|o| o.in_reach(goal.pos))
                        .min_by(|a, b| a.distance_to(goal.pos).total_cmp(&b.distance_to(goal.pos)))
                    {
                        *destroyed = !o.destroyable_by.contains(&true);
                    }
                }
                ClassicGoalKind::BuildConstructible { built, .. } => {
                    if let Some(o) = objectives
                        .iter()
                        .filter(|o| o.in_reach(goal.pos))
                        .min_by(|a, b| a.distance_to(goal.pos).total_cmp(&b.distance_to(goal.pos)))
                    {
                        *built = o.buildable_by == EntityTeam::Neutral;
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn advance_map_ai(
        &mut self,
        now: u64,
        events: &[BotTriggerEvent],
        players: &[BotPlayerObservation],
        navmesh: Option<&EgwNavMesh>,
    ) {
        let (Some(observer), Some(goals)) =
            (self.classic_observer.as_ref(), self.classic_goals.as_mut())
        else {
            return;
        };
        let ai = &mut self.map_ai;
        let mut targets = StageApplyTargets {
            goals,
            class_manager: Some(&mut self.class_manager),
            weapon_restrictions: Some(&mut self.weapon_restrictions),
            dynamic_nav: Some(&mut self.manager.dynamic_nav),
            navmesh,
            observer: Some(observer),
        };
        let first = std::mem::take(&mut ai.pending);
        let mut reroute = false;
        if first {
            ai.initial_limits = targets.weapon_restrictions.as_deref().cloned();
            let effects = ai.stages.on_map_load(now, &mut targets);
            reroute |= ai.apply_effects(effects);
        }
        let mut entity_count = 0usize;
        if ai.observe_entities
            || ai
                .stages
                .gm_runtime()
                .is_some_and(|gm| gm.region_count() > 0)
        {
            for p in players.iter().filter(|p| p.alive) {
                let name = cached_player_name(&mut ai.player_name_cache, p.slot_idx);
                push_entity_obs(
                    &mut ai.entity_obs_scratch,
                    &mut entity_count,
                    p.slot_idx as i32,
                    name,
                    p.team,
                    Some(p.class),
                    p.origin,
                    None,
                );
            }
            for (model, brush) in observer.tracked_brushes.iter().take(1024) {
                let Some(meta) = observer.inline_models.get(model) else {
                    continue;
                };
                if !brush.ever_seen {
                    continue;
                }
                let state = if !brush.linked {
                    TriggerEntityState::Invisible
                } else if brush.damaged {
                    TriggerEntityState::Damaged
                } else if meta.is_bridge_or_ramp && brush.solid {
                    TriggerEntityState::Built
                } else if meta.is_barrier_or_wall && !brush.solid {
                    TriggerEntityState::Destroyed
                } else if brush.open {
                    TriggerEntityState::Open
                } else {
                    TriggerEntityState::Closed
                };
                push_entity_obs(
                    &mut ai.entity_obs_scratch,
                    &mut entity_count,
                    brush.entity_num.unwrap_or(-1),
                    &meta.name,
                    meta.team_owner.unwrap_or(BotTeam::Spectator),
                    None,
                    brush.origin,
                    Some(state),
                );
            }
        }
        let effects = ai.stages.step(
            now,
            events,
            Some(&observer.configstrings),
            &ai.entity_obs_scratch[..entity_count],
            &mut targets,
        );
        reroute |= ai.apply_effects(effects);
        let summary = &mut self.active_script_summary;
        summary.stage_index = ai.stages.current_stage();
        if let Some(gm) = ai.stages.gm_runtime() {
            summary.gm_running = gm.is_map_loaded();
            summary.gm_triggers = gm.trigger_count();
        }
        if now >= ai.next_roles {
            ai.next_roles = now.saturating_add(1000);
            for team in [BotTeam::Axis, BotTeam::Allies] {
                if !goals.roles.quotas_for(team).is_empty() {
                    let roster: Vec<_> = players
                        .iter()
                        .filter(|p| p.is_bot && p.team == team)
                        .map(|p| (p.slot_idx, p.class))
                        .collect();
                    goals.roles.rebalance_team(team, &roster);
                }
            }
        }
        if first || reroute || !events.is_empty() {
            goals.configure_blackboard_caps(&mut self.blackboard);
        }
        if reroute {
            self.clear_bot_goal_decisions(None);
            self.invalidate_nav_caches();
        }
    }
}

impl MapAi {
    fn apply_effects(&mut self, effects: StageFrameEffects) -> bool {
        if effects.roles_dirty || effects.stage_changed {
            self.next_roles = 0;
        }
        if effects.stage_changed {
            tracing::info!(stage = effects.stage_index, "bot objective stage changed");
        }
        for msg in effects.warnings.iter().take(4) {
            tracing::warn!(%msg, "bot map script");
        }
        if let Some(graph) = &mut self.way {
            for update in &effects.nav_gate_updates {
                let NavGateTargetSpec::ByName(name) = &update.target else {
                    continue;
                };
                let DynamicGateKind::Locked { open } = update.gate else {
                    continue;
                };
                if name.is_empty() {
                    continue;
                }
                for wp in &mut graph.waypoints {
                    if wp.name.eq_ignore_ascii_case(name) {
                        if open {
                            wp.flags &= !way_flags::CLOSED;
                        } else {
                            wp.flags |= way_flags::CLOSED;
                        }
                    }
                }
            }
        }
        effects.dynamic_paths_updated || effects.stage_changed || effects.roles_dirty
    }

    /// A scripted detour on the mesh can end below a crossing that only exists
    /// in the waypoint graph. Preserve complete routes and keep a partial route
    /// for continuation if there is no complete alternative within budget.
    pub(super) fn infantry_path(
        &mut self,
        scheduler: &mut BotScheduler,
        start: Vec3,
        goal: Vec3,
        filter: &PathFilter,
        generation: u64,
        mesh_path: Option<NavPath>,
    ) -> Option<NavPath> {
        if self.way.is_none() || mesh_path.as_ref().is_some_and(|p| !p.partial) {
            return mesh_path;
        }
        let Some(limit) = scheduler.waypoint_budget() else {
            return mesh_path;
        };
        let path = self.path(
            start,
            goal,
            filter.team,
            filter.disguised_covert,
            generation,
            limit,
        );
        scheduler.record_waypoint_query(path.as_ref().map_or(limit, |p| p.expansions));
        path.or(mesh_path)
    }

    pub(super) fn path(
        &mut self,
        start: Vec3,
        goal: Vec3,
        team: BotTeam,
        disguised: bool,
        generation: u64,
        max_expansions: usize,
    ) -> Option<NavPath> {
        let graph = self.way.as_ref()?;
        let filter = WayPathFilter {
            team_flag: match team {
                BotTeam::Axis => way_flags::TEAM1,
                BotTeam::Allies => way_flags::TEAM2,
                BotTeam::Spectator => return None,
            },
            max_snap_distance: 320.0,
            max_expansions,
            is_infiltrator: disguised,
            ..Default::default()
        };
        let route = find_way_path_with_scratch(graph, start, goal, &filter, &mut self.way_scratch)?;
        if route.partial || route.nodes.len() < 2 {
            return None;
        }
        let mut path = vfs_load::direct_fallback_path(start, goal, generation);
        let end = path.waypoints.pop()?;
        for node in route.nodes {
            let mut area = NAV_AREA_WALKABLE;
            for (flag, bit) in [
                (way_flags::CROUCH, NAV_AREA_CROUCH),
                (way_flags::PRONE, NAV_AREA_PRONE),
                (way_flags::CLIMB, NAV_AREA_LADDER),
                (way_flags::DOOR, NAV_AREA_DOORWAY),
                (way_flags::WATER, NAV_AREA_WATER),
            ] {
                if node.flags & flag != 0 {
                    area |= bit;
                }
            }
            path.waypoints.push(NavWaypoint {
                pos: node.pos,
                area_flags: area,
                poly: None,
                offmesh_link: None,
                is_offmesh_exit: false,
            });
        }
        path.waypoints.push(end);
        path.total_cost = route.total_cost;
        path.expansions = route.expansions;
        Some(path)
    }
}

#[cfg(test)]
mod tests;
