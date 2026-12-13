use super::*;

#[test]
fn every_explosion_kind_produces_valid_staged_particles() {
    for kind in ExplosionKind::ALL {
        for surface in [
            ImpactSurface::Dirt,
            ImpactSurface::Stone,
            ImpactSurface::Snow,
            ImpactSurface::Metal,
        ] {
            let (particles, life) = build_staged_explosion_particles(
                Vec3::new(100.0, 20.0, -50.0),
                Vec3::Y,
                128.0,
                kind,
                surface,
                VfxQuality::Ultra,
                true,
                1,
            );
            assert!(!particles.is_empty(), "{kind:?}/{surface:?} empty");
            assert!(life.is_finite() && life > 0.5);
            let fire_count = particles
                .iter()
                .filter(|p| p.atlas == SmokeAtlas::Explosion)
                .count();
            assert!(
                (2..=14).contains(&fire_count),
                "{kind:?}: expected compact hero fireball lobe count, got {fire_count}"
            );
            for p in &particles {
                assert!(p.pos.is_finite() && p.vel.is_finite());
                assert!(p.lifetime > 0.0 && p.start_size > 0.0 && p.end_size > 0.0);
            }
        }
    }
}

#[test]
fn wall_impact_aligns_spears_outward_along_wall_normal() {
    let wall_normal = Vec3::NEG_X;
    let (particles, _) = build_staged_explosion_particles(
        Vec3::ZERO,
        wall_normal,
        128.0,
        ExplosionKind::Panzerfaust,
        ImpactSurface::Stone,
        VfxQuality::Ultra,
        true,
        7,
    );
    let spears: Vec<_> = particles
        .iter()
        .filter(|p| p.align_dir.length_squared() > 0.5)
        .collect();
    assert!(!spears.is_empty());
    for s in spears {
        assert!(
            s.vel.dot(wall_normal) > 0.0,
            "spear velocity {:?} did not erupt along wall normal",
            s.vel
        );
        assert!(
            s.align_dir.dot(wall_normal) > 0.0,
            "spear align_dir {:?} did not point along wall normal",
            s.align_dir
        );
        if s.atlas != SmokeAtlas::Flame {
            assert!(
                (s.end_stretch - 1.0).abs() < 1e-4,
                "dirt spear should relax to unstretched cloud, got {}",
                s.end_stretch
            );
        }
    }
}

#[test]
fn staged_smoke_and_dust_plumes_never_fall_back_down() {
    for kind in ExplosionKind::ALL {
        let (particles, _) = build_staged_explosion_particles(
            Vec3::ZERO,
            Vec3::Y,
            128.0,
            kind,
            ImpactSurface::Dirt,
            VfxQuality::Ultra,
            true,
            3,
        );
        for p in &particles {
            assert!(
                p.accel.y >= 0.0,
                "{kind:?} staged smoke/dust particle has downward gravity {:?}",
                p.accel
            );
        }
    }
}
