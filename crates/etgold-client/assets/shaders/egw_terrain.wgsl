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
// - Precomputes world-space gradients once and gates `textureSampleGrad` on splat weight `> 0.001`
//   so inactive layers cost zero texture bandwidth.
// - Applies derivative-exact 3-vertex stochastic Hex-Tiling (per-cell random UV offset + rotation
//   with sharpened barycentric weights) whenever anti-tiling is enabled (`info.y > 0`), removing
//   grid repetition at all distances without blurring eye-level detail.
// - Ramps subtle multi-octave world-space macro tonal variation in over `EGW_COARSE_RAMP_*` so
//   wide open yards and meadows read organically from elevated viewpoints.
// - Applies precomputed sun horizon self-shadowing (`detail_params.z..w`) beyond CSM range so
//   distant ridges retain crisp relief all the way across a 49k fog-free valley.

import bevy_pbr::render::{
    mesh_functions,
    mesh_view_bindings::view,
    view_transformations::position_world_to_clip,
};
@if(MAY_DISCARD)
import bevy_pbr::render::pbr_functions::alpha_discard;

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

// Camera distance (world units) over which per-layer PBR normal/ORM micro-detail fades out so
// distant hills skip normal and ORM texture fetches with zero pop.
// Mirrors `EGW_TERRAIN_PBR_FADE_START` / `_END` in `terrain_material.rs` (change both).
const EGW_PBR_FADE_START: f32 = 1400.0;
const EGW_PBR_FADE_END: f32 = 3600.0;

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
@if(!PREPASS_PIPELINE || NORMAL_PREPASS_OR_DEFERRED_PREPASS)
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
@if(VERTEX_UVS_B)
    var horizon_factor = 1.0;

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

@if(!PREPASS_PIPELINE || NORMAL_PREPASS_OR_DEFERRED_PREPASS) {
        let nz_et = sqrt(max(1.0 - hd.y * hd.y - hd.z * hd.z, 0.0001));
        // Z-up `(nx, ny, nz)` -> Bevy Y-up `(nx, nz, -ny)`.
        world_normal = normalize(vec3<f32>(hd.y, nz_et, -hd.z));
}
        out_uv = tile_uv;
@if(VERTEX_UVS_B) {
        horizon_factor = clamp(hd.w, 0.25, 1.0);
}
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
    let cam_dist = length(view.world_position - world_pos);
    out.uv_b = vec2<f32>(horizon_factor, cam_dist);
}
@if(VERTEX_OUTPUT_INSTANCE_INDEX) {
    out.instance_index = vertex_no_morph.instance_index;
}
    return out;
}

// Stochastic Hex-Tiling lattice scale in layer-UV space (> 1.0 so each hex cell spans less than
// one full texture repeat, preventing large blotches or streaks from repeating inside a cell).
const EGW_HEX_GRID_SCALE: f32 = 1.65;

struct EgwHexLattice {
    v1: vec2<f32>,
    v2: vec2<f32>,
    v3: vec2<f32>,
    w: vec3<f32>,
}

// Deterministic 2D integer hash -> 3 independent uniform values in `[0, 1)`.
fn egw_hex_hash(cell: vec2<f32>) -> vec3<f32> {
    let p = vec2<u32>(bitcast<u32>(i32(cell.x)), bitcast<u32>(i32(cell.y)));
    var h = p.x * 374761393u + p.y * 668265263u + 1442695041u;
    h = (h ^ (h >> 13u)) * 1274126177u;
    let h1 = h ^ (h >> 16u);
    let h2 = (h1 * 2246822519u) ^ (h1 >> 15u);
    let h3 = (h2 * 3266489917u) ^ (h2 >> 13u);
    let inv = 1.0 / 16777216.0;
    return vec3<f32>(
        f32(h1 & 0xFFFFFFu) * inv,
        f32(h2 & 0xFFFFFFu) * inv,
        f32(h3 & 0xFFFFFFu) * inv,
    );
}

