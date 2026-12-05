// ETGold World (`.egw`) GPU-displaced CDLOD terrain shader (Bevy 0.20 WESL extension over
// StandardMaterial, #52, #139, `render/egw_world/terrain_material.rs`).
//
// Vertex stage:
// - Displaces the shared `33 × 33` unit grid patch (`x in [0, 1]`, `z in [-1, 0]`) using the
//   tile's `Rgba32Float` height/normal/horizon map (`textureLoad` bilinear filter, exact `f32`
//   height matching `EgwCollisionWorld`).
// - Applies continuous Strugar CDLOD vertex geomorphing so odd vertices smoothly slide onto their
//   parent even vertices near patch split boundaries — zero T-junction cracks and zero LOD pop on
//   fog-free worlds like Iron Valley.
//
// Fragment stage:
// - Precomputes world-XY gradients once and gates `textureSampleGrad` on splat weight `> 0.001`
//   so inactive layers cost zero texture bandwidth.
// - Smoothly fades out the fine high-frequency layer tap beyond `detail_params.x..y` so distant
//   terrain only samples the coarse anti-tiling tap (no far shimmer, half texture bandwidth).
// - Ramps the coarse anti-tiling tap in with distance (`EGW_COARSE_RAMP_*`) so ground at eye
//   level samples only the sharp fine tap.
// - Applies precomputed sun horizon self-shadowing (`detail_params.z..w`) beyond CSM range so
//   distant ridges retain crisp relief all the way across a 49k fog-free valley.

import bevy_pbr::render::{
    mesh_functions,
    mesh_view_bindings::view,
    pbr_functions::alpha_discard,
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
    clustered_forward as clustering,
    forward_io::{Vertex, VertexOutput, FragmentOutput, decompress_vertex},
    mesh_view_bindings::clustered_lights,
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
    pbr_types::{STANDARD_MATERIAL_FLAGS_FOG_ENABLED_BIT, STANDARD_MATERIAL_FLAGS_UNLIT_BIT},
};
@if(!PREPASS_PIPELINE)
import bevy_pbr::render::mesh_view_bindings::lights;
@if(!PREPASS_PIPELINE && DISTANCE_FOG)
import bevy_pbr::render::mesh_view_bindings::fog;

struct EgwTerrainUniform {
    // World units (id Tech 3 XY) per texture repeat of layers 0..3.
    layer_scale: vec4<f32>,
    // Linear RGB multiplier per layer (1 for textured layers, a biome tint for missing ones).
    layer_tint: array<vec4<f32>, 4>,
    // x = active layer count (1..4), y = coarse anti-tiling sample mix, z = split scale,
    // w = packed per-layer PBR mask (bits 0..3 = normal maps, bits 4..7 = ORM/roughness maps).
    info: vec4<f32>,
    // x = tile origin X (ET), y = tile origin Y (ET), z = tile size (>0 enables GPU displacement),
    // w = unit patch grid quads (e.g. 32.0).
    tile_bounds: vec4<f32>,
    // x = detail fade start, y = detail fade end, z = horizon shadow start, w = horizon strength.
    detail_params: vec4<f32>,
}

// Camera distance (world units) over which the coarse anti-tiling mix (`info.y`) ramps in from 0.
// Mirrors `EGW_TERRAIN_COARSE_RAMP_START` / `_END` in `terrain_material.rs` (change both).
const EGW_COARSE_RAMP_START: f32 = 192.0;
const EGW_COARSE_RAMP_END: f32 = 2048.0;

// Bit 8 of the packed `info.w` mask: light the terrain with `egw_classic_lighting` instead of
// Bevy's full PBR lighting. Mirrors `EGW_TERRAIN_CLASSIC_LIGHTING_FLAG` in `terrain_material.rs`.
const EGW_CLASSIC_LIGHTING_BIT: u32 = 256u;
const EGW_PI: f32 = 3.14159265358979;

@group(constants::MATERIAL_BIND_GROUP) @binding(100)
var<uniform> egw_terrain: EgwTerrainUniform;
@group(constants::MATERIAL_BIND_GROUP) @binding(101)
var egw_splat_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(102)
var egw_splat_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(103)
var egw_layer0_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(104)
var egw_layer_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(105)
var egw_layer1_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(106)
var egw_layer2_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(107)
var egw_layer3_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(108)
var egw_height_data: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(109)
var egw_normal0_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(110)
var egw_normal1_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(111)
var egw_normal2_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(112)
var egw_normal3_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(113)
var egw_orm0_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(114)
var egw_orm1_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(115)
var egw_orm2_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(116)
var egw_orm3_texture: texture_2d<f32>;

