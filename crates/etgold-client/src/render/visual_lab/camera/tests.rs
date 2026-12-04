use bevy::anti_alias::contrast_adaptive_sharpening::ContrastAdaptiveSharpening;
use bevy::core_pipeline::prepass::PreviousViewData;
use bevy::light::DirectionalLightShadowMap;
use bevy::pbr::ScreenSpaceAmbientOcclusion;

use super::*;
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::world::ZoomOverlayState;
use crate::render::fog::FogMode;
use crate::render::lighting::MapSunLight;
use crate::render::presets::{RenderAntiAliasing, apply_render_settings_system};

/// Preset camera system + Visual Lab camera system, in their `EtRenderPlugin` order.
fn camera_app(preset: VisualPreset) -> App {
    let mut app = App::new();
    app.insert_resource(RenderSettings::with_preset(preset))
        .init_resource::<GlobalAmbientLight>()
        .init_resource::<DirectionalLightShadowMap>()
        .init_resource::<LoadedMapAssets>()
        .init_resource::<GlobalFogState>()
        .init_resource::<VisualLabConfig>()
        .init_resource::<VisualLabDiagnostics>()
        .init_resource::<VisualLabRuntimeAssets>()
        .add_systems(
            Update,
            (
                apply_render_settings_system,
                apply_visual_lab_camera_system.after(apply_render_settings_system),
            ),
        );
    app
}

fn set_config(app: &mut App, f: impl FnOnce(&mut VisualLabConfig)) {
    f(&mut app.world_mut().resource_mut::<VisualLabConfig>());
}

fn fog_volumes(app: &mut App) -> Vec<FogVolume> {
    let mut q = app
        .world_mut()
        .query_filtered::<&FogVolume, With<VisualLabFogVolume>>();
    q.iter(app.world()).cloned().collect()
}

#[test]
fn volumetric_density_backs_off_under_map_fog() {
    let target = VOLUMETRIC_TARGET_DENSITY * 0.6;
    assert!((volumetric_density(0.6, None) - target).abs() < 1e-12);
    // Oasis-like light far fog barely changes the haze; dense fog floors it (never double
    // fog).
    let thin = FogSpec::from_gl(0.0, 20_000.0, Vec3::ONE, 1.1);
    let dense = FogSpec::from_gl(0.0, 900.0, Vec3::ONE, 1.1);
    let thin_d = volumetric_density(0.6, thin);
    assert!(thin_d < target && thin_d > target * 0.9);
    assert!((volumetric_density(0.6, dense) - target * VOLUMETRIC_MIN_FRACTION).abs() < 1e-12);
    // Denser map fog never yields more haze, and the haze never exceeds the target.
    let mut last = f32::INFINITY;
    for end in [20_000.0, 12_000.0, 6000.0, 3000.0, 1500.0, 600.0] {
        let d = volumetric_density(1.0, FogSpec::from_gl(0.0, end, Vec3::ONE, 1.1));
        assert!(d <= last && d <= VOLUMETRIC_TARGET_DENSITY);
        assert!(d >= VOLUMETRIC_TARGET_DENSITY * VOLUMETRIC_MIN_FRACTION - 1e-12);
        last = d;
    }
    assert_eq!(volumetric_density(0.0, None), 0.0);
    // A volume-wide sight line never extinguishes the sky: about half survives at the default
    // intensity and about a quarter at the maximum (Crisp Alpine haze calibration).
    let max_ray = VOLUMETRIC_VOLUME_HALF_EXTENT * 3.0_f32.sqrt();
    assert!((-volumetric_density(1.0, None) * max_ray).exp() > 0.45);
    assert!((-volumetric_density(2.0, None) * max_ray).exp() > 0.2);
    assert!(max_ray < crate::render::presets::ULTRA_SHADOW_MAX_DISTANCE);
}

#[test]
fn volumetric_fog_attaches_removes_and_auto_bypasses_live() {
    let mut app = camera_app(VisualPreset::EtGold);
    let cam = app.world_mut().spawn(Camera3d::default()).id();
    let sun = app
        .world_mut()
        .spawn((
            DirectionalLight::default(),
            MapSunLight {
                base_illuminance: 10_000.0,
            },
        ))
        .id();
    app.world_mut()
        .resource_mut::<VisualLabRuntimeAssets>()
        .has_sun = true;
    app.update();
    assert!(app.world().get::<VolumetricFog>(cam).is_none());

    set_config(&mut app, |c| {
        c.enabled = true;
        c.volumetric_fog = true;
    });
    app.update();
    {
        let w = app.world();
        assert!(w.get::<VolumetricFog>(cam).is_some());
        assert!(w.get::<Hdr>(cam).is_some());
        assert!(w.get::<VolumetricLight>(sun).is_some());
        assert!(w.resource::<VisualLabDiagnostics>().volumetric_active);
    }
    let vols = fog_volumes(&mut app);
    assert_eq!(vols.len(), 1);
    assert!((vols[0].density_factor - volumetric_density(0.6, None)).abs() < 1e-9);
    // Pure scattering haze riding on the camera (bounded radius, inside the cascades).
    assert_eq!((vols[0].absorption, vols[0].scattering), (0.0, 1.0));
    let mut q = app
        .world_mut()
        .query_filtered::<(&ChildOf, &Transform), With<VisualLabFogVolume>>();
    let (parent, tf) = q.single(app.world()).unwrap();
    assert_eq!(parent.parent(), cam);
    assert_eq!(tf.scale, Vec3::splat(2.0 * VOLUMETRIC_VOLUME_HALF_EXTENT));

    // A map change despawns every `MapEntity` (the volume too): it is re-spawned, no panic.
    let mut q = app
        .world_mut()
        .query_filtered::<Entity, With<VisualLabFogVolume>>();
    let old = q.iter(app.world()).next().unwrap();
    app.world_mut().despawn(old);
    app.world_mut().resource_mut::<LoadedMapAssets>().map_name = Some("oasis".into());
    app.update();
    app.update();
    assert_eq!(fog_volumes(&mut app).len(), 1);
    assert_ne!(
        app.world()
            .resource::<VisualLabRuntimeAssets>()
            .volumetric_volume,
        Some(old)
    );

    // Dense map fog floors the scattering density of the same volume (no respawn).
    app.world_mut().resource_mut::<GlobalFogState>().map = Some(FogSpec {
        color: Vec3::splat(0.5),
        mode: FogMode::Linear {
            start: 0.0,
            end: 800.0,
        },
    });
    app.update();
    let vols = fog_volumes(&mut app);
    assert_eq!(vols.len(), 1);
    assert!(
        (vols[0].density_factor - VOLUMETRIC_TARGET_DENSITY * 0.6 * VOLUMETRIC_MIN_FRACTION).abs()
            < 1e-9
    );

    // `r_shadowQuality 0` (no directional shadows) auto-bypasses.
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .overrides
        .shadow_quality = Some(0);
    app.update();
    {
        let w = app.world();
        assert!(w.get::<VolumetricFog>(cam).is_none());
        assert!(w.get::<VolumetricLight>(sun).is_none());
        let diag = w.resource::<VisualLabDiagnostics>();
        assert!(!diag.volumetric_active);
        assert!(diag.volumetric_note.contains("shadows"));
    }
    assert!(fog_volumes(&mut app).is_empty());

    // Shadows back, but a map without `q3map_sun` also bypasses.
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .overrides
        .shadow_quality = None;
    app.world_mut()
        .resource_mut::<VisualLabRuntimeAssets>()
        .has_sun = false;
    app.update();
    assert!(app.world().get::<VolumetricFog>(cam).is_none());
    assert!(
        app.world()
            .resource::<VisualLabDiagnostics>()
            .volumetric_note
            .contains("q3map_sun")
    );

    // Sun again -> on; Classic -> fully removed, HDR handed back to the (SDR) preset.
    app.world_mut()
        .resource_mut::<VisualLabRuntimeAssets>()
        .has_sun = true;
    app.update();
    assert!(app.world().get::<VolumetricFog>(cam).is_some());
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .set_preset(VisualPreset::Classic);
    app.update();
    assert!(fog_volumes(&mut app).is_empty());
    let w = app.world();
    assert!(w.get::<VolumetricFog>(cam).is_none());
    assert!(w.get::<VolumetricLight>(sun).is_none());
    assert!(w.get::<Hdr>(cam).is_none());
}

