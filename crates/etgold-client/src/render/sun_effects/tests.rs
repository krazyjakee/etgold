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
    let post = build_sun_effects_post(
        1.0,
        1.0,
        SUN_SKY_MIN_DISTANCE,
        &cam,
        &projection,
        Vec3::X,
        Vec3::ONE,
    );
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
    let behind = build_sun_effects_post(
        1.0,
        1.0,
        SUN_SKY_MIN_DISTANCE,
        &cam,
        &projection,
        Vec3::Z,
        Vec3::ONE,
    );
    assert!(!sun_effects_is_active(&behind));

    // Nearly perpendicular (sun_view.z = -0.04 > -0.05): skipped.
    let mut grazing = behind;
    grazing.sun_view = Vec3::new(0.999, 0.0, -0.04).normalize().extend(1.0);
    assert!(!sun_effects_is_active(&grazing));

    // Just inside the 0.35 off-screen UV margin (sun_ndc.x = 1.60 => sun_uv.x = 1.30): active.
    let inside_margin = build_sun_effects_post(
        1.0,
        1.0,
        SUN_SKY_MIN_DISTANCE,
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
        SUN_SKY_MIN_DISTANCE,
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
        SUN_SKY_MIN_DISTANCE,
        &cam,
        &projection,
        Vec3::new(0.0, -1.80, -1.0),
        Vec3::ONE,
    );
    assert!(!sun_effects_is_active(&outside_y));

    // Zero strength: skipped even when centred.
    let zero = build_sun_effects_post(
        0.0,
        1.0,
        SUN_SKY_MIN_DISTANCE,
        &cam,
        &projection,
        Vec3::NEG_Z,
        Vec3::ONE,
    );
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

#[test]
fn sun_sky_min_distance_scales_past_egw_world_geometry() {
    let bsp_loaded = LoadedMapAssets::default();
    assert_eq!(
        sun_sky_min_distance(Some(&bsp_loaded), None),
        SUN_SKY_MIN_DISTANCE
    );

    let egw = crate::render::egw_world::EgwWorldAssets {
        manifest: etgold_bsp::EgwManifest {
            version: etgold_bsp::EGW_FORMAT_VERSION,
            scenario: None,
            name: "ironvalley".to_owned(),
            world_mins: [-24_576.0, -24_576.0, -512.0],
            world_maxs: [24_576.0, 24_576.0, 3_584.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: String::new(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: etgold_bsp::EgwSunLight::default(),
            probe_volume: None,
            command_map: None,
            tiles: Vec::new(),
            instances: Vec::new(),
            collision_brushes: Vec::new(),
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
            grass_layers: Vec::new(),
        },
        tiles: Vec::new(),
    };
    let egw_loaded = LoadedMapAssets {
        map_name: Some("ironvalley".to_owned()),
        egw: Some(std::sync::Arc::new(egw)),
        ..default()
    };
    let cube_half = super::super::sky::sky_cube_half_extent(Some(&egw_loaded), None);
    let min_dist = sun_sky_min_distance(Some(&egw_loaded), None);
    // Must exceed Iron Valley's ~70k diagonal so distant mountains occlude the sun, while
    // staying strictly below the sky cube's nearest face (`cube_half`).
    assert!(min_dist > 80_000.0, "expected > 80_000, got {min_dist}");
    assert!(
        min_dist < cube_half,
        "expected < {cube_half}, got {min_dist}"
    );
}
