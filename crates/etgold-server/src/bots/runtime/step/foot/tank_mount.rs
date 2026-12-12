//! Mounted Classic `script_mover` tank top MG gunnery and escort mover state resolution.

use etgold_net::{UserCmd, buttons};
use etgold_physics::EntityFlags;
use glam::Vec3;

use crate::bots::classic_modes::ClassicGoalKind;
use crate::bots::runtime::BotRuntime;
use crate::bots::runtime::observation::{BotPlayerObservation, BotStepAction, BotWorldContext};
use crate::bots::traversal::{TankMountSpec, TankMountStepInput};

impl BotRuntime {
    /// Execute arc-bounded, barrel-heat-disciplined gunnery when mounted on a Classic
    /// `script_mover` tank top MG (`EntityFlags::MOUNTEDTANK`).
    pub(super) fn try_step_mounted_classic_tank(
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

    /// Resolve nearest Classic escort mover origin, yaw, damaged flag, and destination flag.
    pub(super) fn resolve_nearest_escort_mover_state(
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
}
