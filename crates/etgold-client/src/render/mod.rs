//! ETGold Bevy 0.20 rendering subsystem:
//! - Coordinate bridge (`coords`, Issue #9)
//! - IBSP v47 scene loader, batching, texture decoding & PVS culling (`bsp_loader`, Issue #9)
//! - Hybrid lighting pipeline (`lighting`, Issue #10)
//! - `Q3EnhancedMaterial`, PBR enrichment & reflective water (`material`, Issue #11)
//! - Visual presets, HDR post-processing & free-cam Map Viewer (`presets`, `freecam`, Issue #12)
//! - Mip chains, `r_picmip`, filtering/anisotropy & brightness cvars (`image_quality`, #64)
//! - Skyboxes, cloud domes, `skyfogvars`, `r_fastsky` and sky portals (`sky`, #38 / #66)
//! - `fogvars` / `waterfogvars` / server fog (`fog`, #66), flares & coronas (`flares`, #66)
//! - Runtime shader remaps (`shader_remap`, #63)

pub mod bsp_loader;
pub mod characters;
pub mod coords;
pub mod deluxemap;
pub mod flares;
pub mod fog;
pub mod freecam;
pub mod gamemodels;
pub mod image_quality;
pub mod light_beams;
pub mod lighting;
pub mod map_script;
pub mod material;
pub mod missing_model;
pub mod model_fade;
pub mod models;
pub mod multiview;
pub mod night;
pub mod occlusion;
pub mod overhead;
pub mod pipeline_warmup;
pub mod presets;
pub mod ragdoll;
pub mod seasonal_hat;
pub mod seasonal_props;
pub mod shader_remap;
pub mod sky;
pub mod splash;
pub mod sun_effects;
pub mod viewmodel;
pub mod visual_lab;
pub mod weapons;

use bevy::camera::visibility::VisibilitySystems;
use bevy::pbr::wireframe::{WireframeConfig, WireframePlugin};
use bevy::prelude::*;

