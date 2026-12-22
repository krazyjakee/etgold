mod actions;
mod classic_traversal;
mod progress;
mod tank_mount;
mod world_probes;

use etgold_bsp::NAV_AREA_LADDER;
use etgold_physics::SeatRole;
use etgold_physics::bg_classes::{WP_AMMO, WP_MEDIC_ADRENALINE};
use etgold_physics::weapon::WP_SATCHEL_DET;
use glam::Vec3;

use self::actions::{FootClassOverrides, resolve_default_weapon};
use super::detour::{direct_walk_clear, find_foot_escape};
use super::formation::SquadMove;
use crate::bots::BotTickInput;
use crate::bots::classes::{ClassAction, DynamitePhase};
use crate::bots::classic_modes::ClassicActionKind;
use crate::bots::lifecycle::{BotClass, BotMatchPhase, BotVitalInput, BotVitalState};
use crate::bots::locomotion::{BotLocomotionObservation, BotMoveSkill, StuckRecoveryAction};
use crate::bots::objectives::ObjectiveDirectiveKind;
use crate::bots::path::PathFilter;
use crate::bots::perception::{BotPosture, evaluate_task_hazards};
use crate::bots::runtime::observation::{BotPlayerObservation, BotStepAction, BotWorldContext};
use crate::bots::runtime::vfs_load::{direct_fallback_path, directive_target_pos};
use crate::bots::runtime::{
    AssistTarget, BOARD_MIN_GOAL_DIST, BotRuntime, FOOT_DIRECT_PATH_DIST, HUMAN_VEHICLE_BOARD_DIST,
    SlotIndexMap,
};
use crate::bots::scheduler::{
    GoalReservationPhase, PathQueryRequest, blackboard_goal_id_i_u, spatial_flags,
};
use crate::bots::squad::{CABINET_DETOUR_RADIUS, SustainNeed, select_sustain_pickup};
use crate::bots::vehicles::{
    WAITING_RIDE_SEARCH_DIST, find_vehicle_repair_directive_indexed,
    select_vehicle_to_board_indexed, select_waiting_ride_indexed,
};
use crate::territory::{ExpandedFireteamManager, TerritoryEngine};

