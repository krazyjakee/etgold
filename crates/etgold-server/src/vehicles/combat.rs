//! Native host damage plumbing and explosive ordnance simulation.

mod crush;
mod damage;
mod splash;

pub(in crate::vehicles) use crush::HullPose;
pub(in crate::vehicles) use damage::{
    DamageCause, FiredShot, GIB_HEALTH, Knockback, bullet_means_of_death,
};
#[cfg(test)]
pub(in crate::vehicles) use damage::{
    EV_GIB_PLAYER, EV_MEDIC_CALL, EV_PAIN, EXPLOSIVE_KNOCKBACK_MAX_XY, EXPLOSIVE_KNOCKBACK_MAX_Z,
    G_KNOCKBACK, MOD_SUICIDE,
};
pub(in crate::vehicles) use damage::{MOD_BACKSTAB, MOD_FLAMETHROWER, MOD_SWITCHTEAM};
pub(in crate::vehicles) use splash::Blast;

#[cfg(test)]
mod tests {
    use etgold_physics::bg_classes::{WP_MOBILE_MG42_SET, WP_MP40, WP_PANZERFAUST};
    use glam::Vec3;

    use super::super::ordnance::means_of_death as mod_;
    use super::damage::{
        EXPLOSIVE_KNOCKBACK_MAX_XY, EXPLOSIVE_KNOCKBACK_MAX_Z, FORCE_LIMBO_HEALTH, G_KNOCKBACK,
        GIB_HEALTH, bullet_means_of_death, damage_dir_bytes, damaged_health, is_explosive_mod,
        knockback_amount, knockback_velocity,
    };
    use super::splash::segment_distance;

    #[test]
    fn damage_direction_bytes_and_segment_distance() {
        assert_eq!(damage_dir_bytes(Vec3::X), (0, 0));
        assert_eq!(damage_dir_bytes(Vec3::Y).1, 64);
        assert_eq!(damage_dir_bytes(Vec3::Z).0, 192);
        let (t, d) = segment_distance(
            Vec3::ZERO,
            Vec3::new(100.0, 0.0, 0.0),
            Vec3::new(50.0, 10.0, 0.0),
        );
        assert!((t - 0.5).abs() < 1e-5 && (d - 10.0).abs() < 1e-4);
        let (t, _) = segment_distance(Vec3::ZERO, Vec3::ZERO, Vec3::ONE);
        assert_eq!(t, 0.0);
        assert_eq!(bullet_means_of_death(WP_MP40), mod_::MOD_MP40);
        assert_eq!(bullet_means_of_death(-3), mod_::MOD_UNKNOWN);
    }

    #[test]
    fn g_damage_health_rules_clamp_bullets_and_gib_big_hits() {
        assert!(is_explosive_mod(mod_::MOD_GRENADE_LAUNCHER) && is_explosive_mod(mod_::MOD_ARTY));
        assert!(!is_explosive_mod(mod_::MOD_MP40) && !is_explosive_mod(mod_::MOD_CRUSH));
        // A living player goes wounded with negative health.
        assert_eq!(damaged_health(20, 50, mod_::MOD_MP40), -30);
        // Bullets cannot take a wounded body past GIB_HEALTH + 1 ...
        assert_eq!(damaged_health(-150, 50, mod_::MOD_MP40), GIB_HEALTH + 1);
        // ... explosives can.
        assert_eq!(damaged_health(-150, 50, mod_::MOD_GRENADE_LAUNCHER), -200);
        assert!(damaged_health(-100, 20, mod_::MOD_MP40) < FORCE_LIMBO_HEALTH);
        // Any hit taking more than 190 gibs outright, whatever the means of death.
        assert_eq!(damaged_health(100, 191, mod_::MOD_K43), GIB_HEALTH - 1);
        assert_eq!(damaged_health(100, 9999, mod_::MOD_CRUSH), GIB_HEALTH - 1);
        assert_eq!(damaged_health(100, 190, mod_::MOD_PANZERFAUST), -90);
        assert_eq!(damaged_health(-900, 190, mod_::MOD_ARTY), -999);
    }

    #[test]
    fn g_damage_knockback_amount_direction_self_damping_and_explosive_clamp() {
        // `MIN(take, 200)`, halved for satchel / landmine and again behind a set MG.
        assert_eq!(knockback_amount(18, false, WP_MP40), 18);
        assert_eq!(knockback_amount(450, false, WP_PANZERFAUST), 200);
        assert_eq!(knockback_amount(99, true, WP_MP40), 49);
        assert_eq!(knockback_amount(100, true, WP_MOBILE_MG42_SET), 25);
        assert_eq!(knockback_amount(-5, false, WP_MP40), 0);

        // A bullet: `dir * g_knockback * knockback / 200` added to the current velocity.
        let v = knockback_velocity(
            Vec3::new(10.0, 0.0, 0.0),
            Vec3::new(3.0, 0.0, 0.0),
            18,
            false,
            mod_::MOD_MP40,
        );
        assert!((v - Vec3::new(10.0 + 18.0 * G_KNOCKBACK / 200.0, 0.0, 0.0)).length() < 1e-3);
        // `vec3_origin` (knife) pushes nothing.
        let v = knockback_velocity(Vec3::ZERO, Vec3::ZERO, 10, false, mod_::MOD_KNIFE);
        assert_eq!(v, Vec3::ZERO);

        // Explosions clamp to the 96 u / 64 u over 200 ms envelope.
        let v = knockback_velocity(
            Vec3::ZERO,
            Vec3::new(1.0, 0.0, 1.0),
            200,
            false,
            mod_::MOD_PANZERFAUST,
        );
        assert_eq!(
            v,
            Vec3::new(EXPLOSIVE_KNOCKBACK_MAX_XY, 0.0, EXPLOSIVE_KNOCKBACK_MAX_Z)
        );
        assert_eq!(
            (EXPLOSIVE_KNOCKBACK_MAX_XY, EXPLOSIVE_KNOCKBACK_MAX_Z),
            (480.0, 320.0)
        );

        // Your own grenade only lifts you a quarter as much; your own panzerfaust does not.
        let up = Vec3::new(0.0, 0.0, 1.0);
        let nade = knockback_velocity(Vec3::ZERO, up, 40, true, mod_::MOD_GRENADE_LAUNCHER);
        assert!((nade.z - 40.0 * G_KNOCKBACK / 200.0 * 0.25).abs() < 1e-3);
        let enemy_nade = knockback_velocity(Vec3::ZERO, up, 40, false, mod_::MOD_GRENADE_LAUNCHER);
        assert!((enemy_nade.z - 40.0 * G_KNOCKBACK / 200.0).abs() < 1e-3);
        let rocket = knockback_velocity(Vec3::ZERO, up, 40, true, mod_::MOD_PANZERFAUST);
        assert!((rocket.z - 40.0 * G_KNOCKBACK / 200.0).abs() < 1e-3);
    }
}
