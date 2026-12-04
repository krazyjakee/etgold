// ETGold World (`.egw`) baked hemi-octahedral impostor shader (Bevy 0.20 WESL extension over
// StandardMaterial, #139, `render/egw_world/impostor.rs`).
//
// Works identically for single-instance impostors and spatially chunked multi-impostor batches:
// - `vertex.position`: instance bounding-sphere centre in local mesh space (world space for
//   chunked impostor meshes).
// - `vertex.uv`: quad corner UV in `[0, 1]^2` (`(0,1)` bottom-left .. `(1,0)` top-right).
// - `vertex.uv_b`: `(sphere_radius, yaw_radians)` in Bevy Y-up space.
// - `vertex.color`: RGB instance tint (`A` unused on input; carries per-impostor distance fade to
//   the fragment shader for smooth screen-door cross-fading without fog).
//
// The vertex shader expands each quad around its centre facing the camera, rotates the view
// direction into the prop's local frame (`-yaw`), selects the matching hemi-octahedral atlas cell,
// and forwards `(cos(yaw), sin(yaw))` in `uv_b` so the fragment shader rotates the baked normal
// back into world space for full PBR sun + ambient lighting.

import bevy_pbr::render::{
    mesh_functions,
    mesh_view_bindings::view,
    pbr_functions,
    view_transformations::position_world_to_clip,
};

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

struct EgwImpostorUniform {
    // x = grid cells per axis (e.g. 6.0), y = cell pixels (e.g. 48.0), z = alpha cutoff, w = 0.
    atlas_params: vec4<f32>,
    // Per-impostor distance fade band in world units:
    // x = fade_in_start, y = fade_in_end, z = fade_out_start, w = fade_out_end.
    // Set x == y == 0 and z == w == 0 to disable shader distance fade (e.g. VisibilityRange only).
    fade_range: vec4<f32>,
}

@group(constants::MATERIAL_BIND_GROUP) @binding(100)
var<uniform> egw_impostor: EgwImpostorUniform;
@group(constants::MATERIAL_BIND_GROUP) @binding(101)
var egw_impostor_albedo: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(102)
var egw_impostor_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(103)
var egw_impostor_normal: texture_2d<f32>;

// Hemi-octahedral projection from a unit direction with `y >= 0` to `[0, 1]^2`.
fn hemi_oct_encode(dir_in: vec3<f32>) -> vec2<f32> {
    let d = vec3<f32>(dir_in.x, max(dir_in.y, 0.0), dir_in.z);
    let l1 = max(abs(d.x) + abs(d.y) + abs(d.z), 1e-5);
    let ox = d.x / l1;
    let oz = d.z / l1;
    return clamp(vec2<f32>(0.5 * (ox + oz) + 0.5, 0.5 * (ox - oz) + 0.5), vec2<f32>(0.0), vec2<f32>(1.0));
}

// 4x4 Bayer screen-door threshold in `[0, 1)` for fog-free LOD / cull cross-fades.
fn bayer4x4(frag_xy: vec2<f32>) -> f32 {
    let p = vec2<u32>(floor(frag_xy)) & vec2<u32>(3u, 3u);
    let idx = p.y * 4u + p.x;
    var table = array<f32, 16>(
        0.0,  8.0,  2.0, 10.0,
        12.0, 4.0, 14.0,  6.0,
        3.0, 11.0,  1.0,  9.0,
        15.0, 7.0, 13.0,  5.0,
    );
    return (table[idx] + 0.5) / 16.0;
}