pub use bsp_loader::{
    AreaMask, CrosshairShaderInfo, EtViewAxes, ImageSink, InlineBrushModel, InlineLiquidVolume,
    LoadMapRequest, LoadedMapAssets, MapLoadState, MapVfsResource, OfflineSpin, PvsCluster,
    Q3DeformedSurface, StagedImages, SubmodelMeshPart, TextureCache, apply_latched_render_cvars,
    build_shader_material, create_missing_texture_image, evict_stale_map_textures_system,
    find_map_spawn_transform, foliage_radix, handle_load_map_requests_system,
    handle_vid_restart_system, pvs_visibility_system, raycast_bsp_shader, resolve_pvs_cluster,
    update_crosshair_shader_system, update_q3_deforms_system,
};
pub use characters::{
    CharacterAnimState, CharacterCache, CharacterRig, animate_characters_system, rank_badge_shader,
    spawn_player_character,
};
pub use coords::{
    bevy_to_et_normal, bevy_to_et_pos, et_angles_to_bevy_quat, et_basis_matrix, et_to_bevy_normal,
    et_to_bevy_pos, et_to_bevy_tangent,
};
pub use deluxemap::{DeluxemapSource, MapDeluxemaps, build_map_deluxemaps};
pub use flares::{FlareBillboard, FlareFade, FlareSource};
pub use fog::{FogMode, FogSpec, GlobalFogState, MapCollision, SubmersionMedium};
pub use freecam::{
    DEFAULT_CAMERA_FAR, DEFAULT_CAMERA_NEAR, DEFAULT_VIEWER_FOV_DEG, FreeCamController,
    freecam_movement_system, launch_view_transform, spawn_freecam_camera,
};
pub use gamemodels::{
    MiscGameModel, ModelLodSettings, ModelLods, extract_misc_gamemodels, spawn_md3_lod_model,
};
pub use image_quality::{
    BrightnessSettings, MipFilterMode, NormalMipLengths, RenderCvarState, TextureFilterMode,
    TextureLoadFlags, TextureQuality, TextureStreamingState, TextureStreamingStats,
    update_texture_streaming_system,
};
pub use lighting::{
    DEFAULT_LIGHTMAP_OVERBRIGHT, LightgridLit, LightgridTemplate, MAX_STATIC_POINT_LIGHTS,
    MapEntity, MapPointLight, MapSunLight, decode_all_bsp_lightmaps, decode_all_map_lightmaps,
    decode_bsp_lightmap, decode_rgba_lightmap, find_map_sun_light, lightgrid_entity_tint,
    lightgrid_et_tint, lightmap_texel_to_linear_hdr, sample_lightgrid_bevy, sample_lightgrid_color,
    spawn_map_lighting, sun_transform_from_zup_dir, update_dynamic_lightgrid_system,
};
pub use material::{
    LightgridVariantKey, LightmapDebugState, ModelMaterialCache, Q3_DELUXE_ACTIVE,
    Q3_ENHANCED_SHADER_HANDLE, Q3_ENHANCED_SHADER_SOURCE, Q3_FLAG_HAS_LIGHTMAP,
    Q3_FLAG_HAS_TC_TURB, Q3_FLAG_HAS_WAVE_RGB, Q3_FLAG_IS_EMISSIVE, Q3_FLAG_IS_GLASS,
    Q3_FLAG_IS_WATER, Q3_FLAG_NEEDS_ENV_UV, Q3_MAX_STAGE_LAYERS, Q3EnhancedExtension,
    Q3EnhancedMaterial, Q3EnhancedUniform, Q3LightingModel, Q3MaterialAnimations,
    Q3MaterialBuildInputs, Q3StageLayerUniform, VertexColorEncoding, apply_lightmap_debug_mode,
    attach_deluxemap, build_q3_enhanced_material, extract_q3_uniform,
    generate_procedural_normal_map, generate_procedural_roughness_map, lighting_model,
    map_alpha_mode, map_cull_mode, plan_stage_layers, sync_lightmap_debug_system,
    update_q3_materials_system,
};
pub use models::{
    ModelAssetCtx, ModelMaterial, Q3ModelAssetCtx, evaluated_mesh_to_bevy_mesh, md3_parts,
    md3_parts_q3, mds_parts_q3, model_material_q3, plain_model_material, tag_pose_to_bevy,
    tag_transform_to_bevy, update_bevy_mesh_in_place, update_bevy_mesh_positions_normals_in_place,
};
pub use presets::{
    GraphicsOverrides, PresetProfile, RenderAntiAliasing, RenderSettings, VisualPreset,
    apply_brightness_to_camera, apply_preset_to_camera, apply_render_settings_system, make_bloom,
    preset_hotkey_system, sync_graphics_cvars_system, sync_render_scale_system,
    write_preset_graphics_cvars,
};
pub use shader_remap::{RemappedSurface, ShaderRemapEvent, ShaderRemapState, ShaderRemapTable};
pub use sky::{
    SkyMaterial, SkyPortal, SkyPortalCamera, SkyPortalFog, SkyPortalState, SkyRenderState,
};
pub use visual_lab::{
    CachedEffectiveVisualLab, EffectiveVisualLab, IblProbeMode, MAX_ADAPTIVE_PATCH_VERTICES,
    MAX_DYNAMIC_SHADOW_LIGHTS, VISUAL_LAB_CVARS, VisualLabAaMode, VisualLabConfig,
    VisualLabDiagnostics, VisualLabFoliageSway, VisualLabMoodPreset, VisualLabRuntimeAssets,
    VisualLabShadowFilter, adaptive_patch_subdivisions, apply_visual_lab_camera_system,
    refresh_effective_visual_lab_system, refresh_visual_lab_map_assets_system,
    register_visual_lab_cvars_system, reset_all_visual_lab_cvars, resolve_cosmetic_sidecar_image,
    sync_visual_lab_cvars_system, sync_visual_lab_materials_system, toggle_map_disabled_in_cvars,
    update_visual_lab_diagnostics_system, update_visual_lab_lights_system,
};

/// Main Bevy 0.20 plugin wiring ETGold's BSP renderer, hybrid lighting, `Q3EnhancedMaterial`,
/// visual presets, PVS culling, live map loading, and free-cam Map Viewer.
#[derive(Debug, Default)]
pub struct EtRenderPlugin {
    /// Initial visual quality preset (`VisualPreset::EtGold` by default).
    pub initial_preset: VisualPreset,
}

