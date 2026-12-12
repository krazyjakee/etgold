//! Classic `script_mover` escort offsets, tank-mount approach, lift/tram riding, and
//! `func_button` switch activation for foot bots.

use glam::{Vec2, Vec3};

use super::actions::FootClassOverrides;
use crate::bots::classic_modes::{
    BspInlineEntityKind, ClassicActionDecision, ClassicActionKind, ClassicGoalKind,
    DEFAULT_VEHICLE_ESCORT_RADIUS,
};
use crate::bots::runtime::BotRuntime;
use crate::bots::runtime::observation::{BotPlayerObservation, BotWorldContext};
use crate::bots::traversal::{
    RideMoverObservation, RideMoverSpec, ScriptMoverKinematics, SwitchKind, SwitchObservation,
    SwitchSpec, TankMountSpec, TankMountStepInput, solve_script_mover_escort_pos,
};

/// Goal and movement flags returned by [`BotRuntime::apply_classic_traversal_decision`].
#[derive(Debug, Clone, Copy)]
pub(super) struct ClassicTraversalStep {
    pub(super) goal_override: Option<Vec3>,
    pub(super) foot_owned_goal: bool,
    pub(super) direct_goal: bool,
    pub(super) urgent: bool,
}

impl BotRuntime {
    /// Resolve Classic `script_mover` escort offsets, tank top MG mounting, lift/tram riding, and
    /// `func_button` switch activation for `c_dec`.
    pub(super) fn apply_classic_traversal_decision(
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
