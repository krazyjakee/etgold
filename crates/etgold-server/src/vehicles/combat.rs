//! Native host damage plumbing and explosive ordnance simulation.

mod crush;
mod damage;
mod splash;

pub(in crate::vehicles) use crush::HullPose;
pub(in crate::vehicles) use damage::{DamageCause, FiredShot, bullet_means_of_death};
pub(in crate::vehicles) use splash::Blast;

#[cfg(test)]
mod tests {
    use etgold_physics::bg_classes::WP_MP40;
    use glam::Vec3;

    use super::super::ordnance::means_of_death as mod_;
    use super::damage::{bullet_means_of_death, damage_dir_bytes};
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
}
