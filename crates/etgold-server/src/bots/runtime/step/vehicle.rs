use etgold_net::{PlayerVehicleSeat, UserCmd, buttons};
use etgold_physics::{
    CollisionWorld, MASK_PLAYERSOLID, MASK_SOLID, MASK_WATER, SeatRole, shortest_deg_delta,
};
use glam::{Vec2, Vec3};

use crate::bots::path::BotTeam;
use crate::bots::runtime::BotRuntime;
use crate::bots::runtime::observation::{BotPlayerObservation, BotStepAction, BotWorldContext};
use crate::bots::runtime::vfs_load::directive_target_pos;
use crate::bots::scheduler::PathQueryRequest;
use crate::bots::vehicles::{
    BailoutReason, BotVehicleSnapshot, TRUCK_DISMOUNT_DIST, TRUCK_PICKUP_RADIUS,
    VEHICLE_IMMOBILIZED_PROGRESS_EPS, VehicleDriveContext, WAITING_RIDE_MIN_GOAL_DIST,
    compute_tank_cannon_aim, compute_tank_top_mg_aim, should_bail_out,
    step_vehicle_driver_with_context, vehicle_path_filter_for_spec,
};

/// How long (ms) a bot avoids re-boarding a vehicle it just bailed out of.
const BAILED_VEHICLE_REBOARD_COOLDOWN_MS: i32 = 30_000;

/// How long (ms) a Transport Truck drop-off signal remains active for seated passengers.
const PASSENGER_DISMOUNT_SIGNAL_MS: i32 = 4_000;

/// Surface normal Z threshold below which a chassis-height whisker hit counts as a solid wall
/// rather than a climbable terrain ramp.
const WALL_WHISKER_NORMAL_Z: f32 = 0.72;

