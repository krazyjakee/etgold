// ETGold Q3EnhancedMaterial dedicated prepass fragment shader (depth / normal / motion-vector
// prepass and shadow passes, #278).
//
// Split out from the 4,200-line `q3_enhanced.wgsl` forward/deferred shader so Bevy's single-mutex
// WESL/Naga `ShaderCache` compiles every depth, shadow, and normal prepass permutation from a
// minimal ~300-line module instead of reparsing the entire PBR + water + multi-stage shader.
//
// Mirrors Bevy's `pbr_prepass.wesl` with Q3's base `tcGen` / `tcMod`, `alphaGen`, `distanceCull`,
// and `alphaFunc LT128` cutouts so depth prepasses and shadows match the main pass.
//
// The material uniform structs below are spliced in from `q3_enhanced.wgsl` when the shader is
// registered (`q3_prepass_shader_source_with_body`), so both modules always share the exact layout.

@if(BINDLESS)
import bevy_render::bindless::{bindless_samplers_filtering, bindless_textures_2d};

import bevy_pbr::{
    prepass::io::{VertexOutput, FragmentOutput},
    render::{
        pbr_bindings,
        pbr_types,
        pbr_functions,
        pbr_prepass_functions,
        mesh_bindings::mesh,
        mesh_view_bindings::view,
        mesh_functions,
    },
};
@if(BINDLESS)
import bevy_pbr::render::pbr_bindings::material_indices;
import bevy_render::globals::Globals;

//#Q3_MATERIAL_STRUCTS

@if(BINDLESS) {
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
}

// Prepass view layout: globals live at binding 1 (`prepass_view_layout_*`), not at the forward
// pass's `mesh_view_bindings::globals` slot.
@group(0) @binding(1) var<uniform> q3_prepass_globals: Globals;

const Q3_FLAG_HAS_TC_TURB: u32               = 1u << 4u;
const Q3_FLAG_BASE_ALPHA_VERTEX: u32         = 1u << 8u;
const Q3_FLAG_BASE_TCGEN_ENV: u32            = 1u << 9u;
const Q3_FLAG_BASE_ALPHA_ONE_MINUS_VERTEX: u32 = 1u << 11u;
const Q3_FLAG_DISTANCE_CULL: u32             = 1u << 12u;
const Q3_FLAG_BASE_OPAQUE_ALPHA: u32         = 1u << 14u;
const Q3_FLAG_ALPHA_LT128: u32               = 1u << 19u;
const Q3_FLAG_HAS_TC_MOD: u32                = 1u << 26u;

const Q3_EXT_TCGEN_VECTOR: u32          = 1u << 0u;
const Q3_EXT_TCGEN_LIGHTMAP: u32        = 1u << 1u;
const Q3_EXT_STRETCH: u32               = 1u << 2u;
const Q3_EXT_RGB_ONE_MINUS_VERTEX: u32  = 1u << 3u;
const Q3_EXT_ALPHA_SPECULAR: u32        = 1u << 4u;
const Q3_EXT_ALPHA_PORTAL: u32          = 1u << 5u;
const Q3_EXT_ALPHA_NORMALZFADE: u32     = 1u << 6u;
const Q3_EXT_RGB_ENTITY: u32            = 1u << 8u;
const Q3_EXT_RGB_ONE_MINUS_ENTITY: u32  = 1u << 9u;
const Q3_EXT_ALPHA_ENTITY: u32          = 1u << 10u;
const Q3_EXT_ALPHA_ONE_MINUS_ENTITY: u32 = 1u << 11u;
const Q3_EXT_CLAMPMAP: u32              = 1u << 12u;
const Q3_EXT_ENTITY_MASK: u32 = Q3_EXT_RGB_ENTITY
    | Q3_EXT_RGB_ONE_MINUS_ENTITY
    | Q3_EXT_ALPHA_ENTITY
    | Q3_EXT_ALPHA_ONE_MINUS_ENTITY;

const Q3_WAVE_SIN: u32              = 1u;
const Q3_WAVE_TRIANGLE: u32         = 2u;
const Q3_WAVE_SQUARE: u32           = 3u;
const Q3_WAVE_SAWTOOTH: u32         = 4u;
const Q3_WAVE_INVERSE_SAWTOOTH: u32 = 5u;

const TAU: f32 = 6.28318530718;

