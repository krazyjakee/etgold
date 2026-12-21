// ETGold World (`.egw`) GPU-swaying, distance-sinking chunked ground grass shader
// (Bevy 0.20 WESL extension over StandardMaterial, `render/egw_world/grass.rs`).
//
// Vertex layout per chunk batch:
// - `v.position`: chunk-local Bevy Y-up rest position
// - `v.normal`: upward-biased soft terrain normal
// - `v.uv`: texture coordinate (`uv.y = 1` anchored root, `uv.y = 0` free tip)
// - `v.uv_b`: `(height_above_root_qu, clump_phase_rad)`
// - `v.color`: `rgb` = root-to-tip tint * AO, `a` = wind sway weight `[0, 1]`

import bevy_pbr::render::{
    mesh_functions,
    mesh_view_bindings::view,
    view_transformations::position_world_to_clip,
};

@if(!PREPASS_PIPELINE)
import bevy_pbr::render::mesh_view_bindings::globals;
@if(PREPASS_PIPELINE)
import bevy_render::globals::Globals;

@if(!PREPASS_PIPELINE || DEFERRED_PREPASS)
import bevy_pbr::render::pbr_fragment::pbr_input_from_standard_material;

@if(PREPASS_PIPELINE)
import bevy_pbr::prepass::io::{Vertex, VertexOutput, decompress_vertex};
@if(PREPASS_PIPELINE && PREPASS_FRAGMENT)
import bevy_pbr::prepass::io::FragmentOutput;
@if(PREPASS_PIPELINE && DEFERRED_PREPASS)
import bevy_pbr::deferred::functions::deferred_output;
@if(!PREPASS_PIPELINE)
import bevy_pbr::render::{
    forward_io::{Vertex, VertexOutput, FragmentOutput, decompress_vertex},
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
    pbr_types::{STANDARD_MATERIAL_FLAGS_FOG_ENABLED_BIT, STANDARD_MATERIAL_FLAGS_UNLIT_BIT},
};
@if(!PREPASS_PIPELINE && DISTANCE_FOG)
import bevy_pbr::render::mesh_view_bindings::fog;

struct EgwGrassUniform {
    // xy = horizontal sway vector (Quake units), z = layer wind_strength, w = 0
    wind_params: vec4<f32>,
    // x = fade_start_dist, y = fade_end_dist, z = alpha_cutoff, w = 0
    fade_params: vec4<f32>,
}

@group(constants::MATERIAL_BIND_GROUP) @binding(100)
var<uniform> egw_grass: EgwGrassUniform;
@group(constants::MATERIAL_BIND_GROUP) @binding(101)
var egw_grass_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(102)
var egw_grass_sampler: sampler;

@if(PREPASS_PIPELINE)
@group(0) @binding(1) var<uniform> grass_prepass_globals: Globals;

const GRASS_TAU: f32 = 6.28318530718;
const GRASS_CYCLES_1: f32 = 1203.0 / 3600.0;
const GRASS_CYCLES_2: f32 = 2767.0 / 3600.0;

fn bayer4x4(frag_xy: vec2<f32>) -> f32 {
    let p = vec2<u32>(floor(frag_xy)) & vec2<u32>(3u, 3u);
    let m = p.x ^ p.y;
    let b = ((m & 1u) << 3u) | ((p.y & 1u) << 2u) | (m & 2u) | ((p.y & 2u) >> 1u);
    return (f32(b) + 0.5) * (1.0 / 16.0);
}

