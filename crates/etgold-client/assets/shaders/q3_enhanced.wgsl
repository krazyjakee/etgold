// ETGold Q3EnhancedMaterial fragment shader (Bevy 0.20 WESL/WGSL extension over StandardMaterial).
//
// Provides:
// - Quake 3 / W:ET `tcMod` UV animation (scale, rotate, scroll, sinusoidal turbulence)
// - Wave RGB / emissive pulse modulation
// - Animated dual-normal reflective Fresnel water (`is_water`)
// - Subtle glass Fresnel grazing reflection (`is_glass`)
// - Hybrid lightmap exposure control integrated with Bevy PBR lighting & CSM shadows
// - N-stage Q3/W:ET compositing: up to 3 extra stage layers blended with their own
//   `blendFunc` (CPU reference: `etgold_shader::eval::composite_stages`), per-stage
//   `rgbGen`/`alphaGen` (vertex terms here, const/wave terms CPU-evaluated), `tcGen environment`
// - Baked vertex lighting for vertex-lit (`LIGHTMAP_BY_VERTEX` / `rgbGen vertex`) surfaces
// - Opt-in Visual Lab (M7) enhancements (all gated off by default via `exp_info.x`):
//   #188 Sky-derived IBL water reflection tint
//   #189 Directional BSP lightgrid shading for characters, weapons & dynamic props
//   #192 World-space procedural micro-detail grain & roughness modulation
//   #193 Lightweight Parallax Occlusion Mapping (POM) from height texture
//   #194 SkyCeilingMap-masked rain wetness/ripples & snow frost glint
//   #195 Foliage sun backlight wrap translucency
//   #196 Depth-aware water absorption/shoreline foam & underwater caustics
//
// Pipeline permutations (`Q3EnhancedKey` in `render/material/extension.rs`):
// `Q3_DISTANCE_CULL` (for non-`Mask` surfaces using `distanceCull`) keeps plain opaque walls
// `discard`-free for hardware Early-Z; `Q3_WATER`, `Q3_MULTI_LAYER`, `Q3_POM`, and
// `Q3_FOG_VOLUMES` strip large cold paths (water SSR/waves/foam, multi-stage compositing, POM
// raymarching, and 8-volume brush fog) from plain single-stage surfaces to cut VGPR pressure.
// Every other Q3 / Visual Lab feature is selected by uniform control flow (`var<uniform> q3`).
//
// Non-deferred prepasses (depth / normal / motion-vector and shadows) use the dedicated minimal
// `q3_prepass.wgsl` module so Bevy's single-mutex `ShaderCache` never reparses this file for
// prepass permutations; deferred G-buffer passes still run this module under `DEFERRED_PREPASS`.

@if(BINDLESS)
import bevy_render::bindless::{bindless_samplers_filtering, bindless_textures_2d};

import bevy_pbr::render::{
    pbr_bindings,
    pbr_types,
    pbr_functions::alpha_discard,
    pbr_fragment::pbr_input_from_standard_material,
    mesh_bindings::mesh,
    mesh_view_bindings::{view, globals},
    mesh_functions,
};
@if(!Q3_CLASSIC)
import bevy_pbr::decal::clustered::apply_decals;
@if(BINDLESS)
import bevy_pbr::render::pbr_bindings::material_indices;
import bevy_render::globals::Globals;

@if(PREPASS_PIPELINE)
import bevy_pbr::prepass::io::{VertexOutput, FragmentOutput};
@if(PREPASS_PIPELINE && DEFERRED_PREPASS)
import bevy_pbr::deferred::functions::deferred_output;
@if(!PREPASS_PIPELINE)
import bevy_pbr::render::{
    clustered_forward as clustering,
    forward_io::{VertexOutput, FragmentOutput},
    mesh_view_bindings::clustered_lights,
    mesh_view_types::POINT_LIGHT_FLAGS_AFFECTS_LIGHTMAPPED_MESH_DIFFUSE_BIT,
    pbr_functions::main_pass_post_lighting_processing,
};
@if(!PREPASS_PIPELINE && !Q3_CLASSIC)
import bevy_pbr::render::{
    pbr_functions::apply_pbr_lighting,
    pbr_types::STANDARD_MATERIAL_FLAGS_UNLIT_BIT,
};
@if(Q3_WATER && !PREPASS_PIPELINE)
import bevy_pbr::render::{
    mesh_view_bindings::lights,
    view_transformations::{ndc_to_uv, uv_to_ndc, position_ndc_to_world},
};
@if(!PREPASS_PIPELINE && DISTANCE_FOG)
import bevy_pbr::render::mesh_view_bindings::fog;
@if(Q3_WATER && !PREPASS_PIPELINE && VIEW_TRANSMISSION_TEXTURE)
import bevy_pbr::render::mesh_view_bindings::{
    view_transmission_texture,
    view_transmission_sampler,
};

@if(Q3_WATER && !PREPASS_PIPELINE && DEPTH_PREPASS)
import bevy_pbr::{
    prepass::utils::prepass_depth,
    render::view_transformations::depth_ndc_to_view_z,
};

struct Q3EnhancedUniform {
    // x = scroll_u, y = scroll_v, z = rotate_rad_per_sec, w = turb_amplitude
    tc_mod_a: vec4<f32>,
    // x = turb_freq, y = turb_phase, z = scale_u, w = scale_v
    tc_mod_b: vec4<f32>,
    // xyz = water tint, w = fresnel strength
    water_tint: vec4<f32>,
    // x = time_sec, y = lightmap_scale, z = water_quality (0..1), w = emissive_boost
    runtime: vec4<f32>,
    flags: u32,
    // Non-zero when the map has localized BSP fog volumes (`LUMP_FOGS`) and this material receives
    // `RB_FogPass` (`Q3_FLAG_FOG_PASS`); drives `Q3EnhancedKey::FOG_VOLUMES` (#96).
    fog_volumes_active: u32,
    // Water diagnostic view mode (0 = off, 1 = body, 2 = reflection, 3 = depth, 4 = foam).
    water_debug: u32,
    _pad0: u32,
    // CPU-evaluated base stage rgbGen (rgb) / alphaGen (a) multiplier
    base_color_mod: vec4<f32>,
    // x = ET unit light scale (lightmap exposure), y = active layer count, z = reserved,
    // w = stage clock offset (`remapShader` `timeOffset`)
    light_params: vec4<f32>,
    // distanceCull: x = outer, y = 1 / (outer - inner), z = alpha threshold
    fade_params: vec4<f32>,
    layers: array<Q3StageLayer, 3>,
    // Visual Lab (M7) opt-in uniforms (all 0 when Visual Lab is disabled)
    // x = active Q3_EXP_* flags, y = surface category (0..7), z = Q3_META_* eligibility, w = pad
    exp_info: vec4<u32>,
    // x = micro_detail_strength, y = pom_scale, z = weather_intensity, w = ibl_strength
    exp_params: vec4<f32>,
    // rgb = linear map sky reflection tint, a = camera underwater (0/1)
    exp_sky_tint: vec4<f32>,
    // xyz = normalized Bevy sun direction, w = map has q3map_sun (0/1)
    exp_sun_dir: vec4<f32>,
    // xyz = wind vector, w = water depth absorption scale
    exp_wind: vec4<f32>,
    // rgb = linear water absorption color (waterfogvars), a = water fog density
    exp_water_fog: vec4<f32>,
    // rgb = directional lightgrid ambient linear (a = 1), or the flat lightgrid tint of a
    // lightgrid variant as a local-brightness hint (a = 0.25, #188); a = 0 = no lightgrid data
    exp_lg_ambient: vec4<f32>,
    // rgb = directional lightgrid directed linear, a = original metallic hint
    exp_lg_directed: vec4<f32>,
    // xyz = directional lightgrid incoming direction (Bevy space), w = pad
    exp_lg_dir: vec4<f32>,
    // x = ceiling origin_x, y = ceiling origin_z, z = inv_world_width, w = inv_world_depth
    exp_ceiling_bounds: vec4<f32>,
    // Issue #10: rgb = linear interior reflection probe radiance, a = ceiling_valid (0/1)
    exp_interior_probe: vec4<f32>,
    // Issue #12: xyz = Bevy-space relative lightgrid irradiance gradient per unit, w = hull clamp radius
    exp_lg_grad: vec4<f32>,
    // GPU `rgbGen wave` / `alphaGen wave` generators: [0] = base stage, [1..3] = layers 0..2,
    // each (base, amplitude, phase, freq).
    rgb_waves: array<vec4<f32>, 4>,
    alpha_waves: array<vec4<f32>, 4>,
    // Q3_WAVE_* codes: x = base stage, yzw = layers 0..2; bits 0..3 rgbGen, bits 4..7 alphaGen.
    wave_funcs: vec4<u32>,
    // Base stage static affine tcMod: u' = x*u + y*v, v' = z*u + w*v
    base_tc_matrix: vec4<f32>,
    // xy = base stage static translation
    base_tc_offset: vec4<f32>,
    // Stage extensions: [0] = base stage, [1..3] = layers 0..2
    stage_ext: array<Q3StageExt, 4>,
};

// Localized BSP fog volume (id Tech 3 Z-up world space, `Q3FogVolumeUniform`).
struct Q3FogVolume {
    // xyz = brush mins, w = tcScale (1 / depthForOpaque)
    mins: vec4<f32>,
    // xyz = brush maxs, w = 1 when the volume has a visible fog surface
    maxs: vec4<f32>,
    // visible side plane: xyz = outward normal, w = distance
    surface: vec4<f32>,
    // rgb = fogParms colour (display space)
    color: vec4<f32>,
};

struct Q3StageExt {
    // x = Q3_EXT_* flags, y = tcMod stretch Q3_WAVE_* code
    modes: vec4<u32>,
    // tcGen vector S / T axes (id Tech 3 Z-up world space)
    tc_vec_s: vec4<f32>,
    tc_vec_t: vec4<f32>,
    // tcMod stretch (base, amplitude, phase, freq)
    tc_stretch: vec4<f32>,
    // x = alphaGen portal range, yzw = alphaGen normalzfade (alpha, lowest, highest)
    gen_params: vec4<f32>,
};

struct Q3StageLayer {
    // x = src blend factor, y = dst blend factor, z = Q3_LAYER_* flags, w = tcGen source
    modes: vec4<u32>,
    // CPU-evaluated rgbGen (rgb) / alphaGen (a) multiplier
    color: vec4<f32>,
    // static affine tcMod: u' = x*u + y*v, v' = z*u + w*v
    tc_matrix: vec4<f32>,
    // xy = static translation, zw = scroll speed
    tc_offset: vec4<f32>,
    // x = rotate rad/s, y = turb amplitude, z = turb frequency, w = turb phase
    tc_anim: vec4<f32>,
};

const Q3_FLAG_IS_WATER: u32     = 1u << 0u;
const Q3_FLAG_IS_GLASS: u32     = 1u << 1u;
const Q3_FLAG_IS_EMISSIVE: u32  = 1u << 2u;
const Q3_FLAG_HAS_WAVE_RGB: u32 = 1u << 3u;
const Q3_FLAG_HAS_TC_TURB: u32  = 1u << 4u;
const Q3_FLAG_HAS_LIGHTMAP: u32 = 1u << 5u;
const Q3_FLAG_VERTEX_LIGHT: u32 = 1u << 6u;
const Q3_FLAG_VERTEX_TINT: u32 = 1u << 7u;
const Q3_FLAG_BASE_ALPHA_VERTEX: u32 = 1u << 8u;
const Q3_FLAG_BASE_TCGEN_ENV: u32 = 1u << 9u;
const Q3_FLAG_FULLBRIGHT: u32 = 1u << 10u;
const Q3_FLAG_BASE_ALPHA_ONE_MINUS_VERTEX: u32 = 1u << 11u;
const Q3_FLAG_DISTANCE_CULL: u32 = 1u << 12u;
const Q3_FLAG_BASE_INVERT_FILTER: u32 = 1u << 13u;
const Q3_FLAG_BASE_OPAQUE_ALPHA: u32 = 1u << 14u;
const Q3_FLAG_ET_GAMMA_LIGHT: u32 = 1u << 15u;
const Q3_FLAG_BAKED_LIGHT: u32 = 1u << 16u;
const Q3_FLAG_NEEDS_ENV_UV: u32 = 1u << 17u;
const Q3_FLAG_SDR_GRADING: u32 = 1u << 18u;
const Q3_FLAG_ALPHA_LT128: u32 = 1u << 19u;
const Q3_FLAG_FOG_PASS: u32 = 1u << 23u;
const Q3_FLAG_FOG_ONLY: u32 = 1u << 25u;
const Q3_FLAG_HAS_TC_MOD: u32 = 1u << 26u;
const Q3_FLAG_ALPHA_MASK: u32 = 1u << 27u;
const Q3_FLAG_ADDITIVE_FOG: u32 = 1u << 29u;
const Q3_FLAG_LAYER_COVERAGE: u32 = 1u << 30u;
const Q3_FLAG_GLOBAL_FOG: u32 = 1u << 31u;

const Q3_EXT_TCGEN_VECTOR: u32 = 1u << 0u;
const Q3_EXT_TCGEN_LIGHTMAP: u32 = 1u << 1u;
const Q3_EXT_STRETCH: u32 = 1u << 2u;
const Q3_EXT_RGB_ONE_MINUS_VERTEX: u32 = 1u << 3u;
const Q3_EXT_ALPHA_SPECULAR: u32 = 1u << 4u;
const Q3_EXT_ALPHA_PORTAL: u32 = 1u << 5u;
const Q3_EXT_ALPHA_NORMALZFADE: u32 = 1u << 6u;
const Q3_EXT_POST_BLEND: u32 = 1u << 7u;
const Q3_EXT_RGB_ENTITY: u32 = 1u << 8u;
const Q3_EXT_RGB_ONE_MINUS_ENTITY: u32 = 1u << 9u;
const Q3_EXT_ALPHA_ENTITY: u32 = 1u << 10u;
const Q3_EXT_ALPHA_ONE_MINUS_ENTITY: u32 = 1u << 11u;
const Q3_EXT_CLAMPMAP: u32 = 1u << 12u;
const Q3_EXT_ENTITY_MASK: u32 = Q3_EXT_RGB_ENTITY
    | Q3_EXT_RGB_ONE_MINUS_ENTITY
    | Q3_EXT_ALPHA_ENTITY
    | Q3_EXT_ALPHA_ONE_MINUS_ENTITY;

const Q3_EXP_IBL: u32                 = 1u << 0u;
const Q3_EXP_DIR_LIGHTGRID: u32       = 1u << 1u;
const Q3_EXP_MICRO_DETAIL: u32        = 1u << 2u;
const Q3_EXP_POM: u32                 = 1u << 3u;
const Q3_EXP_WEATHER_RAIN: u32        = 1u << 4u;
const Q3_EXP_WEATHER_SNOW: u32        = 1u << 5u;
const Q3_EXP_FOLIAGE_BACKLIGHT: u32   = 1u << 7u;
const Q3_EXP_WATER_DEPTH: u32         = 1u << 8u;
const Q3_EXP_UNDERWATER_CAUSTICS: u32 = 1u << 9u;
const Q3_EXP_WATER_WAVES: u32         = 1u << 10u;
const Q3_EXP_LIGHTMAP_AO: u32         = 1u << 11u;
const Q3_EXP_HYBRID_SUN: u32          = 1u << 12u;
const Q3_EXP_MATERIAL_REALISM: u32    = 1u << 13u;
const Q3_EXP_AERIAL_PERSPECTIVE: u32  = 1u << 14u;
const Q3_EXP_WATER_SSR: u32           = 1u << 15u;
const Q3_EXP_CHARACTER_LIGHTING: u32  = 1u << 16u;

// Deluxemap active flag in `exp_info.w` (#9).
const Q3_DELUXE_ACTIVE: u32           = 1u << 0u;
const Q3_DELUXE_DIFFUSE_K: f32        = 1.35;
const Q3_DELUXE_DIFFUSE_MIN: f32      = 0.45;
const Q3_DELUXE_DIFFUSE_MAX: f32      = 1.65;
const Q3_DELUXE_SPEC_SCALE: f32       = 0.42;
const Q3_DELUXE_SPEC_ALPHA_MIN: f32   = 0.04;

// Hybrid sun (`r_expHybridSun`): decoded lightmap texel luminance (linear, `1.0` = stock
// overbright ceiling) below which a texel is treated as baked shadow / ambient only, and above
// which it is treated as fully sunlit. Stock sunny maps bake shadowed ground at roughly
// `0.15..0.35` and sunlit ground at or above `1.0`.
const Q3_HYBRID_BAKED_SUN_LO: f32     = 0.30;
const Q3_HYBRID_BAKED_SUN_HI: f32     = 0.75;

// Procedural caustics temporarily disabled until replaced with a higher-fidelity implementation.
const Q3_CAUSTICS_ENABLED: bool = false;

const Q3_META_ALLOW_FOLIAGE_BACKLIGHT: u32 = 1u << 3u;
const Q3_META_IS_DYNAMIC_MODEL: u32 = 1u << 4u;
const Q3_META_BAKED_METAL: u32 = 1u << 5u;
const Q3_META_SUBTLE_MICRO_DETAIL: u32 = 1u << 6u;

const Q3_SURF_NEUTRAL: u32 = 0u;
const Q3_SURF_STONE: u32   = 1u;
const Q3_SURF_METAL: u32   = 2u;
const Q3_SURF_WOOD: u32    = 3u;
const Q3_SURF_DIRT: u32    = 4u;
const Q3_SURF_CLOTH: u32   = 5u;
const Q3_SURF_FOLIAGE: u32 = 6u;
const Q3_SURF_SNOW: u32    = 7u;

const Q3_LAYER_ACTIVE: u32 = 1u << 0u;
const Q3_LAYER_RGB_VERTEX: u32 = 1u << 1u;
const Q3_LAYER_ALPHA_VERTEX: u32 = 1u << 2u;
const Q3_LAYER_ALPHA_ONE_MINUS_VERTEX: u32 = 1u << 3u;
const Q3_LAYER_POST_LIGHT: u32 = 1u << 4u;

const Q3_TCGEN_LIGHTMAP: u32 = 1u;
const Q3_TCGEN_ENVIRONMENT: u32 = 2u;

// GPU wave function codes (`gpu_wave_code` in `render/material.rs`; 0 = static / CPU-evaluated).
const Q3_WAVE_SIN: u32 = 1u;
const Q3_WAVE_TRIANGLE: u32 = 2u;
const Q3_WAVE_SQUARE: u32 = 3u;
const Q3_WAVE_SAWTOOTH: u32 = 4u;
const Q3_WAVE_INVERSE_SAWTOOTH: u32 = 5u;

const Q3_PI: f32 = 3.14159265359;
const TAU: f32 = 6.28318530718;

@if(BINDLESS) {
struct Q3EnhancedBindings {
    params: u32,               // 100
    layer0_texture: u32,       // 101
    layer0_sampler: u32,       // 102
    layer1_texture: u32,       // 103
    layer1_sampler: u32,       // 104
    layer2_texture: u32,       // 105
    layer2_sampler: u32,       // 106
    ceiling_texture: u32,      // 107
    deluxemap_texture: u32,    // 108
    height_texture: u32,       // 109
    global_scene_texture: u32, // 110
    detail_atlas_texture: u32, // 111
}

@group(constants::MATERIAL_BIND_GROUP) @binding(100)
var<storage> q3_indices: array<Q3EnhancedBindings>;
@group(constants::MATERIAL_BIND_GROUP) @binding(101)
var<storage> q3_array: array<Q3EnhancedUniform>;

var<private> q3_slot: u32 = 0u;
var<private> q3_data_idx: u32 = 0u;
}
@else {
@group(constants::MATERIAL_BIND_GROUP) @binding(100)
var<uniform> q3_uniform: Q3EnhancedUniform;
@group(constants::MATERIAL_BIND_GROUP) @binding(101)
var q3_layer0_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(102)
var q3_layer0_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(103)
var q3_layer1_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(104)
var q3_layer1_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(105)
var q3_layer2_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(106)
var q3_layer2_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(107)
var q3_ceiling_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(108)
var q3_deluxemap_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(109)
var q3_height_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(110)
var q3_global_scene_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(111)
var q3_detail_atlas_texture: texture_2d<f32>;
}

// Shared `64x1` `Rgba16Float` scene-global texture readers (#96). Always registered as 64x1 at
// startup via `register_q3_global_scene_texture`.
// Col 0: (night, overbright_bits, underwater_medium, fog_volume_count).
fn q3_scene_header0() -> vec4<f32> {
@if(BINDLESS)
    let scene_tex = bindless_textures_2d[q3_indices[q3_slot].global_scene_texture];
@else
    let scene_tex = q3_global_scene_texture;
    return textureLoad(scene_tex, vec2<i32>(0, 0), 0);
}

// Col 1: (water_surface_y_hi, water_surface_y_lo, water_surface_valid, wetness_scale).
fn q3_scene_header1() -> vec4<f32> {
@if(BINDLESS)
    let scene_tex = bindless_textures_2d[q3_indices[q3_slot].global_scene_texture];
@else
    let scene_tex = q3_global_scene_texture;
    return textureLoad(scene_tex, vec2<i32>(1, 0), 0);
}

// Cols 50..51: active SkyCeilingMap bounds `(origin_x, origin_z, inv_world_width, inv_world_depth)`
// encoded as double-f16 pairs (inv spans scaled by 4096.0) so `.egw` sky-ceiling recenters never
// rewrite per-material uniforms.
@if(!Q3_CLASSIC)
fn q3_scene_ceiling_bounds() -> vec4<f32> {
@if(BINDLESS)
    let scene_tex = bindless_textures_2d[q3_indices[q3_slot].global_scene_texture];
@else
    let scene_tex = q3_global_scene_texture;
    let c0 = textureLoad(scene_tex, vec2<i32>(50, 0), 0);
    let c1 = textureLoad(scene_tex, vec2<i32>(51, 0), 0);
    return vec4<f32>(
        c0.x + c0.y,
        c0.z + c0.w,
        (c1.x + c1.y) * (1.0 / 4096.0),
        (c1.z + c1.w) * (1.0 / 4096.0),
    );
}

// Unpacks localized BSP fog volume remaining texels (`t1`, `t3`, `t4`, `t5`) after coarse AABB
// rejection on pre-fetched `t0` (`mins_hi`) and `t2` (`maxs_hi`).
@if(Q3_FOG_VOLUMES)
fn q3_scene_fog_volume(base: i32, t0: vec4<f32>, t2: vec4<f32>) -> Q3FogVolume {
@if(BINDLESS)
    let scene_tex = bindless_textures_2d[q3_indices[q3_slot].global_scene_texture];
@else
    let scene_tex = q3_global_scene_texture;
    let t1 = textureLoad(scene_tex, vec2<i32>(base + 1, 0), 0);
    let t3 = textureLoad(scene_tex, vec2<i32>(base + 3, 0), 0);
    let t4 = textureLoad(scene_tex, vec2<i32>(base + 4, 0), 0);
    let t5 = textureLoad(scene_tex, vec2<i32>(base + 5, 0), 0);
    return Q3FogVolume(
        t0 + t1,
        vec4<f32>(t2.xyz + t3.xyz, t2.w),
        vec4<f32>(t4.xyz, t4.w + t3.w),
        t5,
    );
}

// Prepass / deferred view layout: globals live at binding 1 (`prepass_view_layout_*`), not at
// the forward pass's `mesh_view_bindings::globals` slot.
@if(PREPASS_PIPELINE)
@group(0) @binding(1) var<uniform> q3_prepass_globals: Globals;

// Stage clock: `globals.time` (or the material's frozen `runtime.x`) minus the `remapShader`
// `timeOffset` (`light_params.w`, #286).
fn q3_stage_time() -> f32 {
@if(BINDLESS)
    let q3 = &q3_array[q3_data_idx];
@else
    let q3 = &q3_uniform;
    var t = 0.0;
@if(PREPASS_PIPELINE)
    t = q3_prepass_globals.time;
@if(!PREPASS_PIPELINE)
    t = globals.time;
    return select(t, (*q3).runtime.x, (*q3).runtime.x >= 0.0) - (*q3).light_params.w;
}

// Entity `shaderRGBA` of the instance (`MeshTag`, stored bit-inverted so untagged meshes read
// opaque white; CPU mirror: `entity_color_from_mesh_tag`).
fn q3_entity_color(instance_index: u32) -> vec4<f32> {
@if(BINDLESS)
    let q3 = &q3_array[q3_data_idx];
@else
    let q3 = &q3_uniform;
    var c = vec4<f32>(1.0);
@if(VERTEX_OUTPUT_INSTANCE_INDEX)
    if (((*q3).stage_ext[0].modes.x
        | (*q3).stage_ext[1].modes.x
        | (*q3).stage_ext[2].modes.x
        | (*q3).stage_ext[3].modes.x)
        & Q3_EXT_ENTITY_MASK) != 0u
    {
        c = unpack4x8unorm(~mesh_functions::get_tag(instance_index));
    }
    return c;
}

struct Q3LightgridSample {
    ambient: vec4<f32>,
    directed: vec4<f32>,
    dir: vec4<f32>,
    grad: vec4<f32>,
};

// Loads per-instance directional lightgrid irradiance from the shared `64x64` `Rgba16Float` table
// bound at `deluxemap_texture` (`@binding(108)`) when `exp_lg_dir.w > 0.5` and the mesh carries a
// non-zero `MeshTag` slot (`1..1024`), falling back to the material's uniform fields (#97).
@if(!Q3_CLASSIC)
fn q3_load_lightgrid(instance_index: u32) -> Q3LightgridSample {
@if(BINDLESS)
    let q3 = &q3_array[q3_data_idx];
@else
    let q3 = &q3_uniform;
    var sample = Q3LightgridSample(
        (*q3).exp_lg_ambient,
        (*q3).exp_lg_directed,
        (*q3).exp_lg_dir,
        (*q3).exp_lg_grad,
    );
@if(VERTEX_OUTPUT_INSTANCE_INDEX) {
    if (*q3).exp_lg_dir.w > 0.5 && ((*q3).exp_info.w & Q3_DELUXE_ACTIVE) == 0u {
        let slot = mesh_functions::get_tag(instance_index);
        if slot > 0u && slot < 1024u {
@if(BINDLESS)
            let lg_tex = bindless_textures_2d[q3_indices[q3_slot].deluxemap_texture];
@else
            let lg_tex = q3_deluxemap_texture;
            let dims = textureDimensions(lg_tex);
            if dims.x >= 64u && dims.y >= 64u {
                let col = i32((slot & 15u) * 4u);
                let row = i32(slot >> 4u);
                sample.ambient = textureLoad(lg_tex, vec2<i32>(col, row), 0);
                sample.directed = textureLoad(lg_tex, vec2<i32>(col + 1, row), 0);
                sample.dir = textureLoad(lg_tex, vec2<i32>(col + 2, row), 0);
                sample.grad = textureLoad(lg_tex, vec2<i32>(col + 3, row), 0);
            }
        }
    }
}
    return sample;
}

// Shared with the GPU character shader via register_mdm_skinned_shader.
//#BEGIN_CHARACTER_SHADING
// When a standing player spans only 1/16 to 1/48 of the view height, a few
// shadow-facing triangles can dominate the uniform. Ease the darkest normals
// toward the spherical mean of clamped Lambert (1/4). Only the map's directed
// light contributes, so unlit cells stay dark and the skin supplies the colour.
@if(!PREPASS_PIPELINE || DEFERRED_PREPASS)
fn q3_character_ndl(ndl: f32, inv_clip_w: f32) -> f32 {
    // Project a 72-unit player into a viewport spanning two NDC units. Zoom
    // increases the projection scale and restores near-field shading.
    let height = 36.0 * abs(view.clip_from_view[1][1]) * inv_clip_w;
    let small = 1.0 - smoothstep(1.0 / 48.0, 1.0 / 16.0, height);
    return max(ndl, 0.25 * small);
}

fn q3_aerial_perspective(
    color: vec4<f32>,
    to_frag: vec3<f32>,
    dist: f32,
    strength: f32,
    sky_tint: vec3<f32>,
    sun_dir: vec4<f32>,
) -> vec4<f32> {
    let aerial_s = clamp(strength, 0.0, 1.0);
    // Keep the foreground clear and blend in sky haze beyond 420 units.
    if dist > 420.0 && aerial_s > 0.001 {
        let view_ray = to_frag / dist;
        let alt_falloff = clamp(1.0 - max(to_frag.y, 0.0) * 0.00028, 0.48, 1.0);
        let haze_k = 0.00018 * aerial_s * alt_falloff;
        let haze = clamp(1.0 - exp(-max(dist - 420.0, 0.0) * haze_k), 0.0, 0.52);
        var atmo_col = mix(
            vec3<f32>(0.18, 0.25, 0.36),
            clamp(sky_tint * 0.95, vec3<f32>(0.06), vec3<f32>(0.40)),
            0.50,
        );
        if sun_dir.w > 0.5 {
            let sun_align = max(dot(view_ray, sun_dir.xyz), 0.0);
            let mie = pow(sun_align, 8.0) * 0.22 + pow(sun_align, 36.0) * 0.28;
            atmo_col += vec3<f32>(1.0, 0.90, 0.74) * mie * 0.26;
        }
        return vec4<f32>(mix(color.rgb, atmo_col, haze), color.a);
    }
    return color;
}

// NaN-safe normalization for untrusted/degenerate geometry vectors (#346).
fn q3_safe_normalize(v: vec3<f32>, fallback: vec3<f32>) -> vec3<f32> {
    let len_sq = dot(v, v);
    if !(len_sq > 1e-8) {
        return fallback;
    }
    return v * inverseSqrt(len_sq);
}

// Fast branchless sRGB transfer approximations (zero `pow()` calls; < 0.0017 max error on [0, 1]
// with an exact-inverse C1 square-root extension for HDR values > 1.0 so global fog never pops
// on bright emissives).
fn q3_srgb_encode_fast(c: vec3<f32>) -> vec3<f32> {
    let x = max(c, vec3<f32>(0.0));
    let s1 = sqrt(x);
    let s2 = sqrt(s1);
    let s3 = sqrt(s2);
    let mid = 0.662002687 * s1 + 0.684122060 * s2 - 0.323583601 * s3 - 0.0225411470 * x;
    let hi = vec3<f32>(1.0) + (s1 - vec3<f32>(1.0)) * (1.055 / 1.2);
    let curve = select(mid, hi, x > vec3<f32>(1.0));
    return select(curve, x * 12.92, x <= vec3<f32>(0.0031308));
}

fn q3_srgb_decode_fast(c: vec3<f32>) -> vec3<f32> {
    let y = max(c, vec3<f32>(0.0));
    let mid = y * (y * (y * 0.305306011 + vec3<f32>(0.682171111)) + vec3<f32>(0.012522878));
    let u = vec3<f32>(1.0) + (y - vec3<f32>(1.0)) * (1.2 / 1.055);
    let hi = u * u;
    let curve = select(mid, hi, y > vec3<f32>(1.0));
    return select(curve, y / 12.92, y <= vec3<f32>(0.04045));
}

// ET `R_CreateFogImage` texel (16x16; S = distance, T = depth), as an alpha in [0, 1].
fn q3_fog_texel(x: i32, y: i32) -> f32 {
    if x <= 0 {
        return 0.0;
    }
    if x >= 15 {
        return 1.0;
    }
    let a = floor(270.0 * (f32(x) / 16.0) * (f32(y) / 16.0));
    return min(a, 255.0) / 255.0;
}