fn q3_stage_time() -> f32 {
@if(BINDLESS)
    let q3 = &q3_array[q3_data_idx];
@else
    let q3 = &q3_uniform;
    let t = q3_prepass_globals.time;
    return select(t, (*q3).runtime.x, (*q3).runtime.x >= 0.0) - (*q3).light_params.w;
}

fn q3_entity_color(instance_index: u32) -> vec4<f32> {
@if(BINDLESS)
    let q3 = &q3_array[q3_data_idx];
@else
    let q3 = &q3_uniform;
    var c = vec4<f32>(1.0);
@if(VERTEX_OUTPUT_INSTANCE_INDEX)
    if ((*q3).stage_ext[0].modes.x & Q3_EXT_ENTITY_MASK) != 0u {
        c = unpack4x8unorm(~mesh_functions::get_tag(instance_index));
    }
    return c;
}

fn q3_bevy_to_et(v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(v.x, -v.z, v.y);
}

fn q3_safe_normalize(v: vec3<f32>, fallback: vec3<f32>) -> vec3<f32> {
    let len_sq = dot(v, v);
    if !(len_sq > 1e-8) {
        return fallback;
    }
    return v * inverseSqrt(len_sq);
}

fn q3_environment_uv(world_position: vec3<f32>, world_normal: vec3<f32>) -> vec2<f32> {
    let p = q3_bevy_to_et(world_position);
    let n = q3_safe_normalize(q3_bevy_to_et(world_normal), vec3<f32>(0.0, 0.0, 1.0));
    let eye = q3_bevy_to_et(view.world_position);
    let viewer = q3_safe_normalize(eye - p, vec3<f32>(1.0, 0.0, 0.0));
    let d2 = 2.0 * dot(n, viewer);
    let reflected = n * d2 - viewer;
    return vec2<f32>(0.5 + reflected.y * 0.5, 0.5 - reflected.z * 0.5);
}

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

fn q3_tcgen_vector(ext: Q3StageExt, pos_et: vec3<f32>) -> vec2<f32> {
    return vec2<f32>(dot(pos_et, ext.tc_vec_s.xyz), dot(pos_et, ext.tc_vec_t.xyz));
}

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

fn q3_wave(func: u32, wave: vec4<f32>, time_sec: f32) -> f32 {
    if func < Q3_WAVE_SIN || func > Q3_WAVE_INVERSE_SAWTOOTH {
        return 1.0;
    }
    return clamp(q3_wave_raw(func, wave, time_sec), 0.0, 1.0);
}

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
        let inv = vec3<f32>(1.0) - q3_srgb_encode(min(vcol.rgb, vec3<f32>(1.0)));
        c = vec4<f32>(c.rgb * q3_srgb_decode(inv), c.a);
    }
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