// Compute the 3 enclosing equilateral-triangle lattice vertices and sharpened C0-continuous
// barycentric weights for layer UV `uv`.
fn egw_hex_lattice(uv: vec2<f32>) -> EgwHexLattice {
    let p = uv * EGW_HEX_GRID_SCALE;
    let s = vec2<f32>(p.x - 0.57735027 * p.y, 1.15470054 * p.y);
    let base = floor(s);
    let f = fract(s);

    var out: EgwHexLattice;
    if f.x > f.y {
        out.v1 = base;
        out.v2 = base + vec2<f32>(1.0, 0.0);
        out.v3 = base + vec2<f32>(1.0, 1.0);
        out.w = vec3<f32>(1.0 - f.x, f.x - f.y, f.y);
    } else {
        out.v1 = base;
        out.v2 = base + vec2<f32>(0.0, 1.0);
        out.v3 = base + vec2<f32>(1.0, 1.0);
        out.w = vec3<f32>(1.0 - f.y, f.y - f.x, f.x);
    }
    // Sharpen weights so hex interiors stay razor-sharp (zero ghosting / contrast washout) while
    // cell borders cross-fade smoothly.
    let w = max(out.w, vec3<f32>(1e-4));
    let w2 = w * w;
    let wp = w2 * w2 * w2;
    out.w = wp / max(wp.x + wp.y + wp.z, 1e-5);
    return out;
}

// Rotate layer UV around lattice vertex `v` by its hashed angle and add its hashed UV offset.
fn egw_hex_vertex_uv(uv: vec2<f32>, v: vec2<f32>, h: vec3<f32>, cs: vec2<f32>) -> vec2<f32> {
    let center = vec2<f32>(v.x + 0.5 * v.y, 0.86602540 * v.y) / EGW_HEX_GRID_SCALE;
    let rel = uv - center;
    return vec2<f32>(rel.x * cs.x - rel.y * cs.y, rel.x * cs.y + rel.y * cs.x) + h.xy;
}

fn egw_rot_grad(g: vec2<f32>, cs: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(g.x * cs.x - g.y * cs.y, g.x * cs.y + g.y * cs.x);
}

fn egw_value_noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = egw_hex_hash(i).x;
    let b = egw_hex_hash(i + vec2<f32>(1.0, 0.0)).x;
    let c = egw_hex_hash(i + vec2<f32>(0.0, 1.0)).x;
    let d = egw_hex_hash(i + vec2<f32>(1.0, 1.0)).x;
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

// Subtle zero-mean multi-octave macro ground variation (~780u + ~2650u) so large open fields and
// dirt yards retain organic soil/moisture variation from elevated viewpoints.
fn egw_macro_variation(et_xy: vec2<f32>) -> vec3<f32> {
    let n1 = egw_value_noise(et_xy * (1.0 / 780.0));
    let n2 = egw_value_noise(et_xy * (1.0 / 2650.0) + vec2<f32>(17.3, 41.9));
    let combined = (n1 * 0.62 + n2 * 0.38) * 2.0 - 1.0;
    let luma = 1.0 + combined * 0.11;
    let tint = vec3<f32>(1.0 + combined * 0.02, 1.0, 1.0 - combined * 0.025);
    return luma * tint;
}

// Reconstruct a unit tangent-space normal from linear RG channels (supports both RGB8 and BC5).
fn unpack_tangent_normal(sample_rg: vec2<f32>) -> vec3<f32> {
    let xy = sample_rg * 2.0 - vec2<f32>(1.0);
    let z = sqrt(max(1.0 - dot(xy, xy), 0.001));
    return vec3<f32>(xy, z);
}

struct EgwLayerSample {
    albedo: vec3<f32>,
    normal: vec3<f32>,
    orm: vec2<f32>,
}

struct EgwHexTap {
    uv: vec2<f32>,
    gdx: vec2<f32>,
    gdy: vec2<f32>,
    cs: vec2<f32>,
    w: f32,
}

