//! Visual Lab water mesh subdivision & vertex-animated surface waves.
//!
//! - **Visual-Only Subdivision (`r_expWaterTessellation`):** At map load, large horizontal
//!   (`|normal.y| > 0.85` in Bevy Y-up) BSP water triangles (`is_water`) are uniformly subdivided
//!   into sub-triangles within a strict per-map budget ([`MAX_ADAPTIVE_WATER_VERTICES`]). Vertical
//!   and angled waterfalls are skipped, and `etgold-physics::ClipMap` collision volumes are never
//!   modified.
//! - **Vertex Surface Waves (`r_expWaterWaves`):** Visible, in-range horizontal water meshes are
//!   displaced with smooth multi-octave Gerstner/sinusoidal surface waves and synchronized
//!   analytical vertex normals. Boundary edges are pinned (`0.0`) and small indoor pools/troughs
//!   are attenuated so water never clips through pool rims, docks, or floors. Toggling off,
//!   setting `r_waterQuality 0`, or switching to `VisualPreset::Classic` restores exact rest
//!   positions and normals bit-for-bit.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

use bevy::asset::uuid_handle;
use bevy::camera::primitives::Aabb;
use bevy::mesh::{
    MeshVertexAttribute, MeshVertexBufferLayoutRef, VertexAttributeValues, VertexFormat,
};
use bevy::prelude::*;
use bevy::render::render_resource::VertexAttribute;

use super::{CachedEffectiveVisualLab, VisualLabConfig, foliage_sway_shader_source_with_body};
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::presets::RenderSettings;

#[cfg(test)]
mod tests;

/// Strict per-map vertex budget cap for adaptive visual-only water mesh subdivision.
pub const MAX_ADAPTIVE_WATER_VERTICES: usize = 65_536;

/// Per-vertex shoreline/basin wave amplitude damping in `[0.0, 1.0]` (`0.0` = pinned boundary or
/// vertical waterfall, `1.0` = open ocean). Its presence on a water mesh selects the GPU
/// water-wave vertex stage ([`Q3_WATER_WAVES_SHADER_HANDLE`]), avoiding per-frame CPU vertex
/// re-uploads (#95).
pub const ATTRIBUTE_WATER_WAVE_DAMPING: MeshVertexAttribute = MeshVertexAttribute::new(
    "Vertex_Q3WaterWaveDamping",
    0x4554_476f_6c64_5757,
    VertexFormat::Float32,
);

/// Vertex input location of [`ATTRIBUTE_WATER_WAVE_DAMPING`] in [`Q3_WATER_WAVES_SHADER_BODY`]
/// (Bevy's built-in mesh vertex inputs occupy locations `0..=7`).
const WATER_WAVE_DAMPING_SHADER_LOCATION: u32 = 8;

/// Stable UUID handle for the GPU water-wave vertex shader (#95).
pub const Q3_WATER_WAVES_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001108");

/// Four balanced cross-directional wave octaves shared between CPU fallback and GPU vertex shader
/// (total vertical amplitude `4.10 < WATER_WAVES_MAX_OFFSET`):
/// `(dir_x, dir_z, freq, speed_rad_per_sec, amplitude, horiz_chop)`.
const WATER_WAVE_OCTAVES: [(f32, f32, f32, f32, f32, f32); 4] = [
    (0.84, 0.54, 0.019, 1.45, 1.55, 0.28),
    (-0.62, 0.78, 0.029, 1.95, 1.15, 0.24),
    (0.38, -0.92, 0.049, 2.55, 0.85, 0.18),
    (-0.93, -0.37, 0.078, 3.15, 0.55, 0.14),
];

/// GPU wave octave cycle counts per 3600-second `globals.time` wrap so the hourly clock wrap
/// lands on an exact integer cycle with zero `f32` `fract()` discontinuity (#95).
const WATER_WAVE_GPU_CYCLES_PER_HOUR: [f32; 4] = [831.0, 1117.0, 1461.0, 1805.0];

/// Embedded WESL vertex stage for GPU-animated Visual Lab water waves (`Q3EnhancedMaterial` meshes
/// carrying [`ATTRIBUTE_WATER_WAVE_DAMPING`], #95). Mirrors `q3_foliage_sway.wgsl`: splices
/// `q3_enhanced.wgsl`'s material structs at `//#Q3_MATERIAL_STRUCTS`, evaluates the 4-octave
/// analytic Gerstner displacement + analytical surface normal from `globals.time`, and pins
/// boundaries / disables instantaneously when `Q3_EXP_WATER_WAVES` is cleared.
pub const Q3_WATER_WAVES_SHADER_BODY: &str = r#"
// ETGold Visual Lab GPU water surface waves (#95): vertex stage for `Q3EnhancedMaterial`
// water meshes carrying `ATTRIBUTE_WATER_WAVE_DAMPING`. Mirrors `q3_foliage_sway.wgsl`.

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

@if(PREPASS_PIPELINE)
@group(0) @binding(1) var<uniform> q3_prepass_globals: Globals;

// `Q3_EXP_WATER_WAVES` in `render/material/extension.rs`.
const Q3_EXP_WATER_WAVES: u32 = 1u << 10u;
const WATER_WAVE_TAU: f32 = 6.28318530718;
const WATER_WAVE_MIN_DAMPING: f32 = 1e-4;

struct WaterWaveEval {
    offset: vec3<f32>,
    normal: vec3<f32>,
};

