use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use etgold_physics::bg_classes::{WP_MORTAR, WP_MORTAR2};
use etgold_physics::weapon::{WP_DYNAMITE, WP_SATCHEL};
use etgold_physics::{CollisionWorld, SeatRole, WeaponState};
use glam::Vec3;

use super::observation::{BotPlayerObservation, BotWorldContext};
use super::vfs_load::{
    build_enemy_clusters, direct_fallback_path, directive_target_pos, ensure_cached_offmesh_index,
    find_squad_anchor,
};
use super::{
    BOARD_MIN_GOAL_DIST, BotRuntime, FOOT_GOAL_HOLD_MS, HUMAN_ASSIST_DURATION_MS,
    HUMAN_VEHICLE_BOARD_DIST,
};
use crate::bots::classic_modes::{
    ClassicActionDecision, ClassicActionKind, ClassicBotContext, weapons_mask_from_ps,
};
use crate::bots::locomotion::LocalObstacle;
use crate::bots::objectives::{
    BotStrategicProfile, EgwObjectiveAssignment, EgwObjectiveDirective, ObjectiveDirectiveKind,
    SectorDefenseAsset,
};
use crate::bots::path::{BotTeam, PathFilter, find_routed_path_with_index};
use crate::bots::perception::{
    BotPosture, CollisionWorldLos, LosChecker, PerceptionObserver, VisibleCandidate,
};
use crate::bots::scheduler::{
    GoalReservationPhase, GoalSlotCaps, PathQueryRequest, SpatialEntry, blackboard_goal_id_i_u,
    blackboard_goal_id_i1, blackboard_goal_id_str_usize, blackboard_goal_id_u2, spatial_flags,
};
use crate::bots::squad::{
    FireteamSyncStatus, HumanRequestAction, VoiceMacro, evaluate_human_request_response,
};
use crate::bots::vehicles::{
    TRUCK_DISMOUNT_DIST, find_vehicle_repair_directive, select_vehicle_to_board,
    vehicle_path_filter_for_spec,
};
use crate::territory::{ExpandedFireteamManager, TerritoryEngine};

/// Budgeted [`LosChecker`] capping per-bot traces to the count allocated by
/// [`crate::bots::scheduler::BotScheduler`].
struct BudgetedLos<'a> {
    inner: CollisionWorldLos<'a>,
    remaining: Cell<usize>,
}

impl<'a> BudgetedLos<'a> {
    fn new(world: &'a dyn CollisionWorld, pass_entity_num: i32, budget: usize) -> Self {
        Self {
            inner: CollisionWorldLos::with_pass_entity(world, pass_entity_num),
            remaining: Cell::new(budget),
        }
    }
}

impl LosChecker for BudgetedLos<'_> {
    fn has_clear_los(&self, start: Vec3, end: Vec3) -> bool {
        let left = self.remaining.get();
        if left == 0 {
            return false;
        }
        self.remaining.set(left - 1);
        self.inner.has_clear_los(start, end)
    }
}

impl BotRuntime {
    pub(super) fn rebuild_spatial_grid(&mut self, ctx: &BotWorldContext<'_>) {
        self.spatial_grid.clear();
        for p in ctx.players {
            let mut flags = 0u32;
            if p.alive {
                flags |= spatial_flags::PLAYER_ALIVE;
            } else if p.wounded {
                flags |= spatial_flags::PLAYER_WOUNDED;
            } else {
                continue;
            }
            self.spatial_grid.insert(SpatialEntry {
                id: p.slot_idx,
                team: p.team,
                pos: p.origin,
                flags,
            });
        }
        for (idx, v) in ctx.vehicles.iter().enumerate() {
            if !v.move_state.destroyed && v.health > 0 {
                self.spatial_grid.insert(SpatialEntry {
                    id: idx,
                    team: BotTeam::from_entity_team(v.team),
                    pos: v.move_state.origin,
                    flags: spatial_flags::VEHICLE,
                });
            }
        }
        for (idx, h) in ctx.hazards.iter().enumerate() {
            self.spatial_grid.insert(SpatialEntry {
                id: idx,
                team: BotTeam::Spectator,
                pos: h.origin,
                flags: spatial_flags::HAZARD,
            });
        }
        for (idx, pk) in ctx.pickups.iter().enumerate() {
            if pk.available {
                self.spatial_grid.insert(SpatialEntry {
                    id: idx,
                    team: BotTeam::Spectator,
                    pos: pk.origin,
                    flags: spatial_flags::PICKUP,
                });
            }
        }
    }