fn q3_prepass_alpha_discard(in: VertexOutput) {
@if(Q3_DISTANCE_CULL || MAY_DISCARD) {
@if(BINDLESS)
    let q3 = &q3_array[q3_data_idx];
@else
    let q3 = &q3_uniform;
    var cull_fade = 1.0;
    var culled = false;
@if(VIEW_PROJECTION_NONSTANDARD) {
    if ((*q3).flags & Q3_FLAG_DISTANCE_CULL) != 0u {
        let view_forward = -q3_safe_normalize(
            view.world_from_view[2].xyz,
            vec3<f32>(0.0, 0.0, -1.0),
        );
        var radix = 1.0;
@if(VERTEX_UVS_B) {
        radix = max(in.uv_b.x, 1.0);
}
        let z = dot(in.world_position.xyz - view.world_position, view_forward) * radix;
        cull_fade = ((*q3).fade_params.x - z) * (*q3).fade_params.y;
        culled = cull_fade < (*q3).fade_params.z;
    }
}
@if(MAY_DISCARD) {
    // Keep position derivatives in uniform control flow for Naga uniformity before any branch or
    // `discard`, but only pay `cross`/`q3_safe_normalize`/`q3_bevy_to_et` when env-UV or normal
    // alpha-gen actually consumes the surface normal.
@if(!NORMAL_PREPASS_OR_DEFERRED_PREPASS)
    let dpdx_p = dpdx(in.world_position.xyz);
@if(!NORMAL_PREPASS_OR_DEFERRED_PREPASS)
    let dpdy_p = dpdy(in.world_position.xyz);
    let time_sec = q3_stage_time();
    let pos_et = q3_bevy_to_et(in.world_position.xyz);
    let base_ext_modes = (*q3).stage_ext[0].modes.x;
    let need_normal = ((*q3).flags & Q3_FLAG_BASE_TCGEN_ENV) != 0u
        || (base_ext_modes & (Q3_EXT_ALPHA_SPECULAR | Q3_EXT_ALPHA_NORMALZFADE)) != 0u;
    var prepass_normal = vec3<f32>(0.0, 1.0, 0.0);
    var n_et = vec3<f32>(0.0, 0.0, 1.0);
    if need_normal {
@if(NORMAL_PREPASS_OR_DEFERRED_PREPASS) {
        prepass_normal = in.world_normal;
} @else {
        prepass_normal = q3_safe_normalize(cross(dpdy_p, dpdx_p), vec3<f32>(0.0, 1.0, 0.0));
}
        n_et = q3_bevy_to_et(prepass_normal);
    }
@if(BINDLESS)
    let pbr_mat = &pbr_bindings::material_array[material_indices[q3_slot].material];
@else
    let pbr_mat = &pbr_bindings::material;
    let flags = (*pbr_mat).flags;
    var color = (*pbr_mat).base_color;
@if(VERTEX_UVS_A) {
    var uv = in.uv;
    if ((*q3).flags & Q3_FLAG_BASE_TCGEN_ENV) != 0u {
        uv = q3_environment_uv(in.world_position.xyz, prepass_normal);
    }
    if ((*q3).flags & Q3_FLAG_HAS_TC_MOD) != 0u {
        let base_ext = (*q3).stage_ext[0].modes.x;
@if(VERTEX_UVS_B) {
        if (base_ext & Q3_EXT_TCGEN_LIGHTMAP) != 0u {
            uv = in.uv_b;
        }
}
        if (base_ext & Q3_EXT_TCGEN_VECTOR) != 0u {
            uv = q3_tcgen_vector((*q3).stage_ext[0], pos_et);
        }
        uv = apply_q3_tcmod(uv, time_sec);
    }
    uv = ((*pbr_mat).uv_transform * vec3<f32>(uv, 1.0)).xy;
    if (flags & pbr_types::STANDARD_MATERIAL_FLAGS_BASE_COLOR_TEXTURE_BIT) != 0u {
@if(BINDLESS)
        let base_tex = bindless_textures_2d[material_indices[q3_slot].base_color_texture];
@else
        let base_tex = pbr_bindings::base_color_texture;
@if(BINDLESS)
        let base_samp = bindless_samplers_filtering[material_indices[q3_slot].base_color_sampler];
@else
        let base_samp = pbr_bindings::base_color_sampler;
        color = color * textureSampleBias(
            base_tex,
            base_samp,
            uv,
            view.mip_bias,
        );
    }
}
    if culled {
        discard;
    }
    var base_mod = (*q3).base_color_mod;
    if (*q3).wave_funcs.x != 0u {
        base_mod = q3_wave_color(
            base_mod,
            (*q3).wave_funcs.x,
            (*q3).rgb_waves[0],
            (*q3).alpha_waves[0],
            time_sec,
        );
    }
    var vcol = vec4<f32>(1.0);
@if(VERTEX_COLORS) {
    vcol = in.color;
}
    var ent = vec4<f32>(1.0);
@if(VERTEX_OUTPUT_INSTANCE_INDEX) {
    ent = q3_entity_color(in.instance_index);
}
    var c = color * base_mod;
    if ((*q3).flags & Q3_FLAG_BASE_ALPHA_VERTEX) != 0u {
        c.a *= vcol.a;
    }
    if ((*q3).flags & Q3_FLAG_BASE_ALPHA_ONE_MINUS_VERTEX) != 0u {
        c.a *= 1.0 - vcol.a;
    }
    c = q3_ext_gen((*q3).stage_ext[0], c, vcol, pos_et, n_et, ent);
@if(VIEW_PROJECTION_NONSTANDARD) {
    if ((*q3).flags & Q3_FLAG_DISTANCE_CULL) != 0u {
        c.a *= min(cull_fade, 1.0);
    }
}
    if ((*q3).flags & Q3_FLAG_ALPHA_LT128) != 0u {
        c.a = 1.0 - c.a - 1e-6;
    }
    if ((*q3).flags & Q3_FLAG_BASE_OPAQUE_ALPHA) != 0u {
        c.a = 1.0;
    }
    pbr_prepass_functions::prepass_alpha_discard(
        flags,
        (*pbr_mat).alpha_cutoff,
        c,
    );
}
@else {
    if culled {
        discard;
    }
}
}
}

