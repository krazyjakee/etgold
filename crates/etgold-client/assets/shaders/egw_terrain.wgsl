// ETGold World (`.egw`) terrain splat material (Bevy 0.20 WESL extension over StandardMaterial,
// #52, `render/egw_world/terrain_material.rs`).
//
// Blends up to four world-space tiled layer textures by the tile's RGBA splat map (sampled at
// tile UV: row 0 = the tile's minimum-Y edge, column 0 = its minimum-X edge) at full texture
// resolution, with a rotated coarse second sample per layer to break up visible repetition, then
// runs Bevy's standard PBR lighting (sun, shadows, distance fog). Layer normal detail comes from
// the base StandardMaterial normal map (tiled by its `uv_transform`). The CPU-baked albedo path in
// `render/egw_world.rs` is the fallback when this material is unavailable.
//
// Every texture is sampled unconditionally at the top level so derivatives stay in uniform
// control flow.

import bevy_pbr::render::{
    pbr_functions::alpha_discard,
    pbr_fragment::pbr_input_from_standard_material,
};

@if(PREPASS_PIPELINE)
import bevy_pbr::{
    prepass::io::{VertexOutput, FragmentOutput},
    deferred::functions::deferred_output,
};
@else
import bevy_pbr::render::{
    forward_io::{VertexOutput, FragmentOutput},
    pbr_functions::{apply_pbr_lighting, main_pass_post_lighting_processing},
    pbr_types::STANDARD_MATERIAL_FLAGS_UNLIT_BIT,
};

struct EgwTerrainUniform {
    // World units (id Tech 3 XY) per texture repeat of layers 0..3.
    layer_scale: vec4<f32>,
    // Linear RGB multiplier per layer (1 for textured layers, a biome tint for missing ones).
    layer_tint: array<vec4<f32>, 4>,
    // x = active layer count (1..4), y = coarse anti-tiling sample mix, z / w reserved.
    info: vec4<f32>,
}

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

// Layer colour at world position `et_xy` (id Tech 3 XY units): the tiled sample mixed with a
// rotated, ~5x coarser one so kilometre-wide tiles don't show a repeating grid.
fn egw_layer_color(
    tex: texture_2d<f32>,
    et_xy: vec2<f32>,
    scale: f32,
    coarse_mix: f32,
) -> vec3<f32> {
    let uv = et_xy / max(scale, 1.0);
    let near = textureSample(tex, egw_layer_sampler, uv).rgb;
    let rotated = vec2<f32>(uv.x * 0.8 - uv.y * 0.6, uv.x * 0.6 + uv.y * 0.8);
    let coarse = textureSample(tex, egw_layer_sampler, rotated * 0.21 + vec2<f32>(0.37, 0.11)).rgb;
    return mix(near, coarse, coarse_mix);
}

@fragment
fn fragment(
    in: VertexOutput,
    @builtin(front_facing) is_front: bool,
) -> FragmentOutput {
    var pbr_input = pbr_input_from_standard_material(in, is_front);

    let splat = textureSample(egw_splat_texture, egw_splat_sampler, in.uv);
    // Bevy Y-up world -> id Tech 3 XY (`(x, y, z) -> (x, -z)` on the ground plane).
    let et_xy = vec2<f32>(in.world_position.x, -in.world_position.z);
    let coarse_mix = clamp(egw_terrain.info.y, 0.0, 1.0);
    let c0 = egw_layer_color(egw_layer0_texture, et_xy, egw_terrain.layer_scale.x, coarse_mix)
        * egw_terrain.layer_tint[0].rgb;
    let c1 = egw_layer_color(egw_layer1_texture, et_xy, egw_terrain.layer_scale.y, coarse_mix)
        * egw_terrain.layer_tint[1].rgb;
    let c2 = egw_layer_color(egw_layer2_texture, et_xy, egw_terrain.layer_scale.z, coarse_mix)
        * egw_terrain.layer_tint[2].rgb;
    let c3 = egw_layer_color(egw_layer3_texture, et_xy, egw_terrain.layer_scale.w, coarse_mix)
        * egw_terrain.layer_tint[3].rgb;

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
    let blended = (c0 * w.x + c1 * w.y + c2 * w.z + c3 * w.w) / max(sum, 1e-4);
    let albedo = select(c0, blended, sum > 1e-4);
    pbr_input.material.base_color = vec4<f32>(albedo, 1.0) * pbr_input.material.base_color;

    pbr_input.material.base_color = alpha_discard(
        pbr_input.material.flags,
        pbr_input.material.alpha_cutoff,
        pbr_input.material.base_color
    );

@if(PREPASS_PIPELINE)
    let out = deferred_output(in, pbr_input);
@if(!PREPASS_PIPELINE)
    var out: FragmentOutput;
@if(!PREPASS_PIPELINE)
    if (pbr_input.material.flags & STANDARD_MATERIAL_FLAGS_UNLIT_BIT) == 0u {
        out.color = apply_pbr_lighting(pbr_input);
    } else {
        out.color = pbr_input.material.base_color;
    }
@if(!PREPASS_PIPELINE)
    out.color = main_pass_post_lighting_processing(pbr_input, out.color);

    return out;
}