@vertex
fn vertex(vertex_no_morph: Vertex) -> VertexOutput {
    var out: VertexOutput;
    let v = decompress_vertex(vertex_no_morph, vertex_no_morph.instance_index);
    let world_from_local = mesh_functions::get_world_from_local(vertex_no_morph.instance_index);

    var world_pos = mesh_functions::mesh_position_local_to_world(
        world_from_local,
        vec4<f32>(v.position, 1.0),
    ).xyz;

    // Shadow views use the same LOD origin as the gameplay camera. Keep the
    // wind phase and sinking animation aligned with the visible blades.
    let dist = length(view.lod_view_world_position - world_pos);
    let fade_start = egw_grass.fade_params.x;
    let fade_end = max(egw_grass.fade_params.y, fade_start + 1.0);
    let dist_fade = 1.0 - smoothstep(fade_start, fade_end, dist);
    var coverage = dist_fade;
@if(PREPASS_PIPELINE && VIEW_PROJECTION_ORTHOGRAPHIC) {
    // Dither away the shadow before its chunk leaves the CPU caster budget.
    coverage = min(coverage, 0.30 * (1.0 - smoothstep(480.0, 832.0, dist)));
}
    // Collapse completely faded-out grass blades to degenerate clip-space coords so zero
    // fragments rasterise (any triangle touching `(0, 0, 0, 0)` has zero screen area).
    if coverage <= 0.005 {
        out.position = vec4<f32>(0.0, 0.0, 0.0, 0.0);
@if(PREPASS_PIPELINE && UNCLIPPED_DEPTH_ORTHO_EMULATION) {
        out.unclipped_depth = 0.0;
}
        return out;
    }

    var height_above_root = 0.0;
    var clump_phase = 0.0;
@if(VERTEX_UVS_B) {
    height_above_root = v.uv_b.x;
    clump_phase = v.uv_b.y;
}

    // Smoothly sink tips into the ground root over the distance fade band so grass never pops.
    world_pos.y -= (1.0 - dist_fade) * height_above_root;

    var sway_weight = 0.0;
    var tint = vec3<f32>(1.0);
@if(VERTEX_COLORS) {
    tint = v.color.rgb;
    sway_weight = v.color.a;
}

    if sway_weight > 0.0001 && dist_fade > 0.001 && egw_grass.wind_params.z > 0.0 {
        var time_sec = 0.0;
@if(PREPASS_PIPELINE)
        time_sec = grass_prepass_globals.time;
@if(!PREPASS_PIPELINE)
        time_sec = globals.time;

        let sway = egw_grass.wind_params.xy * egw_grass.wind_params.z;
        let phase_1 = fract(time_sec * GRASS_CYCLES_1) * GRASS_TAU;
        let phase_2 = fract(time_sec * GRASS_CYCLES_2) * GRASS_TAU;
        let spatial = world_pos.x * 0.032 + world_pos.z * 0.028 + clump_phase;
        let gust = sin(spatial + phase_1) * 0.68 + sin(spatial * 2.1 + phase_2 + 1.3) * 0.32;
        let shift = gust * sway_weight * dist_fade;
        world_pos += vec3<f32>(
            sway.x * shift,
            -abs(shift) * length(sway) * 0.14,
            sway.y * shift,
        );
    }

    out.world_position = vec4<f32>(world_pos, 1.0);
    out.position = position_world_to_clip(world_pos);
@if(PREPASS_PIPELINE && UNCLIPPED_DEPTH_ORTHO_EMULATION) {
    out.unclipped_depth = out.position.z;
    out.position.z = min(out.position.z, 1.0);
}

@if(VERTEX_UVS_A) {
    out.uv = v.uv;
}
@if(VERTEX_UVS_B) {
    out.uv_b = v.uv_b;
}
@if(!PREPASS_PIPELINE || NORMAL_PREPASS_OR_DEFERRED_PREPASS) {
    var wn = vec3<f32>(0.0, 1.0, 0.0);
@if(VERTEX_NORMALS) {
    wn = mesh_functions::mesh_normal_local_to_world(v.normal, vertex_no_morph.instance_index);
}
    out.world_normal = wn;
}
@if(VERTEX_COLORS) {
    out.color = vec4<f32>(tint, coverage);
}
@if(VERTEX_OUTPUT_INSTANCE_INDEX) {
    out.instance_index = vertex_no_morph.instance_index;
}
    return out;
}

