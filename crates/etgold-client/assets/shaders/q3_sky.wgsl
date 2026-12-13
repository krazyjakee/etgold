// ETGold W:ET sky material (Bevy 0.20 WESL mesh vertex + fragment shader).
//
// Draws the `skyParms` farbox, the curved cloud-dome stages (ET:Legacy `R_InitSkyTexCoords`
// texture coordinates + per-stage `tcMod` / `blendFunc` / `rgbGen`), the `skyParms` nearbox
// (alpha-blended over the clouds), `skyfogvars` fog,
// `r_fastsky`, and opt-in Visual Lab (#201) sky-to-fog horizon blending + `q3map_sun` halo
// analytically from the view direction, so the geometry only has to surround the camera.
// In sky-portal mode it instead shows the `CS_SKYBOXORG` portal camera's render.
// `sin` / `triangle` / `square` / `sawtooth` `rgbGen wave` / `alphaGen wave` stages are evaluated
// here from `globals.time` (#203; `noise` stays CPU-evaluated into `SkyLayer::color`), and SDR
// (Classic) cameras apply `r_gamma` / `r_intensity` in-shader like world surfaces (#208).
// CPU reference: `etgold_shader::sky`.
//
// The vertex stage is Bevy's mesh vertex shader (no skinning / morphs) plus two placements
// (#282 / #207): `SKY_FLAG_RADIAL` pushes BSP sky-face vertices out along their view rays to at
// least `SKY_FACE_RADIUS` (same screen coverage, never nearer than the face, so like ET's
// `glDepthRange(1, 1)` sky it hides nothing in front of the face, and stays in front of the sky
// cube), and `SKY_FLAG_VIEW_CENTRED` centres the unit cube on the current view at
// `SKY_VIEW_RADIUS` (one cube serves every multiview PIP camera).

import bevy_pbr::render::{
    forward_io::{Vertex, VertexOutput, decompress_vertex},
    mesh_functions,
    mesh_view_bindings::{view, globals},
    view_transformations::position_world_to_clip,
};
@if(TONEMAP_IN_SHADER) import bevy_core_pipeline::tonemapping::tone_mapping;