    pub(super) fn run_territory_strategic_pass(
        &mut self,
        ctx: &BotWorldContext<'_>,
        engine: &TerritoryEngine,
        player_by_slot: &HashMap<usize, usize>,
    ) {
        let mut profiles = Vec::with_capacity(self.manager.bot_count());
        for agent in self.manager.agents() {
            let Some(&p_idx) = player_by_slot.get(&agent.client_num) else {
                continue;
            };
            let obs = &ctx.players[p_idx];
            let cid = agent.client_num as i32;
            let ft = engine.fireteams.fireteam_of(cid);
            let has_mortar = obs.has_weapon(WP_MORTAR) || obs.has_weapon(WP_MORTAR2);
            profiles.push(BotStrategicProfile {
                client_num: cid,
                team: agent.team,
                class: agent.class,
                origin: obs.origin,
                fireteam_id: ft.map(|f| f.id),
                is_fireteam_leader: ft.is_some_and(|f| f.leader_client_num == cid),
                has_mortar,
            });
        }

        for team in [BotTeam::Axis, BotTeam::Allies] {
            let Some(enemy_team) = team.opposite() else {
                continue;
            };
            let enemy_clusters = build_enemy_clusters(engine, enemy_team, ctx.players);
            // MG42 emplacements are crewed by `mg42.plan_team` below (feeding them here too would
            // double-assign gunners); maps carry no overwatch / mine-approach data yet.
            let defense_assets: [SectorDefenseAsset; 0] = [];
            let mut assignments = self.territory_director.plan_team(
                engine,
                team,
                ctx.level_time_ms,
                &profiles,
                &defense_assets,
                &enemy_clusters,
            );
            // Native MG42 gunner jobs for idle defenders (R4); rewrites gunners' assignments.
            self.mg42.plan_team(
                engine,
                team,
                ctx.level_time_ms,
                &profiles,
                ctx.players,
                ctx.mg42_emplacements,
                &mut assignments,
            );
            let entity_team = team.to_entity_team();
            for assignment in assignments {
                if let Ok(slot) = usize::try_from(assignment.client_num) {
                    let driver_origin = player_by_slot.get(&slot).and_then(|&p_idx| {
                        let obs = &ctx.players[p_idx];
                        (obs.alive && obs.seat.is_some_and(|s| s.seat_index == 0))
                            .then_some(obs.origin)
                    });
                    let brain = self.brains.entry(slot).or_default();
                    let keep_prev = driver_origin
                        .zip(brain.territory_assignment.as_ref())
                        .is_some_and(|(origin, prev)| {
                            assignment.priority <= prev.priority + 35.0
                                && directive_target_pos(&prev.directive).distance(origin)
                                    > TRUCK_DISMOUNT_DIST
                                && match prev.directive {
                                    ObjectiveDirectiveKind::CapturePoint {
                                        region_index,
                                        point_index,
                                        ..
                                    } => engine.region(region_index).is_some_and(|r| {
                                        r.active
                                            && r.owner != entity_team
                                            && r.capture_points
                                                .iter()
                                                .find(|pt| pt.point_index == point_index)
                                                .is_none_or(|pt| pt.owner != entity_team)
                                    }),
                                    ObjectiveDirectiveKind::DefendSector {
                                        region_index, ..
                                    } => engine
                                        .region(region_index)
                                        .is_some_and(|r| r.active && r.owner == entity_team),
                                    _ => false,
                                }
                        });
                    if !keep_prev {
                        brain.territory_assignment = Some(assignment);
                    }
                }
            }
        }
    }

    pub(super) fn run_egw_objective_strategic_pass(
        &mut self,
        ctx: &BotWorldContext<'_>,
        player_by_slot: &HashMap<usize, usize>,
    ) {
        let Some(obj_map) = self.egw_objective_map.as_ref() else {
            return;
        };

        let mut profiles = Vec::with_capacity(self.manager.bot_count());
        for agent in self.manager.agents() {
            let Some(&p_idx) = player_by_slot.get(&agent.client_num) else {
                continue;
            };
            let obs = &ctx.players[p_idx];
            let has_mortar = obs.has_weapon(WP_MORTAR) || obs.has_weapon(WP_MORTAR2);
            profiles.push(BotStrategicProfile {
                client_num: agent.client_num as i32,
                team: agent.team,
                class: agent.class,
                origin: obs.origin,
                fireteam_id: None,
                is_fireteam_leader: false,
                has_mortar,
            });
        }

        let mut prev_driver_assigns: HashMap<usize, EgwObjectiveAssignment> = HashMap::new();
        for (&slot, brain) in &mut self.brains {
            let is_driver = player_by_slot.get(&slot).is_some_and(|&p_idx| {
                let obs = &ctx.players[p_idx];
                obs.alive && obs.seat.is_some_and(|s| s.seat_index == 0)
            });
            if is_driver
                && let Some(prev) = brain.objective_assignment.take()
                && matches!(
                    prev.directive,
                    EgwObjectiveDirective::AssaultObjective { .. }
                        | EgwObjectiveDirective::DefendObjective { .. }
                        | EgwObjectiveDirective::CaptureFlag { .. }
                        | EgwObjectiveDirective::CollectCarryable { .. }
                        | EgwObjectiveDirective::DeliverCarryable { .. }
                )
            {
                prev_driver_assigns.insert(slot, prev);
            } else {
                brain.objective_assignment = None;
            }
        }

        for team in [BotTeam::Axis, BotTeam::Allies] {
            let Some(enemy_team) = team.opposite() else {
                continue;
            };
            let enemy_positions: Vec<Vec3> = ctx
                .players
                .iter()
                .filter(|p| p.alive && p.team == enemy_team)
                .map(|p| p.origin)
                .collect();
            let assignments = self.egw_objective_director.plan_team_with_world(
                obj_map,
                team,
                &profiles,
                ctx.map_objectives,
                ctx.armed_dynamite,
                &enemy_positions,
                ctx.capture_flags,
                ctx.carryable_tasks,
            );
            let active_labels: HashSet<String> = assignments
                .iter()
                .map(|a| a.directive.target_label().to_owned())
                .collect();
            for assignment in assignments {
                if let Ok(slot) = usize::try_from(assignment.client_num) {
                    let chosen = if let Some(prev) = prev_driver_assigns.remove(&slot)
                        && let Some(&p_idx) = player_by_slot.get(&slot)
                        && assignment.priority <= prev.priority + 35.0
                        && prev
                            .directive
                            .target_pos()
                            .distance(ctx.players[p_idx].origin)
                            > TRUCK_DISMOUNT_DIST
                        && active_labels.contains(prev.directive.target_label())
                    {
                        prev
                    } else {
                        assignment
                    };
                    let brain = self.brains.entry(slot).or_default();
                    brain.objective_assignment = Some(chosen);
                }
            }
        }
    }

