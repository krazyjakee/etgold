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
// - Opt-in Visual Lab (M7) enhancements (all gated off by default via `exp_info.x`):
//   #188 Sky-derived IBL water reflection tint
//   #189 Directional BSP lightgrid shading for characters, weapons & dynamic props
//   #192 World-space procedural micro-detail grain & roughness modulation
//   #193 Lightweight Parallax Occlusion Mapping (POM) from height texture
//   #194 SkyCeilingMap-masked rain wetness/ripples & snow frost glint
//   #195 Foliage sun backlight wrap translucency
//   #196 Depth-aware water absorption/shoreline foam & underwater caustics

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

@if(DEPTH_PREPASS)
import bevy_pbr::{
    prepass::utils::prepass_depth,
    render::view_transformations::depth_ndc_to_view_z,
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
    // Visual Lab (M7) opt-in uniforms (all 0 when Visual Lab is disabled)
    // x = active Q3_EXP_* flags, y = surface category (0..7), z = Q3_META_* eligibility, w = pad
    exp_info: vec4<u32>,
    // x = micro_detail_strength, y = pom_scale, z = weather_intensity, w = ibl_strength
    exp_params: vec4<f32>,
    // rgb = linear map sky reflection tint, a = camera underwater (0/1)
    exp_sky_tint: vec4<f32>,
    // xyz = normalized Bevy sun direction, w = map has q3map_sun (0/1)
    exp_sun_dir: vec4<f32>,
    // xyz = wind vector, w = water depth absorption scale
    exp_wind: vec4<f32>,
    // rgb = linear water absorption color (waterfogvars), a = water fog density
    exp_water_fog: vec4<f32>,
    // rgb = directional lightgrid ambient linear, a = directional lightgrid valid (0/1)
    exp_lg_ambient: vec4<f32>,
    // rgb = directional lightgrid directed linear, a = original metallic hint
    exp_lg_directed: vec4<f32>,
    // xyz = directional lightgrid incoming direction (Bevy space), w = pad
    exp_lg_dir: vec4<f32>,
    // x = ceiling origin_x, y = ceiling origin_z, z = inv_world_width, w = inv_world_depth
    exp_ceiling_bounds: vec4<f32>,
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

const Q3_EXP_IBL: u32                 = 1u << 0u;
const Q3_EXP_DIR_LIGHTGRID: u32       = 1u << 1u;
const Q3_EXP_MICRO_DETAIL: u32        = 1u << 2u;
const Q3_EXP_POM: u32                 = 1u << 3u;
const Q3_EXP_WEATHER_RAIN: u32        = 1u << 4u;
const Q3_EXP_WEATHER_SNOW: u32        = 1u << 5u;
const Q3_EXP_FOLIAGE_BACKLIGHT: u32   = 1u << 7u;
const Q3_EXP_WATER_DEPTH: u32         = 1u << 8u;
const Q3_EXP_UNDERWATER_CAUSTICS: u32 = 1u << 9u;

const Q3_SURF_NEUTRAL: u32 = 0u;
const Q3_SURF_STONE: u32   = 1u;
const Q3_SURF_METAL: u32   = 2u;
const Q3_SURF_WOOD: u32    = 3u;
const Q3_SURF_DIRT: u32    = 4u;
const Q3_SURF_CLOTH: u32   = 5u;
const Q3_SURF_FOLIAGE: u32 = 6u;
const Q3_SURF_SNOW: u32    = 7u;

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
@group(constants::MATERIAL_BIND_GROUP) @binding(107)
var q3_ceiling_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(108)
var q3_ceiling_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(109)
var q3_height_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(110)
var q3_height_sampler: sampler;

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
    let src_g = vec4<f32>(q3_srgb_encode(src.rgb), src.a);
    let dst_g = vec4<f32>(q3_srgb_encode(dst.rgb), dst.a);
    let fs_g = q3_blend_factor(layer.modes.x, src_g, dst_g);
    let fd_g = q3_blend_factor(layer.modes.y, src_g, dst_g);
    let blended = clamp(src_g * fs_g + dst_g * fd_g, vec4<f32>(0.0), vec4<f32>(1.0));
    return vec4<f32>(q3_srgb_decode(blended.rgb), dst.a);
}