// Cached stochastic Hex-Tiling evaluation for the primary projection axis so active splat layers
// sharing the same `layer_scale` reuse the hex lattice, cell hashes, trig rotations, and rotated
// gradients without recomputing them per layer.
struct EgwHexCache {
    scale: f32,
    full: bool,
    dom_idx: u32,
    inv_w_sum: f32,
    t0: EgwHexTap,
    t1: EgwHexTap,
    t2: EgwHexTap,
}

fn egw_build_hex_tap(
    uv: vec2<f32>,
    duv_dx: vec2<f32>,
    duv_dy: vec2<f32>,
    v: vec2<f32>,
    w: f32,
) -> EgwHexTap {
    let h = egw_hex_hash(v);
    let ang = h.z * 6.2831853;
    let cs = vec2<f32>(cos(ang), sin(ang));
    return EgwHexTap(
        egw_hex_vertex_uv(uv, v, h, cs),
        egw_rot_grad(duv_dx, cs),
        egw_rot_grad(duv_dy, cs),
        cs,
        w,
    );
}

fn egw_eval_hex_cache(
    uv: vec2<f32>,
    duv_dx: vec2<f32>,
    duv_dy: vec2<f32>,
    scale: f32,
    single_tap_hex: bool,
    hex_min_w: f32,
) -> EgwHexCache {
    let hex = egw_hex_lattice(uv);
    var dom_idx = 0u;
    if hex.w.y >= hex.w.x && hex.w.y >= hex.w.z {
        dom_idx = 1u;
    } else if hex.w.z >= hex.w.x && hex.w.z >= hex.w.y {
        dom_idx = 2u;
    }

    var out: EgwHexCache;
    out.scale = scale;
    out.full = !single_tap_hex;
    out.dom_idx = dom_idx;

    if single_tap_hex {
        if dom_idx == 0u {
            out.t0 = egw_build_hex_tap(uv, duv_dx, duv_dy, hex.v1, 1.0);
        } else if dom_idx == 1u {
            out.t1 = egw_build_hex_tap(uv, duv_dx, duv_dy, hex.v2, 1.0);
        } else {
            out.t2 = egw_build_hex_tap(uv, duv_dx, duv_dy, hex.v3, 1.0);
        }
        out.inv_w_sum = 1.0;
        return out;
    }

    var w_sum = 0.0;
    if hex.w.x > hex_min_w {
        out.t0 = egw_build_hex_tap(uv, duv_dx, duv_dy, hex.v1, hex.w.x);
        w_sum += hex.w.x;
    }
    if hex.w.y > hex_min_w {
        out.t1 = egw_build_hex_tap(uv, duv_dx, duv_dy, hex.v2, hex.w.y);
        w_sum += hex.w.y;
    }
    if hex.w.z > hex_min_w {
        out.t2 = egw_build_hex_tap(uv, duv_dx, duv_dy, hex.v3, hex.w.z);
        w_sum += hex.w.z;
    }
    out.inv_w_sum = 1.0 / max(w_sum, 1e-5);
    return out;
}