fn q3_water_wave_eval(
    world_rest: vec3<f32>,
    rest_normal: vec3<f32>,
    damping: f32,
    instance_index: u32,
) -> WaterWaveEval {
@if(BINDLESS)
    let q3_slot = mesh[instance_index].material_and_lightmap_bind_group_slot & 0xffffu;
@if(BINDLESS)
    let q3 = &q3_array[q3_indices[q3_slot].params];
@else
    let q3 = &q3_uniform;
    if ((*q3).exp_info.x & Q3_EXP_WATER_WAVES) == 0u || damping <= WATER_WAVE_MIN_DAMPING {
        return WaterWaveEval(vec3<f32>(0.0), rest_normal);
    }
    var time_sec = 0.0;
@if(PREPASS_PIPELINE)
    time_sec = q3_prepass_globals.time;
@if(!PREPASS_PIPELINE)
    time_sec = globals.time;

    let w = clamp(damping, 0.0, 1.0);
    let x = world_rest.x;
    let z = world_rest.z;

    let dirs = array<vec2<f32>, 4>(
        vec2<f32>(0.84, 0.54),
        vec2<f32>(-0.62, 0.78),
        vec2<f32>(0.38, -0.92),
        vec2<f32>(-0.93, -0.37),
    );
    let freqs = array<f32, 4>(0.019, 0.029, 0.049, 0.078);
    let cycles_per_hour = array<f32, 4>(831.0, 1117.0, 1461.0, 1805.0);
    let hour_frac = fract(time_sec / 3600.0);
    let amps = array<f32, 4>(1.55, 1.15, 0.85, 0.55);
    let chops = array<f32, 4>(0.28, 0.24, 0.18, 0.14);

    var dx = 0.0;
    var dy = 0.0;
    var dz = 0.0;
    var dh_dx = 0.0;
    var dh_dz = 0.0;

    for (var i: u32 = 0u; i < 4u; i = i + 1u) {
        let dir = dirs[i];
        let kx = dir.x * freqs[i];
        let kz = dir.y * freqs[i];
        let time_phase = fract(hour_frac * cycles_per_hour[i]) * WATER_WAVE_TAU;
        let phase = kx * x + kz * z + time_phase;
        let s = sin(phase);
        let c = cos(phase);
        let a = amps[i] * w;
        dy += a * s;
        let h_shift = a * chops[i] * c;
        dx += dir.x * h_shift;
        dz += dir.y * h_shift;
        dh_dx += a * kx * c;
        dh_dz += a * kz * c;
    }

    let up_sign = select(1.0, -1.0, rest_normal.y < 0.0);
    let normal = normalize(vec3<f32>(-dh_dx, 1.0, -dh_dz) * up_sign);
    return WaterWaveEval(vec3<f32>(dx, dy, dz), normal);
}

@if(!PREPASS_PIPELINE)
@vertex
fn vertex(vertex_in: Vertex, @location(8) wave_damping: f32) -> VertexOutput {
    var out: VertexOutput;
    let vertex = decompress_vertex(vertex_in, vertex_in.instance_index);
    let world_from_local = mesh_functions::get_world_from_local(vertex_in.instance_index);

    var rest_world_normal = vec3<f32>(0.0, 1.0, 0.0);
@if(VERTEX_NORMALS)
    rest_world_normal = mesh_functions::mesh_normal_local_to_world(
        vertex.normal,
        vertex_in.instance_index
    );

@if(VERTEX_POSITIONS) {
    var world_pos = mesh_functions::mesh_position_local_to_world(
        world_from_local,
        vec4<f32>(vertex.position, 1.0)
    );
    let wave = q3_water_wave_eval(
        world_pos.xyz,
        rest_world_normal,
        wave_damping,
        vertex_in.instance_index
    );
    world_pos += vec4<f32>(wave.offset, 0.0);
    out.world_position = world_pos;
    out.position = position_world_to_clip(out.world_position.xyz);
@if(VERTEX_NORMALS)
    out.world_normal = wave.normal;
}
@else {
@if(VERTEX_NORMALS)
    out.world_normal = rest_world_normal;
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
fn vertex(vertex_in: Vertex, @location(8) wave_damping: f32) -> VertexOutput {
    var out: VertexOutput;
    let vertex = decompress_vertex(vertex_in, vertex_in.instance_index);
    let world_from_local = mesh_functions::get_world_from_local(vertex_in.instance_index);

    var rest_world_normal = vec3<f32>(0.0, 1.0, 0.0);
@if(VERTEX_NORMALS)
    rest_world_normal = mesh_functions::mesh_normal_local_to_world(
        vertex.normal,
        vertex_in.instance_index
    );

    var world_pos = mesh_functions::mesh_position_local_to_world(
        world_from_local,
        vec4<f32>(vertex.position, 1.0)
    );
    let wave = q3_water_wave_eval(
        world_pos.xyz,
        rest_world_normal,
        wave_damping,
        vertex_in.instance_index
    );
    world_pos += vec4<f32>(wave.offset, 0.0);

    out.world_position = world_pos;
    out.position = position_world_to_clip(out.world_position.xyz);
@if(UNCLIPPED_DEPTH_ORTHO_EMULATION) {
    out.unclipped_depth = out.position.z;
    out.position.z = min(out.position.z, 1.0);
}

@if(VERTEX_UVS_A)
    out.uv = vertex.uv;
@if(VERTEX_UVS_B)
    out.uv_b = vertex.uv_b;

@if(NORMAL_PREPASS_OR_DEFERRED_PREPASS) {
@if(VERTEX_NORMALS)
    out.world_normal = wave.normal;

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
    ) + vec4<f32>(wave.offset, 0.0);
}

@if(VERTEX_OUTPUT_INSTANCE_INDEX)
    out.instance_index = vertex_in.instance_index;

@if(VISIBILITY_RANGE_DITHER)
    out.visibility_range_dither = mesh_functions::get_visibility_range_dither_level(
        vertex_in.instance_index, world_from_local[3]);

    return out;
}
"#;

/// Composes `body` (`Q3_WATER_WAVES_SHADER_BODY`) with `q3_enhanced`'s material uniform structs so
/// both vertex and fragment stages stay layout-identical (#95).
#[must_use]
pub fn water_waves_shader_source_with_body(body: &str, q3_enhanced: &str) -> Option<String> {
    foliage_sway_shader_source_with_body(body, q3_enhanced)
}

/// Full source of the GPU water-wave vertex shader using [`Q3_WATER_WAVES_SHADER_BODY`].
#[must_use]
pub fn water_waves_shader_source(q3_enhanced: &str) -> Option<String> {
    water_waves_shader_source_with_body(Q3_WATER_WAVES_SHADER_BODY, q3_enhanced)
}

/// Vertex buffer entry of [`ATTRIBUTE_WATER_WAVE_DAMPING`] for a pipeline drawing a mesh with
/// `layout`, or `None` when the mesh does not carry GPU water-wave damping weights (#95).
#[must_use]
pub fn water_waves_vertex_attribute(layout: &MeshVertexBufferLayoutRef) -> Option<VertexAttribute> {
    let index = layout
        .0
        .attribute_ids()
        .iter()
        .position(|id| *id == ATTRIBUTE_WATER_WAVE_DAMPING.id)?;
    let attribute = layout.0.layout().attributes.get(index)?;
    Some(VertexAttribute {
        format: attribute.format,
        offset: attribute.offset,
        shader_location: WATER_WAVE_DAMPING_SHADER_LOCATION,
    })
}

/// Minimum `|normal.y|` in Bevy Y-up space for a water triangle/vertex to be treated as horizontal
/// (skips vertical and steeply angled waterfalls).
const WATER_HORIZONTAL_NORMAL_Y_MIN: f32 = 0.85;

/// Conservative per-axis displacement bound (Quake units) used to pad water wave batch bounds
/// (inserted alongside `NoAutoAabb`).
const WATER_WAVES_MAX_OFFSET: f32 = 5.0;

/// Water batches farther than this from every active camera (Quake units) skip per-frame wave
/// vertex updates.
const WATER_WAVES_MAX_DISTANCE: f32 = 3072.0;

/// Minimum time step between CPU wave mesh uploads for near water batches (~60 Hz).
const WATER_WAVES_NEAR_UPDATE_INTERVAL: f32 = 1.0 / 60.0;

/// Minimum time step between CPU wave mesh uploads for distant water batches (~30 Hz).
const WATER_WAVES_FAR_UPDATE_INTERVAL: f32 = 1.0 / 30.0;

/// Distance threshold (Quake units) beyond which wave updates drop from 60 Hz to 30 Hz.
const WATER_WAVES_FAR_DISTANCE: f32 = 1024.0;

/// Minimum squared vertex displacement delta (Quake units^2) required before calling
/// `Assets<Mesh>::get_mut` and triggering a GPU vertex/index re-upload.
const WATER_WAVES_MIN_DELTA_SQ: f32 = 1e-6;

/// Distance inward from a water mesh boundary edge (Quake units) over which wave amplitude ramps
/// smoothly from `0.0` (pinned edge) to `1.0` (open water).
const SHORE_DAMP_DISTANCE: f32 = 48.0;

/// Maximum per-triangle uniform subdivision factor (caps any single giant ocean triangle from
/// consuming the entire map budget).
const MAX_TRIANGLE_SUBDIV_LEVEL: usize = 16;

/// Mutable view of a water mesh batch's geometry buffers for visual-only subdivision.
pub struct WaterSubdivGeometry<'a> {
    pub positions: &'a mut Vec<[f32; 3]>,
    pub normals: &'a mut Vec<[f32; 3]>,
    pub uv0s: &'a mut Vec<[f32; 2]>,
    pub uv1s: &'a mut Vec<[f32; 2]>,
    pub colors: &'a mut Vec<[f32; 4]>,
    pub tangents: &'a mut Vec<[f32; 4]>,
    pub indices: &'a mut Vec<u32>,
}

