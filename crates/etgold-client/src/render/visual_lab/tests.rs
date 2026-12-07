use bevy::anti_alias::taa::TemporalAntiAliasing;
use bevy::asset::AssetPlugin;
use bevy::camera::Hdr;
use bevy::core_pipeline::prepass::{DeferredPrepass, DepthPrepass, MotionVectorPrepass};
use bevy::ecs::message::MessageReader;
use bevy::pbr::ScreenSpaceReflections;
use bevy::prelude::*;
use bevy::render::camera::{MipBias, TemporalJitter};
use etgold_cvar::{CvarFlags, CvarRegistry};
use image::RgbaImage;

use super::*;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::fog::GlobalFogState;
use crate::render::material::{
    Q3_EXP_DIR_LIGHTGRID, Q3_EXP_IBL, Q3_META_BAKED_METAL, Q3EnhancedExtension, Q3EnhancedMaterial,
};
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::sky::SkyPortalState;

#[test]
fn graduated_et_gold_defaults_enable_core_winners_and_classic_bypasses_all() {
    let mut reg = CvarRegistry::new();
    for &(name, val) in VISUAL_LAB_CVARS {
        let _ = reg.register(name, val, CvarFlags::ARCHIVE);
    }
    let cfg = VisualLabConfig::from_registry(&reg);
    assert_eq!(cfg, VisualLabConfig::default());
    assert!(
        !cfg.enabled,
        "experimental master switch stays Off by default"
    );
    assert_eq!(
        cfg.graduated_feature_count(),
        GRADUATED_VISUAL_LAB_CVARS.len()
    );
    assert_eq!(cfg.experimental_feature_count(), 0);
    assert_eq!(
        cfg.enabled_feature_count(),
        GRADUATED_VISUAL_LAB_CVARS.len()
    );

    // Default ET Gold activates lean graduated features without requiring `r_expEnabled = 1`,
    // while keeping deprecated and opt-in experimental features strictly OFF.
    let eff_gold = cfg.effective(VisualPreset::EtGold, Some("oasis"));
    assert!(eff_gold.active);
    assert!(eff_gold.ibl);
    assert!(eff_gold.dir_lightgrid);
    assert!(eff_gold.micro_detail);
    assert!(eff_gold.weather_surfaces);
    assert!(eff_gold.sky_atmosphere);
    assert!(eff_gold.pbr_sidecars);
    assert!(eff_gold.alpha_shadows);
    assert_eq!(eff_gold.shadow_filter, VisualLabShadowFilter::Gaussian);
    assert!(eff_gold.lightmap_ao > 0.0);
    assert!(eff_gold.hybrid_sun > 0.0);
    assert!(eff_gold.aerial_perspective > 0.0);
    assert!(eff_gold.interior_lights);
    assert!(eff_gold.foliage);
    assert!(eff_gold.water_splashes);
    assert!(eff_gold.ambient_particles);
    assert!(eff_gold.thermal_shimmer);
    // Deprecated features default Off and require r_expEnabled = 1.
    assert!(!eff_gold.multi_scale_normals);
    assert!(!eff_gold.pom);
    assert_eq!(eff_gold.aa_mode, VisualLabAaMode::Inherit);
    assert_eq!(eff_gold.sharpen, 0.0);
    assert_eq!(eff_gold.patch_subdivisions, 0);
    assert_eq!(eff_gold.mip_bias, 0.0);
    assert!(!eff_gold.contact_shadows);
    assert!(!eff_gold.material_realism);
    assert!(!eff_gold.deluxemaps);
    assert!(!eff_gold.volumetric_fog);
    assert!(!eff_gold.volumetric_local_lights);
    assert!(!eff_gold.ssr);
    assert!(!eff_gold.crt);
    assert_eq!(eff_gold.mood_preset, VisualLabMoodPreset::Map);
    assert_eq!(eff_gold.motion_blur, 0.0);
    assert!(!eff_gold.ray_tracing);
    assert_eq!(eff_gold.tonemap, VisualLabTonemap::Inherit);

    // Classic preset strictly disables all graduated + experimental features (pure SDR stock ET).
    assert_eq!(
        cfg.effective(VisualPreset::Classic, Some("oasis")),
        EffectiveVisualLab::default()
    );

    // Turning all graduated + experimental toggles off yields an inactive all-off state.
    let all_off = VisualLabConfig::all_off();
    assert_eq!(all_off.enabled_feature_count(), 0);
    assert!(
        !all_off
            .effective(VisualPreset::EtGold, Some("oasis"))
            .active
    );

    // Enable everything, verify Classic preset and per-map opt-out both force all-off.
    let mut all_on = VisualLabConfig {
        enabled: true,
        disabled_maps: "bremen, custom_indoor".to_owned(),
        ibl: true,
        dir_lightgrid: true,
        volumetric_fog: true,
        light_flicker: true,
        dynamic_shadows: true,
        micro_detail: true,
        multi_scale_normals: true,
        pom: true,
        weather_surfaces: true,
        foliage: true,
        water_depth: true,
        underwater_fx: true,
        ssr: true,
        aa_mode: VisualLabAaMode::Smaa,
        sharpen: 0.5,
        patch_subdivisions: 2,
        soft_particles: true,
        combat_debris: true,
        sky_atmosphere: true,
        pbr_sidecars: true,
        particle_lighting: true,
        water_tessellation: 2,
        water_waves: true,
        alpha_shadows: true,
        volumetric_local_lights: true,
        mip_bias: -0.5,
        motion_blur: 0.4,
        shadow_filter: VisualLabShadowFilter::Gaussian,
        contact_shadows: true,
        tinted_glass_shadows: true,
        mood_preset: VisualLabMoodPreset::GoldenHour,
        ray_tracing: true,
        vrr: true,
        motion_vectors: true,
        smooth_animations: true,
        crt: true,
        lightmap_ao: 0.85,
        hybrid_sun: 0.72,
        material_realism: true,
        aerial_perspective: 0.28,
        interior_lights: true,
        deluxemaps: true,
        tonemap: VisualLabTonemap::AgX,
        contrast: 1.05,
        saturation: 1.15,
        water_splashes: true,
        ambient_particles: true,
        thermal_shimmer: true,
        ..Default::default()
    };
    assert_eq!(all_on.enabled_feature_count(), 48);
    assert!(all_on.effective(VisualPreset::EtGold, Some("oasis")).active);
    assert_eq!(
        all_on.effective(VisualPreset::Classic, Some("oasis")),
        EffectiveVisualLab::default()
    );
    assert_eq!(
        all_on.effective(VisualPreset::EtGold, Some("maps/bremen.bsp")),
        EffectiveVisualLab::default()
    );
    assert_eq!(
        all_on.effective(VisualPreset::EtGold, Some("CUSTOM_INDOOR")),
        EffectiveVisualLab::default()
    );

    // Disabling `r_expEnabled` turns off every experimental & deprecated opt-in while keeping
    // graduated ET Gold core enhancements active.
    all_on.enabled = false;
    let eff_no_exp = all_on.effective(VisualPreset::EtGold, Some("oasis"));
    assert!(eff_no_exp.active);
    assert!(
        eff_no_exp.ibl
            && eff_no_exp.micro_detail
            && eff_no_exp.alpha_shadows
            && eff_no_exp.foliage
            && eff_no_exp.hybrid_sun > 0.0
            && eff_no_exp.interior_lights
            && eff_no_exp.water_splashes
            && eff_no_exp.ambient_particles
            && eff_no_exp.thermal_shimmer
    );
    assert!(
        !eff_no_exp.contact_shadows
            && !eff_no_exp.pom
            && !eff_no_exp.material_realism
            && !eff_no_exp.deluxemaps
    );
    assert!(!eff_no_exp.volumetric_fog && !eff_no_exp.ssr && !eff_no_exp.crt);
    assert_eq!(eff_no_exp.mood_preset, VisualLabMoodPreset::Map);
    assert_eq!(eff_no_exp.tonemap, VisualLabTonemap::Inherit);
    assert_eq!(eff_no_exp.motion_blur, 0.0);
    assert!(!eff_no_exp.ray_tracing);
}