impl BotRuntime {
    pub(super) fn step_foot_bot(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        ctx: &BotWorldContext<'_>,
        player_by_slot: &SlotIndexMap,
        _territory_engine: Option<&TerritoryEngine>,
        fireteams: Option<&ExpandedFireteamManager>,
    ) -> Option<BotStepAction> {
        let difficulty = self.manager.config.difficulty;
        let dyn_gen = self.manager.dynamic_nav.generation();
        let active_bot_count = self.manager.bot_count();
        let now_u64 = ctx.level_time_ms.max(0) as u64;

        let agent_team = self.manager.agent(slot)?.team;
        let agent_class = obs.class;
        if !obs.alive {
            self.release_vehicle_seat_reservation(slot);
        } else if let Some(tank_action) = self.try_step_mounted_classic_tank(slot, obs, ctx) {
            return Some(tank_action);
        }
        let mut extra_cmds: Vec<String> = Vec::new();

        let best_target = self
            .brains
            .get(&slot)
            .and_then(|b| b.perception.best_target());
        let runner = self
            .brains
            .get(&slot)
            .and_then(|b| b.objective_assignment.as_ref())
            .is_some_and(|a| a.directive.is_runner(ctx.carryable_tasks));
        // Reach the bank or finish the carry before taking on another job.
        let class_action = if runner && obs.deployed_heavy {
            ClassAction::UndeployAndStand
        } else if obs.alive && obs.water_level < 2 && !runner {
            self.evaluate_class_brain(
                slot,
                obs,
                agent_team,
                agent_class,
                best_target.as_ref(),
                ctx,
            )
        } else {
            ClassAction::None
        };

        // The engineer checks travel time and fuse every tick. A strategic assignment
        // alone can outlive that window and must never suppress escape.
        let defuse_target = if agent_class == BotClass::Engineer
            && let ClassAction::MoveAndUse { target_pos, .. } = class_action
            && let Some(brain) = self.brains.get(&slot)
            && brain.engineer.dynamite_phase() == DynamitePhase::Defusing
        {
            Some(target_pos)
        } else {
            None
        };
        let hazard_avoid = if !ctx.hazards.is_empty() && self.max_hazard_radius > 0.0 {
            self.spatial_grid.query_radius(
                obs.origin,
                self.max_hazard_radius * 1.25 + 16.0,
                spatial_flags::HAZARD,
                &mut self.spatial_scratch,
            );
            if self.spatial_scratch.is_empty() {
                None
            } else {
                self.foot_hazards_scratch.clear();
                for entry in &self.spatial_scratch {
                    if let Some(&h) = ctx.hazards.get(entry.id) {
                        self.foot_hazards_scratch.push(h);
                    }
                }
                evaluate_task_hazards(
                    obs.origin,
                    &self.foot_hazards_scratch,
                    BotMoveSkill::Agile,
                    defuse_target,
                )
            }
        } else {
            None
        };

        let pickup_sel = if obs.alive && !ctx.pickups.is_empty() {
            let max_hp = obs.max_health.max(1);
            let wants_health = obs.health < max_hp && (obs.health as f32 / max_hp as f32) < 0.85;
            let ammo_low = obs.ammo_fraction < 0.25;
            if wants_health || ammo_low {
                self.spatial_grid.query_radius(
                    obs.origin,
                    CABINET_DETOUR_RADIUS + 16.0,
                    spatial_flags::PICKUP,
                    &mut self.spatial_scratch,
                );
                if self.spatial_scratch.is_empty() {
                    None
                } else {
                    self.foot_pickups_scratch.clear();
                    for entry in &self.spatial_scratch {
                        if let Some(&pk) = ctx.pickups.get(entry.id) {
                            self.foot_pickups_scratch.push(pk);
                        }
                    }
                    let need = SustainNeed {
                        origin: obs.origin,
                        health: obs.health,
                        max_health: obs.max_health,
                        ammo_low,
                        wants_better_weapon: false,
                        in_combat: best_target.is_some_and(|t| t.currently_visible),
                    };
                    select_sustain_pickup(&need, &self.foot_pickups_scratch)
                }
            } else {
                None
            }
        } else {
            None
        };

        // Same gate as the tactical pass: only ride when the travel goal is far away.
        let travel_goal = self.brains.get(&slot).and_then(|b| {
            b.territory_assignment
                .as_ref()
                .map(|a| directive_target_pos(&a.directive))
                .or_else(|| {
                    b.objective_assignment
                        .as_ref()
                        .map(|a| a.directive.target_pos())
                })
                .or_else(|| b.classic_decision.map(|d| d.target_pos))
        });
        let goal_far = travel_goal.is_some_and(|g| g.distance(obs.origin) >= BOARD_MIN_GOAL_DIST);
        let bailed_vehicle = self.brains.get(&slot).and_then(|b| {
            b.bailed_vehicle
                .filter(|&(_, until)| ctx.level_time_ms < until)
                .map(|(ent, _)| ent)
        });
        let check_nearby_vehicles = obs.alive
            && !ctx.vehicles.is_empty()
            && self.mg42.job_gun(slot).is_none()
            && (!runner || goal_far);
        let repair_search_r = 1_200.0 + self.max_vehicle_hull_radius + 16.0;
        self.foot_vehicle_indices_scratch.clear();
        let mut engineer_repair_queried = false;
        if check_nearby_vehicles {
            let mut veh_search_r = HUMAN_VEHICLE_BOARD_DIST.max(WAITING_RIDE_SEARCH_DIST)
                + self.max_vehicle_hull_radius
                + 16.0;
            if agent_class == BotClass::Engineer && repair_search_r > veh_search_r {
                veh_search_r = repair_search_r;
                engineer_repair_queried = true;
            }
            self.spatial_grid.query_radius(
                obs.origin,
                veh_search_r,
                spatial_flags::VEHICLE,
                &mut self.spatial_scratch,
            );
            for entry in &self.spatial_scratch {
                if entry.id < ctx.vehicles.len() {
                    self.foot_vehicle_indices_scratch.push(entry.id);
                }
            }
        }
        let board_decision = if !self.foot_vehicle_indices_scratch.is_empty() {
            select_vehicle_to_board_indexed(
                obs.origin,
                agent_team,
                agent_class,
                ctx.vehicles,
                &self.foot_vehicle_indices_scratch,
                HUMAN_VEHICLE_BOARD_DIST,
            )
            .filter(|b| {
                let gid = blackboard_goal_id_i_u("veh_seat", b.vehicle_entity, b.seat_index);
                bailed_vehicle != Some(b.vehicle_entity)
                    && (goal_far || b.role == SeatRole::Gunner)
                    && self.is_convenient_vehicle_board(obs.origin, travel_goal, b, ctx.vehicles)
                    && self.blackboard.can_reserve(
                        agent_team,
                        slot,
                        gid,
                        GoalReservationPhase::InProgress,
                        now_u64,
                    )
            })
        } else {
            None
        };
        // A crewed vehicle stopped right here with free seats is waiting for riders: take it only
        // when it is conveniently close and heading roughly toward our objective.
        let waiting_ride = if board_decision.is_none()
            && !self.foot_vehicle_indices_scratch.is_empty()
            && let Some(goal) = travel_goal
        {
            select_waiting_ride_indexed(
                obs.origin,
                agent_team,
                goal,
                ctx.vehicles,
                &self.foot_vehicle_indices_scratch,
                bailed_vehicle,
            )
            .filter(|b| self.is_convenient_vehicle_board(obs.origin, travel_goal, b, ctx.vehicles))
        } else {
            None
        };

        let mut territory_goal: Option<Vec3> = None;
        if obs.alive
            && let Some(brain) = self.brains.get_mut(&slot)
            && let Some(ref assign) = brain.territory_assignment
        {
            let pos = directive_target_pos(&assign.directive);
            territory_goal = Some(pos);
            let dist = obs.origin.distance(pos);
            let can_cmd = ctx
                .level_time_ms
                .saturating_sub(brain.last_territory_cmd_ms)
                >= 1_000;
            if can_cmd {
                match assign.directive {
                    ObjectiveDirectiveKind::BuildOrRepairForwardSpawn { .. } if dist <= 220.0 => {
                        extra_cmds.push("construct_spawn".to_owned());
                        brain.last_territory_cmd_ms = ctx.level_time_ms;
                    }
                    ObjectiveDirectiveKind::DeploySquadRally { .. } if dist <= 160.0 => {
                        extra_cmds.push("rally".to_owned());
                        brain.last_territory_cmd_ms = ctx.level_time_ms;
                    }
                    ObjectiveDirectiveKind::DestroyHostileSpawn { .. } if dist <= 200.0 => {
                        extra_cmds.push("sabotage".to_owned());
                        brain.last_territory_cmd_ms = ctx.level_time_ms;
                    }
                    _ => {}
                }
            }
        }

        let objective_goal = if obs.alive {
            self.brains
                .get(&slot)
                .and_then(|b| b.objective_assignment.as_ref())
                .map(|a| a.directive.target_pos())
        } else {
            None
        };

        let classic_decision = self.brains.get(&slot).and_then(|b| b.classic_decision);
        // Keep the assigned worker on the route. Opportunistic supplies and
        // formation slots can otherwise pull it back to the previous floor.
        let scenario = obs
            .scenario_goal
            .filter(|_| obs.alive && self.manager.match_phase() == BotMatchPhase::Active);
        let committed = runner
            || scenario.is_some()
            || classic_decision.is_some_and(|d| {
                matches!(
                    d.action,
                    ClassicActionKind::BuildConstructible
                        | ClassicActionKind::CaptureCheckpoint
                        | ClassicActionKind::PlantExplosive
                        | ClassicActionKind::DeliverCarryable
                        | ClassicActionKind::DefuseHostileDynamite
                )
            });
        let assist = self
            .brains
            .get(&slot)
            .and_then(|b| b.pending_human_assist.map(|(p, _)| p));

        let mut goal_override: Option<Vec3> = None;
        // `true` when `goal_override` is a foot-level destination the tactical pass doesn't plan
        // (hazard escape, class job, human assist, pickup, fireteam follow): the foot step must
        // route it itself. Territory / classic goals and vehicle boarding are tactical-owned.
        let mut foot_owned_goal = false;
        // Hazard escapes are short and urgent: never wait on the A* queue.
        let mut direct_goal = false;
        let mut urgent = false;
        let mut overrides = FootClassOverrides::default();

        if let Some(avoid) = hazard_avoid {
            goal_override = Some(avoid.safe_point);
            foot_owned_goal = true;
            direct_goal = true;
            urgent = avoid.should_sprint;
            overrides.crouch = avoid.should_crouch;
        } else {
            match class_action {
                ClassAction::MoveAndUse {
                    target_pos,
                    weapon_id,
                    crouch,
                    prone,
                    attack,
                    activate,
                    aim_override,
                    disable_rifle_nade,
                } => {
                    goal_override = Some(target_pos);
                    foot_owned_goal = true;
                    overrides.weapon = Some(weapon_id);
                    overrides.crouch = crouch;
                    overrides.prone = prone;
                    overrides.attack = attack;
                    overrides.activate = activate;
                    // Movement axes were computed relative to the path-facing yaw. Looking
                    // straight at a patient while moving would steer through every detour.
                    if agent_class == BotClass::Medic && !attack {
                        overrides.hold_fire_stealth = true;
                    } else {
                        overrides.aim_override = aim_override;
                    }
                    overrides.disable_rifle_nade = disable_rifle_nade;
                    urgent = true;
                }
                ClassAction::RetreatAndGuard {
                    safe_pos,
                    watch_pos,
                    disable_rifle_nade,
                } => {
                    goal_override = Some(safe_pos);
                    foot_owned_goal = true;
                    overrides.aim_override = Some(watch_pos);
                    overrides.disable_rifle_nade = disable_rifle_nade;
                    urgent = true;
                }
                ClassAction::ActivateAdrenaline => {
                    overrides.weapon = Some(WP_MEDIC_ADRENALINE as u8);
                    overrides.attack = true;
                    urgent = true;
                }
                ClassAction::DetonateSatchel => {
                    overrides.weapon = Some(WP_SATCHEL_DET as u8);
                    overrides.attack = true;
                }
                ClassAction::UndeployAndStand => {
                    overrides.activate = true;
                }
                ClassAction::HoldFireStealth => {
                    overrides.hold_fire_stealth = true;
                }
                ClassAction::None => {}
            }
        }

        // Pulse `+activate` on a 200 ms cadence because the host enters/exits vehicles on a rising
        // edge (`activate_down && !prev_activate`): holding the button down permanently misses
        // every tick after the first if LOS or reach wasn't satisfied on tick 0.
        let activate_pulse = ((ctx.level_time_ms / 100) & 1) == 0;
        let mut target_vehicle_ent: Option<i32> = None;

        let mut precise_approach = false;
        let mut squad = None;
        if goal_override.is_none() {
            if let Some(AssistTarget::Support(pos)) = assist {
                goal_override = Some(pos);
                foot_owned_goal = true;
                urgent = true;
            } else if obs.alive
                && matches!(assist, Some(AssistTarget::Escort(_)))
                && let Some(action) = self.squad_move(obs, ctx, player_by_slot, fireteams)
            {
                squad = Some(action);
            } else if let Some(task) = scenario {
                goal_override = Some(task.target);
                foot_owned_goal = true;
                direct_goal = task.direct;
                precise_approach = task.direct;
                urgent = !precise_approach;
                overrides.activate |= task.activate && activate_pulse;
            } else if let Some(board) = board_decision {
                target_vehicle_ent = Some(board.vehicle_entity);
                urgent = true;
                let veh_origin = ctx
                    .vehicles
                    .iter()
                    .find(|v| v.entity_num == board.vehicle_entity)
                    .map_or(board.approach_pos, |v| v.move_state.origin);
                let close = obs.origin.distance(board.approach_pos) <= 320.0
                    && direct_walk_clear(ctx.world, obs.origin, board.approach_pos);
                goal_override = Some(if close {
                    board.approach_pos
                } else {
                    veh_origin
                });
                if close || board.role == SeatRole::Gunner {
                    foot_owned_goal = true;
                    direct_goal = close;
                }
                if board.in_enter_reach && activate_pulse {
                    overrides.activate = true;
                }
            } else if let Some(ride) = waiting_ride {
                target_vehicle_ent = Some(ride.vehicle_entity);
                foot_owned_goal = true;
                urgent = true;
                let clear = direct_walk_clear(ctx.world, obs.origin, ride.approach_pos);
                let veh_origin = ctx
                    .vehicles
                    .iter()
                    .find(|v| v.entity_num == ride.vehicle_entity)
                    .map_or(ride.approach_pos, |v| v.move_state.origin);
                goal_override = Some(if clear { ride.approach_pos } else { veh_origin });
                direct_goal = clear;
                if ride.in_enter_reach && activate_pulse {
                    overrides.activate = true;
                }
            } else if let Some(pk) =
                pickup_sel.filter(|_| !committed || obs.health < obs.max_health / 3)
            {
                goal_override = Some(pk.target_pos);
                foot_owned_goal = true;
            } else if obs.alive
                && !committed
                && let Some(action) = self.squad_move(obs, ctx, player_by_slot, fireteams)
            {
                squad = Some(action);
            } else if let Some(t_goal) = territory_goal {
                goal_override = Some(t_goal);
            } else if let Some(o_goal) = objective_goal {
                goal_override = Some(o_goal);
                // A path can finish at a snapped polygon just outside pickup
                // range. Walk the last few steps to the actual touch point.
                if runner
                    && ctx.navmesh.is_some()
                    && obs.water_level < 2
                    && !obs.on_ladder
                    && obs.origin.distance(o_goal) <= FOOT_DIRECT_PATH_DIST
                    && let Some(agent) = self.manager.agent_mut(slot)
                    && agent.locomotion.next_waypoint().is_none()
                    && agent.locomotion.current_waypoint().is_none_or(|wp| {
                        wp.pos != o_goal && wp.offmesh_link.is_none() && !wp.is_offmesh_exit
                    })
                    && direct_walk_clear(ctx.world, obs.origin, o_goal)
                {
                    self.scheduler.remove_bot(slot);
                    agent.goal = Some(o_goal);
                    agent
                        .locomotion
                        .set_path(direct_fallback_path(obs.origin, o_goal, dyn_gen));
                }
            } else if let Some(c_dec) = classic_decision {
                let classic_step = self.apply_classic_traversal_decision(
                    slot,
                    obs,
                    ctx,
                    c_dec,
                    activate_pulse,
                    &mut overrides,
                );
                goal_override = classic_step.goal_override;
                foot_owned_goal = classic_step.foot_owned_goal;
                direct_goal = classic_step.direct_goal;
                urgent = urgent || classic_step.urgent;
            }
        }

        let holding_post = matches!(squad, Some(SquadMove::Hold(_)));
        let mut clear_squad_path = holding_post;
        if let Some(action) = squad {
            foot_owned_goal = true;
            let brain = self.brains.entry(slot).or_default();
            brain.foot_goal_ms = ctx.level_time_ms;
            brain.foot_escape = None;
            match action {
                SquadMove::Travel(dir) => {
                    goal_override = Some(dir.target_pos);
                    urgent = dir.urgent_sprint;
                }
                SquadMove::Hold(watch) => {
                    if best_target.is_none() && matches!(class_action, ClassAction::None) {
                        overrides.aim_override = Some(watch);
                    }
                }
            }
        } else if let Some(brain) = self.brains.get_mut(&slot)
            && brain.formation.take().is_some()
        {
            brain.foot_goal_ms = i32::MIN / 2;
            clear_squad_path = true;
        }
        // Cancel even a queued route when settling or leaving formation. Otherwise
        // the last destination can pull a bot back after a release or leader death.
        if clear_squad_path {
            self.scheduler.remove_bot(slot);
            if let Some(agent) = self.manager.agent_mut(slot) {
                agent.goal = None;
                agent.locomotion.clear_path();
            }
        }

        let stationary_work = holding_post || overrides.is_stationary_work();
        let in_combat = best_target.is_some_and(|t| t.currently_visible);
        let active = self.manager.match_phase() == BotMatchPhase::Active;
        let travelling = obs.alive
            && active
            && !in_combat
            && !obs.on_ladder
            && obs.water_level < 2
            && hazard_avoid.is_none();
        // Keep a short escape leg through tactical refreshes and class approaches.
        // Drop it as soon as the bot can work, needs to fight, or reaches safety.
        if let Some(brain) = self.brains.get_mut(&slot)
            && let Some((exit, until)) = brain.foot_escape
        {
            if travelling
                && objective_goal.is_some()
                && !stationary_work
                && !obs.deployed_heavy
                && ctx.level_time_ms < until
                && obs.origin.truncate().distance(exit.truncate()) > 32.0
            {
                goal_override = Some(exit);
                foot_owned_goal = true;
                direct_goal = true;
                brain.foot_goal_ms = ctx.level_time_ms;
            } else {
                brain.foot_escape = None;
                brain.foot_goal_ms = i32::MIN / 2;
                // Preserve escalation if even the escape leg was blocked. The
                // tactical pass will replace it on the next objective query.
                if let Some(agent) = self.manager.agent_mut(slot)
                    && (!agent.locomotion.is_stalled() || objective_goal.is_none())
                {
                    agent.goal = None;
                    agent.locomotion.clear_path();
                }
            }
        }

        // Within the vestibule, a normal waypoint's refresh distance is wider than
        // the margin between a standing player and the moving door frame.
        let refresh = if precise_approach {
            8.0
        } else if ctx.navmesh.is_some() {
            32.0
        } else {
            24.0
        };
        // Without a navmesh, maintain a direct-waypoint fallback path so locomotion moves.
        if ctx.navmesh.is_none()
            && let Some(goal) = goal_override
            && let Some(agent) = self.manager.agent_mut(slot)
        {
            let needs_direct = agent.locomotion.path().is_none()
                || agent
                    .goal
                    .is_none_or(|g| g.distance_squared(goal) > refresh * refresh);
            if needs_direct {
                agent.goal = Some(goal);
                agent
                    .locomotion
                    .set_path(direct_fallback_path(obs.origin, goal, dyn_gen));
            }
        }

        // With a navmesh, foot-owned destinations route through the budgeted A* queue (short hops
        // and hazard escapes walk a direct path at once); without this only the tactical goal
        // ever got a path, so medics never reached the wounded and engineers never reached
        // their build / plant / repair spots.
        if ctx.navmesh.is_some()
            && obs.alive
            && foot_owned_goal
            && let Some(goal) = goal_override
        {
            if let Some(brain) = self.brains.get_mut(&slot) {
                brain.foot_goal_ms = ctx.level_time_ms;
            }
            if let Some(agent) = self.manager.agent_mut(slot) {
                let goal_moved = agent
                    .goal
                    .is_none_or(|g| g.distance_squared(goal) > refresh * refresh);
                let path_stale = agent.locomotion.path().is_none_or(|p| {
                    p.nav_generation != dyn_gen || (precise_approach && !p.corridor.is_empty())
                }) || agent
                    .locomotion
                    .take_partial_continuation(ctx.level_time_ms);
                if goal_moved || path_stale {
                    agent.goal = Some(goal);
                    if direct_goal
                        || (obs.origin.distance(goal) <= FOOT_DIRECT_PATH_DIST
                            && direct_walk_clear(ctx.world, obs.origin, goal))
                    {
                        // A pending route to the building must not replace the doorway leg.
                        self.scheduler.remove_bot(slot);
                        agent
                            .locomotion
                            .set_path(direct_fallback_path(obs.origin, goal, dyn_gen));
                    } else {
                        self.scheduler.enqueue_path_query(PathQueryRequest {
                            client_num: slot,
                            start: obs.origin,
                            goal,
                            filter: PathFilter::infantry(agent_team, obs.disguised_covert),
                            goal_id: None,
                        });
                    }
                }
            }
        }

        let ignore_vehicle = target_vehicle_ent.or_else(|| {
            if agent_class != BotClass::Engineer || ctx.vehicles.is_empty() {
                return None;
            }
            if !engineer_repair_queried {
                self.spatial_grid.query_radius(
                    obs.origin,
                    repair_search_r,
                    spatial_flags::VEHICLE,
                    &mut self.spatial_scratch,
                );
                self.foot_vehicle_indices_scratch.clear();
                for entry in &self.spatial_scratch {
                    if entry.id < ctx.vehicles.len() {
                        self.foot_vehicle_indices_scratch.push(entry.id);
                    }
                }
            }
            if self.foot_vehicle_indices_scratch.is_empty() {
                return None;
            }
            find_vehicle_repair_directive_indexed(
                obs.origin,
                agent_team,
                agent_class,
                best_target.map(|t| t.last_known_pos),
                ctx.vehicles,
                &self.foot_vehicle_indices_scratch,
                1_200.0,
            )
            .map(|rep| rep.vehicle_entity)
        });

        // Ladder faces are deliberately approached head-on. A horizontal
        // detour or a combat turn here drives the bot away from the climb.
        let climbing = obs.on_ladder
            || self
                .manager
                .agent(slot)
                .and_then(|a| a.locomotion.current_waypoint())
                .is_some_and(|wp| {
                    wp.area_flags & NAV_AREA_LADDER != 0
                        && wp.pos.truncate().distance(obs.origin.truncate()) < 128.0
                });

        // Vehicles, objective gates and thin walls can be invisible to the
        // coarse static navmesh: steer round them proactively before walking into them and piling
        // up (skip the hull we intend to board/repair).
        if !stationary_work
            && !precise_approach
            && !climbing
            && obs.alive
            && obs.water_level < 2
            && !self.try_hull_detour(slot, obs, ctx, true, ignore_vehicle)
        {
            // An authored waypoint edge can deliberately cross steep stairs
            // or a narrow landing. Horizontal sweeps see the risers as walls
            // and steer *back down* the stairs. Keep reactive stuck recovery.
            let authored = self
                .manager
                .agent(slot)
                .and_then(|a| a.locomotion.path())
                .is_some_and(|p| p.corridor.is_empty() && p.expansions > 0);
            if !authored {
                self.try_proactive_wall_detour(slot, obs, ctx);
            }
        }

        // Probe real BSP `SURF_LADDER` normal whenever clinging to or approaching a ladder so
        // locomotion aligns cleanly into the ladder surface without oscillating.
        if obs.alive {
            self.probe_bot_ladder_normal(slot, obs, ctx);
        }

        let mut obstacles = std::mem::take(&mut self.local_obstacles_scratch);
        self.collect_local_obstacles_into(slot, obs, player_by_slot, ctx.players, &mut obstacles);
        if obs.alive {
            self.collect_classic_world_obstacles(
                slot,
                obs,
                agent_team,
                agent_class,
                activate_pulse,
                &mut obstacles,
                &mut overrides,
            );
        }

        let nearest_friendly_medic_dist = if obs.wounded {
            ctx.players
                .iter()
                .filter(|p| {
                    p.slot_idx != slot
                        && p.alive
                        && p.team == agent_team
                        && p.class == BotClass::Medic
                })
                .map(|p| p.origin.distance(obs.origin))
                .min_by(f32::total_cmp)
        } else {
            None
        };
        let default_weapon = resolve_default_weapon(obs, overrides.weapon);

        let loco_obs = BotLocomotionObservation {
            server_time_ms: ctx.level_time_ms,
            dt_ms: ctx.dt_ms,
            origin: obs.origin,
            velocity: obs.velocity,
            view_angles: obs.view_angles,
            delta_angles: obs.delta_angles,
            water_level: obs.water_level,
            air_left_ms: obs.air_left_ms,
            sprint_time_ms: obs.sprint_time_ms,
            on_ladder: obs.on_ladder,
            is_prone: obs.posture == BotPosture::Prone,
            weapon: default_weapon,
            ammo_in_clip: obs.ammo_in_clip,
            ammo_reserve: obs.ammo_reserve,
            in_combat,
            urgent: urgent && !stationary_work,
            post_revive_grace_ms: if stationary_work { 1_000 } else { 0 },
            match_active: active,
        };
        let vital_input = BotVitalInput {
            is_wounded: obs.wounded,
            is_in_limbo: obs.limbo,
            nearest_friendly_medic_dist,
            friendly_medic_approaching: nearest_friendly_medic_dist.is_some_and(|d| d <= 512.0),
            // Hosts without a wave clock can still accept a tap-out without a nearby medic.
            reinforce_remaining_ms: obs.reinforce_remaining_ms.unwrap_or(0),
            dt_ms: ctx.dt_ms,
        };
        let tick_input = BotTickInput {
            locomotion: loco_obs,
            vital: vital_input,
            obstacles: &obstacles,
            disguised_covert: obs.disguised_covert,
            // Pass `goal_override` only when navmesh is absent so `tick_bot` never bypasses
            // `BotScheduler`'s budgeted A* path queue.
            goal_override: if ctx.navmesh.is_none() {
                goal_override
            } else {
                None
            },
        };

        // Sync locomotion's internal smoothed angles with live `ps.viewangles` before stepping so
        // walking never snaps back to stale pre-combat angles.
        if let Some(agent) = self.manager.agent_mut(slot) {
            agent.locomotion.sync_view_angles(obs.view_angles);
        }

        // Pass `nav = None` into `tick_bot`: budgeted A* is owned by `BotScheduler`.
        let tick_out = self.manager.tick_bot(slot, None, &tick_input);
        self.local_obstacles_scratch = obstacles;
        let mut tick_out = tick_out?;
        tick_out.client_commands.extend(extra_cmds);

        match tick_out.stuck_action {
            StuckRecoveryAction::JumpAndStrafe { .. } if !stationary_work && !climbing => {
                self.scheduler
                    .record_stuck_event(ctx.tick, now_u64, slot, obs.origin, 1);
                // Try a local detour before waiting for a full repath.
                self.try_wall_detour(slot, obs, ctx, ignore_vehicle);
            }
            StuckRecoveryAction::Repath if !stationary_work => {
                self.scheduler
                    .record_stuck_event(ctx.tick, now_u64, slot, obs.origin, 2);
                tracing::debug!(
                    bot = slot,
                    origin = ?obs.origin,
                    waypoint = ?self.manager.agent(slot).and_then(|a| a.locomotion.current_waypoint()),
                    "bot stalled, replanning"
                );
                if self.try_wall_detour(slot, obs, ctx, ignore_vehicle) {
                    // Walking around the obstacle; a re-run of A* would return the same path.
                } else if !precise_approach
                    && ctx.navmesh.is_some()
                    && let Some(goal) = goal_override.or_else(|| self.manager.agent(slot)?.goal)
                {
                    let filter = PathFilter::infantry(agent_team, obs.disguised_covert);
                    self.scheduler.enqueue_path_query(PathQueryRequest {
                        client_num: slot,
                        start: obs.origin,
                        goal,
                        filter,
                        goal_id: self.brains.get(&slot).and_then(|b| b.reserved_goal_id),
                    });
                }
            }
            StuckRecoveryAction::KillFallback if !stationary_work => {
                self.scheduler
                    .record_stuck_event(ctx.tick, now_u64, slot, obs.origin, 3);
            }
            _ => {}
        }

        // Time out a failed approach even if the class brain has taken over the
        // last few steps. Leave actual construction and other interactions alone.
        let supplying = overrides.weapon == Some(WP_AMMO as u8);
        let approaching = (committed || objective_goal.is_some())
            && matches!(class_action, ClassAction::MoveAndUse { .. });
        let track = travelling
            && !climbing
            && (supplying || (!stationary_work && (!foot_owned_goal || approaching)));
        if self.check_foot_progress(
            obs,
            ctx.level_time_ms,
            track,
            supplying,
            tick_out.reached_goal,
        ) && let Some(goal) = objective_goal
            && let Some(agent) = self.manager.agent_mut(slot)
            && let Some(exit) = find_foot_escape(ctx, obs, goal, agent.locomotion.is_stalled())
        {
            // A queued continuation from the dead end would overwrite the escape.
            self.scheduler.remove_bot(slot);
            let brain = self.brains.entry(slot).or_default();
            brain.foot_escape = Some((exit, ctx.level_time_ms.saturating_add(1_500)));
            brain.foot_goal_ms = ctx.level_time_ms;
            agent.goal = Some(exit);
            agent
                .locomotion
                .set_path_keeping_stuck(direct_fallback_path(obs.origin, exit, dyn_gen));
            tracing::debug!(
                bot = slot, origin = ?obs.origin, ?exit, ?goal, "bot leaving stalled approach"
            );
        }

        // Preserve swimming heading and vertical controls through the final command.
        if !obs.alive
            || climbing
            || obs.water_level >= 3
            || (obs.water_level == 2 && tick_out.cmd.up_move != 0)
            || matches!(
                tick_out.vital_state,
                BotVitalState::Wounded { .. } | BotVitalState::Limbo
            )
        {
            return Some(BotStepAction {
                slot_idx: slot,
                cmd: tick_out.cmd,
                client_commands: tick_out.client_commands,
            });
        }

        if let Some(mg42_action) = self.try_step_mg42(
            slot,
            obs,
            agent_team,
            best_target.as_ref(),
            ctx,
            &mut tick_out,
        ) {
            return Some(mg42_action);
        }

        let was_moving = tick_out.cmd.forward_move != 0 || tick_out.cmd.right_move != 0;
        self.apply_foot_combat_and_voice(
            slot,
            obs,
            agent_team,
            agent_class,
            difficulty,
            active_bot_count,
            now_u64,
            hazard_avoid.is_some() || committed,
            &class_action,
            &overrides,
            best_target,
            ctx,
            &mut tick_out,
        );

        // A stationary action can cancel both movement axes after locomotion
        // requested a jump. Holding position should also cancel the takeoff.
        if was_moving
            && obs.water_level < 2
            && !obs.on_ladder
            && tick_out.cmd.forward_move == 0
            && tick_out.cmd.right_move == 0
            && tick_out.cmd.up_move > 0
        {
            tick_out.cmd.up_move = 0;
        }

        let motion = &mut self.brains.entry(slot).or_default().motion;
        if obs.alive && !obs.on_ladder && obs.water_level < 2 && !obs.deployed_heavy {
            motion.apply(
                &mut tick_out.cmd,
                obs.view_angles,
                obs.delta_angles,
                ctx.dt_ms,
                difficulty,
                hazard_avoid.is_none(),
            );
        } else {
            *motion = Default::default();
        }

        Some(BotStepAction {
            slot_idx: slot,
            cmd: tick_out.cmd,
            client_commands: tick_out.client_commands,
        })
    }
}
