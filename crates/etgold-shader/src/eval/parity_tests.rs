use super::*;

#[test]
fn deform_normals_perturbs_and_renormalizes_deterministically() {
    let deforms = [DeformVertexes::Normal {
        amplitude: 0.5,
        frequency: 2.0,
    }];
    let base_positions = vec![Vec3::new(10.3, -4.2, 7.9), Vec3::new(100.0, 50.5, -3.0)];
    let mut positions = base_positions.clone();
    let mut normals = vec![Vec3::Z; 2];
    apply_vertex_deforms_with_normals(&deforms, &mut positions, &mut normals, &[], 1.25);
    assert_eq!(
        positions, base_positions,
        "normal deform never moves vertices"
    );
    for n in &normals {
        assert!((n.length() - 1.0).abs() < 1e-4);
    }
    assert!(normals.iter().any(|n| (*n - Vec3::Z).length() > 1e-3));
    let mut again = vec![Vec3::Z; 2];
    apply_vertex_deforms_with_normals(&deforms, &mut positions, &mut again, &[], 1.25);
    assert_eq!(normals, again);
    // Noise stays within the lattice value range.
    for i in 0..64 {
        let v = noise_4d(
            i as f32 * 0.37,
            i as f32 * 1.1,
            -(i as f32),
            i as f32 * 0.05,
        );
        assert!((-1.0..=1.0).contains(&v));
    }
}

#[test]
fn normal_deform_feeds_later_wave_passes() {
    // `wave` after `normal` displaces along the perturbed normal (declaration order).
    let deforms = [
        DeformVertexes::Normal {
            amplitude: 1.0,
            frequency: 1.0,
        },
        DeformVertexes::Wave {
            div: 0.0,
            wave: WaveForm {
                func: WaveFunc::Sin,
                base: 4.0,
                amplitude: 0.0,
                phase: 0.0,
                freq: 0.0,
            },
        },
    ];
    let mut positions = vec![Vec3::new(3.3, 1.7, 0.2)];
    apply_vertex_deforms(&deforms, &mut positions, &[Vec3::Z], &[], 0.6);
    let moved = positions[0] - Vec3::new(3.3, 1.7, 0.2);
    assert!((moved.length() - 4.0).abs() < 1e-3);
    assert!(moved.normalize().dot(Vec3::Z) < 0.9999);
}

#[test]
fn projection_shadow_flattens_onto_the_shadow_plane() {
    let mut positions = vec![Vec3::new(1.0, 2.0, 30.0), Vec3::new(-5.0, 0.0, 12.0)];
    // Straight-down light, entity origin 8 units above the shadow plane.
    projection_shadow_deform(&mut positions, Vec3::Z, Vec3::Z, 8.0);
    for p in &positions {
        assert!((p.z + 8.0).abs() < 1e-4, "{p}");
    }
    assert!((positions[0].truncate() - glam::Vec2::new(1.0, 2.0)).length() < 1e-4);
    // A grazing light is steepened (d >= 0.5) and shifts XY along the light.
    let mut slanted = vec![Vec3::new(0.0, 0.0, 10.0)];
    projection_shadow_deform(&mut slanted, Vec3::X, Vec3::Z, 0.0);
    assert!(slanted[0].z.abs() < 1e-4);
    assert!((slanted[0].x + 20.0).abs() < 1e-3);
    // World surfaces (world entity) collapse to z = 0 through the generic entry point.
    let mut world = vec![Vec3::new(4.0, 4.0, 64.0)];
    apply_vertex_deforms(
        &[DeformVertexes::ProjectionShadow],
        &mut world,
        &[],
        &[],
        0.0,
    );
    assert!(world[0].z.abs() < 1e-4);
}

