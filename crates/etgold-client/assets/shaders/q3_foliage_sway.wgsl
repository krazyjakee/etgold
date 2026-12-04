// ETGold Visual Lab foliage / banner wind sway (#195): the vertex stage of `Q3EnhancedMaterial`
// meshes that carry the per-vertex sway weight attribute (`ATTRIBUTE_FOLIAGE_SWAY_WEIGHT` in
// `render/visual_lab/foliage.rs`). Forward, depth / normal / motion-vector prepass and shadow
// pipelines of those meshes use this module instead of Bevy's `mesh.wesl` / `prepass.wesl`
// vertex stages (`Q3EnhancedExtension::specialize`), so the sway costs no CPU vertex rewrite and
// no mesh re-upload, moves every frame, and the shadows follow the swaying geometry.
//
// The two `vertex` entry points mirror Bevy 0.20's `bevy_pbr::render::mesh` and
// `bevy_pbr::prepass::prepass` vertex stages without their morph-target and skinning branches
// (sway batches are static world geometry). The displaced position also feeds
// `previous_world_position`, so motion vectors carry camera motion only, exactly like the
// rewritten CPU mesh did.
//
// The material structs below are spliced in from `q3_enhanced.wgsl` when the shader is built
// (`foliage_sway_shader_source`), so the uniform layout can never drift between both modules.
// CPU reference of the displacement: `foliage_sway_offset`.

@if(PREPASS_PIPELINE)
import bevy_pbr::prepass::io::{Vertex, VertexOutput, decompress_vertex};
@if(!PREPASS_PIPELINE)
import bevy_pbr::render::forward_io::{Vertex, VertexOutput, decompress_vertex};
@if(!PREPASS_PIPELINE)
import bevy_pbr::render::mesh_view_bindings::globals;
import bevy_pbr::render::{
    mesh_bindings::mesh,
    mesh_functions,
    view_transformations::position_world_to_clip,
};
import bevy_render::globals::Globals;

//#Q3_MATERIAL_STRUCTS

@if(BINDLESS) {
@group(constants::MATERIAL_BIND_GROUP) @binding(100)
var<storage> q3_indices: array<Q3EnhancedBindings>;
@group(constants::MATERIAL_BIND_GROUP) @binding(101)
var<storage> q3_array: array<Q3EnhancedUniform>;
}
@else {
@group(constants::MATERIAL_BIND_GROUP) @binding(100)
var<uniform> q3_uniform: Q3EnhancedUniform;
}

// Prepass view layout: globals live at binding 1 (`prepass_view_layout_*`), not at the forward
// pass's `mesh_view_bindings::globals` slot.
@if(PREPASS_PIPELINE)
@group(0) @binding(1) var<uniform> q3_prepass_globals: Globals;

// `Q3_EXP_FOLIAGE_SWAY` in `render/material.rs`.
const Q3_EXP_FOLIAGE_SWAY: u32 = 1u << 6u;
const FOLIAGE_SWAY_TAU: f32 = 6.28318530718;
// Gust harmonics in cycles per second (`FOLIAGE_SWAY_CYCLES_*`): 2.1 and 4.83 rad/s rounded to
// whole cycle counts per `globals.time` wrap (one hour), so the wrap never pops the foliage.
const FOLIAGE_SWAY_CYCLES_1: f32 = 1203.0 / 3600.0;
const FOLIAGE_SWAY_CYCLES_2: f32 = 2767.0 / 3600.0;
// Vertices at or below this weight are anchored (`FOLIAGE_SWAY_MIN_WEIGHT`).
const FOLIAGE_SWAY_MIN_WEIGHT: f32 = 1e-4;

// World-space wind displacement of a vertex at world rest position `world_rest` with sway weight
// `weight` (`0` = anchored base, `1` = free tip). `exp_wind.xz` holds the horizontal sway vector
// (wind direction times amplitude in Quake units). Evaluating in world space keeps BSP world
// batches identical (`world_from_local` is identity) while giving instanced `.glb` foliage props
// distinct per-instance gust phases and a consistent world wind direction regardless of yaw.
fn q3_foliage_sway_offset(world_rest: vec3<f32>, weight: f32, instance_index: u32) -> vec3<f32> {
@if(BINDLESS)
    let q3_slot = mesh[instance_index].material_and_lightmap_bind_group_slot & 0xffffu;
@if(BINDLESS)
    let q3 = &q3_array[q3_indices[q3_slot].params];
@else
    let q3 = &q3_uniform;
    if ((*q3).exp_info.x & Q3_EXP_FOLIAGE_SWAY) == 0u || weight <= FOLIAGE_SWAY_MIN_WEIGHT {
        return vec3<f32>(0.0);
    }
    var time_sec = 0.0;
@if(PREPASS_PIPELINE)
    time_sec = q3_prepass_globals.time;
@if(!PREPASS_PIPELINE)
    time_sec = globals.time;
    let sway = (*q3).exp_wind.xz;
    let phase_1 = fract(time_sec * FOLIAGE_SWAY_CYCLES_1) * FOLIAGE_SWAY_TAU;
    let phase_2 = fract(time_sec * FOLIAGE_SWAY_CYCLES_2) * FOLIAGE_SWAY_TAU;
    let spatial = world_rest.x * 0.025 + world_rest.z * 0.021;
    let gust = sin(spatial + phase_1) * 0.7 + sin(spatial * 2.3 + phase_2 + 1.1) * 0.3;
    let shift = gust * weight;
    return vec3<f32>(sway.x * shift, -abs(shift) * length(sway) * 0.12, sway.y * shift);
}