fn egw_sample_hex_cached(
    albedo_tex: texture_2d<f32>,
    normal_tex: texture_2d<f32>,
    orm_tex: texture_2d<f32>,
    ev: EgwHexCache,
    single_tap_hex: bool,
    sample_normal: bool,
    sample_orm: bool,
    base_roughness: f32,
) -> EgwLayerSample {
    var out: EgwLayerSample;
    if single_tap_hex {
        var tap = ev.t0;
        if ev.dom_idx == 1u {
            tap = ev.t1;
        } else if ev.dom_idx == 2u {
            tap = ev.t2;
        }
        out.albedo = textureSampleGrad(albedo_tex, egw_layer_sampler, tap.uv, tap.gdx, tap.gdy).rgb;
        if sample_normal {
            let tn = unpack_tangent_normal(
                textureSampleGrad(normal_tex, egw_layer_sampler, tap.uv, tap.gdx, tap.gdy).rg,
            );
            out.normal = vec3<f32>(
                tn.x * tap.cs.x + tn.y * tap.cs.y,
                -tn.x * tap.cs.y + tn.y * tap.cs.x,
                tn.z,
            );
        } else {
            out.normal = vec3<f32>(0.0, 0.0, 1.0);
        }
        if sample_orm {
            out.orm = textureSampleGrad(orm_tex, egw_layer_sampler, tap.uv, tap.gdx, tap.gdy).rg;
        } else {
            out.orm = vec2<f32>(1.0, base_roughness);
        }
        return out;
    }

    var acc_col = vec3<f32>(0.0);
    var acc_n = vec3<f32>(0.0);
    var acc_orm = vec2<f32>(0.0);

    if ev.t0.w > 0.0 {
        acc_col += textureSampleGrad(albedo_tex, egw_layer_sampler, ev.t0.uv, ev.t0.gdx, ev.t0.gdy).rgb
            * ev.t0.w;
        if sample_normal {
            let tn = unpack_tangent_normal(
                textureSampleGrad(normal_tex, egw_layer_sampler, ev.t0.uv, ev.t0.gdx, ev.t0.gdy).rg,
            );
            acc_n += vec3<f32>(
                tn.x * ev.t0.cs.x + tn.y * ev.t0.cs.y,
                -tn.x * ev.t0.cs.y + tn.y * ev.t0.cs.x,
                tn.z,
            ) * ev.t0.w;
        }
        if sample_orm {
            acc_orm += textureSampleGrad(orm_tex, egw_layer_sampler, ev.t0.uv, ev.t0.gdx, ev.t0.gdy).rg
                * ev.t0.w;
        }
    }
    if ev.t1.w > 0.0 {
        acc_col += textureSampleGrad(albedo_tex, egw_layer_sampler, ev.t1.uv, ev.t1.gdx, ev.t1.gdy).rgb
            * ev.t1.w;
        if sample_normal {
            let tn = unpack_tangent_normal(
                textureSampleGrad(normal_tex, egw_layer_sampler, ev.t1.uv, ev.t1.gdx, ev.t1.gdy).rg,
            );
            acc_n += vec3<f32>(
                tn.x * ev.t1.cs.x + tn.y * ev.t1.cs.y,
                -tn.x * ev.t1.cs.y + tn.y * ev.t1.cs.x,
                tn.z,
            ) * ev.t1.w;
        }
        if sample_orm {
            acc_orm += textureSampleGrad(orm_tex, egw_layer_sampler, ev.t1.uv, ev.t1.gdx, ev.t1.gdy).rg
                * ev.t1.w;
        }
    }
    if ev.t2.w > 0.0 {
        acc_col += textureSampleGrad(albedo_tex, egw_layer_sampler, ev.t2.uv, ev.t2.gdx, ev.t2.gdy).rgb
            * ev.t2.w;
        if sample_normal {
            let tn = unpack_tangent_normal(
                textureSampleGrad(normal_tex, egw_layer_sampler, ev.t2.uv, ev.t2.gdx, ev.t2.gdy).rg,
            );
            acc_n += vec3<f32>(
                tn.x * ev.t2.cs.x + tn.y * ev.t2.cs.y,
                -tn.x * ev.t2.cs.y + tn.y * ev.t2.cs.x,
                tn.z,
            ) * ev.t2.w;
        }
        if sample_orm {
            acc_orm += textureSampleGrad(orm_tex, egw_layer_sampler, ev.t2.uv, ev.t2.gdx, ev.t2.gdy).rg
                * ev.t2.w;
        }
    }

    out.albedo = acc_col * ev.inv_w_sum;
    if sample_normal {
        let n_len_sq = dot(acc_n, acc_n);
        out.normal = select(
            vec3<f32>(0.0, 0.0, 1.0),
            acc_n * inverseSqrt(max(n_len_sq, 1e-6)),
            n_len_sq > 1e-6,
        );
    } else {
        out.normal = vec3<f32>(0.0, 0.0, 1.0);
    }
    if sample_orm {
        out.orm = acc_orm * ev.inv_w_sum;
    } else {
        out.orm = vec2<f32>(1.0, base_roughness);
    }
    return out;
}

