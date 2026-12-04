//! `+activate` shove (`Cmd_Activate2_f` / `G_PushPlayer`, g_cmds.c): the first frame of
//! `+activate` pushes the player in front of you, teammate or enemy, along your view.

use etgold_physics::bg_classes::{
    WP_MOBILE_BROWNING_SET, WP_MOBILE_MG42_SET, WP_MORTAR_SET, WP_MORTAR2_SET,
};
use etgold_physics::{CollisionWorld, ENTITYNUM_NONE, MASK_SOLID, PmFlags, angle_vectors};
use glam::Vec3;

use super::NativeVehicleGameHost;
use crate::vehicles::hitbox::HitPose;
use crate::vehicles::ordnance::PW_INVULNERABLE;

/// `EV_SHOVE_SOUND` (ET:Legacy appended event).
pub(in crate::vehicles) const EV_SHOVE_SOUND: i32 = 128;
/// `CH_ACTIVATE_DIST`: shove reach from the eye.
const SHOVE_REACH: f32 = 96.0;
/// `g_shove` default (`push = dir * g_shove * 5`).
const G_SHOVE: f32 = 60.0;
/// Upward lift added to every shove (`g_shoveNoZ 0`, no `G_MISC_SHOVE_Z`).
const SHOVE_LIFT: f32 = 64.0;
/// `level.time - pmext.shoveTime < 500`: one shove per half second.
const SHOVE_COOLDOWN_MS: i32 = 500;
/// `ps.pm_time = 100` with `PMF_TIME_KNOCKBACK` on the victim.
const SHOVE_KNOCKBACK_MS: i32 = 100;
/// `ps.ping == 999`: lagged-out players can't be pushed.
const LAGGED_OUT_PING_MS: i32 = 999;

/// `GetWeaponTableData(weapon)->type & WEAPON_TYPE_SET`: deployed mortars and MGs can't shove.
fn is_set_weapon(weapon: i32) -> bool {
    matches!(
        weapon,
        WP_MORTAR_SET | WP_MORTAR2_SET | WP_MOBILE_MG42_SET | WP_MOBILE_BROWNING_SET
    )
}

/// `G_PushPlayer` velocity for a shover looking along `forward` (unit vector).
fn shove_velocity(forward: Vec3) -> Vec3 {
    let push = forward * (G_SHOVE * 5.0);
    // Never shove into the ground; shoving up only lifts by the fixed amount.
    Vec3::new(push.x, push.y, SHOVE_LIFT)
}

impl NativeVehicleGameHost {
    /// `Cmd_Activate2_f` on the first `+activate` frame: shove the player under the crosshair.
    /// Returns `true` when a player was pushed.
    pub(in crate::vehicles) fn try_shove(
        &mut self,
        shover: i32,
        now_ms: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        let Some((eye, angles)) = self
            .players
            .get(&shover)
            .filter(|p| {
                !p.spectator
                    && p.health > 0
                    && p.seat.is_none()
                    && !is_set_weapon(p.wire_ps.weapon)
                    && now_ms.saturating_sub(p.shove_time_ms) >= SHOVE_COOLDOWN_MS
            })
            .map(|p| {
                let eye = p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32);
                (eye, p.pm_ps.view_angles)
            })
        else {
            return false;
        };
        if !eye.is_finite() || !angles.is_finite() {
            return false;
        }
        let (forward, _, _) = angle_vectors(angles);
        let forward = forward.normalize_or_zero();
        if forward == Vec3::ZERO {
            return false;
        }
        // Walls in front of the shover limit the reach.
        let tr = world.trace_world_and_entities(
            eye,
            eye + forward * SHOVE_REACH,
            Vec3::ZERO,
            Vec3::ZERO,
            ENTITYNUM_NONE,
            MASK_SOLID,
            false,
        );
        let reach = SHOVE_REACH * tr.fraction.clamp(0.0, 1.0);
        let victim = self
            .players
            .iter()
            .filter(|&(&cid, p)| cid != shover && !p.spectator && p.seat.is_none())
            .filter_map(|(&cid, p)| {
                HitPose::of(&p.pm_ps, now_ms)
                    .trace(eye, forward, reach)
                    .map(|hit| (cid, hit.distance))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(cid, _)| cid);
        let Some(victim) = victim else {
            return false;
        };
        let gunner = self.is_mg42_gunner(victim);
        let Some(p) = self.players.get_mut(&victim) else {
            return false;
        };
        if p.health <= 0
            || p.ping_ms >= LAGGED_OUT_PING_MS
            || p.wire_ps.powerups[PW_INVULNERABLE] > now_ms
            || p.pm_ps.pm_flags.contains(PmFlags::TIME_LOCKPLAYER)
            || gunner
        {
            return false;
        }
        let push = shove_velocity(forward);
        p.pm_ps.velocity += push;
        p.wire_ps.velocity = p.pm_ps.velocity;
        p.pm_ps.pm_time = SHOVE_KNOCKBACK_MS;
        p.pm_ps.pm_flags.insert(PmFlags::TIME_KNOCKBACK);
        p.wire_ps.pm_time = SHOVE_KNOCKBACK_MS;
        p.wire_ps.pm_flags |= PmFlags::TIME_KNOCKBACK.bits() as i32;
        p.add_client_event(EV_SHOVE_SOUND, 0);
        if let Some(s) = self.players.get_mut(&shover) {
            s.shove_time_ms = now_ms;
        }
        tracing::debug!(shover, victim, "shove");
        true
    }
}

#[cfg(test)]
mod tests {
    use glam::Vec3;

    use super::{SHOVE_LIFT, is_set_weapon, shove_velocity};
    use etgold_physics::bg_classes::{WP_MOBILE_MG42_SET, WP_MP40};

    #[test]
    fn shove_pushes_along_view_with_fixed_lift() {
        let v = shove_velocity(Vec3::X);
        assert!((v - Vec3::new(300.0, 0.0, SHOVE_LIFT)).length() < 1e-3);
        // Looking straight down never drives the victim into the ground.
        let down = shove_velocity(Vec3::new(0.0, 0.0, -1.0));
        assert_eq!(down.z, SHOVE_LIFT);
    }

    #[test]
    fn deployed_weapons_cannot_shove() {
        assert!(is_set_weapon(WP_MOBILE_MG42_SET));
        assert!(!is_set_weapon(WP_MP40));
    }
}