impl BotRuntime {
    pub(super) fn step_seated_vehicle_bot(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        seat: PlayerVehicleSeat,
        vehicle: &BotVehicleSnapshot,
        ctx: &BotWorldContext<'_>,
    ) -> BotStepAction {
        let difficulty = self.manager.config.difficulty;
        self.release_vehicle_seat_reservation(slot);
        let spec = &vehicle.spec;
        let seat_spec = spec.seats.get(usize::from(seat.seat_index));
        let role = seat_spec.map(|s| s.role);
        let is_driver_seat = matches!(role, Some(SeatRole::Driver | SeatRole::DriverGunner));

        let (just_boarded, best_target, bailout_reason) = {
            let brain = self.brains.entry(slot).or_default();
            // Per-vehicle timers must not carry over from a previous ride: a stale immobilized
            // timer bails the bot out on the very frame it boards, while `+activate` is still held.
            let boarded = brain.last_vehicle_seat != Some(seat);
            if boarded {
                brain.last_vehicle_seat = Some(seat);
                brain.immobilized_ms = 0;
                brain.prev_vehicle_pos = None;
                brain.last_vehicle_holding = false;
                brain.last_vehicle_reversing = false;
                brain.foot_goal_ms = i32::MIN / 2;
                brain.vehicle_driver.reset();
            }
            let veh_pos = vehicle.move_state.origin;
            if is_driver_seat && brain.last_vehicle_holding {
                // Intentional standoff or passenger pickup hold must never bail out a healthy hull.
                brain.immobilized_ms = 0;
                brain.prev_vehicle_pos = Some(veh_pos);
            } else if let Some(anchor) = brain.prev_vehicle_pos {
                let progress_eps = if is_driver_seat && brain.last_vehicle_reversing {
                    // Backing away 100u from a wall during unstuck is not forward progress: don't
                    // let Roomba wall-ramming keep resetting the 5-second bailout timer.
                    VEHICLE_IMMOBILIZED_PROGRESS_EPS * 2.5
                } else {
                    VEHICLE_IMMOBILIZED_PROGRESS_EPS
                };
                if anchor.distance_squared(veh_pos) < progress_eps * progress_eps {
                    brain.immobilized_ms = brain.immobilized_ms.saturating_add(ctx.dt_ms);
                } else {
                    brain.immobilized_ms = 0;
                    brain.prev_vehicle_pos = Some(veh_pos);
                }
            } else {
                brain.prev_vehicle_pos = Some(veh_pos);
            }
            let target = brain.perception.best_target();
            // A gunner in a crewed vehicle stays on the mounted gun when the driver (human or bot)
            // stops to shell a position, while still bailing on critical damage, flip, or ordnance.
            let has_driver = vehicle.seats.first().copied().flatten().is_some();
            let immob_ms = if role == Some(SeatRole::Gunner) && has_driver {
                0
            } else {
                brain.immobilized_ms
            };
            // A driver that made no progress for several windows (orbiting, unreachable goal, or
            // repeated stalls) gives up on the vehicle and continues on foot (#179).
            let mut bail = should_bail_out(vehicle, immob_ms);
            if bail.is_none() && is_driver_seat && brain.vehicle_driver.abandon_requested() {
                bail = Some(BailoutReason::ImmobilizedOrFlipped);
            }
            (boarded, target, bail)
        };

        // Drop any pre-boarding infantry path immediately upon entering the driver seat so the
        // vehicle never follows the foot approach path to its own hull.
        if just_boarded
            && is_driver_seat
            && let Some(agent) = self.manager.agent_mut(slot)
        {
            agent.locomotion.clear_path();
        }

        if bailout_reason.is_some() {
            let mut cmd = UserCmd {
                server_time: ctx.level_time_ms,
                weapon: obs.weapon,
                ..UserCmd::default()
            };
            // The host exits on a fresh `+activate` press: pulse it (an edge every 200 ms) rather
            // than holding it, or a bail that starts with the button already down never exits.
            if (ctx.level_time_ms / 100) & 1 == 0 {
                cmd.buttons |= buttons::BUTTON_ACTIVATE;
            }
            if let Some(brain) = self.brains.get_mut(&slot) {
                brain.bailed_vehicle = Some((
                    vehicle.entity_num,
                    ctx.level_time_ms
                        .saturating_add(BAILED_VEHICLE_REBOARD_COOLDOWN_MS),
                ));
            }
            cmd.set_view_angles(
                obs.view_angles.x - obs.delta_angles.x,
                obs.view_angles.y - obs.delta_angles.y,
                -obs.delta_angles.z,
            );
            return BotStepAction {
                slot_idx: slot,
                cmd,
                client_commands: Vec::new(),
            };
        }

        let final_goal = self
            .brains
            .get(&slot)
            .and_then(|b| {
                b.territory_assignment
                    .as_ref()
                    .map(|a| directive_target_pos(&a.directive))
                    .or_else(|| {
                        b.objective_assignment
                            .as_ref()
                            .map(|a| a.directive.target_pos())
                    })
                    .or_else(|| b.classic_decision.map(|d| d.target_pos))
            })
            .or_else(|| self.manager.agent(slot).and_then(|a| a.goal))
            .unwrap_or(vehicle.move_state.origin);

        match role {
            Some(SeatRole::Driver | SeatRole::DriverGunner) => {
                let veh_origin = vehicle.move_state.origin;
                let fwd_speed = vehicle.move_state.forward_speed();
                let reach = ((spec.hull_maxs.x - spec.hull_mins.x) * 0.5).clamp(64.0, 160.0);
                let lookahead = (fwd_speed.abs() * 0.55).clamp(reach * 1.15, 380.0);
                let preview = (fwd_speed.abs() * 1.1).clamp(360.0, 720.0);

                let (next_wp, upcoming_corner, awaiting_path, continue_partial, shoreline_landed) =
                    if let Some(agent) = self.manager.agent_mut(slot) {
                        if let Some(is_partial) = agent.locomotion.path().map(|p| p.partial) {
                            let need_cont = agent
                                .locomotion
                                .take_partial_continuation(ctx.level_time_ms);
                            if agent
                                .locomotion
                                .advance_vehicle_waypoints(veh_origin, reach)
                            {
                                // Reached the end of a partial path before the real goal: request
                                // the next leg instead of parking forever at a riverbank/stub.
                                // Pure watercraft cannot climb onto dry land, so completing a
                                // non-partial water route (snapped to the closest shoreline poly)
                                // triggers an amphibious beaching dismount.
                                let far_from_goal =
                                    veh_origin.truncate().distance(final_goal.truncate()) > reach;
                                let landed = spec.class.is_watercraft_only() && !is_partial;
                                let wait =
                                    !landed && is_partial && far_from_goal && ctx.navmesh.is_some();
                                (veh_origin, None, wait, wait || need_cont, landed)
                            } else if let Some((pt, corner)) = agent
                                .locomotion
                                .vehicle_lookahead_and_corner(veh_origin, lookahead, preview)
                            {
                                (pt, corner, false, need_cont, false)
                            } else {
                                (veh_origin, None, ctx.navmesh.is_some(), need_cont, false)
                            }
                        } else if ctx.navmesh.is_some() {
                            (veh_origin, None, true, false, false)
                        } else {
                            (final_goal, None, false, false, false)
                        }
                    } else if ctx.navmesh.is_some() {
                        (veh_origin, None, true, false, false)
                    } else {
                        (final_goal, None, false, false, false)
                    };

                // Pure watercraft completed its coastal route to the landing beach nearest the
                // inland objective: signal passengers to disembark and exit to advance on foot.
                if shoreline_landed {
                    self.vehicle_dismount_until_ms.insert(
                        vehicle.entity_num,
                        ctx.level_time_ms
                            .saturating_add(PASSENGER_DISMOUNT_SIGNAL_MS),
                    );
                    if let Some(agent) = self.manager.agent_mut(slot) {
                        agent.locomotion.clear_path();
                    }
                    let mut cmd = UserCmd {
                        server_time: ctx.level_time_ms,
                        weapon: obs.weapon,
                        up_move: -127,
                        ..UserCmd::default()
                    };
                    if (ctx.level_time_ms / 100) & 1 == 0 {
                        cmd.buttons |= buttons::BUTTON_ACTIVATE;
                    }
                    if let Some(brain) = self.brains.get_mut(&slot) {
                        brain.bailed_vehicle = Some((
                            vehicle.entity_num,
                            ctx.level_time_ms
                                .saturating_add(BAILED_VEHICLE_REBOARD_COOLDOWN_MS),
                        ));
                    }
                    cmd.set_view_angles(
                        obs.view_angles.x - obs.delta_angles.x,
                        obs.view_angles.y - obs.delta_angles.y,
                        -obs.delta_angles.z,
                    );
                    return BotStepAction {
                        slot_idx: slot,
                        cmd,
                        client_commands: Vec::new(),
                    };
                }

                // When awaiting a vehicle route (or approaching the end of a partial leg) on a
                // navmesh map, immediately enqueue a path query from the hull's exact origin
                // instead of waiting for the next 4 Hz tactical pass.
                if (awaiting_path || continue_partial)
                    && ctx.navmesh.is_some()
                    && veh_origin.truncate().distance(final_goal.truncate()) > reach
                {
                    if let Some(agent) = self.manager.agent_mut(slot) {
                        agent.goal = Some(final_goal);
                    }
                    self.scheduler.enqueue_path_query(PathQueryRequest {
                        client_num: slot,
                        start: veh_origin,
                        goal: final_goal,
                        filter: vehicle_path_filter_for_spec(obs.team, spec),
                        goal_id: None,
                    });
                }

                let hull_reach = spec.hull_maxs.length().max(spec.hull_mins.length());
                let ally_scan_radius = TRUCK_PICKUP_RADIUS + hull_reach;
                let driver_dir_xy = (final_goal - veh_origin).truncate().normalize_or_zero();
                let nearby_allies: Vec<(Vec3, Vec3)> = ctx
                    .players
                    .iter()
                    .filter(|p| {
                        if p.slot_idx == slot
                            || !p.alive
                            || p.team != obs.team
                            || p.seat.is_some()
                            || p.origin.distance(veh_origin) > ally_scan_radius
                        {
                            return false;
                        }
                        if !p.is_bot {
                            return true;
                        }
                        if self.mg42.job_gun(p.slot_idx).is_some() {
                            return false;
                        }
                        let Some(ally_brain) = self.brains.get(&p.slot_idx) else {
                            return false;
                        };
                        if ally_brain.bailed_vehicle.is_some_and(|(ent, until)| {
                            ent == vehicle.entity_num && ctx.level_time_ms < until
                        }) {
                            return false;
                        }
                        // Only pause for bot teammates whose objective is far away and roughly
                        // along the driver's travel direction (never stop for defenders, short
                        // errands, or bots heading the opposite way).
                        let Some(ally_goal) = ally_brain
                            .territory_assignment
                            .as_ref()
                            .map(|a| directive_target_pos(&a.directive))
                            .or_else(|| {
                                ally_brain
                                    .objective_assignment
                                    .as_ref()
                                    .map(|a| a.directive.target_pos())
                            })
                            .or_else(|| ally_brain.classic_decision.map(|d| d.target_pos))
                        else {
                            return false;
                        };
                        if ally_goal.distance(p.origin) < WAITING_RIDE_MIN_GOAL_DIST {
                            return false;
                        }
                        let ally_dir_xy = (ally_goal - p.origin).truncate().normalize_or_zero();
                        driver_dir_xy == Vec2::ZERO
                            || ally_dir_xy == Vec2::ZERO
                            || driver_dir_xy.dot(ally_dir_xy) >= 0.35
                    })
                    .map(|p| (p.origin, p.velocity))
                    .collect();

                let (desired_aim, fire_cannon) = if role == Some(SeatRole::DriverGunner)
                    && let Some(target) = best_target.filter(|t| t.currently_visible)
                {
                    let sol = compute_tank_cannon_aim(
                        vehicle,
                        target.last_known_pos + Vec3::new(0.0, 0.0, 24.0),
                        target.velocity,
                        target.is_vehicle,
                        difficulty,
                    );
                    (sol.aim_angles_deg, sol.should_fire)
                } else {
                    (Vec3::new(0.0, vehicle.move_state.hull_angles.y, 0.0), false)
                };

                let mut drive_ctx = if awaiting_path {
                    VehicleDriveContext {
                        awaiting_path: true,
                        ..VehicleDriveContext::default()
                    }
                } else {
                    probe_vehicle_surroundings(vehicle, next_wp, ctx, slot, obs.team)
                };
                drive_ctx.upcoming_corner = upcoming_corner;

                let brain = self.brains.entry(slot).or_default();
                let mut drive = step_vehicle_driver_with_context(
                    &mut brain.vehicle_driver,
                    vehicle,
                    ctx.level_time_ms,
                    ctx.dt_ms,
                    next_wp,
                    final_goal,
                    best_target.is_some_and(|t| t.currently_visible),
                    &nearby_allies,
                    desired_aim,
                    fire_cannon,
                    drive_ctx,
                );
                // Intentional holds (Tank standoff, Truck pickup pause) pause the immobilization
                // timer, while waiting on an unreachable path or truck drop-off still allows exit.
                brain.last_vehicle_holding =
                    drive.holding_position && !awaiting_path && !drive.dismount_passengers;
                brain.last_vehicle_reversing = drive.reversing_unstuck;

                if drive.dismount_passengers {
                    self.vehicle_dismount_until_ms.insert(
                        vehicle.entity_num,
                        ctx.level_time_ms
                            .saturating_add(PASSENGER_DISMOUNT_SIGNAL_MS),
                    );
                }

                if drive.replan_requested {
                    tracing::debug!(
                        slot,
                        vehicle = vehicle.entity_num,
                        strikes = brain.vehicle_driver.no_progress_strikes(),
                        water_ahead = drive_ctx.water_ahead,
                        "bot driver replanning vehicle route"
                    );
                    if let Some(agent) = self.manager.agent_mut(slot) {
                        agent.locomotion.clear_path();
                    }
                    if ctx.navmesh.is_some() {
                        self.scheduler.enqueue_path_query(PathQueryRequest {
                            client_num: slot,
                            start: veh_origin,
                            goal: final_goal,
                            filter: vehicle_path_filter_for_spec(obs.team, spec),
                            goal_id: None,
                        });
                    }
                }
                drive.cmd.set_view_angles(
                    desired_aim.x - obs.delta_angles.x,
                    desired_aim.y - obs.delta_angles.y,
                    -obs.delta_angles.z,
                );
                BotStepAction {
                    slot_idx: slot,
                    cmd: drive.cmd,
                    client_commands: Vec::new(),
                }
            }
            Some(SeatRole::Gunner) => {
                let mut cmd = UserCmd {
                    server_time: ctx.level_time_ms,
                    weapon: obs.weapon,
                    ..UserCmd::default()
                };
                if let Some(target) = best_target.filter(|t| t.currently_visible) {
                    let brain = self.brains.entry(slot).or_default();
                    let sol = compute_tank_top_mg_aim(
                        vehicle,
                        target.last_known_pos + Vec3::new(0.0, 0.0, target.posture.torso_height()),
                        target.velocity,
                        &mut brain.top_mg_cooling,
                    );
                    cmd.set_view_angles(
                        sol.aim_angles_deg.x - obs.delta_angles.x,
                        sol.aim_angles_deg.y - obs.delta_angles.y,
                        -obs.delta_angles.z,
                    );
                    if sol.should_fire {
                        cmd.buttons |= buttons::BUTTON_ATTACK;
                    }
                } else {
                    let idle_yaw = if spec.top_mg_attached_to_turret() {
                        vehicle.move_state.turret_yaw
                    } else {
                        vehicle.move_state.hull_angles.y
                    };
                    cmd.set_view_angles(
                        -obs.delta_angles.x,
                        idle_yaw - obs.delta_angles.y,
                        -obs.delta_angles.z,
                    );
                }
                BotStepAction {
                    slot_idx: slot,
                    cmd,
                    client_commands: Vec::new(),
                }
            }
            Some(SeatRole::Passenger) | None => {
                let mut cmd = UserCmd {
                    server_time: ctx.level_time_ms,
                    weapon: obs.weapon,
                    ..UserCmd::default()
                };
                let can_fire_personal = seat_spec.is_some_and(|s| s.can_fire_personal_weapon);
                let dist_to_goal = vehicle.move_state.origin.distance(final_goal);
                let driver_dismounting = self
                    .vehicle_dismount_until_ms
                    .get(&vehicle.entity_num)
                    .is_some_and(|&until| ctx.level_time_ms < until);
                let driver_missing = vehicle.seats.first().copied().flatten().is_none();
                let wants_dismount = vehicle.move_state.velocity.length() < 80.0
                    && (driver_dismounting
                        || driver_missing
                        || dist_to_goal <= TRUCK_DISMOUNT_DIST);
                if wants_dismount {
                    // Pulse `+activate` so the host's rising-edge exit check always triggers.
                    if (ctx.level_time_ms / 100) & 1 == 0 {
                        cmd.buttons |= buttons::BUTTON_ACTIVATE;
                    }
                    cmd.set_view_angles(
                        obs.view_angles.x - obs.delta_angles.x,
                        obs.view_angles.y - obs.delta_angles.y,
                        -obs.delta_angles.z,
                    );
                } else if can_fire_personal
                    && let Some(target) = best_target.filter(|t| t.currently_visible)
                {
                    let eye = obs.origin + Vec3::new(0.0, 0.0, obs.posture.eye_height());
                    let brain = self.brains.entry(slot).or_default();
                    let aim = brain.aim.update(
                        ctx.level_time_ms,
                        ctx.dt_ms,
                        eye,
                        obs.view_angles,
                        obs.delta_angles,
                        obs.weapon,
                        obs.weapon_heat_frac,
                        obs.water_level,
                        &target,
                        difficulty,
                        &[],
                        ctx.friendly_fire,
                    );
                    cmd.angles = aim.quantized_cmd_angles;
                    cmd.buttons |= aim.buttons;
                } else {
                    if let Some(brain) = self.brains.get_mut(&slot) {
                        brain.aim.sync_angles(obs.view_angles);
                    }
                    cmd.set_view_angles(
                        obs.view_angles.x - obs.delta_angles.x,
                        obs.view_angles.y - obs.delta_angles.y,
                        -obs.delta_angles.z,
                    );
                }
                BotStepAction {
                    slot_idx: slot,
                    cmd,
                    client_commands: Vec::new(),
                }
            }
        }
    }
}