impl EtRenderPlugin {
    /// Construct an [`EtRenderPlugin`] starting in the specified [`VisualPreset`].
    #[must_use]
    pub const fn with_preset(preset: VisualPreset) -> Self {
        Self {
            initial_preset: preset,
        }
    }
}

impl Plugin for EtRenderPlugin {
    fn build(&self, app: &mut App) {
        // Register the embedded WESL/WGSL shaders into Assets<Shader>.
        if let Some(mut shaders) = app.world_mut().get_resource_mut::<Assets<Shader>>() {
            let shader = Shader::from_wesl(
                Q3_ENHANCED_SHADER_SOURCE,
                "embedded://etgold_client/q3_enhanced.wesl",
            );
            let _ = shaders.insert(&Q3_ENHANCED_SHADER_HANDLE, shader);
            // Foliage sway vertex stage (#195), sharing `q3_enhanced.wgsl`'s uniform structs.
            if let Some(source) = visual_lab::foliage_sway_shader_source(Q3_ENHANCED_SHADER_SOURCE)
            {
                let sway =
                    Shader::from_wesl(source, "embedded://etgold_client/q3_foliage_sway.wesl");
                let _ = shaders.insert(&visual_lab::Q3_FOLIAGE_SWAY_SHADER_HANDLE, sway);
            } else {
                error!("q3_enhanced.wgsl no longer defines the foliage sway material structs");
            }
            let sky = Shader::from_wesl(
                sky::Q3_SKY_SHADER_SOURCE,
                "embedded://etgold_client/q3_sky.wesl",
            );
            let _ = shaders.insert(&sky::Q3_SKY_SHADER_HANDLE, sky);
            let beam = Shader::from_wesl(
                light_beams::LIGHT_BEAM_SHADER_SOURCE,
                "embedded://etgold_client/light_beam.wesl",
            );
            let _ = shaders.insert(&light_beams::LIGHT_BEAM_SHADER_HANDLE, beam);
        }

        app.add_plugins((
            MaterialPlugin::<Q3EnhancedMaterial>::default(),
            MaterialPlugin::<SkyMaterial>::default(),
            MaterialPlugin::<light_beams::LightBeamMaterial>::default(),
            overhead::OverheadSpritesPlugin,
            occlusion::WorldOcclusionPlugin,
            pipeline_warmup::PipelineWarmupPlugin,
            visual_lab::underwater::UnderwaterLensRipplePlugin,
            visual_lab::contact_shadows::ContactShadowsPlugin,
            visual_lab::crt::CrtMonitorPlugin,
            visual_lab::ray_tracing::RayTracingProbePlugin,
            night::NightLightingPlugin,
            sun_effects::SunEffectsPlugin,
        ));
        if !app.is_plugin_added::<WireframePlugin>() {
            app.add_plugins(WireframePlugin::default());
        }
        app.insert_resource(RenderSettings::with_preset(self.initial_preset))
            .init_resource::<LoadedMapAssets>()
            .init_resource::<AreaMask>()
            .init_resource::<TextureCache>()
            .init_resource::<TextureStreamingState>()
            .init_resource::<Q3MaterialAnimations>()
            .init_resource::<LightmapDebugState>()
            .init_resource::<CrosshairShaderInfo>()
            .init_resource::<RenderCvarState>()
            .init_resource::<ShaderRemapState>()
            .init_resource::<GlobalFogState>()
            .init_resource::<MapCollision>()
            .init_resource::<SkyPortalState>()
            .init_resource::<SkyRenderState>()
            .init_resource::<CharacterCache>()
            .init_resource::<MapLoadState>()
            .init_resource::<ModelMaterialCache>()
            .init_resource::<ModelLodSettings>()
            .init_resource::<VisualLabConfig>()
            .init_resource::<CachedEffectiveVisualLab>()
            .init_resource::<VisualLabDiagnostics>()
            .init_resource::<VisualLabRuntimeAssets>()
            .init_resource::<visual_lab::TintedGlassProjections>()
            .add_message::<LoadMapRequest>()
            .add_message::<ShaderRemapEvent>()
            .add_message::<crate::ui::video::VidRestartEvent>()
            .add_systems(
                Startup,
                (
                    image_quality::register_render_cvars_system,
                    visual_lab::register_visual_lab_cvars_system,
                    ragdoll::register_ragdoll_cvars_system,
                ),
            )
            .add_systems(
                Update,
                (
                    image_quality::apply_startup_render_latches_system
                        .before(image_quality::sync_render_cvars_system),
                    image_quality::sync_render_cvars_system,
                    visual_lab::sync_visual_lab_cvars_system,
                    image_quality::apply_brightness_system
                        .after(image_quality::sync_render_cvars_system),
                    image_quality::apply_texture_filter_system
                        .after(image_quality::sync_render_cvars_system),
                    bsp_loader::apply_draw_foliage_system
                        .after(image_quality::sync_render_cvars_system),
                    sync_dev_debug_cvars_system,
                ),
            )
            .add_systems(
                Update,
                (
                    handle_vid_restart_system
                        .after(image_quality::apply_brightness_system)
                        .before(handle_load_map_requests_system),
                    handle_load_map_requests_system.after(image_quality::sync_render_cvars_system),
                    preset_hotkey_system,
                    sync_graphics_cvars_system.after(preset_hotkey_system),
                    sync_render_scale_system,
                    night::update_night_lighting_system
                        .after(visual_lab::refresh_effective_visual_lab_system)
                        .after(handle_load_map_requests_system)
                        .before(apply_render_settings_system),
                    apply_render_settings_system
                        .after(sync_graphics_cvars_system)
                        .after(image_quality::apply_brightness_system),
                    update_q3_materials_system
                        .after(apply_render_settings_system)
                        .after(handle_load_map_requests_system)
                        .after(fog::refresh_map_fog_system)
                        .after(gamemodels::spawn_misc_gamemodels_system)
                        .after(shader_remap::apply_shader_remaps_system),
                    sync_lightmap_debug_system
                        .after(update_q3_materials_system)
                        .after(handle_load_map_requests_system),
                    update_q3_deforms_system.after(handle_load_map_requests_system),
                    freecam_movement_system,
                    update_crosshair_shader_system
                        .after(freecam_movement_system)
                        .after(handle_load_map_requests_system),
                    shader_remap::apply_shader_remaps_system.after(handle_load_map_requests_system),
                    evict_stale_map_textures_system.after(handle_load_map_requests_system),
                    characters::sync_character_cache_vfs_system
                        .before(handle_load_map_requests_system),
                ),
            )
            .add_systems(
                Update,
                (
                    fog::refresh_map_fog_system.after(handle_load_map_requests_system),
                    sky::spawn_map_sky_system.after(handle_load_map_requests_system),
                    sky::ensure_camera_sky_layers_system,
                    flares::spawn_map_flares_system.after(handle_load_map_requests_system),
                    lighting::clear_model_material_cache_on_map_change_system
                        .after(handle_load_map_requests_system)
                        .before(gamemodels::spawn_misc_gamemodels_system),
                    gamemodels::sync_model_lod_settings_system
                        .after(image_quality::sync_render_cvars_system),
                ),
            )
            .add_systems(
                Update,
                (
                    gamemodels::spawn_misc_gamemodels_system.after(handle_load_map_requests_system),
                    visual_lab::refresh_effective_visual_lab_system
                        .after(visual_lab::sync_visual_lab_cvars_system)
                        .after(sync_graphics_cvars_system)
                        .after(handle_load_map_requests_system)
                        .before(visual_lab::refresh_visual_lab_map_assets_system)
                        .before(visual_lab::update_visual_lab_lights_system)
                        .before(visual_lab::apply_visual_lab_camera_system)
                        .before(visual_lab::update_tinted_glass_shadows_system)
                        .before(visual_lab::update_visual_lab_diagnostics_system),
                    visual_lab::refresh_visual_lab_map_assets_system
                        .after(handle_load_map_requests_system)
                        .after(fog::refresh_map_fog_system)
                        .after(sky::spawn_map_sky_system),
                    visual_lab::update_visual_lab_lights_system
                        .after(apply_render_settings_system)
                        .after(night::night_lamp_budget_system)
                        .after(freecam_movement_system)
                        .before(visual_lab::apply_visual_lab_camera_system),
                    visual_lab::apply_visual_lab_camera_system
                        .after(apply_render_settings_system)
                        .after(visual_lab::refresh_visual_lab_map_assets_system)
                        .before(bevy::pbr::generate::generate_environment_map_light),
                    pipeline_warmup::prepare_canonical_pipeline_warmup_system
                        .after(handle_load_map_requests_system)
                        .after(apply_render_settings_system)
                        .after(visual_lab::apply_visual_lab_camera_system),
                    visual_lab::update_tinted_glass_shadows_system
                        .after(visual_lab::refresh_visual_lab_map_assets_system)
                        .before(visual_lab::update_visual_lab_diagnostics_system),
                    visual_lab::sync_ray_tracing_capability_system
                        .before(visual_lab::update_visual_lab_diagnostics_system),
                    visual_lab::update_visual_lab_diagnostics_system
                        .after(visual_lab::apply_visual_lab_camera_system),
                ),
            )
            .add_systems(
                Update,
                (
                    night::sync_night_corona_gain_system.after(night::update_night_lighting_system),
                    night::night_lamp_budget_system
                        .after(night::update_night_lighting_system)
                        .after(apply_render_settings_system)
                        .after(freecam_movement_system),
                    night::sync_night_auto_exposure_system
                        .after(night::update_night_lighting_system)
                        .after(apply_render_settings_system)
                        .after(visual_lab::apply_visual_lab_camera_system),
                ),
            )
            // Camera-relative world systems (#214): after every camera writer of the frame
            // (free-cam in `Update`, live / offline / multiview cameras in `PostUpdate`).
            // Sky, sky-portal and underwater systems write transforms / cameras, so they run
            // before transform propagation and read the (root) cameras' `Transform`s; the
            // portal camera is toggled before the menu / cinematic occlusion pass so its
            // decision wins.
            .add_systems(
                PostUpdate,
                (
                    fog::update_underwater_system,
                    fog::sync_global_fog_system.after(fog::update_underwater_system),
                    sky::update_sky_portal_camera_system
                        .after(fog::sync_global_fog_system)
                        .before(occlusion::update_world_view_occlusion_system),
                    sky::update_sky_system.after(sky::update_sky_portal_camera_system),
                )
                    .after(crate::bridge::world::sync_live_camera_system)
                    .after(crate::bridge::offline::offline_pmove_system)
                    .after(multiview::sync_multiview_cameras_system)
                    .before(TransformSystems::Propagate),
            )
            // PVS, sky visibility / portal activation, flares and model LODs read propagated
            // camera / entity transforms and feed `Visibility` before it is propagated (#214, #365).
            .add_systems(
                PostUpdate,
                (
                    pvs_visibility_system,
                    sky::sync_sky_visibility_and_portal_system
                        .after(pvs_visibility_system)
                        .after(occlusion::update_world_view_occlusion_system),
                    flares::update_flares_system,
                    // Skips models the PVS pass just hid.
                    gamemodels::update_model_lods_system.after(pvs_visibility_system),
                    // Distance/PVS-aware HD texture mip streaming & smooth LOD transitions (#18).
                    image_quality::update_texture_streaming_system.after(pvs_visibility_system),
                )
                    .after(TransformSystems::Propagate)
                    .before(VisibilitySystems::VisibilityPropagate),
            )
            .add_systems(
                PostUpdate,
                (
                    visual_lab::refresh_effective_visual_lab_system
                        .before(fog::sync_global_fog_system)
                        .before(sky::update_sky_system)
                        .before(visual_lab::sync_visual_lab_materials_system)
                        .before(visual_lab::underwater::sync_underwater_lens_ripple_system)
                        .before(visual_lab::crt::sync_crt_monitor_system)
                        .before(TransformSystems::Propagate),
                    visual_lab::sync_visual_lab_materials_system
                        .after(fog::update_underwater_system),
                    pipeline_warmup::spawn_map_pipeline_warmup_system
                        .after(visual_lab::sync_visual_lab_materials_system)
                        .after(visual_lab::underwater::sync_underwater_lens_ripple_system)
                        .after(occlusion::update_world_view_occlusion_system)
                        .before(VisibilitySystems::VisibilityPropagate),
                    visual_lab::update_water_waves_system.after(pvs_visibility_system),
                    visual_lab::update_alpha_shadows_system.after(pvs_visibility_system),
                ),
            )
            .add_systems(
                PostUpdate,
                (
                    animate_characters_system.before(TransformSystems::Propagate),
                    // #27: turn "ERROR" markers to the camera before transforms propagate.
                    missing_model::face_missing_model_markers_system
                        .after(crate::bridge::world::sync_live_entities_system)
                        .before(TransformSystems::Propagate),
                    update_dynamic_lightgrid_system.after(TransformSystems::Propagate),
                    model_fade::apply_model_fade_system
                        .after(update_dynamic_lightgrid_system)
                        .after(crate::bridge::world::sync_live_entities_system),
                    visual_lab::camera::sync_camera_motion_history_system
                        .after(TransformSystems::Propagate)
                        .after(bevy::camera::CameraUpdateSystems),
                    crate::bridge::world::sync_dynamic_motion_vectors_system
                        .after(TransformSystems::Propagate)
                        .after(visual_lab::camera::sync_camera_motion_history_system),
                    crate::bridge::world::draw_entity_bboxes_system
                        .after(TransformSystems::Propagate),
                    crate::bridge::world::populate_devtools_inspector_system
                        .after(crate::bridge::world::sync_live_entities_system),
                ),
            );
        app.add_plugins(LiveWeaponsPlugin);
    }

