use bevy::asset::uuid_handle;
use bevy::mesh::{MeshVertexAttribute, MeshVertexBufferLayoutRef, VertexFormat};
use bevy::prelude::*;
use bevy::render::render_resource::VertexAttribute;

use crate::render::visual_lab::foliage_sway_shader_source_with_body;

/// Per-vertex shoreline/basin wave amplitude damping in `[0.0, 1.0]` (`0.0` = pinned boundary or
/// vertical waterfall, `1.0` = open ocean). Its presence on a water mesh selects the GPU
/// water-wave vertex stage ([`Q3_WATER_WAVES_SHADER_HANDLE`]), avoiding per-frame CPU vertex
/// re-uploads.
pub const ATTRIBUTE_WATER_WAVE_DAMPING: MeshVertexAttribute = MeshVertexAttribute::new(
    "Vertex_Q3WaterWaveDamping",
    0x4554_476f_6c64_5757,
    VertexFormat::Float32,
);

/// Vertex input location of [`ATTRIBUTE_WATER_WAVE_DAMPING`] in [`Q3_WATER_WAVES_SHADER_BODY`]
/// (Bevy's built-in mesh vertex inputs occupy locations `0..=7`).
pub(super) const WATER_WAVE_DAMPING_SHADER_LOCATION: u32 = 8;

/// Stable UUID handle for the GPU water-wave vertex shader.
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
/// lands on an exact integer cycle with zero `f32` `fract()` discontinuity.
const WATER_WAVE_GPU_CYCLES_PER_HOUR: [f32; 4] = [831.0, 1117.0, 1461.0, 1805.0];

/// Conservative per-axis displacement bound (Quake units) used to pad water wave batch bounds
/// (inserted alongside `NoAutoAabb`).
pub(super) const WATER_WAVES_MAX_OFFSET: f32 = 5.0;

/// Embedded WESL vertex stage for GPU-animated Visual Lab water waves (`Q3EnhancedMaterial` meshes
/// carrying [`ATTRIBUTE_WATER_WAVE_DAMPING`]). Mirrors `q3_foliage_sway.wgsl`: splices
/// `q3_enhanced.wgsl`'s material structs at `//#Q3_MATERIAL_STRUCTS`, evaluates the 4-octave
/// analytic Gerstner displacement + analytical surface normal from `globals.time`, and pins
/// boundaries / disables instantaneously when `Q3_EXP_WATER_WAVES` is cleared.
pub const Q3_WATER_WAVES_SHADER_BODY: &str = r#"
// ETGold Visual Lab GPU water surface waves: vertex stage for `Q3EnhancedMaterial`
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
/// both vertex and fragment stages stay layout-identical.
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
/// `layout`, or `None` when the mesh does not carry GPU water-wave damping weights.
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

/// Precomputes the 4 wrapped octave temporal phases (radians) once per frame in `f64` so the
/// per-vertex CPU fallback loop avoids 4 `f64::rem_euclid` calls per vertex.
#[inline]
#[must_use]
pub(super) fn precompute_wave_phases(time_sec: f64) -> [f32; 4] {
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
pub(super) fn evaluate_water_wave_with_phases(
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
/// hourly-wrapped whole-cycle frequencies as the GPU vertex shader so shader parity and
/// clock-wrap seamlessness can be unit-tested without a GPU.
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
