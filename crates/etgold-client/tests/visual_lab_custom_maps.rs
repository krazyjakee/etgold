//! End-to-end integration tests for M7 Visual Lab (`#187`–`#202`) and the custom-map
//! compatibility regression matrix.
//!
//! Exercises all 25 `r_exp*` opt-in cvars, Classic preset bypass, per-map opt-out, persistence
//! of the archived cvars to `etconfig.cfg` across a restart (real `EtCmdPlugin` +
//! `EtConfigPlugin`, isolated temp `fs_homepath`), camera component lifecycles (IBL,
//! VolumetricFog, SSR, SMAA/TAA, CAS, DepthPrepass), dynamic shadow budget caps, material
//! eligibility guardrails (never swaying solid walls named "grass", never applying
//! POM/micro-detail to decals or HD custom textures), adaptive Bezier patch capping without
//! altering `ClipMap` collision, and `sv_pure 1` invariance with local cosmetic PBR sidecars.
//!
//! Regression matrix (`#202`): clean-room synthetic IBSP fixtures (sunny farbox, no-sky indoor,
//! dense fog + cloud-only sky, non-standard / degenerate shaders with 400+ patches and no
//! lightgrid, sky portal) are generated in-test, loaded through the real background map loader
//! (`LoadMapRequest`) with every Visual Lab flag on, and checked for panics, NaN / inf in
//! material params, sky uniforms, lights, fog and mesh attributes, and for the expected bypass
//! rules. Stock maps are exercised too when a local W:ET install is present.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bevy::anti_alias::contrast_adaptive_sharpening::ContrastAdaptiveSharpening;
use bevy::anti_alias::smaa::Smaa;
use bevy::anti_alias::taa::TemporalAntiAliasing;
use bevy::core_pipeline::prepass::DepthPrepass;
use bevy::light::{
    DirectionalLightShadowMap, FogVolume, GeneratedEnvironmentMapLight, GlobalAmbientLight,
    ShadowFilteringMethod, VolumetricFog, VolumetricLight,
};
use bevy::mesh::VertexAttributeValues;
use bevy::pbr::{DistanceFog, ScreenSpaceReflections};
use bevy::prelude::*;
use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, BspFace, BspHeader, BspMap, BspModel, BspShader, BspVisData,
    DEFAULT_LIGHTGRID_SIZE, DEFAULT_PATCH_SUBDIVISIONS, FaceType, LIGHTMAP_BYTES, LIGHTMAP_HEIGHT,
    LIGHTMAP_WIDTH, LUMP_COUNT, LightGrid, LightGridCell, LumpDirEntry, LumpKind, parse_entities,
};
use etgold_shader::ShaderLibrary;
use etgold_vfs::{Vfs, VfsConfig};
use image::RgbaImage;

use etgold_client::bridge::ClientGameSession;
use etgold_client::cmd::{CmdSystems, EtCmdPlugin};
use etgold_client::config::{
    CONFIG_NAME, ConfigState, DEFAULT_GAME, EtConfigPlugin, StartupCommands, config_rel_path,
};
use etgold_client::input::{ConsoleCommandEvent, InputState, KeyBindTable};
use etgold_client::render::fog::{
    FogMode, FogSpec, GlobalFogState, MapCollision, refresh_map_fog_system,
};
use etgold_client::render::lighting::{
    LightgridLit, MapPointLight, MapSunLight, sample_lightgrid_directional_et,
    update_dynamic_lightgrid_system,
};
use etgold_client::render::material::{
    ModelMaterialCache, Q3_EXP_DIR_LIGHTGRID, Q3_EXP_FOLIAGE_BACKLIGHT, Q3_EXP_IBL,
    Q3_EXP_MICRO_DETAIL, Q3_EXP_POM, Q3_EXP_UNDERWATER_CAUSTICS, Q3_EXP_WATER_DEPTH,
    Q3_EXP_WEATHER_RAIN, Q3_META_ALLOW_FOLIAGE_SWAY, Q3_META_ALLOW_MICRO_DETAIL, Q3_META_ALLOW_POM,
    Q3EnhancedMaterial, Q3MaterialAnimations, Q3MaterialBuildInputs, build_q3_enhanced_material,
    compute_exp_meta_flags, generate_multiscale_normal_and_height_map,
};
use etgold_client::render::presets::{RenderSettings, VisualPreset};
use etgold_client::render::sky::{
    SKY_FLAG_EXP_ATMOSPHERE, SkyMaterial, SkyPortalState, SkyRenderState, spawn_map_sky_system,
    update_sky_system,
};
use etgold_client::render::visual_lab::{
    FeatureStatus, GRADUATED_VISUAL_LAB_CVARS, IblProbeMode, MAX_ADAPTIVE_PATCH_VERTICES,
    MAX_DYNAMIC_SHADOW_LIGHTS, PBR_SIDECAR_SUBDIR, VISUAL_LAB_CVARS, VisualLabAaMode,
    VisualLabConfig, VisualLabDiagnostics, VisualLabFoliageSway, VisualLabRuntimeAssets,
    adaptive_patch_subdivisions, apply_visual_lab_camera_system,
    refresh_visual_lab_map_assets_system, register_visual_lab_cvars_system,
    reset_all_visual_lab_cvars, resolve_cosmetic_sidecar_image, sync_visual_lab_cvars_system,
    sync_visual_lab_materials_system, toggle_map_disabled_in_cvars, update_foliage_sway_system,
    update_visual_lab_diagnostics_system, update_visual_lab_lights_system,
};
use etgold_client::render::{
    LoadMapRequest, LoadedMapAssets, MapLoadState, MapVfsResource, RenderCvarState,
    ShaderRemapState, TextureCache, handle_load_map_requests_system,
};
use etgold_client::ui::settings::{SettingsTab, import_etconfig_cfg};
use etgold_client::ui::{ConsoleState, CvarStore, EtDataPathConfirmedEvent, UiScreen};
use etgold_client::vfx::{CombatLightPool, SkyCeilingMap, VfxQuality, WeatherConfig, WeatherKind};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("etgold-vlab-{tag}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn synthetic_bsp(patch_count: usize, with_lightgrid: bool) -> BspMap {
    let mut bsp = BspMap {
        header: BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: parse_entities("{\n\"classname\" \"worldspawn\"\n}\n").unwrap(),
        shaders: vec![BspShader {
            name: "textures/custom/stone_wall".to_owned(),
            surface_flags: 0,
            content_flags: 1,
        }],
        planes: Vec::new(),
        nodes: Vec::new(),
        leaves: Vec::new(),
        leaf_faces: Vec::new(),
        leaf_brushes: Vec::new(),
        models: vec![BspModel {
            mins: glam::Vec3::new(-1024.0, -1024.0, -128.0),
            maxs: glam::Vec3::new(1024.0, 1024.0, 512.0),
            first_face: 0,
            num_faces: patch_count as i32,
            first_brush: 0,
            num_brushes: 0,
        }],
        brushes: Vec::new(),
        brush_sides: Vec::new(),
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces: Vec::with_capacity(patch_count),
        lightmaps: Vec::new(),
        light_grid: LightGrid {
            origin: glam::Vec3::ZERO,
            cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
            bounds: [0, 0, 0],
            cells: Vec::new(),
        },
        vis_data: BspVisData::default(),
    };
    for _ in 0..patch_count {
        bsp.faces.push(BspFace {
            shader_num: 0,
            fog_num: -1,
            face_type: FaceType::Patch,
            first_vert: 0,
            num_verts: 25,
            first_index: 0,
            num_indexes: 0,
            lightmap_num: -1,
            lightmap_x: 0,
            lightmap_y: 0,
            lightmap_width: 0,
            lightmap_height: 0,
            lightmap_origin: glam::Vec3::ZERO,
            lightmap_vecs: [glam::Vec3::ZERO; 3],
            patch_width: 5,
            patch_height: 5,
        });
    }
    if with_lightgrid {
        bsp.light_grid = LightGrid {
            origin: glam::Vec3::new(-64.0, -64.0, -64.0),
            cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
            bounds: [2, 2, 2],
            cells: vec![
                LightGridCell {
                    ambient: [90, 85, 80],
                    directed: [200, 190, 160],
                    lat_long: [64, 32],
                };
                8
            ],
        };
    }
    bsp
}

fn enable_all_visual_lab_cvars(reg: &mut etgold_cvar::CvarRegistry) {
    for &(name, _) in VISUAL_LAB_CVARS {
        match name {
            "r_expDisabledMaps" => {}
            "r_expAaMode" => {
                reg.set(name, "smaa").unwrap();
            }
            "r_expSharpen" => {
                reg.set(name, "0.50").unwrap();
            }
            "r_expPatchSubdivisions" | "r_expWaterTessellation" => {
                reg.set(name, "2").unwrap();
            }
            "r_expIblIntensity" | "r_expVolumetricIntensity" => {
                reg.set(name, "1.00").unwrap();
            }
            "r_expMicroDetailStrength" => {
                reg.set(name, "0.60").unwrap();
            }
            "r_expMipBias" => {
                reg.set(name, "-0.50").unwrap();
            }
            "r_expMotionBlur" => {
                reg.set(name, "0.40").unwrap();
            }
            "r_expShadowFilter" => {
                reg.set(name, "gaussian").unwrap();
            }
            "r_expMoodPreset" => {
                reg.set(name, "golden_hour").unwrap();
            }
            "r_expCrtCurvature" | "r_expCrtScanlines" => {
                reg.set(name, "0.50").unwrap();
            }
            "r_expLightmapAo" => {
                reg.set(name, "0.85").unwrap();
            }
            "r_expHybridSun" => {
                reg.set(name, "0.72").unwrap();
            }
            "r_expAerialPerspective" => {
                reg.set(name, "0.28").unwrap();
            }
            "r_expTonemap" => {
                reg.set(name, "agx").unwrap();
            }
            "r_expContrast" | "r_expSaturation" => {
                reg.set(name, "1.08").unwrap();
            }
            _ => {
                reg.set(name, "1").unwrap();
            }
        }
    }
}