fn apply_q3_tcmod(uv_in: vec2<f32>, time_sec: f32) -> vec2<f32> {
    var uv = uv_in * q3.tc_mod_b.zw;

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

    uv += q3.tc_mod_a.xy * time_sec;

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

    let p2 = world_xz * 0.068 + vec2<f32>(-time_sec * 0.92, time_sec * 0.71);
    let dx2 = cos(p2.x * 2.3 - p2.y * 1.6) * 0.038;
    let dz2 = sin(p2.y * 2.5 + p2.x * 1.4) * 0.038;

    return vec2<f32>(dx1 + dx2, dz1 + dz2);
}

// Procedural hash & value noise helpers for Visual Lab (#192, #194, #196).
fn q3_hash21(p: vec2<f32>) -> f32 {
    let p3 = fract(vec3<f32>(p.x, p.y, p.x) * 0.1031);
    let d = dot(p3, p3.yzx + vec3<f32>(33.33));
    return fract((p3.x + p3.y) * d);
}

fn q3_hash31(p: vec3<f32>) -> f32 {
    var q = fract(p * 0.1031);
    q += vec3<f32>(dot(q, q.yzx + vec3<f32>(33.33)));
    return fract((q.x + q.y) * q.z);
}

fn q3_noise2(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = q3_hash21(i);
    let b = q3_hash21(i + vec2<f32>(1.0, 0.0));
    let c = q3_hash21(i + vec2<f32>(0.0, 1.0));
    let d = q3_hash21(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

// #192 World-space procedural micro-detail grain + normal perturbation keyed by surface category.
fn q3_micro_detail(world_pos: vec3<f32>, n: vec3<f32>, cat: u32) -> vec4<f32> {
    let an = abs(n);
    var p = world_pos.xz;
    if an.x >= an.y && an.x >= an.z {
        p = world_pos.zy;
    } else if an.z >= an.x && an.z >= an.y {
        p = world_pos.xy;
    }
    var scale = vec2<f32>(0.35, 0.35);
    var amp = 0.05;
    if cat == Q3_SURF_STONE {
        scale = vec2<f32>(0.42, 0.42);
        amp = 0.09;
    } else if cat == Q3_SURF_METAL {
        // Anisotropic brushed metal grain.
        scale = vec2<f32>(1.35, 0.22);
        amp = 0.06;
    } else if cat == Q3_SURF_WOOD {
        scale = vec2<f32>(0.85, 0.18);
        amp = 0.08;
    } else if cat == Q3_SURF_DIRT {
        scale = vec2<f32>(0.55, 0.55);
        amp = 0.10;
    } else if cat == Q3_SURF_CLOTH {
        scale = vec2<f32>(1.15, 1.15);
        amp = 0.07;
    } else if cat == Q3_SURF_SNOW {
        scale = vec2<f32>(0.65, 0.65);
        amp = 0.06;
    }
    let sp = p * scale;
    let h0 = q3_noise2(sp) * 0.65 + q3_noise2(sp * 2.37) * 0.35;
    let hx = q3_noise2(sp + vec2<f32>(0.08, 0.0));
    let hy = q3_noise2(sp + vec2<f32>(0.0, 0.08));
    let dx = (hx - h0) * amp;
    let dy = (hy - h0) * amp;
    return vec4<f32>(dx, dy, (h0 - 0.5) * amp * 1.4, (h0 - 0.5) * amp);
}

// #194 Animated concentric raindrop ripples in world XZ space.
fn q3_rain_ripples(world_xz: vec2<f32>, time_sec: f32) -> vec2<f32> {
    let cell_coord = world_xz * 0.045;
    let cell = floor(cell_coord);
    let local = fract(cell_coord) - vec2<f32>(0.5);
    let h = q3_hash21(cell);
    let phase = fract(time_sec * 1.35 + h * 7.13);
    let center = (vec2<f32>(q3_hash21(cell + vec2<f32>(13.1, 7.7)), q3_hash21(cell + vec2<f32>(3.7, 19.3))) - vec2<f32>(0.5)) * 0.45;
    let dvec = local - center;
    let dist = length(dvec);
    let ring = sin((dist - phase * 0.45) * 42.0) * exp(-dist * 7.5) * (1.0 - phase) * smoothstep(0.0, 0.12, phase);
    let dir = select(vec2<f32>(0.0), dvec / max(dist, 1e-4), dist > 1e-4);
    return dir * ring * 0.16;
}

// #196 Procedural sunlit underwater caustics pattern in world space.
fn q3_caustics(world_xz: vec2<f32>, time_sec: f32) -> f32 {
    let p1 = world_xz * 0.028 + vec2<f32>(time_sec * 0.42, -time_sec * 0.31);
    let p2 = world_xz * 0.036 + vec2<f32>(-time_sec * 0.27, time_sec * 0.49);
    let w1 = abs(sin(p1.x * 2.1 + sin(p1.y * 1.7 + time_sec)) + cos(p1.y * 2.3 + cos(p1.x * 1.9 - time_sec)));
    let w2 = abs(sin(p2.x * 1.8 - cos(p2.y * 2.2)) + cos(p2.y * 1.6 + sin(p2.x * 2.1)));
    let net = pow(clamp(1.0 - min(w1, w2) * 0.42, 0.0, 1.0), 4.0);
    return net;
}

// #193 Lightweight 6-step Parallax Occlusion Mapping offset in UV space.
fn q3_pom_uv_offset(
    uv: vec2<f32>,
    view_dir_world: vec3<f32>,
    world_normal: vec3<f32>,
    world_tangent: vec4<f32>,
    scale: f32,
) -> vec2<f32> {
    let n = normalize(world_normal);
    let t = normalize(world_tangent.xyz);
    let b = normalize(cross(n, t)) * world_tangent.w;
    let view_ts = vec3<f32>(dot(view_dir_world, t), dot(view_dir_world, b), dot(view_dir_world, n));
    if view_ts.z <= 0.22 {
        return vec2<f32>(0.0);
    }
    let grazing_fade = smoothstep(0.22, 0.55, view_ts.z);
    let max_shift = clamp(scale * grazing_fade, 0.0, 0.035);
    let p = (view_ts.xy / max(view_ts.z, 0.25)) * max_shift;
    let step_uv = p / 6.0;
    let step_layer = 1.0 / 6.0;

    var cur_uv = uv;
    var cur_layer = 0.0;
    var cur_h = 1.0 - textureSampleLevel(q3_height_texture, q3_height_sampler, cur_uv, 0.0).r;
    for (var i = 0u; i < 6u; i = i + 1u) {
        if cur_layer >= cur_h {
            break;
        }
        cur_uv -= step_uv;
        cur_h = 1.0 - textureSampleLevel(q3_height_texture, q3_height_sampler, cur_uv, 0.0).r;
        cur_layer += step_layer;
    }
    return clamp(cur_uv - uv, vec2<f32>(-0.04), vec2<f32>(0.04));
}

@fragment
fn fragment(
    vertex_output: VertexOutput,
    @builtin(front_facing) is_front: bool,
) -> FragmentOutput {
    var in = vertex_output;
    let time_sec = select(globals.time, q3.runtime.x, q3.runtime.x >= 0.0);
    let exp_flags = q3.exp_info.x;
    let cam_dist = length(view.world_position - in.world_position.xyz);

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

    // #193 Optional Parallax Occlusion Mapping (distance-faded, opaque static walls only).
    if (exp_flags & Q3_EXP_POM) != 0u && cam_dist < 384.0 {
@if(VERTEX_TANGENTS) {
        let view_dir = normalize(view.world_position - in.world_position.xyz);
        let dist_fade = 1.0 - smoothstep(180.0, 384.0, cam_dist);
        let pom_delta = q3_pom_uv_offset(
            in.uv,
            view_dir,
            in.world_normal,
            in.world_tangent,
            q3.exp_params.y * dist_fade,
        );
        in.uv += pom_delta;
}
    }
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

    // #194 Sample SkyCeilingMap under uniform control flow when weather surfaces are active.
    var ceiling_sample = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    if (exp_flags & (Q3_EXP_WEATHER_RAIN | Q3_EXP_WEATHER_SNOW)) != 0u {
        let ceil_uv = vec2<f32>(
            (in.world_position.x - q3.exp_ceiling_bounds.x) * q3.exp_ceiling_bounds.z,
            (in.world_position.z - q3.exp_ceiling_bounds.y) * q3.exp_ceiling_bounds.w,
        );
        ceiling_sample = textureSampleLevel(
            q3_ceiling_texture,
            q3_ceiling_sampler,
            clamp(ceil_uv, vec2<f32>(0.0), vec2<f32>(1.0)),
            0.0,
        );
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

    // #192 World-space procedural micro-detail grain (close range only, excluded on decals/signs/HD).
    if (exp_flags & Q3_EXP_MICRO_DETAIL) != 0u && cam_dist < 340.0 {
        let dist_fade = (1.0 - smoothstep(110.0, 340.0, cam_dist)) * q3.exp_params.x;
        let md = q3_micro_detail(in.world_position.xyz, pbr_input.N, q3.exp_info.y);
        pbr_input.N = normalize(pbr_input.N + vec3<f32>(md.x, 0.0, md.y) * dist_fade * 2.2);
        pbr_input.material.perceptual_roughness = clamp(
            pbr_input.material.perceptual_roughness + md.z * dist_fade,
            0.089,
            1.0,
        );
        pbr_input.material.base_color = vec4<f32>(
            clamp(pbr_input.material.base_color.rgb * (1.0 + md.w * dist_fade * 0.55), vec3<f32>(0.0), vec3<f32>(1.0)),
            pbr_input.material.base_color.a,
        );
    }

    // #194 Weather-driven surface wetness / raindrop ripples & snow frost glint via SkyCeilingMap.
    if (exp_flags & (Q3_EXP_WEATHER_RAIN | Q3_EXP_WEATHER_SNOW)) != 0u
        && (q3.flags & (Q3_FLAG_IS_WATER | Q3_FLAG_IS_GLASS | Q3_FLAG_FULLBRIGHT)) == 0u
    {
        let exposed = ceiling_sample.g < 0.5 || in.world_position.y >= ceiling_sample.r - 12.0;
        let up_mask = smoothstep(0.58, 0.85, pbr_input.N.y);
        if exposed && up_mask > 0.01 {
            let w_amt = up_mask * clamp(q3.exp_params.z, 0.0, 1.0);
            if (exp_flags & Q3_EXP_WEATHER_RAIN) != 0u {
                // Darken wet stone/dirt up to 18%, lower roughness to wet sheen, add ripple rings.
                let puddle = smoothstep(0.42, 0.68, q3_noise2(in.world_position.xz * 0.012));
                pbr_input.material.base_color = vec4<f32>(
                    pbr_input.material.base_color.rgb * (1.0 - 0.16 * w_amt),
                    pbr_input.material.base_color.a,
                );
                let target_rough = mix(0.24, 0.09, puddle);
                pbr_input.material.perceptual_roughness = mix(
                    pbr_input.material.perceptual_roughness,
                    target_rough,
                    w_amt * 0.85,
                );
                pbr_input.material.reflectance = mix(
                    pbr_input.material.reflectance,
                    vec3<f32>(0.72),
                    w_amt * 0.6,
                );
                let rip = q3_rain_ripples(in.world_position.xz, time_sec) * w_amt * (0.4 + 0.6 * puddle);
                pbr_input.N = normalize(vec3<f32>(pbr_input.N.x + rip.x, pbr_input.N.y, pbr_input.N.z + rip.y));
            } else if (exp_flags & Q3_EXP_WEATHER_SNOW) != 0u {
                // Subtle view-dependent ice/frost sparkle glint on exposed upward surfaces.
                let sparkle_cell = floor(in.world_position.xyz * 1.45);
                let sparkle_rnd = q3_hash31(sparkle_cell);
                let view_phase = fract(dot(pbr_input.V, vec3<f32>(17.3, 31.7, 13.9)) + sparkle_rnd * 9.0);
                let glint = select(0.0, 1.0, sparkle_rnd > 0.94 && view_phase > 0.88) * w_amt * (1.0 - smoothstep(140.0, 460.0, cam_dist));
                pbr_input.material.emissive = vec4<f32>(
                    pbr_input.material.emissive.rgb + vec3<f32>(0.65, 0.78, 0.95) * glint * 0.55,
                    pbr_input.material.emissive.a,
                );
                pbr_input.material.perceptual_roughness = mix(
                    pbr_input.material.perceptual_roughness,
                    0.42,
                    w_amt * 0.35,
                );
            }
        }
    }

    // #195 Foliage sun backlight wrap translucency.
    if (exp_flags & Q3_EXP_FOLIAGE_BACKLIGHT) != 0u && q3.exp_sun_dir.w > 0.5 {
        let back = pow(clamp(dot(-pbr_input.V, q3.exp_sun_dir.xyz), 0.0, 1.0), 3.0);
        let wrap = clamp(dot(pbr_input.N, q3.exp_sun_dir.xyz) * 0.5 + 0.5, 0.0, 1.0);
        let glow = pbr_input.material.base_color.rgb * (back * 0.35 + wrap * 0.08);
        pbr_input.material.emissive = vec4<f32>(
            pbr_input.material.emissive.rgb + glow,
            pbr_input.material.emissive.a,
        );
    }

    // #196 Procedural sunlit caustics when camera is underwater.
    if (exp_flags & Q3_EXP_UNDERWATER_CAUSTICS) != 0u
        && q3.exp_sky_tint.a > 0.5
        && (q3.flags & Q3_FLAG_IS_WATER) == 0u
        && cam_dist < 768.0
    {
        let c_fade = (1.0 - smoothstep(220.0, 768.0, cam_dist)) * clamp(pbr_input.N.y * 0.5 + 0.5, 0.15, 1.0);
        let caust = q3_caustics(in.world_position.xz, time_sec) * c_fade * 0.28;
        let tint = mix(vec3<f32>(0.35, 0.65, 0.75), max(q3.exp_water_fog.rgb * 1.8, vec3<f32>(0.25)), 0.5);
        pbr_input.material.emissive = vec4<f32>(
            pbr_input.material.emissive.rgb + tint * caust,
            pbr_input.material.emissive.a,
        );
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
            // #188 Use map-derived sky reflection tint when IBL is active instead of hardcoded blue.
            let sky_reflect = select(
                vec3<f32>(0.55, 0.72, 0.88),
                q3.exp_sky_tint.rgb,
                (exp_flags & Q3_EXP_IBL) != 0u,
            );
            var tinted = mix(pbr_input.material.base_color.rgb * q3.water_tint.rgb, sky_reflect, fresnel * 0.65);
            var water_alpha = clamp(max(pbr_input.material.base_color.a, 0.58) + fresnel * 0.35, 0.0, 0.96);

            // #196 Depth-aware shoreline foam & Beer-Lambert absorption using DepthPrepass.
            if (exp_flags & Q3_EXP_WATER_DEPTH) != 0u {
                var depth_units = (1.0 - n_dot_v) * 64.0;
@if(!PREPASS_PIPELINE) {
@if(DEPTH_PREPASS) {
                let scene_ndc = prepass_depth(in.position, 0u);
                let scene_z = abs(depth_ndc_to_view_z(scene_ndc));
                let water_z = abs(depth_ndc_to_view_z(in.position.z));
                depth_units = max(scene_z - water_z, 0.0);
}
}
                let depth_scale = max(q3.exp_wind.w, 0.004);
                let absorb = 1.0 - exp(-depth_units * depth_scale);
                let deep_tint = mix(vec3<f32>(0.06, 0.14, 0.18), q3.exp_water_fog.rgb, step(0.01, q3.exp_water_fog.a));
                tinted = mix(tinted, deep_tint, absorb * 0.62);
                water_alpha = clamp(mix(0.28, 0.94, absorb) + fresnel * 0.30, 0.18, 0.97);

                // Subtle animated shoreline foam band where scene geometry meets the water plane.
                let foam_noise = q3_noise2(in.world_position.xz * 0.09 + vec2<f32>(time_sec * 0.45, -time_sec * 0.35));
                let shore_band = (1.0 - smoothstep(1.5, 22.0, depth_units)) * smoothstep(0.32, 0.72, foam_noise);
                tinted = mix(tinted, vec3<f32>(0.88, 0.92, 0.94), shore_band * 0.55);
                water_alpha = clamp(water_alpha + shore_band * 0.25, 0.0, 0.98);
            }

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

    // #189 Directional BSP lightgrid shading for characters, viewmodels & dynamic props.
    if (exp_flags & Q3_EXP_DIR_LIGHTGRID) != 0u && q3.exp_lg_ambient.a > 0.5 {
        let lg_dir = normalize(q3.exp_lg_dir.xyz);
        let ndl = clamp(dot(pbr_input.N, lg_dir) * 0.5 + 0.5, 0.0, 1.0);
        let lg_diffuse = max(
            q3.exp_lg_ambient.rgb + q3.exp_lg_directed.rgb * ndl,
            vec3<f32>(0.045),
        );
        let half_v = normalize(lg_dir + pbr_input.V);
        let spec_pow = mix(36.0, 8.0, pbr_input.material.perceptual_roughness);
        let lg_spec = pow(clamp(dot(pbr_input.N, half_v), 0.0, 1.0), spec_pow) * (1.0 - pbr_input.material.perceptual_roughness) * 0.22;
        pbr_input.material.base_color = vec4<f32>(
            clamp(pbr_input.material.base_color.rgb * lg_diffuse, vec3<f32>(0.0), vec3<f32>(1.5)),
            pbr_input.material.base_color.a,
        );
        pbr_input.material.emissive = vec4<f32>(
            pbr_input.material.emissive.rgb + q3.exp_lg_directed.rgb * lg_spec,
            pbr_input.material.emissive.a,
        );
    }

    let et_unit_light = q3.light_params.x * view.exposure;
    let et_gamma_light = (q3.flags & Q3_FLAG_ET_GAMMA_LIGHT) != 0u;
    if et_gamma_light {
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