#[test]
fn ssr_round_trips_msaa_ssao_and_fxaa_camera_state() {
    let configs = [
        (Some(RenderAntiAliasing::Msaa4x), Some(false)),
        (Some(RenderAntiAliasing::Fxaa), Some(false)),
        (Some(RenderAntiAliasing::Off), Some(false)),
        (Some(RenderAntiAliasing::Msaa4x), Some(true)),
        (Some(RenderAntiAliasing::Fxaa), Some(true)),
    ];
    for (aa, ssao) in configs {
        let mut app = camera_app(VisualPreset::EtGold);
        {
            let mut s = app.world_mut().resource_mut::<RenderSettings>();
            s.overrides.anti_aliasing = aa;
            s.overrides.ssao = ssao;
        }
        let profile = app.world().resource::<RenderSettings>().profile();
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        app.update();
        let baseline = |w: &World| {
            (
                *w.get::<Msaa>(cam).unwrap(),
                w.get::<Fxaa>(cam).is_some(),
                w.get::<ScreenSpaceAmbientOcclusion>(cam).is_some(),
                w.get::<DepthPrepass>(cam).is_some(),
                w.get::<Hdr>(cam).is_some(),
            )
        };
        let before = baseline(app.world());
        assert_eq!(before.0, profile.msaa, "{aa:?}/{ssao:?}");
        assert_eq!(before.1, profile.fxaa_enabled);
        assert_eq!(before.2, profile.ssao_quality.is_some());

        set_config(&mut app, |c| {
            c.enabled = true;
            c.ssr = true;
        });
        app.update();
        {
            let w = app.world();
            assert_eq!(*w.get::<Msaa>(cam).unwrap(), Msaa::Off);
            assert!(w.get::<ScreenSpaceReflections>(cam).is_some());
            assert!(w.get::<DeferredPrepass>(cam).is_some());
            assert!(w.get::<DepthPrepass>(cam).is_some());
            assert!(w.get::<Hdr>(cam).is_some());
            // MSAA -> post-process AA when SSR forces `Msaa::Off`.
            assert_eq!(
                w.get::<Fxaa>(cam).is_some(),
                profile.fxaa_enabled || profile.msaa != Msaa::Off
            );
            assert_eq!(
                w.get::<ScreenSpaceAmbientOcclusion>(cam).is_some(),
                profile.ssao_quality.is_some()
            );
        }

        set_config(&mut app, |c| c.ssr = false);
        app.update();
        let w = app.world();
        assert_eq!(
            baseline(w),
            before,
            "SSR off did not restore {aa:?}/{ssao:?}"
        );
        assert!(w.get::<ScreenSpaceReflections>(cam).is_none());
        assert!(w.get::<DeferredPrepass>(cam).is_none());
    }
}

#[test]
fn aa_modes_swap_cleanly_and_classic_forces_its_own_aa() {
    let mut app = camera_app(VisualPreset::EtGold);
    let cam = app.world_mut().spawn(Camera3d::default()).id();
    app.update();
    let enhanced = app.world().resource::<RenderSettings>().profile();

    set_config(&mut app, |c| {
        c.enabled = true;
        c.aa_mode = VisualLabAaMode::Smaa;
        c.sharpen = 0.4;
    });
    app.update();
    {
        let w = app.world();
        assert!(w.get::<Smaa>(cam).is_some());
        assert!(w.get::<Fxaa>(cam).is_none());
        assert!(w.get::<TemporalAntiAliasing>(cam).is_none());
        assert_eq!(*w.get::<Msaa>(cam).unwrap(), Msaa::Off);
        let cas = w.get::<ContrastAdaptiveSharpening>(cam).unwrap();
        assert!((cas.sharpening_strength - 0.4).abs() < 1e-6);
    }

    set_config(&mut app, |c| c.aa_mode = VisualLabAaMode::Taa);
    app.update();
    {
        let w = app.world();
        assert!(w.get::<Smaa>(cam).is_none());
        assert!(w.get::<TemporalAntiAliasing>(cam).is_some());
        assert!(w.get::<TemporalJitter>(cam).is_some());
        assert!(w.get::<MotionVectorPrepass>(cam).is_some());
        assert!(w.get::<DepthPrepass>(cam).is_some());
    }

    // TAA -> inherit: no jitter / mip bias / motion vectors / depth left behind.
    set_config(&mut app, |c| {
        c.aa_mode = VisualLabAaMode::Inherit;
        c.sharpen = 0.0;
    });
    app.update();
    {
        let w = app.world();
        for present in [
            w.get::<TemporalAntiAliasing>(cam).is_some(),
            w.get::<TemporalJitter>(cam).is_some(),
            w.get::<MipBias>(cam).is_some(),
            w.get::<MotionVectorPrepass>(cam).is_some(),
            w.get::<Smaa>(cam).is_some(),
            w.get::<ContrastAdaptiveSharpening>(cam).is_some(),
        ] {
            assert!(!present);
        }
        assert_eq!(
            w.get::<DepthPrepass>(cam).is_some(),
            enhanced.ssao_quality.is_some() || enhanced.water_quality >= 0.9
        );
        assert_eq!(*w.get::<Msaa>(cam).unwrap(), enhanced.msaa);
        assert_eq!(w.get::<Fxaa>(cam).is_some(), enhanced.fxaa_enabled);
    }

    // Classic overrides any experimental AA mode with its own (SDR, preset AA).
    set_config(&mut app, |c| {
        c.aa_mode = VisualLabAaMode::Taa;
        c.sharpen = 0.8;
    });
    app.update();
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .set_preset(VisualPreset::Classic);
    app.update();
    let classic = VisualPreset::Classic.profile();
    let w = app.world();
    assert!(w.get::<TemporalAntiAliasing>(cam).is_none());
    assert!(w.get::<TemporalJitter>(cam).is_none());
    assert!(w.get::<MotionVectorPrepass>(cam).is_none());
    assert!(w.get::<Smaa>(cam).is_none());
    assert!(w.get::<ContrastAdaptiveSharpening>(cam).is_none());
    assert!(w.get::<DepthPrepass>(cam).is_none());
    assert!(w.get::<Hdr>(cam).is_none());
    assert_eq!(*w.get::<Msaa>(cam).unwrap(), classic.msaa);
    assert_eq!(w.get::<Fxaa>(cam).is_some(), classic.fxaa_enabled);
}