#[test]
fn visual_lab_tab_exists_and_cvars_roundtrip_and_reset() {
    assert!(SettingsTab::SYSTEM_TABS.contains(&SettingsTab::VisualLab));
    assert_eq!(SettingsTab::VisualLab.label(), "Visual Lab");

    let mut app = App::new();
    app.init_resource::<CvarStore>()
        .init_resource::<VisualLabConfig>()
        .init_resource::<VisualLabRuntimeAssets>()
        .add_systems(Startup, register_visual_lab_cvars_system)
        .add_systems(Update, sync_visual_lab_cvars_system);
    app.update();

    // Experimental master switch defaults Off; calibrated ET Gold features default On (#13).
    let cfg = app.world().resource::<VisualLabConfig>();
    assert!(!cfg.enabled);
    assert_eq!(cfg.experimental_feature_count(), 0);
    assert_eq!(
        cfg.graduated_feature_count(),
        GRADUATED_VISUAL_LAB_CVARS.len()
    );
    assert_eq!(
        cfg.enabled_feature_count(),
        GRADUATED_VISUAL_LAB_CVARS.len()
    );

    // Enable all experimental features via cvars and verify live sync.
    {
        let mut store = app.world_mut().resource_mut::<CvarStore>();
        enable_all_visual_lab_cvars(&mut store.0);
    }
    app.update();
    let cfg = app.world().resource::<VisualLabConfig>();
    assert!(cfg.enabled);
    assert!(cfg.ibl && cfg.dir_lightgrid && cfg.volumetric_fog && cfg.ssr && cfg.pom);
    assert_eq!(cfg.aa_mode, VisualLabAaMode::Smaa);
    assert_eq!(cfg.patch_subdivisions, 2);

    // Reset restores every experimental cvar cleanly.
    {
        let mut store = app.world_mut().resource_mut::<CvarStore>();
        reset_all_visual_lab_cvars(&mut store.0);
    }
    app.update();
    assert_eq!(
        *app.world().resource::<VisualLabConfig>(),
        VisualLabConfig::default()
    );

    // `etconfig.cfg` importer allows `r_exp*` cvars safely.
    let mut binds = KeyBindTable::default_et();
    let mut store = app.world_mut().resource_mut::<CvarStore>();
    let rep = import_etconfig_cfg(
        "seta r_expEnabled \"1\"\nseta r_expIbl \"1\"\nseta r_expAaMode \"smaa\"\n",
        &mut store.0,
        &mut binds,
    );
    assert_eq!(rep.imported_cvars, 3);
    assert_eq!(store.0.get_bool("r_expIbl"), Some(true));
}

#[test]
fn camera_components_lights_and_materials_react_safely_on_custom_maps() {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default()))
        .init_asset::<Image>()
        .init_asset::<Mesh>()
        .init_asset::<StandardMaterial>()
        .init_asset::<Q3EnhancedMaterial>()
        .init_asset::<SkyMaterial>()
        .init_resource::<CvarStore>()
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .init_resource::<LoadedMapAssets>()
        .init_resource::<GlobalFogState>()
        .init_resource::<SkyPortalState>()
        .init_resource::<SkyRenderState>()
        .init_resource::<CombatLightPool>()
        .insert_resource(WeatherConfig {
            kind: WeatherKind::Rain,
            ..Default::default()
        })
        .insert_resource(SkyCeilingMap::from_grid(
            -512.0,
            -512.0,
            64.0,
            16,
            16,
            vec![128.0; 256],
        ))
        .init_resource::<VisualLabConfig>()
        .init_resource::<VisualLabDiagnostics>()
        .init_resource::<VisualLabRuntimeAssets>()
        .init_resource::<ModelMaterialCache>()
        .init_resource::<Q3MaterialAnimations>()
        .add_systems(Startup, register_visual_lab_cvars_system)
        .add_systems(
            Update,
            (
                sync_visual_lab_cvars_system,
                refresh_visual_lab_map_assets_system.after(sync_visual_lab_cvars_system),
                apply_visual_lab_camera_system.after(refresh_visual_lab_map_assets_system),
                sync_visual_lab_materials_system.after(refresh_visual_lab_map_assets_system),
                update_visual_lab_lights_system,
                update_visual_lab_diagnostics_system.after(apply_visual_lab_camera_system),
                update_dynamic_lightgrid_system.after(sync_visual_lab_cvars_system),
            ),
        );

    // Spawn main camera, directional sun, and 8 fire MapPointLights (stress-testing shadow cap <= 2).
    let cam = app
        .world_mut()
        .spawn((Camera3d::default(), GlobalTransform::default()))
        .id();
    let sun = app
        .world_mut()
        .spawn((
            MapSunLight {
                base_illuminance: 30_000.0,
            },
            DirectionalLight {
                shadow_maps_enabled: true,
                ..default()
            },
        ))
        .id();
    let mut fire_lights = Vec::new();
    for i in 0..8 {
        let e = app
            .world_mut()
            .spawn((
                MapPointLight {
                    budget_rank: i,
                    static_rank: i,
                    is_fire: true,
                    base_intensity: 500_000.0,
                    base_color: Color::srgb(1.0, 0.65, 0.3),
                    flicker_phase: i as f32 * 0.7,
                },
                PointLight {
                    intensity: 500_000.0,
                    range: 320.0,
                    shadow_maps_enabled: false,
                    ..default()
                },
                GlobalTransform::from(Transform::from_xyz(i as f32 * 30.0, 20.0, 0.0)),
            ))
            .id();
        fire_lights.push(e);
    }

    // Load an indoor-only custom BSP with NO sky shader, NO sun, dense fog, and a valid lightgrid.
    let custom_bsp = Arc::new(synthetic_bsp(4, true));
    {
        let mut lm = app.world_mut().resource_mut::<LoadedMapAssets>();
        lm.map_name = Some("custom_indoor_rain".to_owned());
        lm.bsp = Some(Arc::clone(&custom_bsp));
    }
    app.world_mut().resource_mut::<GlobalFogState>().map = Some(FogSpec {
        color: Vec3::new(0.15, 0.18, 0.22),
        mode: FogMode::Linear {
            start: 0.0,
            end: 1200.0,
        },
    });
    app.world_mut().resource_mut::<GlobalFogState>().underwater = true;

    // Build a stone wall material + a dynamic lightgrid-lit entity material.
    let mut lib = ShaderLibrary::new();
    lib.add_script(
        r#"
        textures/custom/stone_wall
        {
            surfaceparm stonesteps
            {
                map textures/custom/stone_wall.tga
            }
            {
                map $lightmap
            }
        }
        textures/custom/water_pool
        {
            surfaceparm water
            {
                map textures/custom/water_pool.tga
            }
        }
        textures/custom/bush_cutout
        {
            cull disable
            {
                map textures/custom/bush.tga
                alphaFunc GE128
            }
        }
        models/players/custom_soldier
        {
            {
                map models/players/custom_soldier.tga
                rgbGen lightingDiffuse
            }
        }
        "#,
    );
    let stone_def = lib.get("textures/custom/stone_wall").unwrap();
    let water_def = lib.get("textures/custom/water_pool").unwrap();
    let bush_def = lib.get("textures/custom/bush_cutout").unwrap();
    let model_def = lib.get("models/players/custom_soldier").unwrap();
    let settings = app.world().resource::<RenderSettings>().clone();
    let dummy_h = app
        .world_mut()
        .resource_mut::<Assets<Image>>()
        .add(Image::default());

    let (stone_mat, water_mat, bush_mat, model_mat) = {
        let mut mats = app.world_mut().resource_mut::<Assets<Q3EnhancedMaterial>>();
        let stone = mats.add(build_q3_enhanced_material(Q3MaterialBuildInputs {
            shader: stone_def,
            diffuse_texture: dummy_h.clone(),
            normal_texture: None,
            roughness_texture: None,
            height_texture: Some(dummy_h.clone()),
            diffuse_dims: Some((512, 512)),
            has_lightmap: true,
            settings: &settings,
            layer_textures: Default::default(),
        }));
        let water = mats.add(build_q3_enhanced_material(Q3MaterialBuildInputs {
            shader: water_def,
            diffuse_texture: dummy_h.clone(),
            normal_texture: None,
            roughness_texture: None,
            height_texture: None,
            diffuse_dims: Some((256, 256)),
            has_lightmap: false,
            settings: &settings,
            layer_textures: Default::default(),
        }));
        let bush = mats.add(build_q3_enhanced_material(Q3MaterialBuildInputs {
            shader: bush_def,
            diffuse_texture: dummy_h.clone(),
            normal_texture: None,
            roughness_texture: None,
            height_texture: None,
            diffuse_dims: Some((256, 256)),
            has_lightmap: false,
            settings: &settings,
            layer_textures: Default::default(),
        }));
        let model = mats.add(build_q3_enhanced_material(Q3MaterialBuildInputs {
            shader: model_def,
            diffuse_texture: dummy_h,
            normal_texture: None,
            roughness_texture: None,
            height_texture: None,
            diffuse_dims: Some((512, 512)),
            has_lightmap: false,
            settings: &settings,
            layer_textures: Default::default(),
        }));
        (stone, water, bush, model)
    };
    let model_entity = app
        .world_mut()
        .spawn((
            MeshMaterial3d(model_mat.clone()),
            LightgridLit::default(),
            GlobalTransform::from(Transform::from_xyz(16.0, 16.0, 16.0)),
        ))
        .id();

    // Turn ON every Visual Lab feature simultaneously!
    app.update();
    {
        let mut store = app.world_mut().resource_mut::<CvarStore>();
        enable_all_visual_lab_cvars(&mut store.0);
    }
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_millis(16));
    app.update();
    app.update();

    // Verify camera components: IBL uses FallbackHemisphere (no farbox), sun shafts auto-bypass
    // (no q3map_sun) while local point-light volumetrics (#310) still run on indoor fire lights,
    // and SSR, SMAA, CAS, and DepthPrepass are all cleanly attached.
    let w = app.world();
    assert!(w.get::<GeneratedEnvironmentMapLight>(cam).is_some());
    assert!(w.get::<ScreenSpaceReflections>(cam).is_some());
    assert!(w.get::<Smaa>(cam).is_some());
    assert!(w.get::<ContrastAdaptiveSharpening>(cam).is_some());
    assert!(w.get::<DepthPrepass>(cam).is_some());
    assert!(
        w.get::<VolumetricFog>(cam).is_some(),
        "local point-light volumetrics (#310) activate on indoor fire lights without q3map_sun"
    );
    assert!(w.get::<VolumetricLight>(sun).is_none());
    let diag = w.resource::<VisualLabDiagnostics>();
    assert_eq!(diag.ibl_mode, IblProbeMode::FallbackHemisphere);
    assert!(!diag.volumetric_active);
    assert!(diag.volumetric_note.contains("no q3map_sun"));

    // Turning off r_expVolumetricLocalLights proves sun shafts alone still auto-bypass on no-sun map.
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set("r_expVolumetricLocalLights", "0")
        .unwrap();
    app.update();
    app.update();
    assert!(
        app.world().get::<VolumetricFog>(cam).is_none(),
        "sun volumetric fog must auto-bypass on no-sun custom map when local volumetrics are off"
    );
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set("r_expVolumetricLocalLights", "1")
        .unwrap();
    app.update();
    app.update();
    let w = app.world();

    // Verify hard dynamic shadow cap <= MAX_DYNAMIC_SHADOW_LIGHTS (2) even with 8 nearby fire lights.
    let shadow_casters = fire_lights
        .iter()
        .filter(|&&e| {
            w.get::<PointLight>(e)
                .is_some_and(|l| l.shadow_maps_enabled)
        })
        .count();
    assert_eq!(shadow_casters, MAX_DYNAMIC_SHADOW_LIGHTS);

    // Verify material flags were safely routed per surface type.
    let mats = w.resource::<Assets<Q3EnhancedMaterial>>();
    let stone_flags = mats.get(&stone_mat).unwrap().extension.params.exp_info.x;
    assert_ne!(stone_flags & Q3_EXP_IBL, 0);
    assert_ne!(stone_flags & Q3_EXP_MICRO_DETAIL, 0);
    assert_ne!(stone_flags & Q3_EXP_POM, 0);
    assert_ne!(stone_flags & Q3_EXP_WEATHER_RAIN, 0);
    assert_ne!(stone_flags & Q3_EXP_UNDERWATER_CAUSTICS, 0);
    assert_eq!(stone_flags & Q3_EXP_WATER_DEPTH, 0);

    let water_flags = mats.get(&water_mat).unwrap().extension.params.exp_info.x;
    assert_ne!(water_flags & Q3_EXP_WATER_DEPTH, 0);
    assert_eq!(water_flags & Q3_EXP_POM, 0);

    let bush_flags = mats.get(&bush_mat).unwrap().extension.params.exp_info.x;
    assert_ne!(bush_flags & Q3_EXP_FOLIAGE_BACKLIGHT, 0);
    assert_eq!(bush_flags & Q3_EXP_POM, 0);

    // Lit models point at a shared directional lightgrid variant of their template (#206).
    let model_variant = &w
        .get::<MeshMaterial3d<Q3EnhancedMaterial>>(model_entity)
        .unwrap()
        .0;
    assert_ne!(*model_variant, model_mat);
    let model_flags = mats.get(model_variant).unwrap().extension.params.exp_info.x;
    assert_ne!(model_flags & Q3_EXP_DIR_LIGHTGRID, 0);

    // Switch to TAA and verify SMAA -> TAA swap.
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set("r_expAaMode", "taa")
        .unwrap();
    app.update();
    assert!(app.world().get::<TemporalAntiAliasing>(cam).is_some());
    assert!(app.world().get::<Smaa>(cam).is_none());

    // Opt out current custom map via r_expDisabledMaps -> every experimental component removes cleanly!
    {
        let mut store = app.world_mut().resource_mut::<CvarStore>();
        assert!(toggle_map_disabled_in_cvars(
            &mut store.0,
            "custom_indoor_rain"
        ));
    }
    app.update();
    let w = app.world();
    assert!(w.get::<GeneratedEnvironmentMapLight>(cam).is_none());
    assert!(w.get::<ScreenSpaceReflections>(cam).is_none());
    assert!(w.get::<TemporalAntiAliasing>(cam).is_none());
    assert!(w.get::<ContrastAdaptiveSharpening>(cam).is_none());
    assert_eq!(
        w.resource::<Assets<Q3EnhancedMaterial>>()
            .get(&stone_mat)
            .unwrap()
            .extension
            .params
            .exp_info
            .x,
        0
    );
}