#[test]
fn entity_and_identity_lighting_gens_follow_compute_colors() {
    let mut inputs = StageGenInputs::world(Vec3::ZERO, Vec3::Z, Vec3::new(0.0, 0.0, 64.0), 0.0);
    // World entity: zeroed shaderRGBA.
    assert_eq!(evaluate_rgb_gen_with(&RgbGen::Entity, &inputs), Vec3::ZERO);
    assert_eq!(
        evaluate_rgb_gen_with(&RgbGen::OneMinusEntity, &inputs),
        Vec3::ONE
    );
    inputs.entity_rgba = Vec4::new(1.0, 0.5, 0.25, 0.75);
    assert_eq!(
        evaluate_rgb_gen_with(&RgbGen::Entity, &inputs),
        Vec3::new(1.0, 0.5, 0.25)
    );
    assert_eq!(
        evaluate_rgb_gen_with(&RgbGen::OneMinusEntity, &inputs),
        Vec3::new(0.0, 0.5, 0.75)
    );
    assert!((evaluate_alpha_gen_with(&AlphaGen::Entity, &inputs) - 0.75).abs() < 1e-6);
    assert!((evaluate_alpha_gen_with(&AlphaGen::OneMinusEntity, &inputs) - 0.25).abs() < 1e-6);
    inputs.identity_light = 0.5;
    inputs.vertex = Vec4::new(0.2, 0.4, 1.0, 1.0);
    assert_eq!(
        evaluate_rgb_gen_with(&RgbGen::IdentityLighting, &inputs),
        Vec3::splat(0.5)
    );
    assert_eq!(
        evaluate_rgb_gen_with(&RgbGen::OneMinusVertex, &inputs),
        Vec3::new(0.4, 0.3, 0.0)
    );
    assert_eq!(
        evaluate_rgb_gen_with(&RgbGen::ExactVertex, &inputs),
        Vec3::new(0.2, 0.4, 1.0)
    );
}

#[test]
fn view_dependent_alpha_gens_follow_tr_shade_calc() {
    // Portal: distance / range, clamped.
    let near = StageGenInputs::world(Vec3::ZERO, Vec3::Z, Vec3::new(64.0, 0.0, 0.0), 0.0);
    assert!((evaluate_alpha_gen_with(&AlphaGen::Portal(256.0), &near) - 0.25).abs() < 1e-6);
    let far = StageGenInputs::world(Vec3::ZERO, Vec3::Z, Vec3::new(1024.0, 0.0, 0.0), 0.0);
    assert_eq!(evaluate_alpha_gen_with(&AlphaGen::Portal(256.0), &far), 1.0);

    // lightingSpecular: viewer on the mirror direction of the fixed light sees a full
    // highlight, a viewer behind the reflection none.
    let p = Vec3::ZERO;
    let n = Vec3::Z;
    let l = (SPECULAR_LIGHT_ORIGIN - p).normalize();
    let mirror = n * (2.0 * n.dot(l)) - l;
    let on_axis = StageGenInputs::world(p, n, p + mirror * 100.0, 0.0);
    assert!(evaluate_alpha_gen_with(&AlphaGen::LightingSpecular, &on_axis) > 0.99);
    let behind = StageGenInputs::world(p, n, p - mirror * 100.0, 0.0);
    assert_eq!(
        evaluate_alpha_gen_with(&AlphaGen::LightingSpecular, &behind),
        0.0
    );

    // normalzfade: triangle ramp of dot(normal, up) between the bounds.
    let fade = AlphaGen::NormalZFade {
        alpha: 1.0,
        threshold: -1.0,
        range: 1.0,
    };
    let up = StageGenInputs::world(Vec3::ZERO, Vec3::Z, Vec3::ZERO, 0.0);
    let side = StageGenInputs::world(Vec3::ZERO, Vec3::X, Vec3::ZERO, 0.0);
    assert_eq!(evaluate_alpha_gen_with(&fade, &up), 0.0);
    assert!((evaluate_alpha_gen_with(&fade, &side) - 1.0).abs() < 1e-6);
    let tilted = StageGenInputs::world(
        Vec3::ZERO,
        Vec3::new(0.0, 0.866_025_4, 0.5),
        Vec3::ZERO,
        0.0,
    );
    assert!((evaluate_alpha_gen_with(&fade, &tilted) - 0.5).abs() < 1e-4);
}