#[test]
fn local_volumetric_lights_activate_fog_volume_without_sun_and_teardown_cleanly() {
    let mut app = camera_app(VisualPreset::EtGold);
    let cam = app.world_mut().spawn(Camera3d::default()).id();
    let sun = app
        .world_mut()
        .spawn((
            DirectionalLight::default(),
            MapSunLight {
                base_illuminance: 10_000.0,
            },
        ))
        .id();
    // Indoor / night map: no q3map_sun, r_shadowQuality 0, local volumetric lights active.
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .overrides
        .shadow_quality = Some(0);
    {
        let mut rt = app.world_mut().resource_mut::<VisualLabRuntimeAssets>();
        rt.has_sun = false;
        rt.volumetric_local_lights_active = 2;
    }
    set_config(&mut app, |c| {
        c.enabled = true;
        c.volumetric_local_lights = true;
    });
    app.update();
    {
        let w = app.world();
        assert!(w.get::<VolumetricFog>(cam).is_some());
        assert!(w.get::<Hdr>(cam).is_some());
        // Sun does NOT get VolumetricLight because sun shafts are not eligible.
        assert!(w.get::<VolumetricLight>(sun).is_none());
        assert!(!w.resource::<VisualLabDiagnostics>().volumetric_active);
        assert!(
            w.resource::<VisualLabDiagnostics>()
                .volumetric_note
                .contains("local point lights")
        );
    }
    assert_eq!(fog_volumes(&mut app).len(), 1);

    // Dense map fog backs off local volumetric fog volume density cleanly.
    app.world_mut().resource_mut::<GlobalFogState>().map = Some(FogSpec {
        color: Vec3::splat(0.5),
        mode: FogMode::Linear {
            start: 0.0,
            end: 800.0,
        },
    });
    app.update();
    let vols = fog_volumes(&mut app);
    assert_eq!(vols.len(), 1);
    assert!(
        (vols[0].density_factor - VOLUMETRIC_TARGET_DENSITY * 0.6 * VOLUMETRIC_MIN_FRACTION).abs()
            < 1e-9
    );

    // When no local lights remain in PVS/range, fog volume and VolumetricFog are removed.
    app.world_mut()
        .resource_mut::<VisualLabRuntimeAssets>()
        .volumetric_local_lights_active = 0;
    app.update();
    assert!(fog_volumes(&mut app).is_empty());
    assert!(app.world().get::<VolumetricFog>(cam).is_none());

    // Re-activate, then Classic tears down VolumetricFog, FogVolume and HDR cleanly.
    app.world_mut()
        .resource_mut::<VisualLabRuntimeAssets>()
        .volumetric_local_lights_active = 1;
    app.update();
    assert!(app.world().get::<VolumetricFog>(cam).is_some());
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .set_preset(VisualPreset::Classic);
    app.update();
    assert!(fog_volumes(&mut app).is_empty());
    let w = app.world();
    assert!(w.get::<VolumetricFog>(cam).is_none());
    assert!(w.get::<Hdr>(cam).is_none());
}

#[test]
fn mip_bias_clamps_composes_with_taa_and_removes_cleanly() {
    let mut eff = EffectiveVisualLab {
        active: true,
        ..Default::default()
    };
    assert_eq!(resolved_mip_bias(&eff), None);
    eff.mip_bias = -0.5;
    assert_eq!(resolved_mip_bias(&eff), Some(-0.5));
    eff.mip_bias = -4.0;
    assert_eq!(resolved_mip_bias(&eff), Some(-1.5));
    eff.mip_bias = 3.0;
    assert_eq!(resolved_mip_bias(&eff), Some(0.5));
    eff.mip_bias = f32::NAN;
    assert_eq!(resolved_mip_bias(&eff), None);

    eff.aa_mode = VisualLabAaMode::Taa;
    eff.mip_bias = 0.0;
    assert_eq!(resolved_mip_bias(&eff), Some(-1.0));
    eff.mip_bias = -0.75;
    assert_eq!(resolved_mip_bias(&eff), Some(-1.75));
    eff.mip_bias = -1.5;
    assert_eq!(resolved_mip_bias(&eff), Some(-2.5));
    eff.mip_bias = 0.5;
    assert_eq!(resolved_mip_bias(&eff), Some(-0.5));

    let mut app = camera_app(VisualPreset::EtGold);
    let cam = app.world_mut().spawn(Camera3d::default()).id();
    app.update();
    assert!(app.world().get::<MipBias>(cam).is_none());

    // Manual mip bias without TAA.
    set_config(&mut app, |c| {
        c.enabled = true;
        c.mip_bias = -0.75;
    });
    app.update();
    assert!((app.world().get::<MipBias>(cam).unwrap().0 - (-0.75)).abs() < 1e-6);

    // Turning TAA on composes with TAA's -1.0 default (-1.75).
    set_config(&mut app, |c| c.aa_mode = VisualLabAaMode::Taa);
    app.update();
    assert!((app.world().get::<MipBias>(cam).unwrap().0 - (-1.75)).abs() < 1e-6);

    // Turning TAA back off preserves the manual -0.75 bias instead of clobbering it.
    set_config(&mut app, |c| c.aa_mode = VisualLabAaMode::Inherit);
    app.update();
    assert!((app.world().get::<MipBias>(cam).unwrap().0 - (-0.75)).abs() < 1e-6);

    // Resetting mip_bias to 0.0 removes MipBias cleanly.
    set_config(&mut app, |c| c.mip_bias = 0.0);
    app.update();
    assert!(app.world().get::<MipBias>(cam).is_none());

    // Classic / r_expEnabled 0 removes MipBias cleanly.
    set_config(&mut app, |c| c.mip_bias = -0.5);
    app.update();
    assert!(app.world().get::<MipBias>(cam).is_some());
    set_config(&mut app, |c| c.enabled = false);
    app.update();
    assert!(app.world().get::<MipBias>(cam).is_none());

    set_config(&mut app, |c| c.enabled = true);
    app.update();
    assert!(app.world().get::<MipBias>(cam).is_some());
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .set_preset(VisualPreset::Classic);
    app.update();
    assert!(app.world().get::<MipBias>(cam).is_none());
}