@if(PREPASS_PIPELINE && !PREPASS_FRAGMENT)
@fragment
fn fragment(in: VertexOutput) {
    var fade = 1.0;
@if(VERTEX_COLORS) {
    fade = in.color.a;
}
    if fade <= 0.005 {
        discard;
    }
    if fade < 0.30 {
        let dither = fade / 0.30;
        if dither <= bayer4x4(in.position.xy) {
            discard;
        }
    }

    var uv = vec2<f32>(0.5, 0.5);
@if(VERTEX_UVS_A) {
    uv = in.uv;
}
    let texel = textureSample(egw_grass_texture, egw_grass_sampler, uv);
    let cutoff = max(egw_grass.fade_params.z, 0.15);
    if texel.a < cutoff {
        discard;
    }
}

@if(!PREPASS_PIPELINE || PREPASS_FRAGMENT)
@fragment
fn fragment(
    in: VertexOutput,
    @builtin(front_facing) is_front: bool,
) -> FragmentOutput {
    var fade = 1.0;
    var tint = vec3<f32>(1.0);
@if(VERTEX_COLORS) {
    tint = in.color.rgb;
    fade = in.color.a;
}
    if fade <= 0.005 {
        discard;
    }
    // Gentle Bayer screen-door fade over the final 25% of visibility.
    if fade < 0.30 {
        let dither = fade / 0.30;
        if dither <= bayer4x4(in.position.xy) {
            discard;
        }
    }

    var uv = vec2<f32>(0.5, 0.5);
@if(VERTEX_UVS_A) {
    uv = in.uv;
}
    let texel = textureSample(egw_grass_texture, egw_grass_sampler, uv);
    let cutoff = max(egw_grass.fade_params.z, 0.15);
    if texel.a < cutoff {
        discard;
    }

    var base_n = vec3<f32>(0.0, 1.0, 0.0);
@if(!PREPASS_PIPELINE || NORMAL_PREPASS_OR_DEFERRED_PREPASS) {
    base_n = in.world_normal;
}
    // Each card carries a terrain normal with a small azimuthal offset. Both
    // sides represent the same tuft, so viewing the back must not invert the slope.
    let world_n = normalize(base_n);
    let root_ao = mix(0.55, 1.0, smoothstep(0.0, 0.55, 1.0 - uv.y));

@if(PREPASS_PIPELINE) {
@if(DEFERRED_PREPASS) {
    var pbr_input = pbr_input_from_standard_material(in, is_front);
    pbr_input.material.base_color = vec4<f32>(texel.rgb * tint, 1.0);
    pbr_input.diffuse_occlusion *= vec3<f32>(root_ao);
    pbr_input.N = world_n;
    pbr_input.world_normal = world_n;
    return deferred_output(in, pbr_input);
} @else {
    var out: FragmentOutput;
@if(UNCLIPPED_DEPTH_ORTHO_EMULATION) {
    out.frag_depth = in.unclipped_depth;
}
@if(NORMAL_PREPASS) {
    out.normal = vec4<f32>(world_n * 0.5 + vec3<f32>(0.5), 1.0);
}
    return out;
}
} @else {
    var pbr_input = pbr_input_from_standard_material(in, is_front);
    pbr_input.material.base_color = vec4<f32>(texel.rgb * tint, 1.0);
    pbr_input.diffuse_occlusion *= vec3<f32>(root_ao);
    pbr_input.N = world_n;
    pbr_input.world_normal = world_n;

    var out: FragmentOutput;
    if (pbr_input.material.flags & STANDARD_MATERIAL_FLAGS_UNLIT_BIT) == 0u {
        out.color = apply_pbr_lighting(pbr_input);
    } else {
        out.color = pbr_input.material.base_color;
    }
@if(DISTANCE_FOG) {
    let wants_fog = (pbr_input.material.flags & STANDARD_MATERIAL_FLAGS_FOG_ENABLED_BIT) != 0u;
    pbr_input.material.flags = pbr_input.material.flags & (~STANDARD_MATERIAL_FLAGS_FOG_ENABLED_BIT);
    out.color = egw_apply_display_fog(in.world_position.xyz, out.color, wants_fog);
}
    out.color = main_pass_post_lighting_processing(pbr_input, out.color);
    return out;
}
}