/// Target sub-triangle edge length (Quake units) for a `r_expWaterTessellation` tier.
#[must_use]
const fn water_tessellation_target_edge(tier: u8) -> Option<f32> {
    match tier {
        0 => None,
        1 => Some(56.0),
        _ => Some(28.0),
    }
}

/// Smooth Hermite interpolation in `[0.0, 1.0]`.
#[inline]
#[must_use]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if (edge1 - edge0).abs() <= 1e-6 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Returns `true` if the triangle `(p0, p1, p2)` with vertex normals `(n0, n1, n2)` in Bevy Y-up
/// space is horizontal (`|normal.y| > WATER_HORIZONTAL_NORMAL_Y_MIN`).
#[inline]
#[must_use]
fn is_horizontal_water_triangle(
    p0: Vec3,
    p1: Vec3,
    p2: Vec3,
    n0: Vec3,
    n1: Vec3,
    n2: Vec3,
) -> bool {
    let geom_n = (p1 - p0).cross(p2 - p0);
    let geom_len_sq = geom_n.length_squared();
    if geom_len_sq <= 1e-6 || !geom_len_sq.is_finite() {
        return false;
    }
    if (geom_n.y.abs() / geom_len_sq.sqrt()) <= WATER_HORIZONTAL_NORMAL_Y_MIN {
        return false;
    }
    let avg_n = n0 + n1 + n2;
    let avg_len_sq = avg_n.length_squared();
    !(avg_len_sq > 1e-6 && (avg_n.y.abs() / avg_len_sq.sqrt()) <= WATER_HORIZONTAL_NORMAL_Y_MIN)
}

/// Maximum new vertices needed (before shared-edge deduplication) to uniformly subdivide one
/// triangle into `n * n` sub-triangles.
#[inline]
#[must_use]
const fn subdiv_new_vertex_upper_bound(n: usize) -> usize {
    (n + 1) * (n + 2) / 2 - 3
}