/// Samples chassis-height wall whiskers, nearby vehicles, friendly infantry, rear clearance, and
/// unbridged water ahead to build a [`VehicleDriveContext`] for smooth obstacle avoidance.
fn probe_vehicle_surroundings(
    vehicle: &BotVehicleSnapshot,
    next_wp: Vec3,
    ctx: &BotWorldContext<'_>,
    driver_slot: usize,
    driver_team: BotTeam,
) -> VehicleDriveContext {
    let spec = &vehicle.spec;
    let origin = vehicle.move_state.origin;
    let hull_yaw = vehicle.move_state.hull_angles.y;
    let (sy, cy) = hull_yaw.to_radians().sin_cos();
    let fwd2 = Vec2::new(cy, sy);
    let left2 = Vec2::new(-sy, cy);
    let fwd_speed = vehicle.move_state.forward_speed();

    let half_len = ((spec.hull_maxs.x - spec.hull_mins.x) * 0.5).max(48.0);
    let half_w = ((spec.hull_maxs.y - spec.hull_mins.y) * 0.5).max(24.0);
    let probe_z = origin.z + spec.ground_clearance.max(12.0) + 28.0;
    let probe_start = Vec3::new(origin.x, origin.y, probe_z);
    // Two overlapping sweeps cover both front corners. A single narrow centre sweep
    // misses trunks between it and the angled probes, especially at cruising speed.
    let lane = half_w * 0.5;
    let probe_half = Vec3::new(lane + 4.0, lane + 4.0, 14.0);
    let speed = fwd_speed.max(0.0);
    let braking = speed * speed / (2.0 * (spec.brake_decel * 0.7).max(120.0));
    let look_dist = half_len + (140.0 + speed * 0.2 + braking).min(720.0);
    let side_dist = look_dist * 0.85;

    let trace_dir = |yaw_offset_deg: f32, dist: f32, offset: f32| -> f32 {
        let (s, c) = (hull_yaw + yaw_offset_deg).to_radians().sin_cos();
        let start = probe_start + (left2 * offset).extend(0.0);
        let dir = Vec2::new(c, s);
        let normal = vehicle.move_state.ground_normal;
        let grade = (-normal.truncate().dot(dir) / normal.z.max(0.5)).clamp(-0.35, 0.35);
        let end = start + dir.extend(grade) * dist;
        let tr = ctx.world.trace_world_and_entities(
            start,
            end,
            -probe_half,
            probe_half,
            vehicle.entity_num,
            MASK_PLAYERSOLID,
            false,
        );
        if tr.all_solid || tr.start_solid {
            return 0.0;
        }
        if tr.fraction < 1.0 && tr.plane_normal.z < WALL_WHISKER_NORMAL_Z {
            tr.fraction
        } else {
            1.0
        }
    };

    let front_left = trace_dir(0.0, look_dist, lane);
    let front_right = trace_dir(0.0, look_dist, -lane);
    let center_clear = front_left.min(front_right);
    let left_clear = trace_dir(24.0, side_dist, lane);
    let right_clear = trace_dir(-24.0, side_dist, -lane);
    let rear_dist = half_len + 84.0;
    let rear_clear = trace_dir(180.0, rear_dist, lane).min(trace_dir(180.0, rear_dist, -lane));
    let mut obstacle_turn = 0;

    let mut steer_bias = 0.0_f32;
    let mut speed_cap: Option<f32> = None;

    if left_clear < 1.0 {
        steer_bias += (1.0 - left_clear) * 0.95;
    }
    if right_clear < 1.0 {
        steer_bias -= (1.0 - right_clear) * 0.95;
    }
    if center_clear < 1.0 {
        let hit_dist = center_clear * look_dist;
        let gap = (hit_dist - half_len).max(0.0);
        let cap = if gap < 44.0 {
            0.0
        } else {
            (gap * 1.45).max(70.0)
        };
        speed_cap = Some(speed_cap.map_or(cap, |prev| prev.min(cap)));
        // Prefer the clearer escape, breaking ties away from the obstructed corner.
        obstacle_turn = if left_clear > right_clear + 0.05
            || ((left_clear - right_clear).abs() <= 0.05 && front_right < front_left)
        {
            -1
        } else {
            1
        };
        steer_bias += f32::from(obstacle_turn) * (1.0 - center_clear) * 1.1;
    }

    // Dynamic vehicle-to-vehicle avoidance (prevents HQ spawn pileups and head-on road locks).
    for other in ctx.vehicles {
        if other.entity_num == vehicle.entity_num || other.move_state.destroyed {
            continue;
        }
        let rel = (other.move_state.origin - origin).truncate();
        let other_half_len = ((other.spec.hull_maxs.x - other.spec.hull_mins.x) * 0.5).max(48.0);
        let other_half_w = ((other.spec.hull_maxs.y - other.spec.hull_mins.y) * 0.5).max(24.0);
        let fwd_d = rel.dot(fwd2);
        let lat_d = rel.dot(left2);
        let max_fwd = half_len + other_half_len + 260.0;
        let min_lat = half_w + other_half_w + 52.0;
        if fwd_d > 0.0 && fwd_d < max_fwd && lat_d.abs() < min_lat {
            let prox = (1.0 - fwd_d / max_fwd).clamp(0.0, 1.0);
            // Right-hand traffic tie-breaker when nearly head-on so oncoming bots pass cleanly.
            let away_right = if lat_d >= -12.0 { 1.0 } else { -1.0 };
            steer_bias += away_right * (0.45 + prox * 0.75);
            let gap = (fwd_d - half_len - other_half_len).max(0.0);
            let cap = if gap < 56.0 {
                0.0
            } else {
                (gap * 1.25).max(65.0)
            };
            speed_cap = Some(speed_cap.map_or(cap, |prev| prev.min(cap)));
        }
    }

    // Yield smoothly for living friendly infantry directly ahead without swerving hard off-road
    // or off bridges into water/circles.
    let mut infantry_bias = 0.0_f32;
    for p in ctx.players {
        if p.slot_idx == driver_slot || !p.alive || p.team != driver_team || p.seat.is_some() {
            continue;
        }
        let rel = (p.origin - origin).truncate();
        let fwd_d = rel.dot(fwd2);
        let lat_d = rel.dot(left2);
        let max_fwd = half_len + 160.0;
        if fwd_d > 0.0 && fwd_d < max_fwd && lat_d.abs() < half_w + 26.0 {
            let away_right = if lat_d >= 0.0 { 1.0 } else { -1.0 };
            let prox = (1.0 - fwd_d / max_fwd).clamp(0.0, 1.0);
            infantry_bias += away_right * (0.12 + prox * 0.13);
            if fwd_d < half_len + 72.0 && lat_d.abs() < half_w + 16.0 {
                speed_cap = Some(0.0);
            } else {
                speed_cap = Some(speed_cap.map_or(160.0, |prev| prev.min(160.0)));
            }
        }
    }
    steer_bias += infantry_bias.clamp(-0.25, 0.25);

    // Choose the clearer side for unstuck reversing (accounting for wheeled reverse steer flip).
    let clear_reverse_steer = if left_clear > right_clear + 0.08 {
        if spec.tracked { -1 } else { 1 }
    } else if right_clear > left_clear + 0.08 {
        if spec.tracked { 1 } else { -1 }
    } else {
        0
    };

    // Unbridged water lookahead (skipped for amphibious / watercraft hulls that can float).
    let (water_ahead, water_steer_away, rear_water) = if spec.class.can_float() {
        (false, 0, false)
    } else {
        let to_wp = (next_wp - origin).truncate();
        let probe_yaw = if to_wp.length_squared() > 256.0 {
            let wp_yaw = to_wp.y.atan2(to_wp.x).to_degrees();
            let delta = shortest_deg_delta(hull_yaw, wp_yaw).clamp(-25.0, 25.0);
            hull_yaw + delta
        } else {
            hull_yaw
        };
        let mut fwd_water = water_ahead_for_vehicle(vehicle, ctx.world, probe_yaw, fwd_speed);
        if fwd_water.is_none() && shortest_deg_delta(hull_yaw, probe_yaw).abs() > 6.0 {
            fwd_water = water_ahead_for_vehicle(vehicle, ctx.world, hull_yaw, fwd_speed);
        }
        let back_water = water_behind_for_vehicle(vehicle, ctx.world);
        (fwd_water.is_some(), fwd_water.unwrap_or(0), back_water)
    };

    let rear_blocked = (rear_clear * rear_dist < half_len + 44.0) || rear_water;

    VehicleDriveContext {
        upcoming_corner: None,
        obstacle_steer_bias: steer_bias.clamp(-1.0, 1.0),
        obstacle_speed_cap: speed_cap,
        obstacle_turn,
        clear_reverse_steer,
        rear_blocked,
        awaiting_path: false,
        water_ahead,
        water_steer_away,
    }
}