    fn finish(&self, app: &mut App) {
        // Disable Bevy 0.20's GPU light clustering: ETGold caps active dynamic point lights to a
        // small pool (<= 32 static + <= 16 combat), whereas Bevy's GPU clustering allocates,
        // zeroes, and uploads fresh Vulkan storage/readback buffers every frame per active camera.
        // CPU clustering paired with `ClusterConfig::Single` on world cameras eliminates that
        // per-frame buffer and bind-group churn while keeping identical lighting output.
        if let Some(mut cluster_settings) =
            app.world_mut()
                .get_resource_mut::<bevy::light::cluster::GlobalClusterSettings>()
        {
            cluster_settings.gpu_clustering = None;
        }
    }
}

/// Applies `r_wireframe` and `r_showtris` flags to Bevy's [`WireframeConfig`].
///
/// - `r_wireframe` enables depth-tested wireframe lines (`xray_mode = false`).
/// - `r_showtris` enables x-ray triangle outline overlay (`xray_mode = true`).
pub fn apply_wireframe_debug_config(
    wireframe: bool,
    show_tris: bool,
    config: &mut WireframeConfig,
) {
    let want_global = wireframe || show_tris;
    let want_xray = show_tris;
    let want_color = if show_tris {
        Color::srgb(1.0, 0.92, 0.25)
    } else {
        Color::srgb(0.25, 0.95, 0.35)
    };
    if config.global != want_global
        || config.xray_mode != want_xray
        || config.default_color != want_color
    {
        config.global = want_global;
        config.xray_mode = want_xray;
        config.default_color = want_color;
    }
}