// Exact bilinear `textureLoad` over the tile's `Rgba32Float` height/normal/horizon texture.
fn sample_tile_height_data(tile_uv: vec2<f32>) -> vec4<f32> {
    let dims = textureDimensions(egw_height_data, 0);
    let max_i = vec2<i32>(max(i32(dims.x) - 1, 0), max(i32(dims.y) - 1, 0));
    let uv = clamp(tile_uv, vec2<f32>(0.0), vec2<f32>(1.0));
    let f = uv * vec2<f32>(f32(max_i.x), f32(max_i.y));
    let i0 = vec2<i32>(floor(f));
    let i1 = min(i0 + vec2<i32>(1, 1), max_i);
    let t = clamp(f - vec2<f32>(i0), vec2<f32>(0.0), vec2<f32>(1.0));

    let s00 = textureLoad(egw_height_data, i0, 0);
    let s10 = textureLoad(egw_height_data, vec2<i32>(i1.x, i0.y), 0);
    let s01 = textureLoad(egw_height_data, vec2<i32>(i0.x, i1.y), 0);
    let s11 = textureLoad(egw_height_data, i1, 0);
    return mix(mix(s00, s10, t.x), mix(s01, s11, t.x), t.y);
}

@vertex
fn vertex(vertex_no_morph: Vertex) -> VertexOutput {
    var out: VertexOutput;
    let v = decompress_vertex(vertex_no_morph, vertex_no_morph.instance_index);
    let world_from_local = mesh_functions::get_world_from_local(vertex_no_morph.instance_index);

    let tile_size = egw_terrain.tile_bounds.z;
    var world_pos = mesh_functions::mesh_position_local_to_world(
        world_from_local,
        vec4<f32>(v.position, 1.0),
    ).xyz;
    var world_normal = vec3<f32>(0.0, 1.0, 0.0);
@if(!PREPASS_PIPELINE || NORMAL_PREPASS_OR_DEFERRED_PREPASS) {
@if(VERTEX_NORMALS) {
    world_normal = mesh_functions::mesh_normal_local_to_world(
        v.normal,
        vertex_no_morph.instance_index,
    );
}
}
    var out_uv = vec2<f32>(0.0, 0.0);
@if(VERTEX_UVS_A) {
    out_uv = v.uv;
}
    var horizon_factor = 1.0;
    var cam_dist = length(view.world_position - world_pos);

    if tile_size > 1.0 {
        let patch_size = max(length(world_from_local[0].xyz), 1.0);
        let grid_quads = max(egw_terrain.tile_bounds.w, 2.0);
        // Geomorph band: mirrors `terrain_quadtree::geomorph_band` (change both together).
        // `split_dist` (R) is where the CPU replaces this patch with its four children, so the
        // patch is only ever drawn between R and its parent's merge distance 2R:
        // - by `morph_end` (just inside 2R) it sits exactly on the parent's grid, so swapping it
        //   for the parent moves no vertex;
        // - up to `morph_start` (R plus the patch diagonal) it is unmorphed, which covers every
        //   edge it can share with finer patches and the moment its own children replace it.
        let split_scale = max(egw_terrain.info.z, 1.0);
        let split_dist = patch_size * 1.85 * split_scale;
        let morph_margin = min(64.0, patch_size * 0.04);
        let morph_end = 2.0 * split_dist - morph_margin;
        let morph_start = min(split_dist + patch_size * 1.4143 + morph_margin, morph_end - 1.0);

        // Continuous CDLOD vertex geomorphing in local patch UV space: odd vertices slide onto
        // their parent even vertices as the horizontal distance approaches `morph_end`. Using
        // `view.lod_view_world_position` keeps shadow cascades morphed identically to the camera.
        let rough_dist = length(view.lod_view_world_position.xz - world_pos.xz);
        var morph = clamp((rough_dist - morph_start) / max(morph_end - morph_start, 1.0), 0.0, 1.0);
        // Whole-tile root patches have no parent to merge into.
        if patch_size >= tile_size * 0.999 {
            morph = 0.0;
        }
        let grid_pos = out_uv * grid_quads;
        let frac_odd = fract(grid_pos * 0.5) * 2.0;
        let morphed_uv = clamp((grid_pos - frac_odd * morph) / grid_quads, vec2<f32>(0.0), vec2<f32>(1.0));

        let local_morphed = vec3<f32>(morphed_uv.x, 0.0, -morphed_uv.y);
        let morphed_xz = mesh_functions::mesh_position_local_to_world(
            world_from_local,
            vec4<f32>(local_morphed, 1.0),
        ).xyz;

        // Convert Bevy XZ -> id Tech 3 XY (`(x, -z)`) and map to tile UV `[0, 1]^2`.
        let et_xy = vec2<f32>(morphed_xz.x, -morphed_xz.z);
        let tile_uv = clamp(
            (et_xy - egw_terrain.tile_bounds.xy) / tile_size,
            vec2<f32>(0.0),
            vec2<f32>(1.0),
        );
        let hd = sample_tile_height_data(tile_uv);
        world_pos = vec3<f32>(morphed_xz.x, hd.x, morphed_xz.z);

        let nz_et = sqrt(max(1.0 - hd.y * hd.y - hd.z * hd.z, 0.0001));
        // Z-up `(nx, ny, nz)` -> Bevy Y-up `(nx, nz, -ny)`.
        world_normal = normalize(vec3<f32>(hd.y, nz_et, -hd.z));
        out_uv = tile_uv;
        horizon_factor = clamp(hd.w, 0.25, 1.0);
        cam_dist = length(view.world_position - world_pos);
    }

    out.world_position = vec4<f32>(world_pos, 1.0);
    out.position = position_world_to_clip(world_pos);
@if(PREPASS_PIPELINE && UNCLIPPED_DEPTH_ORTHO_EMULATION) {
    out.unclipped_depth = out.position.z;
    out.position.z = min(out.position.z, 1.0);
}
@if(!PREPASS_PIPELINE || NORMAL_PREPASS_OR_DEFERRED_PREPASS) {
    out.world_normal = world_normal;
@if(VERTEX_TANGENTS) {
    let t = normalize(cross(vec3<f32>(0.0, 0.0, -1.0), world_normal));
    out.world_tangent = vec4<f32>(t, 1.0);
}
}
@if(VERTEX_UVS_A) {
    out.uv = out_uv;
}
@if(VERTEX_UVS_B) {
    out.uv_b = vec2<f32>(horizon_factor, cam_dist);
}
@if(VERTEX_OUTPUT_INSTANCE_INDEX) {
    out.instance_index = vertex_no_morph.instance_index;
}
    return out;
}

