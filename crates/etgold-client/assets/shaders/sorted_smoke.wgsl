// ETGold depth-sorted volumetric smoke billboards (Bevy 0.20 WESL vertex + fragment shader;
// CPU side: `vfx/sorted_smoke.rs`).
//
// Drawn back-to-front per frame by camera view-Z so overlapping high-contrast volumetric flipbook
// puffs never suffer `bevy_hanabi`'s per-frame `atomicAdd` draw-order flicker. Uses a static
// GPU-only quad mesh encoding `(particle_idx, corner_x, corner_y)` in `vertex.position` and pulls
// compact 64-byte per-particle records from a read-only storage buffer (`smoke_buffer`), avoiding
// per-frame full-mesh CPU rebuilds and re-interleaving (#95). Supports:
//   - view-aligned rotated billboard expansion per camera (`view.world_from_view`),
//   - smooth inter-frame flipbook cross-fading (`frame_and_soft.x` continuous frame position),
//   - optional Visual Lab `#200` soft scene-depth fade (`scene_depth_texture`, `R16Float`).

import bevy_pbr::render::{
    forward_io::{Vertex, decompress_vertex},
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

struct SortedSmokeParticle {
    // xyz = world-space centre, w = half_size
    pos_half: vec4<f32>,
    // x = roll_radians, y = continuous flipbook frame, z = soft_fade_dist, w = vertical stretch
    anim: vec4<f32>,
    // linear RGBA particle tint * lighting * lifetime alpha (HDR RGB > 1.0 allowed for fire)
    color: vec4<f32>,
    // Packed snorm8x4 world normals and centre distances, zero for an unobstructed corner.
    walls: vec4<u32>,
};

struct SortedSmokeParticleBuffer {
    // x = active_count, y/z/w = reserved
    params: vec4<f32>,
    particles: array<SortedSmokeParticle>,
};

struct SmokeVertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) frame_and_soft: vec2<f32>,
    @location(2) color: vec4<f32>,
    @location(3) wall_distance: vec4<f32>,
};

@group(constants::MATERIAL_BIND_GROUP) @binding(0)
var<uniform> smoke: SortedSmokeUniform;

@group(constants::MATERIAL_BIND_GROUP) @binding(1)
var atlas_texture: texture_2d<f32>;

@group(constants::MATERIAL_BIND_GROUP) @binding(2)
var atlas_sampler: sampler;

@group(constants::MATERIAL_BIND_GROUP) @binding(3)
var scene_depth_texture: texture_2d<f32>;

@group(constants::MATERIAL_BIND_GROUP) @binding(4)
var<storage, read> smoke_buffer: SortedSmokeParticleBuffer;

@vertex
fn vertex(vertex_in: Vertex) -> SmokeVertexOutput {
    var out: SmokeVertexOutput;
    let vertex = decompress_vertex(vertex_in, vertex_in.instance_index);

    // Static quad mesh encodes `(particle_idx, corner_x, corner_y)` in `vertex.position`
    // (`corner` in `{-1, +1}^2`, CCW: BL, BR, TR, TL).
    let particle_idx = u32(max(round(vertex.position.x), 0.0));
    let active_count = min(
        u32(max(round(smoke_buffer.params.x), 0.0)),
        arrayLength(&smoke_buffer.particles),
    );
    if particle_idx >= active_count {
        out.position = vec4<f32>(2.0, 2.0, 2.0, 1.0);
        out.uv = vec2<f32>(0.0);
        out.frame_and_soft = vec2<f32>(0.0);
        out.color = vec4<f32>(0.0);
        out.wall_distance = vec4<f32>(1.0);
        return out;
    }

    let p = smoke_buffer.particles[particle_idx];
    let corner = vertex.position.yz;
    let stretch = max(p.anim.w, 0.25);
    let offset = vec2<f32>(corner.x, corner.y * stretch) * p.pos_half.w;

    let cam_right = view.world_from_view[0].xyz;
    let cam_up = view.world_from_view[1].xyz;
    let c = cos(p.anim.x);
    let s = sin(p.anim.x);
    let rx = offset.x * c - offset.y * s;
    let ry = offset.x * s + offset.y * c;
    let world_offset = cam_right * rx + cam_up * ry;
    let world_pos = p.pos_half.xyz + world_offset;
    out.wall_distance = vec4<f32>(1.0);
    if any(p.walls != vec4<u32>(0u)) {
        let radius = length(offset);
        for (var i = 0u; i < 4u; i += 1u) {
            if p.walls[i] != 0u {
                let wall = unpack4x8snorm(p.walls[i]);
                out.wall_distance[i] = dot(wall.xyz, world_offset) + wall.w * radius;
            }
        }
    }

    out.position = position_world_to_clip(world_pos);
    out.uv = vec2<f32>(corner.x * 0.5 + 0.5, 0.5 - corner.y * 0.5);
    out.frame_and_soft = p.anim.yz;
    out.color = p.color;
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
fn fragment(in: SmokeVertexOutput) -> @location(0) vec4<f32> {
    let cols = max(u32(smoke.grid.x), 1u);
    let rows = max(u32(smoke.grid.y), 1u);
    let frame_count = max(u32(smoke.grid.z), 1u);
    let inv_grid = vec2<f32>(1.0 / f32(cols), 1.0 / f32(rows));

    // `in.frame_and_soft.x` = continuous frame position, `in.frame_and_soft.y` = soft fade distance.
    let looping = smoke.grid.w > 0.5;
    let raw_frame = max(in.frame_and_soft.x, 0.0);
    let frame_floor = u32(floor(raw_frame));
    let frame_a_i = select(
        min(frame_floor, frame_count - 1u),
        frame_floor % frame_count,
        looping,
    );
    let frac = select(
        select(fract(raw_frame), 0.0, frame_a_i >= frame_count - 1u),
        fract(raw_frame),
        looping,
    );
    let frame_b_i = select(
        min(frame_a_i + 1u, frame_count - 1u),
        (frame_a_i + 1u) % frame_count,
        looping,
    );

    let uv_a = flipbook_uv(in.uv, frame_a_i, cols, inv_grid);
    let uv_b = flipbook_uv(in.uv, frame_b_i, cols, inv_grid);
    let tex_a = textureSample(atlas_texture, atlas_sampler, uv_a);
    let tex_b = textureSample(atlas_texture, atlas_sampler, uv_b);
    let tex = mix(tex_a, tex_b, frac);

    var color = in.color * tex;
    let d = min(in.wall_distance.xy, in.wall_distance.zw);
    color.a *= smoothstep(0.0, 1.0, min(d.x, d.y));
    if color.a < 0.004 {
        discard;
    }

    if smoke.soft.x > 0.5 {
        let fade_dist = max(in.frame_and_soft.y, 1e-3);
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
