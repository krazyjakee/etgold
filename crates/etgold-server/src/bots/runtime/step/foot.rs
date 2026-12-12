mod actions;

use std::collections::HashMap;

use etgold_bsp::NAV_AREA_LADDER;
use etgold_net::{UserCmd, buttons};
use etgold_physics::bg_classes::WP_MEDIC_ADRENALINE;
use etgold_physics::weapon::WP_SATCHEL_DET;
use etgold_physics::{EntityFlags, SeatRole};
use glam::{Vec2, Vec3};

use self::actions::{FootClassOverrides, resolve_default_weapon};
use super::detour::direct_walk_clear;
use crate::bots::BotTickInput;
use crate::bots::classes::ClassAction;
use crate::bots::classic_modes::{
    BspInlineEntityKind, ClassicActionDecision, ClassicActionKind, ClassicGoalKind,
    DEFAULT_VEHICLE_ESCORT_RADIUS, explosive_spawnflags,
};
use crate::bots::lifecycle::{BotClass, BotMatchPhase, BotVitalInput, BotVitalState};
use crate::bots::locomotion::{
    BotLocomotionObservation, DOOR_ACTIVATE_RADIUS, LocalObstacle, StuckRecoveryAction,
};
use crate::bots::objectives::ObjectiveDirectiveKind;
use crate::bots::path::PathFilter;
use crate::bots::perception::{BotPosture, evaluate_hazard_avoidance};
use crate::bots::runtime::observation::{BotPlayerObservation, BotStepAction, BotWorldContext};
use crate::bots::runtime::vfs_load::{direct_fallback_path, directive_target_pos};
use crate::bots::runtime::{
    BOARD_MIN_GOAL_DIST, BotRuntime, FOOT_DIRECT_PATH_DIST, HUMAN_VEHICLE_BOARD_DIST,
};
use crate::bots::scheduler::{GoalReservationPhase, PathQueryRequest, blackboard_goal_id_i_u};
use crate::bots::squad::{SustainNeed, select_sustain_pickup};
use crate::bots::traversal::{
    BreakableObstacle, DoorAccessSpec, DoorInteractionDecision, RideMoverObservation,
    RideMoverSpec, ScriptMoverKinematics, SwitchKind, SwitchObservation, SwitchSpec, TankMountSpec,
    TankMountStepInput, detect_blocking_breakable, evaluate_door_interaction, probe_ladder_normal,
    select_breakable_weapon, solve_script_mover_escort_pos,
};
use crate::bots::vehicles::{
    find_vehicle_repair_directive, select_vehicle_to_board, select_waiting_ride,
};
use crate::territory::{ExpandedFireteamManager, TerritoryEngine};