/// Subdivides horizontal (`|normal.y| > 0.85`) triangles of a water mesh batch into uniform
/// sub-triangles at map load, respecting the shared per-map `remaining_budget`.
///
/// Returns the exact number of newly added vertices (strictly `<=` initial `*remaining_budget`).
/// Vertical/angled waterfall triangles are preserved untouched.
pub fn subdivide_horizontal_water_mesh(
    geom: &mut WaterSubdivGeometry<'_>,
    tier: u8,
    remaining_budget: &mut usize,
) -> usize {
    let Some(target_edge) = water_tessellation_target_edge(tier) else {
        return 0;
    };
    if *remaining_budget < 3 || geom.indices.len() < 3 || geom.positions.is_empty() {
        return 0;
    }

    let orig_vert_count = geom.positions.len();
    let has_uv0 = geom.uv0s.len() == orig_vert_count;
    let has_uv1 = geom.uv1s.len() == orig_vert_count;
    let has_colors = geom.colors.len() == orig_vert_count;
    let has_tangents = geom.tangents.len() == orig_vert_count;
    if geom.normals.len() != orig_vert_count {
        return 0;
    }

    let old_indices = std::mem::take(geom.indices);
    let mut new_indices: Vec<u32> = Vec::with_capacity(old_indices.len());
    // Canonical shared-edge vertex cache: `(min_v, max_v, step_from_min, n) -> vertex_idx`.
    let mut edge_cache: HashMap<(u32, u32, usize, usize), u32> = HashMap::new();
    let mut added_total: usize = 0;

    for tri in old_indices.as_chunks::<3>().0 {
        let (i0, i1, i2) = (tri[0], tri[1], tri[2]);
        let (u0, u1, u2) = (i0 as usize, i1 as usize, i2 as usize);
        if u0 >= orig_vert_count || u1 >= orig_vert_count || u2 >= orig_vert_count {
            continue;
        }
        let p0 = Vec3::from_array(geom.positions[u0]);
        let p1 = Vec3::from_array(geom.positions[u1]);
        let p2 = Vec3::from_array(geom.positions[u2]);
        let n0 = Vec3::from_array(geom.normals[u0]);
        let n1 = Vec3::from_array(geom.normals[u1]);
        let n2 = Vec3::from_array(geom.normals[u2]);

        if !p0.is_finite()
            || !p1.is_finite()
            || !p2.is_finite()
            || !is_horizontal_water_triangle(p0, p1, p2, n0, n1, n2)
        {
            new_indices.extend_from_slice(&[i0, i1, i2]);
            continue;
        }

        let max_edge = (p1 - p0)
            .length()
            .max((p2 - p1).length())
            .max((p0 - p2).length());
        let mut n = ((max_edge / target_edge).ceil() as usize).clamp(1, MAX_TRIANGLE_SUBDIV_LEVEL);
        while n > 1 && subdiv_new_vertex_upper_bound(n) > *remaining_budget {
            n -= 1;
        }
        if n <= 1 {
            new_indices.extend_from_slice(&[i0, i1, i2]);
            continue;
        }

        let inv_n = 1.0 / (n as f32);
        let grid_verts = (n + 1) * (n + 2) / 2;
        let mut grid: Vec<u32> = Vec::with_capacity(grid_verts);
        let row_offset = |b: usize| -> usize { b * (n + 1) - (b * b.saturating_sub(1)) / 2 };

        let mut push_interp = |a: usize, b: usize| -> u32 {
            // Corners reuse the original vertices.
            if a == 0 && b == 0 {
                return i0;
            }
            if a == n && b == 0 {
                return i1;
            }
            if a == 0 && b == n {
                return i2;
            }

            // Boundary edges deduplicate across adjacent triangles with matching subdivision `n`.
            let edge_key = if b == 0 {
                let (lo, hi, step) = if i0 < i1 {
                    (i0, i1, a)
                } else {
                    (i1, i0, n - a)
                };
                Some((lo, hi, step, n))
            } else if a == 0 {
                let (lo, hi, step) = if i0 < i2 {
                    (i0, i2, b)
                } else {
                    (i2, i0, n - b)
                };
                Some((lo, hi, step, n))
            } else if a + b == n {
                let (lo, hi, step) = if i1 < i2 {
                    (i1, i2, b)
                } else {
                    (i2, i1, n - b)
                };
                Some((lo, hi, step, n))
            } else {
                None
            };

            if let Some(key) = edge_key
                && let Some(&existing) = edge_cache.get(&key)
            {
                return existing;
            }

            let w1 = a as f32 * inv_n;
            let w2 = b as f32 * inv_n;
            let w0 = (1.0 - w1 - w2).max(0.0);

            let pos = p0 * w0 + p1 * w1 + p2 * w2;
            let nrm = (n0 * w0 + n1 * w1 + n2 * w2).normalize_or(Vec3::Y);
            let idx = geom.positions.len() as u32;
            geom.positions.push(pos.to_array());
            geom.normals.push(nrm.to_array());
            if has_uv0 {
                let uv0 = Vec2::from_array(geom.uv0s[u0]) * w0
                    + Vec2::from_array(geom.uv0s[u1]) * w1
                    + Vec2::from_array(geom.uv0s[u2]) * w2;
                geom.uv0s.push(uv0.to_array());
            }
            if has_uv1 {
                let uv1 = Vec2::from_array(geom.uv1s[u0]) * w0
                    + Vec2::from_array(geom.uv1s[u1]) * w1
                    + Vec2::from_array(geom.uv1s[u2]) * w2;
                geom.uv1s.push(uv1.to_array());
            }
            if has_colors {
                let c0 = Vec4::from_array(geom.colors[u0]);
                let c1 = Vec4::from_array(geom.colors[u1]);
                let c2 = Vec4::from_array(geom.colors[u2]);
                geom.colors.push((c0 * w0 + c1 * w1 + c2 * w2).to_array());
            }
            if has_tangents {
                geom.tangents.push([0.0; 4]);
            }
            added_total += 1;
            *remaining_budget = remaining_budget.saturating_sub(1);
            if let Some(key) = edge_key {
                edge_cache.insert(key, idx);
            }
            idx
        };

        for b in 0..=n {
            for a in 0..=(n - b) {
                grid.push(push_interp(a, b));
            }
        }

        // Emit `n * n` sub-triangles preserving the original winding order.
        for b in 0..n {
            let r0 = row_offset(b);
            let r1 = row_offset(b + 1);
            let cols = n - b;
            for a in 0..cols {
                let v00 = grid[r0 + a];
                let v10 = grid[r0 + a + 1];
                let v01 = grid[r1 + a];
                new_indices.extend_from_slice(&[v00, v10, v01]);
                if a + 1 < cols {
                    let v11 = grid[r1 + a + 1];
                    new_indices.extend_from_slice(&[v10, v11, v01]);
                }
            }
        }
    }

    *geom.indices = new_indices;
    added_total
}

/// Rest-pose vertex buffer and edge/basin damping weights attached to horizontal `is_water` world
/// batches for Visual Lab vertex-animated surface waves.
#[derive(Component, Debug, Clone)]
pub struct VisualLabWaterWaves {
    /// Undeformed Bevy Y-up vertex positions.
    pub rest_positions: Vec<[f32; 3]>,
    /// Undeformed Bevy Y-up vertex normals.
    pub rest_normals: Vec<[f32; 3]>,
    /// Per-vertex wave amplitude scale in `[0.0, 1.0]` (`0.0` at mesh boundary edges, vertical
    /// waterfall vertices, and attenuated on small indoor pools/troughs).
    pub edge_damping: Vec<f32>,
    /// Indices of vertices with `edge_damping > 1e-4`, letting the CPU fallback skip pinned
    /// boundary/waterfall vertices in-place (#95).
    movable_indices: Vec<u32>,
    /// Whether the mesh currently holds displaced wave vertices/normals.
    pub displaced: bool,
    /// Elapsed simulation time of the last GPU mesh upload (`f64::NEG_INFINITY` when unuploaded).
    pub last_update_time: f64,
    /// Mesh-space rest bounds `(min, max)`.
    pub rest_bounds: (Vec3, Vec3),
}

