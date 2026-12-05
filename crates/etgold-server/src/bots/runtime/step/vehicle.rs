use etgold_net::{PlayerVehicleSeat, UserCmd, buttons};
use etgold_physics::{CollisionWorld, MASK_SOLID, MASK_WATER, SeatRole};
use glam::Vec3;

use crate::bots::runtime::BotRuntime;

/// How long (ms) a bot avoids re-boarding a vehicle it just bailed out of.
const BAILED_VEHICLE_REBOARD_COOLDOWN_MS: i32 = 30_000;
use crate::bots::runtime::observation::{BotPlayerObservation, BotStepAction, BotWorldContext};
use crate::bots::runtime::vfs_load::directive_target_pos;
use crate::bots::vehicles::{
    BailoutReason, BotVehicleSnapshot, TRUCK_DISMOUNT_DIST, TRUCK_PICKUP_RADIUS,
    VEHICLE_IMMOBILIZED_PROGRESS_EPS, compute_tank_cannon_aim, compute_tank_top_mg_aim,
    should_bail_out, step_vehicle_driver, waypoint_inside_min_turn_circle,
};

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
        let spec = &vehicle.spec;
        let seat_spec = spec.seats.get(usize::from(seat.seat_index));
        let role = seat_spec.map(|s| s.role);

        let (best_target, bailout_reason) = {
            let brain = self.brains.entry(slot).or_default();
            // Per-vehicle timers must not carry over from a previous ride: a stale immobilized
            // timer bails the bot out on the very frame it boards, while `+activate` is still held.
            if brain.last_vehicle_seat != Some(seat) {
                brain.last_vehicle_seat = Some(seat);
                brain.immobilized_ms = 0;
                brain.prev_vehicle_pos = None;
                brain.vehicle_driver.reset();
            }
            let veh_pos = vehicle.move_state.origin;
            if let Some(anchor) = brain.prev_vehicle_pos {
                if anchor.distance_squared(veh_pos)
                    < VEHICLE_IMMOBILIZED_PROGRESS_EPS * VEHICLE_IMMOBILIZED_PROGRESS_EPS
                {
                    brain.immobilized_ms = brain.immobilized_ms.saturating_add(ctx.dt_ms);
                } else {
                    brain.immobilized_ms = 0;
                    brain.prev_vehicle_pos = Some(veh_pos);
                }
            } else {
                brain.prev_vehicle_pos = Some(veh_pos);
            }
            let target = brain.perception.best_target();
            // A gunner in a human-driven tank stays on the mounted gun when the human stops to
            // shell a position, while still bailing on critical damage, flip, or incoming ordnance.
            let immob_ms = if role == Some(SeatRole::Gunner) && vehicle.is_human_in_seat(0) {
                0
            } else {
                brain.immobilized_ms
            };
            // A driver that made no progress for several windows (orbiting, unreachable goal)
            // gives up on the vehicle and continues on foot (#179).
            let mut bail = should_bail_out(vehicle, immob_ms);
            if bail.is_none() && brain.vehicle_driver.abandon_requested() {
                bail = Some(BailoutReason::ImmobilizedOrFlipped);
            }
            (target, bail)
        };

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
                // Advance along the navmesh path with a hull-sized reach radius; once the path
                // end is reached, hold position (the driver brakes when `next_wp` is on top of it).
                let veh_origin = vehicle.move_state.origin;
                let reach = ((spec.hull_maxs.x - spec.hull_mins.x) * 0.5).clamp(64.0, 192.0);
                let cant_turn_to = |pos: Vec3| waypoint_inside_min_turn_circle(vehicle, pos);
                let next_wp = self.manager.agent_mut(slot).map_or(final_goal, |a| {
                    if a.locomotion.advance_vehicle_waypoints(veh_origin, reach) {
                        veh_origin
                    } else {
                        // A path corner inside the hull's minimum turning circle (typically one
                        // right beside the spawn) can't be driven to; steering at it orbits it
                        // forever (#179). Head for the next one instead (never skips the final
                        // waypoint or an off-mesh link; the driver reverses out for those).
                        a.locomotion.skip_waypoints_while(|wp| cant_turn_to(wp.pos));
                        a.locomotion
                            .current_waypoint()
                            .map_or(final_goal, |wp| wp.pos)
                    }
                });
                let hull_reach = spec.hull_maxs.length().max(spec.hull_mins.length());
                let ally_scan_radius = TRUCK_PICKUP_RADIUS + hull_reach;
                let nearby_allies: Vec<(Vec3, Vec3)> = ctx
                    .players
                    .iter()
                    .filter(|p| {
                        p.slot_idx != slot
                            && p.alive
                            && p.team == obs.team
                            && p.seat.is_none()
                            && p.origin.distance(veh_origin) <= ally_scan_radius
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

                let brain = self.brains.entry(slot).or_default();
                let mut drive = step_vehicle_driver(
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
                );
                // Vehicles blow up instantly on entering water: probe the ground/bridge ahead in
                // the commanded travel direction and brake/reverse + replan before plunging in.
                let mut water_blocked = false;
                if drive.cmd.forward_move != 0
                    && let Some(steer_away) =
                        water_ahead_for_vehicle(vehicle, ctx.world, drive.cmd.forward_move)
                {
                    water_blocked = true;
                    if drive.cmd.forward_move > 0
                        && water_ahead_for_vehicle(vehicle, ctx.world, -1).is_none()
                    {
                        drive.cmd.forward_move = -127;
                        drive.cmd.right_move = steer_away;
                    } else {
                        drive.cmd.forward_move = 0;
                        drive.cmd.up_move = -127;
                    }
                }
                if drive.replan_requested || water_blocked {
                    // No progress toward the goal for a whole window (orbiting, a stale or
                    // unreachable route) or water hazard ahead: drop the path so the tactical pass
                    // plans a fresh dry route from where the hull is now (#179).
                    tracing::debug!(
                        slot,
                        vehicle = vehicle.entity_num,
                        strikes = brain.vehicle_driver.no_progress_strikes(),
                        water_blocked,
                        "bot driver replanning vehicle route"
                    );
                    if let Some(agent) = self.manager.agent_mut(slot) {
                        agent.locomotion.clear_path();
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
                if dist_to_goal <= TRUCK_DISMOUNT_DIST
                    && vehicle.move_state.velocity.length() < 80.0
                {
                    cmd.buttons |= buttons::BUTTON_ACTIVATE;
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

/// Probes downward along the vehicle's intended travel direction (`forward_move > 0` forward,
/// `< 0` reverse) to detect unbridged water before the hull drives into it.
///
/// Tracing with `MASK_SOLID | MASK_WATER` hits solid bridge decks above water first, so vehicles
/// continue smoothly across bridges while braking before riverbanks. Returns `Some(right_move)`
/// suggesting which way to steer away when water is detected, or `None` when clear.
fn water_ahead_for_vehicle(
    vehicle: &BotVehicleSnapshot,
    world: &dyn CollisionWorld,
    forward_move: i8,
) -> Option<i8> {
    let origin = vehicle.move_state.origin;
    let yaw = vehicle.move_state.hull_angles.y.to_radians();
    let (sy, cy) = yaw.sin_cos();
    let sign = if forward_move >= 0 { 1.0 } else { -1.0 };
    let fwd = Vec3::new(cy * sign, sy * sign, 0.0);
    // Right vector in id Tech 3 Z-up (`+X` forward, `+Y` left -> right is `(sin, -cos)`).
    let right = Vec3::new(sy, -cy, 0.0);
    let half_len = ((vehicle.spec.hull_maxs.x - vehicle.spec.hull_mins.x) * 0.5).max(48.0);
    let half_w = ((vehicle.spec.hull_maxs.y - vehicle.spec.hull_mins.y) * 0.5).max(24.0);

    let probes = [
        (half_len + 48.0, 0.0, 0i8),
        (half_len + 120.0, 0.0, 0i8),
        (half_len + 120.0, half_w * 0.75, -127i8),
        (half_len + 120.0, -half_w * 0.75, 127i8),
        (half_len + 210.0, 0.0, 0i8),
    ];

    let mut hit = false;
    let mut steer: i32 = 0;
    for (d_fwd, d_right, away_steer) in probes {
        let xy = origin + fwd * d_fwd + right * d_right;
        let start = Vec3::new(xy.x, xy.y, origin.z + 48.0);
        let end = Vec3::new(xy.x, xy.y, origin.z - 192.0);
        let tr = world.trace_world_and_entities(
            start,
            end,
            Vec3::ZERO,
            Vec3::ZERO,
            vehicle.entity_num,
            MASK_SOLID | MASK_WATER,
            false,
        );
        let water_hit = (tr.contents & MASK_WATER) != 0
            || (tr.fraction < 1.0
                && (world.point_contents_world_and_entities(
                    tr.end_pos + Vec3::new(0.0, 0.0, 4.0),
                    vehicle.entity_num,
                ) & MASK_WATER)
                    != 0);
        if water_hit {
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
