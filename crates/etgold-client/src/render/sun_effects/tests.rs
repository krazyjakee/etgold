use super::*;

#[test]
fn airmass_is_one_at_zenith_and_bounded_at_horizon() {
    assert!((sun_airmass(1.0) - 1.0).abs() < 0.01);
    assert!(sun_airmass(0.0) > 30.0 && sun_airmass(0.0) <= 38.0);
    assert!(sun_airmass(-0.5) <= 38.0);
}

#[test]
fn low_sun_reddens_while_high_sun_stays_near_neutral() {
    let high = extincted_sun_color(Vec3::ONE, 0.9);
    let low = extincted_sun_color(Vec3::ONE, 0.05);
    assert!(high.z > 0.85 && high.x > 0.95);
    assert!(low.x > low.y && low.y > low.z);
    assert!(extincted_sun_color(Vec3::splat(f32::NAN), 0.5).is_finite());
}

#[test]
fn sun_ahead_of_camera_maps_to_negative_view_z() {
    let cam =
        GlobalTransform::from(Transform::from_xyz(0.0, 0.0, 0.0).looking_to(Vec3::X, Vec3::Y));
    let projection = Projection::Perspective(PerspectiveProjection {
        fov: 1.2,
        aspect_ratio: 1.6,
        near: 0.1,
        ..default()
    });
    let post = build_sun_effects_post(1.0, 1.0, &cam, &projection, Vec3::X, Vec3::ONE);
    assert!(post.sun_view.z < -0.99);
    assert_eq!(post.sun_view.w, 1.0);
    assert!(sun_effects_is_active(&post));
}

#[test]
fn cpu_early_out_skips_behind_and_far_offscreen_sun() {
    let cam =
        GlobalTransform::from(Transform::from_xyz(0.0, 0.0, 0.0).looking_to(Vec3::NEG_Z, Vec3::Y));
    // fov = 90 deg, aspect = 1.0 => tan_x = tan_y = 1.0.
    let projection = Projection::Perspective(PerspectiveProjection {
        fov: std::f32::consts::FRAC_PI_2,
        aspect_ratio: 1.0,
        near: 0.1,
        ..default()
    });

    // Behind the camera (+Z in view space): skipped.
    let behind = build_sun_effects_post(1.0, 1.0, &cam, &projection, Vec3::Z, Vec3::ONE);
    assert!(!sun_effects_is_active(&behind));

    // Nearly perpendicular (sun_view.z = -0.04 > -0.05): skipped.
    let mut grazing = behind;
    grazing.sun_view = Vec3::new(0.999, 0.0, -0.04).normalize().extend(1.0);
    assert!(!sun_effects_is_active(&grazing));

    // Just inside the 0.35 off-screen UV margin (sun_ndc.x = 1.60 => sun_uv.x = 1.30): active.
    let inside_margin = build_sun_effects_post(
        1.0,
        1.0,
        &cam,
        &projection,
        Vec3::new(1.60, 0.0, -1.0),
        Vec3::ONE,
    );
    assert!(sun_effects_is_active(&inside_margin));

    // Outside the 0.35 off-screen UV margin horizontally (sun_ndc.x = 1.80 => sun_uv.x = 1.40):
    // skipped.
    let outside_x = build_sun_effects_post(
        1.0,
        1.0,
        &cam,
        &projection,
        Vec3::new(1.80, 0.0, -1.0),
        Vec3::ONE,
    );
    assert!(!sun_effects_is_active(&outside_x));

    // Outside vertically (sun_ndc.y = -1.80 => sun_uv.y = 1.40): skipped.
    let outside_y = build_sun_effects_post(
        1.0,
        1.0,
        &cam,
        &projection,
        Vec3::new(0.0, -1.80, -1.0),
        Vec3::ONE,
    );
    assert!(!sun_effects_is_active(&outside_y));

    // Zero strength: skipped even when centred.
    let zero = build_sun_effects_post(0.0, 1.0, &cam, &projection, Vec3::NEG_Z, Vec3::ONE);
    assert!(!sun_effects_is_active(&zero));
}

#[test]
fn half_res_extent_rounds_up_and_clamps_to_one() {
    let even = half_res_extent(Extent3d {
        width: 1920,
        height: 1080,
        depth_or_array_layers: 1,
    });
    assert_eq!((even.width, even.height), (960, 540));
    assert_eq!(even.depth_or_array_layers, 1);

    let odd = half_res_extent(Extent3d {
        width: 1921,
        height: 1081,
        depth_or_array_layers: 1,
    });
    assert_eq!((odd.width, odd.height), (961, 541));
    assert_eq!(odd.depth_or_array_layers, 1);

    let tiny = half_res_extent(Extent3d {
        width: 0,
        height: 1,
        depth_or_array_layers: 1,
    });
    assert_eq!((tiny.width, tiny.height), (1, 1));
    assert_eq!(tiny.depth_or_array_layers, 1);
}