#[test]
fn custom_map_guardrails_block_solid_grass_sway_decal_pom_and_patch_oom() {
    let mut lib = ShaderLibrary::new();
    lib.add_script(
        r#"
        // Solid opaque wall that happens to have "grass" and "tree" in its custom name:
        textures/mymap/solid_grass_tree_wall { { map textures/mymap/wall.tga } { map $lightmap } }
        // Natural organic tree trunk & cliff rock (eligible for triplanar close-up detail even in HD):
        models/mapobjects/trees_sd/winter_trunk { { map models/mapobjects/trees_sd/winter_trunk.tga } }
        textures/mymap/cliff_rock { surfaceparm stonesteps { map textures/mymap/cliff_rock.tga } { map $lightmap } }
        // Crafted metal door (must NEVER receive unrelated procedural normal noise):
        textures/metals_sd/door_a { surfaceparm metalsteps { map textures/metals_sd/door_a.tga } { map $lightmap } }
        // Genuine alpha-masked cutout bush:
        textures/mymap/fern_cutout { cull disable { map textures/mymap/fern.tga alphaFunc GE128 } }
        // Fallen ground leaves / dead branches (e.g. Oasis `floorpalmleaf`) must stay static:
        models/mapobjects/tree_desert_sd/floorpalmleaf {
            cull twosided
            surfaceparm alphashadow
            surfaceparm trans
            implicitMask models/mapobjects/tree_desert_sd/palm_leaf1.tga
        }
        models/mapobjects/plants_sd/deadbranch1 {
            cull twosided
            surfaceparm trans
            implicitMask -
        }
        // Decal / poster sign:
        textures/mymap/warning_sign { polygonOffset { map textures/mymap/sign.tga blendFunc blend } }
        // Scrolling lava/stone:
        textures/mymap/scrolling_stone { surfaceparm stonesteps { map textures/mymap/s.tga tcMod scroll 0.5 0 } }
        "#,
    );

    let solid_grass = lib.get("textures/mymap/solid_grass_tree_wall").unwrap();
    let solid_meta = compute_exp_meta_flags(solid_grass, true, Some((512, 512)));
    assert_eq!(
        solid_meta & Q3_META_ALLOW_FOLIAGE_SWAY,
        0,
        "opaque solid brushes must NEVER be flagged for foliage wind sway"
    );

    // Natural organic surfaces (tree bark, rocks, snow, terrain) stay eligible for world-space
    // close-up triplanar micro-detail even at HD resolutions, while crafted metal/doors/walls
    // rely purely on their HD diffuse and diffuse-derived 1K normal maps.
    let trunk = lib.get("models/mapobjects/trees_sd/winter_trunk").unwrap();
    let trunk_meta = compute_exp_meta_flags(trunk, false, Some((256, 2048)));
    assert_ne!(trunk_meta & Q3_META_ALLOW_MICRO_DETAIL, 0);

    let rock = lib.get("textures/mymap/cliff_rock").unwrap();
    let rock_meta = compute_exp_meta_flags(rock, true, Some((2048, 2048)));
    assert_ne!(rock_meta & Q3_META_ALLOW_MICRO_DETAIL, 0);

    let metal_door = lib.get("textures/metals_sd/door_a").unwrap();
    let door_meta = compute_exp_meta_flags(metal_door, true, Some((512, 1024)));
    assert_eq!(door_meta & Q3_META_ALLOW_MICRO_DETAIL, 0);

    let fern = lib.get("textures/mymap/fern_cutout").unwrap();
    let fern_meta = compute_exp_meta_flags(fern, false, Some((256, 256)));
    assert_ne!(fern_meta & Q3_META_ALLOW_FOLIAGE_SWAY, 0);
    assert_eq!(fern_meta & Q3_META_ALLOW_POM, 0);

    for static_litter in [
        "models/mapobjects/tree_desert_sd/floorpalmleaf",
        "models/mapobjects/plants_sd/deadbranch1",
    ] {
        let shader = lib.get(static_litter).unwrap();
        let meta = compute_exp_meta_flags(shader, false, Some((256, 256)));
        assert_eq!(
            meta & Q3_META_ALLOW_FOLIAGE_SWAY,
            0,
            "{static_litter} lies flat on the ground and must never sway"
        );
    }

    let sign = lib.get("textures/mymap/warning_sign").unwrap();
    let sign_meta = compute_exp_meta_flags(sign, false, Some((256, 256)));
    assert_eq!(sign_meta & Q3_META_ALLOW_MICRO_DETAIL, 0);
    assert_eq!(sign_meta & Q3_META_ALLOW_POM, 0);

    let scroll = lib.get("textures/mymap/scrolling_stone").unwrap();
    let scroll_meta = compute_exp_meta_flags(scroll, false, Some((256, 256)));
    assert_eq!(scroll_meta & Q3_META_ALLOW_POM, 0);

    // #193 Multi-scale normal+height generation caps >1024px inputs to protect map load times.
    let huge = RgbaImage::from_pixel(2048, 2048, image::Rgba([140, 120, 100, 255]));
    let (norm, height) = generate_multiscale_normal_and_height_map(&huge);
    assert!(norm.texture_descriptor.size.width <= 1024);
    assert!(height.texture_descriptor.size.width <= 1024);

    // #199 Adaptive Bezier patch tessellation scales up on normal maps and clamps on huge custom maps.
    let small_bsp = synthetic_bsp(20, false);
    assert_eq!(
        adaptive_patch_subdivisions(&small_bsp, 0),
        DEFAULT_PATCH_SUBDIVISIONS
    );
    assert!(adaptive_patch_subdivisions(&small_bsp, 2) > DEFAULT_PATCH_SUBDIVISIONS);

    let giant_trickjump_bsp = synthetic_bsp(4000, false);
    let capped = adaptive_patch_subdivisions(&giant_trickjump_bsp, 2);
    // 4000 patches * 4 subpatches = 16,000 subpatches -> capped so vertices stay bounded!
    let projected = 16_000 * (capped + 1) * (capped + 1);
    assert!(
        projected <= MAX_ADAPTIVE_PATCH_VERTICES || capped == DEFAULT_PATCH_SUBDIVISIONS,
        "projected={projected}, capped={capped}"
    );

    // #189 Empty lightgrid falls back cleanly to None (never NaN).
    assert!(sample_lightgrid_directional_et(&small_bsp, glam::Vec3::ZERO).is_none());
}

#[test]
fn foliage_sway_displaces_and_restores_exact_rest_positions() {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default()))
        .init_asset::<Mesh>()
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .init_resource::<LoadedMapAssets>()
        .insert_resource(VisualLabConfig {
            enabled: true,
            foliage: true,
            ..Default::default()
        })
        .insert_resource(WeatherConfig::default())
        .add_systems(Update, update_foliage_sway_system);

    let rest = vec![[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 20.0, 0.0]];
    let uvs = vec![[0.0, 1.0], [1.0, 1.0], [1.0, 0.0]];
    let mesh_h = app.world_mut().resource_mut::<Assets<Mesh>>().add(
        Mesh::new(
            bevy::mesh::PrimitiveTopology::TriangleList,
            bevy::asset::RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, rest.clone())
        .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs.clone()),
    );
    app.world_mut().spawn((
        Mesh3d(mesh_h.clone()),
        VisualLabFoliageSway::from_geometry(&rest, &uvs),
        Visibility::Inherited,
        // No visibility pass runs headless: mark the batch as on screen last frame.
        InheritedVisibility::VISIBLE,
        ViewVisibility::VISIBLE,
    ));

    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_secs_f32(0.5));
    app.update();

    let pos_swayed = match app
        .world()
        .resource::<Assets<Mesh>>()
        .get(&mesh_h)
        .unwrap()
        .attribute(Mesh::ATTRIBUTE_POSITION)
        .unwrap()
    {
        bevy::mesh::VertexAttributeValues::Float32x3(v) => v.clone(),
        _ => panic!("expected Float32x3"),
    };
    // Base vertices (uv.y == 1.0 -> weight 0) stay pinned; tip vertex (uv.y == 0.0) sways!
    assert_eq!(pos_swayed[0], rest[0]);
    assert_eq!(pos_swayed[1], rest[1]);
    assert_ne!(pos_swayed[2], rest[2]);

    // Turning foliage sway off restores exact rest coordinates.
    app.world_mut().resource_mut::<VisualLabConfig>().foliage = false;
    app.update();
    let pos_restored = match app
        .world()
        .resource::<Assets<Mesh>>()
        .get(&mesh_h)
        .unwrap()
        .attribute(Mesh::ATTRIBUTE_POSITION)
        .unwrap()
    {
        bevy::mesh::VertexAttributeValues::Float32x3(v) => v.clone(),
        _ => panic!("expected Float32x3"),
    };
    assert_eq!(pos_restored, rest);
}