// `tr.fogImage` lookup (`GL_LINEAR`, `GL_CLAMP_TO_EDGE`; CPU mirror: `fog_image_alpha`).
fn q3_fog_image(st: vec2<f32>) -> f32 {
    let p = st * 16.0 - vec2<f32>(0.5);
    let i = floor(p);
    let f = p - i;
    let x0 = clamp(i32(i.x), 0, 15);
    let x1 = clamp(i32(i.x) + 1, 0, 15);
    let y0 = clamp(i32(i.y), 0, 15);
    let y1 = clamp(i32(i.y) + 1, 0, 15);
    let a = mix(q3_fog_texel(x0, y0), q3_fog_texel(x1, y0), f.x);
    let b = mix(q3_fog_texel(x0, y1), q3_fog_texel(x1, y1), f.x);
    return mix(a, b, f.y);
}

// Global display-space fog opacity in [0, 1] using view-forward Z depth
// (`dot(world_pos - eye, view_forward)`), matching stock ET:Legacy `RB_CalcFogTexCoords` +
// `R_CreateFogImage` (16x16 table at `t = 1.0` for global BSP `fogParms` / `start <= 0` linear
// fog) and OpenGL `GL_LINEAR` / `GL_EXP` forward-Z fog (`fogvars`, `CS_FOGVARS`, underwater fog).
// CPU mirror: `global_fog_alpha` in `render/fog.rs`.
@if(!PREPASS_PIPELINE && DISTANCE_FOG)
fn q3_global_fog_alpha(
    world_pos: vec3<f32>,
    water_surface_y: f32,
    clip_at_surface: bool,
) -> vec3<f32> {
    if fog.mode == 0u || fog.base_color.a <= 0.0 {
        return vec3<f32>(0.0);
    }
    let view_forward = -q3_safe_normalize(
        view.world_from_view[2].xyz,
        vec3<f32>(0.0, 0.0, -1.0),
    );
    var forward_z = max(dot(world_pos - view.world_position, view_forward), 0.0);
    if clip_at_surface {
        let dy = world_pos.y - view.world_position.y;
        if world_pos.y > water_surface_y && dy > 1e-3 {
            let t_water = clamp((water_surface_y - view.world_position.y) / dy, 0.0, 1.0);
            forward_z *= t_water;
        }
    }
    if fog.mode == 1u {
        let span = max(fog.be.y - fog.be.x, 1e-4);
        let s = (forward_z - fog.be.x) / span;
        let raw = select(
            clamp(s, 0.0, 1.0),
            q3_fog_image(vec2<f32>(s, 1.0)),
            fog.be.x <= 0.0,
        );
        return vec3<f32>(clamp(fog.base_color.a * raw, 0.0, 1.0));
    }
    if fog.mode == 2u {
        let raw = 1.0 - exp(-forward_z * max(fog.be.x, 0.0));
        return vec3<f32>(clamp(fog.base_color.a * raw, 0.0, 1.0));
    }
    if fog.mode == 3u {
        let d = forward_z * max(fog.be.x, 0.0);
        let raw = 1.0 - exp(-(d * d));
        return vec3<f32>(clamp(fog.base_color.a * raw, 0.0, 1.0));
    }
    if fog.mode == 4u {
        let ext = vec3<f32>(1.0) - exp(-forward_z * max(fog.be, vec3<f32>(0.0)));
        return clamp(ext * fog.base_color.a, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    return vec3<f32>(0.0);
}

//#END_CHARACTER_SHADING

// ET:Legacy `RB_CalcFogTexCoords` + `RB_FogPass` for the fog volume containing `pos_et`:
// rgb = fog colour, a = blend alpha (0 outside every volume, or while the viewer is inside the
// volume: the camera fog of `render/fog.rs` covers that case). CPU mirror: `brush_fog`.
@if(Q3_FOG_VOLUMES)
fn q3_brush_fog(
    count: u32,
    pos_et: vec3<f32>,
    eye_et: vec3<f32>,
    forward_et: vec3<f32>,
) -> vec4<f32> {
@if(BINDLESS)
    let scene_tex = bindless_textures_2d[q3_indices[q3_slot].global_scene_texture];
@else
    let scene_tex = q3_global_scene_texture;
    let n = min(count, 8u);
    for (var i = 0u; i < n; i++) {
        let base = 2 + i32(i) * 6;
        let t0 = textureLoad(scene_tex, vec2<i32>(base, 0), 0);
        let t2 = textureLoad(scene_tex, vec2<i32>(base + 2, 0), 0);
        // Coarse AABB reject on f16 high parts (+-33u covers max f16 half-ULP + 1u margin)
        // before loading t1/t3/t4/t5.
        if any(pos_et < t0.xyz - vec3<f32>(33.0)) || any(pos_et > t2.xyz + vec3<f32>(33.0)) {
            continue;
        }
        let v = q3_scene_fog_volume(base, t0, t2);
        if any(pos_et < v.mins.xyz - vec3<f32>(1.0)) || any(pos_et > v.maxs.xyz + vec3<f32>(1.0)) {
            continue;
        }
        if all(eye_et >= v.mins.xyz) && all(eye_et <= v.maxs.xyz) {
            return vec4<f32>(0.0);
        }
        let tc_scale = v.mins.w;
        let s = dot(pos_et - eye_et, forward_et) * tc_scale;
        var t = 0.0;
        var eye_t = 1.0;
        if v.maxs.w > 0.5 {
            t = (v.surface.w - dot(pos_et, v.surface.xyz)) * tc_scale;
            eye_t = (v.surface.w - dot(eye_et, v.surface.xyz)) * tc_scale;
        }
        if eye_t >= 0.0 {
            t += eye_t;
        }
        return vec4<f32>(v.color.rgb, q3_fog_image(vec2<f32>(s, t)));
    }
    return vec4<f32>(0.0);
}

// Bevy Y-up -> id Tech 3 Z-up (inverse of `et_to_bevy_pos`: (x, y, z) -> (x, z, -y)).
fn q3_bevy_to_et(v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(v.x, -v.z, v.y);
}

// ET:Legacy `RB_CalcEnvironmentTexCoords` for world surfaces
// (CPU reference: `etgold_shader::eval::environment_tex_coord`).
fn q3_environment_uv(world_position: vec3<f32>, world_normal: vec3<f32>) -> vec2<f32> {
    let p = q3_bevy_to_et(world_position);
    let n = q3_safe_normalize(q3_bevy_to_et(world_normal), vec3<f32>(0.0, 0.0, 1.0));
    let eye = q3_bevy_to_et(view.world_position);
    let viewer = q3_safe_normalize(eye - p, vec3<f32>(1.0, 0.0, 0.0));
    let d2 = 2.0 * dot(n, viewer);
    let reflected = n * d2 - viewer;
    return vec2<f32>(0.5 + reflected.y * 0.5, 0.5 - reflected.z * 0.5);
}

// sRGB transfer functions: ET blends and modulates in display (gamma) space, Bevy in linear.
fn q3_srgb_encode(c: vec3<f32>) -> vec3<f32> {
    let x = max(c, vec3<f32>(0.0));
    let hi = 1.055 * pow(x, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055);
    return select(hi, x * 12.92, x <= vec3<f32>(0.0031308));
}

fn q3_srgb_decode(c: vec3<f32>) -> vec3<f32> {
    let x = max(c, vec3<f32>(0.0));
    let hi = pow((x + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    return select(hi, x / 12.92, x <= vec3<f32>(0.04045));
}

// GL blend factor weight (codes from `etgold_shader::eval::blend_factor_code`).
@if(Q3_MULTI_LAYER)
fn q3_blend_factor(code: u32, src: vec4<f32>, dst: vec4<f32>) -> vec4<f32> {
    switch code {
        case 0u: { return vec4<f32>(0.0); }
        case 1u: { return vec4<f32>(1.0); }
        case 2u: { return src; }
        case 3u: { return vec4<f32>(1.0) - src; }
        case 4u: { return dst; }
        case 5u: { return vec4<f32>(1.0) - dst; }
        case 6u: { return vec4<f32>(src.a); }
        case 7u: { return vec4<f32>(1.0 - src.a); }
        case 8u: { return vec4<f32>(dst.a); }
        case 9u: { return vec4<f32>(1.0 - dst.a); }
        case 10u: {
            let f = min(src.a, 1.0 - dst.a);
            return vec4<f32>(f, f, f, 1.0);
        }
        default: { return vec4<f32>(1.0); }
    }
}

// `tcGen vector`: world-space projection onto the stage's S / T axes.
fn q3_tcgen_vector(ext: Q3StageExt, pos_et: vec3<f32>) -> vec2<f32> {
    return vec2<f32>(dot(pos_et, ext.tc_vec_s.xyz), dot(pos_et, ext.tc_vec_t.xyz));
}

// ET `RB_CalcStretchTexCoords`: scale by `1 / wave` about the texture centre.
fn q3_stretch_uv(ext: Q3StageExt, uv: vec2<f32>, time_sec: f32) -> vec2<f32> {
    if (ext.modes.x & Q3_EXT_STRETCH) == 0u {
        return uv;
    }
    var w = ext.tc_stretch.x;
    if ext.modes.y != 0u {
        w = q3_wave_raw(ext.modes.y, ext.tc_stretch, time_sec);
    }
    if abs(w) < 1e-4 {
        return uv;
    }
    let p = 1.0 / w;
    return (uv - vec2<f32>(0.5)) * p + vec2<f32>(0.5);
}

@if(Q3_MULTI_LAYER)
fn q3_layer_uv(
    layer: Q3StageLayer,
    ext: Q3StageExt,
    uv0: vec2<f32>,
    uv_lm: vec2<f32>,
    env_uv: vec2<f32>,
    pos_et: vec3<f32>,
    time_sec: f32,
) -> vec2<f32> {
    var uv = uv0;
    if layer.modes.w == Q3_TCGEN_LIGHTMAP {
        uv = uv_lm;
    } else if layer.modes.w == Q3_TCGEN_ENVIRONMENT {
        uv = env_uv;
    }
    if (ext.modes.x & Q3_EXT_TCGEN_VECTOR) != 0u {
        uv = q3_tcgen_vector(ext, pos_et);
    }
    uv = vec2<f32>(dot(layer.tc_matrix.xy, uv), dot(layer.tc_matrix.zw, uv)) + layer.tc_offset.xy;
    uv = q3_stretch_uv(ext, uv, time_sec);

    let angle = layer.tc_anim.x * time_sec;
    if abs(angle) > 1e-6 {
        let c = cos(angle);
        let s = sin(angle);
        let centered = uv - vec2<f32>(0.5, 0.5);
        uv = vec2<f32>(centered.x * c - centered.y * s, centered.x * s + centered.y * c)
            + vec2<f32>(0.5, 0.5);
    }

    uv += layer.tc_offset.zw * time_sec;

    if abs(layer.tc_anim.y) > 1e-6 {
        let now = (layer.tc_anim.w + time_sec * layer.tc_anim.z) * TAU;
        uv.x += sin((uv.y * 2.0) * TAU + now) * layer.tc_anim.y;
        uv.y += sin((uv.x * 2.0) * TAU + now * 1.13) * layer.tc_anim.y;
    }
    if (ext.modes.x & Q3_EXT_CLAMPMAP) != 0u {
        uv = clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0));
    }
    return uv;
}

// id Tech 3 `waveForm_t`, clamped to [0, 1] like `RB_CalcWaveColor` (CPU reference:
// `etgold_shader::WaveForm::evaluate` / `gpu_wave_reference` in `render/material.rs`).
fn q3_wave(func: u32, wave: vec4<f32>, time_sec: f32) -> f32 {
    let raw = wave.z + time_sec * wave.w;
    let t = raw - floor(raw);
    var v = 0.0;
    switch func {
        case Q3_WAVE_SIN: {
            v = sin(t * TAU);
        }
        case Q3_WAVE_TRIANGLE: {
            if t < 0.25 {
                v = 4.0 * t;
            } else if t < 0.75 {
                v = 2.0 - 4.0 * t;
            } else {
                v = 4.0 * t - 4.0;
            }
        }
        case Q3_WAVE_SQUARE: {
            v = select(-1.0, 1.0, t < 0.5);
        }
        case Q3_WAVE_SAWTOOTH: {
            v = t;
        }
        case Q3_WAVE_INVERSE_SAWTOOTH: {
            v = 1.0 - t;
        }
        default: {
            return 1.0;
        }
    }
    return clamp(wave.x + wave.y * v, 0.0, 1.0);
}

// Unclamped `EvalWaveForm` (`tcMod stretch`).
fn q3_wave_raw(func: u32, wave: vec4<f32>, time_sec: f32) -> f32 {
    let raw = wave.z + time_sec * wave.w;
    let t = raw - floor(raw);
    var v = 0.0;
    switch func {
        case Q3_WAVE_SIN: {
            v = sin(t * TAU);
        }
        case Q3_WAVE_TRIANGLE: {
            if t < 0.25 {
                v = 4.0 * t;
            } else if t < 0.75 {
                v = 2.0 - 4.0 * t;
            } else {
                v = 4.0 * t - 4.0;
            }
        }
        case Q3_WAVE_SQUARE: {
            v = select(-1.0, 1.0, t < 0.5);
        }
        case Q3_WAVE_SAWTOOTH: {
            v = t;
        }
        case Q3_WAVE_INVERSE_SAWTOOTH: {
            v = 1.0 - t;
        }
        default: {
            v = 0.0;
        }
    }
    return wave.x + wave.y * v;
}

// Per-fragment `rgbGen` / `alphaGen` modes of a stage (CPU reference:
// `etgold_shader::eval::evaluate_rgb_gen_with` / `evaluate_alpha_gen_with`): multiplies the
// stage colour by `rgbGen oneMinusVertex` and `alphaGen lightingSpecular|portal|normalzfade`.
fn q3_ext_gen(
    ext: Q3StageExt,
    c_in: vec4<f32>,
    vcol: vec4<f32>,
    pos_et: vec3<f32>,
    n_et: vec3<f32>,
    ent: vec4<f32>,
) -> vec4<f32> {
    var c = c_in;
    let f = ext.modes.x;
    if (f & Q3_EXT_RGB_ONE_MINUS_VERTEX) != 0u {
        // ET inverts the gamma-space vertex colour.
        let inv = vec3<f32>(1.0) - q3_srgb_encode(min(vcol.rgb, vec3<f32>(1.0)));
        c = vec4<f32>(c.rgb * q3_srgb_decode(inv), c.a);
    }
    // `rgbGen` / `alphaGen entity`: the entity's display-space `shaderRGBA` (#278).
    if (f & Q3_EXT_RGB_ENTITY) != 0u {
        c = vec4<f32>(c.rgb * q3_srgb_decode(ent.rgb), c.a);
    }
    if (f & Q3_EXT_RGB_ONE_MINUS_ENTITY) != 0u {
        c = vec4<f32>(c.rgb * q3_srgb_decode(vec3<f32>(1.0) - ent.rgb), c.a);
    }
    if (f & Q3_EXT_ALPHA_ENTITY) != 0u {
        c.a *= ent.a;
    }
    if (f & Q3_EXT_ALPHA_ONE_MINUS_ENTITY) != 0u {
        c.a *= 1.0 - ent.a;
    }
    if (f & (Q3_EXT_ALPHA_SPECULAR | Q3_EXT_ALPHA_PORTAL | Q3_EXT_ALPHA_NORMALZFADE)) == 0u {
        return c;
    }
    let eye = q3_bevy_to_et(view.world_position);
    let n_unit = q3_safe_normalize(n_et, vec3<f32>(0.0, 0.0, 1.0));
    if (f & Q3_EXT_ALPHA_SPECULAR) != 0u {
        // `RB_CalcSpecularAlpha` with its fixed light origin.
        let light_dir = q3_safe_normalize(
            vec3<f32>(-960.0, 1980.0, 96.0) - pos_et,
            vec3<f32>(0.0, 0.0, 1.0),
        );
        let reflected = n_unit * (2.0 * dot(n_unit, light_dir)) - light_dir;
        let viewer = eye - pos_et;
        let l = dot(reflected, viewer) / max(length(viewer), 1e-4);
        c.a *= select(min(l * l * l * l, 1.0), 0.0, l < 0.0);
    }
    if (f & Q3_EXT_ALPHA_PORTAL) != 0u && ext.gen_params.x > 0.0 {
        c.a *= clamp(length(pos_et - eye) / ext.gen_params.x, 0.0, 1.0);
    }
    if (f & Q3_EXT_ALPHA_NORMALZFADE) != 0u {
        let d = n_unit.z;
        let lowest = ext.gen_params.z;
        let highest = ext.gen_params.w;
        let half_range = (highest - lowest) * 0.5;
        var a = 0.0;
        if d > lowest && d < highest && half_range > 0.0 {
            if d < lowest + half_range {
                a = ext.gen_params.y * ((d - lowest) / half_range);
            } else {
                a = ext.gen_params.y * (1.0 - (d - lowest - half_range) / half_range);
            }
        }
        c.a *= clamp(a, 0.0, 1.0);
    }
    return c;
}

// Stage `rgbGen` / `alphaGen` multiplier: CPU-baked constant terms, GPU-evaluated waves.
fn q3_wave_color(
    static_color: vec4<f32>,
    funcs: u32,
    rgb_wave: vec4<f32>,
    alpha_wave: vec4<f32>,
    time_sec: f32,
) -> vec4<f32> {
    var c = static_color;
    let rgb_func = funcs & 0xFu;
    if rgb_func != 0u {
        c = vec4<f32>(vec3<f32>(q3_wave(rgb_func, rgb_wave, time_sec)), c.a);
    }
    let alpha_func = (funcs >> 4u) & 0xFu;
    if alpha_func != 0u {
        c.a = q3_wave(alpha_func, alpha_wave, time_sec);
    }
    return c;
}

@if(Q3_MULTI_LAYER)
fn q3_layer_color(index: u32, time_sec: f32) -> vec4<f32> {
@if(BINDLESS)
    let q3 = &q3_array[q3_data_idx];
@else
    let q3 = &q3_uniform;
    var c = (*q3).layers[index].color;
    let funcs = (*q3).wave_funcs[index + 1u];
    if funcs != 0u {
        c = q3_wave_color(
            c,
            funcs,
            (*q3).rgb_waves[index + 1u],
            (*q3).alpha_waves[index + 1u],
            time_sec,
        );
    }
    return c;
}

@if(Q3_MULTI_LAYER)
fn q3_layer_src(
    layer: Q3StageLayer,
    ext: Q3StageExt,
    texel: vec4<f32>,
    vcol: vec4<f32>,
    color: vec4<f32>,
    pos_et: vec3<f32>,
    n_et: vec3<f32>,
    ent: vec4<f32>,
) -> vec4<f32> {
    var c = q3_ext_gen(ext, texel * color, vcol, pos_et, n_et, ent);
    let f = layer.modes.z;
    if (f & Q3_LAYER_RGB_VERTEX) != 0u {
        c = vec4<f32>(c.rgb * min(vcol.rgb, vec3<f32>(1.0)), c.a);
    }
    if (f & Q3_LAYER_ALPHA_VERTEX) != 0u {
        c.a *= vcol.a;
    }
    if (f & Q3_LAYER_ALPHA_ONE_MINUS_VERTEX) != 0u {
        c.a *= 1.0 - vcol.a;
    }
    return c;
}

// Composites one active layer. Albedo layers blend in ET's display (gamma) space: the running
// composite is encoded once before the first albedo layer and stays encoded across layers
// (`*in_gamma`); the caller decodes it once afterwards (was: encode/decode per layer).
// Plain additive post-light layers accumulate after lighting in linear space (`post_light`);
// `Q3_EXT_POST_BLEND` layers are blended against the lit colour later (`q3_post_blend_gamma`).
// `composite.a` tracks the framebuffer alpha (`GL_DST_ALPHA` factors); `layer_coverage` tracks
// opaque/alpha-blended overlay coverage for additive-base surfaces (`Q3_FLAG_LAYER_COVERAGE`).
@if(Q3_MULTI_LAYER)
fn q3_apply_layer(
    layer: Q3StageLayer,
    ext: Q3StageExt,
    src: vec4<f32>,
    composite: ptr<function, vec4<f32>>,
    in_gamma: ptr<function, bool>,
    post_light: ptr<function, vec3<f32>>,
    layer_coverage: ptr<function, f32>,
) {
    if (ext.modes.x & Q3_EXT_POST_BLEND) != 0u {
        return;
    }
    if (layer.modes.z & Q3_LAYER_POST_LIGHT) != 0u {
        var dst = *composite;
        // Only GL_DST_COLOR / GL_ONE_MINUS_DST_COLOR read the destination colour.
        if (*in_gamma) && (layer.modes.x == 4u || layer.modes.x == 5u) {
            dst = vec4<f32>(q3_srgb_decode(dst.rgb), dst.a);
        }
        *post_light += (src * q3_blend_factor(layer.modes.x, src, dst)).rgb;
        return;
    }
    if layer.modes.y == 7u {
        *layer_coverage = 1.0 - (1.0 - *layer_coverage) * (1.0 - clamp(src.a, 0.0, 1.0));
    } else if layer.modes.y == 6u {
        *layer_coverage = 1.0 - (1.0 - *layer_coverage) * clamp(src.a, 0.0, 1.0);
    } else if layer.modes.y == 0u {
        *layer_coverage = 1.0;
    }
    if !(*in_gamma) {
        *composite = vec4<f32>(q3_srgb_encode((*composite).rgb), (*composite).a);
        *in_gamma = true;
    }
    let dst_g = *composite;
    let src_g = vec4<f32>(q3_srgb_encode(src.rgb), src.a);
    let fs_g = q3_blend_factor(layer.modes.x, src_g, dst_g);
    let fd_g = q3_blend_factor(layer.modes.y, src_g, dst_g);
    *composite = clamp(src_g * fs_g + dst_g * fd_g, vec4<f32>(0.0), vec4<f32>(1.0));
}

// Ordered post-light layers (`Q3_EXT_POST_BLEND`) blended with their full `(src, dst)` GL
// factors against the lit colour `dst_g` in ET gamma space (e.g. `GL_ONE GL_ONE_MINUS_SRC_COLOR`
// screen blends or alpha-blended decals drawn after `$lightmap`).
@if(Q3_MULTI_LAYER)
fn q3_post_blend_gamma(dst_in: vec3<f32>, srcs: array<vec4<f32>, 3>) -> vec3<f32> {
@if(BINDLESS)
    let q3 = &q3_array[q3_data_idx];
@else
    let q3 = &q3_uniform;
    var dst_g = vec4<f32>(clamp(dst_in, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
    for (var i = 0u; i < 3u; i++) {
        let layer = (*q3).layers[i];
        if (layer.modes.z & Q3_LAYER_ACTIVE) == 0u
            || ((*q3).stage_ext[i + 1u].modes.x & Q3_EXT_POST_BLEND) == 0u
        {
            continue;
        }
        let src_g = vec4<f32>(q3_srgb_encode(srcs[i].rgb), srcs[i].a);
        let fs = q3_blend_factor(layer.modes.x, src_g, dst_g);
        let fd = q3_blend_factor(layer.modes.y, src_g, dst_g);
        dst_g = clamp(src_g * fs + dst_g * fd, vec4<f32>(0.0), vec4<f32>(1.0));
    }
    return dst_g.rgb;
}

@if(Q3_MULTI_LAYER)
fn q3_has_post_blend() -> bool {
@if(BINDLESS)
    let q3 = &q3_array[q3_data_idx];
@else
    let q3 = &q3_uniform;
    return (((*q3).stage_ext[1].modes.x | (*q3).stage_ext[2].modes.x | (*q3).stage_ext[3].modes.x)
        & Q3_EXT_POST_BLEND) != 0u;
}

// [`q3_post_blend_gamma`] for a linear lit colour where ET's unit light is `unit`.
@if(Q3_MULTI_LAYER)
fn q3_post_blend_linear(lit: vec3<f32>, unit: f32, srcs: array<vec4<f32>, 3>) -> vec3<f32> {
    let u = max(unit, 1e-4);
    let dst_g = q3_srgb_encode(lit / u);
    return q3_srgb_decode(q3_post_blend_gamma(dst_g, srcs)) * u;
}

// `r_gamma` / `r_intensity` for SDR cameras (#208). Bevy applies `ColorGrading` only in its HDR
// tonemapping post pass (`TonemappingNode` skips non-HDR views), so Classic grades in-shader with
// the exact formula of `bevy_core_pipeline::tonemapping::sectional_color_grading`. Multiply
// (filter) blends receive the gamma curve only: `grade(dst * src) == grade(dst) * src^(1/gamma)`.
fn q3_sdr_grade(in_rgb: vec3<f32>, apply_exposure: bool) -> vec3<f32> {
    let cg = view.color_grading;
    var color = max(in_rgb, vec3<f32>(0.0));
    let level = (color.r + color.g + color.b) / 3.0;
    var levels = vec3<f32>(0.0);
    let midtone_range = cg.midtone_range;
    if level < midtone_range.x - 0.1 {
        levels.x = 1.0;
    } else if level < midtone_range.x + 0.1 {
        levels.y = ((level - midtone_range.x) * 5.0) + 0.5;
        levels.x = 1.0 - levels.y;
    } else if level < midtone_range.y - 0.1 {
        levels.y = 1.0;
    } else if level < midtone_range.y + 0.1 {
        levels.z = ((level - midtone_range.y) * 5.0) + 0.5;
        levels.y = 1.0 - levels.z;
    } else {
        levels.z = 1.0;
    }
    let contrast = dot(levels, cg.contrast);
    let saturation = dot(levels, cg.saturation);
    let gamma = dot(levels, cg.gamma);
    let gain = dot(levels, cg.gain);
    let lift = dot(levels, cg.lift);
    let luma = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
    color = luma + saturation * (color - luma);
    color = 0.5 + (color - 0.5) * contrast;
    let cdl = color * gain + lift;
    let safe_gamma = max(gamma, 1e-4);
    color = pow(abs(cdl), vec3<f32>(1.0 / safe_gamma)) * sign(cdl);
    if apply_exposure {
        color = color * exp2(cg.exposure);
    }
    return max(color, vec3<f32>(0.0));
}

// Grades the final fragment colour. Bevy premultiplies `Add` / `Multiply` output by alpha in
// `main_pass_post_lighting_processing`; grade the straight colour and re-premultiply. Exact for
// opaque, alpha-tested and multiply surfaces; additive / alpha blends are graded per fragment
// (the HDR post pass graded the blended framebuffer).
// Evaluates clustered dynamic PointLights (muzzle flashes, explosions, flamethrowers, dynamite,
// scripted `CS_DLIGHTS`) for Classic (`Q3_FLAG_ET_GAMMA_LIGHT`) baked-light world surfaces, where
// full PBR lighting is bypassed to keep stock gamma-space `texture * lightmap` fidelity.
@if(!PREPASS_PIPELINE)
fn q3_classic_point_lights(
    world_pos: vec4<f32>,
    world_normal: vec3<f32>,
    frag_xy: vec2<f32>,
    is_orthographic: bool,
) -> vec3<f32> {
    let view_z = dot(vec4<f32>(
        view.view_from_world[0].z,
        view.view_from_world[1].z,
        view.view_from_world[2].z,
        view.view_from_world[3].z,
    ), world_pos);
    let cluster_index = clustering::view_fragment_cluster_index(frag_xy, view_z, is_orthographic);
    let ranges = clustering::unpack_clusterable_object_index_ranges(cluster_index);
    let n = q3_safe_normalize(world_normal, vec3<f32>(0.0, 1.0, 0.0));
    var total = vec3<f32>(0.0);
    for (
        var i: u32 = ranges.first_point_light_index_offset;
        i < ranges.first_spot_light_index_offset;
        i = i + 1u
    ) {
        let light_id = clustering::get_clusterable_object_id(i);
        let light = clustered_lights.data[light_id];
        if (light.flags & POINT_LIGHT_FLAGS_AFFECTS_LIGHTMAPPED_MESH_DIFFUSE_BIT) == 0u {
            continue;
        }
        let to_light = light.position_radius.xyz - world_pos.xyz;
        let dist_sq = dot(to_light, to_light);
        let range_factor = dist_sq * light.color_inverse_square_range.w;
        if range_factor >= 1.0 {
            continue;
        }
        let smooth_falloff = saturate(1.0 - range_factor * range_factor);
        let atten = (smooth_falloff * smooth_falloff) / max(dist_sq, 0.0001);
        let l_dir = to_light * inverseSqrt(max(dist_sq, 1e-6));
        let ndotl = max(dot(n, l_dir), 0.0);
        total += light.color_inverse_square_range.rgb * (atten * ndotl / Q3_PI);
    }
    return total * view.exposure;
}

fn q3_apply_sdr_grading(color: vec4<f32>, straight_alpha: f32, material_flags: u32) -> vec4<f32> {
    let mode = material_flags & pbr_types::STANDARD_MATERIAL_FLAGS_ALPHA_MODE_RESERVED_BITS;
    let multiply = mode == pbr_types::STANDARD_MATERIAL_FLAGS_ALPHA_MODE_MULTIPLY;
    if multiply || mode == pbr_types::STANDARD_MATERIAL_FLAGS_ALPHA_MODE_ADD {
        if straight_alpha <= 0.0 {
            return color;
        }
        let straight = color.rgb / straight_alpha;
        return vec4<f32>(q3_sdr_grade(straight, !multiply) * straight_alpha, color.a);
    }
    return vec4<f32>(q3_sdr_grade(color.rgb, true), color.a);
}

fn apply_q3_tcmod(uv_in: vec2<f32>, time_sec: f32) -> vec2<f32> {
@if(BINDLESS)
    let q3 = &q3_array[q3_data_idx];
@else
    let q3 = &q3_uniform;
    var uv = vec2<f32>(dot((*q3).base_tc_matrix.xy, uv_in), dot((*q3).base_tc_matrix.zw, uv_in))
        * (*q3).tc_mod_b.zw
        + (*q3).base_tc_offset.xy;
    uv = q3_stretch_uv((*q3).stage_ext[0], uv, time_sec);

    let rot_speed = (*q3).tc_mod_a.z;
    if abs(rot_speed) > 1e-6 {
        let angle = rot_speed * time_sec;
        let c = cos(angle);
        let s = sin(angle);
        let centered = uv - vec2<f32>(0.5, 0.5);
        uv = vec2<f32>(
            centered.x * c - centered.y * s,
            centered.x * s + centered.y * c,
        ) + vec2<f32>(0.5, 0.5);
    }

    uv += (*q3).tc_mod_a.xy * time_sec;

    if ((*q3).flags & Q3_FLAG_HAS_TC_TURB) != 0u {
        let amp = (*q3).tc_mod_a.w;
        let freq = (*q3).tc_mod_b.x;
        let phase = (*q3).tc_mod_b.y;
        let now = (phase + time_sec * freq) * TAU;
        uv.x += sin((uv.y * 2.0) * TAU + now) * amp;
        uv.y += sin((uv.x * 2.0) * TAU + now * 1.13) * amp;
    }
    if ((*q3).stage_ext[0].modes.x & Q3_EXT_CLAMPMAP) != 0u {
        uv = clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0));
    }

    return uv;
}

// Multi-octave wind-wave spectrum for organic, non-tiling water normals, wave height, and crest
// sharpness (with distance-based anti-aliasing to prevent horizon shimmer).
@if(Q3_WATER)
struct Q3WaterWaveSample {
    slope: vec2<f32>,
    height: f32,
    crest: f32,
    // Open-sea whitecap density on the tallest crests inside gusty wind patches.
    whitecap: f32,
};

// Precomputed `(cos(angle), sin(angle))` pairs for `sample_water_waves` octaves, warp phase
// directions (`i * 2.39`), and close-range capillary detail trains (avoids 34 trig ops/pixel).
@if(Q3_WATER)
const Q3_WATER_SPREAD_CS: array<vec2<f32>, 7> = array<vec2<f32>, 7>(
    vec2<f32>(1.0000000, 0.0000000),
    vec2<f32>(0.8678192, 0.4968801),
    vec2<f32>(0.8196480, -0.5728675),
    vec2<f32>(0.5816831, 0.8134155),
    vec2<f32>(0.4356824, -0.9001004),
    vec2<f32>(-0.4610727, 0.8873624),
    vec2<f32>(-0.1288445, -0.9916648),
);
@if(Q3_WATER)
const Q3_WATER_WARP_CS: array<vec2<f32>, 7> = array<vec2<f32>, 7>(
    vec2<f32>(1.0000000, 0.0000000),
    vec2<f32>(-0.7306023, 0.6828032),
    vec2<f32>(0.0675595, -0.9977152),
    vec2<f32>(0.6318840, 0.7750629),
    vec2<f32>(-0.9908714, -0.1348103),
    vec2<f32>(0.8159819, -0.5780775),
    vec2<f32>(-0.2014451, 0.9794998),
);
@if(Q3_WATER)
const Q3_WATER_FREQS: array<f32, 7> = array<f32, 7>(0.017, 0.029, 0.047, 0.078, 0.127, 0.208, 0.337);
// Deep-water dispersion: phase speed ~ 1/sqrt(k), so omega ~ sqrt(k).
@if(Q3_WATER)
const Q3_WATER_SPEEDS: array<f32, 7> = array<f32, 7>(0.95, 1.24, 1.58, 2.04, 2.60, 3.33, 4.24);
@if(Q3_WATER)
const Q3_WATER_AMPS: array<f32, 7> = array<f32, 7>(0.090, 0.082, 0.072, 0.060, 0.048, 0.036, 0.026);
@if(Q3_WATER)
const Q3_WATER_DETAIL_CS: array<vec2<f32>, 3> = array<vec2<f32>, 3>(
    vec2<f32>(0.9286646, 0.3709205),
    vec2<f32>(0.7384686, -0.6742879),
    vec2<f32>(0.2962809, 0.9551009),
);
@if(Q3_WATER)
const Q3_WATER_DETAIL_FREQS: array<f32, 3> = array<f32, 3>(0.52, 0.83, 1.31);
@if(Q3_WATER)
const Q3_WATER_DETAIL_SPEEDS: array<f32, 3> = array<f32, 3>(5.2, 6.6, 8.4);
@if(Q3_WATER)
const Q3_WATER_DETAIL_AMPS: array<f32, 3> = array<f32, 3>(0.024, 0.018, 0.012);

@if(Q3_WATER)
fn sample_water_waves(
    world_xz: vec2<f32>,
    time_sec: f32,
    quality: f32,
    cam_dist: f32,
    flow: vec2<f32>,
    exp_waves: bool,
    ocean: bool,
) -> Q3WaterWaveSample {
    // Rivers/streams advect along the shader's authored `tcMod scroll` direction. Open ocean only
    // drifts gently so the whole sea never visibly slides away from the coastline.
    let flow_len = length(flow);
    let flow_dir = select(vec2<f32>(0.84, 0.54), flow / max(flow_len, 1e-4), flow_len > 0.02);
    let advect_cap = select(28.0, 5.0, ocean);
    let advect = flow_dir * min(flow_len * 36.0, advect_cap) * time_sec;
    let p_base = world_xz - advect;

    // Prevailing wind direction: octaves fan out around it (most energy within +-60 deg plus two
    // weak cross-seas) so the sea has a readable travel direction instead of isotropic chop.
    let wind_dir = flow_dir;

    // Large-scale phase warp (~300-unit features) gently bends crest lines; kept bounded in
    // radians per octave so it never scrambles short ripples into a marbled swirl.
    let warp_t = time_sec * 0.045;
    let macro_p = p_base * 0.0031;
    let warp = vec2<f32>(
        q3_noise2(macro_p + vec2<f32>(warp_t, -warp_t * 0.7)) - 0.5,
        q3_noise2(macro_p + vec2<f32>(19.7 - warp_t * 0.6, 7.3 + warp_t * 0.9)) - 0.5,
    ) * 2.0;

    // Drifting wind patches ("cat's paws"): regions of calmer and rougher chop across the sea
    // break up the uniform texture that otherwise repeats identically to the horizon.
    let patch_drift = wind_dir * (time_sec * 6.0);
    let wind_patch = q3_noise2((p_base - patch_drift) * 0.0019) * 0.62
        + q3_noise2((p_base - patch_drift * 1.6) * 0.0057 + vec2<f32>(41.3, 17.9)) * 0.38;
    let chop_gain = mix(0.40, 1.40, smoothstep(0.22, 0.78, wind_patch));

    let spread_cs = Q3_WATER_SPREAD_CS;
    let warp_cs = Q3_WATER_WARP_CS;
    let freqs = Q3_WATER_FREQS;
    let speeds = Q3_WATER_SPEEDS;
    let amps = Q3_WATER_AMPS;

    let octaves = select(5u, 7u, quality >= 0.75);
    let exp_boost = select(1.0, 1.22, exp_waves);

    var slope = vec2<f32>(0.0);
    var height = 0.0;
    var weight_sum = 0.0;
    var disp = vec2<f32>(0.0);

    for (var i = 0u; i < octaves; i = i + 1u) {
        let fi = f32(i);
        let cs = spread_cs[i];
        let d = vec2<f32>(wind_dir.x * cs.x - wind_dir.y * cs.y, wind_dir.x * cs.y + wind_dir.y * cs.x);
        let perp = vec2<f32>(-d.y, d.x);
        let f = freqs[i];
        // Relaxed distance anti-aliasing preserves mid-range choppy octaves while filtering far shimmer.
        // Frequencies are monotonically increasing, so once dist_aa drops below 0.02 all higher
        // octaves are negligible and we exit cleanly with a smooth [0.02, 0.04] fade.
        let dist_aa = 1.0 / (1.0 + cam_dist * f * 0.0038);
        if dist_aa < 0.02 {
            break;
        }
        let aa_fade = dist_aa * smoothstep(0.02, 0.04, dist_aa);
        // Spatial wave-group envelope breaks infinite wave trains into localized choppy patches.
        let env_p = p_base * (f * 0.32)
            + vec2<f32>(fi * 11.3, fi * 5.7)
            + perp * (time_sec * 0.18);
        let group_env = 0.50 + 1.0 * q3_noise2(env_p);
        let warp_phase = dot(warp, warp_cs[i]) * 1.6;
        let phase = dot(p_base + disp, d) * f - time_sec * speeds[i] + warp_phase + fi * 1.91;
        let s = sin(phase);
        let c = cos(phase);

        // Gently sharpened wave ridges (`u = 0.5 + 0.5*s`, `u^1.5`) look sculpted rather than sine-flat.
        let u = 0.5 + 0.5 * s;
        let su = sqrt(max(u, 1e-4));
        let sharp = u * su;
        let dsharp_du = 1.5 * su;
        let gain = mix(1.0, chop_gain, min(fi / 3.0, 1.0));
        let a = amps[i] * aa_fade * exp_boost * group_env * gain;

        let grad = c * dsharp_du * a;
        slope += d * grad;
        height += (sharp * 2.0 - 1.0) * a;
        weight_sum += a;

        // Gerstner-style horizontal displacement: shorter octaves ride the orbital motion of longer
        // swells. Scaled by wavelength so the next octave shifts by well under one radian.
        disp += d * (c * 0.30 / f) * aa_fade;
    }

    // Fine wind ripples riding the swell near the camera: three short crossing trains whose phase
    // is bent by drifting noise so they read as broken capillary chop rather than a regular
    // grating. Faded out well before their wavelength (5-12 units) reaches pixel size.
    let detail_fade = 1.0 - smoothstep(140.0, 620.0, cam_dist);
    if detail_fade > 0.01 {
        let bend = q3_noise2(p_base * 0.041 + vec2<f32>(time_sec * 0.09, -time_sec * 0.07)) * 6.2831853;
        let d_cs = Q3_WATER_DETAIL_CS;
        let d_freq = Q3_WATER_DETAIL_FREQS;
        let d_speed = Q3_WATER_DETAIL_SPEEDS;
        let d_amp = Q3_WATER_DETAIL_AMPS;
        let d_trains = select(2u, 3u, quality >= 0.75);
        for (var j = 0u; j < d_trains; j = j + 1u) {
            let fj = f32(j);
            let cs = d_cs[j];
            let d = vec2<f32>(wind_dir.x * cs.x - wind_dir.y * cs.y, wind_dir.x * cs.y + wind_dir.y * cs.x);
            let ph = dot(p_base + disp * 0.35, d) * d_freq[j]
                - time_sec * d_speed[j]
                + bend * (1.0 + 0.45 * fj)
                + fj * 2.17;
            slope += d * (cos(ph) * d_amp[j] * detail_fade * chop_gain * exp_boost);
        }
    }

    let norm_h = clamp((height / max(weight_sum, 1e-4)) * 0.5 + 0.5, 0.0, 1.0);
    let crest = smoothstep(0.58, 0.96, norm_h);
    // Whitecaps only where the tallest crests coincide with a gust; calm patches stay glassy.
    let whitecap = smoothstep(0.69, 0.86, norm_h) * smoothstep(0.54, 0.86, wind_patch) * 0.72;
    return Q3WaterWaveSample(slope * mix(0.78, 1.15, quality), norm_h, crest, whitecap);
}

// Depth-contour shoaling swells. Wave fronts follow seabed depth isolines (which trace beaches and
// rock outcrops) and roll toward shallow water over time, steepening and breaking into foam lines
// as they reach land, then running up the beach as swash. `shore_dir` is the horizontal (Bevy XZ)
// uphill direction of the seabed and `bed_slope` its gradient magnitude, both reconstructed from
// the depth prepass. Only a consistent, gently sloping bed supports rolling surf.
@if(Q3_WATER)
struct Q3ShoreWaveSample {
    // Normal tilt (`-grad h`), added to the surface normal like `Q3WaterWaveSample::slope`.
    slope: vec2<f32>,
    height: f32,
    crest: f32,
    // Breaking-wave foam density: 1 on the bore front, decaying seaward.
    breaker: f32,
    weight: f32,
    // Vertical depth (units) of beach currently left exposed by the receding swash.
    retreat: f32,
    // 1 while the swash front rushes up the beach, falling to 0 through the backwash.
    uprush: f32,
};

@if(Q3_WATER)
fn sample_shore_waves(
    world_xz: vec2<f32>,
    time_sec: f32,
    depth: f32,
    shore_dir: vec2<f32>,
    bed_slope: f32,
    beach: f32,
    cam_dist: f32,
    ocean: bool,
) -> Q3ShoreWaveSample {
    var out = Q3ShoreWaveSample(vec2<f32>(0.0), 0.5, 0.0, 0.0, 0.0, 0.0, 0.0);
    let d = max(depth, 0.0);
    let reach = 1.0 - smoothstep(70.0, 190.0, d);
    let dist_fade = 1.0 - smoothstep(1800.0, 3400.0, cam_dist);
    // Ponds, rivers and troughs only get a faint lapping version of the open-sea surf.
    let body = select(0.35, 1.0, ocean);
    let w_base = reach * dist_fade * body;
    if w_base <= 1e-3 {
        return out;
    }

    // Shallow-water dispersion (`c = sqrt(g*d)`): phase advances with sqrt(depth), so wavelength
    // shortens and crests bunch up as they approach the beach. Increasing time moves constant phase
    // toward smaller depth, i.e. toward land.
    let omega = 1.12;
    let k_depth = 1.6;
    let sq = sqrt(d + 2.0);
    // Three scales of jitter bend the depth isolines (straight polylines over low-poly terrain)
    // into meandering, irregular crest segments.
    let jitter = (q3_noise2(world_xz * 0.0058 + vec2<f32>(7.1, 3.9)) - 0.5) * 3.4
        + (q3_noise2(world_xz * 0.017 + vec2<f32>(time_sec * 0.02, 12.7)) - 0.5) * 1.7
        + (q3_noise2(world_xz * 0.053 + vec2<f32>(3.3, time_sec * 0.05)) - 0.5) * 0.7;
    let phase = omega * time_sec + k_depth * sq + jitter;

    // Wave sets (groups of larger breakers) and alongshore regional variation.
    let sets = 0.5 + 0.5 * sin(phase * 0.21 + 1.3 + q3_noise2(world_xz * 0.0031 + vec2<f32>(17.0)) * 3.0);
    let region = q3_noise2(world_xz * 0.0042 + vec2<f32>(51.3, 8.7));
    let amp_mod = mix(0.40, 1.0, sets) * mix(0.55, 1.0, region);

    let w = w_base * beach;
    let amp = w * amp_mod;

    // Crests sharpen as they shoal.
    let shallow = 1.0 - smoothstep(6.0, 70.0, d);
    let sharpness = mix(1.6, 3.2, shallow);
    let s = sin(phase);
    let c = cos(phase);
    let u = max(0.5 + 0.5 * s, 1e-4);
    let h = pow(u, sharpness);
    let dh = sharpness * pow(u, sharpness - 1.0) * 0.5 * c;

    // grad(phase) = -g * shore_dir, so -grad(h) = dh * g * shore_dir.
    let g = min(k_depth * bed_slope / (2.0 * sq), 0.14);
    let strength = clamp(g * 3.2, 0.05, 0.32) * amp;
    out.slope = shore_dir * (dh * strength);
    out.height = h;
    out.crest = smoothstep(0.55, 0.92, h) * amp;
    out.weight = amp;

    // Fraction of a wave period since the crest passed this point (0 on the crest, rising seaward
    // behind it). Foam peaks on the bore front with a short soft toe ahead of it and a long
    // dissolving wash trailing behind; only the larger waves of a set actually break.
    let since_crest = fract((phase - 1.5707963) * 0.15915494);
    let wash = mix(exp(-since_crest * 2.7), 1.0, smoothstep(0.91, 1.0, since_crest));
    let surf_zone = 1.0 - smoothstep(12.0, 36.0, d);
    let breaking = smoothstep(0.26, 0.58, amp_mod);
    out.breaker = wash * surf_zone * breaking * w;

    // Swash: each arriving wave drives the waterline up the beach, then it drains back until the
    // next one. The water plane's own terrain intersection is the high-water mark, so the cycle is
    // expressed as how much vertical depth is currently exposed below it. Sea only.
    if ocean {
        let shore_phase = omega * time_sec + k_depth * 1.4142135 + jitter;
        let since_arrival = fract((shore_phase - 1.5707963) * 0.15915494);
        let runup = smoothstep(0.0, 0.20, since_arrival) * (1.0 - smoothstep(0.30, 1.0, since_arrival));
        // Beach cusps: alternating lobes run further up than their neighbours.
        let cusps = mix(0.55, 1.15, q3_noise2(world_xz * 0.013 + vec2<f32>(23.9, 5.1)));
        let peak = mix(0.50, 1.0, sets * region);
        // A steeper beach needs more exposed depth for the same visible run-up distance.
        let range = mix(2.2, 3.8, smoothstep(0.10, 0.40, bed_slope));
        // Small drifting scallops keep the waterline from tracing the terrain's straight edges.
        let scallop = (q3_noise2(world_xz * 0.047 + vec2<f32>(time_sec * 0.06, 9.4 - time_sec * 0.04)) - 0.5)
            * clamp(bed_slope * 6.0, 0.6, 1.8);
        out.retreat = max(range * cusps * (1.0 - runup * peak) + scallop, 0.0) * w;
        out.uprush = 1.0 - smoothstep(0.12, 0.55, since_arrival);
    }
    return out;
}

// Keep the true height above the water too. Clipping an exposed rock to the water plane can
// turn a steep face into an apparent stretch of beach right at the intersection.
// `w = 0` when the pixel has no depth (sky / far plane).
@if(Q3_WATER && !PREPASS_PIPELINE && DEPTH_PREPASS)
fn q3_water_floor_point(frag: vec2<f32>) -> vec4<f32> {
    let vp_size = max(view.viewport.zw, vec2<f32>(1.0));
    let f = clamp(frag, view.viewport.xy + vec2<f32>(0.5), view.viewport.xy + vp_size - vec2<f32>(0.5));
    let ndc = prepass_depth(vec4<f32>(f, 0.0, 0.0), 0u);
    if ndc <= 1e-6 {
        return vec4<f32>(0.0);
    }
    let uv = (f - view.viewport.xy) / vp_size;
    let p = position_ndc_to_world(vec3<f32>(uv_to_ndc(uv), ndc));
    return vec4<f32>(p.xyz, 1.0);
}

// Seabed uphill direction (xy, Bevy XZ), gradient magnitude (z) and beach weight (w).
@if(Q3_WATER && !PREPASS_PIPELINE && DEPTH_PREPASS)
fn q3_water_shore_gradient(frag: vec2<f32>, floor_y: f32, pixel_span: vec2<f32>) -> vec4<f32> {
    // Span roughly five world units each way, even on a close-up of a faceted rock.
    let k = clamp(
        round(vec2<f32>(5.0) / max(pixel_span, vec2<f32>(0.1))),
        vec2<f32>(1.0),
        vec2<f32>(24.0),
    );
    let l = q3_water_floor_point(frag - vec2<f32>(k.x, 0.0));
    let r = q3_water_floor_point(frag + vec2<f32>(k.x, 0.0));
    let dn = q3_water_floor_point(frag - vec2<f32>(0.0, k.y));
    let up = q3_water_floor_point(frag + vec2<f32>(0.0, k.y));
    if l.w * r.w * dn.w * up.w < 0.5 {
        return vec4<f32>(0.0);
    }
    var n = cross(up.xyz - dn.xyz, r.xyz - l.xyz);
    if n.y < 0.0 {
        n = -n;
    }
    let n_len = length(n);
    if n_len < 1e-4 || n.y < 0.05 * n_len {
        return vec4<f32>(0.0);
    }
    // Floor height gradient = -(n.x, n.z) / n.y; uphill (shoreward) follows it.
    let grad_h = -n.xz / n.y;
    let g_len = length(grad_h);
    if g_len < 1e-3 {
        return vec4<f32>(0.0);
    }
    // A silhouette or ridge can have the same average slope as a beach. Check that both
    // pairs of taps also predict the centre height before allowing swash or breaking waves.
    let error = abs(vec2<f32>(l.y + r.y, dn.y + up.y) * 0.5 - vec2<f32>(floor_y));
    let continuous = 1.0 - smoothstep(0.45, 2.0, max(error.x, error.y));
    let beach = smoothstep(0.02, 0.07, g_len) * (1.0 - smoothstep(0.24, 0.52, g_len));
    return vec4<f32>(grad_h / g_len, g_len, beach * continuous);
}

// Foam coverage (x) and softer aerated water (y). The same drifting patches break up rock
// contact, swash, breaking waves and whitecaps. Fade detail by its projected size so the
// pattern stays anchored to the surface as the camera moves.
@if(Q3_WATER)
fn q3_water_foam(
    world_xz: vec2<f32>,
    time_sec: f32,
    optical_depth: f32,
    vert_depth: f32,
    retreat: f32,
    breaker: f32,
    uprush: f32,
    bed: vec2<f32>, // slope and beach weight from q3_water_shore_gradient
    wave_height: f32,
    whitecap: f32,
    world_px: f32,
    energy: f32,
) -> vec2<f32> {
    // On a beach, follow the moving swash front. At a rock use the short underwater ray
    // directly so a shallow facet cannot spread a bright plate across the submerged mesh.
    let beach = bed.y;
    let beach_dist = max(vert_depth - retreat, 0.0) / max(bed.x, 0.10);
    let h = mix(optical_depth, beach_dist, beach);
    let surf = max(breaker, whitecap);
    let limit = mix(24.0, 100.0, beach);
    if h >= limit && surf < 0.02 {
        return vec2<f32>(0.0);
    }

    // Shear the foam in the prevailing wind direction. The broad eddies move more slowly
    // than the small flecks, curling and stretching the patches as they drift apart.
    let p = vec2<f32>(
        dot(world_xz, vec2<f32>(0.84, 0.54)),
        dot(world_xz, vec2<f32>(-0.54, 0.84)),
    );
    let drift = vec2<f32>(time_sec * 1.3, -time_sec * 0.26);
    let eddy = (p - drift * 0.4) * 0.044;
    let warp = vec2<f32>(q3_noise2(eddy), q3_noise2(eddy + vec2<f32>(11.4, 6.2))) - vec2<f32>(0.5);
    let fp = p - drift + warp * 13.0;
    let cluster = q3_noise2(fp * vec2<f32>(0.042, 0.069) + vec2<f32>(5.3, 9.7));
    let swirl = vec2<f32>(fp.x * 0.8 - fp.y * 0.6, fp.x * 0.6 + fp.y * 0.8);
    let far = smoothstep(1.0, 3.4, world_px);
    let tuft = mix(q3_noise2(swirl * 0.146 + vec2<f32>(31.7, 12.3)), 0.5, far);
    let segment = smoothstep(0.24, 0.72, cluster * 0.62 + tuft * 0.38);

    // Vary both reach and coverage along the waterline. Leave gaps even at zero depth,
    // with occasional longer tongues of froth washing out from the contact.
    let surge = mix(0.78, 1.32, uprush) * mix(0.8, 1.2, wave_height);
    let reach = mix(2.2, 7.5, segment) * mix(1.0, 2.4, beach) * surge;
    let fringe = exp(-h / reach) * mix(0.12, 0.76, segment) * mix(0.8, 1.0, beach);
    let front = (1.0 - smoothstep(0.0, reach * 0.58, h)) * mix(0.08, 0.28, beach);
    let contact = (fringe + front * segment) * energy * (1.0 - smoothstep(limit * 0.5, limit, h));
    let density = min(max(contact, surf * mix(0.52, 1.0, segment)), 1.0);
    if density < 0.02 {
        return vec2<f32>(0.0);
    }

    // Erode filled tufts at successively finer scales. Avoid tracing noise isolines, which
    // produce connected bright loops even where the foam is almost gone.
    let fine = q3_noise2((fp - drift * 0.34) * vec2<f32>(0.32, 0.47) + vec2<f32>(7.9, 44.1));
    let grain = q3_noise2((swirl - drift * 0.18) * 1.13 + vec2<f32>(19.1, 3.7));
    let variation = (tuft - 0.5) * 0.82
        + (fine - 0.5) * 0.94 * (1.0 - smoothstep(0.38, 1.3, world_px))
        + (grain - 0.5) * 0.63 * (1.0 - smoothstep(0.14, 0.48, world_px));
    // Sparse bubbles transmit the underlying rock even at the brightest noise peaks.
    let opacity = smoothstep(0.02, 0.26, density) * mix(0.48, 1.0, density);
    let coverage = smoothstep(0.20, 0.88, density + variation) * opacity;
    let halo = density * (0.54 + 0.46 * tuft);
    return vec2<f32>(mix(coverage, density * 0.70, far), halo);
}

// Crisp dual-layer sunlit caustic web for submerged seabeds viewed from above or below water.
@if(!Q3_CLASSIC)
fn q3_water_caustics(world_xz: vec2<f32>, time_sec: f32) -> f32 {
    let p1 = world_xz * 0.034 + vec2<f32>(time_sec * 0.46, -time_sec * 0.31);
    let p2 = world_xz * 0.043 + vec2<f32>(-time_sec * 0.33, time_sec * 0.52);
    let warp1 = vec2<f32>(
        sin(p1.y * 1.9 + time_sec * 1.1),
        cos(p1.x * 2.1 - time_sec * 0.9),
    ) * 0.45;
    let warp2 = vec2<f32>(
        cos(p2.y * 2.3 - time_sec * 1.3),
        sin(p2.x * 1.7 + time_sec * 1.0),
    ) * 0.45;
    let q1 = p1 + warp1;
    let q2 = p2 + warp2;
    let c1 = abs(sin(q1.x * 2.4) + cos(q1.y * 2.4));
    let c2 = abs(sin(q2.x * 2.2 + q2.y * 1.1) + cos(q2.y * 2.3 - q2.x * 1.1));
    let ridge = clamp(1.0 - min(c1, c2) * 0.48, 0.0, 1.0);
    return pow(ridge, 3.5);
}

// Procedural hash & value noise helpers for Visual Lab (#192, #194, #196).
@if(!Q3_CLASSIC)
fn q3_hash21(p: vec2<f32>) -> f32 {
    let p3 = fract(vec3<f32>(p.x, p.y, p.x) * 0.1031);
    let d = dot(p3, p3.yzx + vec3<f32>(33.33));
    return fract((p3.x + p3.y) * d);
}

@if(!Q3_CLASSIC)
fn q3_hash31(p: vec3<f32>) -> f32 {
    var q = fract(p * 0.1031);
    q += vec3<f32>(dot(q, q.yzx + vec3<f32>(33.33)));
    return fract((q.x + q.y) * q.z);
}

@if(!Q3_CLASSIC)
fn q3_noise2(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = q3_hash21(i);
    let b = q3_hash21(i + vec2<f32>(1.0, 0.0));
    let c = q3_hash21(i + vec2<f32>(0.0, 1.0));
    let d = q3_hash21(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

// Value noise and its analytic 2D gradient `(value, d/dx, d/dy)` in one pass.
@if(!Q3_CLASSIC)
fn q3_noise2_grad(p: vec2<f32>) -> vec3<f32> {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let du = 6.0 * f * (vec2<f32>(1.0) - f);
    let a = q3_hash21(i);
    let b = q3_hash21(i + vec2<f32>(1.0, 0.0));
    let c = q3_hash21(i + vec2<f32>(0.0, 1.0));
    let d = q3_hash21(i + vec2<f32>(1.0, 1.0));
    let k0 = b - a;
    let k1 = c - a;
    let k2 = a - b - c + d;
    let val = a + k0 * u.x + k1 * u.y + k2 * u.x * u.y;
    let grad = vec2<f32>(k0 + k2 * u.y, k1 + k2 * u.x) * du;
    return vec3<f32>(val, grad.x, grad.y);
}

// Night lighting (`r_expNightLighting`): HDR glow gain at full night (1 + boost).
const Q3_NIGHT_GLOW_BOOST: f32 = 1.6;

// Per-window brightness / warmth of static lit windows on night maps: constant across one window
// (base texture tile + facade plane), varying between windows and facades. ~10% of windows are
// dimmed (curtains / lamp off) and a rare few flicker slowly (radio dial, failing bulb).
@if(!Q3_CLASSIC)
fn q3_night_window_variation(uv: vec2<f32>, n_in: vec3<f32>, p: vec3<f32>, t: f32) -> vec3<f32> {
    let n = q3_safe_normalize(n_in, vec3<f32>(0.0, 0.0, 1.0));
    let cell = floor(uv + vec2<f32>(1e-3));
    let nq = round(n * 4.0);
    let plane = round(dot(n, p) / 8.0);
    let seed = vec3<f32>(cell.x + nq.x * 13.0, cell.y + nq.z * 7.0 + nq.y * 3.0, plane);
    let h0 = q3_hash31(seed);
    let h1 = q3_hash31(seed + vec3<f32>(17.3, 5.1, 3.7));
    let h2 = q3_hash31(seed + vec3<f32>(-4.2, 11.9, 29.1));
    var level = mix(0.62, 1.12, h0);
    if h1 < 0.10 {
        level = 0.28;
    } else if h1 > 0.965 {
        level *= 0.86 + 0.14 * sin(t * (1.3 + h2 * 2.0) + h0 * 6.2831853);
    }
    let warmth = mix(vec3<f32>(1.0, 0.90, 0.78), vec3<f32>(1.0), h2);
    return warmth * level;
}

struct Q3MicroDetail {
    normal_delta: vec3<f32>,
    rough_delta: f32,
    albedo_delta: f32,
};

// Category-specific 3-octave world-space micro-height and analytic 2D gradient `(h, dh/dx, dh/dy)`
// in one pass (~3x fewer noise evaluations than finite differences). Height sits in roughly
// [-0.55, 0.55] (zero-mean so overall surface brightness is preserved while stretched 2003 UVs
// gain crisp close-up grain). Spatial frequencies are tuned in Quake units (~2.5 cm/u) from
// coarse plates/fractures (~2-3u) down to medium ridges (~0.8u) and fine pores/fibers
// (~0.25-0.3u), with rotated octaves to eliminate axis-aligned grid artifacts.
@if(!Q3_CLASSIC)
fn q3_detail_height_grad_2d(p: vec2<f32>, cat: u32, med_w: f32, fine_w: f32) -> vec3<f32> {
    let rot1 = vec2<f32>(p.x * 0.8 - p.y * 0.6, p.x * 0.6 + p.y * 0.8);
    let rot2 = vec2<f32>(p.x * 0.52 + p.y * 0.854, -p.x * 0.854 + p.y * 0.52);

    if cat == Q3_SURF_WOOD {
        // Organic wandering pine/spruce bark plates + ridged vertical furrows + fine wood fibers.
        let w0 = q3_noise2_grad(vec2<f32>(p.x * 0.14, p.y * 0.045));
        let w1 = q3_noise2_grad(vec2<f32>(p.x * 0.35 + 7.1, p.y * 0.12 + 3.4));
        let warp_x = (w0.x - 0.5) * 2.2 + (w1.x - 0.5) * 0.65;
        let dwx_dp = w0.yz * vec2<f32>(0.14, 0.045) * 2.2 + w1.yz * vec2<f32>(0.35, 0.12) * 0.65;
        let wp = vec2<f32>(p.x + warp_x, p.y);
        let n0 = q3_noise2_grad(wp * vec2<f32>(0.42, 0.085));
        let s0 = n0.x * 2.0 - 1.0;
        let r0 = 1.0 - abs(s0);
        // Subtle horizontal bark plate breaks so furrows segment naturally instead of pinstriping.
        let pl = q3_noise2_grad(wp * vec2<f32>(0.24, 0.19) + vec2<f32>(5.3, 11.7));
        var h = (r0 * r0 - 0.34) * 0.72 + (pl.x - 0.5) * 0.28;
        var g_wp = n0.yz * vec2<f32>(0.42, 0.085) * (-4.0 * r0 * sign(s0) * 0.72)
            + pl.yz * vec2<f32>(0.24, 0.19) * 0.28;
        if med_w > 0.01 {
            let n1 = q3_noise2_grad(wp * vec2<f32>(1.18, 0.28) + vec2<f32>(17.3, 5.1));
            let s1 = n1.x * 2.0 - 1.0;
            let r1 = 1.0 - abs(s1);
            h += (r1 * r1 - 0.34) * 0.50 * med_w;
            g_wp += n1.yz * vec2<f32>(1.18, 0.28) * (-4.0 * r1 * sign(s1) * 0.50 * med_w);
        }
        if fine_w > 0.01 {
            let n2 = q3_noise2_grad(wp * vec2<f32>(3.1, 0.92) + vec2<f32>(3.7, 29.4));
            h += (n2.x - 0.5) * 0.40 * fine_w;
            g_wp += n2.yz * vec2<f32>(3.1, 0.92) * (0.40 * fine_w);
        }
        let g = vec2<f32>(g_wp.x * (1.0 + dwx_dp.x), g_wp.x * dwx_dp.y + g_wp.y);
        return vec3<f32>(h, g.x, g.y);
    } else if cat == Q3_SURF_STONE {
        // Fractured stone crevices + pitted mineral grain + fine concrete/granite pores.
        let wx = q3_noise2_grad(p * 0.18);
        let wy = q3_noise2_grad(p * 0.18 + vec2<f32>(13.4, 7.8));
        let w = (vec2<f32>(wx.x, wy.x) - vec2<f32>(0.5)) * 1.4;
        let dwx_dp = wx.yz * (0.18 * 1.4);
        let dwy_dp = wy.yz * (0.18 * 1.4);
        let wp = p + w;
        let n0 = q3_noise2_grad(wp * 0.42);
        let s0 = n0.x * 2.0 - 1.0;
        let ridge0 = 1.0 - abs(s0);
        var h = (n0.x - 0.5) * 0.48 + (ridge0 * ridge0 - 0.34) * 0.42;
        let dh0_dn0 = 0.48 - 4.0 * ridge0 * sign(s0) * 0.42;
        let g0_wp = n0.yz * (0.42 * dh0_dn0);
        var g = vec2<f32>(
            g0_wp.x * (1.0 + dwx_dp.x) + g0_wp.y * dwy_dp.x,
            g0_wp.x * dwx_dp.y + g0_wp.y * (1.0 + dwy_dp.y),
        );
        if med_w > 0.01 {
            let n1 = q3_noise2_grad(rot1 * 1.25 + vec2<f32>(11.7, 23.1));
            h += (n1.x - 0.5) * 0.48 * med_w;
            let g1 = n1.yz * (1.25 * 0.48 * med_w);
            g += vec2<f32>(g1.x * 0.8 + g1.y * 0.6, -g1.x * 0.6 + g1.y * 0.8);
        }
        if fine_w > 0.01 {
            let n2 = q3_noise2_grad(rot2 * 3.1 + vec2<f32>(31.4, 7.9));
            h += (n2.x - 0.5) * 0.36 * fine_w;
            let g2 = n2.yz * (3.1 * 0.36 * fine_w);
            g += vec2<f32>(g2.x * 0.52 - g2.y * 0.854, g2.x * 0.854 + g2.y * 0.52);
        }
        return vec3<f32>(h, g.x, g.y);
    } else if cat == Q3_SURF_SNOW {
        // Soft wind-packed snow crust undulations + packed clumps + fine crystalline snow grit.
        let n0 = q3_noise2_grad(p * 0.26);
        var h = (n0.x - 0.5) * 0.44;
        var g = n0.yz * (0.26 * 0.44);
        if med_w > 0.01 {
            let n1 = q3_noise2_grad(rot1 * 1.05 + vec2<f32>(9.2, 14.7));
            h += (n1.x - 0.5) * 0.40 * med_w;
            let g1 = n1.yz * (1.05 * 0.40 * med_w);
            g += vec2<f32>(g1.x * 0.8 + g1.y * 0.6, -g1.x * 0.6 + g1.y * 0.8);
        }
        if fine_w > 0.01 {
            let n2 = q3_noise2_grad(rot2 * 2.9 + vec2<f32>(27.1, 41.3));
            h += (n2.x - 0.5) * 0.34 * fine_w;
            let g2 = n2.yz * (2.9 * 0.34 * fine_w);
            g += vec2<f32>(g2.x * 0.52 - g2.y * 0.854, g2.x * 0.854 + g2.y * 0.52);
        }
        return vec3<f32>(h, g.x, g.y);
    } else if cat == Q3_SURF_DIRT {
        // Granular soil clumps + medium gravel + fine sand grit.
        let n0 = q3_noise2_grad(p * 0.46);
        var h = (n0.x - 0.5) * 0.54;
        var g = n0.yz * (0.46 * 0.54);
        if med_w > 0.01 {
            let n1 = q3_noise2_grad(rot1 * 1.38 + vec2<f32>(5.4, 19.8));
            h += (n1.x - 0.5) * 0.48 * med_w;
            let g1 = n1.yz * (1.38 * 0.48 * med_w);
            g += vec2<f32>(g1.x * 0.8 + g1.y * 0.6, -g1.x * 0.6 + g1.y * 0.8);
        }
        if fine_w > 0.01 {
            let n2 = q3_noise2_grad(rot2 * 3.4 + vec2<f32>(43.2, 12.6));
            h += (n2.x - 0.5) * 0.36 * fine_w;
            let g2 = n2.yz * (3.4 * 0.36 * fine_w);
            g += vec2<f32>(g2.x * 0.52 - g2.y * 0.854, g2.x * 0.854 + g2.y * 0.52);
        }
        return vec3<f32>(h, g.x, g.y);
    } else if cat == Q3_SURF_METAL {
        // Anisotropic brushed steel streaks + subtle rolled micro-pitting.
        let n0 = q3_noise2_grad(p * vec2<f32>(1.05, 0.22));
        var h = (n0.x - 0.5) * 0.46;
        var g = n0.yz * vec2<f32>(1.05, 0.22) * 0.46;
        if med_w > 0.01 {
            let n1 = q3_noise2_grad(p * vec2<f32>(2.7, 0.55) + vec2<f32>(8.3, 21.7));
            h += (n1.x - 0.5) * 0.38 * med_w;
            g += n1.yz * vec2<f32>(2.7, 0.55) * (0.38 * med_w);
        }
        if fine_w > 0.01 {
            let n2 = q3_noise2_grad(rot2 * 2.6 + vec2<f32>(19.1, 37.5));
            h += (n2.x - 0.5) * 0.26 * fine_w;
            let g2 = n2.yz * (2.6 * 0.26 * fine_w);
            g += vec2<f32>(g2.x * 0.52 - g2.y * 0.854, g2.x * 0.854 + g2.y * 0.52);
        }
        return vec3<f32>(h, g.x, g.y);
    } else if cat == Q3_SURF_CLOTH {
        let n0 = q3_noise2_grad(p * 0.72);
        var h = (n0.x - 0.5) * 0.44;
        var g = n0.yz * (0.72 * 0.44);
        if fine_w > 0.01 {
            let px = p.x * 10.0;
            let py = p.y * 10.0;
            let sx = sin(px);
            let sy = sin(py);
            h += sx * sy * (0.20 * fine_w);
            g += vec2<f32>(cos(px) * sy, sx * cos(py)) * (2.0 * fine_w);
        }
        return vec3<f32>(h, g.x, g.y);
    }
    let n0 = q3_noise2_grad(p * 0.42);
    var h = (n0.x - 0.5) * 0.46;
    var g = n0.yz * (0.42 * 0.46);
    if med_w > 0.01 {
        let n1 = q3_noise2_grad(rot1 * 1.2 + vec2<f32>(13.1, 7.3));
        h += (n1.x - 0.5) * 0.40 * med_w;
        let g1 = n1.yz * (1.2 * 0.40 * med_w);
        g += vec2<f32>(g1.x * 0.8 + g1.y * 0.6, -g1.x * 0.6 + g1.y * 0.8);
    }
    if fine_w > 0.01 {
        let n2 = q3_noise2_grad(rot2 * 2.9 + vec2<f32>(29.7, 17.9));
        h += (n2.x - 0.5) * 0.30 * fine_w;
        let g2 = n2.yz * (2.9 * 0.30 * fine_w);
        g += vec2<f32>(g2.x * 0.52 - g2.y * 0.854, g2.x * 0.854 + g2.y * 0.52);
    }
    return vec3<f32>(h, g.x, g.y);
}

// Bleed-free tiled detail-atlas sample (`4x2` grid of `256x256` slots, each packing a `224x224`
// seamless periodic tile inside a `16px` wrapped gutter `[0.0625, 0.9375]`). Uses continuous
// world-space derivatives (`p_dx`, `p_dy`) before `fract()` so tile boundaries have zero seam
// artifacts and stay compatible with clamped base samplers.
@if(!Q3_CLASSIC)
fn q3_sample_detail_atlas_2d(
    p: vec2<f32>,
    p_dx: vec2<f32>,
    p_dy: vec2<f32>,
    cat: u32,
    freq: f32,
) -> vec4<f32> {
@if(BINDLESS)
    let detail_tex = bindless_textures_2d[q3_indices[q3_slot].detail_atlas_texture];
@else
    let detail_tex = q3_detail_atlas_texture;
@if(BINDLESS)
    let detail_samp = bindless_samplers_filtering[material_indices[q3_slot].base_color_sampler];
@else
    let detail_samp = pbr_bindings::base_color_sampler;

    let local = fract(p * freq);
    let slot_uv = vec2<f32>(0.0625) + local * 0.875;
    let col = f32(cat & 3u);
    let row = f32((cat >> 2u) & 1u);
    let atlas_uv = vec2<f32>((col + slot_uv.x) * 0.25, (row + slot_uv.y) * 0.50);
    let grad_scale = vec2<f32>(freq * 0.21875, freq * 0.4375);
    let raw = textureSampleGrad(detail_tex, detail_samp, atlas_uv, p_dx * grad_scale, p_dy * grad_scale);
    return raw * 2.0 - vec4<f32>(1.0);
}

// Dual-octave tiled detail sample returning `vec4(grad_x, grad_y, albedo_delta, rough_delta)`,
// all strictly zero-mean. Falls back to analytic noise when the detail atlas is unbound.
@if(!Q3_CLASSIC)
fn q3_detail_plane_2d(
    p: vec2<f32>,
    p_dx: vec2<f32>,
    p_dy: vec2<f32>,
    cat: u32,
    med_w: f32,
    fine_w: f32,
    use_atlas: bool,
) -> vec4<f32> {
    if !use_atlas {
        let d = q3_detail_height_grad_2d(p, cat, med_w, fine_w);
        return vec4<f32>(d.y, d.z, d.x, d.x);
    }

    var f0 = 1.0 / 38.0;
    var f1 = 1.0 / 16.0;
    var rotate_fine = true;
    if cat == Q3_SURF_STONE {
        f0 = 1.0 / 24.0;
        f1 = 1.0 / 10.0;
    } else if cat == Q3_SURF_WOOD {
        f0 = 1.0 / 34.0;
        f1 = 1.0 / 14.0;
        rotate_fine = false;
    } else if cat == Q3_SURF_DIRT {
        f0 = 1.0 / 18.0;
        f1 = 1.0 / 7.5;
    } else if cat == Q3_SURF_SNOW {
        f0 = 1.0 / 36.0;
        f1 = 1.0 / 15.0;
    } else if cat == Q3_SURF_METAL {
        f0 = 1.0 / 22.0;
        f1 = 1.0 / 9.5;
        rotate_fine = false;
    } else if cat == Q3_SURF_CLOTH {
        f0 = 1.0 / 20.0;
        f1 = 1.0 / 9.0;
        rotate_fine = false;
    }

    let w0 = 0.36 + 0.64 * med_w;
    var acc = q3_sample_detail_atlas_2d(p, p_dx, p_dy, cat, f0) * w0;
    if fine_w > 0.01 {
        let w1 = 0.68 * fine_w;
        if rotate_fine {
            // Rotate fine octave by ~36.87 deg `(0.8, 0.6; -0.6, 0.8)` to hide macro tiling while
            // mapping its tangent slope back into the unrotated plane basis.
            let p_rot = vec2<f32>(p.x * 0.8 - p.y * 0.6, p.x * 0.6 + p.y * 0.8) + vec2<f32>(13.7, 29.3);
            let dx_rot = vec2<f32>(p_dx.x * 0.8 - p_dx.y * 0.6, p_dx.x * 0.6 + p_dx.y * 0.8);
            let dy_rot = vec2<f32>(p_dy.x * 0.8 - p_dy.y * 0.6, p_dy.x * 0.6 + p_dy.y * 0.8);
            let s1 = q3_sample_detail_atlas_2d(p_rot, dx_rot, dy_rot, cat, f1) * w1;
            let g1 = vec2<f32>(s1.x * 0.8 + s1.y * 0.6, -s1.x * 0.6 + s1.y * 0.8);
            acc += vec4<f32>(g1.x, g1.y, s1.z, s1.w);
        } else {
            let s1 = q3_sample_detail_atlas_2d(p + vec2<f32>(11.3, 19.7), p_dx, p_dy, cat, f1) * w1;
            acc += s1;
        }
    }
    return acc;
}

// #192 / #18 Smooth triplanar world-space micro-detail grain + normal perturbation keyed by
// surface category. Projects the shared zero-mean tiled detail atlas in world space so stretched
// 2003 UVs and close-range masonry/timber walls gain crisp non-stretched surface relief without
// shifting original map colors or shimmering at distance.
@if(!Q3_CLASSIC)
fn q3_micro_detail(
    world_pos: vec3<f32>,
    world_dx: vec3<f32>,
    world_dy: vec3<f32>,
    n: vec3<f32>,
    cat: u32,
    med_w: f32,
    fine_w: f32,
) -> Q3MicroDetail {
@if(BINDLESS)
    let detail_tex = bindless_textures_2d[q3_indices[q3_slot].detail_atlas_texture];
@else
    let detail_tex = q3_detail_atlas_texture;
    let use_atlas = textureDimensions(detail_tex).x >= 256u;

    let an = max(abs(n), vec3<f32>(1e-4));
    let an2 = an * an;
    let tw_raw = an2 * an2 * an2;
    let tw = tw_raw / max(tw_raw.x + tw_raw.y + tw_raw.z, 1e-5);

    // Keep normal/roughness micro-relief crisp while restraining albedo modulation (#213) so
    // close-up beach sand, stone, concrete, and timber never turn muddy or blotchy.
    var amp_n = 0.68;
    var amp_a = 0.12;
    var amp_r = 0.16;
    if cat == Q3_SURF_WOOD {
        amp_n = 0.94;
        amp_a = 0.15;
        amp_r = 0.20;
    } else if cat == Q3_SURF_STONE {
        amp_n = 0.94;
        amp_a = 0.14;
        amp_r = 0.22;
    } else if cat == Q3_SURF_DIRT {
        amp_n = 0.88;
        amp_a = 0.12;
        amp_r = 0.20;
    } else if cat == Q3_SURF_SNOW {
        amp_n = 0.72;
        amp_a = 0.10;
        amp_r = 0.22;
    } else if cat == Q3_SURF_METAL {
        amp_n = 0.56;
        amp_a = 0.10;
        amp_r = 0.26;
    } else if cat == Q3_SURF_CLOTH {
        amp_n = 0.52;
        amp_a = 0.12;
        amp_r = 0.16;
    }

    var a_acc = 0.0;
    var r_acc = 0.0;
    var n_acc = vec3<f32>(0.0);

    // Y-dominant (XZ floor / slope)
    if tw.y > 0.02 {
        let d = q3_detail_plane_2d(world_pos.xz, world_dx.xz, world_dy.xz, cat, med_w, fine_w, use_atlas);
        let sy = select(-1.0, 1.0, n.y >= 0.0);
        a_acc += d.z * tw.y;
        r_acc += d.w * tw.y;
        n_acc += vec3<f32>(-d.x * sy, 0.0, -d.y * sy) * tw.y;
    }
    // X-dominant (ZY vertical wall / trunk side; .y = world vertical)
    if tw.x > 0.02 {
        let d = q3_detail_plane_2d(world_pos.zy, world_dx.zy, world_dy.zy, cat, med_w, fine_w, use_atlas);
        let sx = select(-1.0, 1.0, n.x >= 0.0);
        a_acc += d.z * tw.x;
        r_acc += d.w * tw.x;
        n_acc += vec3<f32>(0.0, -d.y * sx, -d.x * sx) * tw.x;
    }
    // Z-dominant (XY vertical wall / trunk side; .y = world vertical)
    if tw.z > 0.02 {
        let d = q3_detail_plane_2d(world_pos.xy, world_dx.xy, world_dy.xy, cat, med_w, fine_w, use_atlas);
        let sz = select(-1.0, 1.0, n.z >= 0.0);
        a_acc += d.z * tw.z;
        r_acc += d.w * tw.z;
        n_acc += vec3<f32>(-d.x * sz, -d.y * sz, 0.0) * tw.z;
    }

    // Project gradient onto the surface tangent plane and bound slope spikes on sharp ridges.
    n_acc -= n * dot(n_acc, n);
    let n_len = length(n_acc);
    if n_len > 1.25 {
        n_acc *= 1.25 / n_len;
    }

    return Q3MicroDetail(n_acc * amp_n, r_acc * amp_r, a_acc * amp_a);
}

// #194 Single rotated grid layer for concentric raindrop ripples in world XZ space.
// Each drop is a compact expanding wave packet that is exactly zero outside its ring and at the
// cell border: any residual slope left across the whole cell shows up as bright square tiles on
// low-roughness wet ground (specular amplifies tiny normal offsets).
@if(!Q3_CLASSIC)
fn q3_rain_ripple_layer(p: vec2<f32>, time_sec: f32, speed: f32, seed: vec2<f32>) -> vec2<f32> {
    let cell = floor(p);
    let local = fract(p) - vec2<f32>(0.5);
    let h = q3_hash21(cell + seed);
    if h < 0.32 {
        return vec2<f32>(0.0);
    }
    let phase = fract(time_sec * speed + h * 7.13);
    let center = (vec2<f32>(
        q3_hash21(cell + seed + vec2<f32>(13.1, 7.7)),
        q3_hash21(cell + seed + vec2<f32>(3.7, 19.3)),
    ) - vec2<f32>(0.5)) * 0.54;
    let dvec = local - center;
    let dist = length(dvec);
    // Distance from the drop centre to the nearest cell edge (>= 0.23 for the 0.54 jitter).
    let max_r = 0.5 - max(abs(center.x), abs(center.y));
    let radius = phase * (max_r - 0.07);
    let d = dist - radius;
    let packet = exp(-(d * d) * 900.0);
    let edge = 1.0 - smoothstep(max_r - 0.05, max_r, dist);
    let ring = sin(d * 70.0) * packet * edge * (1.0 - phase) * smoothstep(0.0, 0.12, phase);
    let dir = select(vec2<f32>(0.0), dvec / max(dist, 1e-4), dist > 1e-4);
    return dir * ring;
}

// #194 Animated concentric raindrop ripples in world XZ space (two rotated irrational-frequency
// layers break up axis-aligned rows of synchronized rings).
@if(!Q3_CLASSIC)
fn q3_rain_ripples(world_xz: vec2<f32>, time_sec: f32) -> vec2<f32> {
    let p0 = world_xz * 0.043;
    let r0 = q3_rain_ripple_layer(p0, time_sec, 1.32, vec2<f32>(0.0, 0.0));
    let rot = mat2x2<f32>(0.8, -0.6, 0.6, 0.8);
    let p1 = (rot * world_xz) * 0.061 + vec2<f32>(17.3, 9.1);
    let r1_rot = q3_rain_ripple_layer(p1, time_sec, 1.57, vec2<f32>(41.7, 23.9));
    // Rotate the second layer's tangent gradient back into world XZ space.
    let r1 = vec2<f32>(r1_rot.x * 0.8 + r1_rot.y * 0.6, -r1_rot.x * 0.6 + r1_rot.y * 0.8);
    return (r0 + r1 * 0.82) * 0.14;
}

// #196 Procedural sunlit underwater caustics pattern in world space.
@if(!Q3_CLASSIC)
fn q3_caustics(world_xz: vec2<f32>, time_sec: f32) -> f32 {
    return q3_water_caustics(world_xz, time_sec);
}

// Atmospheric sky / horizon reflection fallback for water when SSR misses or is off-screen.
// Builds a contrasted sky-to-horizon gradient (modulated by Visual Lab sky probe when active,
// subtle overcast cloud structure, and soft lower-horizon fog blending) instead of replacing
// grazing reflections with flat bright fog colour (#5).
@if(Q3_WATER && !PREPASS_PIPELINE)
fn q3_water_sky_fallback(
    refl_dir: vec3<f32>,
    exp_flags: u32,
    exp_sky_tint: vec3<f32>,
    ibl_intensity: f32,
    ibl_w: f32,
) -> vec3<f32> {
    let elev = clamp(refl_dir.y, 0.0, 1.0);
    let ambient_lin = lights.ambient_color.rgb * view.exposure;
    // Calibrate from `GlobalAmbientLight` (~0.90 linear) down to physical overcast sky luminance
    // so overcast oceans keep moody slate depth instead of washing out to cream-white.
    let base_sky = clamp(
        ambient_lin * vec3<f32>(0.11, 0.14, 0.18),
        vec3<f32>(0.02),
        vec3<f32>(0.16),
    );
    var horizon = base_sky * vec3<f32>(1.06, 1.08, 1.10);
    var zenith = base_sky * vec3<f32>(0.54, 0.64, 0.82);

    if (exp_flags & Q3_EXP_IBL) != 0u {
        let ibl_tint = clamp(
            exp_sky_tint * clamp(0.45 + 0.45 * ibl_intensity, 0.0, 1.2) * mix(0.25, 1.0, ibl_w),
            vec3<f32>(0.02),
            vec3<f32>(0.36),
        );
        horizon = mix(horizon, ibl_tint * vec3<f32>(0.88, 0.93, 1.00), 0.65);
        zenith = mix(zenith, ibl_tint * vec3<f32>(0.50, 0.60, 0.78), 0.72);
    }

    // Softly tint only the lower horizon band with active map fog rather than overriding the
    // whole sky reflection with flat fog colour.
@if(DISTANCE_FOG) {
    if fog.mode != 0u && fog.base_color.a > 0.0 {
        let fog_horizon = clamp(fog.base_color.rgb * 0.65, vec3<f32>(0.02), vec3<f32>(0.22));
        let fog_mix = 0.42 * fog.base_color.a;
        horizon = mix(horizon, fog_horizon, fog_mix);
        zenith = mix(zenith, fog_horizon * vec3<f32>(0.56, 0.64, 0.78), fog_mix * 0.40);
    }
}

    // Subtle overcast cloud-deck luminance variation breaks flat grazing reflections.
    let cloud_uv = refl_dir.xz / max(elev + 0.28, 0.28) * 0.85;
    let cloud_var = q3_noise2(cloud_uv) * 0.65
        + q3_noise2(cloud_uv * 2.3 + vec2<f32>(4.7, 9.1)) * 0.35;
    let cloud_shade = mix(0.78, 1.16, cloud_var);

    var sky = mix(horizon, zenith, pow(elev, 0.52)) * cloud_shade;
    // Crisp sun-glow scatter along the reflection vector toward the primary directional light.
    if lights.n_directional_lights > 0u {
        let sun = lights.directional_lights[0];
        let sun_dir = q3_safe_normalize(sun.direction_to_light, vec3<f32>(0.0, 1.0, 0.0));
        let sun_align = max(dot(refl_dir, sun_dir), 0.0);
        let sun_col = clamp(sun.color.rgb * view.exposure * 0.22, vec3<f32>(0.0), vec3<f32>(1.4));
        sky += sun_col * pow(sun_align, 14.0) * 0.38;
    }
    return sky;
}

// In-shader raymarched Screen-Space Reflections (SSR) directly on transparent water using
// Bevy's opaque `view_transmission_texture` and `DepthPrepass` (Bevy's built-in deferred SSR
// does not cover forward `AlphaMode::Blend` water). Returns `rgb` = reflected colour (post-
// exposure linear) and `a` = confidence in `[0, 1]`.
@if(Q3_WATER && !PREPASS_PIPELINE && VIEW_TRANSMISSION_TEXTURE && DEPTH_PREPASS)
fn q3_water_ssr(
    world_pos: vec3<f32>,
    refl_dir: vec3<f32>,
    frag_xy: vec2<f32>,
    full_size: vec2<f32>,
    water_view_z: f32,
    cam_dist: f32,
) -> vec4<f32> {
    let vp_origin = view.viewport.xy;
    let vp_size = max(view.viewport.zw, vec2<f32>(1.0));
    let view_forward = -q3_safe_normalize(view.world_from_view[2].xyz, vec3<f32>(0.0, 0.0, -1.0));
    let facing = dot(refl_dir, view_forward);
    if facing < -0.15 {
        return vec4<f32>(0.0);
    }

    // Interleaved gradient noise jitter breaks up visible raymarch step banding.
    let ign = fract(52.9829189 * fract(dot(frag_xy, vec2<f32>(0.06711056, 0.00583715))));

    // Project ray origin and direction into clip space once before marching so both the coarse
    // march and binary refinement step linearly in clip space without per-step mat4x4 multiplies.
    let clip_origin = view.clip_from_world * vec4<f32>(world_pos, 1.0);
    let clip_dir = view.clip_from_world * vec4<f32>(refl_dir, 0.0);

    let step_t = smoothstep(600.0, 2600.0, cam_dist);
    let max_steps = u32(round(mix(32.0, 16.0, step_t)));

    var t = 4.0 + ign * 6.0;
    var prev_t = 0.0;
    var step_len = max(8.0, water_view_z * 0.014) * mix(1.0, 1.35, step_t);
    var hit = false;
    var hit_uv = vec2<f32>(0.0);
    var hit_thick_fade = 0.0;

    for (var i = 0u; i < max_steps; i = i + 1u) {
        let clip = clip_origin + clip_dir * t;
        if clip.w <= 0.001 {
            break;
        }
        let ndc = clip.xyz / clip.w;
        let vp_uv = ndc_to_uv(ndc.xy);
        if any(vp_uv < vec2<f32>(0.0)) || any(vp_uv > vec2<f32>(1.0)) {
            break;
        }
        let sample_frag = vp_uv * vp_size + vp_origin;
        let scene_ndc = prepass_depth(vec4<f32>(sample_frag, 0.0, 0.0), 0u);
        if scene_ndc > 1e-6 && ndc.z > 1e-6 {
            let ray_z = abs(depth_ndc_to_view_z(ndc.z));
            let scene_z = abs(depth_ndc_to_view_z(scene_ndc));
            let diff = ray_z - scene_z;
            let thickness = max(22.0, step_len * 1.4);
            if diff >= 0.0 && diff < thickness && scene_z > 2.0 {
                // Reject underwater/below-water-plane geometry so seabed never reflects upward.
                let hit_world = position_ndc_to_world(vec3<f32>(ndc.xy, scene_ndc));
                if hit_world.y >= world_pos.y - 4.0 {
                    var lo = prev_t;
                    var hi = t;
                    var best_uv = sample_frag / full_size;
                    for (var b = 0u; b < 4u; b = b + 1u) {
                        let mid = 0.5 * (lo + hi);
                        let mclip = clip_origin + clip_dir * mid;
                        if mclip.w <= 0.001 {
                            break;
                        }
                        let mndc = mclip.xyz / mclip.w;
                        let muv = ndc_to_uv(mndc.xy);
                        if any(muv < vec2<f32>(0.0)) || any(muv > vec2<f32>(1.0)) {
                            break;
                        }
                        let mfrag = muv * vp_size + vp_origin;
                        let mscene = prepass_depth(vec4<f32>(mfrag, 0.0, 0.0), 0u);
                        if mscene > 1e-6 && mndc.z > 1e-6 {
                            let mray_z = abs(depth_ndc_to_view_z(mndc.z));
                            let mscene_z = abs(depth_ndc_to_view_z(mscene));
                            if mray_z >= mscene_z {
                                hi = mid;
                                best_uv = mfrag / full_size;
                            } else {
                                lo = mid;
                            }
                        } else {
                            lo = mid;
                        }
                    }
                    hit_uv = best_uv;
                    hit_thick_fade = 1.0 - smoothstep(thickness * 0.45, thickness, diff);
                    hit = true;
                    break;
                }
            }
        }

        prev_t = t;
        t += step_len;
        step_len *= 1.11;
    }

    let facing_fade = smoothstep(-0.15, 0.25, facing);
    if hit {
        let hit_vp_uv = (hit_uv * full_size - vp_origin) / vp_size;
        let edge_xy = min(hit_vp_uv, vec2<f32>(1.0) - hit_vp_uv);
        let edge_fade = smoothstep(0.0, 0.10, min(edge_xy.x, edge_xy.y));
        let col = textureSampleLevel(
            view_transmission_texture,
            view_transmission_sampler,
            clamp(hit_uv, vec2<f32>(0.001), vec2<f32>(0.999)),
            0.0,
        ).rgb;
        return vec4<f32>(col, edge_fade * facing_fade * hit_thick_fade);
    }

    return vec4<f32>(0.0);
}

// 2x2 mip-0 `SkyCeilingMap` texel footprint around Bevy `(x, z)`, fetched with `textureLoad`
// (valid after discards, requires no sampler `#343`). Components are ordered `(00, 10, 01, 11)`.
struct Q3CeilingTaps {
    // Ceiling height (Bevy Y) per texel; only meaningful where `valid` is set.
    heights: vec4<f32>,
    // `1.0` where the texel holds geometry (`g >= 0.5`), `0.0` for the empty sentinel.
    valid: vec4<f32>,
    // Plain bilinear weights of the four texels (sum to 1).
    weights: vec4<f32>,
    // World-space size of one ceiling texel along its longer axis.
    cell_span: f32,
}

@if(!Q3_CLASSIC)
fn q3_ceiling_taps(world_xz: vec2<f32>) -> Q3CeilingTaps {
@if(BINDLESS)
    let q3 = &q3_array[q3_data_idx];
@else
    let q3 = &q3_uniform;
@if(BINDLESS)
    let ceil_tex = bindless_textures_2d[q3_indices[q3_slot].ceiling_texture];
@else
    let ceil_tex = q3_ceiling_texture;
    let scene_bounds = q3_scene_ceiling_bounds();
    let ceil_bounds = select(
        (*q3).exp_ceiling_bounds,
        scene_bounds,
        scene_bounds.z > 1e-6 && scene_bounds.w > 1e-6,
    );
    let ceil_dims = vec2<i32>(textureDimensions(ceil_tex));
    let ceil_dims_f = max(vec2<f32>(ceil_dims), vec2<f32>(1.0));
    let ceil_uv = clamp(
        vec2<f32>(
            (world_xz.x - ceil_bounds.x) * ceil_bounds.z,
            (world_xz.y - ceil_bounds.y) * ceil_bounds.w,
        ),
        vec2<f32>(0.0),
        vec2<f32>(1.0),
    );
    let texel_pos = ceil_uv * ceil_dims_f - vec2<f32>(0.5);
    let base = vec2<i32>(floor(texel_pos));
    let f = clamp(texel_pos - vec2<f32>(base), vec2<f32>(0.0), vec2<f32>(1.0));
    let max_c = max(ceil_dims - vec2<i32>(1), vec2<i32>(0));
    let s00 = textureLoad(ceil_tex, clamp(base, vec2<i32>(0), max_c), 0);
    let s10 = textureLoad(ceil_tex, clamp(base + vec2<i32>(1, 0), vec2<i32>(0), max_c), 0);
    let s01 = textureLoad(ceil_tex, clamp(base + vec2<i32>(0, 1), vec2<i32>(0), max_c), 0);
    let s11 = textureLoad(ceil_tex, clamp(base + vec2<i32>(1, 1), vec2<i32>(0), max_c), 0);
    let cell_w = select(
        32.0,
        1.0 / (ceil_dims_f.x * ceil_bounds.z),
        ceil_bounds.z > 1e-6,
    );
    let cell_d = select(
        32.0,
        1.0 / (ceil_dims_f.y * ceil_bounds.w),
        ceil_bounds.w > 1e-6,
    );
    return Q3CeilingTaps(
        vec4<f32>(s00.r, s10.r, s01.r, s11.r),
        step(vec4<f32>(0.5), vec4<f32>(s00.g, s10.g, s01.g, s11.g)),
        vec4<f32>((1.0 - f.x) * (1.0 - f.y), f.x * (1.0 - f.y), (1.0 - f.x) * f.y, f.x * f.y),
        max(cell_w, cell_d),
    );
}

// Lazily computes the rigid local frame (`surface_axes`, `surface_pos`) for dynamic models only
// when micro-detail, rain puddles, material realism, or night dew actually consume it.
@if(!Q3_CLASSIC && VERTEX_OUTPUT_INSTANCE_INDEX)
fn q3_ensure_dynamic_surface_frame(
    instance_index: u32,
    is_dyn_model: bool,
    ready: ptr<function, bool>,
    surface_axes: ptr<function, mat3x3<f32>>,
    surface_pos: ptr<function, vec3<f32>>,
) {
    if *ready || !is_dyn_model {
        return;
    }
    *ready = true;
    let model = mesh_functions::get_world_from_local(instance_index);
    let axes = mat3x3<f32>(
        q3_safe_normalize(model[0].xyz, (*surface_axes)[0]),
        q3_safe_normalize(model[1].xyz, (*surface_axes)[1]),
        q3_safe_normalize(model[2].xyz, (*surface_axes)[2]),
    );
    *surface_axes = axes;
    *surface_pos = transpose(axes) * (*surface_pos - model[3].xyz);
}

// Lazily loads the fragment's shared 2x2 `SkyCeilingMap` taps once per fragment so IBL shelter,
// hybrid outdoor masking, and rain exposure reuse the same 4 `Rgba16Float` loads instead of
// issuing 8-12 duplicate `textureLoad`s. Offsets slightly along the horizontal geometric normal
// so exterior walls probe the open street column while interior walls probe inward (on flat
// floors `world_normal.xz == 0`, matching `world_pos.xz` exactly).
@if(!Q3_CLASSIC)
fn q3_ensure_ceiling_taps(
    cached: ptr<function, Q3CeilingTaps>,
    loaded: ptr<function, bool>,
    world_pos: vec3<f32>,
    world_normal: vec3<f32>,
) -> bool {
@if(BINDLESS)
    let q3 = &q3_array[q3_data_idx];
@else
    let q3 = &q3_uniform;
    if (*q3).exp_interior_probe.a < 0.5 {
        return false;
    }
    if !(*loaded) {
        *cached = q3_ceiling_taps(world_pos.xz + world_normal.xz * 10.0);
        *loaded = true;
    }
    return true;
}

// #10 SkyCeilingMap shelter factor in [0, 1] (`1` = open sky / exposed exterior, `0` = sheltered
// under a solid bunker/tunnel roof) evaluated from pre-fetched `SkyCeilingMap` taps. Pads
// vertical clearance by `tan(slope) * cell_span` so sloped hills never self-shelter.
// CPU reference: `ibl_shelter_factor` in `render/visual_lab/materials.rs`.
@if(!Q3_CLASSIC)
fn q3_ibl_shelter_factor(
    taps: Q3CeilingTaps,
    world_pos: vec3<f32>,
    world_normal: vec3<f32>,
) -> f32 {
    let w = taps.weights * taps.valid;
    let w_sum = w.x + w.y + w.z + w.w;
    if w_sum < 1e-4 {
        return 1.0;
    }
    let ceil_y = dot(taps.heights, w) / w_sum;
    let slope_tan = min(length(world_normal.xz) / max(abs(world_normal.y), 0.25), 2.5);
    let slope_pad = slope_tan * taps.cell_span * 1.15;
    let depth_below = ceil_y - world_pos.y - slope_pad;
    return 1.0 - smoothstep(12.0, 48.0, depth_below);
}

// Hybrid-sun outdoor mask in [0, 1] (`1` = open sky, `0` = under a roof). Runs the same clearance
// test as `q3_ibl_shelter_factor`, but per `SkyCeilingMap` texel, and blends the four *results*
// bilinearly (percentage-closer style) instead of testing one interpolated height. Texels without
// geometry count as open sky.
@if(!Q3_CLASSIC)
fn q3_hybrid_outdoor_factor(
    taps: Q3CeilingTaps,
    world_pos: vec3<f32>,
    world_normal: vec3<f32>,
) -> f32 {
    let slope_tan = min(length(world_normal.xz) / max(abs(world_normal.y), 0.25), 2.5);
    let slope_pad = slope_tan * taps.cell_span * 1.15;
    let depth_below = taps.heights - vec4<f32>(world_pos.y + slope_pad);
    let sheltered = smoothstep(vec4<f32>(12.0), vec4<f32>(48.0), depth_below) * taps.valid;
    return 1.0 - dot(sheltered, taps.weights);
}

// #194 Rain exposure in [0, 1] (`1` = open to the sky, `0` = dry under a roof) of an up-facing
// surface: the `WEATHER_EXPOSURE_MARGIN` clearance test (CPU reference: `weather_surface_exposed`
// in `visual_lab/materials.rs`) run per `SkyCeilingMap` texel with the four *results* blended
// bilinearly, reusing the fragment's cached `SkyCeilingMap` taps.
@if(!Q3_CLASSIC)
fn q3_rain_exposure_factor(
    taps: Q3CeilingTaps,
    world_pos: vec3<f32>,
    world_normal: vec3<f32>,
) -> f32 {
    let slope_tan = min(length(world_normal.xz) / max(abs(world_normal.y), 0.25), 2.5);
    let slope_pad = slope_tan * taps.cell_span * 1.15;
    let depth_below = taps.heights - vec4<f32>(world_pos.y + slope_pad);
    let sheltered = smoothstep(vec4<f32>(12.0), vec4<f32>(28.0), depth_below) * taps.valid;
    return 1.0 - dot(sheltered, taps.weights);
}

// Hybrid-sun baked-sun weight in [0, 1] from the decoded lightmap texel luminance (linear, `1.0`
// = the stock overbright ceiling): `0` on texels holding only baked ambient / sky fill (baked
// shadow), `1` on texels that hold baked direct sunlight. Only the latter carry sun energy the
// real-time CSM sun replaces, so only they may be attenuated; darkening baked shadow as well has
// nothing to compensate it and makes the outdoor mask's boundary visible on the ground.
@if(!Q3_CLASSIC)
fn q3_hybrid_baked_sun_weight(baked_texel_lum: f32) -> f32 {
    return smoothstep(Q3_HYBRID_BAKED_SUN_LO, Q3_HYBRID_BAKED_SUN_HI, baked_texel_lum);
}

// #188 / #10 Local baked-light linear luminance sample for IBL weighting and interior bounce
// scaling (negative `.x` when no baked light information exists).
@if(!Q3_CLASSIC)
fn q3_local_baked_light(
    lightmap_light: vec3<f32>,
    vcol: vec3<f32>,
    lg_override: vec3<f32>,
) -> vec3<f32> {
@if(BINDLESS)
    let q3 = &q3_array[q3_data_idx];
@else
    let q3 = &q3_uniform;
    if lg_override.x >= 0.0 {
        return lg_override;
    }
    if ((*q3).flags & Q3_FLAG_HAS_LIGHTMAP) != 0u {
        return lightmap_light * view.exposure;
    }
    if ((*q3).flags & Q3_FLAG_VERTEX_LIGHT) != 0u {
        return vcol * (*q3).light_params.x * view.exposure;
    }
    if (*q3).exp_lg_ambient.a > 0.75 {
        return (*q3).exp_lg_ambient.rgb + (*q3).exp_lg_directed.rgb * 0.5;
    }
    if (*q3).exp_lg_ambient.a > 0.1 {
        return (*q3).exp_lg_ambient.rgb;
    }
    return vec3<f32>(-1.0);
}

// #188 / #10 Local outdoor sky IBL weight in [0, 1] using a pre-fetched `SkyCeilingMap` shelter
// factor so each fragment only samples the ceiling map once.
@if(!Q3_CLASSIC)
fn q3_ibl_local_weight_with_shelter(
    lightmap_light: vec3<f32>,
    vcol: vec3<f32>,
    shelter: f32,
    lg_override: vec3<f32>,
) -> f32 {
    let baked = q3_local_baked_light(lightmap_light, vcol, lg_override);
    var lum_w = 1.0;
    if baked.x >= 0.0 {
        let lum = dot(max(baked, vec3<f32>(0.0)), vec3<f32>(0.2126, 0.7152, 0.0722));
        lum_w = smoothstep(0.01, 0.35, lum);
    }
    return lum_w * shelter;
}

// #10 Low-frequency sheltered interior reflection probe bounce specular (post-exposure linear).
// Supplies warm/cool bunker bounce reflections driven by the map's derived interior lightgrid
// probe + local baked irradiance when `ibl_w` is low so bunker steel reflects the bunker interior
// instead of turning pitch black or leaking outdoor sky.
@if(!Q3_CLASSIC)
fn q3_interior_ibl_specular(
    n_detail: vec3<f32>,
    view_dir: vec3<f32>,
    perceptual_roughness: f32,
    metallic: f32,
    base_color: vec3<f32>,
    reflectance: vec3<f32>,
    probe_radiance: vec3<f32>,
    local_baked: vec3<f32>,
    ibl_intensity: f32,
    shelter_weight: f32,
    spec_occlusion: f32,
) -> vec3<f32> {
    if shelter_weight <= 0.005 || spec_occlusion <= 0.005 {
        return vec3<f32>(0.0);
    }
    let m = clamp(metallic, 0.0, 1.0);
    let rough = clamp(perceptual_roughness, 0.089, 1.0);
    let ndotv = clamp(dot(n_detail, view_dir), 0.0, 1.0);
    let f0_dielectric = 0.16 * reflectance * reflectance;
    let f0 = mix(f0_dielectric, max(base_color, vec3<f32>(0.0)), m);
    // Micro-occluded grazing attenuation (Frostbite / Filament `f90`): prevents near-black
    // metallic textures from picking up an unphysical pure-white Fresnel rim at grazing angles.
    let f90 = clamp(dot(f0, vec3<f32>(50.0 * 0.33)), 0.0, 1.0);
    let one_minus_nv = 1.0 - ndotv;
    let om2 = one_minus_nv * one_minus_nv;
    let rough_gloss = (1.0 - rough) * (1.0 - rough);
    let fresnel_env = f0 + (max(vec3<f32>(f90 * rough_gloss), f0) - f0) * (om2 * om2 * one_minus_nv);

    // Subtle ceiling-vs-floor reflection gradient so bunker steel shifts convincingly with camera angle.
    let refl_dir = reflect(-view_dir, n_detail);
    let hemi = mix(0.58, 1.18, clamp(refl_dir.y * 0.5 + 0.5, 0.0, 1.0));
    let probe = max(probe_radiance, vec3<f32>(0.02));
    var local_rad = probe;
    if local_baked.x >= 0.0 {
        let local_lum = dot(max(local_baked, vec3<f32>(0.0)), vec3<f32>(0.2126, 0.7152, 0.0722));
        let dark_atten = smoothstep(0.01, 0.14, local_lum);
        let clamped_local = clamp(local_baked, probe * 0.45, vec3<f32>(0.45));
        local_rad = mix(max(local_baked, vec3<f32>(0.0)), mix(probe, clamped_local, 0.55), dark_atten);
    }
    let rough_atten = 1.0 - 0.55 * rough * rough;
    let gain = (0.45 + 0.55 * clamp(ibl_intensity, 0.0, 2.0)) * shelter_weight * spec_occlusion;
    return fresnel_env * local_rad * (hemi * rough_atten * gain);
}

// #193 Lightweight 6-step Parallax Occlusion Mapping offset in UV space with linear
// intersection refinement and explicit-gradient mip sampling.
@if(Q3_POM)
fn q3_pom_uv_offset(
    uv: vec2<f32>,
    uv_dx: vec2<f32>,
    uv_dy: vec2<f32>,
    view_dir_world: vec3<f32>,
    world_normal: vec3<f32>,
    world_tangent: vec4<f32>,
    scale: f32,
) -> vec2<f32> {
    let n_len_sq = dot(world_normal, world_normal);
    let t_len_sq = dot(world_tangent.xyz, world_tangent.xyz);
    if !(n_len_sq > 1e-8) || !(t_len_sq > 1e-8) {
        return vec2<f32>(0.0);
    }
    let n = world_normal * inverseSqrt(n_len_sq);
    let t = world_tangent.xyz * inverseSqrt(t_len_sq);
    let b_raw = cross(n, t);
    let b_len_sq = dot(b_raw, b_raw);
    if !(b_len_sq > 1e-8) {
        return vec2<f32>(0.0);
    }
    let b = (b_raw * inverseSqrt(b_len_sq)) * world_tangent.w;
    let view_ts = vec3<f32>(dot(view_dir_world, t), dot(view_dir_world, b), dot(view_dir_world, n));
    if !(view_ts.z > 0.22) {
        return vec2<f32>(0.0);
    }
    let grazing_fade = smoothstep(0.22, 0.55, view_ts.z);
    let max_shift = clamp(scale * grazing_fade, 0.0, 0.035);
    let p = (view_ts.xy / max(view_ts.z, 0.25)) * max_shift;
    let step_uv = p / 6.0;
    let step_layer = 1.0 / 6.0;

    var cur_uv = uv;
    var prev_uv = uv;
    var cur_layer = 0.0;
@if(BINDLESS)
    let height_tex = bindless_textures_2d[q3_indices[q3_slot].height_texture];
@else
    let height_tex = q3_height_texture;
@if(BINDLESS)
    let height_samp = bindless_samplers_filtering[material_indices[q3_slot].base_color_sampler];
@else
    let height_samp = pbr_bindings::base_color_sampler;
    var cur_h = 1.0 - textureSampleGrad(
        height_tex,
        height_samp,
        cur_uv,
        uv_dx,
        uv_dy,
    ).r;
    var prev_h = cur_h;
    for (var i = 0u; i < 6u; i = i + 1u) {
        if cur_layer >= cur_h {
            break;
        }
        prev_uv = cur_uv;
        prev_h = cur_h;
        cur_uv -= step_uv;
        cur_h = 1.0 - textureSampleGrad(
            height_tex,
            height_samp,
            cur_uv,
            uv_dx,
            uv_dy,
        ).r;
        cur_layer += step_layer;
    }
    let after_depth = cur_h - cur_layer;
    let before_depth = prev_h - (cur_layer - step_layer);
    let denom = after_depth - before_depth;
    var final_uv = cur_uv;
    if cur_layer > 0.0 && after_depth <= 0.0 && abs(denom) > 1e-5 {
        let weight = clamp(after_depth / denom, 0.0, 1.0);
        final_uv = mix(cur_uv, prev_uv, weight);
    }
    return clamp(final_uv - uv, vec2<f32>(-0.04), vec2<f32>(0.04));
}

// #9 Samples the baked directional deluxemap atlas page using the mesh's lightmap UV rect.
@if(!Q3_CLASSIC && (!PREPASS_PIPELINE || DEFERRED_PREPASS) && LIGHTMAP)
fn q3_sample_deluxemap(uv_lm: vec2<f32>, instance_index: u32) -> vec4<f32> {
    let packed_uv_rect = mesh[instance_index].lightmap_uv_rect;
    let uv_rect = vec4<f32>(
        unpack2x16unorm(packed_uv_rect.x),
        unpack2x16unorm(packed_uv_rect.y),
    );
    let page_uv = mix(uv_rect.xy, uv_rect.zw, uv_lm);
@if(BINDLESS)
    let deluxe_tex = bindless_textures_2d[q3_indices[q3_slot].deluxemap_texture];
@else
    let deluxe_tex = q3_deluxemap_texture;
@if(BINDLESS)
    let deluxe_samp = bindless_samplers_filtering[material_indices[q3_slot].base_color_sampler];
@else
    let deluxe_samp = pbr_bindings::base_color_sampler;
    let dims = max(vec2<f32>(textureDimensions(deluxe_tex)), vec2<f32>(1.0));
    let half_px = vec2<f32>(0.5) / dims;
    let safe_uv = clamp(page_uv, half_px, vec2<f32>(1.0) - half_px);
    return textureSampleLevel(deluxe_tex, deluxe_samp, safe_uv, 0.0);
}

// #9 Zero-flat-shift normal-difference diffuse modulation (CPU mirror: `deluxemap_diffuse_mod`).
// Equals exactly `1.0` whenever `n_detail == n_geom`, preserving Q3Map2's baked wall brightness
// and shadow shapes while unlocking crisp grazing normal-map relief on brick/stone/bunkers.
@if(!Q3_CLASSIC)
fn q3_deluxemap_diffuse_mod(
    n_geom: vec3<f32>,
    n_detail: vec3<f32>,
    light_dir: vec3<f32>,
    directionality: f32,
) -> f32 {
    let ndotl_geom = max(dot(n_geom, light_dir), 0.0);
    let ndotl_detail = max(dot(n_detail, light_dir), 0.0);
    return clamp(
        1.0 + Q3_DELUXE_DIFFUSE_K * directionality * (ndotl_detail - ndotl_geom),
        Q3_DELUXE_DIFFUSE_MIN,
        Q3_DELUXE_DIFFUSE_MAX,
    );
}

// #9 Physically-based Cook-Torrance GGX specular lobe driven by baked directional lightmap
// radiance (CPU mirror: `deluxemap_ggx_specular`). Keeps rough rock/sand matte while giving
// metallic girders and wet stone realistic specular highlights from baked indoor/outdoor lights.
@if(!Q3_CLASSIC)
fn q3_deluxemap_ggx_specular(
    n_detail: vec3<f32>,
    view_dir: vec3<f32>,
    light_dir: vec3<f32>,
    lightmap_irradiance: vec3<f32>,
    directionality: f32,
    perceptual_roughness: f32,
    metallic: f32,
    base_color: vec3<f32>,
    reflectance: vec3<f32>,
) -> vec3<f32> {
    let d = clamp(directionality, 0.0, 1.0);
    if d <= 1e-4 {
        return vec3<f32>(0.0);
    }
    let ndotl = max(dot(n_detail, light_dir), 0.0);
    if ndotl <= 1e-4 {
        return vec3<f32>(0.0);
    }
    let ndotv = max(dot(n_detail, view_dir), 1e-4);
    let h = q3_safe_normalize(light_dir + view_dir, n_detail);
    let ndoth = max(dot(n_detail, h), 0.0);
    let vdoth = max(dot(view_dir, h), 0.0);

    let rough = clamp(perceptual_roughness, 0.089, 1.0);
    let alpha = max(rough * rough, Q3_DELUXE_SPEC_ALPHA_MIN);
    let alpha2 = alpha * alpha;

    // Trowbridge-Reitz GGX normal distribution.
    let denom = ndoth * ndoth * (alpha2 - 1.0) + 1.0;
    let ndf = alpha2 / max(Q3_PI * denom * denom, 1e-6);

    // Height-correlated Smith-GGX visibility term.
    let ggx_v = ndotl * sqrt(ndotv * ndotv * (1.0 - alpha2) + alpha2);
    let ggx_l = ndotv * sqrt(ndotl * ndotl * (1.0 - alpha2) + alpha2);
    let vis = 0.5 / max(ggx_v + ggx_l, 1e-5);

    // Schlick Fresnel matching Bevy's dielectric F0 = 0.16 * reflectance^2.
    let m = clamp(metallic, 0.0, 1.0);
    let f0_dielectric = 0.16 * reflectance * reflectance;
    let f0 = mix(f0_dielectric, max(base_color, vec3<f32>(0.0)), m);
    let one_minus_vh = clamp(1.0 - vdoth, 0.0, 1.0);
    let om2 = one_minus_vh * one_minus_vh;
    let fresnel = f0 + (vec3<f32>(1.0) - f0) * (om2 * om2 * one_minus_vh);

    // Gently damp dielectric sheen on very rough stone/sand so matte rock stays matte.
    let matte_damp = 1.0 - smoothstep(0.78, 0.96, rough) * 0.65 * (1.0 - m);

    let radiance = max(lightmap_irradiance, vec3<f32>(0.0))
        * (d * Q3_PI * Q3_DELUXE_SPEC_SCALE);
    let raw_spec = radiance * fresnel * (ndf * vis * ndotl * matte_damp);
    return min(raw_spec, radiance * 2.5);
}

@if(!PREPASS_PIPELINE || DEFERRED_PREPASS)
@fragment
fn fragment(
    vertex_output: VertexOutput,
    @builtin(front_facing) is_front: bool,
) -> FragmentOutput {
    var in = vertex_output;
@if(BINDLESS) {
    q3_slot = mesh[in.instance_index].material_and_lightmap_bind_group_slot & 0xffffu;
    q3_data_idx = q3_indices[q3_slot].params;
}
@if(BINDLESS)
    let q3 = &q3_array[q3_data_idx];
@else
    let q3 = &q3_uniform;
    let time_sec = q3_stage_time();
    let exp_flags = (*q3).exp_info.x;
    let scene_h0 = q3_scene_header0();
    let scene_night = clamp(scene_h0.x, 0.0, 1.0);
    let scene_overbright = scene_h0.y;
    let uw_medium = u32(max(scene_h0.z, 0.0) + 0.5);
    let scene_fog_count = min(u32(max(scene_h0.w, 0.0) + 0.5), 8u);
    let uw_caustics_on = Q3_CAUSTICS_ENABLED
        && (*q3).runtime.z > 0.05
        && ((*q3).flags & Q3_FLAG_IS_WATER) == 0u
        && (uw_medium > 0u || ((exp_flags & Q3_EXP_UNDERWATER_CAUSTICS) != 0u && (*q3).exp_sky_tint.a > 0.5));
    var cam_dist = 1e9;
    if (exp_flags & (Q3_EXP_POM | Q3_EXP_MICRO_DETAIL | Q3_EXP_WEATHER_SNOW | Q3_EXP_MATERIAL_REALISM | Q3_EXP_AERIAL_PERSPECTIVE)) != 0u
        || (((*q3).flags & Q3_FLAG_IS_WATER) != 0u && (*q3).runtime.z > 0.05)
        || uw_caustics_on
    {
        cam_dist = length(view.world_position - in.world_position.xyz);
    }
    // World-space pixel derivatives evaluated in uniform control flow before any `discard`
    // (`naga` uniformity requirement for `dpdx`/`dpdy` on `MAY_DISCARD` permutations).
@if(!Q3_CLASSIC)
    let world_dx = dpdx(in.world_position.xyz);
@if(!Q3_CLASSIC)
    let world_dy = dpdy(in.world_position.xyz);

    // BSP vertex colours are consumed here according to the Q3 stage semantics instead of
    // StandardMaterial's unconditional albedo multiply.
    var vcol = vec4<f32>(1.0);
@if(VERTEX_COLORS) {
    vcol = in.color;
    in.color = vec4<f32>(1.0);
}
    var ent_rgba = vec4<f32>(1.0);
@if(VERTEX_OUTPUT_INSTANCE_INDEX)
    ent_rgba = q3_entity_color(in.instance_index);

    var uv0 = vec2<f32>(0.0);
    var uv_lm = vec2<f32>(0.0);
@if(VERTEX_UVS_B) {
    uv_lm = in.uv_b;
}

    // `distanceCull` fade, evaluated before any texture work. The `discard` itself follows the
    // last implicit-derivative sample below (naga rejects `textureSample` after a non-uniform
    // `discard`), before compositing, Visual Lab and lighting math.
    var cull_fade = 1.0;
    var culled = false;
@if(Q3_DISTANCE_CULL || MAY_DISCARD) {
    if ((*q3).flags & Q3_FLAG_DISTANCE_CULL) != 0u {
        let view_forward = -q3_safe_normalize(view.world_from_view[2].xyz, vec3<f32>(0.0, 0.0, -1.0));
        let radix = max(uv_lm.x, 1.0);
        let z = dot(in.world_position.xyz - view.world_position, view_forward) * radix;
        cull_fade = ((*q3).fade_params.x - z) * (*q3).fade_params.y;
        culled = cull_fade < (*q3).fade_params.z;
    }
}

    var env_uv = vec2<f32>(0.0);
    if ((*q3).flags & Q3_FLAG_NEEDS_ENV_UV) != 0u {
        env_uv = q3_environment_uv(in.world_position.xyz, in.world_normal);
    }
    // id Tech 3 Z-up position / normal for `tcGen vector` and per-fragment alphaGen modes
    // (normalized inside `q3_ext_gen` only when specular/normalzfade actually needs it).
    let pos_et = q3_bevy_to_et(in.world_position.xyz);
    let n_et = q3_bevy_to_et(in.world_normal);
    var base_env_uv = vec2<f32>(0.0);
    let base_is_env = ((*q3).flags & Q3_FLAG_BASE_TCGEN_ENV) != 0u;
@if(VERTEX_UVS_A) {
    uv0 = in.uv;
    if base_is_env {
        base_env_uv = env_uv;
        if ((*q3).flags & Q3_FLAG_HAS_TC_MOD) != 0u {
            base_env_uv = apply_q3_tcmod(base_env_uv, time_sec);
        }
    } else if ((*q3).flags & Q3_FLAG_HAS_TC_MOD) != 0u {
        let base_ext = (*q3).stage_ext[0].modes.x;
        if (base_ext & Q3_EXT_TCGEN_LIGHTMAP) != 0u {
            in.uv = uv_lm;
        }
        if (base_ext & Q3_EXT_TCGEN_VECTOR) != 0u {
            in.uv = q3_tcgen_vector((*q3).stage_ext[0], pos_et);
        }
        in.uv = apply_q3_tcmod(in.uv, time_sec);
    }

    // #193 Optional Parallax Occlusion Mapping (distance-faded, opaque static walls only).
    // Derivatives are evaluated in uniform control flow (`exp_flags` is uniform) before the
    // per-fragment `cam_dist` gate so `textureSampleGrad` samples the height mip chain.
@if(Q3_POM && VERTEX_TANGENTS) {
    if (exp_flags & Q3_EXP_POM) != 0u {
        let uv_dx = dpdx(in.uv);
        let uv_dy = dpdy(in.uv);
        let pom_max_dist = select(384.0, 720.0, (exp_flags & Q3_EXP_MATERIAL_REALISM) != 0u);
        if cam_dist < pom_max_dist {
            let view_dir = q3_safe_normalize(
                view.world_position - in.world_position.xyz,
                vec3<f32>(0.0, 1.0, 0.0),
            );
            let dist_fade = 1.0 - smoothstep(pom_max_dist * 0.45, pom_max_dist, cam_dist);
            let pom_delta = q3_pom_uv_offset(
                in.uv,
                uv_dx,
                uv_dy,
                view_dir,
                in.world_normal,
                in.world_tangent,
                (*q3).exp_params.y * dist_fade,
            );
            in.uv += pom_delta;
            uv0 += pom_delta;
        }
    }
}
}

    // Sample only active layers under uniform control flow (q3 is var<uniform>) before any
    // non-uniform discard.
@if(Q3_MULTI_LAYER)
    var texel0 = vec4<f32>(1.0);
@if(Q3_MULTI_LAYER)
    var texel1 = vec4<f32>(1.0);
@if(Q3_MULTI_LAYER)
    var texel2 = vec4<f32>(1.0);
@if(Q3_MULTI_LAYER) {
    if (*q3).light_params.y > 0.5 {
        if ((*q3).layers[0].modes.z & Q3_LAYER_ACTIVE) != 0u {
@if(BINDLESS)
            let l0_tex = bindless_textures_2d[q3_indices[q3_slot].layer0_texture];
@else
            let l0_tex = q3_layer0_texture;
@if(BINDLESS)
            let l0_samp = bindless_samplers_filtering[q3_indices[q3_slot].layer0_sampler];
@else
            let l0_samp = q3_layer0_sampler;
            texel0 = textureSample(
                l0_tex,
                l0_samp,
                q3_layer_uv((*q3).layers[0], (*q3).stage_ext[1u], uv0, uv_lm, env_uv, pos_et, time_sec),
            );
        }
        if ((*q3).layers[1].modes.z & Q3_LAYER_ACTIVE) != 0u {
@if(BINDLESS)
            let l1_tex = bindless_textures_2d[q3_indices[q3_slot].layer1_texture];
@else
            let l1_tex = q3_layer1_texture;
@if(BINDLESS)
            let l1_samp = bindless_samplers_filtering[q3_indices[q3_slot].layer1_sampler];
@else
            let l1_samp = q3_layer1_sampler;
            texel1 = textureSample(
                l1_tex,
                l1_samp,
                q3_layer_uv((*q3).layers[1], (*q3).stage_ext[2u], uv0, uv_lm, env_uv, pos_et, time_sec),
            );
        }
        if ((*q3).layers[2].modes.z & Q3_LAYER_ACTIVE) != 0u {
@if(BINDLESS)
            let l2_tex = bindless_textures_2d[q3_indices[q3_slot].layer2_texture];
@else
            let l2_tex = q3_layer2_texture;
@if(BINDLESS)
            let l2_samp = bindless_samplers_filtering[q3_indices[q3_slot].layer2_sampler];
@else
            let l2_samp = q3_layer2_sampler;
            texel2 = textureSample(
                l2_tex,
                l2_samp,
                q3_layer_uv((*q3).layers[2], (*q3).stage_ext[3u], uv0, uv_lm, env_uv, pos_et, time_sec),
            );
        }
    }
}

    // Multi-stage `tcGen environment` base stages (e.g. `road_puddle1`, `metal_wet1`) keep
    // `in.uv = uv0` so normal, roughness, and occlusion maps sample in mesh UV space matching
    // adjacent brushes, while Stage 0's environment map samples separately at `base_env_uv`.
    var base_env_texel = vec4<f32>(1.0);
    var has_base_env_sample = false;
@if(VERTEX_UVS_A) {
    if base_is_env {
@if(BINDLESS)
        let env_pbr_mat = &pbr_bindings::material_array[material_indices[q3_slot].material];
@else
        let env_pbr_mat = &pbr_bindings::material;
        if ((*env_pbr_mat).flags & pbr_types::STANDARD_MATERIAL_FLAGS_BASE_COLOR_TEXTURE_BIT) != 0u {
            let env_tx_uv = ((*env_pbr_mat).uv_transform * vec3<f32>(base_env_uv, 1.0)).xy;
@if(BINDLESS)
            let env_base_tex = bindless_textures_2d[material_indices[q3_slot].base_color_texture];
@else
            let env_base_tex = pbr_bindings::base_color_texture;
@if(BINDLESS)
            let env_base_samp = bindless_samplers_filtering[material_indices[q3_slot].base_color_sampler];
@else
            let env_base_samp = pbr_bindings::base_color_sampler;
            base_env_texel = textureSampleBias(env_base_tex, env_base_samp, env_tx_uv, view.mip_bias);
            has_base_env_sample = true;
        }
    }
}

    var pbr_input = pbr_input_from_standard_material(in, is_front);
    // Double-sided foliage cards carry smooth crown-dome vertex normals pointing outward from the
    // canopy. Bevy's `pbr_input_from_standard_material` negates normals on backfaces (`!is_front`),
    // which turns back-viewed leaf cards pitch dark; restore the outward dome orientation so both
    // sides of a thin leaf cluster share coherent sunlit canopy shading across all LODs.
    if !is_front
        && ((*q3).exp_info.z & Q3_META_ALLOW_FOLIAGE_BACKLIGHT) != 0u
        && (pbr_input.material.flags & pbr_types::STANDARD_MATERIAL_FLAGS_DOUBLE_SIDED_BIT) != 0u
    {
        let dome_n = q3_safe_normalize(in.world_normal, vec3<f32>(0.0, 1.0, 0.0));
        pbr_input.world_normal = dome_n;
        if dot(pbr_input.N, dome_n) < 0.0 {
            pbr_input.N = -pbr_input.N;
        }
    }
    if has_base_env_sample {
@if(BINDLESS)
        let env_mat_tint = pbr_bindings::material_array[material_indices[q3_slot].material].base_color;
@else
        let env_mat_tint = pbr_bindings::material.base_color;
        pbr_input.material.base_color = env_mat_tint * base_env_texel;
    }

@if(Q3_DISTANCE_CULL || MAY_DISCARD) {
    if culled {
        discard;
    }
}

    // Decoded baked lightmap texel luminance (linear, `1.0` = stock overbright ceiling), taken
    // before preset scaling, overbright, deluxemap and AO modulate `lightmap_light`. Bevy returns
    // `texel * lightmap_exposure`, and `light_params.x` mirrors that exposure.
@if(!Q3_CLASSIC)
    let baked_texel_lum = dot(
        max(pbr_input.lightmap_light, vec3<f32>(0.0)),
        vec3<f32>(0.2126, 0.7152, 0.0722),
    ) / max((*q3).light_params.x, 1e-6);

    // Scale baked lightmap contribution according to active visual preset.
    pbr_input.lightmap_light *= (*q3).runtime.y;

    // Base stage rgbGen / alphaGen: constant terms CPU-baked, waves evaluated from the clock.
    var base_mod = (*q3).base_color_mod;
    if (*q3).wave_funcs.x != 0u {
        base_mod = q3_wave_color(base_mod, (*q3).wave_funcs.x, (*q3).rgb_waves[0], (*q3).alpha_waves[0], time_sec);
    }
    var base = pbr_input.material.base_color * base_mod;
    if ((*q3).flags & Q3_FLAG_VERTEX_TINT) != 0u {
        base = vec4<f32>(base.rgb * min(vcol.rgb, vec3<f32>(1.0)), base.a);
    }
    if ((*q3).flags & Q3_FLAG_BASE_ALPHA_VERTEX) != 0u {
        base.a *= vcol.a;
    }
    if ((*q3).flags & Q3_FLAG_BASE_ALPHA_ONE_MINUS_VERTEX) != 0u {
        base.a *= 1.0 - vcol.a;
    }
    base = q3_ext_gen((*q3).stage_ext[0], base, vcol, pos_et, n_et, ent_rgba);
@if(Q3_DISTANCE_CULL || MAY_DISCARD) {
    if ((*q3).flags & Q3_FLAG_DISTANCE_CULL) != 0u {
        base.a *= min(cull_fade, 1.0);
    }
}
    if ((*q3).flags & Q3_FLAG_IS_EMISSIVE) != 0u {
        pbr_input.material.emissive = vec4<f32>(
            pbr_input.material.emissive.rgb * base_mod.rgb * (*q3).runtime.w,
            pbr_input.material.emissive.a,
        );
    }

    // Composite the extra stage layers in draw order with their own blendFunc.
    var composite = base;
@if(Q3_MULTI_LAYER)
    var post_light = vec3<f32>(0.0);
@if(Q3_MULTI_LAYER)
    var in_gamma = false;
@if(Q3_MULTI_LAYER)
    var layer_coverage = 0.0;
    // Layer source colours, kept for the ordered post-light blends.
@if(Q3_MULTI_LAYER)
    var layer_srcs = array<vec4<f32>, 3>(vec4<f32>(0.0), vec4<f32>(0.0), vec4<f32>(0.0));
@if(Q3_MULTI_LAYER)
    var post_blend = false;
@if(Q3_MULTI_LAYER) {
    // Dynamic model flat lightgrid tint lives in `pbr_bindings::material.base_color.rgb` (applied
    // to Stage 0 by `pbr_input_from_standard_material`). Pre-light albedo layers on multi-stage
    // model shaders (e.g. `churchill_flat`, `mg42turret`, `blitz_sd_windows` envmap + diffuse
    // coat) must inherit that same entity lightgrid tint so Stage 1 does not wipe it out (#317).
    let is_dyn_model = ((*q3).exp_info.z & Q3_META_IS_DYNAMIC_MODEL) != 0u;
    if (*q3).light_params.y > 0.5 {
@if(BINDLESS)
        let dyn_tint = pbr_bindings::material_array[material_indices[q3_slot].material].base_color.rgb;
@else
        let dyn_tint = pbr_bindings::material.base_color.rgb;
        if ((*q3).layers[0].modes.z & Q3_LAYER_ACTIVE) != 0u {
            var s0 = q3_layer_src((*q3).layers[0], (*q3).stage_ext[1], texel0, vcol, q3_layer_color(0u, time_sec), pos_et, n_et, ent_rgba);
            if is_dyn_model && ((*q3).layers[0].modes.z & Q3_LAYER_POST_LIGHT) == 0u && ((*q3).stage_ext[1].modes.x & Q3_EXT_POST_BLEND) == 0u {
                s0 = vec4<f32>(s0.rgb * dyn_tint, s0.a);
            }
            layer_srcs[0] = s0;
            q3_apply_layer((*q3).layers[0], (*q3).stage_ext[1], layer_srcs[0], &composite, &in_gamma, &post_light, &layer_coverage);
        }
        if ((*q3).layers[1].modes.z & Q3_LAYER_ACTIVE) != 0u {
            var s1 = q3_layer_src((*q3).layers[1], (*q3).stage_ext[2], texel1, vcol, q3_layer_color(1u, time_sec), pos_et, n_et, ent_rgba);
            if is_dyn_model && ((*q3).layers[1].modes.z & Q3_LAYER_POST_LIGHT) == 0u && ((*q3).stage_ext[2].modes.x & Q3_EXT_POST_BLEND) == 0u {
                s1 = vec4<f32>(s1.rgb * dyn_tint, s1.a);
            }
            layer_srcs[1] = s1;
            q3_apply_layer((*q3).layers[1], (*q3).stage_ext[2], layer_srcs[1], &composite, &in_gamma, &post_light, &layer_coverage);
        }
        if ((*q3).layers[2].modes.z & Q3_LAYER_ACTIVE) != 0u {
            var s2 = q3_layer_src((*q3).layers[2], (*q3).stage_ext[3], texel2, vcol, q3_layer_color(2u, time_sec), pos_et, n_et, ent_rgba);
            if is_dyn_model && ((*q3).layers[2].modes.z & Q3_LAYER_POST_LIGHT) == 0u && ((*q3).stage_ext[3].modes.x & Q3_EXT_POST_BLEND) == 0u {
                s2 = vec4<f32>(s2.rgb * dyn_tint, s2.a);
            }
            layer_srcs[2] = s2;
            q3_apply_layer((*q3).layers[2], (*q3).stage_ext[3], layer_srcs[2], &composite, &in_gamma, &post_light, &layer_coverage);
        }
        post_blend = q3_has_post_blend();
    }
}
@if(!Q3_CLASSIC) {
    // Night lighting (`r_expNightLighting`): push additive glow layers (lit windows, lamp glass,
    // signs) and emissive surfaces into HDR (> 1.0) so the night-only, high-threshold bloom picks
    // them up, with per-window variation on static vertical glow surfaces. Environment-mapped
    // "shine" layers are excluded (a daytime env reflection must not glow at night).
    let night = scene_night;
    if night > 0.0
        && ((*q3).flags & (Q3_FLAG_ET_GAMMA_LIGHT | Q3_FLAG_NEEDS_ENV_UV | Q3_FLAG_IS_WATER)) == 0u
    {
        let is_emissive = ((*q3).flags & Q3_FLAG_IS_EMISSIVE) != 0u;
@if(Q3_MULTI_LAYER)
        let has_night_glow = is_emissive || any(post_light > vec3<f32>(0.0));
@if(!Q3_MULTI_LAYER)
        let has_night_glow = is_emissive;
        if has_night_glow {
            var glow_gain = vec3<f32>(1.0 + night * Q3_NIGHT_GLOW_BOOST);
            let is_static_glow = ((*q3).flags & (Q3_FLAG_HAS_WAVE_RGB | Q3_FLAG_HAS_TC_TURB)) == 0u;
            if is_static_glow && abs(in.world_normal.y) < 0.5 {
                let window = q3_night_window_variation(
                    uv0,
                    in.world_normal,
                    in.world_position.xyz,
                    time_sec,
                );
                glow_gain *= mix(vec3<f32>(1.0), window, night);
            }
@if(Q3_MULTI_LAYER) {
            post_light *= glow_gain;
}
            if is_emissive {
                pbr_input.material.emissive = vec4<f32>(
                    pbr_input.material.emissive.rgb * glow_gain,
                    pbr_input.material.emissive.a,
                );
            }
        }
    }
}

    // The surface coverage is the base stage alpha (layer blends update the emulated
    // framebuffer alpha only), except on additive-base + alpha-blended overlay shaders
    // (`battery/ocean_*`, `radios_sd/screen_*_fx`) where coverage comes from the overlay layers.
@if(Q3_MULTI_LAYER) {
    if ((*q3).flags & Q3_FLAG_LAYER_COVERAGE) != 0u {
        let glow_a = clamp(max(composite.r, max(composite.g, composite.b)), 0.0, 1.0);
        composite.a = max(layer_coverage, select(0.0, glow_a, layer_coverage < 0.01));
    } else {
        composite.a = base.a;
    }
}
    // Classic gamma-space lighting consumes the gamma composite directly when nothing between
    // here and the ET light block touches the albedo (no Visual Lab, no water/glass).
    let et_gamma_light = ((*q3).flags & Q3_FLAG_ET_GAMMA_LIGHT) != 0u;
@if(Q3_MULTI_LAYER)
    let base_is_gamma = in_gamma
        && et_gamma_light
        && exp_flags == 0u
        && ((*q3).flags & (Q3_FLAG_IS_WATER | Q3_FLAG_IS_GLASS)) == 0u;
@if(!Q3_MULTI_LAYER)
    let base_is_gamma = false;
@if(Q3_MULTI_LAYER) {
    if in_gamma && !base_is_gamma {
        composite = vec4<f32>(q3_srgb_decode(composite.rgb), composite.a);
    }
}
    pbr_input.material.base_color = composite;

    // Alpha-tested foliage / fences: reject before Visual Lab, gamma and lighting math. Alpha is
    // final here unless water/glass adjusts it, so surviving non-water/non-glass `MAY_DISCARD`
    // fragments commit their discarded/opaque alpha once here and skip the trailing `alpha_discard`.
@if(MAY_DISCARD)
    let early_alpha_done = ((*q3).flags & (Q3_FLAG_IS_WATER | Q3_FLAG_IS_GLASS)) == 0u;
@if(MAY_DISCARD) {
    if early_alpha_done {
        var discard_input = pbr_input.material.base_color;
        if ((*q3).flags & Q3_FLAG_ALPHA_LT128) != 0u {
            // `alphaFunc LT128`: pass alpha < 0.5 through the Mask(0.5) test.
            discard_input.a = 1.0 - discard_input.a - 1e-6;
        }
        if ((*q3).flags & Q3_FLAG_BASE_OPAQUE_ALPHA) != 0u {
            discard_input.a = 1.0;
        }
        pbr_input.material.base_color = alpha_discard(
            pbr_input.material.flags,
            pbr_input.material.alpha_cutoff,
            discard_input,
        );
    }
}
@if(!Q3_CLASSIC)
    let world_px = sqrt(max(dot(world_dx, world_dx), dot(world_dy, world_dy)));

    // #188 Local IBL weight (1 = full sky probe) from this fragment's baked light.
@if(!Q3_CLASSIC)
    let is_pbr_lit = (pbr_input.material.flags & pbr_types::STANDARD_MATERIAL_FLAGS_UNLIT_BIT) == 0u
        && !et_gamma_light;
@if(!Q3_CLASSIC)
    var ibl_w = 1.0;
@if(!Q3_CLASSIC)
    var cached_shelter = -1.0;
@if(!Q3_CLASSIC)
    var cached_hybrid_outdoor = -1.0;
@if(!Q3_CLASSIC)
    var cached_ceiling_loaded = false;
@if(!Q3_CLASSIC)
    var cached_ceiling_taps = Q3CeilingTaps(vec4<f32>(0.0), vec4<f32>(0.0), vec4<f32>(0.0), 32.0);
    // Perceptual roughness the rain film took off this surface (0 when dry).
@if(!Q3_CLASSIC)
    var rain_roughness_drop = 0.0;
@if(!Q3_CLASSIC)
    var surface_pos = in.world_position.xyz;
@if(!Q3_CLASSIC) {
    // Project grain and surface wear in the rigid model's frame lazily only when micro-detail,
    // rain puddles, material realism, or night dew actually consume `surface_axes` / `surface_pos`.
    var surface_axes = mat3x3<f32>(
        vec3<f32>(1.0, 0.0, 0.0),
        vec3<f32>(0.0, 1.0, 0.0),
        vec3<f32>(0.0, 0.0, 1.0),
    );
    let is_dyn_surface = ((*q3).exp_info.z & Q3_META_IS_DYNAMIC_MODEL) != 0u;
    var surface_frame_ready = false;
    if exp_flags != 0u {
        // #192 / #18 Smooth triplanar world-space micro-detail: screen-space derivative AA +
        // multi-octave distance rolloff keep point-blank bark/rock/wall/snow surfaces crisp
        // without UV stretching or mid/far-field shimmer.
        let mat_realism = (exp_flags & Q3_EXP_MATERIAL_REALISM) != 0u;
        let md_max_dist = 760.0;
        if (exp_flags & Q3_EXP_MICRO_DETAIL) != 0u && cam_dist < md_max_dist {
            let base_fade = 1.0 - smoothstep(md_max_dist * 0.35, md_max_dist, cam_dist);
            let med_fade = (1.0 - smoothstep(md_max_dist * 0.28, md_max_dist * 0.78, cam_dist))
                * (1.0 - smoothstep(0.28, 0.78, world_px));
            let fine_fade = (1.0 - smoothstep(48.0, 196.0, cam_dist))
                * (1.0 - smoothstep(0.11, 0.32, world_px));
            let view_dir = q3_safe_normalize(
                view.world_position - in.world_position.xyz,
                vec3<f32>(0.0, 1.0, 0.0),
            );
            let ndotv_fade = smoothstep(0.10, 0.42, abs(dot(pbr_input.N, view_dir)));
            let arch_scale = select(1.0, 0.58, ((*q3).exp_info.z & Q3_META_SUBTLE_MICRO_DETAIL) != 0u);
            let dist_fade = base_fade * ndotv_fade * (*q3).exp_params.x * arch_scale;
            if dist_fade > 0.005 {
@if(VERTEX_OUTPUT_INSTANCE_INDEX) {
                q3_ensure_dynamic_surface_frame(
                    in.instance_index,
                    is_dyn_surface,
                    &surface_frame_ready,
                    &surface_axes,
                    &surface_pos,
                );
}
                let md = q3_micro_detail(
                    surface_pos,
                    transpose(surface_axes) * world_dx,
                    transpose(surface_axes) * world_dy,
                    transpose(surface_axes) * pbr_input.N,
                    (*q3).exp_info.y,
                    med_fade,
                    fine_fade,
                );
                let detail_normal = surface_axes * md.normal_delta;
                var micro_gain = 1.0 + md.albedo_delta * dist_fade;
                if is_pbr_lit {
                    // Never inject detail normal perturbation into glossy or bare-metal specular
                    // reflections; let the diffuse-derived/authored normal map lead and layer
                    // fine micro-relief cleanly on matte & satin stone, brick, concrete, wood,
                    // dirt, and snow surfaces.
                    let matte_n = smoothstep(0.35, 0.72, pbr_input.material.perceptual_roughness)
                        * (1.0 - clamp(pbr_input.material.metallic, 0.0, 1.0));
                    pbr_input.N = q3_safe_normalize(
                        pbr_input.N + detail_normal * (dist_fade * matte_n * 0.72),
                        pbr_input.N,
                    );
                    pbr_input.material.perceptual_roughness = clamp(
                        pbr_input.material.perceptual_roughness + md.rough_delta * dist_fade,
                        0.089,
                        1.0,
                    );
                } else {
                    // Vertex-lit static meshes (e.g. baked BSP trees and rocks) bypass Bevy's PBR
                    // lighting pass; apply zero-mean directional micro-relief shading from the
                    // map sun / sky hemisphere so bark ridges and stone crevices catch 3D relief
                    // without shifting overall exposure.
                    let n_micro = q3_safe_normalize(
                        pbr_input.N + detail_normal * dist_fade,
                        pbr_input.N,
                    );
                    let micro_l = select(
                        vec3<f32>(0.30, 0.86, 0.41),
                        (*q3).exp_sun_dir.xyz,
                        (*q3).exp_sun_dir.w > 0.5,
                    );
                    let relief = clamp(
                        (dot(n_micro, micro_l) - dot(pbr_input.N, micro_l)) * 0.95,
                        -0.18,
                        0.18,
                    );
                    micro_gain += relief;
                }
                pbr_input.material.base_color = vec4<f32>(
                    clamp(
                        pbr_input.material.base_color.rgb * clamp(micro_gain, 0.84, 1.16),
                        vec3<f32>(0.0),
                        vec3<f32>(1.0),
                    ),
                    pbr_input.material.base_color.a,
                );
            }
        }

        // #194 Weather-driven surface wetness / raindrop ripples via SkyCeilingMap.
        // Check upward orientation BEFORE sampling the ceiling texture to skip vertical walls & ceilings.
        if (exp_flags & Q3_EXP_WEATHER_RAIN) != 0u
            && ((*q3).flags & (Q3_FLAG_IS_WATER | Q3_FLAG_IS_GLASS | Q3_FLAG_FULLBRIGHT)) == 0u
        {
            let up_mask = smoothstep(0.58, 0.85, pbr_input.N.y);
            if up_mask > 0.01 {
                var exposed_f = 1.0;
                if q3_ensure_ceiling_taps(
                    &cached_ceiling_taps,
                    &cached_ceiling_loaded,
                    in.world_position.xyz,
                    pbr_input.world_normal,
                ) {
                    exposed_f = q3_rain_exposure_factor(
                        cached_ceiling_taps,
                        in.world_position.xyz,
                        pbr_input.world_normal,
                    );
                }
                if exposed_f > 0.01 {
                    let wetness_scale = clamp(q3_scene_header1().w, 0.0, 2.0);
                    let w_amt = up_mask * exposed_f * clamp((*q3).exp_params.z * wetness_scale, 0.0, 1.0);
                    // Darken wet stone/dirt up to 16%; lower roughness to wet sheen and add
                    // ripple normals on PBR-lit surfaces only (#347).
                    pbr_input.material.base_color = vec4<f32>(
                        pbr_input.material.base_color.rgb * (1.0 - 0.16 * w_amt),
                        pbr_input.material.base_color.a,
                    );
                    if is_pbr_lit {
@if(VERTEX_OUTPUT_INSTANCE_INDEX) {
                        q3_ensure_dynamic_surface_frame(
                            in.instance_index,
                            is_dyn_surface,
                            &surface_frame_ready,
                            &surface_axes,
                            &surface_pos,
                        );
}
                        let puddle = smoothstep(0.42, 0.68, q3_noise2(surface_pos.xz * 0.012));
                        let target_rough = mix(0.24, 0.09, puddle);
                        let dry_rough = pbr_input.material.perceptual_roughness;
                        pbr_input.material.perceptual_roughness = mix(
                            dry_rough,
                            target_rough,
                            w_amt * 0.85,
                        );
                        rain_roughness_drop =
                            max(dry_rough - pbr_input.material.perceptual_roughness, 0.0);
                        pbr_input.material.reflectance = mix(
                            pbr_input.material.reflectance,
                            vec3<f32>(0.72),
                            w_amt * 0.6,
                        );
                        // Fade before the ~2u ring wavelength drops below a pixel (aliasing).
                        let rip_lod = 1.0 - smoothstep(0.3, 0.9, world_px);
                        let rip = q3_rain_ripples(in.world_position.xz, time_sec)
                            * w_amt * (0.4 + 0.6 * puddle) * rip_lod;
                        pbr_input.N = q3_safe_normalize(
                            vec3<f32>(pbr_input.N.x + rip.x, pbr_input.N.y, pbr_input.N.z + rip.y),
                            pbr_input.N,
                        );
                    }
                }
            }
        }

        // #195 Foliage sun backlight wrap translucency.
        if (exp_flags & Q3_EXP_FOLIAGE_BACKLIGHT) != 0u && (*q3).exp_sun_dir.w > 0.5 {
            let back_pow = select(3.0, 2.2, mat_realism);
            let back_scale = select(0.35, 0.65, mat_realism);
            let wrap_scale = select(0.08, 0.16, mat_realism);
            let back = pow(clamp(dot(-pbr_input.V, (*q3).exp_sun_dir.xyz), 0.0, 1.0), back_pow);
            let wrap = clamp(dot(pbr_input.N, (*q3).exp_sun_dir.xyz) * 0.5 + 0.5, 0.0, 1.0);
            let glow = pbr_input.material.base_color.rgb * (back * back_scale + wrap * wrap_scale);
            pbr_input.material.emissive = vec4<f32>(
                pbr_input.material.emissive.rgb + glow,
                pbr_input.material.emissive.a,
            );
        }

        // Modern Material Realism (opt-in experiment): snow ice-crust specular variation,
        // sun-aligned crystalline micro-glints, snow icy-blue subsurface wrap, and macro
        // concrete/stone weathering breakup so large flat 2003 quads look physically tactile.
        if mat_realism
            && is_pbr_lit
            && ((*q3).flags & (Q3_FLAG_IS_WATER | Q3_FLAG_IS_GLASS | Q3_FLAG_FULLBRIGHT)) == 0u
        {
@if(VERTEX_OUTPUT_INSTANCE_INDEX) {
            q3_ensure_dynamic_surface_frame(
                in.instance_index,
                is_dyn_surface,
                &surface_frame_ready,
                &surface_axes,
                &surface_pos,
            );
}
            let surf_cat = (*q3).exp_info.y;
            let wp = surface_pos;
            if surf_cat == Q3_SURF_SNOW {
                // Wind-packed crust vs fresh powder roughness breakup + subtle grazing ice sheen.
                let crust_n0 = q3_noise2(wp.xz * 0.011);
                let crust_n1 = q3_noise2(wp.xz * 0.042 + vec2<f32>(11.3, 7.9));
                let crust = clamp(crust_n0 * 0.62 + crust_n1 * 0.38, 0.0, 1.0);
                let snow_rough = mix(0.86, 0.42, smoothstep(0.35, 0.80, crust));
                pbr_input.material.perceptual_roughness = mix(
                    pbr_input.material.perceptual_roughness,
                    snow_rough,
                    0.75,
                );
                pbr_input.material.reflectance = mix(
                    pbr_input.material.reflectance,
                    vec3<f32>(0.48),
                    smoothstep(0.45, 0.85, crust) * 0.60,
                );
                // Sunlit crystalline ice micro-glints gated by baked illumination so shadowed
                // snow stays silky smooth while sunlit crests catch crisp pinpoint winter sparkle
                // (2D surface-aligned sub-cell Gaussian flakes; never coarse 3D voxel slices).
                if (*q3).exp_sun_dir.w > 0.5 && cam_dist < 420.0 {
                    let lm_lum = dot(
                        max(pbr_input.lightmap_light * view.exposure, vec3<f32>(0.0)),
                        vec3<f32>(0.2126, 0.7152, 0.0722),
                    );
                    let sunlit_gate = smoothstep(0.28, 0.62, lm_lum);
                    let glint_dist = 1.0 - smoothstep(120.0, 420.0, cam_dist);
                    let px_aa = 1.0 - smoothstep(0.16, 0.52, world_px);
                    let sun_up = smoothstep(0.12, 0.48, dot(pbr_input.N, (*q3).exp_sun_dir.xyz));
                    let gate = glint_dist * px_aa * sun_up * sunlit_gate;
                    if gate > 0.005 {
                        let h_vec = q3_safe_normalize(pbr_input.V + (*q3).exp_sun_dir.xyz, pbr_input.N);
                        let glint_scale = 3.2;
                        let gp = wp.xz * glint_scale;
                        let cell = floor(gp);
                        let local = fract(gp);
                        let h0 = q3_hash21(cell);
                        let h1 = q3_hash21(cell + vec2<f32>(19.3, 7.1));
                        let h2 = q3_hash21(cell + vec2<f32>(5.7, 31.4));
                        let center = vec2<f32>(0.18, 0.18) + vec2<f32>(h0, h1) * 0.64;
                        let d = length(local - center);
                        let spot_r = clamp(world_px * glint_scale * 0.75, 0.09, 0.28);
                        let spot = exp(-(d * d) / max(spot_r * spot_r * 0.40, 1e-4));
                        let facet_n = q3_safe_normalize(
                            pbr_input.N + vec3<f32>(h0 - 0.5, 0.0, h1 - 0.5) * 0.55,
                            pbr_input.N,
                        );
                        let spec = pow(max(dot(facet_n, h_vec), 0.0), 96.0);
                        let sparse = smoothstep(0.76, 0.96, h2);
                        let total_glint = spot * spec * sparse * gate;
                        if total_glint > 0.002 {
                            pbr_input.material.emissive = vec4<f32>(
                                pbr_input.material.emissive.rgb + vec3<f32>(0.90, 0.95, 1.05) * total_glint * 0.45,
                                pbr_input.material.emissive.a,
                            );
                        }
                    }
                }
            } else if surf_cat == Q3_SURF_STONE {
                // World-space macro concrete/stone weathering breakup: damp/frosted streaks lower
                // roughness (catching directional sun & sky IBL sheen) while dry patches stay matte.
                let w_p = wp.xz * 0.0065 + vec2<f32>(wp.y * 0.009, -wp.y * 0.007);
                let macro_n = q3_noise2(w_p) * 0.65 + q3_noise2(w_p * 2.8 + vec2<f32>(9.4, 17.2)) * 0.35;
                let damp = smoothstep(0.46, 0.82, macro_n);
                pbr_input.material.perceptual_roughness = clamp(
                    mix(pbr_input.material.perceptual_roughness, 0.42, damp * 0.65),
                    0.28,
                    0.96,
                );
                pbr_input.material.reflectance = mix(
                    pbr_input.material.reflectance,
                    vec3<f32>(0.48),
                    damp * 0.45,
                );
                // Subtle zero-mean macro grime variation breaks repetitive 2003 tile seams.
                let macro_tint = 1.0 + (macro_n - 0.5) * 0.16;
                pbr_input.material.base_color = vec4<f32>(
                    clamp(pbr_input.material.base_color.rgb * macro_tint, vec3<f32>(0.0), vec3<f32>(1.0)),
                    pbr_input.material.base_color.a,
                );
            }
        }

        if (exp_flags & Q3_EXP_IBL) != 0u && (is_pbr_lit || ((*q3).flags & Q3_FLAG_IS_WATER) != 0u) {
            if q3_ensure_ceiling_taps(
                &cached_ceiling_taps,
                &cached_ceiling_loaded,
                in.world_position.xyz,
                pbr_input.world_normal,
            ) {
                cached_shelter = q3_ibl_shelter_factor(
                    cached_ceiling_taps,
                    in.world_position.xyz,
                    pbr_input.world_normal,
                );
            } else {
                cached_shelter = 1.0;
            }
            ibl_w = q3_ibl_local_weight_with_shelter(
                pbr_input.lightmap_light,
                vcol.rgb,
                cached_shelter,
                vec3<f32>(-1.0),
            );
        }
    }

    // World-space underwater caustics on submerged floors, walls & props (active in Enhanced/Ultra
    // whenever submerged via `scene_h0.z`, boosted further by Visual Lab `r_expUnderwaterFx`).
    if uw_caustics_on && cam_dist < 896.0 {
        let water_q = (*q3).runtime.z;
        let vl_caust = select(1.0, 1.32, (exp_flags & Q3_EXP_UNDERWATER_CAUSTICS) != 0u);
        let c_dist_fade = 1.0 - smoothstep(240.0, 896.0, cam_dist);
        // Floors catch the brightest light; angled projection lets vertical walls dance too.
        let up_bias = clamp(pbr_input.N.y * 0.45 + 0.55, 0.22, 1.0);
        let c_fade = c_dist_fade * up_bias * (0.65 + 0.35 * water_q) * vl_caust;
        let caust_proj = in.world_position.xz + in.world_position.y * vec2<f32>(0.26, 0.21);
        let caust = q3_caustics(caust_proj, time_sec) * c_fade * 0.36;
        var c_tint = vec3<f32>(0.32, 0.72, 0.84);
        if uw_medium == 3u {
            c_tint = vec3<f32>(1.0, 0.36, 0.08);
        } else if uw_medium == 2u {
            c_tint = vec3<f32>(0.28, 0.74, 0.20);
        } else if (*q3).exp_water_fog.a > 0.001 {
            c_tint = mix(c_tint, max((*q3).exp_water_fog.rgb * 2.1, vec3<f32>(0.25)), 0.45);
        }
        pbr_input.material.emissive = vec4<f32>(
            pbr_input.material.emissive.rgb + c_tint * caust,
            pbr_input.material.emissive.a,
        );
    }
}

    // High-quality animated reflective & refractive water (`surfaceparm water`).
    // Always suppress Bevy's generic solid-glass transmission math on water; when
    // `VIEW_TRANSMISSION_TEXTURE` is active we perform our own physically-based water
    // refraction, Beer-Lambert absorption, above-water caustics, SSR, and shoreline foam.
@if(Q3_WATER)
    var water_hq_active = false;
@if(Q3_WATER)
    var water_from_below = false;
@if(Q3_WATER)
    var water_orig_albedo = pbr_input.material.base_color;
@if(Q3_WATER)
    var water_wave_slope = vec2<f32>(0.0);
@if(Q3_WATER)
    var water_wave_height = 0.5;
@if(Q3_WATER)
    var water_wave_crest = 0.0;
@if(Q3_WATER)
    var water_horiz_mask = 1.0;
@if(Q3_WATER)
    var water_ssr_conf = 0.0;
@if(Q3_WATER)
    var water_ssr_col = vec3<f32>(0.0);
@if(Q3_WATER)
    var water_depth_units = 64.0;
@if(Q3_WATER)
    var water_vert_depth = 64.0;
@if(Q3_WATER)
    var water_has_exact_depth = false;
@if(Q3_WATER)
    var water_scene_ndc = 0.0;
@if(Q3_WATER)
    var water_view_z = 64.0;
@if(Q3_WATER)
    var water_shore_breaker = 0.0;
@if(Q3_WATER)
    var water_swash_retreat = 0.0;
@if(Q3_WATER)
    var water_swash_uprush = 0.0;
@if(Q3_WATER)
    var shore_grad = vec4<f32>(0.0);
@if(Q3_WATER)
    var water_whitecap = 0.0;

@if(Q3_WATER) {
    if ((*q3).flags & Q3_FLAG_IS_WATER) != 0u {
        pbr_input.material.specular_transmission = 0.0;
        let water_quality = (*q3).runtime.z;
        if water_quality > 0.05 {
            water_horiz_mask = smoothstep(0.35, 0.75, abs(in.world_normal.y));
            let is_ocean_layer = ((*q3).flags & Q3_FLAG_LAYER_COVERAGE) != 0u;

            // Exact optical and vertical water depth from DepthPrepass when available (resolved
            // before waves so depth-contour shore swells can roll toward land).
            var water_shore_active = false;
@if(!PREPASS_PIPELINE) {
@if(DEPTH_PREPASS) {
            water_has_exact_depth = true;
            water_scene_ndc = prepass_depth(in.position, 0u);
            if in.position.z > 1e-6 {
                water_view_z = abs(depth_ndc_to_view_z(in.position.z));
            }
            if water_scene_ndc > 1e-6 && in.position.z > 1e-6 {
                let scene_z = abs(depth_ndc_to_view_z(water_scene_ndc));
                water_depth_units = max(scene_z - water_view_z, 0.0);
                let vp_uv_here = (in.position.xy - view.viewport.xy) / max(view.viewport.zw, vec2<f32>(1.0));
                let floor_here = position_ndc_to_world(vec3<f32>(uv_to_ndc(vp_uv_here), water_scene_ndc));
                water_vert_depth = max(in.world_position.y - floor_here.y, 0.0);
                if water_vert_depth < 190.0 && water_horiz_mask > 0.25 && in.world_normal.y > 0.0
                    && cam_dist < 3400.0
                {
                    water_shore_active = true;
                    shore_grad = q3_water_shore_gradient(
                        in.position.xy,
                        floor_here.y,
                        vec2<f32>(length(world_dx.xz), length(world_dy.xz)),
                    );
                }
            } else {
                water_depth_units = 2048.0;
                water_vert_depth = 2048.0;
            }
}
}

            let ws = sample_water_waves(
                in.world_position.xz,
                time_sec,
                water_quality,
                cam_dist,
                (*q3).tc_mod_a.xy,
                (exp_flags & Q3_EXP_WATER_WAVES) != 0u,
                is_ocean_layer,
            );
            var ripple = ws.slope * water_horiz_mask;
            water_wave_height = ws.height;
            water_wave_crest = ws.crest * water_horiz_mask;
            water_whitecap = select(0.0, ws.whitecap * water_horiz_mask, is_ocean_layer);

            if water_shore_active {
                let sw = sample_shore_waves(
                    in.world_position.xz,
                    time_sec,
                    water_vert_depth,
                    shore_grad.xy,
                    shore_grad.z,
                    shore_grad.w,
                    cam_dist,
                    is_ocean_layer,
                );
                // Shallow, sheltered water calms the open-sea chop as shoreward swells take over.
                ripple = ripple * (1.0 - 0.5 * sw.weight) + sw.slope * water_horiz_mask;
                water_wave_height = mix(water_wave_height, sw.height, sw.weight * 0.5);
                water_wave_crest = max(water_wave_crest, sw.crest * water_horiz_mask);
                water_shore_breaker = sw.breaker * water_horiz_mask;
                water_swash_retreat = sw.retreat * water_horiz_mask;
                water_swash_uprush = sw.uprush;
                // Whitecaps belong to open water; the surf zone has its own breaker foam.
                water_whitecap *= smoothstep(24.0, 90.0, water_vert_depth);
            }

            // Raindrop concentric ripple rings on exposed water during rain maps (e.g. Radar).
            if (exp_flags & Q3_EXP_WEATHER_RAIN) != 0u && water_horiz_mask > 0.25 && cam_dist < 900.0 {
                let rain_fade = (1.0 - smoothstep(350.0, 900.0, cam_dist))
                    * clamp((*q3).exp_params.z, 0.0, 1.0)
                    * water_horiz_mask
                    * (1.0 - smoothstep(0.3, 0.9, world_px));
                ripple += q3_rain_ripples(in.world_position.xz, time_sec) * rain_fade * 0.9;
            }
            water_wave_slope = ripple;

            let perturbed = normalize(vec3<f32>(
                pbr_input.N.x + ripple.x,
                select(min(pbr_input.N.y, -0.35), max(pbr_input.N.y, 0.35), pbr_input.N.y >= 0.0),
                pbr_input.N.z + ripple.y,
            ));
            pbr_input.N = perturbed;

            let n_dot_v = clamp(dot(pbr_input.N, pbr_input.V), 0.0, 1.0);
            // Physical dielectric water Fresnel (IOR 1.333 -> F0 = 0.02).
            let fresnel_phys = 0.02 + 0.98 * pow(1.0 - n_dot_v, 5.0);
            let fresnel = clamp(fresnel_phys * (*q3).water_tint.w, 0.02, 0.98);

            // Distance-antialiased water roughness: crisp specular sparkle up close, smooth sheen afar.
            let dist_rough = clamp(cam_dist / 3200.0, 0.0, 0.14);
            pbr_input.material.perceptual_roughness = clamp(
                mix(0.14, 0.045, water_quality) + dist_rough,
                0.045,
                0.30,
            );
            pbr_input.material.reflectance = vec3<f32>(0.36);

            // View-angle depth estimate when the depth prepass is unavailable.
            if !water_has_exact_depth {
                water_depth_units = (1.0 - n_dot_v) * 72.0 + 12.0;
                water_vert_depth = water_depth_units;
            }

@if(!PREPASS_PIPELINE && VIEW_TRANSMISSION_TEXTURE) {
            if ((*q3).flags & Q3_FLAG_ALPHA_MASK) == 0u {
                water_hq_active = true;
                // Compute SSR before `apply_pbr_lighting` so `specular_occlusion` can attenuate
                // IBL cubemap reflections wherever screen-space geometry is reflected cleanly.
@if(DEPTH_PREPASS) {
                if water_horiz_mask > 0.2
                    && pbr_input.N.y > 0.0
                    && (exp_flags & Q3_EXP_WATER_SSR) != 0u
                    && cam_dist < 4096.0
                    && fresnel > 0.03
                {
                    let full_size = vec2<f32>(textureDimensions(view_transmission_texture));
                    var refl_dir = reflect(-pbr_input.V, pbr_input.N);
                    refl_dir.y = max(refl_dir.y, 0.015);
                    refl_dir = normalize(refl_dir);
                    let ssr = q3_water_ssr(
                        in.world_position.xyz,
                        refl_dir,
                        in.position.xy,
                        full_size,
                        water_view_z,
                        cam_dist,
                    );
                    let ssr_dist_fade = 1.0 - smoothstep(2800.0, 4096.0, cam_dist);
                    let ssr_fresnel_fade = smoothstep(0.03, 0.08, fresnel);
                    water_ssr_col = ssr.rgb;
                    water_ssr_conf = ssr.a * water_horiz_mask * ssr_dist_fade * ssr_fresnel_fade;
                    pbr_input.specular_occlusion *= (1.0 - water_ssr_conf * 0.85);
                }
}
                // Zero diffuse albedo during `apply_pbr_lighting` so it produces pure shadow-mapped
                // specular glints (sun + dynamic point lights + IBL) without double-lighting water body.
                pbr_input.material.base_color = vec4<f32>(0.0, 0.0, 0.0, 1.0);
            }
}
@else {
            // Fallback path when `VIEW_TRANSMISSION_TEXTURE` is unavailable: upgraded wave normals,
            // sky-matched Fresnel reflection, chromatic depth absorption, and shoreline foam.
            var sky_reflect = vec3<f32>(0.55, 0.72, 0.88);
@if(!PREPASS_PIPELINE) {
            var refl_dir = reflect(-pbr_input.V, pbr_input.N);
            refl_dir.y = max(refl_dir.y, 0.01);
            sky_reflect = q3_water_sky_fallback(
                normalize(refl_dir),
                exp_flags,
                (*q3).exp_sky_tint.rgb,
                (*q3).exp_params.w,
                ibl_w,
            );
}
            var tinted = mix(
                water_orig_albedo.rgb * mix(vec3<f32>(1.0), (*q3).water_tint.rgb, 0.35),
                sky_reflect,
                clamp(fresnel * 0.52, 0.02, 0.55),
            );
            let crest_hl = water_wave_crest * (0.10 + fresnel * 0.32);
            tinted = mix(tinted, mix(sky_reflect, vec3<f32>(0.76, 0.81, 0.86), 0.22), clamp(crest_hl * 0.28, 0.0, 0.24));
            var water_alpha = clamp(max(water_orig_albedo.a, 0.50) + fresnel * 0.32, 0.0, 0.96);

            if water_has_exact_depth || (exp_flags & Q3_EXP_WATER_DEPTH) != 0u {
                let depth_scale = max((*q3).exp_wind.w, 0.008);
                let absorb = 1.0 - exp(-water_depth_units * depth_scale);
                let authored_deep = mix(
                    vec3<f32>(0.018, 0.040, 0.052),
                    water_orig_albedo.rgb * 0.68,
                    0.70,
                );
                let deep_tint = mix(authored_deep, (*q3).exp_water_fog.rgb * 0.62, step(0.01, (*q3).exp_water_fog.a));
                tinted = mix(tinted, deep_tint, absorb * 0.58);
                water_alpha = clamp(mix(0.24, 0.95, absorb) + fresnel * 0.25, 0.12, 0.97);

                let shore_depth = min(water_depth_units, water_vert_depth * 1.25) - water_swash_retreat;
                let shore_foam = q3_water_foam(
                    in.world_position.xz,
                    time_sec,
                    select(2048.0, water_depth_units, water_has_exact_depth),
                    water_vert_depth,
                    water_swash_retreat,
                    water_shore_breaker,
                    water_swash_uprush,
                    shore_grad.zw,
                    water_wave_height,
                    water_whitecap,
                    world_px,
                    select(0.45, 1.0, is_ocean_layer),
                ).x * water_horiz_mask;
                tinted = mix(tinted, vec3<f32>(0.80, 0.85, 0.89), shore_foam * 0.80);
                water_alpha = clamp(water_alpha + shore_foam * 0.40, 0.0, 0.98) * smoothstep(0.0, 1.4, shore_depth);
            }

            let viewing_from_below = (uw_medium > 0u || (*q3).exp_sky_tint.a > 0.5 || (!is_front && in.world_normal.y > 0.35))
                && pbr_input.V.y < -0.02;
            if viewing_from_below {
                water_from_below = true;
                let uw_n = normalize(vec3<f32>(ripple.x * 1.35, 1.0, ripple.y * 1.35));
                let up_cos = clamp(dot(-pbr_input.V, uw_n), 0.0, 1.0);
                let snell_open = smoothstep(0.54, 0.74, up_cos);
                let rim_d = (up_cos - 0.65) * 9.0;
                let snell_rim = exp(-(rim_d * rim_d));
                let deep_tir = mix(vec3<f32>(0.05, 0.15, 0.20), (*q3).exp_water_fog.rgb, step(0.01, (*q3).exp_water_fog.a));
                let window_sky = mix(sky_reflect, vec3<f32>(0.82, 0.94, 0.98), 0.40);
                tinted = mix(deep_tir + sky_reflect * 0.22, window_sky, snell_open)
                    + vec3<f32>(0.38, 0.78, 0.88) * (snell_rim * 0.32);
                water_alpha = clamp(mix(0.84, 0.22, snell_open) + snell_rim * 0.18, 0.16, 0.92);
            }

            pbr_input.material.base_color = vec4<f32>(tinted, water_alpha);
            pbr_input.material.reflectance = vec3<f32>(clamp(0.50 + fresnel * 0.4, 0.0, 1.0));
}
        }
    }
}
@if(!Q3_CLASSIC) {
    if ((*q3).flags & (Q3_FLAG_IS_WATER | Q3_FLAG_IS_GLASS)) == Q3_FLAG_IS_GLASS {
        let n_dot_v = clamp(dot(pbr_input.N, pbr_input.V), 0.0, 1.0);
        let fresnel = pow(1.0 - n_dot_v, 4.0);
        pbr_input.material.base_color.a = clamp(pbr_input.material.base_color.a + fresnel * 0.30, 0.0, 1.0);
        pbr_input.material.reflectance = vec3<f32>(clamp(0.70 + fresnel * 0.25, 0.0, 1.0));
    }

    // Night lighting (`r_expNightLighting`): night dew / damp ground. Up-facing stone, dirt and
    // pavement get a patchy lower roughness so the nearest lamps (specular-only on baked walls)
    // and the moon draw real glints and sheen across cobbles; baked diffuse is untouched.
    if scene_night > 0.0
        && is_pbr_lit
        && ((*q3).flags & (Q3_FLAG_IS_WATER | Q3_FLAG_IS_GLASS | Q3_FLAG_FULLBRIGHT | Q3_FLAG_VERTEX_LIGHT)) == 0u
    {
        let surf = (*q3).exp_info.y;
        let damp_cat = surf == Q3_SURF_STONE
            || surf == Q3_SURF_DIRT
            || surf == Q3_SURF_NEUTRAL
            || surf == Q3_SURF_METAL;
        let up = smoothstep(0.62, 0.90, pbr_input.N.y);
        if damp_cat && up > 0.01 {
@if(VERTEX_OUTPUT_INSTANCE_INDEX) {
            q3_ensure_dynamic_surface_frame(
                in.instance_index,
                is_dyn_surface,
                &surface_frame_ready,
                &surface_axes,
                &surface_pos,
            );
}
            let breakup = smoothstep(0.30, 0.75, q3_noise2(surface_pos.xz * 0.009));
            let damp = up * scene_night * mix(0.45, 0.85, breakup);
            let rough = pbr_input.material.perceptual_roughness;
            pbr_input.material.perceptual_roughness = mix(rough, min(rough, 0.40), damp);
            pbr_input.material.reflectance = mix(
                pbr_input.material.reflectance,
                max(pbr_input.material.reflectance, vec3<f32>(0.55)),
                damp * 0.5,
            );
        }
    }
}

@if(!Q3_CLASSIC)
    var use_lg_irradiance = false;
@if(!Q3_CLASSIC)
    var lg_irradiance = vec3<f32>(0.0);
@if(!Q3_CLASSIC)
    var lg_local_baked = vec3<f32>(-1.0);
@if(!Q3_CLASSIC)
    let base_spec_occ = pbr_input.specular_occlusion;
@if(!Q3_CLASSIC)
    var interior_ibl_spec = vec3<f32>(0.0);
@if(!Q3_CLASSIC) {
    if exp_flags != 0u {
        // Unified directional BSP lightgrid irradiance-volume shading for characters, vehicles,
        // weapons & dynamic props (#189, #12): `LUMP_LIGHTGRID` is baked by `q3map2` in the same
        // radiosity pass as wall lightmaps (`LUMP_LIGHTMAPS`), with per-fragment 3D spatial
        // irradiance gradients across large hulls so vehicles and dishes transition smoothly
        // across sunlight/shadow boundaries.
        var lg_lum = -1.0;
        if (exp_flags & Q3_EXP_DIR_LIGHTGRID) != 0u {
            var lg_inst = 0u;
@if(VERTEX_OUTPUT_INSTANCE_INDEX)
            lg_inst = in.instance_index;
            let lg = q3_load_lightgrid(lg_inst);
            if lg.ambient.a > 0.5 {
                let lg_dir = q3_safe_normalize(lg.dir.xyz, vec3<f32>(0.0, 1.0, 0.0));
                // Per-fragment 3D hull irradiance gradient relative to the mesh instance origin (#12).
                var lg_spatial_scale = 1.0;
                let hull_radius = lg.grad.w;
                if hull_radius > 0.5 {
@if(VERTEX_OUTPUT_INSTANCE_INDEX) {
                    let mesh_origin = mesh_functions::get_world_from_local(in.instance_index)[3].xyz;
                    let delta = clamp(
                        in.world_position.xyz - mesh_origin,
                        vec3<f32>(-hull_radius),
                        vec3<f32>(hull_radius),
                    );
                    lg_spatial_scale = clamp(1.0 + dot(lg.grad.xyz, delta), 0.35, 1.85);
}
                }
                // Enforce readable minimum combat silhouette floor (`0.038` linear ~= `0.22` sRGB)
                // even on the shadowed side of a spatial gradient.
                let lg_amb = max(lg.ambient.rgb * lg_spatial_scale, vec3<f32>(0.038));
                let lg_dir_col = lg.directed.rgb * lg_spatial_scale;
                // Clamped Lambert (`RB_CalcDiffuseColor`) so shadow faces stay deep and saturated
                // instead of washing out under a half-Lambert floor.
                let ndl = clamp(dot(pbr_input.N, lg_dir), 0.0, 1.0);
                let lg_is_unlit = (pbr_input.material.flags & pbr_types::STANDARD_MATERIAL_FLAGS_UNLIT_BIT) != 0u
                    || et_gamma_light;
                if lg_is_unlit {
                    // Viewmodels (`unlit = true`) and Classic gamma-lit paths modulate albedo directly.
                    let lg_diffuse = clamp(
                        lg_amb + lg_dir_col * ndl,
                        vec3<f32>(0.045),
                        vec3<f32>(1.0),
                    );
                    pbr_input.material.base_color = vec4<f32>(
                        pbr_input.material.base_color.rgb * lg_diffuse,
                        pbr_input.material.base_color.a,
                    );
                } else {
                    // Lit PBR dynamic models (characters, vehicles, crates, props): feed the BSP
                    // lightgrid irradiance volume as diffuse GI in the exact same exposure space as
                    // baked BSP wall lightmaps, and suppress Bevy's flat `GlobalAmbientLight`
                    // (matching `ambient.affects_lightmapped_meshes = false` on lightmapped walls)
                    // so dark uniform/vehicle paint colors never wash out in bunkers.
                    use_lg_irradiance = true;
                    pbr_input.diffuse_occlusion = vec3<f32>(0.0);
                    lg_local_baked = lg_amb + lg_dir_col * 0.5;
                    lg_lum = dot(lg_local_baked, vec3<f32>(0.2126, 0.7152, 0.0722));
                    // Subtle hemisphere bounce preserves 3D upper/lower form in shadow without lifting
                    // shadows into a flat ambient veil.
                    let hemi_bounce = mix(0.88, 1.08, clamp(pbr_input.N.y * 0.5 + 0.5, 0.0, 1.0));
                    // Couple lightgrid directed light with real-time CSM sun (#12): when `lg_dir`
                    // aligns with `q3map_sun` outdoors, weight `lg_directed` conservatively to avoid
                    // double-counting direct sunlight; for indoor lamps perpendicular/opposed to the
                    // sun, preserve fuller baked directionality. Classic SDR relies on baked directed.
                    var dir_weight = 0.52;
                    if ((*q3).flags & Q3_FLAG_SDR_GRADING) != 0u {
                        dir_weight = 0.82;
                    } else if (*q3).exp_sun_dir.w > 0.5 {
                        let sun_align = clamp(dot(lg_dir, (*q3).exp_sun_dir.xyz), 0.0, 1.0);
                        dir_weight = mix(0.72, 0.36, sun_align);
                    }
                    var diffuse_ndl = ndl;
                    if (exp_flags & Q3_EXP_CHARACTER_LIGHTING) != 0u {
                        diffuse_ndl = q3_character_ndl(ndl, in.position.w);
                    }
                    lg_irradiance = lg_amb * hemi_bounce + lg_dir_col * (dir_weight * diffuse_ndl);
                }
            }
        }

        // #188 / #10 / #12 HDR Sky IBL specular occlusion + sheltered interior probe bounce.
        // Outdoor sky IBL stays specular-only on lightmapped walls (via `affects_lightmapped_mesh_diffuse
        // = false`) and lightgrid-shaded models (`diffuse_occlusion = 0`), while `ibl_w` suppresses
        // outdoor sky reflections inside bunkers/tunnels and crossfades to warm/cool interior bounce.
        if is_pbr_lit && (exp_flags & Q3_EXP_IBL) != 0u {
            if lg_local_baked.x >= 0.0 {
                if cached_shelter < 0.0 {
                    if q3_ensure_ceiling_taps(
                        &cached_ceiling_taps,
                        &cached_ceiling_loaded,
                        in.world_position.xyz,
                        pbr_input.world_normal,
                    ) {
                        cached_shelter = q3_ibl_shelter_factor(
                            cached_ceiling_taps,
                            in.world_position.xyz,
                            pbr_input.world_normal,
                        );
                    } else {
                        cached_shelter = 1.0;
                    }
                }
                ibl_w = q3_ibl_local_weight_with_shelter(
                    pbr_input.lightmap_light,
                    vcol.rgb,
                    cached_shelter,
                    lg_local_baked,
                );
            }
            pbr_input.specular_occlusion = base_spec_occ * ibl_w;
            if cached_shelter >= 0.0
                && ((*q3).flags & Q3_FLAG_HAS_LIGHTMAP) == 0u
                && !use_lg_irradiance
            {
                // On non-lightmapped worlds (`.egw`), `EnvironmentMapLight` supplies outdoor sky
                // diffuse irradiance as well as specular reflections; roofs gently attenuate
                // indoor sky diffuse without crushing doorway/garage readability.
                pbr_input.diffuse_occlusion *= mix(0.62, 1.0, cached_shelter);
            }
            if ((*q3).flags & Q3_FLAG_IS_WATER) == 0u
                && (pbr_input.material.metallic > 0.05 || pbr_input.material.perceptual_roughness < 0.55)
            {
                let local_baked = q3_local_baked_light(
                    pbr_input.lightmap_light,
                    vcol.rgb,
                    lg_local_baked,
                );
                let n_detail = q3_safe_normalize(pbr_input.N, vec3<f32>(0.0, 1.0, 0.0));
                let view_dir = q3_safe_normalize(pbr_input.V, n_detail);
                // Interior bounce belongs under real roofs: when the `SkyCeilingMap` shelter test
                // ran, weight by actual shelter instead of `1 - ibl_w` (which is also high on dim
                // or shadowed *open-sky* lightmaps), and fade out across the roughness gate rather
                // than switching on hard. Otherwise snow crust noise crossing roughness 0.55 on
                // dusky outdoor snow (Fueldump) stamped pale grid-aligned "bunker bounce" blobs.
                // The gate reads the roughness without the rain film: rain only wets what is open
                // to the sky, so it must not switch the under-roof bounce on for rough ground
                // where the wet and sheltered masks overlap along a roof edge.
                let interior_w = select(1.0 - ibl_w, 1.0 - cached_shelter, cached_shelter >= 0.0);
                let interior_gate = max(
                    smoothstep(0.05, 0.15, pbr_input.material.metallic),
                    1.0 - smoothstep(
                        0.45,
                        0.55,
                        pbr_input.material.perceptual_roughness + rain_roughness_drop,
                    ),
                );
                interior_ibl_spec = q3_interior_ibl_specular(
                    n_detail,
                    view_dir,
                    pbr_input.material.perceptual_roughness,
                    pbr_input.material.metallic,
                    pbr_input.material.base_color.rgb,
                    pbr_input.material.reflectance,
                    (*q3).exp_interior_probe.rgb,
                    local_baked,
                    (*q3).exp_params.w,
                    interior_w * interior_gate,
                    base_spec_occ,
                );
            }
        } else if use_lg_irradiance && lg_lum >= 0.0 {
            pbr_input.specular_occlusion = base_spec_occ * clamp(lg_lum * 1.4, 0.10, 1.0);
        }
    }
}

    let et_unit_light = (*q3).light_params.x * view.exposure;
    // `r_overBrightBits` (#285): ET shifts baked light down by `tr.overbrightBits` and scales the
    // display back up by `2^bits` (`R_SetColorMappings`), so lit surfaces saturate at `2^bits`
    // instead of 1. Non-baked surfaces (`identityLighting` = `1 / 2^bits`) are unchanged.
    var overbright_gain = 1.0;
    var overbright_lin = 1.0;
    if scene_overbright != 0.0 {
        overbright_gain = exp2(scene_overbright);
        overbright_lin = pow(overbright_gain, 2.2);
    }
    if et_gamma_light {
        var light_lin = vec3<f32>(1.0);
        if ((*q3).flags & Q3_FLAG_VERTEX_LIGHT) != 0u {
            light_lin = vcol.rgb * et_unit_light;
        } else if ((*q3).flags & Q3_FLAG_HAS_LIGHTMAP) != 0u {
            light_lin = pbr_input.lightmap_light * view.exposure;
        }
        // Preserve hue while removing HDR lightmap headroom (> 1.0) in Classic SDR mode (#11).
        let light_max = max(light_lin.r, max(light_lin.g, light_lin.b));
        if light_max > 1.0 {
            light_lin /= light_max;
        }
        let light_g = pow(max(light_lin, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.2));
        var albedo_g = pbr_input.material.base_color.rgb;
        if !base_is_gamma {
            albedo_g = q3_srgb_encode(albedo_g);
        }
        var lit_g = albedo_g * light_g;
        if scene_overbright > 0.0 {
            lit_g = min(lit_g, vec3<f32>(1.0)) * overbright_gain;
        }
@if(Q3_MULTI_LAYER) {
        if (*q3).light_params.y > 0.5 {
            lit_g += q3_srgb_encode(post_light);
        }
        if post_blend {
            lit_g = q3_post_blend_gamma(lit_g, layer_srcs);
        }
}
        var lit_lin = q3_srgb_decode(clamp(lit_g, vec3<f32>(0.0), vec3<f32>(1.0)));
@if(!PREPASS_PIPELINE) {
        let dlight_lin = q3_classic_point_lights(
            in.world_position,
            pbr_input.world_normal,
            in.position.xy,
            pbr_input.is_orthographic,
        );
        if any(dlight_lin > vec3<f32>(0.0)) {
            let albedo_lin = select(
                pbr_input.material.base_color.rgb,
                q3_srgb_decode(albedo_g),
                base_is_gamma,
            );
            lit_lin += albedo_lin * dlight_lin;
        }
}
        pbr_input.material.base_color = vec4<f32>(
            lit_lin,
            pbr_input.material.base_color.a,
        );
    }
@if(!Q3_CLASSIC) {
    if !et_gamma_light {
        if ((*q3).flags & Q3_FLAG_FULLBRIGHT) != 0u {
            var lit = pbr_input.material.base_color.rgb;
@if(Q3_MULTI_LAYER) {
            lit += post_light;
            if post_blend {
                lit = q3_post_blend_linear(lit, 1.0, layer_srcs);
            }
}
            pbr_input.material.base_color = vec4<f32>(lit, pbr_input.material.base_color.a);
        } else if ((*q3).flags & Q3_FLAG_VERTEX_LIGHT) != 0u {
            var lit_base = pbr_input.material.base_color.rgb * vcol.rgb * overbright_lin;
@if(Q3_MULTI_LAYER) {
            lit_base += post_light;
}
            var lit = lit_base * et_unit_light;
@if(Q3_MULTI_LAYER) {
            if post_blend {
                lit = q3_post_blend_linear(lit, et_unit_light, layer_srcs);
            }
}
            pbr_input.material.base_color = vec4<f32>(lit, pbr_input.material.base_color.a);
        } else {
            if ((*q3).flags & Q3_FLAG_HAS_LIGHTMAP) != 0u {
                pbr_input.lightmap_light *= overbright_lin;
            }
@if(Q3_MULTI_LAYER) {
            pbr_input.material.emissive = vec4<f32>(
                pbr_input.material.emissive.rgb + post_light * et_unit_light,
                pbr_input.material.emissive.a,
            );
}
        }
    }
}

    // #9 Directional BSP deluxemap: zero-flat-shift normal-difference diffuse modulation and
    // baked-light GGX specular on lightmapped world geometry (100% bypassed in Classic preset
    // where `is_pbr_lit == false`).
@if(!Q3_CLASSIC)
    var deluxe_spec = vec3<f32>(0.0);
@if(!Q3_CLASSIC) {
@if(LIGHTMAP) {
    if is_pbr_lit
        && ((*q3).flags & (Q3_FLAG_HAS_LIGHTMAP | Q3_FLAG_IS_WATER | Q3_FLAG_IS_GLASS | Q3_FLAG_FULLBRIGHT | Q3_FLAG_VERTEX_LIGHT)) == Q3_FLAG_HAS_LIGHTMAP
        && ((*q3).exp_info.w & Q3_DELUXE_ACTIVE) != 0u
    {
        let deluxe = q3_sample_deluxemap(uv_lm, in.instance_index);
        var deluxe_d = clamp(deluxe.a, 0.0, 1.0);
        // When real-time Hybrid CSM Sun is active outdoors, fade out deluxemap relief/specular so
        // sunlit outdoor walls are not double-lit on top of Bevy's CSM sun.
        if (exp_flags & Q3_EXP_HYBRID_SUN) != 0u && (*q3).exp_sun_dir.w > 0.5 {
            if cached_hybrid_outdoor < 0.0 {
                if q3_ensure_ceiling_taps(
                    &cached_ceiling_taps,
                    &cached_ceiling_loaded,
                    in.world_position.xyz,
                    pbr_input.world_normal,
                ) {
                    cached_hybrid_outdoor = q3_hybrid_outdoor_factor(
                        cached_ceiling_taps,
                        in.world_position.xyz,
                        pbr_input.world_normal,
                    );
                } else {
                    cached_hybrid_outdoor = 1.0;
                }
            }
            let h = clamp((*q3).base_tc_offset.z, 0.0, 1.0);
            deluxe_d *= clamp(1.0 - cached_hybrid_outdoor * h, 0.0, 1.0);
        }
        if deluxe_d > 1e-4 {
            let n_geom = q3_safe_normalize(pbr_input.world_normal, vec3<f32>(0.0, 1.0, 0.0));
            let n_detail = q3_safe_normalize(pbr_input.N, n_geom);
            let light_dir = q3_safe_normalize(deluxe.rgb * 2.0 - vec3<f32>(1.0), n_geom);
            let base_lm = pbr_input.lightmap_light;
            var d_mod = q3_deluxemap_diffuse_mod(n_geom, n_detail, light_dir, deluxe_d);
            if (exp_flags & Q3_EXP_MATERIAL_REALISM) != 0u {
                // Amplify normal-map directional contrast cleanly around 1.0 so concrete seams
                // and snowdrift ridges sculpt visibly under baked & hybrid directional light.
                d_mod = clamp(1.0 + (d_mod - 1.0) * 1.55, 0.38, 1.85);
            }
            pbr_input.lightmap_light = base_lm * d_mod;
            if pbr_input.material.metallic > 0.05 || pbr_input.material.perceptual_roughness < 0.75 {
                let view_dir = q3_safe_normalize(pbr_input.V, n_detail);
                let spec_boost = select(1.0, 1.45, (exp_flags & Q3_EXP_MATERIAL_REALISM) != 0u);
                deluxe_spec = q3_deluxemap_ggx_specular(
                    n_detail,
                    view_dir,
                    light_dir,
                    base_lm,
                    deluxe_d,
                    pbr_input.material.perceptual_roughness,
                    pbr_input.material.metallic,
                    pbr_input.material.base_color.rgb,
                    pbr_input.material.reflectance,
                ) * (base_spec_occ * spec_boost);
            }
        }
    } else if is_pbr_lit
        && ((*q3).flags & (Q3_FLAG_HAS_LIGHTMAP | Q3_FLAG_IS_WATER | Q3_FLAG_IS_GLASS | Q3_FLAG_FULLBRIGHT | Q3_FLAG_VERTEX_LIGHT)) == Q3_FLAG_HAS_LIGHTMAP
    {
        // Zero-flat-shift hemisphere normal relief when deluxemaps are inactive: lets base normal
        // maps and close-up tiled detail normals sculpt bricks, masonry, and wood inside bunkers
        // and baked shadows while keeping flat surfaces and average brightness/color untouched.
        let n_geom = q3_safe_normalize(pbr_input.world_normal, vec3<f32>(0.0, 1.0, 0.0));
        let n_detail = q3_safe_normalize(pbr_input.N, n_geom);
        let hemi_dir = select(
            vec3<f32>(0.22, 0.94, 0.26),
            q3_safe_normalize(
                (*q3).exp_sun_dir.xyz * 0.45 + vec3<f32>(0.15, 0.85, 0.18),
                vec3<f32>(0.0, 1.0, 0.0),
            ),
            (*q3).exp_sun_dir.w > 0.5,
        );
        let hemi_diff = dot(n_detail, hemi_dir) - dot(n_geom, hemi_dir);
        let hemi_mod = clamp(1.0 + hemi_diff * 0.62, 0.68, 1.32);
        pbr_input.lightmap_light *= hemi_mod;
    }
}

    // Hue-preserving interior shadow-toe lift (#214): matches ET:Legacy's sRGB `r_gamma 1.3`
    // readability inside dim bunker corridors, stairwells, and behind-bar alcoves without shifting
    // color palettes or washing out sunlit midtones and highlights. Weighted strongest under solid
    // roofs (`cached_shelter == 0`) so moonlit night streets stay atmospheric.
    if is_pbr_lit
        && ((*q3).flags & (Q3_FLAG_HAS_LIGHTMAP | Q3_FLAG_IS_WATER | Q3_FLAG_IS_GLASS | Q3_FLAG_FULLBRIGHT | Q3_FLAG_VERTEX_LIGHT)) == Q3_FLAG_HAS_LIGHTMAP
    {
        let toe_w = 1.0 - smoothstep(0.015, 0.28, baked_texel_lum);
        if toe_w > 0.001 {
            if cached_shelter < 0.0 {
                if q3_ensure_ceiling_taps(
                    &cached_ceiling_taps,
                    &cached_ceiling_loaded,
                    in.world_position.xyz,
                    pbr_input.world_normal,
                ) {
                    cached_shelter = q3_ibl_shelter_factor(
                        cached_ceiling_taps,
                        in.world_position.xyz,
                        pbr_input.world_normal,
                    );
                }
            }
            let shelter_w = select(0.75, mix(1.0, 0.30, cached_shelter), cached_shelter >= 0.0);
            let lift_w = toe_w * shelter_w;
            let toe_gain = 1.0 + 0.58 * lift_w;
            let min_bounce = vec3<f32>(0.014 * lift_w)
                * ((*q3).light_params.x * (*q3).runtime.y * overbright_lin);
            pbr_input.lightmap_light = pbr_input.lightmap_light * toe_gain + min_bounce;
        }
    }

    // Opt-in Lightmapped SSAO + ORM Cavity AO (`r_expLightmapAo`): Bevy's `apply_pbr_lighting`
    // adds `lightmap_light * diffuse_color` without multiplying by `diffuse_occlusion`, so GPU
    // SSAO and procedural cavity AO otherwise have zero diffuse effect on lightmapped worldspawn.
    // Fade AO smoothly on dim baked lightmap texels and cap minimum occlusion at `0.65` so already
    // shadowed bunker corners and alcoves are never double-darkened into crushed black (#214).
    if is_pbr_lit
        && ((*q3).flags & Q3_FLAG_HAS_LIGHTMAP) != 0u
        && (exp_flags & Q3_EXP_LIGHTMAP_AO) != 0u
    {
        let ao_lum_gate = smoothstep(0.05, 0.30, baked_texel_lum);
        let ao_strength = clamp((*q3).fade_params.w, 0.0, 1.0) * ao_lum_gate;
        let lm_ao = mix(
            vec3<f32>(1.0),
            clamp(pbr_input.diffuse_occlusion, vec3<f32>(0.65), vec3<f32>(1.0)),
            ao_strength,
        );
        pbr_input.lightmap_light *= lm_ao;
    }

    // Opt-in Hybrid Real-Time CSM Sun + Baked Indirect GI (`r_expHybridSun`): outdoors, attenuate
    // baked *sunlit* lightmap texels into cool sky-tinted multi-bounce indirect GI while the
    // real-time 2048px CSM DirectionalLight (`affects_lightmapped_mesh_diffuse = true`) supplies
    // crisp shadowed direct sunlight, real PBR normal-map diffuse, and GGX specular. Indoors
    // (`outdoor == 0`) and baked shadow (`baked_sun == 0`) stay 100% untouched: neither holds
    // baked sun for the real-time sun to replace.
    if is_pbr_lit
        && ((*q3).flags & (Q3_FLAG_HAS_LIGHTMAP | Q3_FLAG_IS_WATER | Q3_FLAG_IS_GLASS | Q3_FLAG_FULLBRIGHT | Q3_FLAG_VERTEX_LIGHT)) == Q3_FLAG_HAS_LIGHTMAP
        && (exp_flags & Q3_EXP_HYBRID_SUN) != 0u
        && (*q3).exp_sun_dir.w > 0.5
    {
        if cached_hybrid_outdoor < 0.0 {
            if q3_ensure_ceiling_taps(
                &cached_ceiling_taps,
                &cached_ceiling_loaded,
                in.world_position.xyz,
                pbr_input.world_normal,
            ) {
                cached_hybrid_outdoor = q3_hybrid_outdoor_factor(
                    cached_ceiling_taps,
                    in.world_position.xyz,
                    pbr_input.world_normal,
                );
            } else {
                cached_hybrid_outdoor = 1.0;
            }
        }
        // Effective strength: hybrid amount x soft outdoor mask x baked-sun content of the texel.
        let h = clamp((*q3).base_tc_offset.z, 0.0, 1.0)
            * cached_hybrid_outdoor
            * q3_hybrid_baked_sun_weight(baked_texel_lum);
        let n_geom = q3_safe_normalize(pbr_input.world_normal, vec3<f32>(0.0, 1.0, 0.0));
        let sun_facing = clamp(dot(n_geom, (*q3).exp_sun_dir.xyz), 0.0, 1.0);
        // Keep generous sky-lit indirect GI on shadowed / grazing faces while attenuating direct
        // sun-facing slopes so real-time CSM sun leads direct lighting without crushing beach sand
        // or low-angle shadows into flat dark mud (#215).
        let gi_retain = 1.0 - h * (0.28 + 0.42 * sun_facing);
        let sky_shadow_tint = mix(vec3<f32>(1.0), vec3<f32>(0.90, 0.96, 1.12), h * 0.60);
        pbr_input.lightmap_light *= gi_retain * sky_shadow_tint;
    }
}

    if ((*q3).flags & Q3_FLAG_BASE_INVERT_FILTER) != 0u {
        let src_gamma = clamp(q3_srgb_encode(pbr_input.material.base_color.rgb), vec3<f32>(0.0), vec3<f32>(1.0));
        pbr_input.material.base_color = vec4<f32>(
            q3_srgb_decode(vec3<f32>(1.0) - src_gamma),
            pbr_input.material.base_color.a,
        );
    }
@if(MAY_DISCARD) {
    if !early_alpha_done {
        var discard_input = pbr_input.material.base_color;
        if ((*q3).flags & Q3_FLAG_ALPHA_LT128) != 0u {
            discard_input.a = 1.0 - discard_input.a - 1e-6;
        }
        if ((*q3).flags & Q3_FLAG_BASE_OPAQUE_ALPHA) != 0u {
            discard_input.a = 1.0;
        }
        pbr_input.material.base_color = alpha_discard(
            pbr_input.material.flags,
            pbr_input.material.alpha_cutoff,
            discard_input,
        );
    }
}
@if(!MAY_DISCARD) {
    if ((*q3).flags & Q3_FLAG_BASE_OPAQUE_ALPHA) != 0u {
        pbr_input.material.base_color.a = 1.0;
    }
    var discard_input = pbr_input.material.base_color;
    if ((*q3).flags & Q3_FLAG_ALPHA_LT128) != 0u {
        discard_input.a = 1.0 - discard_input.a - 1e-6;
    }
    pbr_input.material.base_color = alpha_discard(
        pbr_input.material.flags,
        pbr_input.material.alpha_cutoff,
        discard_input,
    );
}

@if(!Q3_CLASSIC)
    apply_decals(&pbr_input);

@if(!Q3_CLASSIC && PREPASS_PIPELINE) {
    var deferred_extra = vec3<f32>(0.0);
    if any(deluxe_spec > vec3<f32>(0.0)) {
        deferred_extra += deluxe_spec * view.exposure;
    }
    if any(interior_ibl_spec > vec3<f32>(0.0)) {
        deferred_extra += interior_ibl_spec;
    }
    if use_lg_irradiance {
        let lg_diffuse_color =
            pbr_input.material.base_color.rgb * (1.0 - pbr_input.material.metallic);
        deferred_extra += lg_diffuse_color * lg_irradiance * overbright_lin * et_unit_light;
    }
    if any(deferred_extra > vec3<f32>(0.0)) {
        pbr_input.material.emissive = vec4<f32>(
            pbr_input.material.emissive.rgb + deferred_extra,
            pbr_input.material.emissive.a,
        );
    }
}
@if(PREPASS_PIPELINE)
    let out = deferred_output(in, pbr_input);
@if(!PREPASS_PIPELINE)
    var out: FragmentOutput;
@if(!PREPASS_PIPELINE && Q3_CLASSIC) {
    out.color = pbr_input.material.base_color;
    let alpha_mode = pbr_input.material.flags & pbr_types::STANDARD_MATERIAL_FLAGS_ALPHA_MODE_RESERVED_BITS;
    let is_multiply = alpha_mode == pbr_types::STANDARD_MATERIAL_FLAGS_ALPHA_MODE_MULTIPLY;
    if !et_gamma_light && !is_multiply {
        out.color = vec4<f32>(
            out.color.rgb + pbr_input.material.emissive.rgb,
            out.color.a,
        );
    }
}
@if(!PREPASS_PIPELINE && !Q3_CLASSIC) {
    if is_pbr_lit {
        out.color = apply_pbr_lighting(pbr_input);
        if any(deluxe_spec > vec3<f32>(0.0)) {
            out.color = vec4<f32>(
                out.color.rgb + deluxe_spec * view.exposure,
                out.color.a,
            );
        }
        if any(interior_ibl_spec > vec3<f32>(0.0)) {
            out.color = vec4<f32>(
                out.color.rgb + interior_ibl_spec,
                out.color.a,
            );
        }
        if use_lg_irradiance {
            let lg_diffuse_color =
                pbr_input.material.base_color.rgb * (1.0 - pbr_input.material.metallic);
            out.color = vec4<f32>(
                out.color.rgb + lg_diffuse_color * lg_irradiance * overbright_lin * et_unit_light,
                out.color.a,
            );
        }
        // Lit (lightmap / real-time) surfaces blend their post-light layers here; the
        // in-shader light paths above already did.
@if(Q3_MULTI_LAYER) {
        let in_shader_light = ((*q3).flags & (Q3_FLAG_FULLBRIGHT | Q3_FLAG_VERTEX_LIGHT)) != 0u;
        if post_blend && !in_shader_light {
            out.color = vec4<f32>(
                q3_post_blend_linear(out.color.rgb, et_unit_light, layer_srcs),
                out.color.a,
            );
        }
}
    } else {
        out.color = pbr_input.material.base_color;
        let alpha_mode = pbr_input.material.flags & pbr_types::STANDARD_MATERIAL_FLAGS_ALPHA_MODE_RESERVED_BITS;
        let is_multiply = alpha_mode == pbr_types::STANDARD_MATERIAL_FLAGS_ALPHA_MODE_MULTIPLY;
        if !et_gamma_light && !is_multiply {
            out.color = vec4<f32>(
                out.color.rgb + pbr_input.material.emissive.rgb,
                out.color.a,
            );
        }
    }
}
@if(Q3_WATER && !PREPASS_PIPELINE && VIEW_TRANSMISSION_TEXTURE) {
    if water_hq_active {
        let pbr_spec = select(vec3<f32>(0.0), out.color.rgb, is_pbr_lit);
        let water_quality = (*q3).runtime.z;
        let full_size = vec2<f32>(textureDimensions(view_transmission_texture));
        let vp_origin = view.viewport.xy;
        let vp_size = max(view.viewport.zw, vec2<f32>(1.0));
        let vp_min_uv = (vp_origin + vec2<f32>(1.0)) / full_size;
        let vp_max_uv = (vp_origin + vp_size - vec2<f32>(1.0)) / full_size;
        let base_uv = clamp(in.position.xy / full_size, vp_min_uv, vp_max_uv);

        // Screen-space refraction offset projected from world-space wave slope.
        let right_v = view.world_from_view[0].xyz;
        let up_v = view.world_from_view[1].xyz;
        let slope_world = vec3<f32>(water_wave_slope.x, 0.0, water_wave_slope.y);
        let refr_dir_screen = vec2<f32>(dot(slope_world, right_v), -dot(slope_world, up_v));
        let depth_refr_scale = select(1.0, smoothstep(0.0, 26.0, water_depth_units), water_has_exact_depth);
        let dist_refr_scale = clamp(260.0 / max(cam_dist, 64.0), 0.14, 1.0);
        let refr_strength = mix(0.022, 0.036, water_quality) * depth_refr_scale * dist_refr_scale;

        var refr_uv = clamp(base_uv + refr_dir_screen * refr_strength, vp_min_uv, vp_max_uv);
        var refr_depth = water_depth_units;
        var refr_scene_ndc = water_scene_ndc;
@if(DEPTH_PREPASS) {
        let cand_frag = refr_uv * full_size;
        let cand_ndc = prepass_depth(vec4<f32>(cand_frag, 0.0, 0.0), 0u);
        // Reverse-Z: reject refracted samples in front of the water surface so rocks, piers,
        // players, and viewmodels never bleed into underwater refraction.
        if cand_ndc > in.position.z {
            refr_uv = base_uv;
            refr_scene_ndc = water_scene_ndc;
            refr_depth = water_depth_units;
        } else {
            refr_scene_ndc = cand_ndc;
            if cand_ndc > 1e-6 && in.position.z > 1e-6 {
                refr_depth = max(abs(depth_ndc_to_view_z(cand_ndc)) - water_view_z, 0.0);
            } else {
                refr_depth = 2048.0;
            }
        }
}
        var bg_col = textureSampleLevel(
            view_transmission_texture,
            view_transmission_sampler,
            refr_uv,
            0.0,
        ).rgb;

        // Calibrated scene illumination (post-exposure linear): `GlobalAmbientLight` sits around
        // ~0.90 linear for dynamic props, so scale diffuse ambient into physical overcast range
        // so deep scatter and shoreline foam stay grounded on dark/overcast maps (#5).
        let amb_lin = clamp(lights.ambient_color.rgb * view.exposure, vec3<f32>(0.02), vec3<f32>(1.5));
        var sun_lin = vec3<f32>(0.0);
        var sun_dir = vec3<f32>(0.0, 1.0, 0.0);
        if lights.n_directional_lights > 0u {
            let sun = lights.directional_lights[0];
            sun_dir = q3_safe_normalize(sun.direction_to_light, vec3<f32>(0.0, 1.0, 0.0));
            let sun_ndl = max(dot(pbr_input.N, sun_dir), 0.12);
            sun_lin = clamp(sun.color.rgb * view.exposure * 0.18 * sun_ndl, vec3<f32>(0.0), vec3<f32>(1.1));
        }
        let illum = clamp(amb_lin * 0.30 + sun_lin, vec3<f32>(0.04), vec3<f32>(0.95));

        // Projected sunlit caustics onto submerged seabeds viewed from above water.
@if(DEPTH_PREPASS) {
        if Q3_CAUSTICS_ENABLED && refr_scene_ndc > 1e-6 && water_horiz_mask > 0.25 && pbr_input.N.y > 0.0 && cam_dist < 1100.0 {
            let refr_vp_uv = (refr_uv * full_size - vp_origin) / vp_size;
            let floor_world = position_ndc_to_world(vec3<f32>(uv_to_ndc(refr_vp_uv), refr_scene_ndc));
            let caust = q3_water_caustics(floor_world.xz, time_sec);
            let caust_depth = smoothstep(0.6, 10.0, refr_depth) * exp(-refr_depth * 0.011);
            let caust_dist = 1.0 - smoothstep(260.0, 1100.0, cam_dist);
            let caust_light = max(sun_lin, amb_lin * 0.35) * vec3<f32>(0.78, 0.96, 1.0);
            bg_col += caust_light * (caust * caust_depth * caust_dist * 0.42);
        }
}

        // Wavelength-dependent Beer-Lambert absorption & physical ocean scatter: cap bright
        // authored sea textures (like Battery's `sea_bright_na.tga`) so deep ocean volume always
        // retains rich Atlantic slate-blue/teal depth instead of turning milky white.
        let is_layered_ocean = ((*q3).flags & Q3_FLAG_LAYER_COVERAGE) != 0u;
        let authored_tint = water_orig_albedo.rgb * mix(vec3<f32>(1.0), (*q3).water_tint.rgb, 0.35);
        let authored_lum = dot(water_orig_albedo.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
        let authored_deep = authored_tint * min(1.0, 0.11 / max(authored_lum, 1e-4));
        let default_deep = mix(
            vec3<f32>(0.010, 0.036, 0.058),
            authored_deep,
            0.35,
        );
        let deep_albedo = mix(
            default_deep,
            mix((*q3).exp_water_fog.rgb * 0.48, authored_deep, 0.25),
            step(0.01, (*q3).exp_water_fog.a),
        );
        // Sculpted wave-trough-to-crest contrast gives choppy swells real depth.
        let wave_shade = mix(0.48, 1.36, water_wave_height);
        let deep_scatter = deep_albedo * clamp(illum * 0.95, vec3<f32>(0.06), vec3<f32>(0.88)) * wave_shade;
        let depth_k = select(0.0145, max((*q3).exp_wind.w, 0.006) * 1.20, (*q3).exp_wind.w > 0.001);
        let sigma = vec3<f32>(1.95, 0.92, 0.62) * depth_k;
        let transmittance = exp(-refr_depth * sigma);
        var water_body = bg_col * transmittance + deep_scatter * (vec3<f32>(1.0) - transmittance);
        // Restrained darkened authored wave layer preserves scrolling texture motion without
        // painting opaque cream-white over deep ocean absorption.
        let authored_surf = authored_tint * min(1.0, 0.20 / max(authored_lum, 1e-4));
        let authored_illum = clamp(illum * 0.95, vec3<f32>(0.14), vec3<f32>(0.90));
        let authored_layer = authored_surf * authored_illum * mix(0.68, 1.22, water_wave_height);
        let depth_authored_ramp = select(1.0, smoothstep(14.0, 90.0, refr_depth), water_has_exact_depth);
        let base_authored_w = select(0.20, 0.16, is_layered_ocean || water_orig_albedo.a >= 0.72);
        let authored_mix = clamp(base_authored_w * mix(0.40, 1.0, depth_authored_ramp), 0.08, 0.24);
        water_body = mix(water_body, authored_layer, authored_mix);

        // Reflections: calibrated dielectric Fresnel with energy-conserving IBL attenuation so
        // wave faces reflect the sky and coastal rocks while troughs keep deep Atlantic colour.
        let n_dot_v = clamp(dot(pbr_input.N, pbr_input.V), 0.0, 1.0);
        let grazing_cap = mix(0.58, 0.42, clamp(cam_dist / 2400.0, 0.0, 1.0));
        let fresnel = clamp(
            (0.02 + 0.68 * pow(1.0 - n_dot_v, 4.4)) * (*q3).water_tint.w,
            0.02,
            grazing_cap,
        );
        var refl_dir = reflect(-pbr_input.V, pbr_input.N);
        if pbr_input.N.y >= 0.0 {
            refl_dir.y = max(refl_dir.y, 0.015);
        }
        refl_dir = normalize(refl_dir);
        let sky_fb = q3_water_sky_fallback(
            refl_dir,
            exp_flags,
            (*q3).exp_sky_tint.rgb,
            (*q3).exp_params.w,
            ibl_w,
        ) * mix(0.70, 1.24, clamp(0.5 + dot(water_wave_slope, vec2<f32>(0.7, 0.7)) * 1.6, 0.0, 1.0));
        let refl_color = mix(sky_fb, water_ssr_col, water_ssr_conf);
        let spec_att = pbr_spec * mix(0.34, 0.20, clamp(cam_dist / 2400.0, 0.0, 1.0));
        var refl_contrib = vec3<f32>(0.0);
        var col = vec3<f32>(0.0);
@if(ENVIRONMENT_MAP) {
        // When Bevy's IBL EnvironmentMapLight is active, weight `spec_att` by Fresnel and cap
        // grazing overcast brightness so open ocean keeps sculpted dark troughs and crisp glints.
        let ssr_w = fresnel * water_ssr_conf;
        let ibl_fill = sky_fb * (fresnel * (1.0 - water_ssr_conf) * 0.42);
        let weighted_spec = spec_att * mix(0.30, 0.85, fresnel);
        refl_contrib = water_ssr_col * ssr_w + ibl_fill + weighted_spec;
        col = mix(water_body, water_ssr_col, ssr_w) * (1.0 - fresnel * 0.35) + ibl_fill + weighted_spec;
}
@else {
        refl_contrib = refl_color * fresnel + spec_att;
        col = mix(water_body, refl_color, fresnel) + spec_att;
}

        // Backlit wave-crest subsurface scattering (subtle teal-blue glow through sunlit swells).
        if lights.n_directional_lights > 0u && water_horiz_mask > 0.25 && pbr_input.N.y > 0.0 {
            let sun_back = pow(clamp(dot(-pbr_input.V, sun_dir), 0.0, 1.0), 3.0) * 0.65
                + 0.35 * max(sun_dir.y, 0.0);
            let sss = water_wave_crest * sun_back * (1.0 - fresnel * 0.65)
                * clamp(1.0 - cam_dist / 2200.0, 0.0, 1.0);
            col += vec3<f32>(0.02, 0.16, 0.22) * max(sun_lin, amb_lin * 0.25) * sss * 0.45;
        }

        // Foam: the rock / beach contact fringe riding the swash front, breaking-wave wash and
        // sparse open-sea whitecaps, all eroded by the same drifting foam patches.
        var water_foam_amt = 0.0;
        var water_foam_col = vec3<f32>(0.0);
        if water_has_exact_depth && water_horiz_mask > 0.25 && pbr_input.N.y > 0.0 {
            let shore_depth = min(water_depth_units, water_vert_depth * 1.25) - water_swash_retreat;
            // Skip the foam noise entirely on deep open water with nothing breaking.
            if shore_depth < 60.0 || water_shore_breaker > 0.01 || water_whitecap > 0.01 {
                let foam = q3_water_foam(
                    in.world_position.xz,
                    time_sec,
                    water_depth_units,
                    water_vert_depth,
                    water_swash_retreat,
                    water_shore_breaker,
                    water_swash_uprush,
                    shore_grad.zw,
                    water_wave_height,
                    water_whitecap,
                    world_px,
                    select(0.45, 1.0, is_layered_ocean),
                ) * water_horiz_mask;
                water_foam_amt = foam.x;
                // Foam is a bright diffuse scatterer, so it is lit like a white surface under the
                // same sky and sun as the beach (`illum` itself is calibrated for the dark body).
                let foam_light = clamp(illum * 1.85, vec3<f32>(0.14), vec3<f32>(0.92));
                water_foam_col = vec3<f32>(0.87, 0.91, 0.94) * foam_light * mix(0.82, 1.0, water_foam_amt);
                // Churned, bubble-filled water around the foam reads as a pale milky-green halo.
                col = mix(col, water_foam_col * vec3<f32>(0.60, 0.84, 0.86), foam.y * 0.24);
                col = mix(col, water_foam_col, water_foam_amt * 0.90);
            }
        }

        // Optional water diagnostic view (`water_debug`: 1 = body, 2 = reflection, 3 = depth, 4 = foam).
        let water_debug = (*q3).water_debug;
        if water_debug == 1u {
            col = water_body;
        } else if water_debug == 2u {
            col = refl_contrib;
        } else if water_debug == 3u {
            let d_vis = clamp(min(water_depth_units, water_vert_depth) / 64.0, 0.0, 1.0);
            col = vec3<f32>(1.0 - d_vis, d_vis * 0.65, d_vis);
        } else if water_debug == 4u {
            col = vec3<f32>(water_foam_amt) * water_foam_col;
        }

        let viewing_from_below = (uw_medium > 0u || (*q3).exp_sky_tint.a > 0.5 || (!is_front && in.world_normal.y > 0.35))
            && pbr_input.V.y < -0.02;
        if viewing_from_below {
            water_from_below = true;
            // Snell's window: water-to-air critical angle is ~48.6 deg (cos ~0.661).
            // Inside the cone, refract the live above-water world (`bg_col`) attenuated only by
            // camera-to-surface water distance; outside, show shimmering Total Internal Reflection.
            let uw_surf_n = normalize(vec3<f32>(water_wave_slope.x * 1.35, 1.0, water_wave_slope.y * 1.35));
            let up_cos = clamp(dot(-pbr_input.V, uw_surf_n), 0.0, 1.0);
            let snell_open = smoothstep(0.54, 0.74, up_cos);
            let rim_d = (up_cos - 0.65) * 9.0;
            let snell_rim = exp(-(rim_d * rim_d));
            let cam_trans = exp(-min(cam_dist, 512.0) * sigma * 0.45);
            let refracted_above = bg_col * cam_trans + deep_scatter * (vec3<f32>(1.0) - cam_trans) * 0.45;
            let tir_wave = 0.78 + 0.44 * water_wave_height + water_wave_crest * 0.35;
            let tir_col = (deep_scatter * 1.35 + sky_fb * 0.14) * tir_wave
                + vec3<f32>(0.08, 0.24, 0.30) * illum * (0.28 + 0.35 * water_wave_crest);
            var uw_col = mix(tir_col, refracted_above, snell_open);
            uw_col += vec3<f32>(0.36, 0.78, 0.90) * illum * (snell_rim * 0.38) + pbr_spec * 0.65;
            out.color = vec4<f32>(uw_col, 1.0);
        } else {
            // Shoreline edge. The water plane meets the terrain at the high-water mark; the swash
            // cycle (`water_swash_retreat`) pulls the visible waterline back down the beach from
            // there, leaving a band of dark, glossy wet sand that the next wave covers again.
            // Without swash this reduces to a plain soft intersection feather.
            var edge_alpha = 1.0;
            if water_has_exact_depth && pbr_input.N.y > 0.0 {
                let edge_depth = min(water_depth_units, water_vert_depth * 1.35);
                let water_cov = smoothstep(0.0, 1.5, edge_depth - water_swash_retreat);
                let wet = (1.0 - water_cov)
                    * smoothstep(0.0, 0.7, edge_depth)
                    * smoothstep(0.02, 0.5, water_swash_retreat)
                    * 0.92;
                let wet_col = bg_col * vec3<f32>(0.56, 0.59, 0.63) + sky_fb * (0.03 + fresnel * 0.35);
                edge_alpha = max(water_cov, wet);
                col = mix(wet_col, col, water_cov / max(edge_alpha, 1e-4));
            }
            out.color = vec4<f32>(col, edge_alpha);
        }
    }
}
@if(!PREPASS_PIPELINE && !Q3_CLASSIC) {
    if (exp_flags & Q3_EXP_AERIAL_PERSPECTIVE) != 0u
        && ((*q3).flags & Q3_FLAG_IS_WATER) == 0u
    {
        out.color = q3_aerial_perspective(
            out.color, in.world_position.xyz - view.world_position, cam_dist,
            (*q3).base_tc_offset.w, (*q3).exp_sky_tint.rgb, (*q3).exp_sun_dir,
        );
    }
}
@if(!PREPASS_PIPELINE && DISTANCE_FOG) {
    // Suppress Bevy's linear radial `DistanceFog` inside `main_pass_post_lighting_processing`
    // (defense-in-depth alongside `StandardMaterial::fog_enabled = false`) and evaluate global
    // BSP / `fogvars` / `CS_FOGVARS` / underwater fog in display (sRGB gamma) space with
    // view-forward Z depth (`dot(P - eye, forward)`) to match stock ET:Legacy (#1).
    let wants_global_fog = ((*q3).flags & Q3_FLAG_GLOBAL_FOG) != 0u
        || (pbr_input.material.flags & pbr_types::STANDARD_MATERIAL_FLAGS_FOG_ENABLED_BIT) != 0u;
    pbr_input.material.flags = pbr_input.material.flags
        & (~pbr_types::STANDARD_MATERIAL_FLAGS_FOG_ENABLED_BIT);
@if(Q3_WATER)
    let skip_water_fog = ((*q3).flags & Q3_FLAG_IS_WATER) != 0u
        && ((*q3).water_debug != 0u || (water_hq_active && water_from_below));
@if(!Q3_WATER)
    let skip_water_fog = false;
    var water_surface_y = 0.0;
    var clip_uw_fog = false;
    if uw_medium > 0u {
        let scene_h1 = q3_scene_header1();
        water_surface_y = scene_h1.x + scene_h1.y;
        clip_uw_fog = scene_h1.z > 0.5;
    }
    if fog.mode != 0u && !skip_water_fog {
        if ((*q3).flags & Q3_FLAG_ADDITIVE_FOG) != 0u {
            let fog_alpha = q3_global_fog_alpha(
                in.world_position.xyz,
                water_surface_y,
                clip_uw_fog,
            );
            if any(fog_alpha > vec3<f32>(0.0)) {
                // ET adds the fogged glow onto a gamma-space framebuffer; our HDR target blends
                // in linear, where the same addition over a bright fogged backdrop is several
                // times fainter (Battery's distant lighthouse beam against grey fog). Whatever
                // lies behind this fragment is at least as deep, so its display colour is at
                // least `fog_g * fog_alpha`: add the glow on top of that lower bound in display
                // space and emit the linear difference. Never brighter than ET; unchanged when
                // the fog colour is black.
                let lit_g = q3_srgb_encode_fast(out.color.rgb) * (vec3<f32>(1.0) - fog_alpha);
                let behind_g = q3_srgb_encode_fast(fog.base_color.rgb) * fog_alpha;
                out.color = vec4<f32>(
                    max(
                        q3_srgb_decode_fast(behind_g + lit_g) - q3_srgb_decode_fast(behind_g),
                        vec3<f32>(0.0),
                    ),
                    out.color.a,
                );
            }
        } else if wants_global_fog {
            let fog_alpha = q3_global_fog_alpha(
                in.world_position.xyz,
                water_surface_y,
                clip_uw_fog,
            );
            if any(fog_alpha > vec3<f32>(0.0)) {
                let lit_g = q3_srgb_encode_fast(out.color.rgb);
                let fog_g = q3_srgb_encode_fast(fog.base_color.rgb);
                out.color = vec4<f32>(
                    q3_srgb_decode_fast(mix(lit_g, fog_g, fog_alpha)),
                    out.color.a,
                );
            }
        }
    }
}
@if(!PREPASS_PIPELINE) {
    // Open-sea horizon skirt (`append_open_sea_skirt`): vertex alpha carries `2 + fade`, the
    // fade falling from 1 on the water plane's edge to 0 on the skirt's outer rim, dissolving
    // the playable sea into the 3D skybox ocean behind it. Authored vertex alpha never exceeds
    // 1, so no other water mesh takes this branch.
    if ((*q3).flags & Q3_FLAG_IS_WATER) != 0u && vcol.a > 1.5 {
        let skirt_t = clamp(vcol.a - 2.0, 0.0, 1.0);
        let skirt_fade = skirt_t * skirt_t * (3.0 - 2.0 * skirt_t);
        out.color = vec4<f32>(out.color.rgb, out.color.a * skirt_fade);
    }
}
@if(!PREPASS_PIPELINE)
    let straight_alpha = out.color.a;
@if(!PREPASS_PIPELINE)
    out.color = main_pass_post_lighting_processing(pbr_input, out.color);
@if(!PREPASS_PIPELINE) {
@if(Q3_FOG_VOLUMES) {
    // `RB_FogPass`: blend the volume's fog colour over the finished surface in display space.
    if ((*q3).flags & Q3_FLAG_FOG_PASS) != 0u && scene_fog_count > 0u {
        let eye_et = q3_bevy_to_et(view.world_position);
        let forward_et = q3_bevy_to_et(-q3_safe_normalize(view.world_from_view[2].xyz, vec3<f32>(0.0, 0.0, -1.0)));
        let brush_fog = q3_brush_fog(scene_fog_count, pos_et, eye_et, forward_et);
        if ((*q3).flags & Q3_FLAG_FOG_ONLY) != 0u {
            // Stageless fog shader surface: nothing but the fog pass.
            out.color = vec4<f32>(q3_srgb_decode_fast(brush_fog.rgb), brush_fog.a);
        } else if brush_fog.a > 0.0 {
            let lit_g = q3_srgb_encode_fast(out.color.rgb);
            out.color = vec4<f32>(
                q3_srgb_decode_fast(mix(lit_g, brush_fog.rgb, brush_fog.a)),
                out.color.a,
            );
        }
    }
}
    if ((*q3).flags & Q3_FLAG_SDR_GRADING) != 0u {
        out.color = q3_apply_sdr_grading(out.color, straight_alpha, pbr_input.material.flags);
    }
}

    return out;
}