struct SkyLayer {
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

struct SkyUniform {
    // x = time (s), y = cloud height, z = farbox texel inset, w = active layer count
    params: vec4<f32>,
    // rgb = skyfogvars / fast-sky colour (linear), a = skyfogvars density
    fog: vec4<f32>,
    flags: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
    layers: array<SkyLayer, 3>,
    // Visual Lab (#201): xyz = ET Z-up direction toward q3map_sun, w = halo strength (0 = hidden)
    exp_sun: vec4<f32>,
    // Visual Lab (#201): rgb = linear map horizon/fog colour, a = horizon blend strength (0..1)
    exp_horizon: vec4<f32>,
    // Visual Lab (#201): rgb = linear sun halo tint, a = nearbox texel inset (0.0 if none)
    exp_sun_color: vec4<f32>,
    // Q3_WAVE_* codes per layer (xyz): bits 0..4 = rgbGen function, bits 4..8 = alphaGen function
    wave_funcs: vec4<u32>,
    // GPU rgbGen wave (base, amplitude, phase, freq) per layer
    rgb_waves: array<vec4<f32>, 3>,
    // GPU alphaGen wave (base, amplitude, phase, freq) per layer
    alpha_waves: array<vec4<f32>, 3>,
};

const SKY_FLAG_FARBOX: u32 = 1u << 0u;
const SKY_FLAG_PORTAL: u32 = 1u << 1u;
const SKY_FLAG_FAST: u32 = 1u << 2u;
const SKY_FLAG_FOG: u32 = 1u << 3u;
const SKY_FLAG_EXP_ATMOSPHERE: u32 = 1u << 4u;
const SKY_FLAG_SDR_GRADING: u32 = 1u << 5u;
const SKY_FLAG_NEARBOX: u32 = 1u << 6u;
const SKY_FLAG_RADIAL: u32 = 1u << 7u;
const SKY_FLAG_VIEW_CENTRED: u32 = 1u << 8u;
const SKY_FLAG_CLEAR_FOG: u32 = 1u << 9u;
const SKY_FLAG_MOON: u32 = 1u << 10u;
const SKY_FLAG_BLIZZARD: u32 = 1u << 11u;

// Mirrors `SKY_FACE_RADIUS` / `SKY_VIEW_RADIUS` in `render/sky.rs`.
const SKY_FACE_RADIUS: f32 = 22800.0;
const SKY_VIEW_RADIUS: f32 = 200000.0;

const Q3_WAVE_SIN: u32 = 1u;
const Q3_WAVE_TRIANGLE: u32 = 2u;
const Q3_WAVE_SQUARE: u32 = 3u;
const Q3_WAVE_SAWTOOTH: u32 = 4u;
const Q3_WAVE_INVERSE_SAWTOOTH: u32 = 5u;

const Q3_LAYER_ACTIVE: u32 = 1u << 0u;

const TAU: f32 = 6.28318530718;
const CLOUD_RADIUS: f32 = 4096.0;
const SKY_FOG_BOX: f32 = 5.0;

@group(constants::MATERIAL_BIND_GROUP) @binding(0)
var<uniform> sky: SkyUniform;
@group(constants::MATERIAL_BIND_GROUP) @binding(1)
var sky_farbox_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(2)
var sky_farbox_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(3)
var sky_layer0_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(4)
var sky_layer0_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(5)
var sky_layer1_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(6)
var sky_layer1_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(7)
var sky_layer2_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(8)
var sky_layer2_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(9)
var sky_portal_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(10)
var sky_portal_sampler: sampler;
@group(constants::MATERIAL_BIND_GROUP) @binding(11)
var sky_nearbox_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(12)
var sky_nearbox_sampler: sampler;

fn sky_bevy_to_et(v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(v.x, -v.z, v.y);
}

fn sky_side_st(d: vec3<f32>) -> vec3<f32> {
    let a = abs(d);
    if a.x >= a.y && a.x >= a.z {
        if d.x > 0.0 {
            return vec3<f32>(0.0, -d.y / a.x, d.z / a.x);
        }
        return vec3<f32>(1.0, d.y / a.x, d.z / a.x);
    }
    if a.y >= a.z {
        if d.y > 0.0 {
            return vec3<f32>(2.0, d.x / a.y, d.z / a.y);
        }
        return vec3<f32>(3.0, -d.x / a.y, d.z / a.y);
    }
    if d.z < 0.0 {
        return vec3<f32>(5.0, -d.y / a.z, d.x / a.z);
    }
    return vec3<f32>(4.0, -d.y / a.z, -d.x / a.z);
}

fn sky_farbox_uv(side_st: vec3<f32>, inset: f32) -> vec2<f32> {
    let side = u32(side_st.x + 0.5);
    var image = side;
    if side == 1u {
        image = 2u;
    } else if side == 2u {
        image = 1u;
    }
    let uv = clamp(
        vec2<f32>((side_st.y + 1.0) * 0.5, 1.0 - (side_st.z + 1.0) * 0.5),
        vec2<f32>(inset),
        vec2<f32>(1.0 - inset),
    );
    let col = f32(image % 3u);
    let row = f32((image / 3u) % 2u);
    return vec2<f32>((col + uv.x) / 3.0, (row + uv.y) / 2.0);
}

fn sky_cloud_tc(d: vec3<f32>, cloud_height: f32) -> vec2<f32> {
    let r = CLOUD_RADIUS;
    let h = max(cloud_height, 1.0);
    let dd = max(dot(d, d), 1e-8);
    let disc = d.z * d.z * r * r + dd * (2.0 * r * h + h * h);
    let p = (-2.0 * d.z * r + 2.0 * sqrt(max(disc, 0.0))) / (2.0 * dd);
    let v = normalize(d * p + vec3<f32>(0.0, 0.0, r));
    return vec2<f32>(acos(clamp(v.x, -1.0, 1.0)), acos(clamp(v.y, -1.0, 1.0)));
}

fn sky_layer_uv(layer: SkyLayer, base: vec2<f32>, time_sec: f32) -> vec2<f32> {
    var uv = vec2<f32>(dot(layer.tc_matrix.xy, base), dot(layer.tc_matrix.zw, base))
        + layer.tc_offset.xy;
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

fn sky_blend_factor(code: u32, src: vec4<f32>, dst: vec4<f32>) -> vec4<f32> {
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

// id Tech 3 `waveForm_t`, clamped to [0, 1] (mirrors `q3_wave` in `q3_enhanced.wgsl`).
fn sky_wave(func: u32, wave: vec4<f32>, time_sec: f32) -> f32 {
    let raw = wave.z + time_sec * wave.w;
    let t = raw - floor(raw);
    var v = 0.0;
    switch func {
        case Q3_WAVE_SIN: {
            v = sin(t * TAU);
        }
        case Q3_WAVE_TRIANGLE: {
            if t < 0.25 {
                v = 4.0 * t;
            } else if t < 0.75 {
                v = 2.0 - 4.0 * t;
            } else {
                v = 4.0 * t - 4.0;
            }
        }
        case Q3_WAVE_SQUARE: {
            v = select(-1.0, 1.0, t < 0.5);
        }
        case Q3_WAVE_SAWTOOTH: {
            v = t;
        }
        case Q3_WAVE_INVERSE_SAWTOOTH: {
            v = 1.0 - t;
        }
        default: {
            return 1.0;
        }
    }
    return clamp(wave.x + wave.y * v, 0.0, 1.0);
}

// Fast sRGB -> linear decode (mirrors `q3_srgb_decode_fast` in `q3_enhanced.wgsl`) so Q3 sky
// stage `rgbGen` values authored in display space (e.g. `sd_batterysky`'s `rgbGen const (0.4 0.4 0.4)`
// horizon mask) match display-space global fog (`sd_batteryfog` `fogparms (0.4 0.4 0.4)`).
fn sky_srgb_decode(c: vec3<f32>) -> vec3<f32> {
    let y = max(c, vec3<f32>(0.0));
    let mid = y * (y * (y * 0.305306011 + vec3<f32>(0.682171111)) + vec3<f32>(0.012522878));
    let u = vec3<f32>(1.0) + (y - vec3<f32>(1.0)) * (1.2 / 1.055);
    let hi = u * u;
    let curve = select(mid, hi, y > vec3<f32>(1.0));
    return select(curve, y / 12.92, y <= vec3<f32>(0.04045));
}

// Layer `rgbGen` / `alphaGen` multiplier: CPU-baked constant / noise terms, GPU waves.
fn sky_layer_color(
    layer: SkyLayer,
    funcs: u32,
    rgb_wave: vec4<f32>,
    alpha_wave: vec4<f32>,
    time_sec: f32,
) -> vec4<f32> {
    var c = layer.color;
    let rgb_func = funcs & 0xFu;
    if rgb_func != 0u {
        c = vec4<f32>(vec3<f32>(sky_wave(rgb_func, rgb_wave, time_sec)), c.a);
    }
    let alpha_func = (funcs >> 4u) & 0xFu;
    if alpha_func != 0u {
        c.a = sky_wave(alpha_func, alpha_wave, time_sec);
    }
    return vec4<f32>(sky_srgb_decode(c.rgb), c.a);
}

// `r_gamma` / `r_intensity` for SDR (Classic) cameras: the exact grading of `q3_sdr_grade` in
// `q3_enhanced.wgsl` (Bevy's `sectional_color_grading`), so the sky matches world surfaces.
fn sky_sdr_grade(in_rgb: vec3<f32>) -> vec3<f32> {
    let cg = view.color_grading;
    var color = max(in_rgb, vec3<f32>(0.0));
    let level = (color.r + color.g + color.b) / 3.0;
    var levels = vec3<f32>(0.0);
    let midtone_range = cg.midtone_range;
    if level < midtone_range.x - 0.1 {
        levels.x = 1.0;
    } else if level < midtone_range.x + 0.1 {
        levels.y = ((level - midtone_range.x) * 5.0) + 0.5;
        levels.x = 1.0 - levels.y;
    } else if level < midtone_range.y - 0.1 {
        levels.y = 1.0;
    } else if level < midtone_range.y + 0.1 {
        levels.z = ((level - midtone_range.y) * 5.0) + 0.5;
        levels.y = 1.0 - levels.z;
    } else {
        levels.z = 1.0;
    }
    let contrast = dot(levels, cg.contrast);
    let saturation = dot(levels, cg.saturation);
    let gamma = dot(levels, cg.gamma);
    let gain = dot(levels, cg.gain);
    let lift = dot(levels, cg.lift);
    let luma = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
    color = luma + saturation * (color - luma);
    color = 0.5 + (color - 0.5) * contrast;
    let cdl = color * gain + lift;
    let safe_gamma = max(gamma, 1e-4);
    color = pow(abs(cdl), vec3<f32>(1.0 / safe_gamma)) * sign(cdl);
    color = color * exp2(cg.exposure);
    return max(color, vec3<f32>(0.0));
}

fn sky_hash31(p_in: vec3<f32>) -> f32 {
    var p = fract(p_in * vec3<f32>(0.1031, 0.1030, 0.0973));
    p += dot(p, p.yxz + vec3<f32>(33.33));
    return fract((p.x + p.y) * p.z);
}

fn sky_hash33(p_in: vec3<f32>) -> vec3<f32> {
    var p = fract(p_in * vec3<f32>(0.1031, 0.1030, 0.0973));
    p += dot(p, p.yxz + vec3<f32>(33.33));
    return fract((p.xxy + p.yxx) * p.zyx);
}

fn sky_noise3(p: vec3<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (vec3<f32>(3.0) - 2.0 * f);
    let n000 = sky_hash31(i + vec3<f32>(0.0, 0.0, 0.0));
    let n100 = sky_hash31(i + vec3<f32>(1.0, 0.0, 0.0));
    let n010 = sky_hash31(i + vec3<f32>(0.0, 1.0, 0.0));
    let n110 = sky_hash31(i + vec3<f32>(1.0, 1.0, 0.0));
    let n001 = sky_hash31(i + vec3<f32>(0.0, 0.0, 1.0));
    let n101 = sky_hash31(i + vec3<f32>(1.0, 0.0, 1.0));
    let n011 = sky_hash31(i + vec3<f32>(0.0, 1.0, 1.0));
    let n111 = sky_hash31(i + vec3<f32>(1.0, 1.0, 1.0));
    let nx00 = mix(n000, n100, u.x);
    let nx10 = mix(n010, n110, u.x);
    let nx01 = mix(n001, n101, u.x);
    let nx11 = mix(n011, n111, u.x);
    return mix(mix(nx00, nx10, u.y), mix(nx01, nx11, u.y), u.z);
}

fn sky_fbm3(p_in: vec3<f32>) -> f32 {
    var p = p_in;
    var acc = 0.0;
    var amp = 0.5;
    for (var i = 0; i < 4; i = i + 1) {
        acc += sky_noise3(p) * amp;
        p = p * 2.07 + vec3<f32>(13.7, 7.3, 19.1);
        amp *= 0.5;
    }
    return acc;
}

// Cellular impact craters on the unit lunar sphere. Returns `vec2(albedo_delta, relief_shade)`.
fn sky_moon_craters(p: vec3<f32>, scale: f32, light_dir: vec3<f32>) -> vec2<f32> {
    let sp = p * scale;
    let cell = floor(sp);
    let frac_p = fract(sp);
    var best_d = 10.0;
    var best_diff = vec3<f32>(0.0);
    var best_seed = 0.0;
    for (var oz = -1; oz <= 1; oz = oz + 1) {
        for (var oy = -1; oy <= 1; oy = oy + 1) {
            for (var ox = -1; ox <= 1; ox = ox + 1) {
                let nb = vec3<f32>(f32(ox), f32(oy), f32(oz));
                let cid = cell + nb;
                let rnd = sky_hash33(cid);
                let center = nb + vec3<f32>(0.18) + rnd * 0.64;
                let diff = frac_p - center;
                let d = length(diff);
                if d < best_d {
                    best_d = d;
                    best_diff = diff;
                    best_seed = rnd.x;
                }
            }
        }
    }
    if best_seed < 0.38 {
        return vec2<f32>(0.0);
    }
    let radius = mix(0.18, 0.42, (best_seed - 0.38) / 0.62);
    let norm_d = best_d / max(radius, 1e-4);
    let rim_x = (norm_d - 0.96) * 5.2;
    let rim = exp(-(rim_x * rim_x));
    let bowl = 1.0 - smoothstep(0.0, 0.92, norm_d);
    let wall_dir = best_diff / max(best_d, 1e-4);
    let slope_mask = smoothstep(0.15, 0.88, norm_d) * (1.0 - smoothstep(0.92, 1.18, norm_d));
    let shade = -dot(wall_dir, light_dir) * slope_mask;
    let albedo_delta = rim * 0.14 - bowl * 0.11;
    return vec2<f32>(albedo_delta, shade);
}

// Procedural night-sky moon with basaltic maria, highland regolith, impact craters, subtle
// waxing-gibbous 3D shading, star occlusion, and a delicate cool lunar corona.
fn sky_eval_moon(
    dir: vec3<f32>,
    moon_dir: vec3<f32>,
    moon_tint: vec3<f32>,
    sky_col: vec3<f32>,
    strength: f32,
) -> vec3<f32> {
    let sun_dot = max(dot(dir, moon_dir), 0.0);
    let ref_up = select(
        vec3<f32>(0.0, 0.0, 1.0),
        vec3<f32>(1.0, 0.0, 0.0),
        abs(moon_dir.z) > 0.95,
    );
    let m_right = normalize(cross(moon_dir, ref_up));
    let m_up = cross(m_right, moon_dir);
    let moon_radius = 0.032;
    let disc_uv = vec2<f32>(dot(dir, m_right), dot(dir, m_up)) / moon_radius;
    let r = length(disc_uv);
    // Evaluate screen-space derivative in uniform control flow before branching on `r`.
    let aa = clamp(fwidth(r) * 1.15, 0.008, 0.08);
    let disc_mask = select(0.0, 1.0 - smoothstep(1.0 - aa, 1.0 + aa, r), sun_dot > 0.9);

    let tint_max = max(max(moon_tint.r, moon_tint.g), max(moon_tint.b, 1e-4));
    let tint_norm = moon_tint / tint_max;
    let moon_hue = mix(vec3<f32>(0.96, 0.97, 1.00), tint_norm, 0.22);
    let halo_hue = mix(vec3<f32>(0.42, 0.56, 0.84), tint_norm, 0.42);

    var out_rgb = sky_col;
    if disc_mask > 0.001 {
        let clamped_r = min(r, 0.998);
        let nz = sqrt(max(1.0 - clamped_r * clamped_r, 0.0));
        let p = vec3<f32>(disc_uv.x, disc_uv.y, nz);

        let warp = vec3<f32>(
            sky_fbm3(p * 2.1 + vec3<f32>(1.7, 3.2, 0.9)),
            sky_fbm3(p * 2.1 + vec3<f32>(5.3, 1.4, 4.1)),
            sky_fbm3(p * 2.1 + vec3<f32>(2.9, 6.1, 2.3)),
        ) - vec3<f32>(0.5);
        let maria_field = sky_fbm3((p + warp * 0.42) * 2.35 + vec3<f32>(0.8, -0.5, 1.4))
            + p.y * 0.14 - p.x * 0.08;
        let maria_mask = smoothstep(0.45, 0.65, maria_field);

        let mid_tex = sky_fbm3(p * 7.5 + vec3<f32>(11.2, 4.7, 8.3));
        let fine_tex = sky_noise3(p * 22.0 + vec3<f32>(3.1, 17.4, 6.9));
        let moon_light_dir = normalize(vec3<f32>(0.34, 0.22, 0.91));
        let craters_med = sky_moon_craters(p, 4.4, moon_light_dir);
        let craters_sm = sky_moon_craters(p + vec3<f32>(5.1, 2.7, 8.9), 10.5, moon_light_dir);
        let crater_albedo = craters_med.x * 0.78 + craters_sm.x * 0.52;
        let crater_shade = craters_med.y * 0.75 + craters_sm.y * 0.45;

        var albedo = mix(0.95, 0.38, maria_mask);
        albedo *= mix(0.84, 1.14, mid_tex);
        albedo *= mix(0.92, 1.08, fine_tex);
        albedo = clamp(albedo + crater_albedo, 0.22, 1.18);

        let ndotl = max(dot(p, moon_light_dir), 0.0);
        let limb = pow(max(nz, 1e-4), 0.26);
        let phase_shade = mix(0.18, 1.0, smoothstep(0.0, 0.54, ndotl)) * (0.72 + 0.28 * limb);
        let relief = clamp(1.0 + crater_shade * 0.32, 0.70, 1.30);

        let maria_tint = vec3<f32>(0.76, 0.82, 0.92);
        let highland_tint = vec3<f32>(1.02, 0.99, 0.94);
        let surface_tint = mix(highland_tint, maria_tint, maria_mask) * moon_hue;
        let moon_rgb = surface_tint * (albedo * phase_shade * relief * 1.18);
        // Occlude background stars behind the solid lunar disc while preserving subtle earthshine/haze.
        out_rgb = mix(out_rgb, moon_rgb + sky_col * 0.08, disc_mask * clamp(strength, 0.0, 1.0));
    }

    let glow_wide = pow(sun_dot, 14.0) * 0.05 + pow(sun_dot, 72.0) * 0.10;
    let glow_tight = pow(sun_dot, 420.0) * 0.22;
    let limb_aureole = select(
        0.0,
        exp(-max(r - 0.95, 0.0) * 5.5) * 0.18 * (1.0 - disc_mask * 0.85),
        sun_dot > 0.9,
    );
    out_rgb += halo_hue * ((glow_wide + glow_tight) * (1.0 - disc_mask * 0.75) + limb_aureole) * strength;
    return out_rgb;
}

// Angular radius of the drawn solar disc (rad): ~2.2x the real 0.267 deg so it still reads as a
// disc at ET FOVs, yet small enough that its HDR core (not a flat sticker) carries the glare.
const SUN_ANGULAR_RADIUS: f32 = 0.0102;
// Unveiled disc radiance relative to the map sun colour (linear HDR, pre-tonemap).
const SUN_DISC_RADIANCE: f32 = 36.0;
const SKY_INV_4PI: f32 = 0.07957747;
// Zenith optical depth per channel (Rayleigh + light aerosol at ~610 / 550 / 465 nm).
const SUN_ZENITH_TAU: vec3<f32> = vec3<f32>(0.045, 0.085, 0.175);
// Per-channel solar limb-darkening coefficients (blue darkens more toward the limb).
const SUN_LIMB_U: vec3<f32> = vec3<f32>(0.47, 0.58, 0.72);

// Henyey-Greenstein phase function (normalized over the sphere).
fn sky_hg_phase(cos_t: f32, g: f32) -> f32 {
    let g2 = g * g;
    let denom = max(1.0 + g2 - 2.0 * g * cos_t, 1e-5);
    return (1.0 - g2) * SKY_INV_4PI / (denom * sqrt(denom));
}

// Cornette-Shanks aerosol (Mie) phase function.
fn sky_cs_phase(cos_t: f32, g: f32) -> f32 {
    let g2 = g * g;
    let denom = max(1.0 + g2 - 2.0 * g * cos_t, 1e-5);
    return 3.0 * SKY_INV_4PI * 0.5 * (1.0 - g2) * (1.0 + cos_t * cos_t)
        / ((2.0 + g2) * denom * sqrt(denom));
}

// Kasten-Young relative optical airmass for a solar elevation of `sin_elev` (clamped at the
// horizon so a sun on or just below it stays a deep red, not black).
fn sky_sun_airmass(sin_elev: f32) -> f32 {
    let h_deg = max(degrees(asin(clamp(sin_elev, -1.0, 1.0))), 0.0);
    return min(1.0 / (sin(radians(h_deg)) + 0.50572 * pow(h_deg + 6.07995, -1.6364)), 38.0);
}

// Physically motivated daytime `q3map_sun` (#201): a small limb-darkened HDR solar disc tinted by
// elevation-dependent atmospheric extinction, a clear-air aerosol aureole, and forward scattering
// through the cloud layers. `cloud_luma` (luminance of the composited cloud dome toward this
// direction) is the cloud optical-depth proxy: bright/thin breaks pass a crisp disc, a grey
// overcast veils it into a soft dimmed disc inside a wide silver glow, and dark storm decks hide
// it entirely. Returns linear radiance to add (scaled by the halo strength by the caller).
fn sky_eval_sun(dir: vec3<f32>, sun_dir: vec3<f32>, sun_tint: vec3<f32>, cloud_luma: f32) -> vec3<f32> {
    let cos_t = dot(dir, sun_dir);
    // atan2(|a x b|, a . b) keeps full precision near the disc where acos(cos) collapses.
    let theta = atan2(length(cross(dir, sun_dir)), cos_t);
    let r = theta / SUN_ANGULAR_RADIUS;
    // Derivative in uniform control flow (callers branch only on uniforms).
    let aa = clamp(fwidth(r) * 1.2, 0.02, 0.8);

    let tint_max = max(max(sun_tint.r, sun_tint.g), max(sun_tint.b, 1e-4));
    let tint = sun_tint / tint_max;
    let airmass = sky_sun_airmass(sun_dir.z);
    let extinction = exp(-SUN_ZENITH_TAU * max(airmass - 1.0, 0.0));
    let sun_col = tint * extinction;

    // Cloud optical depth along the sun ray, calibrated on stock ET cloud domes (linear luma:
    // Fuel Dump's grey overcast has a median ~0.11, dark storm patches ~0.03, bright breaks
    // 0.3+): breaks pass the full disc, grey overcast a clearly visible veiled disc (~12%),
    // dark decks only a faint glow (~3%).
    let veil = pow(1.0 - smoothstep(0.02, 0.32, cloud_luma), 1.5);
    let thin = 1.0 - veil;
    let direct = exp(-3.5 * veil);

    // Disc: limb darkened, edge softened by cloud diffusion.
    let soft = mix(aa, 0.55, smoothstep(0.1, 0.8, veil));
    let disc = 1.0 - smoothstep(1.0 - soft, 1.0 + soft, r);
    let rc = min(r, 1.0);
    let mu = sqrt(max(1.0 - rc * rc, 0.0));
    let limb = vec3<f32>(1.0) - SUN_LIMB_U * (1.0 - mu);
    let disc_rad = sun_col * limb * (disc * direct * SUN_DISC_RADIANCE);

    // Clear-air circumsolar aureole (aerosol Mie), attenuated by the same cloud transmittance.
    let aureole = sun_col * (sky_cs_phase(cos_t, 0.76) * 0.055 * mix(direct, 1.0, 0.25));

    // Forward scattering inside the cloud deck: a tight bright corona for thin veils that
    // widens and dims as multiple scattering takes over in thicker cloud.
    let g_cloud = mix(0.88, 0.62, smoothstep(0.2, 0.9, veil));
    let scatter_amt = (1.0 - direct) * mix(0.25, 1.0, thin);
    let cloud_glow = sun_col * (sky_hg_phase(cos_t, g_cloud) * 0.11 * scatter_amt);

    return disc_rad + aureole + cloud_glow;
}

fn sky_apply_layer(
    layer: SkyLayer,
    layer_color: vec4<f32>,
    texel: vec4<f32>,
    dst: vec4<f32>,
) -> vec4<f32> {
    if (layer.modes.z & Q3_LAYER_ACTIVE) == 0u {
        return dst;
    }
    let src = texel * layer_color;
    let fs = sky_blend_factor(layer.modes.x, src, dst);
    let fd = sky_blend_factor(layer.modes.y, src, dst);
    return clamp(src * fs + dst * fd, vec4<f32>(0.0), vec4<f32>(1.0));
}

@vertex
fn vertex(vertex_in: Vertex) -> VertexOutput {
    var out: VertexOutput;
    let vertex = decompress_vertex(vertex_in, vertex_in.instance_index);
    let world_from_local = mesh_functions::get_world_from_local(vertex_in.instance_index);
    var world_position = mesh_functions::mesh_position_local_to_world(
        world_from_local,
        vec4<f32>(vertex.position, 1.0),
    );
    if (sky.flags & SKY_FLAG_VIEW_CENTRED) != 0u {
        world_position = vec4<f32>(
            view.world_position + normalize(vertex.position) * SKY_VIEW_RADIUS,
            1.0,
        );
    } else if (sky.flags & SKY_FLAG_RADIAL) != 0u {
        let ray = world_position.xyz - view.world_position;
        let dist = max(length(ray), 1e-3);
        world_position = vec4<f32>(
            view.world_position + ray * max(1.0, SKY_FACE_RADIUS / dist),
            1.0,
        );
    }
    out.world_position = world_position;
    out.position = position_world_to_clip(world_position.xyz);
@if(VERTEX_NORMALS)
    out.world_normal = mesh_functions::mesh_normal_local_to_world(
        vertex.normal,
        vertex_in.instance_index
    );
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

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    var color = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    if (sky.flags & SKY_FLAG_PORTAL) != 0u {
        let screen_uv = (in.position.xy - view.viewport.xy) / max(view.viewport.zw, vec2<f32>(1.0));
        let portal = textureSampleLevel(sky_portal_texture, sky_portal_sampler, screen_uv, 0.0);
        color = vec4<f32>(portal.rgb, 1.0);
    } else if (sky.flags & SKY_FLAG_FAST) != 0u {
        color = vec4<f32>(sky.fog.rgb, 1.0);
    } else {
        if (sky.flags & SKY_FLAG_CLEAR_FOG) != 0u {
            color = vec4<f32>(sky.fog.rgb, 1.0);
        }
        let time_sec = select(globals.time, sky.params.x, sky.params.x >= 0.0);
        let dir = normalize(sky_bevy_to_et(in.world_position.xyz - view.world_position));
        let side_st = sky_side_st(dir);

        if (sky.flags & SKY_FLAG_FARBOX) != 0u {
            let farbox = textureSampleLevel(
                sky_farbox_texture,
                sky_farbox_sampler,
                sky_farbox_uv(side_st, sky.params.z),
                0.0,
            );
            color = vec4<f32>(farbox.rgb, 1.0);
        }

        let any_cloud_layer = ((sky.layers[0].modes.z | sky.layers[1].modes.z | sky.layers[2].modes.z)
            & Q3_LAYER_ACTIVE) != 0u;
        if sky.params.w > 0.5 && any_cloud_layer {
            // The cloud dome never covers the bottom face (`side == 5`). Texture coordinates
            // and their screen derivatives are evaluated in uniform control flow; the
            // explicit-gradient samples (identical filtering to `textureSample`) then only run
            // where clouds are drawn (#213).
            let draw_clouds = u32(side_st.x + 0.5) != 5u;
            let cloud = sky_cloud_tc(dir, sky.params.y);
            if (sky.layers[0].modes.z & Q3_LAYER_ACTIVE) != 0u {
                let uv0 = sky_layer_uv(sky.layers[0], cloud, time_sec);
                let ddx0 = dpdx(uv0);
                let ddy0 = dpdy(uv0);
                if draw_clouds {
                    let t0 = textureSampleGrad(
                        sky_layer0_texture,
                        sky_layer0_sampler,
                        uv0,
                        ddx0,
                        ddy0,
                    );
                    let c0 = sky_layer_color(
                        sky.layers[0],
                        sky.wave_funcs[0],
                        sky.rgb_waves[0],
                        sky.alpha_waves[0],
                        time_sec,
                    );
                    color = sky_apply_layer(sky.layers[0], c0, t0, color);
                }
            }
            if (sky.layers[1].modes.z & Q3_LAYER_ACTIVE) != 0u {
                let uv1 = sky_layer_uv(sky.layers[1], cloud, time_sec);
                let ddx1 = dpdx(uv1);
                let ddy1 = dpdy(uv1);
                if draw_clouds {
                    let t1 = textureSampleGrad(
                        sky_layer1_texture,
                        sky_layer1_sampler,
                        uv1,
                        ddx1,
                        ddy1,
                    );
                    let c1 = sky_layer_color(
                        sky.layers[1],
                        sky.wave_funcs[1],
                        sky.rgb_waves[1],
                        sky.alpha_waves[1],
                        time_sec,
                    );
                    color = sky_apply_layer(sky.layers[1], c1, t1, color);
                }
            }
            if (sky.layers[2].modes.z & Q3_LAYER_ACTIVE) != 0u {
                let uv2 = sky_layer_uv(sky.layers[2], cloud, time_sec);
                let ddx2 = dpdx(uv2);
                let ddy2 = dpdy(uv2);
                if draw_clouds {
                    let t2 = textureSampleGrad(
                        sky_layer2_texture,
                        sky_layer2_sampler,
                        uv2,
                        ddx2,
                        ddy2,
                    );
                    let c2 = sky_layer_color(
                        sky.layers[2],
                        sky.wave_funcs[2],
                        sky.rgb_waves[2],
                        sky.alpha_waves[2],
                        time_sec,
                    );
                    color = sky_apply_layer(sky.layers[2], c2, t2, color);
                }
            }
        }

        // `skyParms` nearbox (`DrawSkyBoxInner`): alpha-blended over the cloud layers.
        if (sky.flags & SKY_FLAG_NEARBOX) != 0u {
            let nearbox = textureSampleLevel(
                sky_nearbox_texture,
                sky_nearbox_sampler,
                sky_farbox_uv(side_st, sky.exp_sun_color.w),
                0.0,
            );
            color = vec4<f32>(mix(color.rgb, nearbox.rgb, nearbox.a), 1.0);
        }

        if (sky.flags & SKY_FLAG_FOG) != 0u {
            let a = abs(dir);
            let z = SKY_FOG_BOX / max(max(a.x, a.y), max(a.z, 1e-4));
            let f = clamp(1.0 - exp(-min(sky.fog.a, 1.0) * z), 0.0, 1.0);
            color = vec4<f32>(mix(color.rgb, sky.fog.rgb, f), 1.0);
        }

        // #201 Opt-in Visual Lab sky-to-fog horizon blending & cloud-veiled q3map_sun Mie halo.
        if (sky.flags & SKY_FLAG_EXP_ATMOSPHERE) != 0u {
            let cloud_luma = dot(color.rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
            let horizon_band = pow(1.0 - clamp(max(dir.z, 0.0) / 0.36, 0.0, 1.0), 2.1) * sky.exp_horizon.a;
            color = vec4<f32>(mix(color.rgb, sky.exp_horizon.rgb, clamp(horizon_band, 0.0, 0.78)), 1.0);

            if sky.exp_sun.w > 0.001 {
                let sun_dir = normalize(sky.exp_sun.xyz);
                let above_horizon = smoothstep(-0.02, 0.06, dir.z);
                if (sky.flags & SKY_FLAG_MOON) != 0u {
                    let moon_rgb = sky_eval_moon(
                        dir,
                        sun_dir,
                        sky.exp_sun_color.rgb,
                        color.rgb,
                        sky.exp_sun.w,
                    );
                    color = vec4<f32>(mix(color.rgb, moon_rgb, above_horizon), 1.0);
                } else {
                    color = vec4<f32>(
                        color.rgb
                            + sky_eval_sun(dir, sun_dir, sky.exp_sun_color.rgb, cloud_luma)
                                * (sky.exp_sun.w * above_horizon),
                        1.0,
                    );
                }
            }
        }
    }
    color.a = 1.0;
    if (sky.flags & SKY_FLAG_SDR_GRADING) != 0u {
        color = vec4<f32>(sky_sdr_grade(color.rgb), 1.0);
    }

    if (sky.flags & SKY_FLAG_BLIZZARD) != 0u {
        // Grade the sky before mixing so the ridgeline and opaque fog agree.
        let elevation = normalize(in.world_position.xyz - view.world_position).y;
        let clear = 0.78 * smoothstep(0.20, 0.88, elevation);
        color = vec4<f32>(mix(color.rgb, sky.fog.rgb, (1.0 - clear) * sky.fog.a), 1.0);
    }

@if(TONEMAP_IN_SHADER) {
    color = tone_mapping(color, view.color_grading);
}
    return color;
}
