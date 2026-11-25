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
pub mod flares;
pub mod fog;
pub mod freecam;
pub mod gamemodels;
pub mod image_quality;
pub mod lighting;
pub mod material;
pub mod models;
pub mod multiview;
pub mod overhead;
pub mod presets;
pub mod shader_remap;
pub mod sky;
pub mod splash;
pub mod viewmodel;
pub mod weapons;

use bevy::prelude::*;

pub use bsp_loader::{
    EtViewAxes, InlineBrushModel, LoadMapRequest, LoadedMapAssets, MapVfsResource, PvsCluster,
    Q3DeformedSurface, SubmodelMeshPart, TextureCache, apply_latched_render_cvars,
    build_shader_material, create_missing_texture_image, find_map_spawn_transform, foliage_radix,
    handle_load_map_requests_system, handle_vid_restart_system, pvs_visibility_system,
    update_q3_deforms_system,
};
pub use characters::{
    CharacterAnimState, CharacterCache, CharacterRig, animate_characters_system,
    spawn_player_character,
};
pub use coords::{
    bevy_to_et_normal, bevy_to_et_pos, et_angles_to_bevy_quat, et_basis_matrix, et_to_bevy_normal,
    et_to_bevy_pos, et_to_bevy_tangent,
};
pub use flares::{FlareBillboard, FlareFade, FlareSource};
pub use fog::{FogMode, FogSpec, GlobalFogState, MapCollision};
pub use freecam::{
    DEFAULT_CAMERA_FAR, DEFAULT_CAMERA_NEAR, DEFAULT_VIEWER_FOV_DEG, FreeCamController,
    freecam_movement_system, spawn_freecam_camera,
};
pub use gamemodels::{
    MiscGameModel, ModelLodSettings, ModelLods, extract_misc_gamemodels, spawn_md3_lod_model,
};
pub use image_quality::{
    BrightnessSettings, RenderCvarState, TextureFilterMode, TextureLoadFlags, TextureQuality,
};
pub use lighting::{
    DEFAULT_LIGHTMAP_OVERBRIGHT, MAX_STATIC_POINT_LIGHTS, MapEntity, MapPointLight, MapSunLight,
    decode_all_bsp_lightmaps, decode_all_map_lightmaps, decode_bsp_lightmap, decode_rgba_lightmap,
    find_map_sun_light, lightmap_texel_to_linear_hdr, sample_lightgrid_bevy,
    sample_lightgrid_color, spawn_map_lighting, sun_transform_from_zup_dir,
};
pub use material::{
    Q3_ENHANCED_SHADER_HANDLE, Q3_ENHANCED_SHADER_SOURCE, Q3_FLAG_HAS_LIGHTMAP,
    Q3_FLAG_HAS_TC_TURB, Q3_FLAG_HAS_WAVE_RGB, Q3_FLAG_IS_EMISSIVE, Q3_FLAG_IS_GLASS,
    Q3_FLAG_IS_WATER, Q3_MAX_STAGE_LAYERS, Q3EnhancedExtension, Q3EnhancedMaterial,
    Q3EnhancedUniform, Q3LightingModel, Q3MaterialAnimations, Q3MaterialBuildInputs,
    Q3StageLayerUniform, VertexColorEncoding, build_q3_enhanced_material, extract_q3_uniform,
    generate_procedural_normal_map, generate_procedural_roughness_map, lighting_model,
    map_alpha_mode, map_cull_mode, plan_stage_layers, update_q3_materials_system,
};
pub use models::{
    ModelAssetCtx, SkeletalCharacter, TagAttachment, evaluated_mesh_to_bevy_mesh, md3_parts,
    tag_transform_to_bevy, update_skeletal_characters_system,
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

/// Main Bevy 0.20 plugin wiring ETGold's BSP renderer, hybrid lighting, `Q3EnhancedMaterial`,
/// visual presets, PVS culling, live map loading, and free-cam Map Viewer.
#[derive(Debug, Default)]
pub struct EtRenderPlugin {
    /// Initial visual quality preset (`VisualPreset::Enhanced` by default).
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
            let sky = Shader::from_wesl(
                sky::Q3_SKY_SHADER_SOURCE,
                "embedded://etgold_client/q3_sky.wesl",
            );
            let _ = shaders.insert(&sky::Q3_SKY_SHADER_HANDLE, sky);
        }

        app.add_plugins((
            MaterialPlugin::<Q3EnhancedMaterial>::default(),
            MaterialPlugin::<SkyMaterial>::default(),
            overhead::OverheadSpritesPlugin,
        ))
        .insert_resource(RenderSettings::with_preset(self.initial_preset))
        .init_resource::<LoadedMapAssets>()
        .init_resource::<TextureCache>()
        .init_resource::<Q3MaterialAnimations>()
        .init_resource::<RenderCvarState>()
        .init_resource::<ShaderRemapState>()
        .init_resource::<GlobalFogState>()
        .init_resource::<MapCollision>()
        .init_resource::<SkyPortalState>()
        .init_resource::<SkyRenderState>()
        .init_resource::<CharacterCache>()
        .init_resource::<ModelLodSettings>()
        .add_message::<LoadMapRequest>()
        .add_message::<ShaderRemapEvent>()
        .add_message::<crate::ui::video::VidRestartEvent>()
        .add_systems(Startup, image_quality::register_render_cvars_system)
        .add_systems(
            Update,
            (
                image_quality::sync_render_cvars_system,
                image_quality::apply_brightness_system
                    .after(image_quality::sync_render_cvars_system),
                image_quality::apply_texture_filter_system
                    .after(image_quality::sync_render_cvars_system),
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
                apply_render_settings_system
                    .after(sync_graphics_cvars_system)
                    .after(image_quality::apply_brightness_system),
                update_q3_materials_system.after(apply_render_settings_system),
                update_q3_deforms_system.after(handle_load_map_requests_system),
                update_skeletal_characters_system,
                freecam_movement_system,
                pvs_visibility_system
                    .after(freecam_movement_system)
                    .after(handle_load_map_requests_system),
                shader_remap::apply_shader_remaps_system.after(handle_load_map_requests_system),
            ),
        )
        .add_systems(
            Update,
            (
                fog::refresh_map_fog_system.after(handle_load_map_requests_system),
                fog::update_underwater_system
                    .after(fog::refresh_map_fog_system)
                    .after(freecam_movement_system),
                fog::sync_global_fog_system.after(fog::update_underwater_system),
                sky::spawn_map_sky_system.after(handle_load_map_requests_system),
                sky::ensure_camera_sky_layers_system,
                sky::update_sky_portal_camera_system
                    .after(sky::spawn_map_sky_system)
                    .after(freecam_movement_system),
                sky::update_sky_system.after(sky::update_sky_portal_camera_system),
                flares::spawn_map_flares_system.after(handle_load_map_requests_system),
                flares::update_flares_system
                    .after(flares::spawn_map_flares_system)
                    .after(fog::refresh_map_fog_system)
                    .after(freecam_movement_system),
            ),
        )
        .add_systems(
            Update,
            (
                gamemodels::spawn_misc_gamemodels_system.after(handle_load_map_requests_system),
                gamemodels::update_model_lods_system.after(freecam_movement_system),
            ),
        )
        .add_systems(
            PostUpdate,
            animate_characters_system.before(TransformSystems::Propagate),
        );
        app.add_plugins(LiveWeaponsPlugin);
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
                    weapons::record_muzzle_anchors_system.after(TransformSystems::Propagate),
                ),
            );
    }
}
