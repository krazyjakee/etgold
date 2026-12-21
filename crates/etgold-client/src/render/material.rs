//! `Q3EnhancedMaterial` (`ExtendedMaterial<StandardMaterial, Q3EnhancedExtension>`): GPU layout
//! (`extension`), Q3/W:ET stage translation (`stages`), material construction from a `ShaderDef`
//! with `PbrSurfaceHint` mapping (`build`), procedural PBR maps (`textures`), CPU stage animation
//! and per-frame uniform updates (`animation`, `sync`), shared model materials (`model_cache`)
//! and the `r_lightmap` debug view (`lightmap_debug`).
//!
//! Stage model: the first visible (non-lightmap) stage is the *base* layer sampled by
//! `StandardMaterial`; up to [`Q3_MAX_STAGE_LAYERS`] following visible stages are composited in
//! `q3_enhanced.wgsl` with their own `blendFunc` (albedo layers), or added after lighting
//! (additive glow layers). `$lightmap` stages are realised by the Bevy [`bevy::pbr::Lightmap`]
//! or, on vertex-lit faces, by baked vertex lighting. The CPU reference of this composition is
//! [`etgold_shader::eval::composite_stages`].

mod animation;
mod build;
mod detail_atlas;
mod extension;
mod fog_volumes;
mod lightmap_debug;
mod model_cache;
mod stages;
mod sync;
#[cfg(test)]
mod tests;
mod textures;
#[cfg(test)]
mod wgsl_mirror;