impl BotRuntime {
    pub(super) fn step_foot_bot(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        ctx: &BotWorldContext<'_>,
        player_by_slot: &HashMap<usize, usize>,
        _territory_engine: Option<&TerritoryEngine>,
        fireteams: Option<&ExpandedFireteamManager>,
    ) -> Option<BotStepAction> {
        let difficulty = self.manager.config.difficulty;
        let dyn_gen = self.manager.dynamic_nav.generation();
        let active_bot_count = self.manager.bot_count();
        let now_u64 = ctx.level_time_ms.max(0) as u64;

        let agent_team = self.manager.agent(slot)?.team;
        let agent_class = self.manager.agent(slot)?.class;
        if !obs.alive {
            self.release_vehicle_seat_reservation(slot);
        } else if let Some(tank_action) = self.try_step_mounted_classic_tank(slot, obs, ctx) {
            return Some(tank_action);
        }
        let mut extra_cmds: Vec<String> = Vec::new();

        let hazard_avoid = evaluate_hazard_avoidance(obs.origin, ctx.hazards);

        let best_target = self
            .brains
            .get(&slot)
            .and_then(|b| b.perception.best_target());
        // Reach the bank before starting a job that can halt movement or force a crouch.
        let class_action = if obs.alive && obs.water_level < 2 {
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

        let fireteam_dir = if obs.alive
            && let Some(fireteams) = fireteams
            && let Some(brain) = self.brains.get(&slot)
            && let Some(leader_cid) = brain.fireteam.human_leader_client_num
            && let Ok(leader_slot) = usize::try_from(leader_cid)
            && let Some(&l_idx) = player_by_slot.get(&leader_slot)
        {
            let leader = &ctx.players[l_idx];
            brain.fireteam.evaluate_order(
                fireteams,
                slot as i32,
                leader.origin,
                leader.view_angles.y,
                ctx.level_time_ms,
            )
        } else {
            None
        };

        let pickup_sel = if obs.alive {
            let need = SustainNeed {
                origin: obs.origin,
                health: obs.health,
                max_health: obs.max_health,
                ammo_low: obs.ammo_fraction < 0.25,
                wants_better_weapon: false,
                in_combat: best_target.is_some_and(|t| t.currently_visible),
            };
            select_sustain_pickup(&need, ctx.pickups)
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
        let board_decision = if obs.alive
            && !ctx.vehicles.is_empty()
            && self.mg42.job_gun(slot).is_none()
        {
            select_vehicle_to_board(
                obs.origin,
                agent_team,
                agent_class,
                ctx.vehicles,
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
        let waiting_ride = if obs.alive
            && board_decision.is_none()
            && !ctx.vehicles.is_empty()
            && self.mg42.job_gun(slot).is_none()
            && let Some(goal) = travel_goal
        {
            select_waiting_ride(obs.origin, agent_team, goal, ctx.vehicles, bailed_vehicle).filter(
                |b| self.is_convenient_vehicle_board(obs.origin, travel_goal, b, ctx.vehicles),
            )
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
        let committed = classic_decision.is_some_and(|d| {
            matches!(
                d.action,
                ClassicActionKind::BuildConstructible
                    | ClassicActionKind::PlantExplosive
                    | ClassicActionKind::DeliverCarryable
                    | ClassicActionKind::DefuseHostileDynamite
            )
        });
        let assist_goal = self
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

        if goal_override.is_none() {
            if let Some(pos) = assist_goal {
                goal_override = Some(pos);
                foot_owned_goal = true;
                urgent = true;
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
            } else if let Some(ft_dir) = fireteam_dir.filter(|_| !committed) {
                goal_override = Some(ft_dir.target_pos);
                foot_owned_goal = true;
                urgent = ft_dir.urgent_sprint;
            } else if let Some(t_goal) = territory_goal {
                goal_override = Some(t_goal);
            } else if let Some(o_goal) = objective_goal {
                goal_override = Some(o_goal);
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

        // Without a navmesh, maintain a direct-waypoint fallback path so locomotion moves.
        if ctx.navmesh.is_none()
            && let Some(goal) = goal_override
            && let Some(agent) = self.manager.agent_mut(slot)
        {
            let needs_direct = agent.locomotion.path().is_none()
                || agent
                    .goal
                    .is_none_or(|g| g.distance_squared(goal) > 24.0 * 24.0);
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
                    .is_none_or(|g| g.distance_squared(goal) > 32.0 * 32.0);
                let path_stale = agent
                    .locomotion
                    .path()
                    .is_none_or(|p| p.nav_generation != dyn_gen)
                    || agent
                        .locomotion
                        .take_partial_continuation(ctx.level_time_ms);
                if goal_moved || path_stale {
                    agent.goal = Some(goal);
                    if direct_goal
                        || (obs.origin.distance(goal) <= FOOT_DIRECT_PATH_DIST
                            && direct_walk_clear(ctx.world, obs.origin, goal))
                    {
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

        let stationary_work = overrides.is_stationary_work();
        let ignore_vehicle = target_vehicle_ent.or_else(|| {
            if agent_class != BotClass::Engineer {
                return None;
            }
            find_vehicle_repair_directive(
                obs.origin,
                agent_team,
                agent_class,
                best_target.map(|t| t.last_known_pos),
                ctx.vehicles,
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

        let mut obstacles = self.collect_local_obstacles(slot, obs, player_by_slot, ctx.players);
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
        let reinforce_remaining_ms =
            15_000_u32.saturating_sub((ctx.level_time_ms.max(0) as u32) % 15_000);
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
            in_combat: best_target.is_some_and(|t| t.currently_visible),
            urgent: urgent && !stationary_work,
            post_revive_grace_ms: if stationary_work { 1_000 } else { 0 },
            match_active: self.manager.match_phase() == BotMatchPhase::Active,
        };
        let vital_input = BotVitalInput {
            is_wounded: obs.wounded,
            is_in_limbo: obs.limbo,
            nearest_friendly_medic_dist,
            friendly_medic_approaching: nearest_friendly_medic_dist.is_some_and(|d| d <= 512.0),
            reinforce_remaining_ms,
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

        // Pass `nav = None` into `tick_bot`: budgeted A* is owned by `BotScheduler`.
        let mut tick_out = self.manager.tick_bot(slot, None, &tick_input)?;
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
                } else if ctx.navmesh.is_some()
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

    /// Execute arc-bounded, barrel-heat-disciplined gunnery when mounted on a Classic
    /// `script_mover` tank top MG (`EntityFlags::MOUNTEDTANK`).
    fn try_step_mounted_classic_tank(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        ctx: &BotWorldContext<'_>,
    ) -> Option<BotStepAction> {
        if !EntityFlags::from_bits_truncate(obs.ps.e_flags as u32)
            .contains(EntityFlags::MOUNTEDTANK)
        {
            return None;
        }
        let (mount_origin, hull_yaw_deg, tank_damaged, at_destination) =
            self.resolve_nearest_escort_mover_state(slot, obs.origin, ctx.level_time_ms);

        let visible_enemies: Vec<Vec3> = self
            .brains
            .get(&slot)
            .map(|b| {
                b.perception
                    .targets()
                    .values()
                    .filter(|t| t.currently_visible)
                    .map(|t| t.last_known_pos + Vec3::new(0.0, 0.0, t.posture.torso_height()))
                    .collect()
            })
            .unwrap_or_default();

        let incoming_damage_dir = self.brains.get(&slot).and_then(|b| {
            (ctx.level_time_ms.saturating_sub(b.last_damage_ms) <= 750)
                .then_some(b.last_damage_yaw)
                .flatten()
                .map(|yaw| {
                    let (s, c) = yaw.to_radians().sin_cos();
                    Vec3::new(c, s, 0.0)
                })
        });

        let spec = TankMountSpec {
            mount_origin,
            hull_yaw_deg,
            ..TankMountSpec::default()
        };
        let input = TankMountStepInput {
            now_ms: ctx.level_time_ms,
            dt_ms: ctx.dt_ms,
            bot_origin: obs.origin,
            eye_height: obs.posture.eye_height(),
            is_mounted: true,
            barrel_heat: obs.weapon_heat_frac,
            health_fraction: (obs.health as f32 / obs.max_health.max(1) as f32).clamp(0.0, 1.0),
            tank_damaged,
            at_destination,
            spec,
            visible_enemies: &visible_enemies,
            incoming_damage_dir,
        };
        let out = self
            .manager
            .agent_mut(slot)?
            .locomotion
            .traversal_mut()
            .tank_mount
            .step(&input);

        let mut cmd = UserCmd {
            server_time: ctx.level_time_ms,
            weapon: obs.weapon,
            ..UserCmd::default()
        };
        cmd.set_view_angles(
            out.aim_angles_deg[0] - obs.delta_angles.x,
            out.aim_angles_deg[1] - obs.delta_angles.y,
            -obs.delta_angles.z,
        );
        if out.fire {
            cmd.buttons |= buttons::BUTTON_ATTACK;
        }
        if out.press_activate {
            cmd.buttons |= buttons::BUTTON_ACTIVATE;
        }
        Some(BotStepAction {
            slot_idx: slot,
            cmd,
            client_commands: Vec::new(),
        })
    }

    /// Resolve Classic `script_mover` escort offsets, tank top MG mounting, lift/tram riding, and
    /// `func_button` switch activation for `c_dec`.
    fn apply_classic_traversal_decision(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        ctx: &BotWorldContext<'_>,
        c_dec: ClassicActionDecision,
        activate_pulse: bool,
        overrides: &mut FootClassOverrides,
    ) -> ClassicTraversalStep {
        match c_dec.action {
            ClassicActionKind::EscortVehicle => {
                let escort_radius = self
                    .classic_goals
                    .as_ref()
                    .and_then(|g| g.goals.iter().find(|goal| goal.id == c_dec.goal_id))
                    .and_then(|goal| match goal.kind {
                        ClassicGoalKind::EscortVehicle { escort_radius, .. } => Some(escort_radius),
                        _ => None,
                    })
                    .unwrap_or(DEFAULT_VEHICLE_ESCORT_RADIUS);

                if let Some((model_idx, origin, absmin, absmax)) =
                    self.find_classic_mover_near(c_dec.target_pos)
                    && let Some(agent) = self.manager.agent_mut(slot)
                {
                    let (vel, yaw_deg) = agent.locomotion.traversal_mut().sample_mover_motion(
                        model_idx,
                        origin,
                        ctx.level_time_ms,
                    );
                    let kinematics = ScriptMoverKinematics::from_world_aabb(
                        origin,
                        vel,
                        yaw_deg,
                        absmin,
                        absmax,
                        escort_radius,
                    );
                    let plan = solve_script_mover_escort_pos(
                        obs.origin,
                        slot,
                        &kinematics,
                        Some(ctx.world),
                    );
                    return ClassicTraversalStep {
                        goal_override: Some(plan.target_pos),
                        foot_owned_goal: true,
                        direct_goal: plan.urgent_evade || plan.in_escort_radius,
                        urgent: plan.urgent_evade,
                    };
                }
                ClassicTraversalStep {
                    goal_override: Some(c_dec.target_pos),
                    foot_owned_goal: false,
                    direct_goal: false,
                    urgent: false,
                }
            }
            ClassicActionKind::MountVehicleTurret => {
                let (mount_origin, hull_yaw_deg, tank_damaged, at_destination) = self
                    .resolve_nearest_escort_mover_state(slot, c_dec.target_pos, ctx.level_time_ms);
                let spec = TankMountSpec {
                    mount_origin,
                    hull_yaw_deg,
                    ..TankMountSpec::default()
                };
                let input = TankMountStepInput {
                    now_ms: ctx.level_time_ms,
                    dt_ms: ctx.dt_ms,
                    bot_origin: obs.origin,
                    eye_height: obs.posture.eye_height(),
                    is_mounted: false,
                    barrel_heat: obs.weapon_heat_frac,
                    health_fraction: (obs.health as f32 / obs.max_health.max(1) as f32)
                        .clamp(0.0, 1.0),
                    tank_damaged,
                    at_destination,
                    spec,
                    visible_enemies: &[],
                    incoming_damage_dir: None,
                };
                if let Some(agent) = self.manager.agent_mut(slot) {
                    let out = agent.locomotion.traversal_mut().tank_mount.step(&input);
                    if out.press_activate {
                        overrides.activate = true;
                        overrides.aim_override = Some(mount_origin);
                    }
                    return ClassicTraversalStep {
                        goal_override: out.approach_pos.or(Some(c_dec.target_pos)),
                        foot_owned_goal: out.approach_pos.is_some(),
                        direct_goal: obs.origin.distance(mount_origin) <= 180.0,
                        urgent: false,
                    };
                }
                ClassicTraversalStep {
                    goal_override: Some(c_dec.target_pos),
                    foot_owned_goal: false,
                    direct_goal: false,
                    urgent: false,
                }
            }
            ClassicActionKind::ActivateSwitch => {
                let (state_changed, kind) =
                    self.inspect_classic_switch(c_dec.goal_id, c_dec.target_pos);
                let spec = SwitchSpec {
                    goal_id: c_dec.goal_id,
                    approach_pos: c_dec.target_pos,
                    face_pos: c_dec.target_pos,
                    kind,
                };
                let sw_obs = SwitchObservation {
                    now_ms: ctx.level_time_ms,
                    bot_origin: obs.origin,
                    eye_height: obs.posture.eye_height(),
                    view_angles: obs.view_angles,
                    water_level: obs.water_level,
                    weapon: obs.weapon,
                    state_changed,
                };
                if let Some(agent) = self.manager.agent_mut(slot) {
                    let sw = &mut agent.locomotion.traversal_mut().switch;
                    sw.begin(spec);
                    let out = sw.step(&sw_obs);
                    if out.aim_target.is_some() {
                        overrides.aim_override = out.aim_target;
                    }
                    if out.press_activate {
                        overrides.activate = true;
                    }
                    if out.fire_weapon {
                        overrides.attack = true;
                    }
                    agent
                        .locomotion
                        .set_interaction_pause_stuck(out.pause_stuck_detection);
                    return ClassicTraversalStep {
                        goal_override: out.move_target.or(Some(c_dec.target_pos)),
                        foot_owned_goal: out.move_target.is_some(),
                        direct_goal: obs.origin.distance(c_dec.target_pos) <= 140.0,
                        urgent: false,
                    };
                }
                ClassicTraversalStep {
                    goal_override: Some(c_dec.target_pos),
                    foot_owned_goal: false,
                    direct_goal: false,
                    urgent: false,
                }
            }
            ClassicActionKind::RideLiftOrTram => {
                if let Some((model_idx, mover_origin, _, _)) =
                    self.find_classic_mover_near(c_dec.target_pos)
                {
                    let call_btn = self.find_paired_lift_button(c_dec.target_pos);
                    if let Some(agent) = self.manager.agent_mut(slot) {
                        let (vel, yaw_deg) = agent.locomotion.traversal_mut().sample_mover_motion(
                            model_idx,
                            mover_origin,
                            ctx.level_time_ms,
                        );
                        if !agent.locomotion.traversal().ride.is_active() {
                            let wait_dir = (obs.origin - c_dec.target_pos)
                                .truncate()
                                .normalize_or_zero();
                            let wait_offset = if wait_dir != Vec2::ZERO {
                                wait_dir.extend(0.0) * 96.0
                            } else {
                                Vec3::new(96.0, 0.0, 0.0)
                            };
                            let mut spec = RideMoverSpec::new(
                                c_dec.target_pos,
                                c_dec.target_pos + wait_offset,
                                mover_origin,
                                mover_origin + wait_offset,
                            );
                            spec.call_button_pos = call_btn;
                            agent
                                .locomotion
                                .traversal_mut()
                                .ride
                                .begin(spec, ctx.level_time_ms);
                        }
                        let ride_obs = RideMoverObservation {
                            now_ms: ctx.level_time_ms,
                            bot_origin: obs.origin,
                            mover_origin,
                            mover_velocity: vel,
                            mover_yaw_deg: yaw_deg,
                            mover_available: true,
                        };
                        let cmd = agent.locomotion.traversal_mut().ride.step(&ride_obs);
                        if cmd.aim_target.is_some() {
                            overrides.aim_override = cmd.aim_target;
                        }
                        if cmd.press_activate {
                            overrides.activate = true;
                        }
                        if cmd.fire_weapon {
                            overrides.attack = true;
                        }
                        agent
                            .locomotion
                            .set_interaction_pause_stuck(cmd.pause_stuck_detection);
                        return ClassicTraversalStep {
                            goal_override: cmd.move_target.or(Some(c_dec.target_pos)),
                            foot_owned_goal: true,
                            direct_goal: true,
                            urgent: cmd.urgent_sprint,
                        };
                    }
                }
                ClassicTraversalStep {
                    goal_override: Some(c_dec.target_pos),
                    foot_owned_goal: false,
                    direct_goal: false,
                    urgent: false,
                }
            }
            ClassicActionKind::MountEmplacement => {
                if obs.origin.distance(c_dec.target_pos) <= 96.0 && activate_pulse {
                    overrides.activate = true;
                }
                ClassicTraversalStep {
                    goal_override: Some(c_dec.target_pos),
                    foot_owned_goal: false,
                    direct_goal: false,
                    urgent: false,
                }
            }
            _ => ClassicTraversalStep {
                goal_override: Some(c_dec.target_pos),
                foot_owned_goal: false,
                direct_goal: false,
                urgent: false,
            },
        }
    }

    /// Probe `SURF_LADDER` geometry around the bot and store the face normal in
    /// [`crate::bots::traversal::LadderTraversalState`].
    fn probe_bot_ladder_normal(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        ctx: &BotWorldContext<'_>,
    ) {
        let wp = self
            .manager
            .agent(slot)
            .and_then(|a| a.locomotion.current_waypoint());
        let needs_probe =
            obs.on_ladder || wp.is_some_and(|w| (w.area_flags & NAV_AREA_LADDER) != 0);
        if !needs_probe {
            return;
        }
        let hint = wp.map(|w| (w.pos - obs.origin).truncate());
        let normal = probe_ladder_normal(ctx.world, obs.origin, hint);
        if let Some(agent) = self.manager.agent_mut(slot) {
            agent
                .locomotion
                .traversal_mut()
                .ladder
                .set_probed_normal(normal);
        }
    }

    /// Detect live Classic blocking breakables (`func_explosive` glass/wood/grates) and
    /// manual/team-only doors along the bot's active path segment, adding them to `obstacles` and
    /// selecting an appropriate breakable-clearing weapon (knife/pistol/SMG).
    #[allow(clippy::too_many_arguments)]
    fn collect_classic_world_obstacles(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        agent_team: crate::bots::path::BotTeam,
        agent_class: BotClass,
        activate_pulse: bool,
        obstacles: &mut Vec<LocalObstacle>,
        overrides: &mut FootClassOverrides,
    ) {
        let Some(observer) = self.classic_observer.as_ref() else {
            return;
        };
        let (curr_wp, next_wp) = match self.manager.agent(slot) {
            Some(agent) => (
                agent.locomotion.current_waypoint().map(|w| w.pos),
                agent.locomotion.next_waypoint().map(|w| w.pos),
            ),
            None => (None, None),
        };

        let mut breakables: Vec<BreakableObstacle> = Vec::new();
        let mut pause_for_door = false;

        for (&model_idx, entry) in &observer.inline_models {
            let Some(tracked) = observer.tracked_brushes.get(&model_idx) else {
                continue;
            };
            if !tracked.solid {
                continue;
            }
            match entry.kind {
                BspInlineEntityKind::Breakable => {
                    if tracked.absmin.x < tracked.absmax.x
                        && tracked.absmin.y < tracked.absmax.y
                        && tracked.absmin.z < tracked.absmax.z
                    {
                        breakables.push(BreakableObstacle::from_aabb(
                            model_idx,
                            tracked.absmin,
                            tracked.absmax,
                            tracked.solid,
                        ));
                    }
                }
                BspInlineEntityKind::Explosive
                    if (entry.spawnflags & explosive_spawnflags::DYNAMITE_ONLY) == 0 =>
                {
                    let lower = entry.name.to_ascii_lowercase();
                    if (lower.contains("glass")
                        || lower.contains("grate")
                        || lower.contains("crate")
                        || lower.contains("vent")
                        || lower.contains("wood")
                        || lower.contains("window"))
                        && tracked.absmin.x < tracked.absmax.x
                        && tracked.absmin.y < tracked.absmax.y
                        && tracked.absmin.z < tracked.absmax.z
                    {
                        breakables.push(BreakableObstacle::from_aabb(
                            model_idx,
                            tracked.absmin,
                            tracked.absmax,
                            tracked.solid,
                        ));
                    }
                }
                BspInlineEntityKind::Door
                    if tracked.origin.distance(obs.origin) <= DOOR_ACTIVATE_RADIUS + 32.0 =>
                {
                    let door_spec = DoorAccessSpec {
                        pos: tracked.origin,
                        // W:ET `func_door` spawnflag bit 4 (`8` / `USE_ONLY`) or rotating door.
                        manual_activate: (entry.spawnflags & 8) != 0
                            || entry.classname.eq_ignore_ascii_case("func_door_rotating"),
                        team_owner: entry.team_owner,
                        allow_disguised_covert: true,
                        is_open: tracked.open || !tracked.solid,
                    };
                    match evaluate_door_interaction(
                        obs.origin,
                        agent_team,
                        agent_class,
                        obs.disguised_covert,
                        &door_spec,
                        activate_pulse,
                    ) {
                        DoorInteractionDecision::Activate {
                            aim_point,
                            pause_stuck,
                            ..
                        } => {
                            obstacles.push(LocalObstacle::ClosedDoor { pos: aim_point });
                            if pause_stuck {
                                pause_for_door = true;
                            }
                        }
                        DoorInteractionDecision::AlreadyOpen
                        | DoorInteractionDecision::PassThrough
                        | DoorInteractionDecision::BlockedTeamOnly => {}
                    }
                }
                _ => {}
            }
        }

        if let Some(wp_pos) = curr_wp
            && let Some(br) = detect_blocking_breakable(obs.origin, wp_pos, next_wp, &breakables)
        {
            obstacles.push(LocalObstacle::BreakableBarrier {
                pos: br.aim_point,
                aim_point: br.aim_point,
            });
            if overrides.weapon.is_none() {
                let inventory = obs.owned_weapons_ammo();
                let dist = obs.origin.distance(br.aim_point);
                let chosen = select_breakable_weapon(dist, obs.water_level, obs.weapon, &inventory);
                overrides.weapon = Some(chosen);
            }
        }

        if pause_for_door && let Some(agent) = self.manager.agent_mut(slot) {
            agent.locomotion.set_interaction_pause_stuck(true);
        }
    }

    /// Find the closest live tracked `script_mover` inline brush to `near_pos`.
    fn find_classic_mover_near(&self, near_pos: Vec3) -> Option<(i32, Vec3, Vec3, Vec3)> {
        let observer = self.classic_observer.as_ref()?;
        let mut best: Option<(f32, (i32, Vec3, Vec3, Vec3))> = None;
        for (&model_idx, entry) in &observer.inline_models {
            if entry.kind != BspInlineEntityKind::ScriptMover {
                continue;
            }
            let Some(tracked) = observer.tracked_brushes.get(&model_idx) else {
                continue;
            };
            let dist_sq = tracked.origin.distance_squared(near_pos);
            if dist_sq <= 1_024.0 * 1_024.0 && best.is_none_or(|(d, _)| dist_sq < d) {
                best = Some((
                    dist_sq,
                    (model_idx, tracked.origin, tracked.absmin, tracked.absmax),
                ));
            }
        }
        best.map(|(_, data)| data)
    }

    /// Resolve nearest Classic escort mover origin, yaw, damaged flag, and destination flag.
    fn resolve_nearest_escort_mover_state(
        &mut self,
        slot: usize,
        near_pos: Vec3,
        now_ms: i32,
    ) -> (Vec3, f32, bool, bool) {
        let mut mount_origin = near_pos;
        let mut damaged = false;
        let mut at_destination = false;
        if let Some(goals) = self.classic_goals.as_ref()
            && let Some(goal) = goals
                .goals
                .iter()
                .filter(|g| matches!(g.kind, ClassicGoalKind::EscortVehicle { .. }))
                .min_by(|a, b| {
                    a.pos
                        .distance_squared(near_pos)
                        .total_cmp(&b.pos.distance_squared(near_pos))
                })
        {
            mount_origin = goal.pos;
            if let ClassicGoalKind::EscortVehicle {
                damaged: d,
                at_destination: done,
                ..
            } = goal.kind
            {
                damaged = d;
                at_destination = done;
            }
        }
        let mut hull_yaw_deg = 0.0;
        if let Some((model_idx, origin, _, _)) = self.find_classic_mover_near(mount_origin) {
            mount_origin = origin;
            if let Some(agent) = self.manager.agent_mut(slot) {
                let (_, yaw) = agent
                    .locomotion
                    .traversal_mut()
                    .sample_mover_motion(model_idx, origin, now_ms);
                hull_yaw_deg = yaw;
            }
        }
        (mount_origin, hull_yaw_deg, damaged, at_destination)
    }

    /// Inspect switch state change & kind for Classic `func_button` goal `goal_id`.
    fn inspect_classic_switch(&self, goal_id: u64, pos: Vec3) -> (bool, SwitchKind) {
        let mut state_changed = false;
        if let Some(goals) = self.classic_goals.as_ref()
            && let Some(goal) = goals.goals.iter().find(|g| g.id == goal_id)
            && let ClassicGoalKind::InteractiveSwitch { ready, .. } = goal.kind
        {
            state_changed = !ready || !goal.active;
        }
        let mut kind = SwitchKind::Activate;
        if let Some(observer) = self.classic_observer.as_ref() {
            for (&model_idx, entry) in &observer.inline_models {
                if entry.kind != BspInlineEntityKind::Switch {
                    continue;
                }
                if let Some(tracked) = observer.tracked_brushes.get(&model_idx)
                    && tracked.origin.distance_squared(pos) <= 192.0 * 192.0
                {
                    if tracked.origin.distance(entry.initial_origin) > 4.0 {
                        state_changed = true;
                    }
                    // Shootable `func_button` entities typically carry `"shoot"` in their name or
                    // spawnflag bit 1 (`TOUCH_ACTIVATES` off + damageable).
                    if entry.name.to_ascii_lowercase().contains("shoot") {
                        kind = SwitchKind::Shootable;
                    }
                    break;
                }
            }
        }
        (state_changed, kind)
    }

    /// Find the nearest paired `func_button` for a Classic lift/tram station.
    fn find_paired_lift_button(&self, station_pos: Vec3) -> Option<Vec3> {
        let goals = self.classic_goals.as_ref()?;
        goals
            .goals
            .iter()
            .filter(|g| {
                matches!(
                    g.kind,
                    ClassicGoalKind::InteractiveSwitch {
                        is_tram_or_lift: true,
                        ..
                    }
                ) && g.pos.distance_squared(station_pos) <= 512.0 * 512.0
            })
            .min_by(|a, b| {
                a.pos
                    .distance_squared(station_pos)
                    .total_cmp(&b.pos.distance_squared(station_pos))
            })
            .map(|g| g.pos)
    }
}

/// Goal and movement flags returned by [`BotRuntime::apply_classic_traversal_decision`].
#[derive(Debug, Clone, Copy)]
struct ClassicTraversalStep {
    goal_override: Option<Vec3>,
    foot_owned_goal: bool,
    direct_goal: bool,
    urgent: bool,
}