#[test]
fn cosmetic_pbr_sidecars_do_not_alter_sv_pure_vfs_manifest() {
    let tmp = TempDir::new("svpure-sidecar");
    let etmain = tmp.0.join("etmain");
    let sidecars = tmp.0.join(PBR_SIDECAR_SUBDIR).join("textures/stone");
    std::fs::create_dir_all(&etmain).unwrap();
    std::fs::create_dir_all(&sidecars).unwrap();

    let vfs_before = Vfs::mount(VfsConfig::new(tmp.0.clone(), tmp.0.clone(), "etmain"))
        .expect("mount vfs before");
    let pure_before = vfs_before.referenced_pak_pure_checksums();

    // Add cosmetic normal & height sidecars in `<homepath>/etgold_pbr/`.
    let img = RgbaImage::from_pixel(8, 8, image::Rgba([128, 128, 255, 255]));
    img.save(sidecars.join("brick_n.png")).unwrap();
    img.save(sidecars.join("brick_h.png")).unwrap();

    let vfs_after = Vfs::mount(VfsConfig::new(tmp.0.clone(), tmp.0.clone(), "etmain"))
        .expect("mount vfs after");
    assert_eq!(
        pure_before,
        vfs_after.referenced_pak_pure_checksums(),
        "local cosmetic PBR sidecars must never alter sv_pure 1 pak checksums"
    );

    let root = tmp.0.join(PBR_SIDECAR_SUBDIR);
    assert!(resolve_cosmetic_sidecar_image(&root, "textures/stone/brick", "_n").is_some());
    assert!(resolve_cosmetic_sidecar_image(&root, "textures/stone/brick", "_h").is_some());
    assert!(
        resolve_cosmetic_sidecar_image(&root, "textures/stone/brick", "").is_none(),
        "diffuse overrides must be forbidden"
    );
    const {
        assert!(SKY_FLAG_EXP_ATMOSPHERE != 0);
    }
}

// -------------------------------------------------------------------------------------------------
// #187: persistence across restart (real EtCmdPlugin + EtConfigPlugin, isolated fs_homepath)
// -------------------------------------------------------------------------------------------------

/// Minimal headless app running the real command buffer + config startup / persistence plugins
/// against an isolated `fs_homepath` (no VFS: configs run after the no-data grace frames).
fn config_persistence_app(home: &std::path::Path) -> App {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        bevy::state::app::StatesPlugin,
        AssetPlugin::default(),
    ))
    .insert_resource(StartupCommands {
        lines: vec![
            format!("set fs_homepath {}", home.display()),
            "set com_maxfps 0".to_owned(),
        ],
    })
    .init_state::<UiScreen>()
    .init_resource::<CvarStore>()
    .init_resource::<KeyBindTable>()
    .init_resource::<InputState>()
    .init_resource::<ConsoleState>()
    .init_resource::<ClientGameSession>()
    .init_resource::<VisualLabConfig>()
    .init_resource::<VisualLabRuntimeAssets>()
    .add_message::<EtDataPathConfirmedEvent>()
    .add_plugins((EtCmdPlugin, EtConfigPlugin))
    .add_systems(Startup, register_visual_lab_cvars_system)
    .add_systems(
        Update,
        sync_visual_lab_cvars_system.after(CmdSystems::Execute),
    );
    app
}

fn wait_for_configs(app: &mut App) {
    for _ in 0..32 {
        app.update();
        if app.world().resource::<ConfigState>().is_loaded() {
            // One more frame so the cvar mirror sees the executed config.
            app.update();
            return;
        }
    }
    panic!("startup configs never finished loading");
}

#[test]
fn visual_lab_cvars_persist_to_etconfig_and_reapply_after_restart() {
    let home = TempDir::new("persist-home");
    let cfg_path;

    {
        let mut app = config_persistence_app(&home.0);
        wait_for_configs(&mut app);
        // `etconfig.cfg` lives in the active profile (`profiles/<cl_profile>/etconfig.cfg`).
        let profile = app
            .world()
            .resource::<CvarStore>()
            .0
            .get_str("cl_profile")
            .map(str::to_owned);
        cfg_path = home
            .0
            .join(DEFAULT_GAME)
            .join(config_rel_path(profile.as_deref()));
        assert!(cfg_path.ends_with(CONFIG_NAME));
        assert_eq!(
            *app.world().resource::<VisualLabConfig>(),
            VisualLabConfig::default(),
            "clean homepath starts with default ET Gold graduated config (experimental Off)"
        );

        // Toggle through the console like the Options UI / a player would.
        app.world_mut().write_message(ConsoleCommandEvent(
            "seta r_expEnabled 1; seta r_expIbl 1; seta r_expContactShadows 0; seta r_expSsr 1; \
             seta r_expAaMode taa; seta r_expSharpen 0.35; seta r_expPatchSubdivisions 2; \
             seta r_expDisabledMaps \"oasis,custom_trickjump\""
                .to_owned(),
        ));
        app.update();
        app.update();
        let cfg = app.world().resource::<VisualLabConfig>().clone();
        assert!(cfg.enabled && cfg.ibl && !cfg.contact_shadows && cfg.ssr);
        assert_eq!(cfg.aa_mode, VisualLabAaMode::Taa);

        // Clean shutdown writes etconfig.cfg.
        app.world_mut().write_message(AppExit::Success);
        app.update();
    }

    let text = std::fs::read_to_string(&cfg_path).expect("etconfig.cfg written on exit");
    for line in [
        "seta r_expEnabled \"1\"",
        "seta r_expIbl \"1\"",
        "seta r_expContactShadows \"0\"",
        "seta r_expSsr \"1\"",
        "seta r_expAaMode \"taa\"",
        "seta r_expPatchSubdivisions \"2\"",
    ] {
        assert!(
            text.contains(line),
            "missing `{line}` in etconfig.cfg:\n{text}"
        );
    }

    // Simulated restart: fresh App on the SAME homepath re-applies the archived cvars.
    {
        let mut app = config_persistence_app(&home.0);
        app.update();
        assert!(
            !app.world().resource::<VisualLabConfig>().enabled,
            "defaults before etconfig.cfg executes"
        );
        wait_for_configs(&mut app);
        let cfg = app.world().resource::<VisualLabConfig>();
        assert!(cfg.enabled && cfg.ibl && !cfg.contact_shadows && cfg.ssr);
        assert_eq!(cfg.aa_mode, VisualLabAaMode::Taa);
        assert!((cfg.sharpen - 0.35).abs() < 1e-4);
        assert_eq!(cfg.patch_subdivisions, 2);
        assert!(cfg.is_map_disabled(Some("maps/custom_trickjump.bsp")));
        assert!(
            !cfg.volumetric_fog,
            "untouched experimental features stay Off"
        );

        // Reset All restores defaults and the next write drops the overrides.
        {
            let mut store = app.world_mut().resource_mut::<CvarStore>();
            reset_all_visual_lab_cvars(&mut store.0);
        }
        app.update();
        app.world_mut().write_message(AppExit::Success);
        app.update();
    }
    let text = std::fs::read_to_string(&cfg_path).expect("etconfig.cfg rewritten");
    let cfg = VisualLabConfig::default();
    assert!(
        !text.contains("seta r_expEnabled \"1\"") && !text.contains("seta r_expAaMode \"taa\""),
        "reset values persisted:\n{text}"
    );
    let mut app = config_persistence_app(&home.0);
    wait_for_configs(&mut app);
    assert_eq!(*app.world().resource::<VisualLabConfig>(), cfg);
}

// -------------------------------------------------------------------------------------------------
// #202: synthetic custom-map regression matrix through the real map-loading path
// -------------------------------------------------------------------------------------------------

/// Surface flag `SURF_SKY`.
const SURF_SKY: i32 = 0x4;
/// Content flag `CONTENTS_SOLID`.
const CONTENTS_SOLID: i32 = 1;
/// Content flag `CONTENTS_WATER`.
const CONTENTS_WATER: i32 = 32;

#[derive(Clone)]
enum FixtureSurface {
    /// Axis-aligned quad: 4 corners (ET Z-up), lightmap index (`-1` = vertex lit).
    Quad {
        shader: usize,
        corners: [[f32; 3]; 4],
        lightmap: i32,
    },
    /// 3x3 Bezier patch with the given control points (row-major).
    Patch {
        shader: usize,
        ctrl: [[f32; 3]; 9],
        lightmap: i32,
    },
}