impl VisualLabWaterWaves {
    /// Captures rest geometry and computes per-vertex shoreline/boundary & small-pool damping
    /// weights for a water batch. Returns `None` if the batch has no horizontal water triangles
    /// (e.g., a pure vertical/angled waterfall) or if all vertices are pinned
    /// (`edge_damping <= 1e-4`, such as unsubdivided water quads and tiny indoor troughs).
    #[must_use]
    pub fn from_geometry(
        positions: &[[f32; 3]],
        normals: &[[f32; 3]],
        indices: &[u32],
    ) -> Option<Self> {
        let count = positions.len();
        if count == 0 || normals.len() != count || indices.len() < 3 {
            return None;
        }

        // Quantize positions to 1/4 Quake unit so vertices split by UV/lightmap seams along an
        // interior shared edge are still recognized as shared.
        let mut q_map: HashMap<[i32; 3], usize> = HashMap::with_capacity(count);
        let mut vert_to_q: Vec<usize> = Vec::with_capacity(count);
        let mut q_positions: Vec<Vec3> = Vec::new();
        for p in positions {
            let v = Vec3::from_array(*p);
            let key = if v.is_finite() {
                [
                    (v.x * 4.0).round() as i32,
                    (v.y * 4.0).round() as i32,
                    (v.z * 4.0).round() as i32,
                ]
            } else {
                [0, 0, 0]
            };
            let qid = *q_map.entry(key).or_insert_with(|| {
                let id = q_positions.len();
                q_positions.push(if v.is_finite() { v } else { Vec3::ZERO });
                id
            });
            vert_to_q.push(qid);
        }

        // Collect horizontal water triangles and undirected quantized edge incidence counts.
        let mut horiz_edges: HashMap<(usize, usize), u32> = HashMap::new();
        let mut q_adj: Vec<Vec<(usize, f32)>> = vec![Vec::new(); q_positions.len()];
        let mut horiz_vert_mask = vec![false; count];
        let mut horiz_tri_count = 0usize;
        let mut horiz_min = Vec3::splat(f32::INFINITY);
        let mut horiz_max = Vec3::splat(f32::NEG_INFINITY);

        for tri in indices.as_chunks::<3>().0 {
            let (u0, u1, u2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
            if u0 >= count || u1 >= count || u2 >= count {
                continue;
            }
            let p0 = Vec3::from_array(positions[u0]);
            let p1 = Vec3::from_array(positions[u1]);
            let p2 = Vec3::from_array(positions[u2]);
            let n0 = Vec3::from_array(normals[u0]);
            let n1 = Vec3::from_array(normals[u1]);
            let n2 = Vec3::from_array(normals[u2]);
            if !p0.is_finite()
                || !p1.is_finite()
                || !p2.is_finite()
                || !is_horizontal_water_triangle(p0, p1, p2, n0, n1, n2)
            {
                continue;
            }
            horiz_tri_count += 1;
            for &u in &[u0, u1, u2] {
                if normals[u][1].abs() > WATER_HORIZONTAL_NORMAL_Y_MIN {
                    horiz_vert_mask[u] = true;
                }
                let p = Vec3::from_array(positions[u]);
                horiz_min = horiz_min.min(p);
                horiz_max = horiz_max.max(p);
            }
            let q = [vert_to_q[u0], vert_to_q[u1], vert_to_q[u2]];
            for &(a, b) in &[(q[0], q[1]), (q[1], q[2]), (q[2], q[0])] {
                if a == b {
                    continue;
                }
                let key = if a < b { (a, b) } else { (b, a) };
                *horiz_edges.entry(key).or_insert(0) += 1;
                let len = (q_positions[a] - q_positions[b]).xz().length();
                q_adj[a].push((b, len));
                q_adj[b].push((a, len));
            }
        }

        if horiz_tri_count == 0 {
            return None;
        }

        // Small indoor pool / trough attenuation based on horizontal extent.
        let extent_x = (horiz_max.x - horiz_min.x).max(0.0);
        let extent_z = (horiz_max.z - horiz_min.z).max(0.0);
        let min_extent = extent_x.min(extent_z);
        let pool_scale = smoothstep(48.0, 224.0, min_extent);

        // Multi-source Dijkstra over the horizontal mesh graph from every boundary edge vertex
        // (quantized edges with incidence == 1) to compute distance inward from shorelines/rims.
        let mut q_dist: Vec<u32> = vec![u32::MAX; q_positions.len()];
        let mut heap: BinaryHeap<Reverse<(u32, usize)>> = BinaryHeap::new();
        for (&(a, b), &inc) in &horiz_edges {
            if inc == 1 {
                for v in [a, b] {
                    if q_dist[v] != 0 {
                        q_dist[v] = 0;
                        heap.push(Reverse((0, v)));
                    }
                }
            }
        }
        while let Some(Reverse((d, u))) = heap.pop() {
            if d > q_dist[u] {
                continue;
            }
            for &(v, edge_len) in &q_adj[u] {
                let step = (edge_len * 16.0).round().clamp(1.0, 1_000_000.0) as u32;
                let nd = d.saturating_add(step);
                if nd < q_dist[v] {
                    q_dist[v] = nd;
                    heap.push(Reverse((nd, v)));
                }
            }
        }

        let mut edge_damping = Vec::with_capacity(count);
        for (i, &is_horiz) in horiz_vert_mask.iter().enumerate() {
            if !is_horiz || normals[i][1].abs() <= WATER_HORIZONTAL_NORMAL_Y_MIN {
                edge_damping.push(0.0);
                continue;
            }
            let d_fixed = q_dist[vert_to_q[i]];
            let shore_factor = if d_fixed == 0 {
                0.0
            } else if d_fixed == u32::MAX {
                1.0
            } else {
                let dist_units = (d_fixed as f32) / 16.0;
                smoothstep(0.0, SHORE_DAMP_DISTANCE, dist_units)
            };
            edge_damping.push((shore_factor * pool_scale).clamp(0.0, 1.0));
        }

        let movable_indices: Vec<u32> = edge_damping
            .iter()
            .enumerate()
            .filter_map(|(i, &d)| (d > 1e-4).then_some(i as u32))
            .collect();
        if movable_indices.is_empty() {
            return None;
        }

        let rest_bounds = positions
            .iter()
            .map(|p| Vec3::from_array(*p))
            .filter(|p| p.is_finite())
            .fold(None, |acc: Option<(Vec3, Vec3)>, p| {
                Some(acc.map_or((p, p), |(lo, hi)| (lo.min(p), hi.max(p))))
            })
            .unwrap_or((Vec3::ZERO, Vec3::ZERO));

        Some(Self {
            rest_positions: positions.to_vec(),
            rest_normals: normals.to_vec(),
            edge_damping,
            movable_indices,
            displaced: false,
            last_update_time: f64::NEG_INFINITY,
            rest_bounds,
        })
    }

    /// Inserts [`ATTRIBUTE_WATER_WAVE_DAMPING`] onto `mesh` so its surface waves run in the GPU
    /// vertex stage ([`Q3_WATER_WAVES_SHADER_HANDLE`]) with zero per-frame CPU uploads (#95).
    /// Returns `true` when the attribute was inserted.
    pub fn insert_gpu_damping_attribute(&self, mesh: &mut Mesh) -> bool {
        if mesh.count_vertices() != self.edge_damping.len() {
            return false;
        }
        mesh.insert_attribute(ATTRIBUTE_WATER_WAVE_DAMPING, self.edge_damping.clone());
        true
    }

    /// `true` if at least one vertex has non-negligible wave amplitude (`> 1e-4`).
    #[inline]
    #[must_use]
    pub fn has_movable_vertices(&self) -> bool {
        !self.rest_positions.is_empty()
            && self.rest_normals.len() == self.rest_positions.len()
            && self.edge_damping.len() == self.rest_positions.len()
            && !self.movable_indices.is_empty()
    }

    /// Conservative mesh-space bounds covering every displaced wave pose (insert alongside
    /// `NoAutoAabb`).
    #[must_use]
    pub fn padded_aabb(&self) -> Aabb {
        let pad = Vec3::splat(WATER_WAVES_MAX_OFFSET);
        Aabb::from_min_max(self.rest_bounds.0 - pad, self.rest_bounds.1 + pad)
    }

    /// Squared distance from `point` (mesh space) to the rest bounds.
    fn distance_squared_to(&self, point: Vec3) -> f32 {
        let (lo, hi) = self.rest_bounds;
        (point.clamp(lo, hi) - point).length_squared()
    }
}

/// Returns the minimum upload interval (seconds) for a visible water batch at squared camera
/// distance `min_eye_d2`. When Visual Lab `r_expSmoothAnimations` is enabled, the 60 Hz
/// near-field throttle is lifted (`0.0`) so 144–360+ Hz displays get continuous sub-frame waves,
/// while distant batches beyond [`WATER_WAVES_FAR_DISTANCE`] keep the 30 Hz budget.
#[inline]
#[must_use]
fn water_wave_update_interval(min_eye_d2: f32, smooth_animations: bool) -> f64 {
    let far_d2 = WATER_WAVES_FAR_DISTANCE * WATER_WAVES_FAR_DISTANCE;
    if min_eye_d2 > far_d2 {
        f64::from(WATER_WAVES_FAR_UPDATE_INTERVAL)
    } else if smooth_animations {
        0.0
    } else {
        f64::from(WATER_WAVES_NEAR_UPDATE_INTERVAL)
    }
}

/// Precomputes the 4 wrapped octave temporal phases (radians) once per frame in `f64` so the
/// per-vertex CPU fallback loop avoids 4 `f64::rem_euclid` calls per vertex (#95).
#[inline]
#[must_use]
fn precompute_wave_phases(time_sec: f64) -> [f32; 4] {
    let t = if time_sec.is_finite() { time_sec } else { 0.0 };
    std::array::from_fn(|i| {
        let speed = WATER_WAVE_OCTAVES[i].3;
        (f64::from(speed) * t).rem_euclid(std::f64::consts::TAU) as f32
    })
}

/// Evaluates the 4-octave Gerstner/sinusoidal wave displacement and synchronized analytical
/// surface normal using precomputed per-octave `time_phases`.
#[inline]
#[must_use]
fn evaluate_water_wave_with_phases(
    x: f32,
    z: f32,
    time_phases: &[f32; 4],
    damping: f32,
    rest_normal: Vec3,
) -> (Vec3, Vec3) {
    if !damping.is_finite() || damping <= 1e-4 || !x.is_finite() || !z.is_finite() {
        return (Vec3::ZERO, rest_normal);
    }
    let w = damping.clamp(0.0, 1.0);
    let mut dx = 0.0_f32;
    let mut dy = 0.0_f32;
    let mut dz = 0.0_f32;
    let mut dh_dx = 0.0_f32;
    let mut dh_dz = 0.0_f32;

    for (i, &(dir_x, dir_z, freq, _, amp, chop)) in WATER_WAVE_OCTAVES.iter().enumerate() {
        let kx = dir_x * freq;
        let kz = dir_z * freq;
        let phase = kx * x + kz * z + time_phases[i];
        let (s, c) = phase.sin_cos();
        let a = amp * w;
        dy += a * s;
        let h_shift = a * chop * c;
        dx += dir_x * h_shift;
        dz += dir_z * h_shift;
        dh_dx += a * kx * c;
        dh_dz += a * kz * c;
    }

    let up_sign = if rest_normal.y < 0.0 { -1.0 } else { 1.0 };
    let normal = (Vec3::new(-dh_dx, 1.0, -dh_dz) * up_sign).normalize_or(rest_normal);
    (Vec3::new(dx, dy, dz), normal)
}

/// Evaluates the multi-octave Gerstner/sinusoidal wave displacement and synchronized analytical
/// surface normal in Bevy Y-up space for a rest vertex at `(x, z)` at `time_sec`. Each octave's
/// temporal phase wraps modulo `TAU` in `f64` before `sin_cos` so long matches never suffer `f32`
/// wave drift.
#[inline]
#[must_use]
pub fn evaluate_water_wave(
    x: f32,
    z: f32,
    time_sec: f64,
    damping: f32,
    rest_normal: Vec3,
) -> (Vec3, Vec3) {
    let phases = precompute_wave_phases(time_sec);
    evaluate_water_wave_with_phases(x, z, &phases, damping, rest_normal)
}

/// CPU reference of `q3_water_wave_eval` in [`Q3_WATER_WAVES_SHADER_BODY`]: uses the same
/// hourly-wrapped whole-cycle frequencies ([`WATER_WAVE_GPU_CYCLES`]) as the GPU vertex shader
/// so shader parity and clock-wrap seamlessness can be unit-tested without a GPU (#95).
#[must_use]
pub fn evaluate_water_wave_gpu_reference(
    x: f32,
    z: f32,
    time_sec: f32,
    damping: f32,
    rest_normal: Vec3,
) -> (Vec3, Vec3) {
    let t = if time_sec.is_finite() { time_sec } else { 0.0 };
    let hour_frac = (t / 3600.0).fract();
    let tau = std::f32::consts::TAU;
    let phases: [f32; 4] =
        std::array::from_fn(|i| (hour_frac * WATER_WAVE_GPU_CYCLES_PER_HOUR[i]).fract() * tau);
    evaluate_water_wave_with_phases(x, z, &phases, damping, rest_normal)
}

/// Displaces visible, within-distance horizontal water meshes with smooth multi-octave surface
/// waves and synchronized analytical normals when Visual Lab `r_expWaterWaves` is active, and
/// restores exact rest geometry bit-for-bit when toggled off, `r_waterQuality 0`, or Classic.
///
/// Water meshes carrying [`ATTRIBUTE_WATER_WAVE_DAMPING`] are animated purely in the GPU vertex
/// stage ([`Q3_WATER_WAVES_SHADER_HANDLE`]) and never trigger CPU vertex work or `Assets<Mesh>`
/// mutations (#95).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_water_waves_system(
    mut commands: Commands,
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    mut meshes: ResMut<Assets<Mesh>>,
    cameras: Query<(&Camera, &GlobalTransform), With<Camera3d>>,
    mut query: Query<(
        Entity,
        &mut VisualLabWaterWaves,
        &Mesh3d,
        Option<&Visibility>,
        Option<&InheritedVisibility>,
        Option<&ViewVisibility>,
        Option<&GlobalTransform>,
    )>,
    mut eyes: Local<Vec<Vec3>>,
    mut pos_scratch: Local<Vec<[f32; 3]>>,
    mut normal_scratch: Local<Vec<[f32; 3]>>,
    mut was_active: Local<bool>,
) {
    if query.is_empty() {
        return;
    }
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    let active = eff.water_waves && settings.water_quality() > 0.05;
    if !active && !*was_active {
        return;
    }
    *was_active = active;
    let raw_t = crate::render::PresentationClock::resolve_elapsed_secs_f64(clock.as_deref(), &time);
    let t = if raw_t.is_finite() { raw_t } else { 0.0 };
    let wave_phases = precompute_wave_phases(t);

    eyes.clear();
    if active {
        eyes.extend(
            cameras
                .iter()
                .filter(|(cam, _)| cam.is_active)
                .map(|(_, tf)| tf.translation()),
        );
    }
    let max_d2 = WATER_WAVES_MAX_DISTANCE * WATER_WAVES_MAX_DISTANCE;

    for (entity, mut waves, mesh_handle, vis, inherited_vis, view_vis, global_tf) in &mut query {
        // Meshes carrying `ATTRIBUTE_WATER_WAVE_DAMPING` animate in the GPU vertex stage (#95).
        let gpu_animated = meshes
            .get(&mesh_handle.0)
            .is_some_and(|mesh| mesh.attribute(ATTRIBUTE_WATER_WAVE_DAMPING).is_some());
        if gpu_animated && !waves.displaced {
            continue;
        }

        if !active || gpu_animated {
            if waves.displaced {
                let needs_restore = meshes.get(&mesh_handle.0).is_some_and(|mesh| {
                    let pos_differs = matches!(
                        mesh.attribute(Mesh::ATTRIBUTE_POSITION),
                        Some(VertexAttributeValues::Float32x3(pos))
                            if pos.len() == waves.rest_positions.len()
                                && waves.movable_indices.iter().any(|&idx| {
                                    let i = idx as usize;
                                    pos[i] != waves.rest_positions[i]
                                })
                    );
                    let nrm_differs = matches!(
                        mesh.attribute(Mesh::ATTRIBUTE_NORMAL),
                        Some(VertexAttributeValues::Float32x3(nrm))
                            if nrm.len() == waves.rest_normals.len()
                                && waves.movable_indices.iter().any(|&idx| {
                                    let i = idx as usize;
                                    nrm[i] != waves.rest_normals[i]
                                })
                    );
                    pos_differs || nrm_differs
                });
                if needs_restore && let Some(mut mesh) = meshes.get_mut(&mesh_handle.0) {
                    if let Some(VertexAttributeValues::Float32x3(pos)) =
                        mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
                        && pos.len() == waves.rest_positions.len()
                    {
                        for &idx in &waves.movable_indices {
                            let i = idx as usize;
                            pos[i] = waves.rest_positions[i];
                        }
                    }
                    if let Some(VertexAttributeValues::Float32x3(nrm)) =
                        mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
                        && nrm.len() == waves.rest_normals.len()
                    {
                        for &idx in &waves.movable_indices {
                            let i = idx as usize;
                            nrm[i] = waves.rest_normals[i];
                        }
                    }
                }
                waves.displaced = false;
                waves.last_update_time = f64::NEG_INFINITY;
            }
            continue;
        }

        // Remove any 100%-pinned / invalid water wave component before touching `Assets<Mesh>`.
        if !waves.has_movable_vertices() {
            if !waves.displaced {
                commands.entity(entity).remove::<VisualLabWaterWaves>();
            }
            continue;
        }

        if matches!(vis, Some(Visibility::Hidden))
            || inherited_vis.is_some_and(|v| !v.get())
            || view_vis.is_some_and(|v| !v.get())
        {
            continue;
        }
        let min_eye_d2 = if eyes.is_empty() {
            0.0_f32
        } else {
            // Fast identity path for BSP world batches skips a 3x3 affine inverse per frame.
            let to_local = global_tf
                .filter(|tf| **tf != GlobalTransform::IDENTITY)
                .map(|tf| tf.affine().inverse());
            let nearest = eyes
                .iter()
                .map(|&eye| {
                    let local = to_local.map_or(eye, |inv| inv.transform_point3(eye));
                    waves.distance_squared_to(local)
                })
                .fold(f32::INFINITY, f32::min);
            if nearest > max_d2 {
                continue;
            }
            nearest
        };
        let update_interval = water_wave_update_interval(min_eye_d2, eff.smooth_animations);
        if waves.displaced
            && (t == waves.last_update_time || (t - waves.last_update_time).abs() < update_interval)
        {
            continue;
        }

        // Validate attributes read-only and evaluate only movable vertices before `get_mut` so
        // `AssetEvent::Modified` is never emitted redundantly and pinned vertices are skipped.
        let count = waves.rest_positions.len();
        let movable_count = waves.movable_indices.len();
        let max_delta_sq = {
            let Some(mesh) = meshes.get(&mesh_handle.0) else {
                continue;
            };
            let Some(VertexAttributeValues::Float32x3(cur_pos)) =
                mesh.attribute(Mesh::ATTRIBUTE_POSITION)
            else {
                continue;
            };
            if cur_pos.len() != count {
                continue;
            }
            pos_scratch.clear();
            pos_scratch.reserve(movable_count);
            normal_scratch.clear();
            normal_scratch.reserve(movable_count);
            let mut max_d_sq = 0.0_f32;
            for &idx in &waves.movable_indices {
                let i = idx as usize;
                let rest_p = waves.rest_positions[i];
                let damp = waves.edge_damping[i];
                let rest_n = Vec3::from_array(waves.rest_normals[i]);
                let (disp, nrm) = evaluate_water_wave_with_phases(
                    rest_p[0],
                    rest_p[2],
                    &wave_phases,
                    damp,
                    rest_n,
                );
                let next_p = (Vec3::from_array(rest_p) + disp).to_array();
                let d_sq = Vec3::from_array(next_p).distance_squared(Vec3::from_array(cur_pos[i]));
                max_d_sq = max_d_sq.max(d_sq);
                pos_scratch.push(next_p);
                normal_scratch.push(nrm.to_array());
            }
            max_d_sq
        };

        if max_delta_sq <= WATER_WAVES_MIN_DELTA_SQ {
            waves.last_update_time = t;
            continue;
        }

        if let Some(mut mesh) = meshes.get_mut(&mesh_handle.0) {
            let mut wrote_positions = false;
            if let Some(VertexAttributeValues::Float32x3(pos)) =
                mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
                && pos.len() == count
            {
                for (&idx, &next_p) in waves.movable_indices.iter().zip(pos_scratch.iter()) {
                    pos[idx as usize] = next_p;
                }
                wrote_positions = true;
            }
            if wrote_positions {
                if let Some(VertexAttributeValues::Float32x3(nrm)) =
                    mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
                    && nrm.len() == count
                {
                    for (&idx, &next_n) in waves.movable_indices.iter().zip(normal_scratch.iter()) {
                        nrm[idx as usize] = next_n;
                    }
                }
                waves.displaced = true;
                waves.last_update_time = t;
            }
        }
    }
}

