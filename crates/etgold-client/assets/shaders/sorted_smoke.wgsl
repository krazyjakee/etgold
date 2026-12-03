// ETGold depth-sorted volumetric smoke billboards (Bevy 0.20 WESL vertex + fragment shader;
// CPU side: `vfx/sorted_smoke.rs`).
//
// Drawn back-to-front per frame by camera view-Z so overlapping high-contrast volumetric flipbook
// puffs never suffer `bevy_hanabi`'s per-frame `atomicAdd` draw-order flicker. Supports:
//   - view-aligned rotated billboard expansion per camera (`view.world_from_view`),
//   - smooth inter-frame flipbook cross-fading (`uv_b.x` continuous frame position),
//   - optional Visual Lab `#200` soft scene-depth fade (`scene_depth_texture`, `R16Float`).

import bevy_pbr::render::{
    forward_io::{Vertex, VertexOutput, decompress_vertex},
    mesh_view_bindings::view,
    view_transformations::position_world_to_clip,
};
@if(TONEMAP_IN_SHADER) import bevy_core_pipeline::tonemapping::tone_mapping;

struct SortedSmokeUniform {
    // x = grid_cols, y = grid_rows, z = frame_count, w = looping (1.0 = wrap, 0.0 = clamp)
    grid: vec4<f32>,
    // x = soft_depth_enabled (0.0 or 1.0), y = soft_depth_scale (16384.0), z = unused, w = unused
    soft: vec4<f32>,
};

@group(constants::MATERIAL_BIND_GROUP) @binding(0)
var<uniform> smoke: SortedSmokeUniform;

@group(constants::MATERIAL_BIND_GROUP) @binding(1)
var atlas_texture: texture_2d<f32>;

@group(constants::MATERIAL_BIND_GROUP) @binding(2)
var atlas_sampler: sampler;

@group(constants::MATERIAL_BIND_GROUP) @binding(3)
var scene_depth_texture: texture_2d<f32>;

@vertex
fn vertex(vertex_in: Vertex) -> VertexOutput {
    var out: VertexOutput;
    let vertex = decompress_vertex(vertex_in, vertex_in.instance_index);

    // `vertex.position` holds the particle's world-space centre; `vertex.normal` packs
    // `(corner_x * half_size, corner_y * half_size, roll_radians)`.
    let cam_right = view.world_from_view[0].xyz;
    let cam_up = view.world_from_view[1].xyz;
    let c = cos(vertex.normal.z);
    let s = sin(vertex.normal.z);
    let rx = vertex.normal.x * c - vertex.normal.y * s;
    let ry = vertex.normal.x * s + vertex.normal.y * c;
    let world_pos = vertex.position + cam_right * rx + cam_up * ry;

    out.world_position = vec4<f32>(world_pos, 1.0);
    out.position = position_world_to_clip(world_pos);
    out.world_normal = vec3<f32>(0.0, 0.0, 1.0);
@if(VERTEX_UVS_A)
    out.uv = vertex.uv;
@if(VERTEX_UVS_B)
    out.uv_b = vertex.uv_b;
@if(VERTEX_COLORS)
    out.color = vertex.color;
@if(VERTEX_OUTPUT_INSTANCE_INDEX)
    out.instance_index = vertex_in.instance_index;
    return out;
}

fn flipbook_uv(local_uv: vec2<f32>, frame_index: u32, cols: u32, inv_grid: vec2<f32>) -> vec2<f32> {
    let col = f32(frame_index % cols);
    let row = f32(frame_index / cols);
    // Half-texel inset within each cell prevents bilinear bleeding from neighbouring atlas cells.
    let cell_inset = vec2<f32>(0.004, 0.004);
    let clamped_uv = mix(cell_inset, vec2<f32>(1.0) - cell_inset, local_uv);
    return (vec2<f32>(col, row) + clamped_uv) * inv_grid;
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    let cols = max(u32(smoke.grid.x), 1u);
    let rows = max(u32(smoke.grid.y), 1u);
    let frame_count = max(u32(smoke.grid.z), 1u);
    let inv_grid = vec2<f32>(1.0 / f32(cols), 1.0 / f32(rows));

    // `in.uv_b.x` = continuous frame position, `in.uv_b.y` = per-particle soft depth fade distance.
    let raw_frame = max(in.uv_b.x, 0.0);
    let frame_a_i = u32(floor(raw_frame)) % frame_count;
    let frac = fract(raw_frame);
    let frame_b_i = select(
        min(frame_a_i + 1u, frame_count - 1u),
        (frame_a_i + 1u) % frame_count,
        smoke.grid.w > 0.5,
    );

    let uv_a = flipbook_uv(in.uv, frame_a_i, cols, inv_grid);
    let uv_b = flipbook_uv(in.uv, frame_b_i, cols, inv_grid);
    let tex_a = textureSample(atlas_texture, atlas_sampler, uv_a);
    let tex_b = textureSample(atlas_texture, atlas_sampler, uv_b);
    let tex = mix(tex_a, tex_b, frac);

    var color = in.color * tex;
    if color.a < 0.004 {
        discard;
    }

    if smoke.soft.x > 0.5 {
        let fade_dist = max(in.uv_b.y, 1e-3);
        let sd_dims = vec2<i32>(textureDimensions(scene_depth_texture));
        let sd_uv = clamp(
            (in.position.xy - view.viewport.xy) / max(view.viewport.zw, vec2<f32>(1.0)),
            vec2<f32>(0.0),
            vec2<f32>(1.0),
        );
        let sd_coord = clamp(
            vec2<i32>(sd_uv * vec2<f32>(sd_dims)),
            vec2<i32>(0),
            max(sd_dims - vec2<i32>(1), vec2<i32>(0)),
        );
        let sd_scene = textureLoad(scene_depth_texture, sd_coord, 0).r / max(smoke.soft.y, 1.0);
        let sd_near = view.clip_from_view[3][2];
        let sd_particle_z = sd_near / max(in.position.z, 1e-9);
        let sd_scene_z = sd_near / max(sd_scene, 1e-9);
        let sd_x = clamp((sd_scene_z - sd_particle_z) / fade_dist, 0.0, 1.0);
        let sd_fade = sd_x * sd_x * (3.0 - 2.0 * sd_x);
        color.a = color.a * sd_fade;
        if color.a < 0.004 {
            discard;
        }
    }

@if(TONEMAP_IN_SHADER) {
    color = tone_mapping(color, view.color_grading);
}
    return color;
}