    pub(super) fn sync_bot_fireteams(
        &mut self,
        ctx: &BotWorldContext<'_>,
        fireteams: &mut ExpandedFireteamManager,
    ) -> bool {
        let connected_humans: HashSet<i32> = ctx
            .players
            .iter()
            .filter(|p| !p.is_bot)
            .map(|p| p.slot_idx as i32)
            .collect();
        let mut changed = false;
        for (&slot, brain) in &mut self.brains {
            if brain.fireteam.fireteam_id.is_some() {
                let status = brain
                    .fireteam
                    .sync_membership(fireteams, slot as i32, |cid| {
                        connected_humans.contains(&cid)
                    });
                if !matches!(
                    status,
                    FireteamSyncStatus::NotInFireteam | FireteamSyncStatus::Active { .. }
                ) {
                    changed = true;
                }
            }
        }
        changed
    }

    pub(super) fn process_human_requests(
        &mut self,
        ctx: &BotWorldContext<'_>,
        player_by_slot: &HashMap<usize, usize>,
        extra_commands: &mut HashMap<usize, Vec<String>>,
    ) {
        let requests = std::mem::take(&mut self.pending_human_requests);
        if requests.is_empty() {
            return;
        }
        let active_bots = self.manager.bot_count();
        let now_u64 = ctx.level_time_ms.max(0) as u64;

        for (team, req) in requests {
            let mut best_slot: Option<(f32, usize, HumanRequestAction)> = None;
            for agent in self.manager.agents() {
                if agent.team != team {
                    continue;
                }
                let Some(&p_idx) = player_by_slot.get(&agent.client_num) else {
                    continue;
                };
                let obs = &ctx.players[p_idx];
                if !obs.alive {
                    continue;
                }
                let allow_switch = !agent.manually_added;
                if let Some(action) =
                    evaluate_human_request_response(agent.class, obs.origin, &req, allow_switch)
                {
                    let dist = match action {
                        HumanRequestAction::AssistTeammate { target_pos, .. } => {
                            obs.origin.distance(target_pos)
                        }
                        HumanRequestAction::QueueClassSwitch { .. } => 0.0,
                    };
                    if best_slot.is_none_or(|(best_d, _, _)| dist < best_d) {
                        best_slot = Some((dist, agent.client_num, action));
                    }
                }
            }

            if let Some((_, slot, action)) = best_slot {
                match action {
                    HumanRequestAction::AssistTeammate {
                        target_pos,
                        ack_macro,
                        ..
                    } => {
                        let brain = self.brains.entry(slot).or_default();
                        brain.pending_human_assist = Some((
                            target_pos,
                            ctx.level_time_ms.saturating_add(HUMAN_ASSIST_DURATION_MS),
                        ));
                        self.try_queue_voice_macro(
                            slot,
                            team,
                            active_bots,
                            ack_macro,
                            ctx.level_time_ms,
                            now_u64,
                            false,
                            extra_commands,
                        );
                    }
                    HumanRequestAction::QueueClassSwitch {
                        target_class,
                        ack_macro,
                    } => {
                        if let Some(agent) = self.manager.agent_mut(slot) {
                            agent.class = target_class;
                            extra_commands
                                .entry(slot)
                                .or_default()
                                .push(format!("class {}", target_class.et_class_cmd_arg()));
                        }
                        self.try_queue_voice_macro(
                            slot,
                            team,
                            active_bots,
                            ack_macro,
                            ctx.level_time_ms,
                            now_u64,
                            false,
                            extra_commands,
                        );
                    }
                }
            }
        }
    }