pub use animation::{Q3MaterialAnimation, Q3MaterialAnimations, Q3StageAnimation};
pub use build::{
    Q3MaterialBuildInputs, Q3PbrSidecarInputs, attach_deluxemap, build_q3_enhanced_material,
    build_q3_enhanced_material_with_pbr, compute_exp_meta_flags, is_fog_only_shader,
    material_is_unlit, plain_q3_material, standard_pbr_scalars,
};
use build::{preset_shader_flags, water_transmission};
pub use detail_atlas::{
    Q3_DETAIL_ATLAS_HEIGHT, Q3_DETAIL_ATLAS_MIP_LEVELS, Q3_DETAIL_ATLAS_TEXTURE_HANDLE,
    Q3_DETAIL_ATLAS_WIDTH, build_q3_detail_atlas_image, register_q3_detail_atlas_texture,
};
pub(crate) use extension::Q3_PREPASS_SHADER_BODY;
use extension::{
    Q3_DELUXE_ACTIVE, Q3_EXT_ALPHA_ENTITY, Q3_EXT_ALPHA_NORMALZFADE, Q3_EXT_ALPHA_ONE_MINUS_ENTITY,
    Q3_EXT_ALPHA_PORTAL, Q3_EXT_ALPHA_SPECULAR, Q3_EXT_CLAMPMAP, Q3_EXT_POST_BLEND,
    Q3_EXT_RGB_ENTITY, Q3_EXT_RGB_ONE_MINUS_ENTITY, Q3_EXT_RGB_ONE_MINUS_VERTEX, Q3_EXT_STRETCH,
    Q3_EXT_TCGEN_LIGHTMAP, Q3_EXT_TCGEN_VECTOR, Q3_FLAG_ADDITIVE_FOG, Q3_FLAG_ALPHA_LT128,
    Q3_FLAG_ALPHA_MASK, Q3_FLAG_BASE_ALPHA_ONE_MINUS_VERTEX, Q3_FLAG_BASE_ALPHA_VERTEX,
    Q3_FLAG_BASE_INVERT_FILTER, Q3_FLAG_BASE_OPAQUE_ALPHA, Q3_FLAG_BASE_TCGEN_ENV,
    Q3_FLAG_DEPTH_EQUAL, Q3_FLAG_DISTANCE_CULL, Q3_FLAG_FOG_ONLY, Q3_FLAG_HAS_TC_MOD,
    Q3_FLAG_HAS_WAVE_RGB, Q3_FLAG_LAYER_COVERAGE, Q3_FLAG_NEEDS_ENV_UV, Q3_FLAG_SDR_GRADING,
    Q3_LAYER_ALPHA_ONE_MINUS_VERTEX, Q3_LAYER_ALPHA_VERTEX, Q3_LAYER_POST_LIGHT,
    Q3_LAYER_RGB_VERTEX, Q3_LG_FLAT_HINT, Q3_MAX_FOG_VOLUMES, Q3_SURF_CLOTH, Q3_SURF_DIRT,
    Q3_SURF_METAL, Q3_SURF_NEUTRAL, Q3_SURF_SNOW, Q3_SURF_STONE, Q3_SURF_WOOD, Q3_TCGEN_BASE,
    Q3_TCGEN_ENVIRONMENT, Q3_TCGEN_LIGHTMAP, Q3_WAVE_INVERSE_SAWTOOTH, Q3_WAVE_NONE,
    Q3_WAVE_SQUARE, Q3_WAVE_TRIANGLE, Q3FogVolumeUniform, Q3StageExtUniform,
};
pub use extension::{
    Q3_ENHANCED_SHADER_HANDLE, Q3_ENHANCED_SHADER_SOURCE, Q3_EXP_AERIAL_PERSPECTIVE,
    Q3_EXP_CHARACTER_LIGHTING, Q3_EXP_DIR_LIGHTGRID, Q3_EXP_FOLIAGE_BACKLIGHT, Q3_EXP_FOLIAGE_SWAY,
    Q3_EXP_HYBRID_SUN, Q3_EXP_IBL, Q3_EXP_LIGHTMAP_AO, Q3_EXP_MATERIAL_REALISM,
    Q3_EXP_MICRO_DETAIL, Q3_EXP_POM, Q3_EXP_UNDERWATER_CAUSTICS, Q3_EXP_WATER_DEPTH,
    Q3_EXP_WATER_SSR, Q3_EXP_WATER_WAVES, Q3_EXP_WEATHER_RAIN, Q3_EXP_WEATHER_SNOW,
    Q3_FLAG_BAKED_LIGHT, Q3_FLAG_DEPTH_WRITE_OFF, Q3_FLAG_DEPTH_WRITE_ON, Q3_FLAG_ET_GAMMA_LIGHT,
    Q3_FLAG_FOG_PASS, Q3_FLAG_FULLBRIGHT, Q3_FLAG_GLOBAL_FOG, Q3_FLAG_HAS_LIGHTMAP,
    Q3_FLAG_HAS_TC_TURB, Q3_FLAG_IS_EMISSIVE, Q3_FLAG_IS_GLASS, Q3_FLAG_IS_WATER,
    Q3_FLAG_POLYGON_OFFSET, Q3_FLAG_VERTEX_LIGHT, Q3_FLAG_VERTEX_TINT, Q3_GLOBAL_SCENE_TEX_WIDTH,
    Q3_GLOBAL_SCENE_TEXTURE_HANDLE, Q3_LAYER_ACTIVE, Q3_MAX_STAGE_LAYERS,
    Q3_META_ALLOW_FOLIAGE_BACKLIGHT, Q3_META_ALLOW_FOLIAGE_SWAY, Q3_META_ALLOW_MICRO_DETAIL,
    Q3_META_ALLOW_POM, Q3_META_BAKED_METAL, Q3_META_CHARACTER, Q3_META_IS_DYNAMIC_MODEL,
    Q3_META_SUBTLE_MICRO_DETAIL, Q3_PREPASS_SHADER_HANDLE, Q3_SURF_FOLIAGE, Q3_WAVE_SAWTOOTH,
    Q3_WAVE_SIN, Q3EnhancedExtension, Q3EnhancedKey, Q3EnhancedMaterial, Q3EnhancedUniform,
    Q3StageLayerUniform,
};
pub use fog_volumes::fog_image_alpha;
use fog_volumes::q3_fog_volume_uniforms;
pub use lightmap_debug::{LightmapDebugState, sync_lightmap_debug_system};
pub use model_cache::{LightgridVariantKey, ModelMaterialCache, register_lightgrid_table_texture};
use stages::{
    MAX_ANIM_MAP_FREQ, anim_map_frame_f64, blend_scales_destination, build_stage_ext,
    depth_bias_from_shader, has_alpha_blend_overlay_after_additive_base, is_inverse_filter,
    is_multiplicative_surface, is_plain_additive, map_cull_mode, material_gen_color_mod,
    stage_tc_params, world_blend_func, wrap_shader_clock_f32,
};
pub use stages::{
    Q3LightingModel, VertexColorEncoding, build_stage_layer, is_cpu_wave, lighting_model,
    map_alpha_mode, plan_stage_layers, primary_diffuse_stage, shader_uses_lightmap,
    stage_color_mod, stage_gpu_waves, stage_texture_frames,
};
pub use sync::{
    Q3GlobalSceneTextureStaging, Q3SharedUniforms, build_q3_global_scene_image,
    register_q3_global_scene_texture, update_q3_materials_system,
};
pub(crate) use sync::{
    write_q3_global_scene_ceiling_bounds, write_q3_global_scene_ceiling_bounds_staged,
};
pub(crate) use textures::MultiscaleLuma;
pub use textures::{
    compose_metallic_roughness_sidecars, generate_multiscale_normal_and_height_map,
    repeating_linear_sampler,
};
#[cfg(test)]
use wgsl_mirror::*;