#[test]
fn motion_blur_coordinates_prepasses_across_taa_ssr_ssao_and_classic() {
    let mut app = camera_app(VisualPreset::EtGold);
    {
        let mut s = app.world_mut().resource_mut::<RenderSettings>();
        s.overrides.ssao = Some(false);
        s.overrides.water_quality = Some(0);
    }
    let cam = app.world_mut().spawn(Camera3d::default()).id();
    app.update();
    assert!(app.world().get::<MotionBlur>(cam).is_none());
    assert!(app.world().get::<MotionVectorPrepass>(cam).is_none());
    assert!(app.world().get::<DepthPrepass>(cam).is_none());

    // Enable MotionBlur alone -> shutter_angle = scale * 0.5, samples = 2, plus both prepasses.
    set_config(&mut app, |c| {
        c.enabled = true;
        c.motion_blur = 0.6;
    });
    app.update();
    {
        let w = app.world();
        let mb = w.get::<MotionBlur>(cam).expect("motion blur attached");
        assert!((mb.shutter_angle - 0.3).abs() < 1e-6);
        assert_eq!(mb.samples, 2);
        assert!(w.get::<MotionVectorPrepass>(cam).is_some());
        assert!(w.get::<DepthPrepass>(cam).is_some());
    }

    // Enable TAA alongside MotionBlur, then disable TAA -> MotionVectorPrepass stays for blur.
    set_config(&mut app, |c| c.aa_mode = VisualLabAaMode::Taa);
    app.update();
    set_config(&mut app, |c| c.aa_mode = VisualLabAaMode::Inherit);
    app.update();
    {
        let w = app.world();
        assert!(w.get::<TemporalAntiAliasing>(cam).is_none());
        assert!(w.get::<MotionBlur>(cam).is_some());
        assert!(w.get::<MotionVectorPrepass>(cam).is_some());
        assert!(w.get::<DepthPrepass>(cam).is_some());
    }

    // Enable TAA + SSR, then disable MotionBlur -> TAA keeps MotionVectorPrepass & DepthPrepass.
    set_config(&mut app, |c| {
        c.aa_mode = VisualLabAaMode::Taa;
        c.ssr = true;
    });
    app.update();
    set_config(&mut app, |c| c.motion_blur = 0.0);
    app.update();
    {
        let w = app.world();
        assert!(w.get::<MotionBlur>(cam).is_none());
        assert!(w.get::<MotionVectorPrepass>(cam).is_some());
        assert!(w.get::<DepthPrepass>(cam).is_some());
    }

    // Disable TAA while SSR remains on -> MotionVectorPrepass removed, DepthPrepass kept.
    set_config(&mut app, |c| c.aa_mode = VisualLabAaMode::Inherit);
    app.update();
    {
        let w = app.world();
        assert!(w.get::<MotionVectorPrepass>(cam).is_none());
        assert!(w.get::<DepthPrepass>(cam).is_some());
    }

    // Disable SSR with SSAO enabled -> DepthPrepass kept for SSAO; Classic removes everything.
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .overrides
        .ssao = Some(true);
    set_config(&mut app, |c| {
        c.ssr = false;
        c.motion_blur = 0.5;
    });
    app.update();
    assert!(app.world().get::<MotionBlur>(cam).is_some());
    set_config(&mut app, |c| c.motion_blur = 0.0);
    app.update();
    assert!(app.world().get::<MotionVectorPrepass>(cam).is_none());
    assert!(app.world().get::<DepthPrepass>(cam).is_some());

    // Classic bypasses motion blur & prepasses completely.
    set_config(&mut app, |c| c.motion_blur = 1.0);
    app.update();
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .set_preset(VisualPreset::Classic);
    app.update();
    let w = app.world();
    assert!(w.get::<MotionBlur>(cam).is_none());
    assert!(w.get::<MotionVectorPrepass>(cam).is_none());
    assert!(w.get::<DepthPrepass>(cam).is_none());
}