/// Probes downward along the vehicle's predicted travel direction (`probe_yaw_deg`) scaled to its
/// stopping distance to detect unbridged water before the hull plunges in.
///
/// Tracing with `MASK_SOLID | MASK_WATER` hits solid bridge decks above water first, so vehicles
/// cross bridges smoothly while braking before riverbanks. Returns `Some(right_move)` suggesting
/// which way to steer away (in forward-travel coordinates), or `None` when clear.
fn water_ahead_for_vehicle(
    vehicle: &BotVehicleSnapshot,
    world: &dyn CollisionWorld,
    probe_yaw_deg: f32,
    fwd_speed: f32,
) -> Option<i8> {
    let origin = vehicle.move_state.origin;
    let (sy, cy) = probe_yaw_deg.to_radians().sin_cos();
    let fwd = Vec3::new(cy, sy, 0.0);
    // Right vector in id Tech 3 Z-up (`+X` forward, `+Y` left -> right is `(sin, -cos)`).
    let right = Vec3::new(sy, -cy, 0.0);
    let half_len = ((vehicle.spec.hull_maxs.x - vehicle.spec.hull_mins.x) * 0.5).max(48.0);
    let half_w = ((vehicle.spec.hull_maxs.y - vehicle.spec.hull_mins.y) * 0.5).max(24.0);

    let speed = fwd_speed.max(0.0);
    let brake = vehicle.spec.brake_decel.max(200.0);
    // Cover the full stopping distance of fast cars (672 u/s -> ~360u) so hulls brake before
    // skidding off riverbanks into water.
    let stop_dist = ((speed * speed) / (2.0 * brake) + 64.0).clamp(80.0, 460.0);
    let mid_dist = (stop_dist * 0.5).max(48.0);
    let far_mid = (stop_dist * 0.8).max(mid_dist + 24.0);

    let probes = [
        (half_len + 44.0, 0.0, 0i8),
        (half_len + mid_dist, 0.0, 0i8),
        (half_len + mid_dist, half_w * 0.85, -127i8),
        (half_len + mid_dist, -half_w * 0.85, 127i8),
        (half_len + far_mid, 0.0, 0i8),
        (half_len + stop_dist, 0.0, 0i8),
        (half_len + stop_dist, half_w * 0.85, -127i8),
        (half_len + stop_dist, -half_w * 0.85, 127i8),
    ];

    let mut hit = false;
    let mut steer: i32 = 0;
    for (d_fwd, d_right, away_steer) in probes {
        let xy = origin + fwd * d_fwd + right * d_right;
        if probe_ground_is_water(world, xy, origin.z, vehicle.entity_num) {
            hit = true;
            steer += i32::from(away_steer);
        }
    }
    if hit {
        Some(if steer == 0 {
            127
        } else {
            steer.clamp(-127, 127) as i8
        })
    } else {
        None
    }
}