// Layer colour at world position `et_xy` using precomputed screen-space derivatives so gated
// calls stay derivative-exact, and smoothly dropping the fine tap at long distance (#139).
fn egw_layer_color_grad(
    tex: texture_2d<f32>,
    et_xy: vec2<f32>,
    dx_xy: vec2<f32>,
    dy_xy: vec2<f32>,
    scale: f32,
    coarse_mix: f32,
    detail_fade: f32,
) -> vec3<f32> {
    let inv_s = 1.0 / max(scale, 1.0);
    let uv = et_xy * inv_s;
    let duv_dx = dx_xy * inv_s;
    let duv_dy = dy_xy * inv_s;

    let r_uv = vec2<f32>(uv.x * 0.8 - uv.y * 0.6, uv.x * 0.6 + uv.y * 0.8) * 0.21
        + vec2<f32>(0.37, 0.11);
    let r_dx = vec2<f32>(duv_dx.x * 0.8 - duv_dx.y * 0.6, duv_dx.x * 0.6 + duv_dx.y * 0.8) * 0.21;
    let r_dy = vec2<f32>(duv_dy.x * 0.8 - duv_dy.y * 0.6, duv_dy.x * 0.6 + duv_dy.y * 0.8) * 0.21;

    if detail_fade <= 0.02 {
        return textureSampleGrad(tex, egw_layer_sampler, r_uv, r_dx, r_dy).rgb;
    }
    let near = textureSampleGrad(tex, egw_layer_sampler, uv, duv_dx, duv_dy).rgb;
    let eff_coarse = mix(1.0, coarse_mix, detail_fade);
    if eff_coarse <= 0.001 {
        return near;
    }
    let coarse = textureSampleGrad(tex, egw_layer_sampler, r_uv, r_dx, r_dy).rgb;
    return mix(near, coarse, eff_coarse);
}

