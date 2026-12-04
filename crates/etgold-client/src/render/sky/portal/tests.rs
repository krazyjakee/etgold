use super::*;
use crate::render::presets::GraphicsOverrides;

#[test]
fn classic_zero_scale_portal_has_zero_parallax() {
    let portal_origin = Vec3::new(128.0, -256.0, 512.0);
    let world_origin = Vec3::new(1000.0, 2000.0, 0.0);
    let main_cam_et = Vec3::new(16_384.0, -8_192.0, 640.0);

    let pos = compute_portal_camera_pos_et(portal_origin, world_origin, 0.0, main_cam_et);
    assert_eq!(pos, portal_origin);

    let main_tf = Transform::from_translation(et_to_bevy_pos(main_cam_et))
        .with_rotation(Quat::from_rotation_y(0.75));
    let portal_tf =
        compute_portal_camera_transform(portal_origin, world_origin, 0.0, Vec3::ZERO, &main_tf);
    assert_eq!(portal_tf.translation, et_to_bevy_pos(portal_origin));
    assert_eq!(portal_tf.rotation, main_tf.rotation);
}

#[test]
fn scaled_3d_skybox_applies_source_parallax_and_zup_conversion() {
    let portal_origin = Vec3::new(10.0, 20.0, 30.0);
    let world_origin = Vec3::new(1600.0, -3200.0, 0.0);
    let main_cam_et = Vec3::new(3200.0, -1600.0, 320.0);

    // 1:16 scale (0.0625): delta (1600, 1600, 320) * 0.0625 = (100, 100, 20).
    let pos_16 = compute_portal_camera_pos_et(portal_origin, world_origin, 0.0625, main_cam_et);
    assert!((pos_16 - Vec3::new(110.0, 120.0, 50.0)).length() < 1e-4);

    // 1:64 scale (0.015625): delta (1600, 1600, 320) * 0.015625 = (25, 25, 5).
    let pos_64 = compute_portal_camera_pos_et(portal_origin, world_origin, 0.015_625, main_cam_et);
    assert!((pos_64 - Vec3::new(35.0, 45.0, 35.0)).length() < 1e-4);

    // Verify round-trip Bevy Y-up transform matches ET Z-up parallax position.
    let main_tf = Transform::from_translation(et_to_bevy_pos(main_cam_et));
    let portal_tf =
        compute_portal_camera_transform(portal_origin, world_origin, 0.0625, Vec3::ZERO, &main_tf);
    assert!((portal_tf.translation - et_to_bevy_pos(pos_16)).length() < 1e-4);

    // Non-finite scale degrades safely to 0.0 (rotation-only).
    assert_eq!(
        compute_portal_camera_pos_et(portal_origin, world_origin, f32::NAN, main_cam_et),
        portal_origin
    );
}

#[test]
fn portal_clip_overrides_apply_only_valid_miniature_bounds() {
    let base = Projection::Perspective(PerspectiveProjection {
        near: 4.0,
        far: 65_536.0,
        ..default()
    });

    let overridden = apply_portal_clip_overrides(&base, Some(0.5), Some(8_192.0));
    match overridden {
        Projection::Perspective(p) => {
            assert!((p.near - 0.5).abs() < 1e-6);
            assert!((p.far - 8_192.0).abs() < 1e-6);
        }
        _ => panic!("expected perspective projection"),
    }

    // Invalid negative/inverted bounds are ignored gracefully.
    let invalid = apply_portal_clip_overrides(&base, Some(-2.0), Some(2.0));
    match invalid {
        Projection::Perspective(p) => {
            assert!((p.near - 4.0).abs() < 1e-6);
            assert!((p.far - 65_536.0).abs() < 1e-6);
        }
        _ => panic!("expected perspective projection"),
    }
}

#[test]
fn sky_portal_target_scale_scales_with_quality_for_3d_vista_only() {
    let classic = RenderSettings {
        preset: VisualPreset::Classic,
        ..default()
    };
    let low = RenderSettings {
        preset: VisualPreset::EtGold,
        overrides: GraphicsOverrides {
            shadow_quality: Some(1),
            ..default()
        },
        ..default()
    };
    let high = RenderSettings::default();
    let ultra = RenderSettings {
        preset: VisualPreset::EtGold,
        overrides: GraphicsOverrides {
            shadow_quality: Some(3),
            ..default()
        },
        ..default()
    };

    // Classic props_skyportal always remains at 0.5 regardless of preset.
    assert_eq!(sky_portal_target_scale(Some(&ultra), false), 0.5);

    // 3D skybox vistas step up resolution on higher quality tiers.
    assert_eq!(sky_portal_target_scale(Some(&classic), true), 0.5);
    assert_eq!(sky_portal_target_scale(Some(&low), true), 0.65);
    assert_eq!(sky_portal_target_scale(Some(&high), true), 0.75);
    assert_eq!(sky_portal_target_scale(Some(&ultra), true), 1.0);

    let win = UVec2::new(1920, 1080);
    assert_eq!(
        portal_target_size_scaled(win, 1.0, SKY_PORTAL_VISTA_TARGET_MAX),
        UVec2::new(1920, 1080)
    );
    assert_eq!(
        portal_target_size_scaled(UVec2::new(3840, 2160), 1.0, SKY_PORTAL_VISTA_TARGET_MAX),
        UVec2::new(2560, 1440)
    );
}

#[test]
fn egw_skybox_3d_companion_populates_vista_and_sky_portal() {
    let companion = EgwSkybox3d {
        version: etgold_bsp::EGW_SKYBOX_3D_FORMAT_VERSION,
        model: "models/valley/vista_ring.glb".to_owned(),
        scale: 0.0625,
        world_origin: [512.0, -256.0, 0.0],
        portal_origin: [16.0, 32.0, 8.0],
        rotation_deg: [0.0, 45.0, 0.0],
        clip_near: Some(0.5),
        clip_far: Some(12_000.0),
        fog: Some(etgold_bsp::EgwSkybox3dFog {
            color: [0.55, 0.65, 0.78],
            near: 128.0,
            far: 4_096.0,
        }),
    };
    let sun = EgwSunLight {
        direction: [0.0, 0.0, -1.0],
        color: [1.0, 0.9, 0.8],
        intensity: 2.0,
        ambient: [0.2, 0.25, 0.35],
    };
    let vista = EgwSkybox3dVista::from_egw_skybox(&companion, &sun, 1.5, 900.0);
    assert_eq!(vista.model_path, "models/valley/vista_ring.glb");
    assert_eq!(vista.scale, 0.0625);
    assert_eq!(vista.world_origin, Vec3::new(512.0, -256.0, 0.0));
    assert_eq!(vista.portal_origin, Vec3::new(16.0, 32.0, 8.0));
    assert_eq!(vista.rotation_deg, Vec3::new(0.0, 45.0, 0.0));
    assert_eq!(vista.clip_near, Some(0.5));
    assert_eq!(vista.clip_far, Some(12_000.0));
    assert!((vista.sun_illuminance - 4_800.0).abs() < 1e-3);
    assert_eq!(vista.ambient_brightness, 900.0);

    let portal = vista.as_sky_portal();
    assert_eq!(portal.origin, Vec3::new(16.0, 32.0, 8.0));
    let fog = portal.fog.expect("portal fog preserved");
    assert_eq!(fog.near, 128.0);
    assert_eq!(fog.far, 4_096.0);
}
