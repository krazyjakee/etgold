//! ETGold Bevy 0.20 rendering subsystem:
//! - Coordinate bridge (`coords`)
//! - IBSP v47 scene loader, batching, texture decoding & PVS culling (`bsp_loader`)
//! - Hybrid lighting pipeline (`lighting`)
//! - `Q3EnhancedMaterial`, PBR enrichment & reflective water (`material`)
//! - Visual presets, HDR post-processing & free-cam Map Viewer (`presets`, `freecam`)
//! - Mip chains, `r_picmip`, filtering/anisotropy & brightness cvars (`image_quality`)
//! - Skyboxes, cloud domes, `skyfogvars`, `r_fastsky` and sky portals (`sky`)
//! - `fogvars` / `waterfogvars` / server fog (`fog`), flares & coronas (`flares`)
//! - Runtime shader remaps (`shader_remap`)

pub mod bot_debug;
pub mod bsp_loader;
pub mod capture_points;
pub mod characters;
pub mod clock;
pub mod coords;
pub mod deluxemap;
pub mod egw_world;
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
pub(crate) mod post_process;
pub mod presets;
pub mod ragdoll;
pub mod render_scale;
pub mod shader_reload;
pub mod shader_remap;
pub mod sky;
pub mod splash;
pub mod sun_effects;
pub mod vehicles;
pub mod viewmodel;
pub mod visual_lab;
pub mod weapons;

use bevy::asset::AssetId;
use bevy::camera::visibility::VisibilitySystems;
use bevy::pbr::wireframe::{WireframeConfig, WireframePlugin};
use bevy::prelude::*;
use bevy::render::render_asset::{RenderAssets, prepare_assets};
use bevy::render::render_resource::{
    Extent3d, Origin3d, TexelCopyBufferLayout, TexelCopyTextureInfo, TextureAspect, TextureUsages,
};
use bevy::render::renderer::RenderQueue;
use bevy::render::texture::GpuImage;
use bevy::render::{Extract, ExtractSchedule, Render, RenderApp, RenderSystems};

use bsp_loader::{
    evict_stale_map_textures_system, handle_vid_restart_system, update_crosshair_shader_system,
};
use material::{
    LightmapDebugState, Q3_ENHANCED_SHADER_HANDLE, Q3_PREPASS_SHADER_BODY,
    Q3_PREPASS_SHADER_HANDLE, sync_lightmap_debug_system, update_q3_materials_system,
};
use presets::sync_render_scale_system;

