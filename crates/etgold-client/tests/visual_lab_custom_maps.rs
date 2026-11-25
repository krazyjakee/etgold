//! End-to-end integration tests for M7 Visual Lab (`#187`–`#202`) and custom-map compatibility
//! regression matrix.
//!
//! Exercises all 25 `r_exp*` opt-in cvars, Classic preset bypass, per-map opt-out, camera
//! component lifecycles (IBL, VolumetricFog, SSR, SMAA/TAA, CAS, DepthPrepass), dynamic shadow
//! budget caps, material eligibility guardrails (never swaying solid walls named "grass", never
//! applying POM/micro-detail to decals or HD custom textures), adaptive Bezier patch capping
//! without altering `ClipMap` collision, and `sv_pure 1` invariance with local cosmetic PBR
//! sidecars.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bevy::anti_alias::contrast_adaptive_sharpening::ContrastAdaptiveSharpening;
use bevy::anti_alias::smaa::Smaa;
use bevy::anti_alias::taa::TemporalAntiAliasing;
use bevy::core_pipeline::prepass::DepthPrepass;
use bevy::light::{GeneratedEnvironmentMapLight, VolumetricFog, VolumetricLight};
use bevy::pbr::ScreenSpaceReflections;
use bevy::prelude::*;
use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, BspFace, BspHeader, BspMap, BspModel, BspShader, BspVisData,
    DEFAULT_PATCH_SUBDIVISIONS, FaceType, LUMP_COUNT, LightGrid, LightGridCell, LumpDirEntry,
    parse_entities,
};
use etgold_shader::ShaderLibrary;
use etgold_vfs::{Vfs, VfsConfig};
use image::RgbaImage;

use etgold_client::input::KeyBindTable;
use etgold_client::render::LoadedMapAssets;
use etgold_client::render::fog::{FogMode, FogSpec, GlobalFogState};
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
    SKY_FLAG_EXP_ATMOSPHERE, SkyMaterial, SkyPortalState, SkyRenderState,
};
use etgold_client::render::visual_lab::{
    IblProbeMode, MAX_ADAPTIVE_PATCH_VERTICES, MAX_DYNAMIC_SHADOW_LIGHTS, PBR_SIDECAR_SUBDIR,
    VISUAL_LAB_CVARS, VisualLabAaMode, VisualLabConfig, VisualLabDiagnostics, VisualLabFoliageSway,
    VisualLabRuntimeAssets, adaptive_patch_subdivisions, apply_visual_lab_camera_system,
    refresh_visual_lab_map_assets_system, register_visual_lab_cvars_system,
    reset_all_visual_lab_cvars, resolve_cosmetic_sidecar_image, sync_visual_lab_cvars_system,
    sync_visual_lab_materials_system, toggle_map_disabled_in_cvars, update_foliage_sway_system,
    update_visual_lab_diagnostics_system, update_visual_lab_lights_system,
};
use etgold_client::ui::CvarStore;
use etgold_client::ui::settings::{SettingsTab, import_etconfig_cfg};
use etgold_client::vfx::{CombatLightPool, SkyCeilingMap, WeatherConfig, WeatherKind};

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
            "r_expPatchSubdivisions" => {
                reg.set(name, "2").unwrap();
            }
            "r_expIblIntensity" | "r_expVolumetricIntensity" => {
                reg.set(name, "1.00").unwrap();
            }
            "r_expMicroDetailStrength" => {
                reg.set(name, "0.60").unwrap();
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

    // Every Visual Lab cvar defaults Off.
    let cfg = app.world().resource::<VisualLabConfig>();
    assert!(!cfg.enabled);
    assert_eq!(cfg.enabled_feature_count(), 0);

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
        .insert_resource(RenderSettings::with_preset(VisualPreset::Enhanced))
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

    // Verify camera components: IBL uses FallbackHemisphere (no farbox), Volumetric auto-bypasses (no q3map_sun),
    // SSR, SMAA, CAS, and DepthPrepass are all cleanly attached.
    let w = app.world();
    assert!(w.get::<GeneratedEnvironmentMapLight>(cam).is_some());
    assert!(w.get::<ScreenSpaceReflections>(cam).is_some());
    assert!(w.get::<Smaa>(cam).is_some());
    assert!(w.get::<ContrastAdaptiveSharpening>(cam).is_some());
    assert!(w.get::<DepthPrepass>(cam).is_some());
    assert!(
        w.get::<VolumetricFog>(cam).is_none(),
        "volumetric fog must auto-bypass on no-sun custom map"
    );
    assert!(w.get::<VolumetricLight>(sun).is_none());
    let diag = w.resource::<VisualLabDiagnostics>();
    assert_eq!(diag.ibl_mode, IblProbeMode::FallbackHemisphere);
    assert!(!diag.volumetric_active);
    assert!(diag.volumetric_note.contains("no q3map_sun"));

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
        // Genuine alpha-masked cutout bush:
        textures/mymap/fern_cutout { cull disable { map textures/mymap/fern.tga alphaFunc GE128 } }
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

    // High-res >= 1024px custom texture automatically skips procedural micro-detail.
    let hd_meta = compute_exp_meta_flags(solid_grass, true, Some((2048, 2048)));
    assert_eq!(hd_meta & Q3_META_ALLOW_MICRO_DETAIL, 0);

    let fern = lib.get("textures/mymap/fern_cutout").unwrap();
    let fern_meta = compute_exp_meta_flags(fern, false, Some((256, 256)));
    assert_ne!(fern_meta & Q3_META_ALLOW_FOLIAGE_SWAY, 0);
    assert_eq!(fern_meta & Q3_META_ALLOW_POM, 0);

    let sign = lib.get("textures/mymap/warning_sign").unwrap();
    let sign_meta = compute_exp_meta_flags(sign, false, Some((256, 256)));
    assert_eq!(sign_meta & Q3_META_ALLOW_MICRO_DETAIL, 0);
    assert_eq!(sign_meta & Q3_META_ALLOW_POM, 0);

    let scroll = lib.get("textures/mymap/scrolling_stone").unwrap();
    let scroll_meta = compute_exp_meta_flags(scroll, false, Some((256, 256)));
    assert_eq!(scroll_meta & Q3_META_ALLOW_POM, 0);

    // #193 Multi-scale normal+height generation caps >512px inputs to protect map load times.
    let huge = RgbaImage::from_pixel(1024, 1024, image::Rgba([140, 120, 100, 255]));
    let (norm, height) = generate_multiscale_normal_and_height_map(&huge);
    assert!(norm.texture_descriptor.size.width <= 512);
    assert!(height.texture_descriptor.size.width <= 512);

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
        .insert_resource(RenderSettings::with_preset(VisualPreset::Enhanced))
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