/// Clean-room synthetic IBSP v47 fixture (no proprietary data).
#[derive(Clone)]
struct BspFixture {
    name: &'static str,
    entities: String,
    shaders: Vec<(&'static str, i32, i32)>,
    surfaces: Vec<FixtureSurface>,
    /// Global fog shader (`fogs` lump entry with `brush_num -1`).
    global_fog: Option<&'static str>,
    lightgrid: bool,
    mins: [f32; 3],
    maxs: [f32; 3],
}

fn quad(shader: usize, z: f32, half: f32, lightmap: i32) -> FixtureSurface {
    FixtureSurface::Quad {
        shader,
        corners: [
            [-half, -half, z],
            [half, -half, z],
            [half, half, z],
            [-half, half, z],
        ],
        lightmap,
    }
}

fn wall(shader: usize, x: f32, half: f32, height: f32) -> FixtureSurface {
    FixtureSurface::Quad {
        shader,
        corners: [
            [x, -half, 0.0],
            [x, half, 0.0],
            [x, half, height],
            [x, -half, height],
        ],
        lightmap: 0,
    }
}

fn arch_patch(shader: usize, offset: [f32; 2], bulge: f32) -> FixtureSurface {
    let mut ctrl = [[0.0; 3]; 9];
    for r in 0..3 {
        for c in 0..3 {
            ctrl[r * 3 + c] = [
                offset[0] + c as f32 * 32.0,
                offset[1] + r as f32 * 32.0,
                if c == 1 { bulge } else { 0.0 } + 16.0,
            ];
        }
    }
    FixtureSurface::Patch {
        shader,
        ctrl,
        lightmap: 0,
    }
}

impl BspFixture {
    fn to_bytes(&self) -> Vec<u8> {
        let mut lumps: [Vec<u8>; LUMP_COUNT] = std::array::from_fn(|_| Vec::new());
        let le_i32 = |buf: &mut Vec<u8>, v: i32| buf.extend_from_slice(&v.to_le_bytes());
        let le_f32 = |buf: &mut Vec<u8>, v: f32| buf.extend_from_slice(&v.to_le_bytes());

        let mut ents = self.entities.clone().into_bytes();
        ents.push(0);
        lumps[LumpKind::Entities.index()] = ents;

        let mut shaders = Vec::new();
        for (name, surf, contents) in &self.shaders {
            let mut rec = vec![0_u8; 64];
            rec[..name.len()].copy_from_slice(name.as_bytes());
            shaders.extend_from_slice(&rec);
            le_i32(&mut shaders, *surf);
            le_i32(&mut shaders, *contents);
        }
        lumps[LumpKind::Shaders.index()] = shaders;

        let mut verts = Vec::new();
        let mut indexes = Vec::new();
        let mut faces = Vec::new();
        let mut n_verts = 0_i32;
        let push_vert = |verts: &mut Vec<u8>, p: [f32; 3], st: [f32; 2], n: [f32; 3]| {
            for f in p {
                le_f32(verts, f);
            }
            for f in st {
                le_f32(verts, f);
            }
            for f in st {
                le_f32(verts, f.clamp(0.0, 1.0));
            }
            for f in n {
                le_f32(verts, f);
            }
            verts.extend_from_slice(&[255, 255, 255, 255]);
        };
        for surf in &self.surfaces {
            let first_vert = n_verts;
            let first_index = (indexes.len() / 4) as i32;
            let (shader, ftype, nv, ni, pw, ph, lm) = match surf {
                FixtureSurface::Quad {
                    shader,
                    corners,
                    lightmap,
                } => {
                    let e1 = glam::Vec3::from(corners[1]) - glam::Vec3::from(corners[0]);
                    let e2 = glam::Vec3::from(corners[3]) - glam::Vec3::from(corners[0]);
                    let n = e1.cross(e2).normalize_or_zero();
                    for (i, c) in corners.iter().enumerate() {
                        let st = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]][i];
                        push_vert(&mut verts, *c, st, n.into());
                    }
                    for i in [0_i32, 2, 1, 0, 3, 2] {
                        le_i32(&mut indexes, i);
                    }
                    (*shader, 1, 4, 6, 0, 0, *lightmap)
                }
                FixtureSurface::Patch {
                    shader,
                    ctrl,
                    lightmap,
                } => {
                    for (i, p) in ctrl.iter().enumerate() {
                        let st = [(i % 3) as f32 * 0.5, (i / 3) as f32 * 0.5];
                        push_vert(&mut verts, *p, st, [0.0, 0.0, 1.0]);
                    }
                    (*shader, 2, 9, 0, 3, 3, *lightmap)
                }
            };
            n_verts += nv;
            le_i32(&mut faces, shader as i32);
            le_i32(&mut faces, -1);
            le_i32(&mut faces, ftype);
            le_i32(&mut faces, first_vert);
            le_i32(&mut faces, nv);
            le_i32(&mut faces, if ni > 0 { first_index } else { 0 });
            le_i32(&mut faces, ni);
            le_i32(&mut faces, lm);
            le_i32(&mut faces, 0);
            le_i32(&mut faces, 0);
            le_i32(&mut faces, if lm >= 0 { LIGHTMAP_WIDTH as i32 } else { 0 });
            le_i32(&mut faces, if lm >= 0 { LIGHTMAP_HEIGHT as i32 } else { 0 });
            for _ in 0..12 {
                le_f32(&mut faces, 0.0);
            }
            le_i32(&mut faces, pw);
            le_i32(&mut faces, ph);
        }
        lumps[LumpKind::DrawVerts.index()] = verts;
        lumps[LumpKind::DrawIndexes.index()] = indexes;
        lumps[LumpKind::Faces.index()] = faces;

        if self.surfaces.iter().any(|s| {
            matches!(
                s,
                FixtureSurface::Quad { lightmap: 0, .. }
                    | FixtureSurface::Patch { lightmap: 0, .. }
            )
        }) {
            lumps[LumpKind::Lightmaps.index()] =
                (0..LIGHTMAP_BYTES).map(|i| 96 + (i % 97) as u8).collect();
        }

        if let Some(fog) = self.global_fog {
            let mut rec = vec![0_u8; 64];
            rec[..fog.len()].copy_from_slice(fog.as_bytes());
            le_i32(&mut rec, -1);
            le_i32(&mut rec, -1);
            lumps[LumpKind::Fogs.index()] = rec;
        }

        // Worldspawn model `*0` covering every surface.
        let mut model = Vec::new();
        for f in self.mins.iter().chain(self.maxs.iter()) {
            le_f32(&mut model, *f);
        }
        for i in [0_i32, self.surfaces.len() as i32, 0, 0] {
            le_i32(&mut model, i);
        }
        lumps[LumpKind::Models.index()] = model;

        if self.lightgrid {
            let probe = LightGrid::from_world_bounds(
                glam::Vec3::from(self.mins),
                glam::Vec3::from(self.maxs),
                DEFAULT_LIGHTGRID_SIZE,
                Vec::new(),
            );
            let [bx, by, bz] = probe.bounds;
            let cells = bx.max(1) * by.max(1) * bz.max(1);
            let mut grid = Vec::with_capacity(cells * 8);
            for i in 0..cells {
                grid.extend_from_slice(&[70, 66, 60, 210, 190, 150, (i % 255) as u8, 48]);
            }
            lumps[LumpKind::LightGrid.index()] = grid;
        }

        // 2 PVS clusters (cluster 0 sees {0}, cluster 1 sees {0, 1}).
        let mut vis = Vec::new();
        le_i32(&mut vis, 2);
        le_i32(&mut vis, 1);
        vis.extend_from_slice(&[0b01, 0b11]);
        lumps[LumpKind::VisData.index()] = vis;

        let mut raw = Vec::new();
        raw.extend_from_slice(&BSP_MAGIC);
        raw.extend_from_slice(&BSP_VERSION.to_le_bytes());
        let dir_start = raw.len();
        raw.resize(dir_start + LUMP_COUNT * 8, 0);
        for kind in LumpKind::ALL {
            let payload = &lumps[kind.index()];
            let off = raw.len() as i32;
            let e = dir_start + kind.index() * 8;
            raw[e..e + 4].copy_from_slice(&off.to_le_bytes());
            raw[e + 4..e + 8].copy_from_slice(&(payload.len() as i32).to_le_bytes());
            raw.extend_from_slice(payload);
        }
        raw
    }
}

/// Clean-room shader scripts exercising standard, sky, fog and deliberately non-standard /
/// degenerate shader syntax.
const FIXTURE_SHADERS: &str = r#"
textures/vlab/floor
{
    surfaceparm stonesteps
    {
        map textures/vlab/floor.png
    }
    {
        map $lightmap
        blendFunc filter
    }
}
textures/vlab/metal
{
    surfaceparm metalsteps
    {
        map textures/vlab/metal.png
    }
    {
        map $lightmap
        blendFunc filter
    }
}
textures/vlab/fern
{
    cull disable
    surfaceparm nonsolid
    {
        map textures/vlab/fern.png
        alphaFunc GE128
    }
}
textures/vlab/pool
{
    surfaceparm water
    surfaceparm trans
    waterfogvars ( 0.1 0.25 0.3 ) 0.002
    {
        map textures/vlab/pool.png
        blendFunc blend
        tcMod scroll 0.02 0.01
    }
}
textures/vlab/sky_sunny
{
    surfaceparm sky
    surfaceparm noimpact
    surfaceparm nolightmap
    skyParms env/vlab/sunny 512 -
    q3map_sun 1 0.95 0.85 160 45 60
    {
        map textures/vlab/clouds.png
        tcMod scroll 0.01 0.005
        blendFunc add
    }
}
textures/vlab/sky_clouds_only
{
    surfaceparm sky
    surfaceparm noimpact
    skyParms - 384 -
    skyfogvars ( 0.55 0.6 0.65 ) 0.8
    {
        map textures/vlab/clouds.png
        tcMod scroll 0.02 0
    }
}
textures/vlab/fog_dense
{
    surfaceparm fog
    surfaceparm nonsolid
    fogparms ( 0.45 0.5 0.55 ) 48
}
textures/vlab/haze
{
    fogvars ( 0.5 0.52 0.55 ) 64
    {
        map textures/vlab/floor.png
    }
}
textures/vlab/sky_zero_sun
{
    surfaceparm sky
    skyParms - 0 -
    q3map_sun 0 0 0 0 90 90
    fogvars ( 0 0 0 ) 0
}
textures/vlab/weird_deform
{
    cull none
    deformVertexes wave 0 sin 0 0 0 0
    deformVertexes move 0 0 0 sin 0 0 0 0
    {
        map textures/vlab/does_not_exist.tga
        rgbGen wave sin 0 0 0 0
        alphaGen wave inversesawtooth 0 0 0 0
        tcMod scale 0 0
        tcMod rotate 99999999
        tcMod turb 0 0 0 0
        tcMod stretch sin 0 0 0 0
        blendFunc GL_DST_COLOR GL_ONE_MINUS_DST_ALPHA
        alphaFunc GT0
        depthFunc equal
    }
    {
        animMap 0 textures/vlab/a.tga textures/vlab/b.tga
        tcGen environment
        blendFunc add
    }
}
textures/vlab/unknown_keywords
{
    q3map_nonsense 1 2 3
    frobnicate 42
    sort 999999
    polygonOffset
    {
        clampmap textures/vlab/missing_clamp.jpg
        rgbGen const ( 99 -5 1e30 )
        alphaGen const 1e30
        tcGen vector ( 0 0 0 ) ( 0 0 0 )
        bogusStageKey 1
    }
}
textures/vlab/nodraw
{
    surfaceparm nodraw
    surfaceparm nonsolid
}
"#;