@if(PREPASS_FRAGMENT)
@fragment
fn fragment(
    in: VertexOutput,
    @builtin(front_facing) is_front: bool,
) -> FragmentOutput {
@if(BINDLESS) {
    q3_slot = mesh[in.instance_index].material_and_lightmap_bind_group_slot & 0xffffu;
    q3_data_idx = q3_indices[q3_slot].params;
}
@if(BINDLESS)
    let q3 = &q3_array[q3_data_idx];
@else
    let q3 = &q3_uniform;
@if(BINDLESS)
    let pbr_mat = &pbr_bindings::material_array[material_indices[q3_slot].material];
@else
    let pbr_mat = &pbr_bindings::material;
    let flags = (*pbr_mat).flags;
    let uv_transform = (*pbr_mat).uv_transform;

@if(VISIBILITY_RANGE_DITHER)
    pbr_functions::visibility_range_dither(in.position, in.visibility_range_dither);

    q3_prepass_alpha_discard(in);

    var out: FragmentOutput;

@if(UNCLIPPED_DEPTH_ORTHO_EMULATION)
    out.frag_depth = in.unclipped_depth;

@if(NORMAL_PREPASS)
    if (flags & pbr_types::STANDARD_MATERIAL_FLAGS_UNLIT_BIT) == 0u {
        let double_sided = (flags & pbr_types::STANDARD_MATERIAL_FLAGS_DOUBLE_SIDED_BIT) != 0u;
        let mesh_flags = mesh[in.instance_index].flags;
        let is_logically_front = pbr_functions::winding_corrected_front_facing(mesh_flags, is_front);
        let world_normal = pbr_functions::prepare_world_normal(
            in.world_normal,
            double_sided,
            is_logically_front,
        );
        var normal = world_normal;
@if(VERTEX_UVS) {
@if(VERTEX_TANGENTS) {
@if(STANDARD_MATERIAL_NORMAL_MAP) {
        var base_uv = vec2<f32>(0.0);
@if(STANDARD_MATERIAL_NORMAL_MAP_UV_B) {
        base_uv = in.uv_b;
}
@else {
@if(VERTEX_UVS_A) {
        base_uv = in.uv;
}
        if ((*q3).flags & Q3_FLAG_BASE_TCGEN_ENV) == 0u && ((*q3).flags & Q3_FLAG_HAS_TC_MOD) != 0u {
            let base_ext = (*q3).stage_ext[0].modes.x;
@if(VERTEX_UVS_B) {
            if (base_ext & Q3_EXT_TCGEN_LIGHTMAP) != 0u {
                base_uv = in.uv_b;
            }
}
            if (base_ext & Q3_EXT_TCGEN_VECTOR) != 0u {
                base_uv = q3_tcgen_vector((*q3).stage_ext[0], q3_bevy_to_et(in.world_position.xyz));
            }
            base_uv = apply_q3_tcmod(base_uv, q3_stage_time());
        }
}
        let uv = (uv_transform * vec3(base_uv, 1.0)).xy;
@if(BINDLESS)
        let norm_tex = bindless_textures_2d[material_indices[q3_slot].normal_map_texture];
@else
        let norm_tex = pbr_bindings::normal_map_texture;
@if(BINDLESS)
        let norm_samp = bindless_samplers_filtering[material_indices[q3_slot].normal_map_sampler];
@else
        let norm_samp = pbr_bindings::normal_map_sampler;
        let Nt = textureSampleBias(
            norm_tex,
            norm_samp,
            uv,
            view.mip_bias,
        ).rgb;
        let TBN = pbr_functions::calculate_tbn_mikktspace(normal, in.world_tangent);
        normal = pbr_functions::apply_normal_mapping(
            flags,
            TBN,
            double_sided,
            is_logically_front,
            Nt,
        );
}
}
}
        out.normal = vec4(normal * 0.5 + vec3(0.5), 1.0);
    } else {
        out.normal = vec4(in.world_normal * 0.5 + vec3(0.5), 1.0);
    }

@if(MOTION_VECTOR_PREPASS)
    out.motion_vector = pbr_prepass_functions::calculate_motion_vector(
        in.world_position,
        in.previous_world_position,
    );

    return out;
}

@if(!PREPASS_FRAGMENT)
@fragment
fn fragment(in: VertexOutput) {
@if(BINDLESS) {
    q3_slot = mesh[in.instance_index].material_and_lightmap_bind_group_slot & 0xffffu;
    q3_data_idx = q3_indices[q3_slot].params;
}
    q3_prepass_alpha_discard(in);
}
