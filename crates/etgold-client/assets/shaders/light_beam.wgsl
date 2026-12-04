// ETGold volumetric light beam (Bevy 0.20 WESL mesh fragment shader; CPU side:
// `render/light_beams.rs`).
//
// Drawn on a hull around a truncated cone of light (a lighthouse / searchlight shaft). Each
// fragment intersects its view ray with the cone analytically and integrates the in-scattered
// light along the segment inside it:
//   - a soft round cross-section (no hard walls),
//   - inverse-square spreading as the cone widens, fading out toward the tip,
//   - forward (Mie) scattering, so the shaft flares up as it sweeps toward the viewer.
// The result is additive HDR radiance, attenuated by the map's global fog like ET's additive
// stages (toward black, added over the fogged backdrop in display space).

import bevy_pbr::render::{
    forward_io::VertexOutput,
    mesh_functions,
    mesh_view_bindings::view,
};
@if(TONEMAP_IN_SHADER) import bevy_core_pipeline::tonemapping::tone_mapping;

struct LightBeamUniform {
    // xyz = mesh-local centre of the lamp end, w = length
    origin: vec4<f32>,
    // xyz = unit mesh-local direction of the light
    axis: vec4<f32>,
    // x = lamp-end radius, y = radius slope, z = strength, w = peak radiance
    shape: vec4<f32>,
    // rgb = linear lamp tint
    color: vec4<f32>,
    // fallback global fog opacity (x = lamp end, y = tip) when MeshTag is unavailable
    fog: vec4<f32>,
    // rgb = display-space global fog colour
    fog_color: vec4<f32>,
};

@group(constants::MATERIAL_BIND_GROUP) @binding(0)
var<uniform> beam: LightBeamUniform;

const BEAM_STEPS: i32 = 24;
// Henyey-Greenstein asymmetry of the haze and how much of the scattering follows it.
const BEAM_MIE_G: f32 = 0.55;
const BEAM_MIE_MIX: f32 = 0.6;
const BEAM_MIE_MAX: f32 = 8.0;

fn beam_srgb_encode(c: vec3<f32>) -> vec3<f32> {
    let x = max(c, vec3<f32>(0.0));
    let hi = 1.055 * pow(x, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055);
    return select(hi, x * 12.92, x <= vec3<f32>(0.0031308));
}