fn png_bytes(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let img = RgbaImage::from_fn(w, h, |x, y| {
        let shade = ((x * 13 + y * 7) % 64) as u8;
        image::Rgba([
            rgba[0].saturating_add(shade / 2),
            rgba[1].saturating_add(shade / 3),
            rgba[2],
            rgba[3],
        ])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)
        .expect("encode png");
    out.into_inner()
}

/// The edge-case custom-map archetypes of the regression matrix (`#202`).
fn fixture_maps() -> Vec<BspFixture> {
    let floor = ("textures/vlab/floor", 0, CONTENTS_SOLID);
    let lights = r#"{"classname" "light" "origin" "64 64 96" "light" "300" "_color" "1 0.9 0.8"}
{"classname" "props_flamebarrel" "origin" "-96 32 24"}
{"classname" "light" "origin" "-128 -128 96" "light" "250"}
"#;
    let spawn = r#"{"classname" "info_player_deathmatch" "origin" "0 0 32" "angle" "90"}"#;
    vec![
        // 1. Sunny outdoor (oasis-like): farbox + q3map_sun + lightgrid + foliage + water +
        //    patches + fire lights. Positive control: features must actually engage.
        BspFixture {
            name: "vlab_sunny",
            entities: format!("{{\"classname\" \"worldspawn\"}}\n{spawn}\n{lights}"),
            shaders: vec![
                floor,
                ("textures/vlab/sky_sunny", SURF_SKY, 0),
                ("textures/vlab/fern", 0, 0),
                ("textures/vlab/pool", 0, CONTENTS_WATER),
                ("textures/vlab/metal", 0, CONTENTS_SOLID),
            ],
            surfaces: {
                let mut s = vec![
                    quad(0, 0.0, 512.0, 0),
                    quad(1, 512.0, 512.0, -1),
                    FixtureSurface::Quad {
                        shader: 2,
                        corners: [
                            [100.0, 0.0, 0.0],
                            [140.0, 0.0, 0.0],
                            [140.0, 0.0, 48.0],
                            [100.0, 0.0, 48.0],
                        ],
                        lightmap: -1,
                    },
                    quad(3, 4.0, 96.0, -1),
                    wall(4, 256.0, 256.0, 192.0),
                ];
                for i in 0..6 {
                    s.push(arch_patch(4, [i as f32 * 80.0 - 240.0, 200.0], 24.0));
                }
                s
            },
            global_fog: None,
            lightgrid: true,
            mins: [-512.0, -512.0, -64.0],
            maxs: [512.0, 512.0, 576.0],
        },
        // 2. No-sky indoor bunker: no sky shader, no sun, no fog, empty lightgrid, no lights.
        BspFixture {
            name: "vlab_nosky",
            entities: format!("{{\"classname\" \"worldspawn\"}}\n{spawn}\n"),
            shaders: vec![floor, ("textures/vlab/metal", 0, CONTENTS_SOLID)],
            surfaces: vec![
                quad(0, 0.0, 256.0, 0),
                quad(1, 160.0, 256.0, 0),
                wall(1, 256.0, 256.0, 160.0),
                wall(1, -256.0, 256.0, 160.0),
            ],
            global_fog: None,
            lightgrid: false,
            mins: [-256.0, -256.0, -16.0],
            maxs: [256.0, 256.0, 176.0],
        },
        // 3. Dense fog + cloud-only sky (no farbox, no sun): global fogparms with a 48-unit
        //    opaque depth plus a 64-unit fogvars haze.
        BspFixture {
            name: "vlab_densefog",
            entities: format!("{{\"classname\" \"worldspawn\"}}\n{spawn}\n{lights}"),
            shaders: vec![
                floor,
                ("textures/vlab/sky_clouds_only", SURF_SKY, 0),
                ("textures/vlab/fog_dense", 0, 0x40),
                ("textures/vlab/haze", 0, CONTENTS_SOLID),
            ],
            surfaces: vec![
                quad(0, 0.0, 1024.0, 0),
                quad(1, 768.0, 1024.0, -1),
                wall(3, 512.0, 512.0, 256.0),
            ],
            global_fog: Some("textures/vlab/fog_dense"),
            lightgrid: true,
            mins: [-1024.0, -1024.0, -32.0],
            maxs: [1024.0, 1024.0, 800.0],
        },
        // 4. Non-standard shaders: zero-colour / zero-intensity sun, zero-distance fogvars,
        //    degenerate deforms / tcMods, unknown keywords, missing textures, nodraw, vertex-lit
        //    surfaces, a degenerate (zero-area) patch, high patch count, no lightgrid.
        BspFixture {
            name: "vlab_weird",
            entities: format!(
                "{{\"classname\" \"worldspawn\" \"gridsize\" \"0 0 0\" \"_color\" \"nan nan nan\"}}\n{spawn}\n\
                 {{\"classname\" \"light\" \"origin\" \"0 0 64\" \"light\" \"0\" \"_color\" \"0 0 0\"}}\n"
            ),
            shaders: vec![
                ("textures/vlab/weird_deform", 0, CONTENTS_SOLID),
                ("textures/vlab/unknown_keywords", 0, CONTENTS_SOLID),
                ("textures/vlab/sky_zero_sun", SURF_SKY, 0),
                ("textures/vlab/nodraw", 0x80, 0),
                ("textures/vlab/no_script_at_all", 0, CONTENTS_SOLID),
                ("textures/vlab/fern", 0, 0),
            ],
            surfaces: {
                let mut s = vec![
                    quad(0, 0.0, 512.0, -1),
                    quad(1, 32.0, 128.0, -1),
                    quad(2, 512.0, 512.0, -1),
                    quad(3, 64.0, 64.0, -1),
                    wall(4, 300.0, 200.0, 128.0),
                    quad(5, 8.0, 32.0, -1),
                    // Degenerate patch: every control point identical (zero-area normals).
                    FixtureSurface::Patch {
                        shader: 1,
                        ctrl: [[10.0, 10.0, 10.0]; 9],
                        lightmap: -1,
                    },
                ];
                for i in 0..400 {
                    let x = (i % 20) as f32 * 40.0 - 400.0;
                    let y = (i / 20) as f32 * 40.0 - 400.0;
                    s.push(arch_patch(i % 2, [x, y], 12.0 + (i % 5) as f32 * 8.0));
                }
                s
            },
            global_fog: None,
            lightgrid: false,
            mins: [-512.0, -512.0, -32.0],
            maxs: [512.0, 512.0, 576.0],
        },
        // 5. Sky portal (`props_skyportal`) + cloud-only sky.
        BspFixture {
            name: "vlab_portal",
            entities: format!(
                "{{\"classname\" \"worldspawn\"}}\n{spawn}\n\
                 {{\"classname\" \"props_skyportal\" \"origin\" \"0 0 2048\" \"fov\" \"90\"}}\n"
            ),
            shaders: vec![floor, ("textures/vlab/sky_clouds_only", SURF_SKY, 0)],
            surfaces: vec![quad(0, 0.0, 512.0, 0), quad(1, 512.0, 512.0, -1)],
            global_fog: None,
            lightgrid: true,
            mins: [-512.0, -512.0, -64.0],
            maxs: [512.0, 512.0, 2112.0],
        },
    ]
}

/// Writes every fixture map, the shader script and procedural CC0 textures into `root/etmain`.
fn write_fixture_basedir(root: &std::path::Path) {
    let etmain = root.join(DEFAULT_GAME);
    let files: Vec<(String, Vec<u8>)> = fixture_maps()
        .iter()
        .map(|f| (format!("maps/{}.bsp", f.name), f.to_bytes()))
        .chain([
            (
                "scripts/vlab_fixtures.shader".to_owned(),
                FIXTURE_SHADERS.as_bytes().to_vec(),
            ),
            (
                "textures/vlab/floor.png".to_owned(),
                png_bytes(64, 64, [150, 130, 100, 255]),
            ),
            (
                "textures/vlab/metal.png".to_owned(),
                png_bytes(64, 64, [120, 125, 130, 255]),
            ),
            (
                "textures/vlab/fern.png".to_owned(),
                png_bytes(32, 32, [40, 140, 50, 200]),
            ),
            (
                "textures/vlab/pool.png".to_owned(),
                png_bytes(32, 32, [30, 80, 110, 160]),
            ),
            (
                "textures/vlab/clouds.png".to_owned(),
                png_bytes(64, 64, [200, 205, 215, 255]),
            ),
        ])
        .chain(["rt", "bk", "lf", "ft", "up", "dn"].iter().map(|face| {
            (
                format!("env/vlab/sunny_{face}.png"),
                png_bytes(32, 32, [90, 140, 220, 255]),
            )
        }))
        .collect();
    // A second sun-lit map for back-to-back map switches with volumetric fog active.
    let sunny_b = fixture_maps()
        .into_iter()
        .find(|f| f.name == "vlab_sunny")
        .map(|f| ("maps/vlab_sunny_b.bsp".to_owned(), f.to_bytes()));
    for (path, bytes) in files.into_iter().chain(sunny_b) {
        let full = etmain.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, bytes).unwrap();
    }
}

/// Headless app wired with the real map loader, fog, sky and every Visual Lab system in the
/// same order as `EtRenderPlugin`.
fn map_matrix_app(vfs: Vfs) -> (App, Entity) {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default()))
        .init_asset::<Image>()
        .init_asset::<Mesh>()
        .init_asset::<StandardMaterial>()
        .init_asset::<Q3EnhancedMaterial>()
        .init_asset::<SkyMaterial>()
        .add_message::<LoadMapRequest>()
        .insert_resource(MapVfsResource::new(vfs))
        .init_resource::<CvarStore>()
        .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .init_resource::<RenderCvarState>()
        .init_resource::<Q3MaterialAnimations>()
        .init_resource::<TextureCache>()
        .init_resource::<LoadedMapAssets>()
        .init_resource::<GlobalAmbientLight>()
        .init_resource::<DirectionalLightShadowMap>()
        .init_resource::<ShaderRemapState>()
        .init_resource::<MapLoadState>()
        .init_resource::<GlobalFogState>()
        .init_resource::<MapCollision>()
        .init_resource::<SkyPortalState>()
        .init_resource::<SkyRenderState>()
        .init_resource::<CombatLightPool>()
        .init_resource::<ModelMaterialCache>()
        .init_resource::<VfxQuality>()
        .init_resource::<VisualLabConfig>()
        .init_resource::<VisualLabDiagnostics>()
        .init_resource::<VisualLabRuntimeAssets>()
        .add_systems(Startup, register_visual_lab_cvars_system)
        .add_systems(
            Update,
            (
                sync_visual_lab_cvars_system,
                handle_load_map_requests_system.after(sync_visual_lab_cvars_system),
                refresh_map_fog_system.after(handle_load_map_requests_system),
                spawn_map_sky_system.after(handle_load_map_requests_system),
                refresh_visual_lab_map_assets_system
                    .after(refresh_map_fog_system)
                    .after(spawn_map_sky_system),
                apply_visual_lab_camera_system.after(refresh_visual_lab_map_assets_system),
                sync_visual_lab_materials_system.after(refresh_visual_lab_map_assets_system),
                update_visual_lab_lights_system.after(handle_load_map_requests_system),
                update_foliage_sway_system.after(handle_load_map_requests_system),
                update_dynamic_lightgrid_system.after(sync_visual_lab_cvars_system),
                update_sky_system.after(refresh_visual_lab_map_assets_system),
                update_visual_lab_diagnostics_system
                    .after(apply_visual_lab_camera_system)
                    .after(update_visual_lab_lights_system)
                    .after(update_foliage_sway_system),
            ),
        );
    let cam = app
        .world_mut()
        .spawn((
            Camera3d::default(),
            Transform::from_xyz(0.0, 64.0, 0.0),
            GlobalTransform::default(),
        ))
        .id();
    app.update();
    (app, cam)
}