    pub(super) fn run_perception_pass(
        &mut self,
        ctx: &BotWorldContext<'_>,
        perception_bots: &[usize],
        player_by_slot: &HashMap<usize, usize>,
        extra_commands: &mut HashMap<usize, Vec<String>>,
    ) {
        if perception_bots.is_empty() {
            return;
        }
        let difficulty = self.manager.config.difficulty;
        let total_players = ctx.players.len();
        let active_bots = self.manager.bot_count();
        let now_u64 = ctx.level_time_ms.max(0) as u64;

        // Collect broadphase candidate counts first so `allocate_los_budgets` distributes traces
        // fairly across scheduled bots.
        let mut candidate_lists: Vec<(usize, Vec<VisibleCandidate>)> =
            Vec::with_capacity(perception_bots.len());
        let mut los_requests: Vec<(usize, usize)> = Vec::with_capacity(perception_bots.len());

        for &slot in perception_bots {
            let Some(&p_idx) = player_by_slot.get(&slot) else {
                continue;
            };
            let obs = &ctx.players[p_idx];
            if !obs.alive {
                self.release_vehicle_seat_reservation(slot);
                continue;
            }
            let view_range = if obs.zoomed { 5_200.0 } else { 2_400.0 };
            self.spatial_grid.query_radius_any(
                obs.origin,
                view_range,
                spatial_flags::PLAYER_ALIVE | spatial_flags::VEHICLE,
                &mut self.spatial_scratch,
            );

            let mut cands = Vec::with_capacity(self.spatial_scratch.len());
            for entry in &self.spatial_scratch {
                if entry.team == obs.team || entry.team == BotTeam::Spectator {
                    continue;
                }
                if (entry.flags & spatial_flags::PLAYER_ALIVE) != 0 {
                    if entry.id == slot {
                        continue;
                    }
                    let Some(&other_idx) = player_by_slot.get(&entry.id) else {
                        continue;
                    };
                    let other = &ctx.players[other_idx];
                    if !other.alive {
                        continue;
                    }
                    // Enclosed vehicle crew (e.g. Tank driver seat 0) cannot be shot with small
                    // arms; the vehicle hull itself is emitted as the `is_vehicle: true` candidate
                    // below so bots use explosives/grenades or avoid armored hulls instead of
                    // spraying bullets.
                    if let Some(seat) = other.seat
                        && ctx
                            .vehicles
                            .iter()
                            .find(|v| {
                                v.entity_num == seat.vehicle_entity_num && !v.move_state.destroyed
                            })
                            .and_then(|v| v.spec.seats.get(usize::from(seat.seat_index)))
                            .is_some_and(|s| !s.exposed)
                    {
                        continue;
                    }
                    cands.push(VisibleCandidate {
                        entity_id: other.slot_idx as i32,
                        team: other.team,
                        origin: other.origin,
                        velocity: other.velocity,
                        posture: other.posture,
                        is_vehicle: false,
                        disguised_as_friendly: other.disguised_covert,
                        suspicious_action: other.ps.weaponstate == WeaponState::Firing as i32,
                        carrying_objective: false,
                        near_primary_objective: false,
                        invulnerable: other.invulnerable,
                        fired_since_spawn: !other.invulnerable,
                        health: other.health,
                    });
                } else if (entry.flags & spatial_flags::VEHICLE) != 0
                    && let Some(v) = ctx.vehicles.get(entry.id)
                    && !v.move_state.destroyed
                    && v.health > 0
                {
                    cands.push(VisibleCandidate {
                        entity_id: v.entity_num,
                        team: entry.team,
                        origin: v.move_state.origin,
                        velocity: v.move_state.velocity,
                        posture: BotPosture::Standing,
                        is_vehicle: true,
                        disguised_as_friendly: false,
                        suspicious_action: true,
                        carrying_objective: false,
                        near_primary_objective: false,
                        invulnerable: false,
                        fired_since_spawn: true,
                        health: v.health,
                    });
                }
            }

            los_requests.push((slot, cands.len()));
            candidate_lists.push((slot, cands));
        }

        let granted = self.scheduler.allocate_los_budgets(&los_requests);
        let budget_by_slot: HashMap<usize, usize> = granted.into_iter().collect();

        for (slot, cands) in candidate_lists {
            let Some(&p_idx) = player_by_slot.get(&slot) else {
                continue;
            };
            let obs = &ctx.players[p_idx];
            let los_budget = budget_by_slot.get(&slot).copied().unwrap_or(0);
            let los = BudgetedLos::new(ctx.world, slot as i32, los_budget);
            let perc_obs = PerceptionObserver {
                server_time_ms: ctx.level_time_ms,
                team: obs.team,
                origin: obs.origin,
                view_angles: obs.view_angles,
                posture: obs.posture,
                zoomed: obs.zoomed,
                difficulty,
                total_players,
            };
            // Deterministic pseudo-random roll in [0.0, 1.0) without global RNG state.
            let hash = (ctx.tick.wrapping_mul(6364136223846793005))
                ^ ((slot as u64).wrapping_mul(1442695040888963407));
            let disguise_roll = ((hash >> 40) as f32) / ((1u32 << 24) as f32);

            let prev_blown_count = self
                .brains
                .get(&slot)
                .map_or(0, |b| b.perception.targets().len());
            let brain = self.brains.entry(slot).or_default();
            let best = brain.perception.update(
                &perc_obs,
                &cands,
                ctx.smoke_clouds,
                &self.sensory_events,
                &los,
                disguise_roll,
            );
            if let Some(target) = best
                && brain.perception.is_disguise_blown(target.entity_id)
                && brain.perception.targets().len() > prev_blown_count
            {
                self.try_queue_voice_macro(
                    slot,
                    obs.team,
                    active_bots,
                    VoiceMacro::EnemyDisguised,
                    ctx.level_time_ms,
                    now_u64,
                    true,
                    extra_commands,
                );
            }
        }
    }