@vertex
fn vertex(vertex_no_morph: Vertex) -> VertexOutput {
    var out: VertexOutput;
    let v = decompress_vertex(vertex_no_morph, vertex_no_morph.instance_index);
    let world_from_local = mesh_functions::get_world_from_local(vertex_no_morph.instance_index);

    let center_world = mesh_functions::mesh_position_local_to_world(
        world_from_local,
        vec4<f32>(v.position, 1.0),
    ).xyz;
    let to_cam = view.world_position - center_world;
    let dist = max(length(to_cam), 1e-4);
    let dir = to_cam / dist;

    // Extract entity uniform scale and yaw from `world_from_local` (1.0 / 0.0 for world-space
    // chunked batches, non-trivial for single-entity impostors).
    let entity_scale = max(length(world_from_local[0].xyz), 1e-4);
    let entity_yaw = atan2(-world_from_local[0].z, world_from_local[0].x);

    var radius = 64.0 * entity_scale;
    var yaw = entity_yaw;
@if(VERTEX_UVS_B) {
    radius = max(v.uv_b.x, 1.0) * entity_scale;
    yaw = entity_yaw + v.uv_b.y;
}

    var corner_uv = vec2<f32>(0.5, 0.5);
@if(VERTEX_UVS_A) {
    corner_uv = v.uv;
}
    let corner = vec2<f32>(corner_uv.x * 2.0 - 1.0, (1.0 - corner_uv.y) * 2.0 - 1.0);

    // Spherical billboard basis matching the hemi-octahedral atlas baker.
    let up_ref = select(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(0.0, 0.0, -1.0), abs(dir.y) > 0.99);
    let right = normalize(cross(up_ref, dir));
    let up = normalize(cross(dir, right));

    // Per-impostor distance fade in `[0, 1]`.
    let fr = egw_impostor.fade_range;
    var fade = 1.0;
    if fr.y > fr.x {
        fade = fade * clamp((dist - fr.x) / max(fr.y - fr.x, 1e-3), 0.0, 1.0);
    }
    if fr.w > fr.z && fr.w > 0.0 {
        fade = fade * (1.0 - clamp((dist - fr.z) / max(fr.w - fr.z, 1e-3), 0.0, 1.0));
    }
    // Collapse completely faded-out quads to a degenerate point so zero fragments rasterise.
    let eff_radius = select(radius, 0.0, fade <= 0.001);
    let world_pos = center_world + (right * corner.x + up * corner.y) * eff_radius;

    out.world_position = vec4<f32>(world_pos, 1.0);
    out.position = position_world_to_clip(world_pos);
@if(PREPASS_PIPELINE && UNCLIPPED_DEPTH_ORTHO_EMULATION) {
    out.unclipped_depth = out.position.z;
    out.position.z = min(out.position.z, 1.0);
}

    // Rotate view direction into prop-local frame (`-yaw` about +Y) for atlas cell lookup.
    let cy = cos(yaw);
    let sy = sin(yaw);
    let local_dir = vec3<f32>(
        dir.x * cy - dir.z * sy,
        dir.y,
        dir.x * sy + dir.z * cy,
    );
    let oct_uv = hemi_oct_encode(local_dir);
    let grid = max(egw_impostor.atlas_params.x, 1.0);
    let cell_px = max(egw_impostor.atlas_params.y, 4.0);
    let cell = clamp(floor(oct_uv * (grid - 1.0) + vec2<f32>(0.5)), vec2<f32>(0.0), vec2<f32>(grid - 1.0));
    let pad = 0.5 / cell_px;
    let inner_uv = clamp(corner_uv, vec2<f32>(pad), vec2<f32>(1.0 - pad));
    let atlas_uv = (cell + inner_uv) / grid;

@if(VERTEX_UVS_A) {
    out.uv = atlas_uv;
}
@if(VERTEX_UVS_B) {
    out.uv_b = vec2<f32>(cy, sy);
}
@if(!PREPASS_PIPELINE || NORMAL_PREPASS_OR_DEFERRED_PREPASS) {
    out.world_normal = dir;
}
@if(VERTEX_COLORS) {
    out.color = vec4<f32>(v.color.rgb, fade);
}
@if(VERTEX_OUTPUT_INSTANCE_INDEX) {
    out.instance_index = vertex_no_morph.instance_index;
}
@if(VISIBILITY_RANGE_DITHER) {
    out.visibility_range_dither = mesh_functions::get_visibility_range_dither_level(
        vertex_no_morph.instance_index,
        vec4<f32>(center_world, 1.0),
    );
}
    return out;
}

@if(PREPASS_PIPELINE && !PREPASS_FRAGMENT)
@fragment
fn fragment(in: VertexOutput) {
@if(VISIBILITY_RANGE_DITHER) {
    pbr_functions::visibility_range_dither(in.position, in.visibility_range_dither);
}
@if(VERTEX_COLORS) {
    if in.color.a < 0.999 && in.color.a <= bayer4x4(in.position.xy) {
        discard;
    }
}

    var atlas_uv = vec2<f32>(0.5, 0.5);
@if(VERTEX_UVS_A) {
    atlas_uv = in.uv;
}
    let albedo_sample = textureSample(egw_impostor_albedo, egw_impostor_sampler, atlas_uv);
    let cutoff = max(egw_impostor.atlas_params.z, 0.05);
    if albedo_sample.a < cutoff {
        discard;
    }
}

@if(!PREPASS_PIPELINE || PREPASS_FRAGMENT)
@fragment
fn fragment(
    in: VertexOutput,
    @builtin(front_facing) is_front: bool,
) -> FragmentOutput {
@if(VISIBILITY_RANGE_DITHER) {
    pbr_functions::visibility_range_dither(in.position, in.visibility_range_dither);
}
@if(VERTEX_COLORS) {
    if in.color.a < 0.999 && in.color.a <= bayer4x4(in.position.xy) {
        discard;
    }
}

    var atlas_uv = vec2<f32>(0.5, 0.5);
@if(VERTEX_UVS_A) {
    atlas_uv = in.uv;
}
    let albedo_sample = textureSample(egw_impostor_albedo, egw_impostor_sampler, atlas_uv);
    let cutoff = max(egw_impostor.atlas_params.z, 0.05);
    if albedo_sample.a < cutoff {
        discard;
    }

    let normal_sample = textureSample(egw_impostor_normal, egw_impostor_sampler, atlas_uv);
    var local_n = normalize(normal_sample.xyz * 2.0 - vec3<f32>(1.0));
    var world_n = local_n;
@if(VERTEX_UVS_B) {
    let cy = in.uv_b.x;
    let sy = in.uv_b.y;
    world_n = normalize(vec3<f32>(
        local_n.x * cy + local_n.z * sy,
        local_n.y,
        -local_n.x * sy + local_n.z * cy,
    ));
}

@if(PREPASS_PIPELINE) {
@if(DEFERRED_PREPASS) {
    var pbr_input = pbr_input_from_standard_material(in, is_front);
    var tint = vec3<f32>(1.0);
@if(VERTEX_COLORS) {
    tint = in.color.rgb;
}
    pbr_input.material.base_color = vec4<f32>(albedo_sample.rgb * tint, 1.0);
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
    var tint = vec3<f32>(1.0);
@if(VERTEX_COLORS) {
    tint = in.color.rgb;
}
    pbr_input.material.base_color = vec4<f32>(albedo_sample.rgb * tint, 1.0);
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