#[cfg(test)]
mod gpu_perf_tests {
    use bevy::asset::{AssetPlugin, RenderAssetUsages};
    use bevy::mesh::{Indices, MeshVertexBufferLayouts, PrimitiveTopology};

    use super::*;
    use crate::render::material::Q3_ENHANCED_SHADER_SOURCE;
    use crate::render::presets::VisualPreset;

    #[test]
    fn water_waves_gpu_shader_composes_and_extracts_damping_attribute() {
        let composed = water_waves_shader_source(Q3_ENHANCED_SHADER_SOURCE)
            .expect("water waves vertex shader must splice Q3 material structs");
        assert!(composed.contains("struct Q3EnhancedUniform {"));
        assert!(composed.contains("fn q3_water_wave_eval("));
        assert!(composed.contains("Q3_EXP_WATER_WAVES"));
        assert!(composed.contains("@location(8) wave_damping: f32"));

        let mut layouts = MeshVertexBufferLayouts::default();
        let plain = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0_f32; 3]; 3]);
        let plain_layout = plain.get_mesh_vertex_buffer_layout(&mut layouts);
        assert!(water_waves_vertex_attribute(&plain_layout).is_none());

        let with_damping =
            plain.with_inserted_attribute(ATTRIBUTE_WATER_WAVE_DAMPING, vec![0.5; 3]);
        let damp_layout = with_damping.get_mesh_vertex_buffer_layout(&mut layouts);
        let attr =
            water_waves_vertex_attribute(&damp_layout).expect("damping vertex attribute entry");
        assert_eq!(attr.shader_location, WATER_WAVE_DAMPING_SHADER_LOCATION);
        assert_eq!(attr.format, VertexFormat::Float32);
    }

    #[test]
    fn water_waves_gpu_reference_preserves_edge_damping_bounds_and_cpu_parity() {
        // Pinned shoreline (`damping == 0.0`) has zero displacement and exact rest normal.
        let (pin_disp, pin_nrm) =
            evaluate_water_wave_gpu_reference(128.0, 256.0, 12.5, 0.0, Vec3::Y);
        assert_eq!(pin_disp, Vec3::ZERO);
        assert_eq!(pin_nrm, Vec3::Y);

        // Open ocean displacement matches CPU Gerstner math closely and stays within padded bounds.
        let (cpu_disp, cpu_nrm) = evaluate_water_wave(128.0, -64.0, 1.25, 1.0, Vec3::Y);
        let (gpu_disp, gpu_nrm) =
            evaluate_water_wave_gpu_reference(128.0, -64.0, 1.25, 1.0, Vec3::Y);
        assert!(
            (cpu_disp - gpu_disp).length() < 0.02,
            "CPU/GPU displacement parity drifted: cpu={cpu_disp:?}, gpu={gpu_disp:?}"
        );
        assert!(
            cpu_nrm.dot(gpu_nrm) > 0.9999,
            "CPU/GPU normal parity drifted: cpu={cpu_nrm:?}, gpu={gpu_nrm:?}"
        );
        assert!(gpu_disp.abs().max_element() < WATER_WAVES_MAX_OFFSET);

        // Seamless across Bevy's 3600-second `globals.time` clock wrap.
        let (d_start, n_start) = evaluate_water_wave_gpu_reference(64.0, 96.0, 0.0, 0.8, Vec3::Y);
        let (d_wrap, n_wrap) = evaluate_water_wave_gpu_reference(64.0, 96.0, 3600.0, 0.8, Vec3::Y);
        assert!((d_start - d_wrap).length() < 1e-4);
        assert!(n_start.dot(n_wrap) > 0.99999);
    }

    #[test]
    fn gpu_damping_attribute_skips_cpu_mesh_uploads_in_update_system() {
        use bevy::ecs::message::MessageReader;

        #[derive(Resource, Default)]
        struct GpuWaterMeshModCount(usize);

        fn count_mods(
            mut events: MessageReader<AssetEvent<Mesh>>,
            mut count: ResMut<GpuWaterMeshModCount>,
        ) {
            count.0 += events
                .read()
                .filter(|e| matches!(e, AssetEvent::Modified { .. }))
                .count();
        }

        let mut p = vec![
            [0.0_f32, 0.0, 0.0],
            [512.0, 0.0, 0.0],
            [512.0, 0.0, 512.0],
            [0.0, 0.0, 512.0],
        ];
        let mut n = vec![[0.0_f32, 1.0, 0.0]; 4];
        let mut uv0 = vec![[0.0_f32, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        let mut uv1 = uv0.clone();
        let mut c = vec![[1.0_f32; 4]; 4];
        let mut t = vec![[0.0_f32; 4]; 4];
        let mut idx = vec![0u32, 2, 1, 0, 3, 2];
        let mut budget = MAX_ADAPTIVE_WATER_VERTICES;
        subdivide_horizontal_water_mesh(
            &mut WaterSubdivGeometry {
                positions: &mut p,
                normals: &mut n,
                uv0s: &mut uv0,
                uv1s: &mut uv1,
                colors: &mut c,
                tangents: &mut t,
                indices: &mut idx,
            },
            1,
            &mut budget,
        );
        let waves = VisualLabWaterWaves::from_geometry(&p, &n, &idx).expect("ocean waves");
        let rest_pos = waves.rest_positions.clone();
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, p)
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, n);
        mesh.insert_indices(Indices::U32(idx));
        assert!(waves.insert_gpu_damping_attribute(&mut mesh));

        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<Mesh>()
            .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
            .init_resource::<LoadedMapAssets>()
            .insert_resource(VisualLabConfig {
                enabled: true,
                water_waves: true,
                smooth_animations: true,
                ..Default::default()
            })
            .init_resource::<GpuWaterMeshModCount>()
            .add_systems(Update, update_water_waves_system)
            .add_systems(Last, count_mods);

        let handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
        app.world_mut().spawn((waves, Mesh3d(handle.clone())));

        for _ in 0..4 {
            app.world_mut()
                .resource_mut::<Time>()
                .advance_by(std::time::Duration::from_millis(100));
            app.update();
        }
        assert_eq!(
            app.world().resource::<GpuWaterMeshModCount>().0,
            0,
            "GPU-attributed water mesh must never trigger CPU Mesh re-uploads"
        );
        let VertexAttributeValues::Float32x3(cur_pos) = app
            .world()
            .resource::<Assets<Mesh>>()
            .get(&handle)
            .unwrap()
            .attribute(Mesh::ATTRIBUTE_POSITION)
            .unwrap()
        else {
            panic!("expected Float32x3");
        };
        assert_eq!(cur_pos, &rest_pos);
    }
}