#[test]
fn reset_and_map_opt_out_helpers_roundtrip_cleanly() {
    let mut reg = CvarRegistry::new();
    for &(name, val) in VISUAL_LAB_CVARS {
        let _ = reg.register(name, val, CvarFlags::ARCHIVE);
    }
    reg.set("r_expEnabled", "1").unwrap();
    reg.set("r_expIbl", "0").unwrap();
    reg.set("r_expShadowFilter", "hardware2x2").unwrap();
    reg.set("r_expAaMode", "smaa").unwrap();
    assert!(toggle_map_disabled_in_cvars(&mut reg, "maps/GoldRush.bsp"));
    assert!(VisualLabConfig::from_registry(&reg).is_map_disabled(Some("goldrush")));
    assert!(!toggle_map_disabled_in_cvars(&mut reg, "goldrush"));
    assert!(!VisualLabConfig::from_registry(&reg).is_map_disabled(Some("goldrush")));

    reset_all_visual_lab_cvars(&mut reg);
    let after = VisualLabConfig::from_registry(&reg);
    assert_eq!(after, VisualLabConfig::default());
    assert!(!after.enabled);
    assert!(after.ibl);
    assert_eq!(after.shadow_filter, VisualLabShadowFilter::Gaussian);
}

#[test]
fn sidecar_resolver_rejects_traversal_and_non_cosmetic_suffixes() {
    let dir = std::env::temp_dir().join(format!("etgold-sidecar-unit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("textures/stone")).unwrap();
    let img = RgbaImage::from_pixel(4, 4, image::Rgba([128, 128, 255, 255]));
    img.save(dir.join("textures/stone/brick_n.png")).unwrap();
    img.save(dir.join("textures/stone/brick.png")).unwrap();

    assert!(resolve_cosmetic_sidecar_image(&dir, "textures/stone/brick", "_n").is_some());
    // Diffuse / alpha / path traversal are strictly rejected.
    assert!(resolve_cosmetic_sidecar_image(&dir, "textures/stone/brick", "").is_none());
    assert!(resolve_cosmetic_sidecar_image(&dir, "textures/stone/brick", "_d").is_none());
    assert!(resolve_cosmetic_sidecar_image(&dir, "../textures/stone/brick", "_n").is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Counts `AssetEvent::Modified` for Q3 materials and whether the runtime resource changed,
/// observed in `Last` (after every Visual Lab system of the frame).
#[derive(Resource, Default)]
struct ChangeProbe {
    modified_materials: usize,
    runtime_changed: bool,
}

fn probe_changes_system(
    mut events: MessageReader<AssetEvent<Q3EnhancedMaterial>>,
    runtime: Res<VisualLabRuntimeAssets>,
    mut probe: ResMut<ChangeProbe>,
) {
    probe.modified_materials += events
        .read()
        .filter(|e| matches!(e, AssetEvent::Modified { .. }))
        .count();
    probe.runtime_changed = runtime.is_changed();
}

fn visual_lab_test_app() -> App {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default()))
        .init_asset::<Image>()
        .init_asset::<Q3EnhancedMaterial>()
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .init_resource::<LoadedMapAssets>()
        .init_resource::<GlobalFogState>()
        .init_resource::<SkyPortalState>()
        .insert_resource(VisualLabConfig::all_off())
        .init_resource::<VisualLabDiagnostics>()
        .init_resource::<VisualLabRuntimeAssets>()
        .init_resource::<ChangeProbe>()
        .add_systems(
            Update,
            (
                refresh_visual_lab_map_assets_system,
                apply_visual_lab_camera_system.after(refresh_visual_lab_map_assets_system),
                sync_visual_lab_materials_system.after(apply_visual_lab_camera_system),
            ),
        )
        .add_systems(Last, probe_changes_system);
    app
}

fn add_material(app: &mut App, mat: Q3EnhancedMaterial) -> Handle<Q3EnhancedMaterial> {
    app.world_mut()
        .resource_mut::<Assets<Q3EnhancedMaterial>>()
        .add(mat)
}

fn material(app: &App, h: &Handle<Q3EnhancedMaterial>) -> Q3EnhancedMaterial {
    app.world()
        .resource::<Assets<Q3EnhancedMaterial>>()
        .get(h)
        .expect("material")
        .clone()
}

fn set_config(app: &mut App, f: impl FnOnce(&mut VisualLabConfig)) {
    f(&mut app.world_mut().resource_mut::<VisualLabConfig>());
}

/// A first-person viewmodel material: lightgrid-only with directional shading applied.
fn viewmodel_material() -> Q3EnhancedMaterial {
    let mut mat = Q3EnhancedMaterial {
        base: StandardMaterial {
            unlit: true,
            ..default()
        },
        extension: Q3EnhancedExtension::default(),
    };
    mat.extension.params.exp_info.x = Q3_EXP_DIR_LIGHTGRID;
    mat.extension.params.exp_lg_ambient = Vec4::new(0.3, 0.3, 0.3, 1.0);
    mat
}

/// A lightmapped surface whose PBR hint is metallic (`Q3_META_BAKED_METAL`), as built under
/// Enhanced (`metallic = hint * 0.3`).
fn baked_metal_material() -> Q3EnhancedMaterial {
    let mut mat = Q3EnhancedMaterial {
        base: StandardMaterial {
            metallic: 0.24,
            ..default()
        },
        extension: Q3EnhancedExtension::default(),
    };
    mat.extension.params.exp_info.z = Q3_META_BAKED_METAL;
    mat.extension.params.exp_lg_directed.w = 0.8;
    mat
}

#[test]
fn material_sync_leaves_assets_untouched_when_nothing_changes() {
    let mut app = visual_lab_test_app();
    let wall = add_material(&mut app, baked_metal_material());
    let before = material(&app, &wall);

    // Visual Lab off: steady-state frames never touch the runtime resource or any material.
    for _ in 0..4 {
        app.update();
    }
    app.world_mut()
        .resource_mut::<ChangeProbe>()
        .modified_materials = 0;
    for _ in 0..4 {
        app.update();
        let probe = app.world().resource::<ChangeProbe>();
        assert!(
            !probe.runtime_changed,
            "VisualLabRuntimeAssets marked changed every frame"
        );
    }
    assert_eq!(
        app.world().resource::<ChangeProbe>().modified_materials,
        0,
        "material sync rewrote materials with Visual Lab off"
    );
    // A material added while Visual Lab is off is left exactly as built.
    let late = add_material(&mut app, baked_metal_material());
    app.update();
    app.update();
    assert_eq!(app.world().resource::<ChangeProbe>().modified_materials, 0);
    let late_mat = material(&app, &late);
    assert!(late_mat.extension.ceiling_texture.is_none());
    assert!(late_mat.extension.height_texture.is_none());
    assert_eq!(material(&app, &wall).base.metallic, before.base.metallic);

    // Visual Lab on: one pass applies it, then steady-state frames are no-ops again.
    set_config(&mut app, |c| {
        c.enabled = true;
        c.ibl = true;
    });
    app.update();
    app.update();
    assert_ne!(
        material(&app, &wall).extension.params.exp_info.x & Q3_EXP_IBL,
        0
    );
    app.world_mut()
        .resource_mut::<ChangeProbe>()
        .modified_materials = 0;
    for _ in 0..4 {
        app.update();
    }
    assert_eq!(
        app.world().resource::<ChangeProbe>().modified_materials,
        0,
        "material sync rewrote unchanged materials every frame"
    );
}

#[test]
fn viewmodel_keeps_directional_lightgrid_with_dir_lightgrid_cvar_off() {
    let mut app = visual_lab_test_app();
    let gun = add_material(&mut app, viewmodel_material());

    // Visual Lab off (`r_expDirLightgrid 0` default).
    for _ in 0..3 {
        app.update();
    }
    assert_ne!(
        material(&app, &gun).extension.params.exp_info.x & Q3_EXP_DIR_LIGHTGRID,
        0
    );

    // Visual Lab on with other features but `r_expDirLightgrid 0`, across several passes
    // (weather / fog / runtime changes re-run the sync).
    set_config(&mut app, |c| {
        c.enabled = true;
        c.ibl = true;
        c.underwater_fx = true;
        c.dir_lightgrid = false;
    });
    for i in 0..4 {
        app.world_mut().resource_mut::<GlobalFogState>().underwater = i % 2 == 0;
        app.update();
        let flags = material(&app, &gun).extension.params.exp_info.x;
        assert_ne!(
            flags & Q3_EXP_DIR_LIGHTGRID,
            0,
            "Visual Lab sync cleared the viewmodel's directional lightgrid"
        );
        assert_ne!(flags & Q3_EXP_IBL, 0);
    }

    // Switching Visual Lab and graduated IBL off clears only their own bits.
    set_config(&mut app, |c| {
        c.enabled = false;
        c.ibl = false;
    });
    app.update();
    let flags = material(&app, &gun).extension.params.exp_info.x;
    assert_eq!(flags, Q3_EXP_DIR_LIGHTGRID);
    assert!(material(&app, &gun).base.unlit);
}

#[test]
fn toggling_visual_lab_off_restores_preset_camera_and_metallic() {
    let mut app = visual_lab_test_app();
    let wall = add_material(&mut app, baked_metal_material());
    // A camera as the Enhanced preset leaves it (no SSAO prepass in this test).
    let cam = app.world_mut().spawn(Camera3d::default()).id();
    let profile = app.world().resource::<RenderSettings>().profile();
    let preset_depth = profile.ssao_quality.is_some() || profile.water_quality >= 0.9;
    app.update();

    // SSR + TAA + IBL on.
    set_config(&mut app, |c| {
        c.enabled = true;
        c.ibl = true;
        c.ssr = true;
        c.aa_mode = VisualLabAaMode::Taa;
    });
    app.update();
    {
        let w = app.world();
        assert!(w.get::<Hdr>(cam).is_some());
        assert!(w.get::<ScreenSpaceReflections>(cam).is_some());
        assert!(w.get::<DeferredPrepass>(cam).is_some());
        assert!(w.get::<TemporalAntiAliasing>(cam).is_some());
        assert!(w.get::<TemporalJitter>(cam).is_some());
        assert!(w.get::<MipBias>(cam).is_some());
        assert!(w.get::<MotionVectorPrepass>(cam).is_some());
        assert!(w.get::<DepthPrepass>(cam).is_some());
    }
    assert!((material(&app, &wall).base.metallic - 0.68).abs() < 1e-4);

    // TAA -> inherit drops TAA's jitter / mip bias / motion vectors, SSR keeps depth.
    set_config(&mut app, |c| c.aa_mode = VisualLabAaMode::Inherit);
    app.update();
    {
        let w = app.world();
        assert!(w.get::<TemporalAntiAliasing>(cam).is_none());
        assert!(w.get::<TemporalJitter>(cam).is_none());
        assert!(w.get::<MipBias>(cam).is_none());
        assert!(w.get::<MotionVectorPrepass>(cam).is_none());
        assert!(w.get::<DeferredPrepass>(cam).is_some());
        assert!(w.get::<DepthPrepass>(cam).is_some());
    }

    // SSR off drops its deferred prepass with the depth prepass (never deferred w/o depth).
    set_config(&mut app, |c| c.ssr = false);
    app.update();
    {
        let w = app.world();
        assert!(w.get::<ScreenSpaceReflections>(cam).is_none());
        assert!(w.get::<DeferredPrepass>(cam).is_none());
        assert_eq!(w.get::<DepthPrepass>(cam).is_some(), preset_depth);
    }

    // Back to Classic: Visual Lab's HDR goes (Classic is SDR) and the metallic boost is undone.
    set_config(&mut app, |c| {
        c.ssr = true;
        c.aa_mode = VisualLabAaMode::Taa;
    });
    app.update();
    app.world_mut().resource_mut::<RenderSettings>().preset = VisualPreset::Classic;
    app.update();
    {
        let w = app.world();
        assert!(
            w.get::<Hdr>(cam).is_none(),
            "Visual Lab left HDR on Classic"
        );
        assert!(w.get::<ScreenSpaceReflections>(cam).is_none());
        assert!(w.get::<DeferredPrepass>(cam).is_none());
        assert!(w.get::<TemporalAntiAliasing>(cam).is_none());
        assert!(w.get::<TemporalJitter>(cam).is_none());
        assert!(w.get::<MotionVectorPrepass>(cam).is_none());
        assert!(w.get::<DepthPrepass>(cam).is_none());
    }
    let wall_mat = material(&app, &wall);
    assert!((wall_mat.base.metallic - 0.24).abs() < 1e-6);
    assert_eq!(wall_mat.extension.params.exp_info.x, 0);

    // Same through the experimental master switch + graduated IBL toggle on ET Gold.
    app.world_mut().resource_mut::<RenderSettings>().preset = VisualPreset::EtGold;
    app.update();
    assert!((material(&app, &wall).base.metallic - 0.68).abs() < 1e-4);
    set_config(&mut app, |c| c.enabled = false);
    app.update();
    let w = app.world();
    assert!(w.get::<ScreenSpaceReflections>(cam).is_none());
    assert!(w.get::<TemporalAntiAliasing>(cam).is_none());
    assert!(w.get::<DeferredPrepass>(cam).is_none());
    // Graduated IBL stays active under ET Gold until disabled directly (or via Classic).
    assert!((material(&app, &wall).base.metallic - 0.68).abs() < 1e-4);
    set_config(&mut app, |c| c.ibl = false);
    app.update();
    assert!((material(&app, &wall).base.metallic - 0.24).abs() < 1e-6);
}

#[test]
fn fallback_hemisphere_and_farbox_cubemaps_have_six_layers() {
    let daylight_sun = hdr_sun_radiance_scale(150.0);
    let (fb, tint) = build_fallback_hemisphere_cubemap_hdr(
        Vec3::new(0.2, 0.3, 0.5),
        Vec3::new(0.4, 0.45, 0.5),
        Vec3::new(0.1, 0.1, 0.1),
        None,
        Some(Vec3::Y),
        Vec3::ONE,
        daylight_sun,
    );
    assert_eq!(fb.texture_descriptor.size.depth_or_array_layers, 6);
    assert!(tint.x > 0.0 && tint.y > 0.0 && tint.z > 0.0);

    let face = RgbaImage::from_pixel(8, 8, image::Rgba([180, 140, 100, 255]));
    let faces: [Option<RgbaImage>; 6] = [
        Some(face.clone()),
        Some(face.clone()),
        Some(face.clone()),
        Some(face.clone()),
        Some(face.clone()),
        Some(face),
    ];
    let (cube, sky_tint, horizon_tint) =
        build_sky_ibl_cubemap_from_farbox_hdr(&faces, None, Some(Vec3::Y), Vec3::ONE, daylight_sun)
            .expect("farbox");
    assert_eq!(cube.texture_descriptor.size.depth_or_array_layers, 6);
    assert!(sky_tint.x > sky_tint.z);
    assert!(horizon_tint.x > 0.0);
}

#[test]
fn frame_time_delta_measures_off_vs_on_and_skips_settle_hitches() {
    let mut d = FrameTimeDelta::default();
    d.reset();
    // Settle frames after a reset are ignored, even huge hitches.
    for _ in 0..FRAME_DELTA_SETTLE_FRAMES {
        d.sample(500.0, false);
    }
    assert_eq!(d.baseline_samples, 0);
    for _ in 0..FRAME_DELTA_MIN_SAMPLES {
        d.sample(5.0, false);
    }
    assert!(d.has_baseline());
    assert!(d.delta_ms().is_none());
    assert!(d.summary(false).contains("turn the master switch on"));

    // Toggle on: restart the active side, skip the compile hitch, then sample 7 ms frames.
    d.restart_side(true);
    d.sample(250.0, true);
    for _ in 0..FRAME_DELTA_SETTLE_FRAMES + FRAME_DELTA_MIN_SAMPLES * 4 {
        d.sample(7.0, true);
    }
    let delta = d.delta_ms().expect("both sides measured");
    assert!((delta - 2.0).abs() < 0.05, "delta={delta}");
    assert!((d.delta_percent().unwrap() - 40.0).abs() < 1.0);
    assert!(d.summary(true).contains("+2.00 ms"));

    // Garbage samples never poison the averages.
    for bad in [f32::NAN, f32::INFINITY, -1.0, 0.0, 5000.0] {
        d.sample(bad, true);
    }
    assert!(d.current_ms.is_finite() && d.baseline_ms.is_finite());

    // Single-frame spikes are clamped to 4x the running average.
    let before = d.current_ms;
    d.sample(900.0, true);
    assert!(
        d.current_ms < before * 1.2,
        "{} -> {}",
        before,
        d.current_ms
    );
}

fn notes_inputs() -> FeatureNoteInputs {
    FeatureNoteInputs {
        preset: VisualPreset::EtGold,
        map_loaded: true,
        directional_shadows: true,
        ..Default::default()
    }
}

fn all_on_config() -> VisualLabConfig {
    VisualLabConfig {
        enabled: true,
        ibl: true,
        dir_lightgrid: true,
        volumetric_fog: true,
        light_flicker: true,
        dynamic_shadows: true,
        micro_detail: true,
        multi_scale_normals: true,
        pom: true,
        weather_surfaces: true,
        foliage: true,
        water_depth: true,
        underwater_fx: true,
        ssr: true,
        aa_mode: VisualLabAaMode::Taa,
        sharpen: 0.5,
        patch_subdivisions: 2,
        soft_particles: true,
        combat_debris: true,
        sky_atmosphere: true,
        pbr_sidecars: true,
        particle_lighting: true,
        water_tessellation: 2,
        water_waves: true,
        alpha_shadows: true,
        volumetric_local_lights: true,
        mip_bias: -0.5,
        motion_blur: 0.4,
        shadow_filter: VisualLabShadowFilter::Gaussian,
        contact_shadows: true,
        tinted_glass_shadows: true,
        mood_preset: VisualLabMoodPreset::GoldenHour,
        ray_tracing: true,
        vrr: true,
        motion_vectors: true,
        smooth_animations: true,
        crt: true,
        lightmap_ao: 0.85,
        hybrid_sun: 0.72,
        material_realism: true,
        aerial_perspective: 0.28,
        interior_lights: true,
        deluxemaps: true,
        tonemap: VisualLabTonemap::AgX,
        contrast: 1.05,
        saturation: 1.15,
        night_lighting: 1.0,
        lamp_shadows: true,
        water_splashes: true,
        ambient_particles: true,
        thermal_shimmer: true,
        ..Default::default()
    }
}

#[test]
fn feature_notes_cover_every_enabled_feature_and_report_bypasses() {
    let cfg = all_on_config();
    let eff = cfg.effective(VisualPreset::EtGold, Some("custom"));
    let notes = compute_feature_notes(&cfg, &eff, &notes_inputs());
    // One note per toggleable feature: every r_exp* cvar except the master switch, the per-map
    // opt-out and the intensity/strength/tuning sub-sliders.
    let expected: Vec<&str> = VISUAL_LAB_CVARS
        .iter()
        .map(|&(n, _)| n)
        .filter(|n| {
            !matches!(
                *n,
                "r_expEnabled"
                    | "r_expDisabledMaps"
                    | "r_expIblIntensity"
                    | "r_expVolumetricIntensity"
                    | "r_expMicroDetailStrength"
                    | "r_expCrtCurvature"
                    | "r_expCrtScanlines"
            )
        })
        .collect();
    let got: Vec<&str> = notes.iter().map(|n| n.cvar).collect();
    assert_eq!(got, expected);
    assert!(notes.iter().all(|n| !n.note.is_empty()));

    // Bare map (no sky, no sun, no lightgrid, no weather, no lights, no foliage, no patches).
    let by = |cvar: &str| notes.iter().find(|n| n.cvar == cvar).unwrap().status;
    assert_eq!(by("r_expVolumetricFog"), FeatureStatus::Bypassed);
    assert_eq!(by("r_expSkyAtmosphere"), FeatureStatus::Bypassed);
    assert_eq!(by("r_expDirLightgrid"), FeatureStatus::Bypassed);
    assert_eq!(by("r_expWeatherSurfaces"), FeatureStatus::Idle);
    assert_eq!(by("r_expLightFlicker"), FeatureStatus::Idle);
    assert_eq!(by("r_expFoliage"), FeatureStatus::Idle);
    assert_eq!(by("r_expPatchSubdivisions"), FeatureStatus::Idle);
    assert_eq!(by("r_expUnderwaterFx"), FeatureStatus::Idle);
    assert_eq!(by("r_expSsr"), FeatureStatus::Active);

    // Rich map: sky + farbox + sun + lightgrid + rain ceiling + lights + foliage + patches.
    let rich = FeatureNoteInputs {
        has_sky_shader: true,
        has_farbox: true,
        has_sun: true,
        has_lightgrid: true,
        weather_kind: crate::vfx::WeatherKind::Rain,
        sky_ceiling_valid: true,
        ibl_mode: IblProbeMode::FarboxCubemap,
        volumetric_active: true,
        fire_lights: 3,
        point_lights: 6,
        shadow_casters: 2,
        foliage_meshes: 4,
        patch_count: 12,
        patch_subdivisions_used: 6,
        sidecar_hits: 2,
        water_batches: 2,
        water_subdivided_vertices: 1024,
        alpha_shadow_batches: 3,
        alpha_shadow_active: 2,
        volumetric_local_lights_active: 2,
        tinted_glass_surfaces: 2,
        tinted_glass_cookies: 2,
        vrr_status: VrrTelemetry {
            active: true,
            refresh_hz: 144,
            target_fps: 141,
            present_mode: bevy::window::PresentMode::AutoVsync,
            bypass_reason: VrrBypassReason::Disabled,
        },
        loaded_with: Some(ReloadOnlySnapshot::from_effective(&eff)),
        ..notes_inputs()
    };
    let notes = compute_feature_notes(&cfg, &eff, &rich);
    for n in &notes {
        if n.cvar == "r_expRayTracing" {
            // Feasibility spike: intentionally auto-bypassed per ADR.
            assert_eq!(n.status, FeatureStatus::Bypassed, "{n:?}");
        } else {
            assert!(
                matches!(n.status, FeatureStatus::Active | FeatureStatus::Idle),
                "{n:?}"
            );
        }
    }

    // Reload-only features flag a pending reload when toggled after the map loaded.
    let stale = FeatureNoteInputs {
        loaded_with: Some(ReloadOnlySnapshot::default()),
        ..rich
    };
    let notes = compute_feature_notes(&cfg, &eff, &stale);
    for cvar in [
        "r_expMultiScaleNormals",
        "r_expPatchSubdivisions",
        "r_expPbrSidecars",
        "r_expWaterTessellation",
    ] {
        let n = notes.iter().find(|n| n.cvar == cvar).unwrap();
        assert_eq!(n.status, FeatureStatus::PendingReload, "{cvar}");
    }

    // Experimental master switch off: graduated ET Gold features stay active/idle while every
    // opt-in experimental feature is marked Bypassed.
    {
        let exp_off = VisualLabConfig {
            enabled: false,
            ..all_on_config()
        };
        let eff = exp_off.effective(rich.preset, Some("custom"));
        let notes = compute_feature_notes(&exp_off, &eff, &rich);
        assert_eq!(notes.len(), expected.len());
        for n in &notes {
            if is_graduated_visual_lab_cvar(n.cvar) {
                assert!(
                    matches!(n.status, FeatureStatus::Active | FeatureStatus::Idle),
                    "graduated feature {} should remain active when r_expEnabled=0: {n:?}",
                    n.cvar
                );
            } else {
                assert_eq!(
                    n.status,
                    FeatureStatus::Bypassed,
                    "experimental feature {} must bypass when r_expEnabled=0: {n:?}",
                    n.cvar
                );
                assert!(n.note.contains("r_expEnabled is 0"), "{n:?}");
            }
        }
    }

    // Global bypasses: Classic and per-map opt-out mark EVERY feature (graduated + experimental)
    // Bypassed.
    for (cfg, inputs) in [
        (
            all_on_config(),
            FeatureNoteInputs {
                preset: VisualPreset::Classic,
                ..rich
            },
        ),
        (
            all_on_config(),
            FeatureNoteInputs {
                map_opted_out: true,
                ..rich
            },
        ),
    ] {
        let eff = cfg.effective(inputs.preset, Some("custom"));
        let notes = compute_feature_notes(&cfg, &eff, &inputs);
        assert_eq!(notes.len(), expected.len());
        assert!(
            notes
                .iter()
                .all(|n| n.status == FeatureStatus::Bypassed && n.note.starts_with("Bypassed")),
            "{notes:?}"
        );
    }

    // Disabled features produce no notes at all.
    let none = VisualLabConfig {
        enabled: true,
        ..VisualLabConfig::all_off()
    };
    assert!(
        compute_feature_notes(&none, &none.effective(VisualPreset::EtGold, None), &rich).is_empty()
    );
}

#[test]
fn cached_effective_visual_lab_refreshes_on_change_and_normalizes_disabled_maps() {
    let mut reg = CvarRegistry::new();
    for &(name, val) in VISUAL_LAB_CVARS {
        let _ = reg.register(name, val, CvarFlags::ARCHIVE);
    }
    reg.set("r_expEnabled", "1").unwrap();
    reg.set("r_expIbl", "1").unwrap();
    reg.set("r_expDisabledMaps", "maps/Oasis.bsp, FUEL_DUMP; oasis")
        .unwrap();
    let cfg = VisualLabConfig::from_registry(&reg);
    assert_eq!(cfg.disabled_maps, "fuel_dump,oasis");
    assert!(cfg.is_map_disabled(Some("maps/OASIS.BSP")));
    assert!(cfg.is_map_disabled(Some("fuel_dump")));
    assert!(!cfg.is_map_disabled(Some("goldrush")));

    let mut app = App::new();
    app.insert_resource(cfg)
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .init_resource::<LoadedMapAssets>()
        .init_resource::<CachedEffectiveVisualLab>()
        .add_systems(Update, refresh_effective_visual_lab_system);

    app.update();
    assert!(app.world().resource::<CachedEffectiveVisualLab>().0.active);
    assert!(app.world().resource::<CachedEffectiveVisualLab>().0.ibl);

    // Loading an opted-out map refreshes the cache to all-off.
    app.world_mut().resource_mut::<LoadedMapAssets>().map_name = Some("maps/oasis.bsp".to_owned());
    app.update();
    assert!(!app.world().resource::<CachedEffectiveVisualLab>().0.active);

    // Switching to an allowed map re-enables cached effective state; Classic bypasses again.
    app.world_mut().resource_mut::<LoadedMapAssets>().map_name =
        Some("maps/goldrush.bsp".to_owned());
    app.update();
    assert!(app.world().resource::<CachedEffectiveVisualLab>().0.active);

    app.world_mut()
        .resource_mut::<RenderSettings>()
        .set_preset(VisualPreset::Classic);
    app.update();
    assert!(!app.world().resource::<CachedEffectiveVisualLab>().0.active);
}