fn beam_srgb_decode(c: vec3<f32>) -> vec3<f32> {
    let x = max(c, vec3<f32>(0.0));
    let hi = pow((x + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    return select(hi, x / 12.92, x <= vec3<f32>(0.04045));
}

fn beam_hg(cos_theta: f32) -> f32 {
    let g = BEAM_MIE_G;
    let d = max(1.0 + g * g - 2.0 * g * cos_theta, 1e-4);
    return (1.0 - g * g) / (d * sqrt(d));
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    let none = vec4<f32>(0.0, 0.0, 0.0, 0.0);
    let eye = view.world_position;
    let to_frag = in.world_position.xyz - eye;
    let frag_dist = length(to_frag);
    if frag_dist < 1e-4 {
        return none;
    }
    let dir = to_frag / frag_dist;

    var origin_world = beam.origin.xyz;
    var axis = beam.axis.xyz;
    var len = max(beam.origin.w, 1e-3);
    var r0 = max(beam.shape.x, 1e-3);
    let slope = max(beam.shape.y, 0.0);
    var fog_endpoints = beam.fog.xy;
@if(VERTEX_OUTPUT_INSTANCE_INDEX) {
    let world_from_local = mesh_functions::get_world_from_local(in.instance_index);
    origin_world = mesh_functions::mesh_position_local_to_world(
        world_from_local,
        vec4<f32>(beam.origin.xyz, 1.0),
    ).xyz;
    let axis_world = (world_from_local * vec4<f32>(beam.axis.xyz, 0.0)).xyz;
    let axis_len = length(axis_world);
    if axis_len > 1e-6 {
        axis = axis_world / axis_len;
        len = max(beam.origin.w * axis_len, 1e-3);
        r0 = max(beam.shape.x * axis_len, 1e-3);
    }
    let fog_tag = mesh_functions::get_tag(in.instance_index);
    fog_endpoints = vec2<f32>(
        f32(fog_tag & 0xFFFFu) / 65535.0,
        f32((fog_tag >> 16u) & 0xFFFFu) / 65535.0,
    );
}

    // Ray p(s) = w + dir * s relative to the lamp end; t = distance along the axis.
    let w = eye - origin_world;
    let tw = dot(w, axis);
    let du = dot(dir, axis);

    // The slab between the two end caps.
    var s_lo = 0.0;
    var s_hi = 1.0e9;
    if abs(du) > 1e-5 {
        let sa = -tw / du;
        let sb = (len - tw) / du;
        s_lo = max(s_lo, min(sa, sb));
        s_hi = min(s_hi, max(sa, sb));
    } else if tw < 0.0 || tw > len {
        return none;
    }

    // Inside the cone: |p|^2 - t^2 <= (r0 + slope * t)^2, a quadratic qa s^2 + 2 qb s + qc <= 0.
    let kk = 1.0 + slope * slope;
    let rw = r0 + slope * tw;
    let qa = 1.0 - kk * du * du;
    let qb = dot(w, dir) - kk * tw * du - slope * r0 * du;
    let qc = dot(w, w) - tw * tw - rw * rw;
    if abs(qa) < 1e-6 {
        if abs(qb) < 1e-9 {
            if qc > 0.0 {
                return none;
            }
        } else {
            let s = -qc / (2.0 * qb);
            if qb > 0.0 {
                s_hi = min(s_hi, s);
            } else {
                s_lo = max(s_lo, s);
            }
        }
    } else {
        let disc = qb * qb - qa * qc;
        if disc <= 0.0 {
            if qa > 0.0 {
                return none;
            }
        } else {
            let sq = sqrt(disc);
            let s1 = (-qb - sq) / qa;
            let s2 = (-qb + sq) / qa;
            let lo = min(s1, s2);
            let hi = max(s1, s2);
            if qa > 0.0 {
                s_lo = max(s_lo, lo);
                s_hi = min(s_hi, hi);
            } else if min(s_hi, lo) > s_lo {
                // Steeper than the cone: inside is s <= lo or s >= hi. The truncated cone is
                // convex, so only one of the two pieces can meet the slab.
                s_hi = min(s_hi, lo);
            } else {
                s_lo = max(s_lo, hi);
            }
        }
    }
    if s_hi <= s_lo {
        return none;
    }

    // March the segment inside the cone.
    let ds = (s_hi - s_lo) / f32(BEAM_STEPS);
    var acc = 0.0;
    for (var i = 0; i < BEAM_STEPS; i = i + 1) {
        let s = s_lo + (f32(i) + 0.5) * ds;
        let p = w + dir * s;
        let t = dot(p, axis);
        let r = r0 + slope * t;
        let x2 = clamp(max(dot(p, p) - t * t, 0.0) / (r * r), 0.0, 1.0);
        // Soft-edged round profile, energy spread over the widening cross-section, and a fade
        // toward the tip so the shaft dissolves instead of ending in a cap.
        let radial = (1.0 - x2) * (1.0 - x2);
        let spread = (r0 / r) * (r0 / r);
        let tail = 1.0 - smoothstep(0.55, 1.0, t / len);
        acc += radial * spread * tail;
    }
    acc *= ds / r0;

    // Light travels along the axis; `-dir` points from the haze back to the eye.
    let mie = min(beam_hg(dot(axis, -dir)) / beam_hg(0.0), BEAM_MIE_MAX);
    let phase = mix(1.0, mie, BEAM_MIE_MIX);
    let optical = beam.shape.z * acc * phase;
    var radiance = beam.color.rgb * beam.shape.w * (1.0 - exp(-optical));

    // Global fog between the eye and the shaft (opacity interpolated along the beam).
    let s_mid = 0.5 * (s_lo + s_hi);
    let t_mid = clamp(dot(w + dir * s_mid, axis) / len, 0.0, 1.0);
    let fog_alpha = clamp(mix(fog_endpoints.x, fog_endpoints.y, t_mid), 0.0, 1.0);
    if fog_alpha > 0.0 {
        let lit_g = beam_srgb_encode(radiance) * (1.0 - fog_alpha);
        let behind_g = beam.fog_color.rgb * fog_alpha;
        radiance = max(
            beam_srgb_decode(behind_g + lit_g) - beam_srgb_decode(behind_g),
            vec3<f32>(0.0),
        );
    }

    // `AlphaMode::Add` blends premultiplied: zero alpha leaves the framebuffer fully visible.
    var color = vec4<f32>(radiance, 0.0);
@if(TONEMAP_IN_SHADER) {
    color = vec4<f32>(tone_mapping(vec4<f32>(color.rgb, 1.0), view.color_grading).rgb, 0.0);
}
    return color;
}
