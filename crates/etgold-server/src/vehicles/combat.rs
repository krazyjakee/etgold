//! Native host damage plumbing and explosive ordnance simulation.

mod crush;
mod damage;
mod splash;

pub(in crate::vehicles) use crush::HullPose;
pub(in crate::vehicles) use damage::{DamageCause, FiredShot, GIB_HEALTH, bullet_means_of_death};
#[cfg(test)]
pub(in crate::vehicles) use damage::{EV_GIB_PLAYER, EV_MEDIC_CALL, EV_PAIN, MOD_SUICIDE};
pub(in crate::vehicles) use splash::Blast;

#[cfg(test)]
mod tests {
    use etgold_physics::bg_classes::WP_MP40;
    use glam::Vec3;

    use super::super::ordnance::means_of_death as mod_;
    use super::damage::{
        FORCE_LIMBO_HEALTH, GIB_HEALTH, bullet_means_of_death, damage_dir_bytes, damaged_health,
        is_explosive_mod,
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
}