// Reconstruct a unit tangent-space normal from linear RG channels (supports both RGB8 and BC5).
fn unpack_tangent_normal(sample_rg: vec2<f32>) -> vec3<f32> {
    let xy = sample_rg * 2.0 - vec2<f32>(1.0);
    let z = sqrt(max(1.0 - dot(xy, xy), 0.001));
    return vec3<f32>(xy, z);
}

// Per-layer tangent-space normal with matching anti-tiling rotation (`R^T` aligns the rotated
// coarse tap back into unrotated world-XY tangent space, #153).
fn egw_layer_normal_grad(
    tex: texture_2d<f32>,
    et_xy: vec2<f32>,
    dx_xy: vec2<f32>,
    dy_xy: vec2<f32>,
    scale: f32,
    coarse_mix: f32,
    detail_fade: f32,
) -> vec3<f32> {
    let inv_s = 1.0 / max(scale, 1.0);
    let uv = et_xy * inv_s;
    let duv_dx = dx_xy * inv_s;
    let duv_dy = dy_xy * inv_s;

    let r_uv = vec2<f32>(uv.x * 0.8 - uv.y * 0.6, uv.x * 0.6 + uv.y * 0.8) * 0.21
        + vec2<f32>(0.37, 0.11);
    let r_dx = vec2<f32>(duv_dx.x * 0.8 - duv_dx.y * 0.6, duv_dx.x * 0.6 + duv_dx.y * 0.8) * 0.21;
    let r_dy = vec2<f32>(duv_dy.x * 0.8 - duv_dy.y * 0.6, duv_dy.x * 0.6 + duv_dy.y * 0.8) * 0.21;

    if detail_fade <= 0.02 {
        let cn = unpack_tangent_normal(
            textureSampleGrad(tex, egw_layer_sampler, r_uv, r_dx, r_dy).rg,
        );
        return normalize(vec3<f32>(cn.x * 0.8 + cn.y * 0.6, -cn.x * 0.6 + cn.y * 0.8, cn.z));
    }
    let near_n = unpack_tangent_normal(
        textureSampleGrad(tex, egw_layer_sampler, uv, duv_dx, duv_dy).rg,
    );
    let eff_coarse = mix(1.0, coarse_mix, detail_fade);
    if eff_coarse <= 0.001 {
        return near_n;
    }
    let cn = unpack_tangent_normal(
        textureSampleGrad(tex, egw_layer_sampler, r_uv, r_dx, r_dy).rg,
    );
    let coarse_n = vec3<f32>(cn.x * 0.8 + cn.y * 0.6, -cn.x * 0.6 + cn.y * 0.8, cn.z);
    return normalize(mix(near_n, coarse_n, eff_coarse));
}

// Per-layer packed ORM (`R = AO`, `G = perceptual roughness`) with matching anti-tiling (#153).
fn egw_layer_orm_grad(
    tex: texture_2d<f32>,
    et_xy: vec2<f32>,
    dx_xy: vec2<f32>,
    dy_xy: vec2<f32>,
    scale: f32,
    coarse_mix: f32,
    detail_fade: f32,
) -> vec2<f32> {
    let inv_s = 1.0 / max(scale, 1.0);
    let uv = et_xy * inv_s;
    let duv_dx = dx_xy * inv_s;
    let duv_dy = dy_xy * inv_s;

    let r_uv = vec2<f32>(uv.x * 0.8 - uv.y * 0.6, uv.x * 0.6 + uv.y * 0.8) * 0.21
        + vec2<f32>(0.37, 0.11);
    let r_dx = vec2<f32>(duv_dx.x * 0.8 - duv_dx.y * 0.6, duv_dx.x * 0.6 + duv_dx.y * 0.8) * 0.21;
    let r_dy = vec2<f32>(duv_dy.x * 0.8 - duv_dy.y * 0.6, duv_dy.x * 0.6 + duv_dy.y * 0.8) * 0.21;

    if detail_fade <= 0.02 {
        return textureSampleGrad(tex, egw_layer_sampler, r_uv, r_dx, r_dy).rg;
    }
    let near = textureSampleGrad(tex, egw_layer_sampler, uv, duv_dx, duv_dy).rg;
    let eff_coarse = mix(1.0, coarse_mix, detail_fade);
    if eff_coarse <= 0.001 {
        return near;
    }
    let coarse = textureSampleGrad(tex, egw_layer_sampler, r_uv, r_dx, r_dy).rg;
    return mix(near, coarse, eff_coarse);
}