#[test]
fn shadow_filter_and_contact_shadow_depth_prepass_switch_and_bypass_cleanly() {
    let mut app = camera_app(VisualPreset::EtGold);
    {
        let mut s = app.world_mut().resource_mut::<RenderSettings>();
        s.overrides.ssao = Some(false);
        s.overrides.water_quality = Some(0);
    }
    let cam = app.world_mut().spawn(Camera3d::default()).id();
    app.world_mut()
        .resource_mut::<VisualLabRuntimeAssets>()
        .has_sun = true;
    app.update();
    // Default ET Gold graduates Gaussian shadow filtering without requiring `r_expEnabled 1`,
    // while deprecated contact shadows stay Off (no DepthPrepass on dry maps).
    assert_eq!(
        app.world().get::<ShadowFilteringMethod>(cam),
        Some(&ShadowFilteringMethod::Gaussian)
    );
    assert!(app.world().get::<DepthPrepass>(cam).is_none());

    // Disabling shadow filtering drops ShadowFilteringMethod cleanly.
    set_config(&mut app, |c| {
        c.shadow_filter = VisualLabShadowFilter::Inherit;
        c.contact_shadows = false;
    });
    app.update();
    assert!(app.world().get::<ShadowFilteringMethod>(cam).is_none());
    assert!(app.world().get::<DepthPrepass>(cam).is_none());

    // Switch through Hardware2x2, Gaussian, Temporal, and enable contact shadows.
    for (mode, expected) in [
        (
            VisualLabShadowFilter::Hardware2x2,
            ShadowFilteringMethod::Hardware2x2,
        ),
        (
            VisualLabShadowFilter::Gaussian,
            ShadowFilteringMethod::Gaussian,
        ),
        (
            VisualLabShadowFilter::Temporal,
            ShadowFilteringMethod::Temporal,
        ),
    ] {
        set_config(&mut app, |c| {
            c.enabled = true;
            c.shadow_filter = mode;
            c.contact_shadows = true;
        });
        app.update();
        let w = app.world();
        assert_eq!(w.get::<ShadowFilteringMethod>(cam), Some(&expected));
        assert!(w.get::<DepthPrepass>(cam).is_some());
    }

    // No q3map_sun -> contact shadows drop DepthPrepass, while ShadowFilteringMethod remains.
    app.world_mut()
        .resource_mut::<VisualLabRuntimeAssets>()
        .has_sun = false;
    app.update();
    assert!(app.world().get::<DepthPrepass>(cam).is_none());
    assert_eq!(
        app.world().get::<ShadowFilteringMethod>(cam),
        Some(&ShadowFilteringMethod::Temporal)
    );

    // r_shadowQuality 0 -> both ShadowFilteringMethod and contact-shadow DepthPrepass bypass.
    app.world_mut()
        .resource_mut::<VisualLabRuntimeAssets>()
        .has_sun = true;
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .overrides
        .shadow_quality = Some(0);
    app.update();
    assert!(app.world().get::<ShadowFilteringMethod>(cam).is_none());
    assert!(app.world().get::<DepthPrepass>(cam).is_none());

    // Restore shadows, set Inherit -> restores Bevy default (component removed); Classic bypasses.
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .overrides
        .shadow_quality = None;
    set_config(&mut app, |c| {
        c.shadow_filter = VisualLabShadowFilter::Inherit
    });
    app.update();
    assert!(app.world().get::<ShadowFilteringMethod>(cam).is_none());
    assert!(app.world().get::<DepthPrepass>(cam).is_some());

    set_config(&mut app, |c| {
        c.shadow_filter = VisualLabShadowFilter::Gaussian;
        c.contact_shadows = true;
    });
    app.update();
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .set_preset(VisualPreset::Classic);
    app.update();
    let w = app.world();
    assert!(w.get::<ShadowFilteringMethod>(cam).is_none());
    assert!(w.get::<DepthPrepass>(cam).is_none());
}

#[test]
fn sky_ibl_detaches_generator_after_bake_and_updates_intensity_in_place() {
    let mut app = camera_app(VisualPreset::EtGold);
    app.init_resource::<Assets<Image>>();
    let cam = app.world_mut().spawn(Camera3d::default()).id();
    let cube1 = app
        .world_mut()
        .resource_mut::<Assets<Image>>()
        .add(Image::default());
    let cube2 = app
        .world_mut()
        .resource_mut::<Assets<Image>>()
        .add(Image::default());
    let diffuse = app
        .world_mut()
        .resource_mut::<Assets<Image>>()
        .add(Image::default());
    let specular = app
        .world_mut()
        .resource_mut::<Assets<Image>>()
        .add(Image::default());

    app.world_mut()
        .resource_mut::<VisualLabRuntimeAssets>()
        .ibl_cubemap = Some(cube1.clone());
    set_config(&mut app, |c| {
        c.enabled = true;
        c.ibl = true;
        c.ibl_intensity = 1.0;
    });

    // Frame 0: attaches `GeneratedEnvironmentMapLight` for the new cubemap.
    app.update();
    assert!(
        app.world()
            .get::<GeneratedEnvironmentMapLight>(cam)
            .is_some()
    );

    // Simulate Bevy's `generate_environment_map_light` inserting `EnvironmentMapLight`.
    app.world_mut().entity_mut(cam).insert(EnvironmentMapLight {
        diffuse_map: diffuse.clone(),
        specular_map: specular.clone(),
        intensity: 650.0,
        rotation: Quat::IDENTITY,
        affects_lightmapped_mesh_diffuse: false,
    });

    // After `IBL_BAKE_READY_RENDER_FRAMES` ticks with `EnvironmentMapLight` present,
    // `GeneratedEnvironmentMapLight` is removed while `EnvironmentMapLight` stays attached.
    for _ in 0..IBL_BAKE_READY_RENDER_FRAMES {
        app.update();
    }
    assert!(
        app.world()
            .get::<GeneratedEnvironmentMapLight>(cam)
            .is_none(),
        "static sky IBL generator must be removed after baking"
    );
    assert!(app.world().get::<EnvironmentMapLight>(cam).is_some());

    // Adjusting `r_expIblIntensity` updates `EnvironmentMapLight::intensity` in place
    // without re-attaching `GeneratedEnvironmentMapLight`.
    set_config(&mut app, |c| c.ibl_intensity = 0.5);
    app.update();
    assert!(
        app.world()
            .get::<GeneratedEnvironmentMapLight>(cam)
            .is_none()
    );
    let env = app.world().get::<EnvironmentMapLight>(cam).unwrap();
    assert!((env.intensity - 325.0).abs() < 1e-4);

    // Switching to a new map cubemap re-attaches `GeneratedEnvironmentMapLight`, keeps
    // `EnvironmentMapLight`, and removes the generator again once filtered.
    app.world_mut()
        .resource_mut::<VisualLabRuntimeAssets>()
        .ibl_cubemap = Some(cube2.clone());
    app.update();
    assert_eq!(
        app.world()
            .get::<GeneratedEnvironmentMapLight>(cam)
            .map(|g| g.environment_map.id()),
        Some(cube2.id())
    );
    assert!(app.world().get::<EnvironmentMapLight>(cam).is_some());
    for _ in 0..IBL_BAKE_READY_RENDER_FRAMES {
        app.update();
    }
    assert!(
        app.world()
            .get::<GeneratedEnvironmentMapLight>(cam)
            .is_none()
    );
    assert!(app.world().get::<EnvironmentMapLight>(cam).is_some());
}

