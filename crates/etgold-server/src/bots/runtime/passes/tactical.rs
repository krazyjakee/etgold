//! Tactical goal selection, blackboard reservation, vehicle repair/boarding evaluation, and
//! budgeted navmesh/waypoint path queue scheduling for [`BotRuntime`].

use std::collections::HashMap;

use etgold_physics::SeatRole;
use etgold_physics::weapon::{WP_DYNAMITE, WP_SATCHEL};
use glam::Vec3;

use crate::bots::classic_modes::{
    CarryableState, ClassicActionDecision, ClassicActionKind, ClassicBotContext, ClassicGoalKind,
    weapons_mask_from_ps,
};
use crate::bots::path::{BotTeam, PathFilter, find_routed_path_with_index};
use crate::bots::runtime::observation::BotWorldContext;
use crate::bots::runtime::vfs_load::{
    direct_fallback_path, directive_target_pos, ensure_cached_offmesh_index, find_squad_anchor,
};
use crate::bots::runtime::{
    BOARD_MIN_GOAL_DIST, BotRuntime, FOOT_GOAL_HOLD_MS, HUMAN_VEHICLE_BOARD_DIST,
};
use crate::bots::scheduler::{
    GoalReservationPhase, GoalSlotCaps, PathQueryRequest, blackboard_goal_id_i_u,
    blackboard_goal_id_i1, blackboard_goal_id_str_usize, blackboard_goal_id_u2,
};
use crate::bots::vehicles::{
    find_vehicle_repair_directive, select_vehicle_to_board, vehicle_path_filter_for_spec,
};
use crate::territory::TerritoryEngine;

impl BotRuntime {
    pub(in crate::bots::runtime) fn run_tactical_and_path_pass(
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
                    && brain.last_spawn_cmd.as_deref() != Some(cmd.as_str())
                {
                    brain.last_spawn_cmd = Some(cmd.clone());
                    extra_commands.entry(slot).or_default().push(cmd);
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
}
