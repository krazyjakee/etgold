use super::*;

#[test]
fn fade_curve_is_monotonic_and_respects_the_floor() {
    assert_eq!(soft_depth_fade(0.0, 24.0, 0.0), 0.0);
    assert_eq!(soft_depth_fade(-50.0, 24.0, 0.0), 0.0);
    assert_eq!(soft_depth_fade(24.0, 24.0, 0.0), 1.0);
    assert_eq!(soft_depth_fade(1000.0, 24.0, 0.0), 1.0);
    let mut prev = 0.0;
    for i in 0..=48 {
        let f = soft_depth_fade(i as f32 * 0.5, 24.0, 0.0);
        assert!(f >= prev);
        prev = f;
    }
    assert_eq!(
        soft_depth_fade(
            0.0,
            COVERT_SMOKE_SOFT_FADE_DISTANCE,
            COVERT_SMOKE_SOFT_MIN_FADE
        ),
        COVERT_SMOKE_SOFT_MIN_FADE
    );
}

#[test]
fn fragment_code_reads_the_slot_and_floors_the_fade() {
    let code = SoftDepthFadeModifier {
        slot: 0,
        fade_distance: 12.0,
        min_fade: 0.6,
        additive: false,
    }
    .fragment_code();
    assert!(code.contains("textureLoad(material_texture_0"));
    assert!(code.contains("mix(0.6000, 1.0"));
    assert!(code.contains("color.a = color.a * sd_fade"));
    let add = SoftDepthFadeModifier {
        slot: 1,
        fade_distance: 24.0,
        min_fade: 0.0,
        additive: true,
    }
    .fragment_code();
    assert!(add.contains("material_texture_1"));
    assert!(add.contains("color.rgb * sd_fade"));
}

#[test]
fn soft_puff_feathers_to_the_edge_instead_of_a_hard_disc() {
    // Solid core, smooth monotonic falloff, fully transparent at the rim.
    assert_eq!(soft_puff_alpha(0.0, 0.3), 1.0);
    assert_eq!(soft_puff_alpha(0.3, 0.3), 1.0);
    assert_eq!(soft_puff_alpha(1.0, 0.3), 0.0);
    let mid = soft_puff_alpha(0.65, 0.3);
    assert!(mid > 0.1 && mid < 0.9, "half-way is translucent: {mid}");
    let mut prev = 1.0;
    for i in 0..=20 {
        let a = soft_puff_alpha(i as f32 / 20.0, 0.3);
        assert!(a <= prev);
        prev = a;
    }
    // Classic keeps a firmer core.
    assert!(soft_puff_alpha(0.65, 0.5) > mid);

    let code = SoftPuffModifier::SOFT.fragment_code();
    assert!(code.contains("in.uv"));
    assert!(code.contains("color.a = color.a * sp_fade"));
    assert!(code.contains("(sp_d - 0.3000) / 0.7000"));
    let add = SoftPuffModifier {
        inner: 0.3,
        additive: true,
    }
    .fragment_code();
    assert!(add.contains("color.rgb * sp_fade"));
}

fn camera_with_target_size(size: UVec2) -> (Camera3d, Camera) {
    let mut cam = Camera::default();
    cam.computed.target_info = Some(bevy::camera::RenderTargetInfo {
        physical_size: size,
        scale_factor: 1.0,
    });
    (Camera3d::default(), cam)
}

