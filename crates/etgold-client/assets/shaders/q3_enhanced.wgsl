// ETGold Q3EnhancedMaterial fragment shader (Bevy 0.20 WESL/WGSL extension over StandardMaterial).
//
// Provides:
// - Quake 3 / W:ET `tcMod` UV animation (scale, rotate, scroll, sinusoidal turbulence)
// - Wave RGB / emissive pulse modulation
// - Animated dual-normal reflective Fresnel water (`is_water`)
// - Subtle glass Fresnel grazing reflection (`is_glass`)
// - Hybrid lightmap exposure control integrated with Bevy PBR lighting & CSM shadows

import bevy_pbr::{
    render::{
        pbr_types,
        pbr_functions::alpha_discard,
        pbr_fragment::pbr_input_from_standard_material,
    },
    decal::clustered::apply_decals,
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

struct Q3EnhancedUniform {
    // x = scroll_u, y = scroll_v, z = rotate_rad_per_sec, w = turb_amplitude
    tc_mod_a: vec4<f32>,
    // x = turb_freq, y = turb_phase, z = scale_u, w = scale_v
    tc_mod_b: vec4<f32>,
    // x = wave_base, y = wave_amp, z = wave_phase, w = wave_freq
    wave_params: vec4<f32>,
    // xyz = water tint, w = fresnel strength
    water_tint: vec4<f32>,
    // x = time_sec, y = lightmap_scale, z = water_quality (0..1), w = emissive_boost
    runtime: vec4<f32>,
    flags: u32,
    sort_key: f32,
    _pad0: f32,
    _pad1: f32,
};

const Q3_FLAG_IS_WATER: u32     = 1u << 0u;
const Q3_FLAG_IS_GLASS: u32     = 1u << 1u;
const Q3_FLAG_IS_EMISSIVE: u32  = 1u << 2u;
const Q3_FLAG_HAS_WAVE_RGB: u32 = 1u << 3u;
const Q3_FLAG_HAS_TC_TURB: u32  = 1u << 4u;
const Q3_FLAG_HAS_LIGHTMAP: u32 = 1u << 5u;

const TAU: f32 = 6.28318530718;

@group(constants::MATERIAL_BIND_GROUP) @binding(100)
var<uniform> q3: Q3EnhancedUniform;

fn apply_q3_tcmod(uv_in: vec2<f32>, time_sec: f32) -> vec2<f32> {
    var uv = uv_in * q3.tc_mod_b.zw;

    // Rotation around texture center (0.5, 0.5).
    let rot_speed = q3.tc_mod_a.z;
    if abs(rot_speed) > 1e-6 {
        let angle = rot_speed * time_sec;
        let c = cos(angle);
        let s = sin(angle);
        let centered = uv - vec2<f32>(0.5, 0.5);
        uv = vec2<f32>(
            centered.x * c - centered.y * s,
            centered.x * s + centered.y * c,
        ) + vec2<f32>(0.5, 0.5);
    }

    // Linear scrolling (`tcMod scroll s t`).
    uv += q3.tc_mod_a.xy * time_sec;

    // Sinusoidal turbulence (`tcMod turb base amp phase freq`).
    if (q3.flags & Q3_FLAG_HAS_TC_TURB) != 0u {
        let amp = q3.tc_mod_a.w;
        let freq = q3.tc_mod_b.x;
        let phase = q3.tc_mod_b.y;
        let now = (phase + time_sec * freq) * TAU;
        uv.x += sin((uv.y * 2.0) * TAU + now) * amp;
        uv.y += sin((uv.x * 2.0) * TAU + now * 1.13) * amp;
    }

    return uv;
}

// Analytical dual-octave procedural water normal perturbation in world space.
fn sample_water_ripple_offset(world_xz: vec2<f32>, time_sec: f32, quality: f32) -> vec2<f32> {
    let p1 = world_xz * 0.032 + vec2<f32>(time_sec * 0.65, time_sec * 0.42);
    let dx1 = cos(p1.x * 1.7 + p1.y * 0.9) * 0.055 + cos(p1.x * 2.9 - p1.y * 2.1) * 0.030;
    let dz1 = sin(p1.y * 1.9 - p1.x * 0.8) * 0.055 + sin(p1.y * 3.1 + p1.x * 1.7) * 0.030;

    if quality < 0.75 {
        return vec2<f32>(dx1, dz1) * quality;
    }

    // Second counter-scrolling octave for Ultra water quality.
    let p2 = world_xz * 0.068 + vec2<f32>(-time_sec * 0.92, time_sec * 0.71);
    let dx2 = cos(p2.x * 2.3 - p2.y * 1.6) * 0.038;
    let dz2 = sin(p2.y * 2.5 + p2.x * 1.4) * 0.038;

    return vec2<f32>(dx1 + dx2, dz1 + dz2);
}

@fragment
fn fragment(
    vertex_output: VertexOutput,
    @builtin(front_facing) is_front: bool,
) -> FragmentOutput {
    var in = vertex_output;
    let time_sec = q3.runtime.x;

@if(VERTEX_UVS_A) {
    in.uv = apply_q3_tcmod(in.uv, time_sec);
}

    var pbr_input = pbr_input_from_standard_material(in, is_front);

    // Scale baked lightmap contribution according to active visual preset.
    pbr_input.lightmap_light *= q3.runtime.y;

    // Optional Q3 waveform color/emissive modulation (`rgbGen wave ...`).
    if (q3.flags & Q3_FLAG_HAS_WAVE_RGB) != 0u {
        let wave_t = (q3.wave_params.z + time_sec * q3.wave_params.w) * TAU;
        let wave_val = clamp(q3.wave_params.x + q3.wave_params.y * sin(wave_t), 0.05, 4.0);
        pbr_input.material.base_color = vec4<f32>(
            pbr_input.material.base_color.rgb * wave_val,
            pbr_input.material.base_color.a,
        );
        if (q3.flags & Q3_FLAG_IS_EMISSIVE) != 0u {
            pbr_input.material.emissive = vec4<f32>(
                pbr_input.material.emissive.rgb * wave_val * q3.runtime.w,
                pbr_input.material.emissive.a,
            );
        }
    }

    // Animated dual-normal reflective Fresnel water (`surfaceparm water`).
    if (q3.flags & Q3_FLAG_IS_WATER) != 0u {
        let water_quality = q3.runtime.z;
        if water_quality > 0.05 {
            let ripple = sample_water_ripple_offset(in.world_position.xz, time_sec, water_quality);
            let perturbed = normalize(vec3<f32>(
                pbr_input.N.x + ripple.x,
                max(pbr_input.N.y, 0.35),
                pbr_input.N.z + ripple.y,
            ));
            pbr_input.N = perturbed;

            let n_dot_v = clamp(dot(pbr_input.N, pbr_input.V), 0.0, 1.0);
            let fresnel = pow(1.0 - n_dot_v, 5.0) * q3.water_tint.w;
            let sky_reflect = vec3<f32>(0.55, 0.72, 0.88);
            let tinted = mix(pbr_input.material.base_color.rgb * q3.water_tint.rgb, sky_reflect, fresnel * 0.65);
            let water_alpha = clamp(max(pbr_input.material.base_color.a, 0.58) + fresnel * 0.35, 0.0, 0.96);

            pbr_input.material.base_color = vec4<f32>(tinted, water_alpha);
            pbr_input.material.perceptual_roughness = mix(0.16, 0.06, water_quality);
            pbr_input.material.reflectance = vec3<f32>(clamp(0.55 + fresnel * 0.4, 0.0, 1.0));
        }
    } else if (q3.flags & Q3_FLAG_IS_GLASS) != 0u {
        let n_dot_v = clamp(dot(pbr_input.N, pbr_input.V), 0.0, 1.0);
        let fresnel = pow(1.0 - n_dot_v, 4.0);
        pbr_input.material.base_color.a = clamp(pbr_input.material.base_color.a + fresnel * 0.30, 0.0, 1.0);
        pbr_input.material.reflectance = vec3<f32>(clamp(0.70 + fresnel * 0.25, 0.0, 1.0));
    }

    // Alpha mask discard matching Bevy 0.20 `pbr.wesl`.
    pbr_input.material.base_color = alpha_discard(
        pbr_input.material.flags,
        pbr_input.material.alpha_cutoff,
        pbr_input.material.base_color,
    );

    apply_decals(&pbr_input);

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