#[test]
fn taa_history_preserved_on_unrelated_updates_and_local_volumetric_holds_transient_gaps() {
    use std::time::Duration;

    let mut app = camera_app(VisualPreset::EtGold);
    app.init_resource::<Time>();
    let cam = app.world_mut().spawn(Camera3d::default()).id();
    set_config(&mut app, |c| {
        c.enabled = true;
        c.aa_mode = VisualLabAaMode::Taa;
        c.volumetric_local_lights = true;
    });
    app.world_mut()
        .resource_mut::<VisualLabRuntimeAssets>()
        .volumetric_local_lights_active = 1;
    app.update();

    // Simulate Bevy clearing `TemporalAntiAliasing::reset` after the initial frame.
    app.world_mut()
        .get_mut::<TemporalAntiAliasing>(cam)
        .expect("TAA attached")
        .reset = false;
    let vol_ent = app
        .world()
        .resource::<VisualLabRuntimeAssets>()
        .volumetric_volume
        .expect("FogVolume spawned");
    assert!(app.world().get::<VolumetricFog>(cam).is_some());

    // Unrelated Visual Lab update (CAS sharpen) must not overwrite TAA with `reset: true`.
    set_config(&mut app, |c| c.sharpen = 0.35);
    app.update();
    assert!(
        !app.world()
            .get::<TemporalAntiAliasing>(cam)
            .expect("TAA still attached")
            .reset,
        "unrelated camera update reset TAA history"
    );

    // Transient 1 -> 0 combat-light gap within `LOCAL_VOLUMETRIC_HOLD_SECS` keeps both
    // `VolumetricFog` and the same `VisualLabFogVolume` entity alive without thrashing.
    app.world_mut()
        .resource_mut::<VisualLabRuntimeAssets>()
        .volumetric_local_lights_active = 0;
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_secs_f32(0.5));
    app.update();
    assert!(app.world().get::<VolumetricFog>(cam).is_some());
    assert_eq!(
        app.world()
            .resource::<VisualLabRuntimeAssets>()
            .volumetric_volume,
        Some(vol_ent)
    );
    assert!(!app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);

    // Once the hold expires with no active local lights, VolumetricFog & FogVolume tear down
    // cleanly without resetting TAA.
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_secs_f32(LOCAL_VOLUMETRIC_HOLD_SECS + 0.5));
    app.update();
    assert!(app.world().get::<VolumetricFog>(cam).is_none());
    assert!(fog_volumes(&mut app).is_empty());
    assert!(!app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
}

#[test]
fn motion_vectors_cvar_attaches_and_detaches_cleanly_across_classic_and_disabled() {
    let mut app = camera_app(VisualPreset::EtGold);
    let cam = app.world_mut().spawn(Camera3d::default()).id();
    app.update();
    assert!(app.world().get::<MotionVectorPrepass>(cam).is_none());
    assert!(app.world().get::<MotionBlur>(cam).is_none());

    // `r_expMotionVectors 1` alone attaches `MotionVectorPrepass` without TAA or MotionBlur.
    set_config(&mut app, |c| {
        c.enabled = true;
        c.motion_vectors = true;
    });
    app.update();
    assert!(app.world().get::<MotionVectorPrepass>(cam).is_some());
    assert!(app.world().get::<TemporalAntiAliasing>(cam).is_none());
    assert!(app.world().get::<MotionBlur>(cam).is_none());

    // Enabling then disabling TAA keeps `MotionVectorPrepass` while `r_expMotionVectors 1`.
    set_config(&mut app, |c| c.aa_mode = VisualLabAaMode::Taa);
    app.update();
    assert!(app.world().get::<TemporalAntiAliasing>(cam).is_some());
    set_config(&mut app, |c| c.aa_mode = VisualLabAaMode::Inherit);
    app.update();
    assert!(app.world().get::<TemporalAntiAliasing>(cam).is_none());
    assert!(app.world().get::<MotionVectorPrepass>(cam).is_some());

    // `r_expMotionVectors 0` detaches `MotionVectorPrepass` cleanly.
    set_config(&mut app, |c| c.motion_vectors = false);
    app.update();
    assert!(app.world().get::<MotionVectorPrepass>(cam).is_none());

    // `r_expEnabled 0` detaches `MotionVectorPrepass` and `MotionBlur`.
    set_config(&mut app, |c| {
        c.motion_vectors = true;
        c.motion_blur = 0.5;
    });
    app.update();
    assert!(app.world().get::<MotionVectorPrepass>(cam).is_some());
    assert!(app.world().get::<MotionBlur>(cam).is_some());
    set_config(&mut app, |c| c.enabled = false);
    app.update();
    assert!(app.world().get::<MotionVectorPrepass>(cam).is_none());
    assert!(app.world().get::<MotionBlur>(cam).is_none());

    // `VisualPreset::Classic` detaches `MotionVectorPrepass` and `MotionBlur`.
    set_config(&mut app, |c| c.enabled = true);
    app.update();
    assert!(app.world().get::<MotionVectorPrepass>(cam).is_some());
    assert!(app.world().get::<MotionBlur>(cam).is_some());
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .set_preset(VisualPreset::Classic);
    app.update();
    assert!(app.world().get::<MotionVectorPrepass>(cam).is_none());
    assert!(app.world().get::<MotionBlur>(cam).is_none());
}

