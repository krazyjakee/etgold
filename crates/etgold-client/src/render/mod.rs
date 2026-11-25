//! ETGold Bevy 0.20 rendering subsystem:
//! - Coordinate bridge (`coords`, Issue #9)
//! - IBSP v47 scene loader, batching, texture decoding & PVS culling (`bsp_loader`, Issue #9)
//! - Hybrid lighting pipeline (`lighting`, Issue #10)
//! - `Q3EnhancedMaterial`, PBR enrichment & reflective water (`material`, Issue #11)
//! - Visual presets, HDR post-processing & free-cam Map Viewer (`presets`, `freecam`, Issue #12)

pub mod bsp_loader;
pub mod coords;
pub mod freecam;
pub mod lighting;
pub mod material;
pub mod models;
pub mod presets;

use bevy::prelude::*;

pub use bsp_loader::{
    EtViewAxes, InlineBrushModel, LoadMapRequest, LoadedMapAssets, MapVfsResource, PvsCluster,
    Q3DeformedSurface, SubmodelMeshPart, TextureCache, create_missing_texture_image,
    find_map_spawn_transform, handle_load_map_requests_system, pvs_visibility_system,
    update_q3_deforms_system,
};
pub use coords::{
    bevy_to_et_normal, bevy_to_et_pos, et_angles_to_bevy_quat, et_basis_matrix, et_to_bevy_normal,
    et_to_bevy_pos, et_to_bevy_tangent,
};
pub use freecam::{
    DEFAULT_CAMERA_FAR, DEFAULT_CAMERA_NEAR, DEFAULT_VIEWER_FOV_DEG, FreeCamController,
    freecam_movement_system, spawn_freecam_camera,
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
    SkeletalCharacter, TagAttachment, evaluated_mesh_to_bevy_mesh, tag_transform_to_bevy,
    update_skeletal_characters_system,
};
pub use presets::{
    PresetProfile, RenderSettings, VisualPreset, apply_preset_to_camera,
    apply_render_settings_system, make_bloom, preset_hotkey_system,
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
        // Register the embedded WESL/WGSL fragment shader extension into Assets<Shader>.
        if let Some(mut shaders) = app.world_mut().get_resource_mut::<Assets<Shader>>() {
            let shader = Shader::from_wesl(
                Q3_ENHANCED_SHADER_SOURCE,
                "embedded://etgold_client/q3_enhanced.wesl",
            );
            let _ = shaders.insert(&Q3_ENHANCED_SHADER_HANDLE, shader);
        }

        app.add_plugins(MaterialPlugin::<Q3EnhancedMaterial>::default())
            .insert_resource(RenderSettings::with_preset(self.initial_preset))
            .init_resource::<LoadedMapAssets>()
            .init_resource::<TextureCache>()
            .init_resource::<Q3MaterialAnimations>()
            .add_message::<LoadMapRequest>()
            .add_systems(
                Update,
                (
                    handle_load_map_requests_system,
                    preset_hotkey_system,
                    apply_render_settings_system.after(preset_hotkey_system),
                    update_q3_materials_system.after(apply_render_settings_system),
                    update_q3_deforms_system.after(handle_load_map_requests_system),
                    update_skeletal_characters_system,
                    freecam_movement_system,
                    pvs_visibility_system
                        .after(freecam_movement_system)
                        .after(handle_load_map_requests_system),
                ),
            );
    }
}