/// Short downward check behind the hull so reversing maneuvers never back into a river.
fn water_behind_for_vehicle(vehicle: &BotVehicleSnapshot, world: &dyn CollisionWorld) -> bool {
    let origin = vehicle.move_state.origin;
    let (sy, cy) = vehicle.move_state.hull_angles.y.to_radians().sin_cos();
    let back = Vec3::new(-cy, -sy, 0.0);
    let half_len = ((vehicle.spec.hull_maxs.x - vehicle.spec.hull_mins.x) * 0.5).max(48.0);
    let xy = origin + back * (half_len + 60.0);
    probe_ground_is_water(world, xy, origin.z, vehicle.entity_num)
}

fn probe_ground_is_water(
    world: &dyn CollisionWorld,
    xy: Vec3,
    origin_z: f32,
    pass_entity_num: i32,
) -> bool {
    let start = Vec3::new(xy.x, xy.y, origin_z + 72.0);
    // Trace far enough below elevated riverbanks/embankments (e.g. Z = 220..350 over Z = 64 water)
    // to detect unbridged river surfaces before the hull drives over the bank.
    let end = Vec3::new(xy.x, xy.y, origin_z - 512.0);
    let tr = world.trace_world_and_entities(
        start,
        end,
        Vec3::ZERO,
        Vec3::ZERO,
        pass_entity_num,
        MASK_SOLID | MASK_WATER,
        false,
    );
    (tr.contents & MASK_WATER) != 0
        || (tr.fraction < 1.0
            && (world.point_contents_world_and_entities(
                tr.end_pos + Vec3::new(0.0, 0.0, 4.0),
                pass_entity_num,
            ) & MASK_WATER)
                != 0)
}