@if(!PREPASS_PIPELINE)
@vertex
fn vertex(vertex_in: Vertex, @location(8) sway_weight: f32) -> VertexOutput {
    var out: VertexOutput;
    let vertex = decompress_vertex(vertex_in, vertex_in.instance_index);
    let world_from_local = mesh_functions::get_world_from_local(vertex_in.instance_index);

@if(VERTEX_NORMALS)
    out.world_normal = mesh_functions::mesh_normal_local_to_world(
        vertex.normal,
        vertex_in.instance_index
    );

@if(VERTEX_POSITIONS) {
    var world_pos = mesh_functions::mesh_position_local_to_world(
        world_from_local,
        vec4<f32>(vertex.position, 1.0)
    );
    world_pos += vec4<f32>(
        q3_foliage_sway_offset(world_pos.xyz, sway_weight, vertex_in.instance_index),
        0.0
    );
    out.world_position = world_pos;
    out.position = position_world_to_clip(out.world_position.xyz);
}

@if(VERTEX_UVS_A)
    out.uv = vertex.uv;
@if(VERTEX_UVS_B)
    out.uv_b = vertex.uv_b;

@if(VERTEX_TANGENTS)
    out.world_tangent = mesh_functions::mesh_tangent_local_to_world(
        world_from_local,
        vertex.tangent,
        vertex_in.instance_index
    );

@if(VERTEX_COLORS)
    out.color = vertex.color;

@if(VERTEX_OUTPUT_INSTANCE_INDEX)
    out.instance_index = vertex_in.instance_index;

@if(VISIBILITY_RANGE_DITHER)
    out.visibility_range_dither = mesh_functions::get_visibility_range_dither_level(
        vertex_in.instance_index, world_from_local[3]);

    return out;
}

@if(PREPASS_PIPELINE)
@vertex
fn vertex(vertex_in: Vertex, @location(8) sway_weight: f32) -> VertexOutput {
    var out: VertexOutput;
    let vertex = decompress_vertex(vertex_in, vertex_in.instance_index);
    let world_from_local = mesh_functions::get_world_from_local(vertex_in.instance_index);

    var world_pos = mesh_functions::mesh_position_local_to_world(
        world_from_local,
        vec4<f32>(vertex.position, 1.0)
    );
    let sway_offset =
        q3_foliage_sway_offset(world_pos.xyz, sway_weight, vertex_in.instance_index);
    world_pos += vec4<f32>(sway_offset, 0.0);

    out.world_position = world_pos;
    out.position = position_world_to_clip(out.world_position.xyz);
@if(UNCLIPPED_DEPTH_ORTHO_EMULATION) {
    out.unclipped_depth = out.position.z;
    out.position.z = min(out.position.z, 1.0); // Clamp depth to avoid clipping
}

@if(VERTEX_UVS_A)
    out.uv = vertex.uv;

@if(VERTEX_UVS_B)
    out.uv_b = vertex.uv_b;

@if(NORMAL_PREPASS_OR_DEFERRED_PREPASS) {
@if(VERTEX_NORMALS)
    out.world_normal = mesh_functions::mesh_normal_local_to_world(
        vertex.normal,
        vertex_in.instance_index
    );

@if(VERTEX_TANGENTS)
    out.world_tangent = mesh_functions::mesh_tangent_local_to_world(
        world_from_local,
        vertex.tangent,
        vertex_in.instance_index
    );
}

@if(VERTEX_COLORS)
    out.color = vertex.color;

@if(MOTION_VECTOR_PREPASS) {
    let prev_model = mesh_functions::get_previous_world_from_local(vertex_in.instance_index);
    out.previous_world_position = mesh_functions::mesh_position_local_to_world(
        prev_model,
        vec4<f32>(vertex.position, 1.0)
    ) + vec4<f32>(sway_offset, 0.0);
}

@if(VERTEX_OUTPUT_INSTANCE_INDEX)
    out.instance_index = vertex_in.instance_index;

@if(VISIBILITY_RANGE_DITHER)
    out.visibility_range_dither = mesh_functions::get_visibility_range_dither_level(
        vertex_in.instance_index, world_from_local[3]);

    return out;
}
