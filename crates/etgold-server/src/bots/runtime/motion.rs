//! Apply one continuous view response after the competing foot behaviours
//! have finished writing the command. Keep movement in the original world frame.
use etgold_net::{UserCmd, buttons};
use etgold_physics::shortest_deg_delta;
use glam::{Vec2, Vec3};

use super::BotDifficulty;

/// Keep a path follower's intended world-space direction when attention
/// shifts away from the path. Both angles are command angles, so the common
/// player-state delta cancels.
pub(super) fn reorient_movement(cmd: &mut UserCmd, previous_yaw: i32) {
    let turn = cmd.angles[1].wrapping_sub(previous_yaw) as f32 * (std::f32::consts::TAU / 65536.);
    let (sin, cos) = turn.sin_cos();
    let forward = f32::from(cmd.forward_move);
    let right = f32::from(cmd.right_move);
    let x = forward * cos - right * sin;
    let y = forward * sin + right * cos;
    let scale = 127.0 / x.abs().max(y.abs()).max(127.0);
    cmd.forward_move = (x * scale).round() as i8;
    cmd.right_move = (y * scale).round() as i8;
}

#[derive(Clone, Debug, Default)]
pub(super) struct FootMotion {
    rate: Vec2,
    wish: Vec2,
}

impl FootMotion {
    pub(super) fn apply(
        &mut self,
        cmd: &mut UserCmd,
        view: Vec3,
        delta: Vec3,
        dt_ms: u32,
        skill: BotDifficulty,
        ease_walk: bool,
    ) {
        if !view.is_finite() || !delta.is_finite() {
            *self = Self::default();
            return;
        }
        let dt = dt_ms.clamp(1, 100) as f32 * 0.001;
        let pitch = cmd.angles[0] as f32 * (360.0 / 65536.0) + delta.x;
        let yaw = cmd.angles[1] as f32 * (360.0 / 65536.0) + delta.y;
        let error = Vec2::new(
            shortest_deg_delta(view.x, pitch),
            shortest_deg_delta(view.y, yaw),
        );
        let speed = skill.max_turn_deg_per_sec();
        // Brake as we approach the target. A reversal has to decelerate through
        // zero, even when the high-level decision switches in a single frame.
        let desired = (error * 18.0).clamp_length_max(speed);
        let acceleration = speed * 12.0;
        self.rate += (desired - self.rate).clamp_length_max(acceleration * dt);
        let mut step = self.rate * dt;
        for i in 0..2 {
            if step[i].signum() == error[i].signum() && step[i].abs() >= error[i].abs() {
                step[i] = error[i];
                self.rate[i] = 0.0;
            }
        }
        let new_yaw = view.y + step.y;
        let new_pitch = (shortest_deg_delta(0.0, view.x) + step.x).clamp(-89.0, 89.0);
        cmd.set_view_angles(new_pitch - delta.x, new_yaw - delta.y, -delta.z);
        // Don't interact with the previous target during a large change of focus.
        if (error - step).length_squared() > 6.0 * 6.0 {
            cmd.buttons &= !(buttons::BUTTON_ATTACK | buttons::BUTTON_ACTIVATE);
        }

        let (sin, cos) = yaw.to_radians().sin_cos();
        let target = Vec2::new(cos, sin) * f32::from(cmd.forward_move)
            + Vec2::new(sin, -cos) * f32::from(cmd.right_move);
        // Stops, take-offs, dodges and emergency escapes must remain immediate.
        if ease_walk && cmd.up_move == 0 && target.dot(self.wish) > 0.0 {
            self.wish += (target - self.wish) * (1.0 - (-22.0 * dt).exp());
        } else {
            self.wish = target;
        }
        let (sin, cos) = new_yaw.to_radians().sin_cos();
        let axis = |v: Vec2| self.wish.dot(v).round().clamp(-127.0, 127.0) as i8;
        cmd.forward_move = axis(Vec2::new(cos, sin));
        cmd.right_move = axis(Vec2::new(sin, -cos));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_is_bounded_and_preserves_world_direction() {
        for dt in [16, 25, 50] {
            let mut motion = FootMotion::default();
            let mut cmd = UserCmd {
                forward_move: 127,
                ..Default::default()
            };
            cmd.set_view_angles(0.0, 90.0, 0.0);
            motion.apply(
                &mut cmd,
                Vec3::ZERO,
                Vec3::ZERO,
                dt,
                BotDifficulty::Normal,
                true,
            );
            let angle = cmd.angles[1] as f32 * (360.0 / 65536.0);
            assert!(angle > 0.0 && angle < 295.0 * dt as f32 / 1000.0);
            assert!(cmd.right_move < -120);
            cmd.forward_move = 0;
            cmd.right_move = 0;
            motion.apply(
                &mut cmd,
                Vec3::ZERO,
                Vec3::ZERO,
                dt,
                BotDifficulty::Normal,
                true,
            );
            assert_eq!((cmd.forward_move, cmd.right_move), (0, 0));
        }
    }

    #[test]
    fn wrap_uses_short_arc_and_respects_delta_angles() {
        let mut motion = FootMotion::default();
        let mut cmd = UserCmd::default();
        cmd.set_view_angles(0.0, -29.0, 0.0);
        motion.apply(
            &mut cmd,
            Vec3::Y * 359.0,
            Vec3::Y * 30.0,
            25,
            BotDifficulty::Normal,
            true,
        );
        let actual = cmd.angles[1] as f32 * (360.0 / 65536.0) + 30.0;
        assert!((359.0..361.0).contains(&actual));
    }
}

#[test]
fn looking_sideways_while_moving_follows_the_same_path() {
    let mut cmd = UserCmd {
        forward_move: 127,
        ..Default::default()
    };
    cmd.set_view_angles(0.0, 90.0, 0.0);
    reorient_movement(&mut cmd, 0);
    assert_eq!((cmd.forward_move, cmd.right_move), (0, 127));
}