#[test]
fn depth_target_follows_toggle_and_camera() {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default()))
        .init_asset::<Image>()
        .insert_resource(RenderSettings::default())
        .init_resource::<LoadedMapAssets>()
        .init_resource::<VisualLabConfig>()
        .add_plugins(SoftParticleDepthPlugin);
    let cam = app.world_mut().spawn(Camera3d::default()).id();
    app.update();
    assert!(app.world().resource::<SoftParticleDepth>().image.is_none());
    assert!(app.world().get::<SoftParticleDepthSource>(cam).is_none());

    {
        let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
        cfg.enabled = true;
        cfg.soft_particles = true;
    }
    // Frame 1 before the camera has a real physical target size must NOT allocate a 1x1 image.
    app.update();
    assert!(app.world().resource::<SoftParticleDepth>().image.is_none());
    assert!(app.world().get::<SoftParticleDepthSource>(cam).is_none());

    // Once the camera reports a real viewport size, allocate the persistent target.
    app.world_mut()
        .get_mut::<Camera>(cam)
        .unwrap()
        .computed
        .target_info = Some(bevy::camera::RenderTargetInfo {
        physical_size: UVec2::new(640, 480),
        scale_factor: 1.0,
    });
    app.update();
    let image = app
        .world()
        .resource::<SoftParticleDepth>()
        .image
        .clone()
        .expect("depth target");
    let src = app.world().get::<SoftParticleDepthSource>(cam).unwrap();
    assert_eq!(src.image, image);
    assert!(
        !src.has_active_emitters,
        "depth copy pass stays idle while no soft particle emitters exist"
    );
    let img = app.world().resource::<Assets<Image>>().get(&image).unwrap();
    assert_eq!(img.texture_descriptor.format, TextureFormat::R16Float);
    assert_eq!(img.texture_descriptor.size.width, 640);
    assert_eq!(img.texture_descriptor.size.height, 480);

    // A soft effect entity follows the target and activates the depth copy pass.
    let fx = app
        .world_mut()
        .spawn((
            SoftDepthParticle,
            Visibility::Inherited,
            EffectMaterial {
                images: vec![Handle::default()],
            },
        ))
        .id();
    app.update();
    assert_eq!(
        app.world().get::<EffectMaterial>(fx).unwrap().images,
        vec![image.clone()]
    );
    assert!(
        app.world()
            .get::<SoftParticleDepthSource>(cam)
            .unwrap()
            .has_active_emitters
    );
    // Hiding the only soft emitter deactivates the depth copy pass again.
    *app.world_mut().get_mut::<Visibility>(fx).unwrap() = Visibility::Hidden;
    app.update();
    assert!(
        !app.world()
            .get::<SoftParticleDepthSource>(cam)
            .unwrap()
            .has_active_emitters
    );
    // Steady state: no new image each frame.
    app.update();
    assert_eq!(
        app.world().resource::<SoftParticleDepth>().image.as_ref(),
        Some(&image)
    );

    // Classic (or the cvar off) drops the target and the camera source.
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .set_preset(crate::render::presets::VisualPreset::Classic);
    app.update();
    assert!(app.world().resource::<SoftParticleDepth>().image.is_none());
    assert!(app.world().get::<SoftParticleDepthSource>(cam).is_none());

    // Re-enabling reuses the cached image handle so Hanabi's material bind groups never
    // dangle on a dropped texture after off/on toggles.
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .set_preset(crate::render::presets::VisualPreset::EtGold);
    app.update();
    assert_eq!(
        app.world().resource::<SoftParticleDepth>().image.as_ref(),
        Some(&image)
    );
}

#[test]
fn newly_spawned_hard_fireball_and_fire_upgrade_to_soft_depth_before_compile() {
    use crate::vfx::particles::{VfxEffectPresets, init_vfx_presets};
    use bevy_hanabi::EffectAsset;

    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default()))
        .init_asset::<Image>()
        .init_resource::<Assets<EffectAsset>>()
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<StandardMaterial>>()
        .insert_resource(RenderSettings::default())
        .init_resource::<LoadedMapAssets>()
        .insert_resource(VisualLabConfig {
            enabled: true,
            soft_particles: true,
            ..Default::default()
        })
        .add_plugins(SoftParticleDepthPlugin)
        .add_systems(Startup, init_vfx_presets);
    app.world_mut()
        .spawn(camera_with_target_size(UVec2::new(640, 480)));
    app.update();

    let (fireball_hard, fireball_soft, fire_hard, fire_soft) = {
        let p = app.world().resource::<VfxEffectPresets>();
        (
            p.explosion_fireball.clone(),
            p.explosion_fireball_soft_depth.clone(),
            p.fx.fire.clone(),
            p.fx.fire_soft_depth.clone(),
        )
    };
    let fireball_ent = app
        .world_mut()
        .spawn(ParticleEffect::new(fireball_hard))
        .id();
    let fire_ent = app.world_mut().spawn(ParticleEffect::new(fire_hard)).id();
    app.update();

    let depth_img = app
        .world()
        .resource::<SoftParticleDepth>()
        .image
        .clone()
        .expect("active depth image");
    for (ent, expected) in [(fireball_ent, fireball_soft), (fire_ent, fire_soft)] {
        assert_eq!(
            app.world().get::<ParticleEffect>(ent).unwrap().handle,
            expected
        );
        assert!(app.world().get::<SoftDepthParticle>(ent).is_some());
        assert_eq!(
            app.world().get::<EffectMaterial>(ent).unwrap().images,
            vec![depth_img.clone()]
        );
    }
}
