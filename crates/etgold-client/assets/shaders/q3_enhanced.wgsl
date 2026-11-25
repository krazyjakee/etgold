// ETGold Q3EnhancedMaterial fragment shader (Bevy 0.20 WESL/WGSL extension over StandardMaterial).
//
// Provides:
// - Quake 3 / W:ET `tcMod` UV animation (scale, rotate, scroll, sinusoidal turbulence)
// - Wave RGB / emissive pulse modulation
// - Animated dual-normal reflective Fresnel water (`is_water`)
// - Subtle glass Fresnel grazing reflection (`is_glass`)
// - Hybrid lightmap exposure control integrated with Bevy PBR lighting & CSM shadows
// - N-stage Q3/W:ET compositing: up to 3 extra stage layers blended with their own
//   `blendFunc` (CPU reference: `etgold_shader::eval::composite_stages`), per-stage
//   `rgbGen`/`alphaGen` (vertex terms here, const/wave terms CPU-evaluated), `tcGen environment`
// - Baked vertex lighting for vertex-lit (`LIGHTMAP_BY_VERTEX` / `rgbGen vertex`) surfaces

import bevy_pbr::{
    render::{
        pbr_types,
        pbr_functions::alpha_discard,
        pbr_fragment::pbr_input_from_standard_material,
        mesh_view_bindings::{view, globals},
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
    // CPU-evaluated base stage rgbGen (rgb) / alphaGen (a) multiplier
    base_color_mod: vec4<f32>,
    // x = ET unit light scale (lightmap exposure), y = active layer count
    light_params: vec4<f32>,
    // distanceCull: x = outer, y = 1 / (outer - inner), z = alpha threshold
    fade_params: vec4<f32>,
    layers: array<Q3StageLayer, 3>,
};

struct Q3StageLayer {
    // x = src blend factor, y = dst blend factor, z = Q3_LAYER_* flags, w = tcGen source
    modes: vec4<u32>,
    // CPU-evaluated rgbGen (rgb) / alphaGen (a) multiplier
    color: vec4<f32>,
    // static affine tcMod: u' = x*u + y*v, v' = z*u + w*v
    tc_matrix: vec4<f32>,
    // xy = static translation, zw = scroll speed
    tc_offset: vec4<f32>,
    // x = rotate rad/s, y = turb amplitude, z = turb frequency, w = turb phase
    tc_anim: vec4<f32>,
};

const Q3_FLAG_IS_WATER: u32     = 1u << 0u;
const Q3_FLAG_IS_GLASS: u32     = 1u << 1u;
const Q3_FLAG_IS_EMISSIVE: u32  = 1u << 2u;
const Q3_FLAG_HAS_WAVE_RGB: u32 = 1u << 3u;
const Q3_FLAG_HAS_TC_TURB: u32  = 1u << 4u;
const Q3_FLAG_HAS_LIGHTMAP: u32 = 1u << 5u;
const Q3_FLAG_VERTEX_LIGHT: u32 = 1u << 6u;
const Q3_FLAG_VERTEX_TINT: u32 = 1u << 7u;
const Q3_FLAG_BASE_ALPHA_VERTEX: u32 = 1u << 8u;
const Q3_FLAG_BASE_TCGEN_ENV: u32 = 1u << 9u;
const Q3_FLAG_FULLBRIGHT: u32 = 1u << 10u;
const Q3_FLAG_BASE_ALPHA_ONE_MINUS_VERTEX: u32 = 1u << 11u;
const Q3_FLAG_DISTANCE_CULL: u32 = 1u << 12u;
const Q3_FLAG_BASE_INVERT_FILTER: u32 = 1u << 13u;
const Q3_FLAG_BASE_OPAQUE_ALPHA: u32 = 1u << 14u;
const Q3_FLAG_ET_GAMMA_LIGHT: u32 = 1u << 15u;
const Q3_FLAG_BAKED_LIGHT: u32 = 1u << 16u;
const Q3_FLAG_NEEDS_ENV_UV: u32 = 1u << 17u;

const Q3_LAYER_ACTIVE: u32 = 1u << 0u;
const Q3_LAYER_RGB_VERTEX: u32 = 1u << 1u;
const Q3_LAYER_ALPHA_VERTEX: u32 = 1u << 2u;
const Q3_LAYER_ALPHA_ONE_MINUS_VERTEX: u32 = 1u << 3u;
const Q3_LAYER_POST_LIGHT: u32 = 1u << 4u;

const Q3_TCGEN_LIGHTMAP: u32 = 1u;
const Q3_TCGEN_ENVIRONMENT: u32 = 2u;

const TAU: f32 = 6.28318530718;

@group(constants::MATERIAL_BIND_GROUP) @binding(100)
var<uniform> q3: Q3EnhancedUniform;
@group(constants::MATERIAL_BIND_GROUP) @binding(101)
var q3_layer0_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(102)
var q3_layer0_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(103)
var q3_layer1_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(104)
var q3_layer1_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(105)
var q3_layer2_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(106)
var q3_layer2_sampler: sampler;

// Bevy Y-up -> id Tech 3 Z-up (inverse of `et_to_bevy_pos`: (x, y, z) -> (x, z, -y)).
fn q3_bevy_to_et(v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(v.x, -v.z, v.y);
}

// ET:Legacy `RB_CalcEnvironmentTexCoords` for world surfaces
// (CPU reference: `etgold_shader::eval::environment_tex_coord`).
fn q3_environment_uv(world_position: vec3<f32>, world_normal: vec3<f32>) -> vec2<f32> {
    let p = q3_bevy_to_et(world_position);
    let n = normalize(q3_bevy_to_et(world_normal));
    let eye = q3_bevy_to_et(view.world_position);
    let viewer = normalize(eye - p);
    let d2 = 2.0 * dot(n, viewer);
    let reflected = n * d2 - viewer;
    return vec2<f32>(0.5 + reflected.y * 0.5, 0.5 - reflected.z * 0.5);
}

// sRGB transfer functions: ET blends and modulates in display (gamma) space, Bevy in linear.
fn q3_srgb_encode(c: vec3<f32>) -> vec3<f32> {
    let x = max(c, vec3<f32>(0.0));
    let hi = 1.055 * pow(x, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055);
    return select(hi, x * 12.92, x <= vec3<f32>(0.0031308));
}

fn q3_srgb_decode(c: vec3<f32>) -> vec3<f32> {
    let x = max(c, vec3<f32>(0.0));
    let hi = pow((x + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    return select(hi, x / 12.92, x <= vec3<f32>(0.04045));
}

// GL blend factor weight (codes from `etgold_shader::eval::blend_factor_code`).
fn q3_blend_factor(code: u32, src: vec4<f32>, dst: vec4<f32>) -> vec4<f32> {
    switch code {
        case 0u: { return vec4<f32>(0.0); }
        case 1u: { return vec4<f32>(1.0); }
        case 2u: { return src; }
        case 3u: { return vec4<f32>(1.0) - src; }
        case 4u: { return dst; }
        case 5u: { return vec4<f32>(1.0) - dst; }
        case 6u: { return vec4<f32>(src.a); }
        case 7u: { return vec4<f32>(1.0 - src.a); }
        case 8u: { return vec4<f32>(dst.a); }
        case 9u: { return vec4<f32>(1.0 - dst.a); }
        case 10u: {
            let f = min(src.a, 1.0 - dst.a);
            return vec4<f32>(f, f, f, 1.0);
        }
        default: { return vec4<f32>(1.0); }
    }
}

// Texture coordinates of a composited layer: tcGen source, static affine tcMod, then
// rotate / scroll / turb over time.
fn q3_layer_uv(
    layer: Q3StageLayer,
    uv0: vec2<f32>,
    uv_lm: vec2<f32>,
    env_uv: vec2<f32>,
    time_sec: f32,
) -> vec2<f32> {
    var uv = uv0;
    if layer.modes.w == Q3_TCGEN_LIGHTMAP {
        uv = uv_lm;
    } else if layer.modes.w == Q3_TCGEN_ENVIRONMENT {
        uv = env_uv;
    }
    uv = vec2<f32>(dot(layer.tc_matrix.xy, uv), dot(layer.tc_matrix.zw, uv)) + layer.tc_offset.xy;

    let angle = layer.tc_anim.x * time_sec;
    if abs(angle) > 1e-6 {
        let c = cos(angle);
        let s = sin(angle);
        let centered = uv - vec2<f32>(0.5, 0.5);
        uv = vec2<f32>(centered.x * c - centered.y * s, centered.x * s + centered.y * c)
            + vec2<f32>(0.5, 0.5);
    }

    uv += layer.tc_offset.zw * time_sec;

    if abs(layer.tc_anim.y) > 1e-6 {
        let now = (layer.tc_anim.w + time_sec * layer.tc_anim.z) * TAU;
        uv.x += sin((uv.y * 2.0) * TAU + now) * layer.tc_anim.y;
        uv.y += sin((uv.x * 2.0) * TAU + now * 1.13) * layer.tc_anim.y;
    }
    return uv;
}

// Stage colour fed to the blend unit: texel * rgbGen/alphaGen (GL_MODULATE).
fn q3_layer_src(layer: Q3StageLayer, texel: vec4<f32>, vcol: vec4<f32>) -> vec4<f32> {
    var c = texel * layer.color;
    let f = layer.modes.z;
    if (f & Q3_LAYER_RGB_VERTEX) != 0u {
        c = vec4<f32>(c.rgb * min(vcol.rgb, vec3<f32>(1.0)), c.a);
    }
    if (f & Q3_LAYER_ALPHA_VERTEX) != 0u {
        c.a *= vcol.a;
    }
    if (f & Q3_LAYER_ALPHA_ONE_MINUS_VERTEX) != 0u {
        c.a *= 1.0 - vcol.a;
    }
    return c;
}

// Blend one layer over the composited albedo `dst` with its own blendFunc
// (CPU reference: `etgold_shader::eval::apply_blend`). Additive layers are accumulated into
// `post_light` and added after lighting. Surface alpha stays that of the base stage.
fn q3_apply_layer(
    layer: Q3StageLayer,
    src: vec4<f32>,
    dst: vec4<f32>,
    post_light: ptr<function, vec3<f32>>,
) -> vec4<f32> {
    if (layer.modes.z & Q3_LAYER_ACTIVE) == 0u {
        return dst;
    }
    let fs = q3_blend_factor(layer.modes.x, src, dst);
    if (layer.modes.z & Q3_LAYER_POST_LIGHT) != 0u {
        *post_light += (src * fs).rgb;
        return dst;
    }
    // Blend in gamma space like ET's 8-bit framebuffer (e.g. `GL_DST_COLOR GL_SRC_COLOR`
    // detail layers are neutral at mid-grey only in gamma space).
    let src_g = vec4<f32>(q3_srgb_encode(src.rgb), src.a);
    let dst_g = vec4<f32>(q3_srgb_encode(dst.rgb), dst.a);
    let fs_g = q3_blend_factor(layer.modes.x, src_g, dst_g);
    let fd_g = q3_blend_factor(layer.modes.y, src_g, dst_g);
    let blended = clamp(src_g * fs_g + dst_g * fd_g, vec4<f32>(0.0), vec4<f32>(1.0));
    return vec4<f32>(q3_srgb_decode(blended.rgb), dst.a);
}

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
    let time_sec = select(globals.time, q3.runtime.x, q3.runtime.x >= 0.0);

    // BSP vertex colours are consumed here according to the Q3 stage semantics instead of
    // StandardMaterial's unconditional albedo multiply.
    var vcol = vec4<f32>(1.0);
@if(VERTEX_COLORS) {
    vcol = in.color;
    in.color = vec4<f32>(1.0);
}

    var env_uv = vec2<f32>(0.0);
    if (q3.flags & Q3_FLAG_NEEDS_ENV_UV) != 0u {
        env_uv = q3_environment_uv(in.world_position.xyz, in.world_normal);
    }
    var uv0 = vec2<f32>(0.0);
    var uv_lm = vec2<f32>(0.0);
@if(VERTEX_UVS_B) {
    uv_lm = in.uv_b;
}
@if(VERTEX_UVS_A) {
    uv0 = in.uv;
    if (q3.flags & Q3_FLAG_BASE_TCGEN_ENV) != 0u {
        in.uv = env_uv;
    }
    in.uv = apply_q3_tcmod(in.uv, time_sec);
}

    // Sample only active layers under uniform control flow (q3 is var<uniform>) before any
    // non-uniform discard.
    var texel0 = vec4<f32>(1.0);
    var texel1 = vec4<f32>(1.0);
    var texel2 = vec4<f32>(1.0);
    if q3.light_params.y > 0.5 {
        if (q3.layers[0].modes.z & Q3_LAYER_ACTIVE) != 0u {
            texel0 = textureSample(
                q3_layer0_texture,
                q3_layer0_sampler,
                q3_layer_uv(q3.layers[0], uv0, uv_lm, env_uv, time_sec),
            );
        }
        if (q3.layers[1].modes.z & Q3_LAYER_ACTIVE) != 0u {
            texel1 = textureSample(
                q3_layer1_texture,
                q3_layer1_sampler,
                q3_layer_uv(q3.layers[1], uv0, uv_lm, env_uv, time_sec),
            );
        }
        if (q3.layers[2].modes.z & Q3_LAYER_ACTIVE) != 0u {
            texel2 = textureSample(
                q3_layer2_texture,
                q3_layer2_sampler,
                q3_layer_uv(q3.layers[2], uv0, uv_lm, env_uv, time_sec),
            );
        }
    }

    var pbr_input = pbr_input_from_standard_material(in, is_front);

    // Scale baked lightmap contribution according to active visual preset.
    pbr_input.lightmap_light *= q3.runtime.y;

    // Base stage rgbGen / alphaGen (const & wave CPU-evaluated, vertex terms here).
    var base = pbr_input.material.base_color * q3.base_color_mod;
    if (q3.flags & Q3_FLAG_VERTEX_TINT) != 0u {
        base = vec4<f32>(base.rgb * min(vcol.rgb, vec3<f32>(1.0)), base.a);
    }
    if (q3.flags & Q3_FLAG_BASE_ALPHA_VERTEX) != 0u {
        base.a *= vcol.a;
    }
    if (q3.flags & Q3_FLAG_BASE_ALPHA_ONE_MINUS_VERTEX) != 0u {
        base.a *= 1.0 - vcol.a;
    }
    // `distanceCull` foliage fade (ET `RB_SurfaceFoliage`): alpha from view depth, with the
    // per-instance radix thinning factor carried in UV_1.x; culled below the threshold.
    if (q3.flags & Q3_FLAG_DISTANCE_CULL) != 0u {
        let view_forward = -normalize(view.world_from_view[2].xyz);
        let radix = max(uv_lm.x, 1.0);
        let z = dot(in.world_position.xyz - view.world_position, view_forward) * radix;
        let fade = (q3.fade_params.x - z) * q3.fade_params.y;
        if fade < q3.fade_params.z {
            discard;
        }
        base.a *= min(fade, 1.0);
    }
    if (q3.flags & Q3_FLAG_IS_EMISSIVE) != 0u {
        pbr_input.material.emissive = vec4<f32>(
            pbr_input.material.emissive.rgb * q3.base_color_mod.rgb * q3.runtime.w,
            pbr_input.material.emissive.a,
        );
    }

    // Composite the extra stage layers in draw order with their own blendFunc.
    var post_light = vec3<f32>(0.0);
    if q3.light_params.y > 0.5 {
        var composite = base;
        if (q3.layers[0].modes.z & Q3_LAYER_ACTIVE) != 0u {
            composite = q3_apply_layer(q3.layers[0], q3_layer_src(q3.layers[0], texel0, vcol), composite, &post_light);
        }
        if (q3.layers[1].modes.z & Q3_LAYER_ACTIVE) != 0u {
            composite = q3_apply_layer(q3.layers[1], q3_layer_src(q3.layers[1], texel1, vcol), composite, &post_light);
        }
        if (q3.layers[2].modes.z & Q3_LAYER_ACTIVE) != 0u {
            composite = q3_apply_layer(q3.layers[2], q3_layer_src(q3.layers[2], texel2, vcol), composite, &post_light);
        }
        pbr_input.material.base_color = composite;
    } else {
        pbr_input.material.base_color = base;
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

    // Baked lighting from vertex colours and additive post-light stage layers ("ET unit"
    // brightness: preset exposure x camera exposure, 1.0 in Classic). Vertex-lit surfaces are
    // unlit materials: ET draws them as `texture * vertex light` with no dynamic sun / ambient.
    // `vcol` is already ET colour-shifted and linearised on the CPU (never above 1).
    let et_unit_light = q3.light_params.x * view.exposure;
    let et_gamma_light = (q3.flags & Q3_FLAG_ET_GAMMA_LIGHT) != 0u;
    if et_gamma_light {
        // Classic: ET's exact gamma-space `texture * light` (+ additive stages), output as the
        // final colour (lighting skipped below). Baked light was linearised with x^2.2 on the
        // CPU, so x^(1/2.2) recovers ET's colour-shifted light byte exactly.
        var light_lin = vec3<f32>(1.0);
        if (q3.flags & Q3_FLAG_VERTEX_LIGHT) != 0u {
            light_lin = vcol.rgb * et_unit_light;
        } else if (q3.flags & Q3_FLAG_HAS_LIGHTMAP) != 0u {
            light_lin = pbr_input.lightmap_light * view.exposure;
        }
        let light_g = pow(clamp(light_lin, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 2.2));
        var lit_g = q3_srgb_encode(pbr_input.material.base_color.rgb) * light_g;
        if q3.light_params.y > 0.5 {
            lit_g += q3_srgb_encode(post_light);
        }
        pbr_input.material.base_color = vec4<f32>(
            q3_srgb_decode(clamp(lit_g, vec3<f32>(0.0), vec3<f32>(1.0))),
            pbr_input.material.base_color.a,
        );
    } else if (q3.flags & Q3_FLAG_FULLBRIGHT) != 0u {
        pbr_input.material.base_color = vec4<f32>(
            pbr_input.material.base_color.rgb + post_light,
            pbr_input.material.base_color.a,
        );
    } else if (q3.flags & Q3_FLAG_VERTEX_LIGHT) != 0u {
        pbr_input.material.base_color = vec4<f32>(
            (pbr_input.material.base_color.rgb * vcol.rgb + post_light) * et_unit_light,
            pbr_input.material.base_color.a,
        );
    } else {
        pbr_input.material.emissive = vec4<f32>(
            pbr_input.material.emissive.rgb + post_light * et_unit_light,
            pbr_input.material.emissive.a,
        );
    }

    // Framebuffer multipliers (AlphaMode::Multiply): ET ignores texture alpha for filters, and
    // `GL_ZERO GL_ONE_MINUS_SRC_COLOR` multiplies by `1 - src` in gamma space.
    if (q3.flags & Q3_FLAG_BASE_INVERT_FILTER) != 0u {
        let src_gamma = clamp(q3_srgb_encode(pbr_input.material.base_color.rgb), vec3<f32>(0.0), vec3<f32>(1.0));
        pbr_input.material.base_color = vec4<f32>(
            q3_srgb_decode(vec3<f32>(1.0) - src_gamma),
            pbr_input.material.base_color.a,
        );
    }
    if (q3.flags & Q3_FLAG_BASE_OPAQUE_ALPHA) != 0u {
        pbr_input.material.base_color.a = 1.0;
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
    if (pbr_input.material.flags & STANDARD_MATERIAL_FLAGS_UNLIT_BIT) == 0u && !et_gamma_light {
        out.color = apply_pbr_lighting(pbr_input);
    } else {
        out.color = pbr_input.material.base_color;
    }
@if(!PREPASS_PIPELINE)
    out.color = main_pass_post_lighting_processing(pbr_input, out.color);

    return out;
}