@if(!PREPASS_PIPELINE && DISTANCE_FOG)
fn egw_srgb_encode_fast(c: vec3<f32>) -> vec3<f32> {
    let x = max(c, vec3<f32>(0.0));
    let s1 = sqrt(x);
    let s2 = sqrt(s1);
    let s3 = sqrt(s2);
    let mid = 0.662002687 * s1 + 0.684122060 * s2 - 0.323583601 * s3 - 0.0225411470 * x;
    let hi = vec3<f32>(1.0) + (s1 - vec3<f32>(1.0)) * (1.055 / 1.2);
    let curve = select(mid, hi, x > vec3<f32>(1.0));
    return select(curve, x * 12.92, x <= vec3<f32>(0.0031308));
}

@if(!PREPASS_PIPELINE && DISTANCE_FOG)
fn egw_srgb_decode_fast(c: vec3<f32>) -> vec3<f32> {
    let y = max(c, vec3<f32>(0.0));
    let mid = y * (y * (y * 0.305306011 + vec3<f32>(0.682171111)) + vec3<f32>(0.012522878));
    let u = vec3<f32>(1.0) + (y - vec3<f32>(1.0)) * (1.2 / 1.055);
    let hi = u * u;
    let curve = select(mid, hi, y > vec3<f32>(1.0));
    return select(curve, y / 12.92, y <= vec3<f32>(0.04045));
}

// Display-space view-forward-Z distance fog matching `q3_enhanced.wgsl::q3_global_fog_alpha`.
@if(!PREPASS_PIPELINE && DISTANCE_FOG)
fn egw_apply_display_fog(
    world_pos: vec3<f32>,
    color: vec4<f32>,
    fog_enabled: bool,
) -> vec4<f32> {
    if !fog_enabled || fog.mode == 0u || fog.base_color.a <= 0.0 {
        return color;
    }
    let fwd_raw = view.world_from_view[2].xyz;
    let fwd_len_sq = dot(fwd_raw, fwd_raw);
    let view_forward = select(
        vec3<f32>(0.0, 0.0, -1.0),
        -fwd_raw * inverseSqrt(max(fwd_len_sq, 1e-12)),
        fwd_len_sq > 1e-12,
    );
    let forward_z = max(dot(world_pos - view.world_position, view_forward), 0.0);
    var fog_alpha = vec3<f32>(0.0);
    if fog.mode == 1u {
        let span = max(fog.be.y - fog.be.x, 1e-4);
        let raw = clamp((forward_z - fog.be.x) / span, 0.0, 1.0);
        fog_alpha = vec3<f32>(clamp(fog.base_color.a * raw, 0.0, 1.0));
    } else if fog.mode == 2u {
        let raw = 1.0 - exp(-forward_z * max(fog.be.x, 0.0));
        fog_alpha = vec3<f32>(clamp(fog.base_color.a * raw, 0.0, 1.0));
    } else if fog.mode == 3u {
        let d = forward_z * max(fog.be.x, 0.0);
        let raw = 1.0 - exp(-(d * d));
        fog_alpha = vec3<f32>(clamp(fog.base_color.a * raw, 0.0, 1.0));
    } else if fog.mode == 4u {
        let ext = vec3<f32>(1.0) - exp(-forward_z * max(fog.be, vec3<f32>(0.0)));
        fog_alpha = clamp(ext * fog.base_color.a, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if any(fog_alpha > vec3<f32>(0.0)) {
        let lit_g = egw_srgb_encode_fast(color.rgb);
        let fog_g = egw_srgb_encode_fast(fog.base_color.rgb);
        return vec4<f32>(egw_srgb_decode_fast(mix(lit_g, fog_g, fog_alpha)), color.a);
    }
    return color;
}