#[test]
fn camera_hard_cuts_reset_taa_and_suppress_cut_frame_blur() {
    let mut app = camera_app(VisualPreset::EtGold);
    app.init_resource::<LiveFrame>()
        .init_resource::<ClientGameSession>()
        .init_resource::<ZoomOverlayState>()
        .init_resource::<Time>()
        .add_systems(PostUpdate, sync_camera_motion_history_system);

    let initial_gt = GlobalTransform::from_translation(Vec3::ZERO);
    let cam = app
        .world_mut()
        .spawn((
            Camera3d::default(),
            initial_gt,
            PreviousViewData {
                view_from_world: Mat4::from_translation(Vec3::new(999.0, 0.0, 0.0)),
                clip_from_world: Mat4::IDENTITY,
                unjittered_clip_from_world: Mat4::IDENTITY,
                clip_from_view: Mat4::IDENTITY,
                world_from_clip: Mat4::IDENTITY,
                view_from_clip: Mat4::IDENTITY,
            },
        ))
        .id();
    set_config(&mut app, |c| {
        c.enabled = true;
        c.motion_vectors = true;
        c.aa_mode = VisualLabAaMode::Taa;
        c.motion_blur = 0.6;
    });
    app.update();

    // Clear initial TAA reset and verify steady frame keeps TAA history + normal blur.
    app.world_mut()
        .get_mut::<TemporalAntiAliasing>(cam)
        .unwrap()
        .reset = false;
    app.update();
    assert!(!app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
    assert!((app.world().get::<MotionBlur>(cam).unwrap().shutter_angle - 0.3).abs() < 1e-5);

    // 1. Single-frame camera jump > 128 Quake units resets TAA, snaps PreviousViewData, and
    // suppresses MotionBlur for the cut frame.
    let jumped_gt = GlobalTransform::from_translation(Vec3::new(
        TELEPORT_RESET_DISTANCE_UNITS + 32.0,
        0.0,
        0.0,
    ));
    *app.world_mut().get_mut::<GlobalTransform>(cam).unwrap() = jumped_gt;
    app.update();
    assert!(app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
    assert_eq!(
        app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
        0.0
    );
    let snapped_view = app
        .world()
        .get::<PreviousViewData>(cam)
        .unwrap()
        .view_from_world;
    assert_eq!(snapped_view, Mat4::from(jumped_gt.affine().inverse()));

    // Next steady frame restores normal blur and preserves TAA history.
    app.world_mut()
        .get_mut::<TemporalAntiAliasing>(cam)
        .unwrap()
        .reset = false;
    app.update();
    assert!(!app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
    assert!((app.world().get::<MotionBlur>(cam).unwrap().shutter_angle - 0.3).abs() < 1e-5);

    // 2. Map change resets TAA and suppresses blur for the cut frame.
    app.world_mut().resource_mut::<LoadedMapAssets>().map_name = Some("goldrush".into());
    app.update();
    assert!(app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
    assert_eq!(
        app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
        0.0
    );

    // 3. Live `EF_TELEPORT_BIT` flip & spectator follow-target switch trigger hard cuts.
    let clipmap = etgold_physics::ClipMap::empty();
    let mut ps = etgold_net::PlayerState {
        client_num: 1,
        command_time: 100,
        ..Default::default()
    };
    app.world_mut().resource_mut::<LiveFrame>().active = true;
    app.world_mut()
        .resource_mut::<ClientGameSession>()
        .cgame
        .prediction
        .predict_player_state(&ps, 100, &clipmap, &[]);
    app.update();
    app.world_mut()
        .get_mut::<TemporalAntiAliasing>(cam)
        .unwrap()
        .reset = false;
    app.update();
    assert!(!app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
    assert!((app.world().get::<MotionBlur>(cam).unwrap().shutter_angle - 0.3).abs() < 1e-5);

    // Flip `EF_TELEPORT_BIT`: resets TAA and zeroes cut-frame motion blur.
    ps.e_flags ^= etgold_cgame::EF_TELEPORT_BIT;
    ps.command_time = 150;
    app.world_mut()
        .resource_mut::<ClientGameSession>()
        .cgame
        .prediction
        .predict_player_state(&ps, 150, &clipmap, &[]);
    app.update();
    assert!(app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
    assert_eq!(
        app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
        0.0
    );

    // Switch spectator follow target (`client_num`): resets TAA and zeroes cut-frame blur.
    app.world_mut()
        .get_mut::<TemporalAntiAliasing>(cam)
        .unwrap()
        .reset = false;
    app.update();
    assert!(!app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
    ps.client_num = 2;
    ps.command_time = 200;
    app.world_mut()
        .resource_mut::<ClientGameSession>()
        .cgame
        .prediction
        .predict_player_state(&ps, 200, &clipmap, &[]);
    app.update();
    assert!(app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
    assert_eq!(
        app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
        0.0
    );

    // 4. Non-finite camera GlobalTransform triggers hard cut without panicking.
    app.world_mut()
        .get_mut::<TemporalAntiAliasing>(cam)
        .unwrap()
        .reset = false;
    *app.world_mut().get_mut::<GlobalTransform>(cam).unwrap() =
        GlobalTransform::from_translation(Vec3::NAN);
    app.update();
    assert!(app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);
    assert_eq!(
        app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
        0.0
    );
}

#[test]
fn scoped_view_and_extreme_flicks_protect_motion_blur_readability() {
    use std::f32::consts::FRAC_PI_2;
    use std::time::Duration;

    // Pure helper checks: steady pan keeps full shutter, extreme flick clamps aggressively.
    let base = effective_motion_blur_shutter(1.0, false, false, 0.01, 1.0 / 60.0);
    assert!((base - 0.5).abs() < 1e-6);
    let flick = effective_motion_blur_shutter(1.0, false, false, FRAC_PI_2, 1.0 / 60.0);
    assert!(
        flick > 0.0 && flick < 0.05,
        "flick shutter not clamped: {flick}"
    );
    assert_eq!(
        effective_motion_blur_shutter(1.0, true, false, 0.0, 1.0 / 60.0),
        0.0
    );
    assert_eq!(
        effective_motion_blur_shutter(1.0, false, true, 0.0, 1.0 / 60.0),
        0.0
    );

    let mut app = camera_app(VisualPreset::EtGold);
    app.init_resource::<ZoomOverlayState>()
        .init_resource::<Time>()
        .add_systems(PostUpdate, sync_camera_motion_history_system);
    let cam = app
        .world_mut()
        .spawn((
            Camera3d::default(),
            GlobalTransform::IDENTITY,
            Projection::Perspective(PerspectiveProjection {
                fov: 70.0_f32.to_radians(),
                aspect_ratio: 16.0 / 9.0,
                ..default()
            }),
        ))
        .id();
    set_config(&mut app, |c| {
        c.enabled = true;
        c.aa_mode = VisualLabAaMode::Taa;
        c.motion_blur = 0.8;
    });
    app.update();
    app.world_mut()
        .get_mut::<TemporalAntiAliasing>(cam)
        .unwrap()
        .reset = false;
    app.update();
    assert!((app.world().get::<MotionBlur>(cam).unwrap().shutter_angle - 0.4).abs() < 1e-5);

    // Sniper scope suppresses MotionBlur to 0.0 and triggers TAA cut reset on entry.
    app.world_mut().resource_mut::<ZoomOverlayState>().scoped = true;
    app.update();
    assert_eq!(
        app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
        0.0
    );
    assert!(app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);

    // Holding scope keeps MotionBlur suppressed without re-resetting TAA.
    app.world_mut()
        .get_mut::<TemporalAntiAliasing>(cam)
        .unwrap()
        .reset = false;
    app.update();
    assert_eq!(
        app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
        0.0
    );
    assert!(!app.world().get::<TemporalAntiAliasing>(cam).unwrap().reset);

    // Binoculars also suppress MotionBlur cleanly.
    {
        let mut z = app.world_mut().resource_mut::<ZoomOverlayState>();
        z.scoped = false;
        z.binoculars = true;
    }
    app.update();
    assert_eq!(
        app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
        0.0
    );

    // Unscoping restores hipfire blur on the steady frame after the zoom-out cut.
    app.world_mut()
        .resource_mut::<ZoomOverlayState>()
        .binoculars = false;
    app.update();
    assert_eq!(
        app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
        0.0
    );
    app.update();
    assert!((app.world().get::<MotionBlur>(cam).unwrap().shutter_angle - 0.4).abs() < 1e-5);

    // Narrow perspective FOV (< 44.5 deg horizontal) also suppresses MotionBlur even without
    // `ZoomOverlayState` flags.
    *app.world_mut().get_mut::<Projection>(cam).unwrap() =
        Projection::Perspective(PerspectiveProjection {
            fov: 20.0_f32.to_radians(),
            aspect_ratio: 16.0 / 9.0,
            ..default()
        });
    app.update();
    assert_eq!(
        app.world().get::<MotionBlur>(cam).unwrap().shutter_angle,
        0.0
    );

    // Restore wide FOV, settle, then simulate a 90-deg flick in 16 ms -> shutter clamped.
    *app.world_mut().get_mut::<Projection>(cam).unwrap() =
        Projection::Perspective(PerspectiveProjection {
            fov: 70.0_f32.to_radians(),
            aspect_ratio: 16.0 / 9.0,
            ..default()
        });
    app.update();
    app.update();
    assert!((app.world().get::<MotionBlur>(cam).unwrap().shutter_angle - 0.4).abs() < 1e-5);
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_secs_f32(1.0 / 60.0));
    *app.world_mut().get_mut::<GlobalTransform>(cam).unwrap() =
        GlobalTransform::from_rotation(Quat::from_rotation_y(FRAC_PI_2));
    app.update();
    let clamped = app.world().get::<MotionBlur>(cam).unwrap().shutter_angle;
    assert!(
        clamped > 0.0 && clamped < 0.05,
        "expected clamped flick shutter, got {clamped}"
    );
}

mod depth_prepass_tests {
    use std::sync::Arc;

    use bevy::light::DirectionalLightShadowMap;
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspHeader, BspMap, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };

    use super::super::*;
    use crate::render::presets::apply_render_settings_system;

    fn profile_for(tier: HardwareTier) -> HardwareProfileState {
        let mut state = HardwareProfileState::default();
        state.recommendation.tier = tier;
        state
    }

    fn bsp_with_clusters(num_clusters: i32) -> Arc<BspMap> {
        Arc::new(BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: Vec::new(),
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid {
                origin: glam::Vec3::ZERO,
                cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
                bounds: [0, 0, 0],
                cells: Vec::new(),
            },
            vis_data: BspVisData {
                num_vecs: num_clusters,
                vec_size: 1,
                vecs: Vec::new(),
            },
        })
    }

    fn depth_policy_app(preset: VisualPreset) -> App {
        let mut app = App::new();
        app.insert_resource(RenderSettings::with_preset(preset))
            .init_resource::<GlobalAmbientLight>()
            .init_resource::<DirectionalLightShadowMap>()
            .init_resource::<LoadedMapAssets>()
            .init_resource::<GlobalFogState>()
            .init_resource::<VisualLabConfig>()
            .init_resource::<VisualLabDiagnostics>()
            .init_resource::<VisualLabRuntimeAssets>()
            .add_systems(
                Update,
                (
                    apply_render_settings_system,
                    apply_visual_lab_camera_system.after(apply_render_settings_system),
                ),
            );
        app
    }

    #[test]
    fn early_z_policy_respects_preset_hardware_tier_and_interior_cluster_threshold() {
        let early_z = early_z_depth_prepass_enabled;
        let below = INTERIOR_DEPTH_PREPASS_MIN_CLUSTERS - 1;
        let at_threshold = INTERIOR_DEPTH_PREPASS_MIN_CLUSTERS;

        // ET Gold keeps early-Z active on Mid+ GPUs even on dry / empty scenes.
        assert!(early_z(VisualPreset::EtGold, Some(HardwareTier::High), 0));
        assert!(early_z(VisualPreset::EtGold, Some(HardwareTier::Mid), 0));

        // Low / Software tiers intentionally skip early-Z on dry maps (2012 iGPU budget).
        assert!(!early_z(
            VisualPreset::EtGold,
            Some(HardwareTier::Low),
            1024
        ));
        assert!(!early_z(
            VisualPreset::EtGold,
            Some(HardwareTier::Software),
            1024
        ));

        // Unprobed hardware falls back to the interior-heavy BSP cluster threshold.
        assert!(!early_z(VisualPreset::EtGold, None, below));
        assert!(early_z(VisualPreset::EtGold, None, at_threshold));

        // Classic never forces early-Z regardless of hardware tier or map complexity.
        for tier in [
            None,
            Some(HardwareTier::High),
            Some(HardwareTier::Mid),
            Some(HardwareTier::Low),
            Some(HardwareTier::Software),
        ] {
            assert!(!early_z(VisualPreset::Classic, tier, 1024));
        }
    }

    #[test]
    fn camera_depth_prepass_tracks_mid_high_low_tiers_and_classic_on_dry_maps() {
        let mut app = depth_policy_app(VisualPreset::EtGold);
        {
            let mut s = app.world_mut().resource_mut::<RenderSettings>();
            s.overrides.ssao = Some(false);
            // Mid-tier default reflective water (`r_waterQuality 1`): previously stripped
            // DepthPrepass on dry maps.
            s.overrides.water_quality = Some(1);
        }
        app.insert_resource(profile_for(HardwareTier::Mid));
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        app.update();
        assert!(app.world().get::<DepthPrepass>(cam).is_some());

        // Switching to Low tier + Classic water on a dry map removes DepthPrepass for 2012 iGPUs.
        app.world_mut()
            .resource_mut::<HardwareProfileState>()
            .recommendation
            .tier = HardwareTier::Low;
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .water_quality = Some(0);
        app.update();
        assert!(app.world().get::<DepthPrepass>(cam).is_none());

        // Explicitly enabling high-quality water (`r_waterQuality 2`) still enables DepthPrepass
        // even on Low tier because water depth sampling requires it.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .water_quality = Some(2);
        app.update();
        assert!(app.world().get::<DepthPrepass>(cam).is_some());

        // Classic strips DepthPrepass even on High tier.
        app.world_mut()
            .resource_mut::<HardwareProfileState>()
            .recommendation
            .tier = HardwareTier::High;
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        assert!(app.world().get::<DepthPrepass>(cam).is_none());
    }

    #[test]
    fn unprobed_interior_heavy_bsp_enables_depth_prepass_under_et_gold_only() {
        let mut app = depth_policy_app(VisualPreset::EtGold);
        {
            let mut s = app.world_mut().resource_mut::<RenderSettings>();
            s.overrides.ssao = Some(false);
            s.overrides.water_quality = Some(0);
        }
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        app.update();
        assert!(app.world().get::<DepthPrepass>(cam).is_none());

        // Loading an interior-heavy BSP (>= 256 PVS clusters) activates early-Z DepthPrepass.
        app.world_mut().resource_mut::<LoadedMapAssets>().bsp = Some(bsp_with_clusters(512));
        app.update();
        assert!(app.world().get::<DepthPrepass>(cam).is_some());

        // Switching to Classic disables DepthPrepass cleanly on the same map.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        assert!(app.world().get::<DepthPrepass>(cam).is_none());
    }
}
