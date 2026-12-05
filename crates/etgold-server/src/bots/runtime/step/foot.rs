use std::collections::HashMap;

use etgold_net::buttons;
use etgold_physics::bg_classes::WP_MEDIC_ADRENALINE;
use etgold_physics::weapon::WP_SATCHEL_DET;
use etgold_physics::{EntityFlags, SeatRole, WeaponState};
use glam::Vec3;

use super::detour::{HullFootprint, direct_walk_clear, find_vehicle_detour, find_wall_detour};
use crate::bots::BotTickInput;
use crate::bots::classes::ClassAction;
use crate::bots::classic_modes::{ClassicActionKind, EmplacementStepInput};
use crate::bots::combat::{
    CombatMovementSuppress, WeaponCategory, WeaponSelectContext, compute_combat_movement,
    select_best_weapon, weapon_combat_spec,
};
use crate::bots::lifecycle::{BotClass, BotMatchPhase, BotVitalInput, BotVitalState};
use crate::bots::locomotion::{BotLocomotionObservation, StuckRecoveryAction, look_angles_to};
use crate::bots::mg42::Mg42Control;
use crate::bots::objectives::ObjectiveDirectiveKind;
use crate::bots::path::PathFilter;
use crate::bots::perception::{BotPosture, evaluate_hazard_avoidance};
use crate::bots::runtime::observation::{BotPlayerObservation, BotStepAction, BotWorldContext};
use crate::bots::runtime::vfs_load::{direct_fallback_path, directive_target_pos};
use crate::bots::runtime::{
    BOARD_MIN_GOAL_DIST, BotRuntime, FOOT_DIRECT_PATH_DIST, PROACTIVE_WALL_PROBE_INTERVAL_MS,
    WALL_DETOUR_INTERVAL_MS,
};
use crate::bots::scheduler::PathQueryRequest;
use crate::bots::squad::{SustainNeed, VoiceMacro, select_sustain_pickup};
use crate::bots::vehicles::{
    AntiArmorDecision, evaluate_infantry_vs_vehicle, find_vehicle_repair_directive,
    select_vehicle_to_board, select_waiting_ride,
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
        let mut extra_cmds: Vec<String> = Vec::new();

        let hazard_avoid = evaluate_hazard_avoidance(obs.origin, ctx.hazards);

        let best_target = self
            .brains
            .get(&slot)
            .and_then(|b| b.perception.best_target());
        let class_action = if obs.alive {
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
        let board_decision =
            if obs.alive && !ctx.vehicles.is_empty() && self.mg42.job_gun(slot).is_none() {
                select_vehicle_to_board(obs.origin, agent_team, agent_class, ctx.vehicles, 900.0)
                    .filter(|b| {
                        bailed_vehicle != Some(b.vehicle_entity)
                            && (goal_far || b.role == SeatRole::Gunner)
                    })
            } else {
                None
            };
        // A crewed vehicle stopped right here with free seats is waiting for riders (#180): take
        // it even for a medium trip. The tactical pass doesn't plan this, so the foot step walks
        // to it itself.
        let waiting_ride = if obs.alive
            && board_decision.is_none()
            && !ctx.vehicles.is_empty()
            && self.mg42.job_gun(slot).is_none()
            && let Some(goal) = travel_goal
        {
            select_waiting_ride(obs.origin, agent_team, goal, ctx.vehicles, bailed_vehicle)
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
        let mut class_weapon_override: Option<u8> = None;
        let mut class_crouch = false;
        let mut class_prone = false;
        let mut class_attack = false;
        let mut class_activate = false;
        let mut class_aim_override: Option<Vec3> = None;
        let mut disable_rifle_nade = false;
        let mut hold_fire_stealth = false;

        if let Some(avoid) = hazard_avoid {
            goal_override = Some(avoid.safe_point);
            foot_owned_goal = true;
            direct_goal = true;
            urgent = avoid.should_sprint;
            class_crouch = avoid.should_crouch;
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
                    disable_rifle_nade: drn,
                } => {
                    goal_override = Some(target_pos);
                    foot_owned_goal = true;
                    class_weapon_override = Some(weapon_id);
                    class_crouch = crouch;
                    class_prone = prone;
                    class_attack = attack;
                    class_activate = activate;
                    class_aim_override = aim_override;
                    disable_rifle_nade = drn;
                    urgent = true;
                }
                ClassAction::RetreatAndGuard {
                    safe_pos,
                    watch_pos,
                    disable_rifle_nade: drn,
                } => {
                    goal_override = Some(safe_pos);
                    foot_owned_goal = true;
                    class_aim_override = Some(watch_pos);
                    disable_rifle_nade = drn;
                    urgent = true;
                }
                ClassAction::ActivateAdrenaline => {
                    class_weapon_override = Some(WP_MEDIC_ADRENALINE as u8);
                    class_attack = true;
                    urgent = true;
                }
                ClassAction::DetonateSatchel => {
                    class_weapon_override = Some(WP_SATCHEL_DET as u8);
                    class_attack = true;
                }
                ClassAction::UndeployAndStand => {
                    class_activate = true;
                }
                ClassAction::HoldFireStealth => {
                    hold_fire_stealth = true;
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
                    class_activate = true;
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
                    class_activate = true;
                }
            } else if let Some(pk) = pickup_sel {
                goal_override = Some(pk.target_pos);
                foot_owned_goal = true;
            } else if let Some(ft_dir) = fireteam_dir {
                goal_override = Some(ft_dir.target_pos);
                foot_owned_goal = true;
                urgent = ft_dir.urgent_sprint;
            } else if let Some(t_goal) = territory_goal {
                goal_override = Some(t_goal);
            } else if let Some(o_goal) = objective_goal {
                goal_override = Some(o_goal);
            } else if let Some(c_dec) = classic_decision {
                goal_override = Some(c_dec.target_pos);
                if matches!(
                    c_dec.action,
                    ClassicActionKind::ActivateSwitch
                        | ClassicActionKind::MountEmplacement
                        | ClassicActionKind::MountVehicleTurret
                ) && obs.origin.distance(c_dec.target_pos) <= 96.0
                {
                    class_activate = true;
                }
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

        // Stationary close-range class work (constructing / repairing with pliers, arming or
        // defusing dynamite, reviving): hold position so the bot does not keep walking into the
        // constructible or trigger stuck-recovery jump/strafe and `/kill` during a 15-30s build.
        let stationary_work = class_attack && class_aim_override.is_some();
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

        // Vehicles and thin walls (garages, sandbag lines, HQ revetments) are invisible to the
        // coarse static navmesh: steer round them proactively before walking into them and piling
        // up (skip the hull we intend to board/repair).
        if !stationary_work
            && obs.alive
            && !self.try_vehicle_detour(slot, obs, ctx, true, ignore_vehicle)
        {
            self.try_proactive_wall_detour(slot, obs, ctx);
        }

        let obstacles = self.collect_local_obstacles(slot, obs, player_by_slot, ctx.players);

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

        // When no class action is overriding the weapon and the bot is left holding a utility
        // tool (e.g. binoculars, ammo pack, medkit, pliers after finishing its job), switch back
        // to a combat weapon so it doesn't wander unarmed.
        let default_weapon = if let Some(wp) = class_weapon_override {
            wp
        } else if weapon_combat_spec(obs.weapon).category == WeaponCategory::Utility {
            let inventory = obs.owned_weapons_ammo();
            let idle_ctx = WeaponSelectContext {
                target_distance: 512.0,
                target_is_vehicle: false,
                target_is_shielded: false,
                water_level: obs.water_level,
                current_weapon: obs.weapon,
                in_mid_duel: false,
                disable_rifle_nade: true,
                is_deployed_heavy: obs.deployed_heavy,
            };
            select_best_weapon(&inventory, &idle_ctx).unwrap_or(obs.weapon)
        } else {
            obs.weapon
        };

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
            is_crouched: obs.posture == BotPosture::Crouched,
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
            StuckRecoveryAction::JumpAndStrafe { .. } if !stationary_work => {
                self.scheduler
                    .record_stuck_event(ctx.tick, now_u64, slot, obs.origin, 1);
                // Jump-strafing nudges the bot past the progress epsilon, which restarts stall
                // detection before the repath tier: a bot pushing into a wall never escalates.
                self.try_wall_detour(slot, obs, ctx, ignore_vehicle);
            }
            StuckRecoveryAction::Repath if !stationary_work => {
                self.scheduler
                    .record_stuck_event(ctx.tick, now_u64, slot, obs.origin, 2);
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

        if !obs.alive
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

        let mg42_mounted = EntityFlags::from_bits_truncate(obs.ps.e_flags as u32)
            .contains(EntityFlags::MG42_ACTIVE);

        // 6b. Native MG42 gunner job (R4): straight final approach to the mount spot, then aim
        //     at the gun and tap `+activate`.
        if !mg42_mounted
            && let Some(control) = self.mg42.step_unmounted(
                slot,
                obs,
                best_target.as_ref(),
                ctx.mg42_emplacements,
                ctx.level_time_ms,
            )
        {
            let eye = obs.origin + Vec3::new(0.0, 0.0, obs.posture.eye_height());
            let cmd = &mut tick_out.cmd;
            cmd.buttons &= !(buttons::BUTTON_ATTACK | buttons::BUTTON_ACTIVATE);
            cmd.wbuttons &= !buttons::WBUTTON_PRONE;
            cmd.up_move = 0;
            cmd.right_move = 0;
            match control {
                Mg42Control::Approach { target } => {
                    let (_, yaw) = look_angles_to(eye, target);
                    cmd.set_view_angles(
                        -obs.delta_angles.x,
                        yaw - obs.delta_angles.y,
                        -obs.delta_angles.z,
                    );
                    let dist =
                        Vec3::new(target.x - obs.origin.x, target.y - obs.origin.y, 0.0).length();
                    cmd.forward_move = if dist > 96.0 { 127 } else { 64 };
                }
                Mg42Control::Mount { aim, press } => {
                    let (pitch, yaw) = look_angles_to(eye, aim);
                    cmd.set_view_angles(
                        pitch - obs.delta_angles.x,
                        yaw - obs.delta_angles.y,
                        -obs.delta_angles.z,
                    );
                    cmd.forward_move = 0;
                    if press {
                        cmd.buttons |= buttons::BUTTON_ACTIVATE;
                    }
                }
            }
            return Some(BotStepAction {
                slot_idx: slot,
                cmd: tick_out.cmd,
                client_commands: tick_out.client_commands,
            });
        }

        // 7. Static MG42 emplacement controller (#162) when mounted.
        if mg42_mounted {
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
            // Native guns (R4): real arc, damage state, and idle / overheat / reassignment
            // dismounts.
            let native = self.mg42.step_mounted(
                slot,
                obs,
                agent_team,
                !visible_enemies.is_empty(),
                ctx.mg42_emplacements,
                ctx.level_time_ms,
            );
            let emp_in = EmplacementStepInput {
                gunner_pos: obs.origin + Vec3::new(0.0, 0.0, obs.posture.eye_height()),
                dt_ms: ctx.dt_ms,
                barrel_heat: obs.weapon_heat_frac,
                intact: native.intact,
                health_fraction: (obs.health as f32 / obs.max_health.max(1) as f32).clamp(0.0, 1.0),
                visible_enemies: &visible_enemies,
                incoming_damage_dir: None,
            };
            let brain = self.brains.entry(slot).or_default();
            if let Some(arc) = native.arc {
                brain.emplacement.arc = arc;
            }
            let emp_out = brain.emplacement.step(&emp_in);
            tick_out.cmd.set_view_angles(
                emp_out.aim_angles_deg[0] - obs.delta_angles.x,
                emp_out.aim_angles_deg[1] - obs.delta_angles.y,
                -obs.delta_angles.z,
            );
            if emp_out.fire {
                tick_out.cmd.buttons |= buttons::BUTTON_ATTACK;
            }
            if emp_out.dismount {
                self.mg42.note_controller_dismount(slot);
                tick_out.cmd.buttons |= buttons::BUTTON_ACTIVATE;
            }
            if native.press_dismount {
                tick_out.cmd.buttons &= !buttons::BUTTON_ATTACK;
                tick_out.cmd.buttons |= buttons::BUTTON_ACTIVATE;
            }
            return Some(BotStepAction {
                slot_idx: slot,
                cmd: tick_out.cmd,
                client_commands: tick_out.client_commands,
            });
        }

        if class_crouch {
            tick_out.cmd.up_move = -127;
        }
        if class_prone {
            tick_out.cmd.wbuttons |= buttons::WBUTTON_PRONE;
        }
        if class_activate {
            tick_out.cmd.buttons |= buttons::BUTTON_ACTIVATE;
        }
        if let Some(wp) = class_weapon_override {
            tick_out.cmd.weapon = wp;
        }

        if let Some(aim_pos) = class_aim_override {
            let eye = obs.origin + Vec3::new(0.0, 0.0, obs.posture.eye_height());
            let (pitch, yaw) = look_angles_to(eye, aim_pos);
            tick_out.cmd.set_view_angles(
                pitch - obs.delta_angles.x,
                yaw - obs.delta_angles.y,
                -obs.delta_angles.z,
            );
            if class_attack {
                tick_out.cmd.buttons |= buttons::BUTTON_ATTACK;
                tick_out.cmd.forward_move = 0;
                tick_out.cmd.right_move = 0;
                tick_out.cmd.buttons &= !buttons::BUTTON_SPRINT;
            }
        } else if !hold_fire_stealth && let Some(mut target) = best_target {
            let mut engage_target = true;
            let mut forced_anti_armor_weapon: Option<u8> = None;
            if target.is_vehicle
                && let Some(enemy_veh) = ctx
                    .vehicles
                    .iter()
                    .find(|v| v.entity_num == target.entity_id)
            {
                let owned_ids = obs.usable_anti_armor_weapon_ids(ctx.level_time_ms);
                match evaluate_infantry_vs_vehicle(obs.origin, agent_class, &owned_ids, enemy_veh) {
                    AntiArmorDecision::EngageHull { weapon, aim_point } => {
                        let wp = weapon as u8;
                        tick_out.cmd.weapon = wp;
                        if enemy_veh.is_armored_against_small_arms() {
                            forced_anti_armor_weapon = Some(wp);
                        }
                        target.last_known_pos = aim_point - Vec3::new(0.0, 0.0, 48.0);
                    }
                    AntiArmorDecision::TargetExposedOccupant { aim_point, .. } => {
                        target.is_vehicle = false;
                        target.last_known_pos = aim_point - Vec3::new(0.0, 0.0, 30.0);
                    }
                    AntiArmorDecision::AvoidArmoredHull => {
                        engage_target = false;
                    }
                }
            }

            if engage_target {
                // Keep the anti-armor explosive / grenade chosen for an armored hull instead of
                // letting `select_best_weapon` overwrite it back to an SMG/rifle.
                if forced_anti_armor_weapon.is_none() {
                    // Prevent scoped-rifle vs `pm_forced_weapon_switches` unscope loops while
                    // moving fast (`pmove` forces unscope when speed > 127 u/s and not walking).
                    let moving_fast = obs.velocity.length() > 110.0;
                    let inventory: Vec<_> = obs
                        .owned_weapons_ammo()
                        .into_iter()
                        .filter(|item| {
                            !moving_fast
                                || weapon_combat_spec(item.weapon_id).category
                                    != WeaponCategory::ScopedRifle
                        })
                        .collect();
                    let in_flight_weapon = if (obs.ps.weaponstate == WeaponState::Dropping as i32
                        || obs.ps.weaponstate == WeaponState::DroppingToReload as i32)
                        && obs.ps.next_weapon > 0
                    {
                        obs.ps.next_weapon.clamp(0, 255) as u8
                    } else {
                        tick_out.cmd.weapon
                    };
                    let wp_ctx = WeaponSelectContext {
                        target_distance: target.distance,
                        target_is_vehicle: target.is_vehicle,
                        target_is_shielded: target.is_shielded,
                        water_level: obs.water_level,
                        current_weapon: in_flight_weapon,
                        in_mid_duel: target.currently_visible && target.distance < 800.0,
                        disable_rifle_nade,
                        is_deployed_heavy: obs.deployed_heavy,
                    };
                    if let Some(best_wp) = select_best_weapon(&inventory, &wp_ctx) {
                        tick_out.cmd.weapon = best_wp;
                    }
                }

                let friendly_positions: Vec<Vec3> = ctx
                    .players
                    .iter()
                    .filter(|p| p.slot_idx != slot && p.alive && p.team == agent_team)
                    .map(|p| p.origin)
                    .collect();
                let eye = obs.origin + Vec3::new(0.0, 0.0, obs.posture.eye_height());
                let aim_out = {
                    let brain = self.brains.entry(slot).or_default();
                    brain.aim.update(
                        ctx.level_time_ms,
                        ctx.dt_ms,
                        eye,
                        obs.view_angles,
                        obs.delta_angles,
                        tick_out.cmd.weapon,
                        obs.weapon_heat_frac,
                        obs.water_level,
                        &target,
                        difficulty,
                        &friendly_positions,
                        ctx.friendly_fire,
                    )
                };
                tick_out.cmd.angles = aim_out.quantized_cmd_angles;
                tick_out.cmd.buttons |= aim_out.buttons;
                tick_out.cmd.wbuttons |= aim_out.wbuttons;

                let suppress = CombatMovementSuppress {
                    reviving: matches!(class_action, ClassAction::MoveAndUse { .. }),
                    zoomed: obs.zoomed,
                    deployed_heavy: obs.deployed_heavy,
                    on_ladder: obs.on_ladder,
                    swimming: obs.water_level >= 2,
                    prone: obs.posture == BotPosture::Prone,
                };
                let cm = compute_combat_movement(
                    ctx.level_time_ms,
                    obs.health,
                    obs.reloading,
                    obs.sprint_time_ms,
                    target.distance,
                    difficulty,
                    suppress,
                );
                if target.currently_visible && hazard_avoid.is_none() {
                    if cm.right_move != 0 {
                        tick_out.cmd.right_move = cm.right_move;
                    }
                    if cm.retreat_to_cover {
                        tick_out.cmd.forward_move = cm.forward_move;
                    }
                    if cm.up_move != 0 {
                        tick_out.cmd.up_move = cm.up_move;
                    }
                    if cm.sprint {
                        tick_out.cmd.buttons |= buttons::BUTTON_SPRINT;
                    }
                }
            }
        } else if class_attack {
            tick_out.cmd.buttons |= buttons::BUTTON_ATTACK;
        }

        if obs.health > 0 && obs.health < (obs.max_health * 45) / 100 {
            let mut voice_cmds = HashMap::new();
            self.try_queue_voice_macro(
                slot,
                agent_team,
                active_bot_count,
                VoiceMacro::NeedMedic,
                ctx.level_time_ms,
                now_u64,
                false,
                &mut voice_cmds,
            );
            if let Some(cmds) = voice_cmds.remove(&slot) {
                tick_out.client_commands.extend(cmds);
            }
        } else if obs.ammo_fraction < 0.15 {
            let mut voice_cmds = HashMap::new();
            self.try_queue_voice_macro(
                slot,
                agent_team,
                active_bot_count,
                VoiceMacro::NeedAmmo,
                ctx.level_time_ms,
                now_u64,
                false,
                &mut voice_cmds,
            );
            if let Some(cmds) = voice_cmds.remove(&slot) {
                tick_out.client_commands.extend(cmds);
            }
        }

        Some(BotStepAction {
            slot_idx: slot,
            cmd: tick_out.cmd,
            client_commands: tick_out.client_commands,
        })
    }
}

impl BotRuntime {
    /// Lightweight lookahead probe before a bot actually stalls on a thin wall (HQ garage side
    /// wall, sandbag line, concrete revetment) that the coarse navmesh failed to carve out.
    fn try_proactive_wall_detour(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        ctx: &BotWorldContext<'_>,
    ) -> bool {
        let Some(brain) = self.brains.get_mut(&slot) else {
            return false;
        };
        if ctx
            .level_time_ms
            .saturating_sub(brain.last_proactive_wall_ms)
            < PROACTIVE_WALL_PROBE_INTERVAL_MS
            || ctx.level_time_ms.saturating_sub(brain.last_detour_ms) < WALL_DETOUR_INTERVAL_MS
        {
            return false;
        }
        brain.last_proactive_wall_ms = ctx.level_time_ms;
        let Some(agent) = self.manager.agent_mut(slot) else {
            return false;
        };
        let Some(points) = agent
            .locomotion
            .current_waypoint()
            .filter(|wp| wp.offmesh_link.is_none() && !wp.is_offmesh_exit)
            .and_then(|wp| find_wall_detour(ctx.world, obs.origin, wp.pos))
        else {
            return false;
        };
        if let Some(brain) = self.brains.get_mut(&slot) {
            brain.last_detour_ms = ctx.level_time_ms;
        }
        tracing::debug!(bot = slot, origin = ?obs.origin, ?points, "bot proactive wall detour");
        if let Some(agent) = self.manager.agent_mut(slot) {
            agent.locomotion.insert_detour(&points);
        }
        true
    }

    /// Splice a local wall-follow detour into a stuck bot's path when it is pinned against world
    /// geometry its path runs through (coarse navmesh cells swallow thin walls, so A* hands back
    /// the same path). Probes at most once per [`WALL_DETOUR_INTERVAL_MS`] per bot.
    fn try_wall_detour(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        ctx: &BotWorldContext<'_>,
        ignore_vehicle: Option<i32>,
    ) -> bool {
        if self.try_vehicle_detour(slot, obs, ctx, false, ignore_vehicle) {
            return true;
        }
        let Some(brain) = self.brains.get_mut(&slot) else {
            return false;
        };
        if ctx.level_time_ms.saturating_sub(brain.last_detour_ms) < WALL_DETOUR_INTERVAL_MS {
            return false;
        }
        brain.last_detour_ms = ctx.level_time_ms;
        let Some(agent) = self.manager.agent_mut(slot) else {
            return false;
        };
        let Some(points) = agent
            .locomotion
            .current_waypoint()
            .and_then(|wp| find_wall_detour(ctx.world, obs.origin, wp.pos))
        else {
            return false;
        };
        tracing::debug!(bot = slot, origin = ?obs.origin, ?points, "bot wall detour");
        agent.locomotion.insert_detour(&points);
        true
    }

    /// Route a foot bot around a vehicle hull blocking the way to its current waypoint (drivable
    /// vehicles are entities, so neither the navmesh nor world traces see them). Path waypoints
    /// that fall under a hull are skipped first. `proactive` probes only hulls close ahead, before
    /// the bot has walked into one. Rate-limited per bot by [`WALL_DETOUR_INTERVAL_MS`].
    fn try_vehicle_detour(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        ctx: &BotWorldContext<'_>,
        proactive: bool,
        ignore_vehicle: Option<i32>,
    ) -> bool {
        /// Hulls whose centre is farther than this from the bot are ignored.
        const SEARCH_RADIUS: f32 = 640.0;
        /// Proactive probing only reacts to hulls whose centre is this close.
        const PROACTIVE_RADIUS: f32 = 384.0;

        if ctx.vehicles.is_empty() {
            return false;
        }
        let radius = if proactive {
            PROACTIVE_RADIUS
        } else {
            SEARCH_RADIUS
        };
        let hulls: Vec<HullFootprint> = ctx
            .vehicles
            .iter()
            .filter(|v| {
                ignore_vehicle != Some(v.entity_num)
                    && v.move_state
                        .origin
                        .truncate()
                        .distance(obs.origin.truncate())
                        <= radius
            })
            .filter_map(|v| {
                HullFootprint::new(
                    v.move_state.origin,
                    v.move_state.hull_angles.y,
                    v.spec.hull_mins,
                    v.spec.hull_maxs,
                )
            })
            .collect();
        if hulls.is_empty() {
            return false;
        }
        let Some(agent) = self.manager.agent_mut(slot) else {
            return false;
        };
        let Some(wp) = agent.locomotion.current_waypoint() else {
            return false;
        };
        if !hulls.iter().any(|h| h.blocks_segment(obs.origin, wp.pos)) {
            return false;
        }
        let Some(brain) = self.brains.get_mut(&slot) else {
            return false;
        };
        if ctx.level_time_ms.saturating_sub(brain.last_detour_ms) < WALL_DETOUR_INTERVAL_MS {
            return false;
        }
        brain.last_detour_ms = ctx.level_time_ms;
        let Some(agent) = self.manager.agent_mut(slot) else {
            return false;
        };
        agent
            .locomotion
            .skip_waypoints_while(|wp| hulls.iter().any(|h| h.blocks_point(wp.pos)));
        let Some(points) = agent
            .locomotion
            .current_waypoint()
            .and_then(|wp| find_vehicle_detour(ctx.world, &hulls, obs.origin, wp.pos))
        else {
            return false;
        };
        tracing::debug!(bot = slot, origin = ?obs.origin, ?points, proactive, "bot vehicle detour");
        agent.locomotion.insert_detour(&points);
        true
    }
}