@if(!PREPASS_PIPELINE || PREPASS_FRAGMENT)
@fragment
fn fragment(
    in: VertexOutput,
    @builtin(front_facing) is_front: bool,
) -> FragmentOutput {
@if(PREPASS_PIPELINE && !DEFERRED_PREPASS) {
    var out: FragmentOutput;
@if(UNCLIPPED_DEPTH_ORTHO_EMULATION) {
    out.frag_depth = in.unclipped_depth;
}
@if(NORMAL_PREPASS) {
    out.normal = vec4<f32>(normalize(in.world_normal) * 0.5 + vec3<f32>(0.5), 1.0);
}
    return out;
} @else {
    var pbr_input = pbr_input_from_standard_material(in, is_front);

    let splat = textureSample(egw_splat_texture, egw_splat_sampler, in.uv);
    // Bevy Y-up world -> id Tech 3 XY (`(x, y, z) -> (x, -z)` on the ground plane).
    let et_xy = vec2<f32>(in.world_position.x, -in.world_position.z);
    let dx_xy = dpdx(et_xy);
    let dy_xy = dpdy(et_xy);

    // The rotated coarse anti-tiling tap is ~5x larger than the fine one, so mixing it in right at
    // the camera only smears the ground at eye level. Ramp it in from 0 near the camera to the full
    // `info.y` by `EGW_COARSE_RAMP_END`, where repeats start to be visible as a pattern.
    let frag_dist = length(view.world_position - in.world_position.xyz);
    let coarse_mix = clamp(egw_terrain.info.y, 0.0, 1.0)
        * smoothstep(EGW_COARSE_RAMP_START, EGW_COARSE_RAMP_END, frag_dist);
    var horizon_factor = 1.0;
    var cam_dist = frag_dist;
@if(VERTEX_UVS_B) {
    horizon_factor = clamp(in.uv_b.x, 0.25, 1.0);
    cam_dist = max(in.uv_b.y, 0.0);
}
    let dp = egw_terrain.detail_params;
    var detail_fade = 1.0;
    if dp.y > dp.x {
        detail_fade = 1.0 - clamp((cam_dist - dp.x) / max(dp.y - dp.x, 1.0), 0.0, 1.0);
    }

    // Channels beyond the tile's declared layers carry no weight.
    let count = egw_terrain.info.x;
    let mask = vec4<f32>(
        1.0,
        select(0.0, 1.0, count > 1.5),
        select(0.0, 1.0, count > 2.5),
        select(0.0, 1.0, count > 3.5),
    );
    let w = max(splat, vec4<f32>(0.0)) * mask;
    let sum = w.x + w.y + w.z + w.w;
    let nw = select(vec4<f32>(1.0, 0.0, 0.0, 0.0), w / max(sum, 1e-4), sum > 1e-4);

    // Splat-gated layer sampling: skip inactive layers (`nw <= 0.001`) to cut texture bandwidth.
    // On Low tier or albedo-only tiles `pbr_bits == 0u`, skipping all normal/ORM texture fetches.
    let pbr_bits = u32(max(egw_terrain.info.w, 0.0) + 0.5);
    let base_roughness = pbr_input.material.perceptual_roughness;
    var albedo = vec3<f32>(0.0);
    var blended_ts_n = vec3<f32>(0.0);
    var blended_ao = 0.0;
    var blended_roughness = 0.0;

    if nw.x > 0.001 {
        let c0 = egw_layer_color_grad(
            egw_layer0_texture, et_xy, dx_xy, dy_xy, egw_terrain.layer_scale.x, coarse_mix, detail_fade,
        ) * egw_terrain.layer_tint[0].rgb;
        albedo += c0 * nw.x;
        if (pbr_bits & 1u) != 0u {
            blended_ts_n += egw_layer_normal_grad(
                egw_normal0_texture, et_xy, dx_xy, dy_xy, egw_terrain.layer_scale.x, coarse_mix, detail_fade,
            ) * nw.x;
        } else {
            blended_ts_n.z += nw.x;
        }
        if (pbr_bits & 16u) != 0u {
            let orm0 = egw_layer_orm_grad(
                egw_orm0_texture, et_xy, dx_xy, dy_xy, egw_terrain.layer_scale.x, coarse_mix, detail_fade,
            );
            blended_ao += orm0.x * nw.x;
            blended_roughness += orm0.y * nw.x;
        } else {
            blended_ao += nw.x;
            blended_roughness += base_roughness * nw.x;
        }
    }
    if nw.y > 0.001 {
        let c1 = egw_layer_color_grad(
            egw_layer1_texture, et_xy, dx_xy, dy_xy, egw_terrain.layer_scale.y, coarse_mix, detail_fade,
        ) * egw_terrain.layer_tint[1].rgb;
        albedo += c1 * nw.y;
        if (pbr_bits & 2u) != 0u {
            blended_ts_n += egw_layer_normal_grad(
                egw_normal1_texture, et_xy, dx_xy, dy_xy, egw_terrain.layer_scale.y, coarse_mix, detail_fade,
            ) * nw.y;
        } else {
            blended_ts_n.z += nw.y;
        }
        if (pbr_bits & 32u) != 0u {
            let orm1 = egw_layer_orm_grad(
                egw_orm1_texture, et_xy, dx_xy, dy_xy, egw_terrain.layer_scale.y, coarse_mix, detail_fade,
            );
            blended_ao += orm1.x * nw.y;
            blended_roughness += orm1.y * nw.y;
        } else {
            blended_ao += nw.y;
            blended_roughness += base_roughness * nw.y;
        }
    }
    if nw.z > 0.001 {
        let c2 = egw_layer_color_grad(
            egw_layer2_texture, et_xy, dx_xy, dy_xy, egw_terrain.layer_scale.z, coarse_mix, detail_fade,
        ) * egw_terrain.layer_tint[2].rgb;
        albedo += c2 * nw.z;
        if (pbr_bits & 4u) != 0u {
            blended_ts_n += egw_layer_normal_grad(
                egw_normal2_texture, et_xy, dx_xy, dy_xy, egw_terrain.layer_scale.z, coarse_mix, detail_fade,
            ) * nw.z;
        } else {
            blended_ts_n.z += nw.z;
        }
        if (pbr_bits & 64u) != 0u {
            let orm2 = egw_layer_orm_grad(
                egw_orm2_texture, et_xy, dx_xy, dy_xy, egw_terrain.layer_scale.z, coarse_mix, detail_fade,
            );
            blended_ao += orm2.x * nw.z;
            blended_roughness += orm2.y * nw.z;
        } else {
            blended_ao += nw.z;
            blended_roughness += base_roughness * nw.z;
        }
    }
    if nw.w > 0.001 {
        let c3 = egw_layer_color_grad(
            egw_layer3_texture, et_xy, dx_xy, dy_xy, egw_terrain.layer_scale.w, coarse_mix, detail_fade,
        ) * egw_terrain.layer_tint[3].rgb;
        albedo += c3 * nw.w;
        if (pbr_bits & 8u) != 0u {
            blended_ts_n += egw_layer_normal_grad(
                egw_normal3_texture, et_xy, dx_xy, dy_xy, egw_terrain.layer_scale.w, coarse_mix, detail_fade,
            ) * nw.w;
        } else {
            blended_ts_n.z += nw.w;
        }
        if (pbr_bits & 128u) != 0u {
            let orm3 = egw_layer_orm_grad(
                egw_orm3_texture, et_xy, dx_xy, dy_xy, egw_terrain.layer_scale.w, coarse_mix, detail_fade,
            );
            blended_ao += orm3.x * nw.w;
            blended_roughness += orm3.y * nw.w;
        } else {
            blended_ao += nw.w;
            blended_roughness += base_roughness * nw.w;
        }
    }

    // Apply blended per-layer tangent-space normal via analytical world-XY terrain TBN (#153).
    if (pbr_bits & 0x0Fu) != 0u {
        let n_len_sq = dot(blended_ts_n, blended_ts_n);
        let ts_n = select(
            vec3<f32>(0.0, 0.0, 1.0),
            blended_ts_n * inverseSqrt(max(n_len_sq, 1e-6)),
            n_len_sq > 1e-6,
        );
        let n_strength = mix(0.35, 1.0, detail_fade);
        let final_ts = normalize(mix(vec3<f32>(0.0, 0.0, 1.0), ts_n, n_strength));
        let ng_len_sq = dot(pbr_input.world_normal, pbr_input.world_normal);
        let n_geom = select(
            vec3<f32>(0.0, 1.0, 0.0),
            pbr_input.world_normal * inverseSqrt(max(ng_len_sq, 1e-6)),
            ng_len_sq > 1e-6,
        );
        let t_raw = vec3<f32>(1.0, 0.0, 0.0) - n_geom * n_geom.x;
        let t_len_sq = dot(t_raw, t_raw);
        let t_vec = select(
            vec3<f32>(0.0, 0.0, -1.0),
            t_raw * inverseSqrt(max(t_len_sq, 1e-6)),
            t_len_sq > 1e-6,
        );
        let b_vec = normalize(cross(n_geom, t_vec));
        pbr_input.N = normalize(
            t_vec * final_ts.x + b_vec * final_ts.y + n_geom * final_ts.z,
        );
    }

    // Apply blended per-layer roughness, roughness-calibrated reflectance, and indirect AO (#153).
    if (pbr_bits & 0xF0u) != 0u {
        let rough = clamp(blended_roughness, 0.089, 1.0);
        pbr_input.material.perceptual_roughness = rough;
        let refl = mix(0.38, 0.06, smoothstep(0.35, 0.85, rough));
        pbr_input.material.reflectance = vec3<f32>(refl);
        pbr_input.diffuse_occlusion *= vec3<f32>(clamp(blended_ao, 0.0, 1.0));
    }

    // Far topographic horizon self-shadowing past directional CSM range (#139).
    if dp.w > 0.001 {
        let h_blend = clamp((cam_dist - dp.z) / max(dp.z * 0.6, 512.0), 0.0, 1.0);
        let relief = mix(1.0, horizon_factor, h_blend * clamp(dp.w, 0.0, 1.0));
        albedo *= relief;
    }

    pbr_input.material.base_color = vec4<f32>(albedo, 1.0) * pbr_input.material.base_color;

    pbr_input.material.base_color = alpha_discard(
        pbr_input.material.flags,
        pbr_input.material.alpha_cutoff,
        pbr_input.material.base_color
    );

@if(PREPASS_PIPELINE) {
    return deferred_output(in, pbr_input);
} @else {
    var out: FragmentOutput;
    if (pbr_input.material.flags & STANDARD_MATERIAL_FLAGS_UNLIT_BIT) == 0u {
        if (pbr_bits & EGW_CLASSIC_LIGHTING_BIT) != 0u {
            out.color = egw_classic_lighting(
                pbr_input.material.base_color,
                pbr_input.material.metallic,
                pbr_input.material.perceptual_roughness,
                pbr_input.material.reflectance,
                pbr_input.diffuse_occlusion,
                pbr_input.N,
                pbr_input.V,
                pbr_input.world_position,
                pbr_input.frag_coord.xy,
                pbr_input.is_orthographic,
            );
        } else {
            out.color = apply_pbr_lighting(pbr_input);
        }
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
}

// Classic preset lighting (`EGW_CLASSIC_LIGHTING_BIT`): the diffuse and ambient terms of Bevy's
// `apply_pbr_lighting` for an unshadowed scene, without its specular lobes, shadow sampling and
// light-probe paths. Classic never has sun shadows, environment maps or SSAO when this bit is set
// (`sync_egw_terrain_preset_system`), so what is dropped is the sun / dynamic-light specular only.
//
// - Sun: Burley diffuse exactly as `pbr_lighting::directional_light` evaluates it.
// - Ambient: `pbr_ambient::ambient_light` (diffuse + rough specular `EnvBRDFApprox`).
// - Dynamic lights (muzzle flashes, explosions, wreck fires): clustered point lights with
//   Lambert diffuse and Bevy's range falloff, like `q3_enhanced.wgsl::q3_classic_point_lights`.
@if(!PREPASS_PIPELINE)
fn egw_classic_lighting(
    base_color: vec4<f32>,
    metallic: f32,
    perceptual_roughness: f32,
    reflectance: vec3<f32>,
    occlusion: vec3<f32>,
    n: vec3<f32>,
    v: vec3<f32>,
    world_pos: vec4<f32>,
    frag_xy: vec2<f32>,
    is_orthographic: bool,
) -> vec4<f32> {
    let diffuse_color = base_color.rgb * (1.0 - metallic);
    let f0 = mix(0.16 * reflectance * reflectance, base_color.rgb, metallic);
    let n_dot_v = max(dot(n, v), 0.0001);
    let rough_p = clamp(perceptual_roughness, 0.089, 1.0);
    let roughness = rough_p * rough_p;

    // Directional lights: Burley diffuse (`Fd_Burley`), no shadow term.
    var direct = vec3<f32>(0.0);
    let v_fall = 1.0 - n_dot_v;
    let v_fall2 = v_fall * v_fall;
    let v_fall5 = v_fall2 * v_fall2 * v_fall;
    let n_directional = lights.n_directional_lights;
    for (var i: u32 = 0u; i < n_directional; i = i + 1u) {
        let l = lights.directional_lights[i].direction_to_light;
        let n_dot_l = saturate(dot(n, l));
        if n_dot_l <= 0.0 {
            continue;
        }
        let h_raw = l + v;
        let h = h_raw * inverseSqrt(max(dot(h_raw, h_raw), 1e-8));
        let l_dot_h = saturate(dot(l, h));
        let f90 = 0.5 + 2.0 * roughness * l_dot_h * l_dot_h;
        let l_fall = 1.0 - n_dot_l;
        let l_fall2 = l_fall * l_fall;
        let l_fall5 = l_fall2 * l_fall2 * l_fall;
        let light_scatter = 1.0 + (f90 - 1.0) * l_fall5;
        let view_scatter = 1.0 + (f90 - 1.0) * v_fall5;
        let fd = light_scatter * view_scatter / EGW_PI;
        direct += diffuse_color * fd * lights.directional_lights[i].color.rgb * n_dot_l;
    }

    // Clustered dynamic point lights: Lambert diffuse with Bevy's smooth range falloff.
    let view_z = dot(vec4<f32>(
        view.view_from_world[0].z,
        view.view_from_world[1].z,
        view.view_from_world[2].z,
        view.view_from_world[3].z,
    ), world_pos);
    let cluster_index = clustering::view_fragment_cluster_index(frag_xy, view_z, is_orthographic);
    let ranges = clustering::unpack_clusterable_object_index_ranges(cluster_index);
    for (
        var j: u32 = ranges.first_point_light_index_offset;
        j < ranges.first_spot_light_index_offset;
        j = j + 1u
    ) {
        let light_id = clustering::get_clusterable_object_id(j);
        let light = clustered_lights.data[light_id];
        let to_light = light.position_radius.xyz - world_pos.xyz;
        let dist_sq = dot(to_light, to_light);
        let range_factor = dist_sq * light.color_inverse_square_range.w;
        if range_factor >= 1.0 {
            continue;
        }
        let smooth_falloff = saturate(1.0 - range_factor * range_factor);
        let atten = (smooth_falloff * smooth_falloff) / max(dist_sq, 0.0001);
        let l_dir = to_light * inverseSqrt(max(dist_sq, 1e-6));
        let point_n_dot_l = max(dot(n, l_dir), 0.0);
        direct += diffuse_color
            * light.color_inverse_square_range.rgb
            * (atten * point_n_dot_l / EGW_PI);
    }

    // Ambient: `EnvBRDFApprox(diffuse, F_AB(1.0, NdotV))` is the constant scale / bias below;
    // the specular term uses the same polynomial `F_AB` at the surface roughness.
    let diffuse_ambient = diffuse_color * 0.4524 + vec3<f32>(0.00005);
    let c0 = vec4<f32>(-1.0, -0.0275, -0.572, 0.022);
    let c1 = vec4<f32>(1.0, 0.0425, 1.04, -0.04);
    let r = perceptual_roughness * c0 + c1;
    let a004 = min(r.x * r.x, exp2(-9.28 * n_dot_v)) * r.x + r.y;
    let f_ab = max(vec2<f32>(-1.04, 1.04) * a004 + r.zw, vec2<f32>(0.00005));
    let specular_ambient = f0 * f_ab.x + vec3<f32>(f_ab.y);
    let specular_occlusion = saturate(dot(f0, vec3<f32>(50.0 * 0.33)));
    let ambient = (diffuse_ambient + specular_ambient * specular_occlusion)
        * lights.ambient_color.rgb
        * occlusion;

    return vec4<f32>(view.exposure * (direct + ambient), base_color.a);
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
// Blending fog in sRGB display space avoids washing out dark stock W:ET terrain albedos
// (`~0.01..0.02` linear) at close range and keeps terrain seamless with `Q3EnhancedMaterial` props.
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