fn step(app: &mut App) {
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_millis(16));
    app.update();
}

fn load_map_and_settle(app: &mut App, map: &str) {
    app.world_mut().write_message(LoadMapRequest::new(map));
    for _ in 0..3000 {
        step(app);
        let loaded = app.world().resource::<LoadedMapAssets>();
        if loaded.map_name.as_deref() == Some(map) && loaded.bsp.is_some() {
            for _ in 0..8 {
                step(app);
            }
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("background load of {map} never completed");
}

/// Intentional infinities in Bevy defaults (`StandardMaterial::attenuation_distance`).
const ALLOWED_INFINITE_FIELDS: &[&str] = &["attenuation_distance: inf"];

/// Returns the context of the first `NaN` / `inf` token in a value's `Debug` representation.
fn non_finite_context(debug: &str) -> Option<String> {
    let is_token = |i: usize, len: usize| {
        let before = debug[..i].chars().next_back().unwrap_or(' ');
        let after = debug[i + len..].chars().next().unwrap_or(' ');
        !before.is_ascii_alphanumeric() && !after.is_ascii_alphanumeric() && after != '_'
    };
    let allowed = |i: usize| {
        ALLOWED_INFINITE_FIELDS.iter().any(|f| {
            let start = i + 3 - f.len().min(i + 3);
            debug.get(start..i + 3) == Some(*f)
        })
    };
    let hit = debug
        .match_indices("NaN")
        .map(|(i, _)| i)
        .find(|&i| is_token(i, 3))
        .or_else(|| {
            debug
                .match_indices("inf")
                .map(|(i, _)| i)
                .find(|&i| is_token(i, 3) && !allowed(i))
        })?;
    let lo = debug.floor_char_boundary(hit.saturating_sub(120));
    let hi = debug.ceil_char_boundary((hit + 40).min(debug.len()));
    Some(debug[lo..hi].to_owned())
}

fn assert_all_finite(app: &mut App, map: &str) {
    let mut bad: Vec<String> = Vec::new();
    let mut check = |label: String, debug: String| {
        if let Some(ctx) = non_finite_context(&debug) {
            bad.push(format!("{label}: ...{ctx}..."));
        }
    };
    {
        let world = app.world();
        for (id, m) in world.resource::<Assets<Q3EnhancedMaterial>>().iter() {
            check(format!("Q3EnhancedMaterial {id:?}"), format!("{m:?}"));
        }
        for (id, m) in world.resource::<Assets<SkyMaterial>>().iter() {
            check(format!("SkyMaterial {id:?}"), format!("{:?}", m.params));
        }
        for (id, m) in world.resource::<Assets<StandardMaterial>>().iter() {
            check(format!("StandardMaterial {id:?}"), format!("{m:?}"));
        }
        check(
            "GlobalFogState".to_owned(),
            format!("{:?}", world.resource::<GlobalFogState>()),
        );
        check(
            "VisualLabDiagnostics".to_owned(),
            format!("{:?}", world.resource::<VisualLabDiagnostics>()),
        );
        let rt = world.resource::<VisualLabRuntimeAssets>();
        check(
            "VisualLabRuntimeAssets".to_owned(),
            format!(
                "{:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
                rt.sun_dir_et,
                rt.sun_dir_bevy,
                rt.sun_color_linear,
                rt.sky_reflect_tint,
                rt.sky_horizon_tint,
                rt.world_center_bevy,
                rt.world_extents_bevy,
                rt.ceiling_bounds
            ),
        );
        check(
            "GlobalAmbientLight".to_owned(),
            format!("{:?}", world.resource::<GlobalAmbientLight>()),
        );
        for (id, mesh) in world.resource::<Assets<Mesh>>().iter() {
            for (attr, values) in mesh.attributes() {
                let finite = match values {
                    VertexAttributeValues::Float32(v) => v.iter().all(|f| f.is_finite()),
                    VertexAttributeValues::Float32x2(v) => {
                        v.iter().flatten().all(|f| f.is_finite())
                    }
                    VertexAttributeValues::Float32x3(v) => {
                        v.iter().flatten().all(|f| f.is_finite())
                    }
                    VertexAttributeValues::Float32x4(v) => {
                        v.iter().flatten().all(|f| f.is_finite())
                    }
                    _ => true,
                };
                if !finite {
                    check(
                        format!("Mesh {id:?} attribute {}", attr.name),
                        "NaN".to_owned(),
                    );
                }
            }
        }
    }
    macro_rules! scan_components {
        ($($ty:ty),* $(,)?) => {$(
            let mut q = app.world_mut().query::<(Entity, &$ty)>();
            for (e, c) in q.iter(app.world()) {
                check(
                    format!("{} on {e:?}", stringify!($ty)),
                    format!("{:?}", c.as_partial_reflect()),
                );
            }
        )*};
    }
    scan_components!(
        Transform,
        PointLight,
        DirectionalLight,
        SpotLight,
        DistanceFog,
        VolumetricFog,
        FogVolume,
        GeneratedEnvironmentMapLight,
        ContrastAdaptiveSharpening,
        ScreenSpaceReflections,
    );
    assert!(
        bad.is_empty(),
        "{map}: non-finite values with every Visual Lab flag on:\n{}",
        bad.join("\n")
    );
}

fn feature_status(app: &App, cvar: &str) -> FeatureStatus {
    let diag = app.world().resource::<VisualLabDiagnostics>();
    diag.feature_note(cvar)
        .unwrap_or_else(|| panic!("no feature note for {cvar}: {:?}", diag.feature_notes))
        .status
}

fn exp_flags_of_all_materials(app: &App) -> Vec<u32> {
    app.world()
        .resource::<Assets<Q3EnhancedMaterial>>()
        .iter()
        .map(|(_, m)| m.extension.params.exp_info.x)
        .collect()
}

fn atmosphere_flagged_skies(app: &App) -> usize {
    app.world()
        .resource::<Assets<SkyMaterial>>()
        .iter()
        .filter(|(_, m)| m.params.flags & SKY_FLAG_EXP_ATMOSPHERE != 0)
        .count()
}

#[test]
fn regression_matrix_loads_edge_case_maps_with_every_flag_on_without_nan_or_panic() {
    let base = TempDir::new("matrix-base");
    write_fixture_basedir(&base.0);
    let vfs = Vfs::mount(VfsConfig::new(&base.0, "", DEFAULT_GAME)).expect("mount fixture VFS");
    let (mut app, cam) = map_matrix_app(vfs);
    {
        let mut store = app.world_mut().resource_mut::<CvarStore>();
        enable_all_visual_lab_cvars(&mut store.0);
    }
    step(&mut app);
    assert!(app.world().resource::<VisualLabConfig>().enabled);

    // 1. Sunny farbox map: every sky-derived feature engages (positive control).
    app.insert_resource(WeatherConfig {
        kind: WeatherKind::Rain,
        ..Default::default()
    });
    load_map_and_settle(&mut app, "vlab_sunny");
    assert_all_finite(&mut app, "vlab_sunny");
    {
        let diag = app.world().resource::<VisualLabDiagnostics>();
        assert!(diag.has_sky_shader && diag.has_farbox && diag.has_sun && diag.has_lightgrid);
        assert_eq!(diag.ibl_mode, IblProbeMode::FarboxCubemap);
        assert!(diag.patch_count >= 6);
        assert!(diag.effective_active);
    }
    assert!(
        app.world()
            .get::<GeneratedEnvironmentMapLight>(cam)
            .is_some()
    );
    assert_eq!(feature_status(&app, "r_expIbl"), FeatureStatus::Active);
    assert_eq!(
        feature_status(&app, "r_expDirLightgrid"),
        FeatureStatus::Active
    );
    assert_eq!(
        feature_status(&app, "r_expSkyAtmosphere"),
        FeatureStatus::Active
    );
    assert_eq!(
        feature_status(&app, "r_expVolumetricFog"),
        FeatureStatus::Active
    );
    assert_eq!(
        feature_status(&app, "r_expLightFlicker"),
        FeatureStatus::Active
    );
    assert_eq!(
        feature_status(&app, "r_expPatchSubdivisions"),
        FeatureStatus::Active
    );
    assert!(app.world().get::<VolumetricFog>(cam).is_some());
    assert!(
        atmosphere_flagged_skies(&app) > 0,
        "sky atmosphere flag set on the farbox sky"
    );
    assert!(
        exp_flags_of_all_materials(&app)
            .iter()
            .any(|&f| f & Q3_EXP_IBL != 0)
    );

    // Classic preset bypasses every hook on a fully featured map (#187).
    app.insert_resource(RenderSettings::with_preset(VisualPreset::Classic));
    for _ in 0..4 {
        step(&mut app);
    }
    assert_all_finite(&mut app, "vlab_sunny (Classic)");
    {
        let w = app.world();
        assert!(w.get::<GeneratedEnvironmentMapLight>(cam).is_none());
        assert!(w.get::<ScreenSpaceReflections>(cam).is_none());
        assert!(w.get::<Smaa>(cam).is_none());
        assert!(w.get::<TemporalAntiAliasing>(cam).is_none());
        assert!(w.get::<ContrastAdaptiveSharpening>(cam).is_none());
        assert!(w.get::<VolumetricFog>(cam).is_none());
        let diag = w.resource::<VisualLabDiagnostics>();
        assert!(!diag.effective_active);
        assert!(!diag.feature_notes.is_empty());
        assert!(
            diag.feature_notes
                .iter()
                .all(|n| n.status == FeatureStatus::Bypassed && n.note.contains("Classic")),
            "{:?}",
            diag.feature_notes
        );
        let mut suns = app
            .world_mut()
            .query_filtered::<Entity, With<VolumetricLight>>();
        assert_eq!(suns.iter(app.world()).count(), 0);
    }
    assert!(
        exp_flags_of_all_materials(&app).iter().all(|&f| f == 0),
        "Classic must clear every experimental material flag"
    );
    assert_eq!(atmosphere_flagged_skies(&app), 0);
    let mut lights = app.world_mut().query::<(&MapPointLight, &PointLight)>();
    for (ml, pl) in lights.iter(app.world()) {
        assert!(!pl.shadow_maps_enabled);
        assert_eq!(
            pl.intensity, ml.base_intensity,
            "flicker restored under Classic"
        );
    }
    app.insert_resource(RenderSettings::with_preset(VisualPreset::EtGold));
    app.insert_resource(WeatherConfig::default());
    step(&mut app);

    // 2. No sky: sky-derived features bypass cleanly (IBL falls back, no atmosphere/shafts).
    load_map_and_settle(&mut app, "vlab_nosky");
    assert_all_finite(&mut app, "vlab_nosky");
    {
        let diag = app.world().resource::<VisualLabDiagnostics>();
        assert!(!diag.has_sky_shader && !diag.has_sun && !diag.has_lightgrid);
        assert_eq!(diag.ibl_mode, IblProbeMode::FallbackHemisphere);
        assert!(!diag.volumetric_active);
    }
    assert!(app.world().get::<VolumetricFog>(cam).is_none());
    assert_eq!(atmosphere_flagged_skies(&app), 0);
    assert_eq!(
        feature_status(&app, "r_expSkyAtmosphere"),
        FeatureStatus::Bypassed
    );
    assert_eq!(
        feature_status(&app, "r_expVolumetricFog"),
        FeatureStatus::Bypassed
    );
    assert_eq!(
        feature_status(&app, "r_expDirLightgrid"),
        FeatureStatus::Bypassed
    );
    assert_eq!(
        feature_status(&app, "r_expWeatherSurfaces"),
        FeatureStatus::Idle
    );
    assert_eq!(
        feature_status(&app, "r_expLightFlicker"),
        FeatureStatus::Idle
    );
    assert_eq!(feature_status(&app, "r_expIbl"), FeatureStatus::Active);
    assert!(
        app.world()
            .resource::<VisualLabDiagnostics>()
            .feature_note("r_expIbl")
            .unwrap()
            .note
            .contains("no sky shader")
    );

    // 3. Dense fog + cloud-only sky: fog detected, IBL falls back (no farbox), no sun shafts.
    load_map_and_settle(&mut app, "vlab_densefog");
    assert_all_finite(&mut app, "vlab_densefog");
    {
        let diag = app.world().resource::<VisualLabDiagnostics>();
        assert!(diag.has_fog && diag.has_sky_shader && !diag.has_farbox && !diag.has_sun);
        assert_eq!(diag.ibl_mode, IblProbeMode::FallbackHemisphere);
    }
    assert!(app.world().resource::<GlobalFogState>().map.is_some());
    assert_eq!(
        feature_status(&app, "r_expVolumetricFog"),
        FeatureStatus::Bypassed
    );
    assert_eq!(
        feature_status(&app, "r_expSkyAtmosphere"),
        FeatureStatus::Active
    );

    // 4. Non-standard shaders, zero sun, degenerate patch, 400 patches, vertex-lit, no grid.
    load_map_and_settle(&mut app, "vlab_weird");
    assert_all_finite(&mut app, "vlab_weird");
    {
        let diag = app.world().resource::<VisualLabDiagnostics>();
        assert!(diag.patch_count > 400);
        assert!(!diag.has_lightgrid);
        assert!(diag.patch_subdivisions_used >= DEFAULT_PATCH_SUBDIVISIONS);
    }
    assert_eq!(
        feature_status(&app, "r_expDirLightgrid"),
        FeatureStatus::Bypassed
    );

    // 5. Sky portal: atmosphere bypasses on the 3D sky portal.
    load_map_and_settle(&mut app, "vlab_portal");
    assert_all_finite(&mut app, "vlab_portal");
    assert!(
        app.world()
            .resource::<VisualLabDiagnostics>()
            .has_sky_portal
    );
    assert_eq!(
        feature_status(&app, "r_expSkyAtmosphere"),
        FeatureStatus::Bypassed
    );

    // Per-map opt-out of the loaded custom map bypasses everything and clears material flags.
    {
        let mut store = app.world_mut().resource_mut::<CvarStore>();
        assert!(toggle_map_disabled_in_cvars(&mut store.0, "vlab_portal"));
    }
    for _ in 0..3 {
        step(&mut app);
    }
    assert!(exp_flags_of_all_materials(&app).iter().all(|&f| f == 0));
    assert_eq!(feature_status(&app, "r_expIbl"), FeatureStatus::Bypassed);
    assert_all_finite(&mut app, "vlab_portal (opted out)");
}

#[test]
fn default_et_gold_graduates_core_features_and_keeps_experimental_off_and_classic_pure() {
    let base = TempDir::new("matrix-etgold-defaults");
    write_fixture_basedir(&base.0);
    let vfs = Vfs::mount(VfsConfig::new(&base.0, "", DEFAULT_GAME)).expect("mount fixture VFS");
    let (mut app, cam) = map_matrix_app(vfs);

    // Zero `r_exp*` overrides: `r_expEnabled` remains 0 while graduated features run on ET Gold.
    assert!(!app.world().resource::<VisualLabConfig>().enabled);
    load_map_and_settle(&mut app, "vlab_sunny");
    assert_all_finite(&mut app, "vlab_sunny (default ET Gold)");
    {
        let w = app.world();
        let diag = w.resource::<VisualLabDiagnostics>();
        assert!(diag.effective_active);
        assert_eq!(diag.ibl_mode, IblProbeMode::FarboxCubemap);
        assert!(w.get::<GeneratedEnvironmentMapLight>(cam).is_some());
        assert_eq!(
            w.get::<ShadowFilteringMethod>(cam),
            Some(&ShadowFilteringMethod::Gaussian)
        );
        // Deprecated & opt-in camera effects stay strictly OFF by default under ET Gold.
        assert!(w.get::<Smaa>(cam).is_none());
        assert!(w.get::<ContrastAdaptiveSharpening>(cam).is_none());
        assert!(w.get::<VolumetricFog>(cam).is_none());
        assert!(w.get::<ScreenSpaceReflections>(cam).is_none());
        assert!(w.get::<TemporalAntiAliasing>(cam).is_none());
        assert!(diag.feature_note("r_expVolumetricFog").is_none());
        assert!(diag.feature_note("r_expCrt").is_none());
        assert!(diag.feature_note("r_expTonemap").is_none());
        assert!(diag.feature_note("r_expPom").is_none());
        assert!(diag.feature_note("r_expContactShadows").is_none());
        assert!(diag.feature_note("r_expMaterialRealism").is_none());
    }
    assert_eq!(feature_status(&app, "r_expIbl"), FeatureStatus::Active);
    assert_eq!(
        feature_status(&app, "r_expDirLightgrid"),
        FeatureStatus::Active
    );
    assert_eq!(
        feature_status(&app, "r_expMicroDetail"),
        FeatureStatus::Active
    );
    assert_eq!(
        feature_status(&app, "r_expShadowFilter"),
        FeatureStatus::Active
    );
    assert_eq!(
        feature_status(&app, "r_expLightmapAo"),
        FeatureStatus::Active
    );
    assert_eq!(
        feature_status(&app, "r_expHybridSun"),
        FeatureStatus::Active
    );
    assert!(atmosphere_flagged_skies(&app) > 0);

    let flags = exp_flags_of_all_materials(&app);
    assert!(flags.iter().any(|&f| f & Q3_EXP_IBL != 0));
    assert!(flags.iter().any(|&f| f & Q3_EXP_MICRO_DETAIL != 0));
    assert!(
        flags.iter().all(|&f| f
            & (Q3_EXP_POM
                | Q3_EXP_FOLIAGE_BACKLIGHT
                | Q3_EXP_WATER_DEPTH
                | Q3_EXP_UNDERWATER_CAUSTICS)
            == 0),
        "deprecated & experimental material flags must stay off under default ET Gold"
    );

    // Switching to Classic disables every graduated feature 100% cleanly.
    app.insert_resource(RenderSettings::with_preset(VisualPreset::Classic));
    for _ in 0..4 {
        step(&mut app);
    }
    assert_all_finite(&mut app, "vlab_sunny (Classic)");
    {
        let w = app.world();
        assert!(!w.resource::<VisualLabDiagnostics>().effective_active);
        assert!(w.get::<GeneratedEnvironmentMapLight>(cam).is_none());
        assert!(w.get::<ShadowFilteringMethod>(cam).is_none());
    }
    assert!(
        exp_flags_of_all_materials(&app).iter().all(|&f| f == 0),
        "Classic must clear every graduated material flag"
    );
}

/// Switching between two sun-lit maps with volumetric sun shafts active must not touch the
/// previous map's (despawned) `FogVolume` entity (found by the stock-map pass: oasis -> radar).
#[test]
fn switching_between_sunlit_maps_with_volumetric_fog_does_not_panic() {
    let base = TempDir::new("matrix-switch");
    write_fixture_basedir(&base.0);
    let vfs = Vfs::mount(VfsConfig::new(&base.0, "", DEFAULT_GAME)).expect("mount fixture VFS");
    let (mut app, cam) = map_matrix_app(vfs);
    {
        let mut store = app.world_mut().resource_mut::<CvarStore>();
        enable_all_visual_lab_cvars(&mut store.0);
    }
    step(&mut app);
    for map in ["vlab_sunny", "vlab_sunny_b", "vlab_sunny"] {
        load_map_and_settle(&mut app, map);
        assert_all_finite(&mut app, map);
        assert!(app.world().get::<VolumetricFog>(cam).is_some(), "{map}");
        let mut volumes = app.world_mut().query::<&FogVolume>();
        assert_eq!(
            volumes.iter(app.world()).count(),
            1,
            "{map}: one live FogVolume"
        );
    }
}

/// Optional: the same all-flags-on pass against stock maps when a local W:ET install exists
/// (`$ETGOLD_ET_DIR` or `~/etlegacy`); skips cleanly otherwise. Never ships or copies assets.
#[test]
fn stock_maps_load_with_every_flag_on_when_installed() {
    let et_dir = std::env::var_os("ETGOLD_ET_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("etlegacy")));
    let Some(et_dir) = et_dir.filter(|d| d.join(DEFAULT_GAME).join("pak0.pk3").is_file()) else {
        eprintln!("skipping: no W:ET install (pak0.pk3) found");
        return;
    };
    let maps = std::env::var("ETGOLD_VLAB_STOCK_MAPS").unwrap_or_else(|_| "oasis,radar".into());
    let vfs = Vfs::mount(VfsConfig::new(&et_dir, "", DEFAULT_GAME)).expect("mount W:ET");
    let (mut app, _cam) = map_matrix_app(vfs);
    {
        let mut store = app.world_mut().resource_mut::<CvarStore>();
        enable_all_visual_lab_cvars(&mut store.0);
    }
    step(&mut app);
    for map in maps.split(',').map(str::trim).filter(|m| !m.is_empty()) {
        load_map_and_settle(&mut app, map);
        assert_all_finite(&mut app, map);
        let diag = app.world().resource::<VisualLabDiagnostics>();
        assert!(diag.effective_active, "{map}");
        assert!(!diag.feature_notes.is_empty(), "{map}");
    }
}