// Fused per-layer albedo + optional tangent-space normal + optional packed ORM sample at world
// position `et_xy`, computing or reusing the stochastic Hex-Tiling lattice, cell hashes, trig
// rotations, and rotated UV gradients (#153).
fn egw_sample_layer_grad(
    albedo_tex: texture_2d<f32>,
    normal_tex: texture_2d<f32>,
    orm_tex: texture_2d<f32>,
    et_xy: vec2<f32>,
    dx_xy: vec2<f32>,
    dy_xy: vec2<f32>,
    scale: f32,
    anti_tile: bool,
    single_tap_hex: bool,
    sample_normal: bool,
    sample_orm: bool,
    base_roughness: f32,
    hex_min_w: f32,
    use_cache: bool,
    hex_cache: ptr<function, EgwHexCache>,
) -> EgwLayerSample {
    let inv_s = 1.0 / max(scale, 1.0);
    let uv = et_xy * inv_s;
    let duv_dx = dx_xy * inv_s;
    let duv_dy = dy_xy * inv_s;

    var out: EgwLayerSample;
    if !anti_tile {
        out.albedo = textureSampleGrad(albedo_tex, egw_layer_sampler, uv, duv_dx, duv_dy).rgb;
        if sample_normal {
            out.normal = unpack_tangent_normal(
                textureSampleGrad(normal_tex, egw_layer_sampler, uv, duv_dx, duv_dy).rg,
            );
        } else {
            out.normal = vec3<f32>(0.0, 0.0, 1.0);
        }
        if sample_orm {
            out.orm = textureSampleGrad(orm_tex, egw_layer_sampler, uv, duv_dx, duv_dy).rg;
        } else {
            out.orm = vec2<f32>(1.0, base_roughness);
        }
        return out;
    }

    var ev: EgwHexCache;
    if use_cache && (*hex_cache).scale == scale && (single_tap_hex || (*hex_cache).full) {
        ev = *hex_cache;
    } else {
        ev = egw_eval_hex_cache(uv, duv_dx, duv_dy, scale, single_tap_hex, hex_min_w);
        if use_cache {
            *hex_cache = ev;
        }
    }
    return egw_sample_hex_cached(
        albedo_tex,
        normal_tex,
        orm_tex,
        ev,
        single_tap_hex,
        sample_normal,
        sample_orm,
        base_roughness,
    );
}

// ET Z-up coordinates. Use the same stochastic rotations and gradients for all
// maps of a projection. On gentle ground only the original XY path is sampled.
struct TerrainProjection {
    p: vec3<f32>,
    dx: vec3<f32>,
    dy: vec3<f32>,
    weights: vec3<f32>,
}