/// Synchronises renderer debug cvars (`r_wireframe`, `r_showtris`, `r_showbboxes`, `r_lockpvs`,
/// `r_lightmap`) with [`WireframeConfig`] and [`crate::ui::DevToolsState`] (#124).
pub fn sync_dev_debug_cvars_system(
    cvars: Option<Res<crate::ui::CvarStore>>,
    mut devtools: Option<ResMut<crate::ui::DevToolsState>>,
    mut wireframe: Option<ResMut<WireframeConfig>>,
    mut initialized: Local<bool>,
) {
    let cvars_changed = cvars.as_ref().is_some_and(|c| c.is_changed());
    let devtools_changed = devtools.as_ref().is_some_and(|d| d.is_changed());
    if *initialized && !cvars_changed && !devtools_changed {
        return;
    }
    *initialized = true;

    let (r_wireframe, r_showtris, r_showbboxes, r_lockpvs, r_lightmap) = match cvars.as_deref() {
        Some(store) => (
            store.0.get_bool("r_wireframe").unwrap_or(false),
            store.0.get_bool("r_showtris").unwrap_or(false),
            store.0.get_bool("r_showbboxes").unwrap_or(false),
            store.0.get_bool("r_lockpvs").unwrap_or(false),
            store.0.get_bool("r_lightmap").unwrap_or(false),
        ),
        None => match devtools.as_deref() {
            Some(dt) => (
                dt.wireframe,
                dt.show_tris,
                dt.show_bboxes,
                dt.lock_pvs,
                dt.lightmaps_only,
            ),
            None => return,
        },
    };

    if let Some(dt) = devtools.as_deref_mut()
        && (dt.wireframe != r_wireframe
            || dt.show_tris != r_showtris
            || dt.show_bboxes != r_showbboxes
            || dt.lock_pvs != r_lockpvs
            || dt.lightmaps_only != r_lightmap)
    {
        dt.wireframe = r_wireframe;
        dt.show_tris = r_showtris;
        dt.show_bboxes = r_showbboxes;
        dt.lock_pvs = r_lockpvs;
        dt.lightmaps_only = r_lightmap;
    }

    if let Some(cfg) = wireframe.as_deref_mut() {
        apply_wireframe_debug_config(r_wireframe, r_showtris, cfg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_dev_debug_cvars_updates_wireframe_config_and_devtools_state() {
        let mut app = App::new();
        let mut store = crate::ui::CvarStore::default();
        store.0.force_set("r_wireframe", "1").unwrap();
        store.0.force_set("r_showbboxes", "1").unwrap();
        store.0.force_set("r_lockpvs", "1").unwrap();
        store.0.force_set("r_lightmap", "1").unwrap();

        app.insert_resource(store)
            .init_resource::<crate::ui::DevToolsState>()
            .init_resource::<WireframeConfig>()
            .add_systems(Update, sync_dev_debug_cvars_system);
        app.update();

        let cfg = app.world().resource::<WireframeConfig>();
        assert!(cfg.global);
        assert!(!cfg.xray_mode);

        let dt = app.world().resource::<crate::ui::DevToolsState>();
        assert!(dt.wireframe);
        assert!(!dt.show_tris);
        assert!(dt.show_bboxes);
        assert!(dt.lock_pvs);
        assert!(dt.lightmaps_only);

        // Enabling r_showtris switches wireframe into x-ray triangle outline mode.
        app.world_mut()
            .resource_mut::<crate::ui::CvarStore>()
            .0
            .force_set("r_showtris", "1")
            .unwrap();
        app.update();
        let cfg = app.world().resource::<WireframeConfig>();
        assert!(cfg.global);
        assert!(cfg.xray_mode);

        // Disabling both turns global wireframe off.
        {
            let mut store = app.world_mut().resource_mut::<crate::ui::CvarStore>();
            store.0.force_set("r_wireframe", "0").unwrap();
            store.0.force_set("r_showtris", "0").unwrap();
        }
        app.update();
        let cfg = app.world().resource::<WireframeConfig>();
        assert!(!cfg.global);
        assert!(!cfg.xray_mode);
    }
}

/// First-person viewmodel, third-person held weapons, muzzle anchors and water splashes
/// (#109, #110).
#[derive(Debug, Default)]
struct LiveWeaponsPlugin;

impl Plugin for LiveWeaponsPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<weapons::WeaponAssetCache>()
            .init_resource::<weapons::MuzzleAnchors>()
            .init_resource::<viewmodel::ViewModelRig>()
            .init_resource::<splash::WaterSplashAssets>()
            .add_message::<splash::WaterSplashEvent>()
            .add_systems(
                Update,
                (
                    splash::spawn_water_splashes_system,
                    splash::animate_water_splashes_system,
                ),
            )
            .add_systems(
                PostUpdate,
                (
                    weapons::update_held_weapons_system
                        .after(crate::bridge::world::sync_live_entities_system)
                        .before(animate_characters_system),
                    viewmodel::sync_viewmodel_system
                        .after(crate::bridge::world::sync_live_camera_system)
                        .before(TransformSystems::Propagate),
                    light_beams::update_light_beams_system
                        .after(crate::bridge::world::spin_offline_brushes_system)
                        .before(TransformSystems::Propagate),
                    weapons::record_muzzle_anchors_system.after(TransformSystems::Propagate),
                ),
            );
    }
}