pub use bsp_loader::{
    AreaMask, CrosshairShaderInfo, InlineBrushModel, LoadMapRequest, LoadedMapAssets, MapLoadState,
    MapVfsResource, OfflineSpin, PvsCluster, SubmodelMeshPart, TextureCache,
    handle_load_map_requests_system, pvs_visibility_system, update_q3_deforms_system,
};
pub use characters::{
    CharacterAnimState, CharacterCache, animate_characters_system, spawn_player_character,
};
pub use clock::{PresentationClock, PresentationClockMode, sync_presentation_clock_system};
pub use coords::{
    bevy_to_et_normal, bevy_to_et_pos, et_angles_to_bevy_quat, et_to_bevy_normal, et_to_bevy_pos,
};
pub use egw_world::{
    EgwBspPrefabEntity, EgwHlodClusterEntity, EgwImpostorQuad, EgwInstanceEntity,
    EgwProbeGridState, EgwProbeLit, EgwRenderBudget, EgwTerrainTileEntity, EgwVisibleBatches,
    EgwWaterState, EgwWaterSurface, EgwWorldRenderState,
};
pub use fog::{GlobalFogState, MapCollision};
pub use freecam::{
    DEFAULT_CAMERA_FAR, DEFAULT_CAMERA_NEAR, FreeCamController, freecam_movement_system,
    launch_view_transform, spawn_freecam_camera,
};
pub use gamemodels::ModelLodSettings;
pub use image_quality::{RenderCvarState, TextureStreamingState};
pub use lighting::update_dynamic_lightgrid_system;
pub use material::{
    ModelMaterialCache, Q3_ENHANCED_SHADER_SOURCE, Q3EnhancedExtension, Q3EnhancedMaterial,
    Q3MaterialAnimations,
};
pub use models::{ModelMaterial, Q3ModelAssetCtx, tag_pose_to_bevy, tag_transform_to_bevy};
pub use presets::{
    GraphicsOverrides, NativeTierSettings, RenderAntiAliasing, RenderSettings, VisualPreset,
    apply_render_settings_system, preset_hotkey_system, sync_graphics_cvars_system,
    write_preset_graphics_cvars,
};
pub use shader_remap::{ShaderRemapEvent, ShaderRemapState};
pub use sky::{
    EgwSkybox3dVista, SkyMaterial, SkyPortalCamera, SkyPortalState, SkyRenderState,
    Skybox3dVistaState,
};
pub use vehicles::{
    ClientVehicleDefs, VehicleArticulationTransforms, VehicleRenderPlugin, VehicleVisualAssets,
    VehicleVisualRoot, et_model_angles_to_bevy_quat, vehicle_part_transforms,
};
pub use visual_lab::{
    CachedEffectiveVisualLab, VisualLabConfig, VisualLabDiagnostics, VisualLabRuntimeAssets,
    apply_visual_lab_camera_system, refresh_effective_visual_lab_system,
    refresh_visual_lab_map_assets_system, register_visual_lab_cvars_system,
    sync_visual_lab_cvars_system, sync_visual_lab_materials_system,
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

/// Register the core embedded 3D shaders (`q3_enhanced.wgsl`, `q3_foliage_sway.wgsl`,
/// `q3_sky.wgsl`, and `light_beam.wgsl`) under their stable UUID handles.
pub(crate) fn register_core_render_shaders(app: &mut App) {
    shader_reload::register_embedded_shader(
        app,
        &Q3_ENHANCED_SHADER_HANDLE,
        "q3_enhanced.wgsl",
        "embedded://etgold_client/q3_enhanced.wesl",
        shader_reload::ShaderKind::Wesl,
        Q3_ENHANCED_SHADER_SOURCE,
    );
    // Dedicated minimal prepass fragment shader, sharing `q3_enhanced.wgsl`'s uniform structs.
    shader_reload::register_composed_shader(
        app,
        &Q3_PREPASS_SHADER_HANDLE,
        shader_reload::ComposedShaderSpec {
            primary_file_name: "q3_prepass.wgsl",
            dependency_file_name: "q3_enhanced.wgsl",
            embedded_path: "embedded://etgold_client/q3_prepass.wesl",
            kind: shader_reload::ShaderKind::Wesl,
            embedded_primary: Q3_PREPASS_SHADER_BODY,
            embedded_dependency: Q3_ENHANCED_SHADER_SOURCE,
            compose: visual_lab::foliage_sway_shader_source_with_body,
        },
    );
    // Foliage sway vertex stage, sharing `q3_enhanced.wgsl`'s uniform structs.
    shader_reload::register_composed_shader(
        app,
        &visual_lab::Q3_FOLIAGE_SWAY_SHADER_HANDLE,
        shader_reload::ComposedShaderSpec {
            primary_file_name: "q3_foliage_sway.wgsl",
            dependency_file_name: "q3_enhanced.wgsl",
            embedded_path: "embedded://etgold_client/q3_foliage_sway.wesl",
            kind: shader_reload::ShaderKind::Wesl,
            embedded_primary: visual_lab::Q3_FOLIAGE_SWAY_SHADER_BODY,
            embedded_dependency: Q3_ENHANCED_SHADER_SOURCE,
            compose: visual_lab::foliage_sway_shader_source_with_body,
        },
    );
    // GPU water surface waves vertex stage, sharing `q3_enhanced.wgsl`'s uniform structs.
    shader_reload::register_composed_shader(
        app,
        &visual_lab::Q3_WATER_WAVES_SHADER_HANDLE,
        shader_reload::ComposedShaderSpec {
            primary_file_name: "q3_water_waves.wgsl",
            dependency_file_name: "q3_enhanced.wgsl",
            embedded_path: "embedded://etgold_client/q3_water_waves.wesl",
            kind: shader_reload::ShaderKind::Wesl,
            embedded_primary: visual_lab::Q3_WATER_WAVES_SHADER_BODY,
            embedded_dependency: Q3_ENHANCED_SHADER_SOURCE,
            compose: visual_lab::water_waves_shader_source_with_body,
        },
    );
    shader_reload::register_embedded_shader(
        app,
        &sky::Q3_SKY_SHADER_HANDLE,
        "q3_sky.wgsl",
        "embedded://etgold_client/q3_sky.wesl",
        shader_reload::ShaderKind::Wesl,
        sky::Q3_SKY_SHADER_SOURCE,
    );
    shader_reload::register_embedded_shader(
        app,
        &light_beams::LIGHT_BEAM_SHADER_HANDLE,
        "light_beam.wgsl",
        "embedded://etgold_client/light_beam.wesl",
        shader_reload::ShaderKind::Wesl,
        light_beams::LIGHT_BEAM_SHADER_SOURCE,
    );
    shader_reload::register_embedded_shader(
        app,
        &splash::WATER_SPLASH_SHADER_HANDLE,
        "water_splash.wgsl",
        "embedded://etgold_client/water_splash.wesl",
        shader_reload::ShaderKind::Wesl,
        splash::WATER_SPLASH_SHADER_SOURCE,
    );
}

impl Plugin for EtRenderPlugin {
    fn build(&self, app: &mut App) {
        // Register the embedded WESL/WGSL shaders into Assets<Shader>.
        register_core_render_shaders(app);
        material::register_q3_global_scene_texture(app);
        material::register_lightgrid_table_texture(app);
        material::register_q3_detail_atlas_texture(app);

        #[cfg(feature = "dev-hot-reload")]
        app.add_plugins(shader_reload::ShaderHotReloadPlugin);

        app.add_plugins((
            MaterialPlugin::<Q3EnhancedMaterial>::default(),
            MaterialPlugin::<SkyMaterial>::default(),
            sky::SkyOceanMaterialPlugin,
            MaterialPlugin::<light_beams::LightBeamMaterial>::default(),
            MaterialPlugin::<splash::WaterSplashMaterial>::default(),
            overhead::OverheadSpritesPlugin,
            occlusion::WorldOcclusionPlugin,
            pipeline_warmup::PipelineWarmupPlugin,
            visual_lab::underwater::UnderwaterLensRipplePlugin,
            visual_lab::contact_shadows::ContactShadowsPlugin,
            visual_lab::thermal_shimmer::ThermalShimmerPlugin,
            visual_lab::crt::CrtMonitorPlugin,
            visual_lab::ray_tracing::RayTracingProbePlugin,
            night::NightLightingPlugin,
            sun_effects::SunEffectsPlugin,
        ));
        app.add_plugins((
            vehicles::VehicleRenderPlugin,
            characters::MdmGpuSkinningPlugin,
            egw_world::terrain_material::EgwTerrainMaterialPlugin,
            egw_world::impostor::EgwImpostorMaterialPlugin,
            egw_world::grass::EgwGrassMaterialPlugin,
            capture_points::CapturePointsRenderPlugin,
            bot_debug::BotDebugRenderPlugin,
        ));
        if !app.is_plugin_added::<WireframePlugin>() {
            app.add_plugins(WireframePlugin::default());
        }
        app.insert_resource(RenderSettings::with_preset(self.initial_preset))
            .init_resource::<PresentationClock>()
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
            .init_resource::<render_scale::WorldRenderScaleState>()
            .init_resource::<MapCollision>()
            .init_resource::<EgwWorldRenderState>()
            .init_resource::<EgwWaterState>()
            .init_resource::<EgwProbeGridState>()
            .init_resource::<egw_world::stock::EgwStockAssets>()
            .init_resource::<SkyPortalState>()
            .init_resource::<Skybox3dVistaState>()
            .init_resource::<SkyRenderState>()
            .init_resource::<CharacterCache>()
            .init_resource::<MapLoadState>()
            .init_resource::<bsp_loader::StartupModelPrewarmState>()
            .init_resource::<ModelMaterialCache>()
            .init_resource::<material::Q3GlobalSceneTextureStaging>()
            .init_resource::<visual_lab::SkyCeilingTextureStaging>()
            .init_resource::<ModelLodSettings>()
            .init_resource::<VisualLabConfig>()
            .init_resource::<CachedEffectiveVisualLab>()
            .init_resource::<VisualLabDiagnostics>()
            .init_resource::<VisualLabRuntimeAssets>()
            .init_resource::<visual_lab::TintedGlassProjections>()
            .add_message::<LoadMapRequest>()
            .add_systems(
                Update,
                egw_world::stock::prepare_egw_stock_assets_system
                    .run_if(egw_world::stock::should_run_prepare_egw_stock_assets)
                    .after(handle_load_map_requests_system)
                    .after(lighting::clear_model_material_cache_on_map_change_system)
                    .before(egw_world::spawn_egw_world_system),
            )
            .add_message::<ShaderRemapEvent>()
            .add_message::<crate::ui::video::VidRestartEvent>()
            .add_systems(
                First,
                clock::sync_presentation_clock_system.after(bevy::time::TimeSystems),
            )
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
                        .run_if(bsp_loader::should_run_vid_restart)
                        .after(image_quality::apply_brightness_system)
                        .before(handle_load_map_requests_system),
                    handle_load_map_requests_system
                        .run_if(bsp_loader::should_run_map_loader)
                        .after(image_quality::sync_render_cvars_system),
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
                    egw_world::spawn_egw_world_system
                        .run_if(egw_world::should_run_spawn_egw_world)
                        .after(handle_load_map_requests_system)
                        .after(sky::spawn_map_sky_system),
                    egw_world::water::upgrade_egw_water_brush_entities_system
                        .after(egw_world::spawn_egw_world_system),
                    freecam_movement_system,
                    update_crosshair_shader_system
                        .after(freecam_movement_system)
                        .after(handle_load_map_requests_system),
                    shader_remap::apply_shader_remaps_system.after(handle_load_map_requests_system),
                    evict_stale_map_textures_system
                        .run_if(bsp_loader::should_run_evict_stale_map_textures)
                        .after(handle_load_map_requests_system),
                    characters::sync_character_cache_vfs_system
                        .before(handle_load_map_requests_system),
                    bsp_loader::prewarm_stock_models_on_startup_system
                        .after(characters::sync_character_cache_vfs_system)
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
                    gamemodels::spawn_misc_gamemodels_system
                        .after(handle_load_map_requests_system)
                        .after(image_quality::sync_render_cvars_system),
                    visual_lab::refresh_effective_visual_lab_system
                        .after(visual_lab::sync_visual_lab_cvars_system)
                        .after(sync_graphics_cvars_system)
                        .after(handle_load_map_requests_system)
                        .before(visual_lab::refresh_visual_lab_map_assets_system)
                        .before(visual_lab::update_visual_lab_lights_system)
                        .before(visual_lab::apply_visual_lab_camera_system)
                        .before(visual_lab::update_tinted_glass_shadows_system)
                        .before(visual_lab::update_visual_lab_diagnostics_system),
                    egw_world::update_egw_sky_ceiling_system
                        .after(handle_load_map_requests_system)
                        .after(freecam_movement_system)
                        .before(visual_lab::refresh_visual_lab_map_assets_system),
                    visual_lab::refresh_visual_lab_map_assets_system
                        .after(handle_load_map_requests_system)
                        .after(fog::refresh_map_fog_system)
                        .after(sky::spawn_map_sky_system),
                    visual_lab::update_visual_lab_lights_system
                        .run_if(should_run_modern_visual_systems)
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
                        .run_if(should_run_modern_visual_systems)
                        .after(visual_lab::refresh_visual_lab_map_assets_system)
                        .before(visual_lab::update_visual_lab_diagnostics_system),
                    visual_lab::sync_ray_tracing_capability_system
                        .before(visual_lab::update_visual_lab_diagnostics_system),
                    visual_lab::update_visual_lab_diagnostics_system
                        .run_if(should_run_modern_visual_systems)
                        .after(visual_lab::apply_visual_lab_camera_system),
                ),
            )
            .add_systems(
                Update,
                (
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
            // Camera-relative world systems: after every camera writer of the frame
            // (free-cam in `Update`, live / offline / multiview cameras in `PostUpdate`).
            // Sky, sky-portal and underwater systems write transforms / cameras, so they run
            // before transform propagation and read the (root) cameras' `Transform`s; the
            // portal camera is toggled before the menu / cinematic occlusion pass so its
            // decision wins.
            .add_systems(
                PostUpdate,
                (
                    fog::update_underwater_system,
                    egw_world::water::update_egw_underwater_fog_system
                        .after(fog::update_underwater_system)
                        .before(fog::sync_global_fog_system),
                    fog::sync_global_fog_system.after(fog::update_underwater_system),
                    egw_world::probes::update_egw_camera_interior_probe_system,
                    sky::update_sky_portal_camera_system
                        .after(fog::sync_global_fog_system)
                        .before(occlusion::update_world_view_occlusion_system),
                    sky::update_sky_system.after(sky::update_sky_portal_camera_system),
                    render_scale::sync_world_render_scale_system
                        .after(occlusion::update_world_view_occlusion_system)
                        .before(occlusion::sync_classic_sdr_ui_camera_system)
                        .before(bevy::camera::CameraUpdateSystems),
                )
                    .after(crate::bridge::world::sync_live_camera_system)
                    .after(crate::bridge::offline::offline_pmove_system)
                    .after(multiview::sync_multiview_cameras_system)
                    .before(TransformSystems::Propagate),
            )
            // PVS, sky visibility / portal activation, flares and model LODs read propagated
            // camera / entity transforms and feed `Visibility` before it is propagated.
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
                    // Distance/PVS-aware HD texture mip streaming & smooth LOD transitions.
                    image_quality::update_texture_streaming_system.after(pvs_visibility_system),
                    // Dynamic ETGold World GPU occlusion culling, CDLOD tile streaming, HLOD &
                    // impostor LOD.
                    egw_world::gpu_culling::sync_egw_gpu_occlusion_system.before(
                        bevy::light::SimulationLightSystems::UpdateDirectionalLightCascades,
                    ),
                    egw_world::update_egw_world_streaming_system
                        .after(egw_world::gpu_culling::sync_egw_gpu_occlusion_system),
                    egw_world::grass::update_egw_grass_system
                        .after(egw_world::update_egw_world_streaming_system),
                    egw_world::update_egw_world_instance_lod_system
                        .after(egw_world::update_egw_world_streaming_system),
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
                        .before(visual_lab::thermal_shimmer::sync_thermal_shimmer_system)
                        .before(visual_lab::crt::sync_crt_monitor_system)
                        .before(TransformSystems::Propagate),
                    visual_lab::sync_visual_lab_materials_system
                        .after(fog::update_underwater_system)
                        .after(egw_world::water::update_egw_underwater_fog_system),
                    pipeline_warmup::spawn_map_pipeline_warmup_system
                        .after(visual_lab::sync_visual_lab_materials_system)
                        .after(visual_lab::underwater::sync_underwater_lens_ripple_system)
                        .after(occlusion::update_world_view_occlusion_system)
                        .before(VisibilitySystems::VisibilityPropagate),
                    visual_lab::update_water_waves_system
                        .run_if(should_run_modern_visual_systems)
                        .after(pvs_visibility_system),
                    visual_lab::update_alpha_shadows_system
                        .run_if(should_run_modern_visual_systems)
                        .after(pvs_visibility_system),
                ),
            )
            .add_systems(
                PostUpdate,
                (
                    animate_characters_system.before(TransformSystems::Propagate),
                    // Turn "ERROR" markers to the camera before transforms propagate.
                    missing_model::face_missing_model_markers_system
                        .after(crate::bridge::world::sync_live_entities_system)
                        .before(TransformSystems::Propagate),
                    update_dynamic_lightgrid_system.after(TransformSystems::Propagate),
                    egw_world::probes::update_egw_dynamic_probes_system
                        .after(update_dynamic_lightgrid_system),
                    model_fade::apply_model_fade_system
                        .after(update_dynamic_lightgrid_system)
                        .after(egw_world::probes::update_egw_dynamic_probes_system)
                        .after(crate::bridge::world::sync_live_entities_system),
                    visual_lab::camera::sync_camera_motion_history_system
                        .run_if(should_run_modern_visual_systems)
                        .after(TransformSystems::Propagate)
                        .after(bevy::camera::CameraUpdateSystems),
                    crate::bridge::world::sync_dynamic_motion_vectors_system
                        .run_if(should_run_modern_visual_systems)
                        .after(TransformSystems::Propagate)
                        .after(visual_lab::camera::sync_camera_motion_history_system),
                    crate::bridge::world::draw_entity_bboxes_system
                        .after(TransformSystems::Propagate),
                    crate::bridge::world::populate_devtools_inspector_system
                        .after(crate::bridge::world::sync_live_entities_system),
                ),
            );
        app.add_plugins(LiveWeaponsPlugin);
        if let Some(render_app) = app.get_sub_app_mut(RenderApp) {
            render_app
                .init_resource::<PendingSharedDataTextureUploads>()
                .add_systems(ExtractSchedule, extract_shared_data_texture_uploads)
                .add_systems(
                    Render,
                    upload_shared_data_textures
                        .in_set(RenderSystems::PrepareAssets)
                        .after(prepare_assets::<GpuImage>),
                );
            if let Some(mut cache) = app.world_mut().get_resource_mut::<ModelMaterialCache>() {
                cache.set_lightgrid_use_gpu_queue(true);
            }
            if let Some(mut scene_staging) = app
                .world_mut()
                .get_resource_mut::<material::Q3GlobalSceneTextureStaging>()
            {
                scene_staging.set_use_gpu_queue(true);
            }
            if let Some(mut ceiling_staging) = app
                .world_mut()
                .get_resource_mut::<visual_lab::SkyCeilingTextureStaging>()
            {
                ceiling_staging.set_use_gpu_queue(true);
            }
        }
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

/// Render-world queue for in-place `render_queue.write_texture` uploads into fixed-size shared GPU
/// data textures (`Q3_GLOBAL_SCENE_TEXTURE_HANDLE`, `LIGHTGRID_TABLE_TEXTURE_HANDLE`, and
/// `SkyCeilingMap`), eliminating `Assets<Image>::get_mut` re-extraction and bind-group churn.
#[derive(Resource, Default)]
struct PendingSharedDataTextureUploads {
    scene_last_gen: u64,
    scene_pending: Option<Vec<u8>>,
    lightgrid_last_gen: u64,
    lightgrid_runs: Vec<(u32, u32, usize)>,
    lightgrid_bytes: Vec<u8>,
    ceiling_last_gen: u64,
    ceiling_pending: Option<(AssetId<Image>, u32, u32, Vec<u8>)>,
}

fn extract_shared_data_texture_uploads(
    scene_staging: Extract<Option<Res<material::Q3GlobalSceneTextureStaging>>>,
    model_cache: Extract<Option<Res<ModelMaterialCache>>>,
    ceiling_staging: Extract<Option<Res<visual_lab::SkyCeilingTextureStaging>>>,
    mut pending: ResMut<PendingSharedDataTextureUploads>,
) {
    if let Some(st) = scene_staging.as_deref() {
        let (generation, bytes) = st.staged();
        if generation != pending.scene_last_gen {
            pending.scene_last_gen = generation;
            if let Some(buf) = pending.scene_pending.as_mut() {
                buf.clear();
                buf.extend_from_slice(bytes);
            } else {
                pending.scene_pending = Some(bytes.to_vec());
            }
        }
    }
    if let Some(cache) = model_cache.as_deref() {
        let (generation, runs, staged_bytes, full_bytes) = cache.lightgrid_staged_upload();
        if generation != pending.lightgrid_last_gen {
            pending.lightgrid_last_gen = generation;
            if pending.lightgrid_runs.is_empty() {
                pending.lightgrid_bytes.clear();
                pending.lightgrid_bytes.extend_from_slice(staged_bytes);
                pending.lightgrid_runs.extend_from_slice(runs);
            } else if pending.lightgrid_bytes.len() + staged_bytes.len()
                >= ModelMaterialCache::LIGHTGRID_TABLE_BYTES_LEN
                && full_bytes.len() == ModelMaterialCache::LIGHTGRID_TABLE_BYTES_LEN
            {
                pending.lightgrid_runs.clear();
                pending.lightgrid_bytes.clear();
                pending.lightgrid_bytes.extend_from_slice(full_bytes);
                pending
                    .lightgrid_runs
                    .push((0, ModelMaterialCache::LIGHTGRID_TABLE_HEIGHT, 0));
            } else {
                let base = pending.lightgrid_bytes.len();
                pending.lightgrid_bytes.extend_from_slice(staged_bytes);
                for &(start_row, row_count, off) in runs {
                    pending
                        .lightgrid_runs
                        .push((start_row, row_count, base + off));
                }
            }
        }
    }
    if let Some(st) = ceiling_staging.as_deref() {
        let (generation, handle_id, width, height, bytes) = st.staged();
        if generation != pending.ceiling_last_gen {
            pending.ceiling_last_gen = generation;
            if let Some(id) = handle_id {
                pending.ceiling_pending = Some((id, width, height, bytes.to_vec()));
            }
        }
    }
}

fn upload_shared_data_textures(
    mut pending: ResMut<PendingSharedDataTextureUploads>,
    gpu_images: Res<RenderAssets<GpuImage>>,
    render_queue: Res<RenderQueue>,
) {
    // 1. `Q3_GLOBAL_SCENE_TEXTURE_HANDLE` (`64×1` `Rgba16Float`, 512 B).
    if pending.scene_pending.is_some()
        && let Some(gpu_image) = gpu_images.get(material::Q3_GLOBAL_SCENE_TEXTURE_HANDLE.id())
        && let Some(bytes) = pending.scene_pending.take()
    {
        let width = material::Q3_GLOBAL_SCENE_TEX_WIDTH;
        let row_bytes = width * 8;
        if gpu_image.texture_descriptor.size.width == width
            && gpu_image.texture_descriptor.size.height == 1
            && gpu_image
                .texture_descriptor
                .usage
                .contains(TextureUsages::COPY_DST)
            && bytes.len() == row_bytes as usize
        {
            render_queue.write_texture(
                gpu_image.texture.as_image_copy(),
                &bytes,
                TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_bytes),
                    rows_per_image: Some(1),
                },
                Extent3d {
                    width,
                    height: 1,
                    depth_or_array_layers: 1,
                },
            );
        }
    }

    // 2. `ModelMaterialCache::LIGHTGRID_TABLE_TEXTURE_HANDLE` (`64×64` `Rgba16Float`, dirty rows).
    if !pending.lightgrid_runs.is_empty()
        && let Some(gpu_image) =
            gpu_images.get(ModelMaterialCache::LIGHTGRID_TABLE_TEXTURE_HANDLE.id())
    {
        if gpu_image.texture_descriptor.size.width == ModelMaterialCache::LIGHTGRID_TABLE_WIDTH
            && gpu_image
                .texture_descriptor
                .usage
                .contains(TextureUsages::COPY_DST)
        {
            let tex_h = gpu_image.texture_descriptor.size.height;
            for &(start_row, row_count, byte_off) in &pending.lightgrid_runs {
                if row_count == 0 || start_row.saturating_add(row_count) > tex_h {
                    continue;
                }
                let byte_len = (row_count as usize) * ModelMaterialCache::LIGHTGRID_TABLE_ROW_BYTES;
                let Some(slice) = pending.lightgrid_bytes.get(byte_off..byte_off + byte_len) else {
                    continue;
                };
                render_queue.write_texture(
                    TexelCopyTextureInfo {
                        texture: &gpu_image.texture,
                        mip_level: 0,
                        origin: Origin3d {
                            x: 0,
                            y: start_row,
                            z: 0,
                        },
                        aspect: TextureAspect::All,
                    },
                    slice,
                    TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(ModelMaterialCache::LIGHTGRID_TABLE_ROW_BYTES as u32),
                        rows_per_image: Some(row_count),
                    },
                    Extent3d {
                        width: ModelMaterialCache::LIGHTGRID_TABLE_WIDTH,
                        height: row_count,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }
        pending.lightgrid_runs.clear();
        pending.lightgrid_bytes.clear();
    }

    // 3. Persistent `SkyCeilingMap` `Rg16Float` heightfield texture (`512×512`, 4 B/texel).
    let ceiling_ready = pending
        .ceiling_pending
        .as_ref()
        .is_some_and(|(id, _, _, _)| gpu_images.get(*id).is_some());
    if ceiling_ready
        && let Some((handle_id, width, height, bytes)) = pending.ceiling_pending.take()
        && let Some(gpu_image) = gpu_images.get(handle_id)
    {
        let row_bytes = width.saturating_mul(4);
        let expected_len = (row_bytes as usize).saturating_mul(height as usize);
        if width > 0
            && height > 0
            && gpu_image.texture_descriptor.size.width == width
            && gpu_image.texture_descriptor.size.height == height
            && gpu_image
                .texture_descriptor
                .usage
                .contains(TextureUsages::COPY_DST)
            && bytes.len() == expected_len
        {
            render_queue.write_texture(
                gpu_image.texture.as_image_copy(),
                &bytes,
                TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_bytes),
                    rows_per_image: Some(height),
                },
                Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
            );
        }
    }
}

/// Run condition gating ET Gold / Visual Lab per-frame systems so steady-state
/// [`VisualPreset::Classic`] frames skip them completely while still allowing one cleanup/restore
/// frame whenever settings, Visual Lab config, or the active map change.
fn should_run_modern_visual_systems(
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    visual_lab: Option<Res<VisualLabConfig>>,
) -> bool {
    settings.preset != VisualPreset::Classic
        || settings.is_changed()
        || loaded_map.is_changed()
        || visual_lab.is_some_and(|v| v.is_changed())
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
/// `r_lightmap`) with [`WireframeConfig`] and [`crate::ui::DevToolsState`].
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

/// First-person viewmodel, third-person held weapons, muzzle anchors and water splashes.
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
                    weapons::position_leaning_rifles_system
                        .after(animate_characters_system)
                        .before(TransformSystems::Propagate),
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