fn sample_terrain_layer(
    albedo_tex: texture_2d<f32>,
    normal_tex: texture_2d<f32>,
    orm_tex: texture_2d<f32>,
    proj: TerrainProjection,
    scale: f32,
    anti_tile: bool,
    single_tap_hex: bool,
    sample_normal: bool,
    sample_orm: bool,
    base_roughness: f32,
    hex_min_w: f32,
    hex_cache: ptr<function, EgwHexCache>,
) -> EgwLayerSample {
    var result: EgwLayerSample;
    var primary_axis = 2u;
    if proj.weights.x >= proj.weights.y && proj.weights.x >= proj.weights.z {
        primary_axis = 0u;
    } else if proj.weights.y >= proj.weights.x && proj.weights.y >= proj.weights.z {
        primary_axis = 1u;
    }
    // Accumulate the surface gradient in world space. The unperturbed normal
    // contributes zero gradient on all three axes, even on diagonal slopes.
    for (var axis = 0u; axis < 3u; axis++) {
        let weight = proj.weights[axis];
        if weight <= 0.0 {
            continue;
        }
        var uv = proj.p.xy;
        var gx = proj.dx.xy;
        var gy = proj.dy.xy;
        if axis == 0u {
            uv = proj.p.yz;
            gx = proj.dx.yz;
            gy = proj.dy.yz;
        } else if axis == 1u {
            uv = proj.p.xz;
            gx = proj.dx.xz;
            gy = proj.dy.xz;
        }
        let is_primary = axis == primary_axis;
        let layer = egw_sample_layer_grad(
            albedo_tex, normal_tex, orm_tex, uv, gx, gy, scale, anti_tile,
            single_tap_hex || !is_primary,
            sample_normal, sample_orm, base_roughness, hex_min_w,
            is_primary,
            hex_cache,
        );
        result.albedo += layer.albedo * weight;
        result.orm += layer.orm * weight;
        if sample_normal {
            let g = layer.normal.xy / max(layer.normal.z, 0.25);
            var grad = vec3<f32>(g, 0.0);
            if axis == 0u {
                grad = vec3<f32>(0.0, g);
            } else if axis == 1u {
                grad = vec3<f32>(g.x, 0.0, g.y);
            }
            result.normal += grad * weight;
        }
    }
    return result;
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
    let et_pos = vec3<f32>(et_xy, in.world_position.y);
    // Compute screen-space position derivatives unconditionally in uniform control flow.
    let et_dx = dpdx(et_pos);
    let et_dy = dpdy(et_pos);
    let ng_len_sq = dot(pbr_input.world_normal, pbr_input.world_normal);
    let ng = select(
        vec3<f32>(0.0, 1.0, 0.0),
        pbr_input.world_normal * inverseSqrt(max(ng_len_sq, 1e-6)),
        ng_len_sq > 1e-6,
    );

    // Enable stochastic Hex-Tiling at all distances when `info.y > 0` (ETGold preset), and ramp
    // subtle macro soil/pasture variation in across `EGW_COARSE_RAMP_START..END`.
    let anti_tile = egw_terrain.info.y > 0.001;
@if(VERTEX_UVS_B)
    let horizon_factor = clamp(in.uv_b.x, 0.25, 1.0);
@if(VERTEX_UVS_B)
    let cam_dist = max(in.uv_b.y, 0.0);
@if(!VERTEX_UVS_B)
    let horizon_factor = 1.0;
@if(!VERTEX_UVS_B)
    let cam_dist = length(view.world_position - in.world_position.xyz);
    let macro_mix = select(
        0.0,
        smoothstep(EGW_COARSE_RAMP_START, EGW_COARSE_RAMP_END, cam_dist),
        anti_tile,
    );
    let pbr_fade = 1.0 - smoothstep(EGW_PBR_FADE_START, EGW_PBR_FADE_END, cam_dist);
    // Fade triplanar blending back to planar `(0, 0, 1)` past `EGW_PBR_FADE_END` and drop
    // negligible triplanar axes (`< 0.04`), renormalizing the remaining weights.
    let n = abs(vec3<f32>(ng.x, -ng.z, ng.y));
    let n2 = n * n;
    let sharp = max(n2 * n2 - vec3<f32>(0.015), vec3<f32>(0.0));
    let blend = smoothstep(0.09, 0.38, 1.0 - n.z) * pbr_fade;
    let raw_weights = mix(
        vec3<f32>(0.0, 0.0, 1.0),
        sharp / max(dot(sharp, vec3<f32>(1.0)), 1e-5),
        blend,
    );
    let pruned_weights = select(vec3<f32>(0.0), raw_weights, raw_weights >= vec3<f32>(0.04));
    let pruned_sum = pruned_weights.x + pruned_weights.y + pruned_weights.z;
    let weights = select(
        vec3<f32>(0.0, 0.0, 1.0),
        pruned_weights / max(pruned_sum, 1e-5),
        pruned_sum > 1e-4,
    );
    let proj = TerrainProjection(et_pos, et_dx, et_dy, weights);

    let dp = egw_terrain.detail_params;
    var detail_fade = 1.0;
    if dp.y > dp.x {
        detail_fade = 1.0 - clamp((cam_dist - dp.x) / max(dp.y - dp.x, 1.0), 0.0, 1.0);
    }

    // Channels beyond the tile's declared layers carry no weight; prune minor splat weights
    // (`<= 0.01`) and renormalize remaining channels so terrain never darkens.
    let count = egw_terrain.info.x;
    let mask = vec4<f32>(
        1.0,
        select(0.0, 1.0, count > 1.5),
        select(0.0, 1.0, count > 2.5),
        select(0.0, 1.0, count > 3.5),
    );
    let w = max(splat, vec4<f32>(0.0)) * mask;
    let sum = w.x + w.y + w.z + w.w;
    let nw_raw = select(vec4<f32>(1.0, 0.0, 0.0, 0.0), w / max(sum, 1e-4), sum > 1e-4);
    let nw_pruned = select(vec4<f32>(0.0), nw_raw, nw_raw > vec4<f32>(0.01));
    let nw_sum = nw_pruned.x + nw_pruned.y + nw_pruned.z + nw_pruned.w;
    let nw = select(
        vec4<f32>(1.0, 0.0, 0.0, 0.0),
        nw_pruned / max(nw_sum, 1e-4),
        nw_sum > 1e-4,
    );

    // Splat-gated layer sampling: skip inactive layers (`nw <= 0.01`) to cut texture bandwidth.
    // Distance-gate per-layer normal/ORM micro-detail past `EGW_PBR_FADE_END` so distant hills
    // skip normal & ORM fetches completely while fading smoothly across `EGW_PBR_FADE_START..END`.
    let pbr_bits = u32(max(egw_terrain.info.w, 0.0) + 0.5);
    let pbr_active = pbr_fade > 0.001;
    let hex_min_w = mix(0.005, 0.14, 1.0 - detail_fade);
    let base_roughness = pbr_input.material.perceptual_roughness;
    var albedo = vec3<f32>(0.0);
    var blended_gradient = vec3<f32>(0.0);
    var blended_ao = 0.0;
    var blended_roughness = 0.0;
    var hex_cache: EgwHexCache;
    hex_cache.scale = -1.0;

    if nw.x > 0.01 {
        let want_n = pbr_active && nw.x > 0.04 && (pbr_bits & 1u) != 0u;
        let want_o = pbr_active && nw.x > 0.04 && (pbr_bits & 16u) != 0u;
        let s0 = sample_terrain_layer(
            egw_layer0_texture,
            egw_normal0_texture,
            egw_orm0_texture,
            proj,
            egw_terrain.layer_scale.x,
            anti_tile,
            nw.x < 0.12,
            want_n,
            want_o,
            base_roughness,
            hex_min_w,
            &hex_cache,
        );
        albedo += s0.albedo * egw_terrain.layer_tint[0].rgb * nw.x;
        blended_gradient += s0.normal * nw.x;
        blended_ao += s0.orm.x * nw.x;
        blended_roughness += s0.orm.y * nw.x;
    }
    if nw.y > 0.01 {
        let want_n = pbr_active && nw.y > 0.04 && (pbr_bits & 2u) != 0u;
        let want_o = pbr_active && nw.y > 0.04 && (pbr_bits & 32u) != 0u;
        let s1 = sample_terrain_layer(
            egw_layer1_texture,
            egw_normal1_texture,
            egw_orm1_texture,
            proj,
            egw_terrain.layer_scale.y,
            anti_tile,
            nw.y < 0.12,
            want_n,
            want_o,
            base_roughness,
            hex_min_w,
            &hex_cache,
        );
        albedo += s1.albedo * egw_terrain.layer_tint[1].rgb * nw.y;
        blended_gradient += s1.normal * nw.y;
        blended_ao += s1.orm.x * nw.y;
        blended_roughness += s1.orm.y * nw.y;
    }
    if nw.z > 0.01 {
        let want_n = pbr_active && nw.z > 0.04 && (pbr_bits & 4u) != 0u;
        let want_o = pbr_active && nw.z > 0.04 && (pbr_bits & 64u) != 0u;
        let s2 = sample_terrain_layer(
            egw_layer2_texture,
            egw_normal2_texture,
            egw_orm2_texture,
            proj,
            egw_terrain.layer_scale.z,
            anti_tile,
            nw.z < 0.12,
            want_n,
            want_o,
            base_roughness,
            hex_min_w,
            &hex_cache,
        );
        albedo += s2.albedo * egw_terrain.layer_tint[2].rgb * nw.z;
        blended_gradient += s2.normal * nw.z;
        blended_ao += s2.orm.x * nw.z;
        blended_roughness += s2.orm.y * nw.z;
    }
    if nw.w > 0.01 {
        let want_n = pbr_active && nw.w > 0.04 && (pbr_bits & 8u) != 0u;
        let want_o = pbr_active && nw.w > 0.04 && (pbr_bits & 128u) != 0u;
        let s3 = sample_terrain_layer(
            egw_layer3_texture,
            egw_normal3_texture,
            egw_orm3_texture,
            proj,
            egw_terrain.layer_scale.w,
            anti_tile,
            nw.w < 0.12,
            want_n,
            want_o,
            base_roughness,
            hex_min_w,
            &hex_cache,
        );
        albedo += s3.albedo * egw_terrain.layer_tint[3].rgb * nw.w;
        blended_gradient += s3.normal * nw.w;
        blended_ao += s3.orm.x * nw.w;
        blended_roughness += s3.orm.y * nw.w;
    }

    if macro_mix > 0.001 {
        albedo *= mix(vec3<f32>(1.0), egw_macro_variation(et_xy), macro_mix);
    }

    // Transform the blended gradient back to Bevy and project onto the terrain.
    if pbr_active && (pbr_bits & 0x0Fu) != 0u {
        let g = vec3<f32>(blended_gradient.x, blended_gradient.z, -blended_gradient.y);
        pbr_input.N = normalize(ng + (g - ng * dot(ng, g)) * pbr_fade);
    }

    // Apply blended per-layer roughness, roughness-calibrated reflectance, and indirect AO (#153).
    if pbr_active && (pbr_bits & 0xF0u) != 0u {
        let rough = clamp(mix(base_roughness, blended_roughness, pbr_fade), 0.089, 1.0);
        pbr_input.material.perceptual_roughness = rough;
        let refl = mix(0.38, 0.06, smoothstep(0.35, 0.85, rough));
        pbr_input.material.reflectance = mix(
            pbr_input.material.reflectance,
            vec3<f32>(refl),
            pbr_fade,
        );
        let ao = mix(1.0, clamp(blended_ao, 0.0, 1.0), pbr_fade);
        pbr_input.diffuse_occlusion *= vec3<f32>(ao);
    }

    // Far topographic horizon self-shadowing past directional CSM range (#139).
    if dp.w > 0.001 {
        let h_blend = clamp((cam_dist - dp.z) / max(dp.z * 0.6, 512.0), 0.0, 1.0);
        let relief = mix(1.0, horizon_factor, h_blend * clamp(dp.w, 0.0, 1.0));
        albedo *= relief;
    }

    pbr_input.material.base_color = vec4<f32>(albedo, 1.0) * pbr_input.material.base_color;

@if(MAY_DISCARD) {
    pbr_input.material.base_color = alpha_discard(
        pbr_input.material.flags,
        pbr_input.material.alpha_cutoff,
        pbr_input.material.base_color,
    );
} @else {
    pbr_input.material.base_color.a = 1.0;
}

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