    pub(super) fn run_tactical_and_path_pass(
        &mut self,
        ctx: &BotWorldContext<'_>,
        tactical_bots: &[usize],
        player_by_slot: &HashMap<usize, usize>,
        territory_engine: Option<&TerritoryEngine>,
        extra_commands: &mut HashMap<usize, Vec<String>>,
    ) {
        let now_u64 = ctx.level_time_ms.max(0) as u64;
        let dyn_gen = self.manager.dynamic_nav.generation();
        type RoutedPathRequest = (usize, Vec3, Vec<Vec3>, Vec3, PathFilter, Option<u64>);
        let mut routed_requests: Vec<RoutedPathRequest> = Vec::new();

        for &slot in tactical_bots {
            let Some(&p_idx) = player_by_slot.get(&slot) else {
                continue;
            };
            let obs = &ctx.players[p_idx];
            let Some(agent) = self.manager.agent(slot) else {
                continue;
            };
            let agent_team = agent.team;
            let agent_class = agent.class;
            let disguised = agent.disguised_covert;
            let current_path_stale = agent
                .locomotion
                .path()
                .is_none_or(|p| p.nav_generation != dyn_gen);
            let prev_goal = agent.goal;

            if let Some(brain) = self.brains.get_mut(&slot) {
                if let Some(ref assign) = brain.territory_assignment
                    && let Some(ref spawn_sel) = assign.recommended_spawn
                    && brain.last_spawn_cmd.as_deref() != Some(spawn_sel.command.as_str())
                {
                    brain.last_spawn_cmd = Some(spawn_sel.command.clone());
                    extra_commands
                        .entry(slot)
                        .or_default()
                        .push(spawn_sel.command.clone());
                } else if territory_engine.is_none()
                    && let Some(goals) = self.classic_goals.as_ref()
                    && let Some(cmd) = self
                        .map_ai
                        .stages
                        .resolve_spawn_command(agent_team, goals.roles.role_of(slot), goals)
                        .or_else(|| {
                            goals
                                .select_optimal_spawn(agent_team)
                                .map(|spawn| format!("setspawnpt {}", spawn.entity_index))
                        })
                {
                    if brain.last_spawn_cmd.as_deref() != Some(cmd.as_str()) {
                        brain.last_spawn_cmd = Some(cmd.clone());
                        extra_commands.entry(slot).or_default().push(cmd);
                    }
                }
            }

            if !obs.alive {
                self.release_vehicle_seat_reservation(slot);
                continue;
            }

            let mut desired_goal: Option<(Vec3, Option<u64>)> = None;
            let mut classic_route_waypoints: Vec<Vec3> = Vec::new();
            if territory_engine.is_none()
                && let Some(assign) = self
                    .brains
                    .get(&slot)
                    .and_then(|b| b.objective_assignment.as_ref())
            {
                let pos = assign.directive.target_pos();
                let gid =
                    blackboard_goal_id_str_usize("egw_obj", assign.directive.target_label(), slot);
                desired_goal = Some((pos, Some(gid)));
            } else if territory_engine.is_none()
                && let Some(goals) = self.classic_goals.as_ref()
            {
                let squad_anchor = find_squad_anchor(slot, agent_team, ctx.players);
                let bot_role = goals.roles.role_of(slot);
                let active_landmines = match agent_team {
                    BotTeam::Axis => ctx.team_landmines.0,
                    BotTeam::Allies => ctx.team_landmines.1,
                    BotTeam::Spectator => 0,
                } as u32;
                let classic_ctx = ClassicBotContext {
                    client_num: slot,
                    team: agent_team,
                    class: agent_class,
                    origin: obs.origin,
                    health: obs.health,
                    max_health: obs.max_health,
                    ammo_fraction: obs.ammo_fraction,
                    carrying_goal_id: goals.goals.iter().find_map(|g| {
                        use crate::bots::classic_modes::{CarryableState, ClassicGoalKind};
                        matches!(g.kind, ClassicGoalKind::CarryableFlag {
                            state: CarryableState::Carried { carrier_slot, .. }, ..
                        } if carrier_slot == slot)
                        .then_some(g.id)
                    }),
                    has_dynamite: obs.has_weapon(WP_DYNAMITE),
                    has_satchel: obs.has_weapon(WP_SATCHEL),
                    squad_anchor,
                    now_ms: now_u64,
                    role_mask: bot_role,
                    owned_weapons_mask: weapons_mask_from_ps(obs.ps.weapons),
                    active_landmines,
                };
                // The native host can track multiple simultaneous carriers of
                // the same flag colour. Use each carrier's actual dropoff.
                let delivery = ctx
                    .carryable_tasks
                    .iter()
                    .find(|t| t.carrier_client_num == Some(slot as i32))
                    .map(|task| ClassicActionDecision {
                        action: ClassicActionKind::DeliverCarryable,
                        goal_id: blackboard_goal_id_str_usize("delivery", &task.dropoff_id, slot),
                        target_pos: task.dropoff_pos,
                        score: 2.0,
                        reservation_phase: GoalReservationPhase::InProgress,
                    });
                if let Some(decision) = delivery.or_else(|| {
                    goals.select_goal_continuing(
                        &classic_ctx,
                        &self.blackboard,
                        self.classic_mode,
                        self.brains.get(&slot).and_then(|b| b.reserved_goal_id),
                    )
                }) {
                    if !goals.routes.is_empty()
                        && let Some(selected_goal) = goals.goal(decision.goal_id)
                    {
                        let route_seed = (slot as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
                            ^ decision.goal_id
                            ^ (now_u64 / 30_000);
                        classic_route_waypoints = goals.routes.select_waypoints(
                            &selected_goal.name,
                            agent_team,
                            bot_role,
                            route_seed,
                        );
                        // No backtracking to an earlier checkpoint when a
                        // replan starts on the far side of a route node.
                        let remaining = obs.origin.distance_squared(decision.target_pos);
                        classic_route_waypoints.retain(|via| {
                            via.distance_squared(decision.target_pos) < remaining
                                && via.distance_squared(obs.origin) > 64.0 * 64.0
                        });
                    }
                    let prev_reserved = self.brains.get(&slot).and_then(|b| b.reserved_goal_id);
                    if prev_reserved != Some(decision.goal_id) {
                        if let Some(old_id) = prev_reserved {
                            self.blackboard.release(agent_team, slot, old_id);
                        }
                        if self.blackboard.reserve(
                            agent_team,
                            slot,
                            decision.goal_id,
                            decision.reservation_phase,
                            now_u64,
                        ) {
                            let brain = self.brains.entry(slot).or_default();
                            brain.reserved_goal_id = Some(decision.goal_id);
                            brain.classic_decision = Some(decision);
                        }
                    } else if let Some(brain) = self.brains.get_mut(&slot) {
                        brain.classic_decision = Some(decision);
                    }
                    desired_goal = Some((decision.target_pos, Some(decision.goal_id)));
                } else if let Some(brain) = self.brains.get_mut(&slot)
                    && brain.classic_decision.take().is_some()
                {
                    if let Some(id) = brain.reserved_goal_id.take() {
                        self.blackboard.release(agent_team, slot, id);
                    }
                    if let Some(agent) = self.manager.agent_mut(slot) {
                        agent.goal = None;
                        agent.locomotion.clear_path();
                    }
                    self.scheduler.remove_bot(slot);
                }
            } else if let Some(assign) = self
                .brains
                .get(&slot)
                .and_then(|b| b.territory_assignment.as_ref())
            {
                let pos = directive_target_pos(&assign.directive);
                let gid = blackboard_goal_id_u2("terr", assign.region_index, slot);
                desired_goal = Some((pos, Some(gid)));
            }

            // Only ride when the trip is worth it: a bot whose goal is next to it would drive to
            // the path end at once, sit immobilized, bail out and re-board in a loop (HQ stalls).
            let travel_goal = desired_goal.map(|(g, _)| g);
            let goal_far =
                travel_goal.is_some_and(|g| g.distance(obs.origin) >= BOARD_MIN_GOAL_DIST);
            let mut claimed_seat_goal: Option<u64> = None;
            // MG42 gunners (R4) do not get pulled away to vehicles.
            if obs.seat.is_none() && !ctx.vehicles.is_empty() && self.mg42.job_gun(slot).is_none() {
                if let Some(rep) = find_vehicle_repair_directive(
                    obs.origin,
                    agent_team,
                    agent_class,
                    None,
                    ctx.vehicles,
                    1_200.0,
                ) {
                    let gid = blackboard_goal_id_i1("veh_rep", rep.vehicle_entity);
                    if self.blackboard.can_reserve(
                        agent_team,
                        slot,
                        gid,
                        GoalReservationPhase::InProgress,
                        now_u64,
                    ) {
                        desired_goal = Some((rep.stand_pos, Some(gid)));
                    }
                } else if let Some(board) = select_vehicle_to_board(
                    obs.origin,
                    agent_team,
                    agent_class,
                    ctx.vehicles,
                    HUMAN_VEHICLE_BOARD_DIST,
                )
                .filter(|b| {
                    (goal_far || b.role == SeatRole::Gunner)
                        && self.is_convenient_vehicle_board(
                            obs.origin,
                            travel_goal,
                            b,
                            ctx.vehicles,
                        )
                }) && !self.brains.get(&slot).is_some_and(|b| {
                    b.bailed_vehicle.is_some_and(|(ent, until)| {
                        ent == board.vehicle_entity && ctx.level_time_ms < until
                    })
                }) {
                    let gid =
                        blackboard_goal_id_i_u("veh_seat", board.vehicle_entity, board.seat_index);
                    self.blackboard
                        .set_goal_caps(agent_team, gid, GoalSlotCaps::new(1, 1));
                    let prev_seat_gid = self
                        .brains
                        .get(&slot)
                        .and_then(|b| b.reserved_vehicle_seat_goal);
                    if prev_seat_gid != Some((agent_team, gid)) {
                        self.release_vehicle_seat_reservation(slot);
                    }
                    if self.blackboard.reserve(
                        agent_team,
                        slot,
                        gid,
                        GoalReservationPhase::InProgress,
                        now_u64,
                    ) {
                        claimed_seat_goal = Some(gid);
                        self.brains
                            .entry(slot)
                            .or_default()
                            .reserved_vehicle_seat_goal = Some((agent_team, gid));
                        // Path to the vehicle itself: `approach_pos` is the hull point closest
                        // to the bot, so it slides as the bot walks and re-planned the path (and
                        // discarded any wall detour) every tactical tick. Reaching the hull puts
                        // the bot in enter reach.
                        let target = ctx
                            .vehicles
                            .iter()
                            .find(|v| v.entity_num == board.vehicle_entity)
                            .map_or(board.approach_pos, |v| v.move_state.origin);
                        desired_goal = Some((target, Some(gid)));
                    }
                }
            }
            if claimed_seat_goal.is_none() {
                self.release_vehicle_seat_reservation(slot);
            }

            // The foot step is steering toward its own short-term destination (revive, build,
            // pickup, ...) and routes it itself; don't yank the path back to the tactical goal.
            // Seated vehicle drivers never run the foot step, so a pre-boarding foot goal must
            // never block vehicle routing.
            let foot_goal_active = obs.seat.is_none()
                && self.brains.get(&slot).is_some_and(|b| {
                    ctx.level_time_ms.saturating_sub(b.foot_goal_ms) < FOOT_GOAL_HOLD_MS
                });
            if !foot_goal_active && let Some((goal_pos, goal_id)) = desired_goal {
                let goal_moved =
                    prev_goal.is_none_or(|g| g.distance_squared(goal_pos) > 32.0 * 32.0);
                // A consumed partial path (A* expansion cap on a long trip) needs the rest of the
                // route planned from here, or the bot stands at its end indefinitely.
                if current_path_stale
                    || goal_moved
                    || self
                        .manager
                        .agent_mut(slot)
                        .is_some_and(|a| a.locomotion.take_partial_continuation(ctx.level_time_ms))
                {
                    if let Some(agent) = self.manager.agent_mut(slot) {
                        agent.goal = Some(goal_pos);
                    }
                    let driven_vehicle = obs.seat.filter(|s| s.seat_index == 0).and_then(|seat| {
                        ctx.vehicles
                            .iter()
                            .find(|v| v.entity_num == seat.vehicle_entity_num)
                    });
                    let start_pos = driven_vehicle.map_or(obs.origin, |veh| veh.move_state.origin);
                    if driven_vehicle.is_none()
                        && self.map_ai.way.is_some()
                        && (classic_route_waypoints.is_empty() || ctx.navmesh.is_none())
                        && let Some(limit) = self.scheduler.waypoint_budget()
                    {
                        let path = self
                            .map_ai
                            .path(start_pos, goal_pos, agent_team, disguised, dyn_gen, limit);
                        self.scheduler
                            .record_waypoint_query(path.as_ref().map_or(limit, |p| p.expansions));
                        if let Some(path) = path {
                            self.scheduler.remove_bot(slot);
                            if let Some(agent) = self.manager.agent_mut(slot) {
                                agent.locomotion.set_path_keeping_stuck(path);
                            }
                            continue;
                        }
                    }
                    if ctx.navmesh.is_some() {
                        let filter = if let Some(veh) = driven_vehicle {
                            vehicle_path_filter_for_spec(agent_team, &veh.spec)
                        } else {
                            PathFilter::infantry(agent_team, disguised)
                        };
                        if driven_vehicle.is_none()
                            && !classic_route_waypoints.is_empty()
                            && routed_requests.len() < 4
                        {
                            routed_requests.push((
                                slot,
                                start_pos,
                                classic_route_waypoints,
                                goal_pos,
                                filter,
                                goal_id,
                            ));
                        } else {
                            self.scheduler.enqueue_path_query(PathQueryRequest {
                                client_num: slot,
                                start: start_pos,
                                goal: goal_pos,
                                filter,
                                goal_id,
                            });
                        }
                    } else if let Some(agent) = self.manager.agent_mut(slot) {
                        agent
                            .locomotion
                            .set_path(direct_fallback_path(start_pos, goal_pos, dyn_gen));
                    }
                }
            }
        }

        if let Some(nav) = ctx.navmesh {
            let offmesh_idx = ensure_cached_offmesh_index(&mut self.offmesh_index, nav);
            for (client_num, start, wps, goal, filter, goal_id) in routed_requests {
                let path = find_routed_path_with_index(
                    nav,
                    Some(offmesh_idx),
                    start,
                    &wps,
                    goal,
                    &filter,
                    &self.manager.dynamic_nav,
                    true,
                );
                if let Some(path) = path {
                    if let Some(agent) = self.manager.agent_mut(client_num) {
                        if agent.locomotion.is_stalled() {
                            agent.locomotion.set_path_keeping_stuck(path);
                        } else {
                            agent.locomotion.set_path(path);
                        }
                    }
                } else if let Some(gid) = goal_id {
                    self.blackboard.set_delay(client_num, gid, 5_000, now_u64);
                }
            }
            let results = self.scheduler.process_path_queue_with_index(
                nav,
                Some(offmesh_idx),
                &self.manager.dynamic_nav,
                Some(&mut self.sector_cache),
            );
            for res in results {
                if let Some(path) = res.path {
                    if let Some(agent) = self.manager.agent_mut(res.client_num) {
                        if agent.locomotion.is_stalled() {
                            agent.locomotion.set_path_keeping_stuck(path);
                        } else {
                            agent.locomotion.set_path(path);
                        }
                    }
                } else if let Some(gid) = res.goal_id {
                    self.blackboard
                        .set_delay(res.client_num, gid, 5_000, now_u64);
                }
            }
        }
    }

    pub(super) fn collect_local_obstacles(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        player_by_slot: &HashMap<usize, usize>,
        players: &[BotPlayerObservation],
    ) -> Vec<LocalObstacle> {
        self.spatial_grid.query_radius(
            obs.origin,
            128.0,
            spatial_flags::PLAYER_ALIVE,
            &mut self.spatial_scratch,
        );
        let mut out = Vec::new();
        for entry in &self.spatial_scratch {
            if entry.id == slot {
                continue;
            }
            let Some(&other_idx) = player_by_slot.get(&entry.id) else {
                continue;
            };
            let other = &players[other_idx];
            if other.posture == BotPosture::Prone {
                out.push(LocalObstacle::PronePlayer {
                    pos: other.origin,
                    radius: 24.0,
                });
            } else if other.team == obs.team {
                out.push(LocalObstacle::BlockingTeammate {
                    pos: other.origin,
                    radius: 18.0,
                });
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_emit_voice_macro(
        &mut self,
        slot: usize,
        team: BotTeam,
        active_bots: usize,
        macro_kind: VoiceMacro,
        now_ms: i32,
        now_u64: u64,
        urgent: bool,
    ) -> Option<&'static str> {
        let team_bots = match team {
            BotTeam::Axis => self.manager.team_counts().0,
            BotTeam::Allies => self.manager.team_counts().1,
            BotTeam::Spectator => 0,
        };
        if !self.voice_throttle.try_emit(team, slot, team_bots, now_u64) {
            return None;
        }
        self.voice_limiter
            .try_emit(slot, team, active_bots, macro_kind, now_ms, urgent)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_queue_voice_macro(
        &mut self,
        slot: usize,
        team: BotTeam,
        active_bots: usize,
        macro_kind: VoiceMacro,
        now_ms: i32,
        now_u64: u64,
        urgent: bool,
        out: &mut HashMap<usize, Vec<String>>,
    ) {
        if let Some(cmd) =
            self.try_emit_voice_macro(slot, team, active_bots, macro_kind, now_ms, now_u64, urgent)
        {
            out.entry(slot).or_default().push(cmd.to_owned());
        }
    }
}
