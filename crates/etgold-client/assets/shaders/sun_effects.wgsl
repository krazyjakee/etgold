// ETGold daytime sun effects post-process (`r_expSkyAtmosphere`, daytime `q3map_sun` maps).
//
// Runs on the linear HDR scene colour after bloom and before tonemapping in three passes
// (fullscreen triangle):
//
// 1. Visibility pass (`visibility_fragment`, 1x1 `Rgba16Float`, once per frame):
//    A small golden-angle disc of scene-depth taps around the projected sun tells how much of the
//    solar disc is unoccluded sky, and the sky radiance under those taps (the limb-darkened,
//    cloud-veiled HDR disc drawn by `q3_sky.wgsl`) how bright it still is after the cloud deck.
//    Outputs `(source, sky_ref, shaft_w, brightness)` once per frame instead of per pixel.
// 2. Crepuscular rays pass (`shafts_fragment`, half-resolution `Rg16Float`):
//    Screen-space radial march toward the sun accumulating bright *sky* samples only (scene depth
//    beyond the sky radius), so towers, trusses, trees and ridges cut dark shafts through
//    forward-scattered light. Weighted by a forward-scattering phase and jittered per half-res
//    pixel, writing `(shaft_intensity, log2_depth_key)` for depth-aware upsampling.
// 3. Composite pass (`composite_fragment`, full-resolution HDR target):
//    Depth-aware bilateral upsample of the half-res shaft buffer (preventing foreground silhouette
//    halos), plus veiling glare (eye/lens point-spread function) and faint chromatic lens ghosts
//    mirrored through the frame centre.

import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput;

const RAY_STEPS: u32 = 16u;
// Exact reciprocal of `sum_{i=0}^{RAY_STEPS-1} 0.955^i = (1 - 0.955^16) / (1 - 0.955)`.
const SHAFT_NORM_INV: f32 = 0.086320924;
const VIS_TAPS: u32 = 12u;
const GOLDEN_ANGLE: f32 = 2.3999632;
const LUMA: vec3<f32> = vec3<f32>(0.2126, 0.7152, 0.0722);
const OFFSCREEN_UV_MARGIN: f32 = 0.35;
const BILATERAL_DEPTH_SHARPNESS: f32 = 6.0;

struct SunEffectsPost {
    // xyz = unit direction toward the sun in view space, w = master strength (0..1).
    sun_view: vec4<f32>,
    // rgb = extinction-tinted linear sun colour (max channel 1), a = sun disc radiance the sky
    // shader draws when unveiled (normalizes the measured sky radiance at the sun).
    sun_color: vec4<f32>,
    // x = tan(fov_x / 2), y = tan(fov_y / 2), z = near plane (infinite reverse-Z), w = minimum
    // ray distance (Bevy units) treated as sky.
    proj: vec4<f32>,
    // x = shaft strength, y = glare strength, z = lens ghost strength, w = sun angular radius.
    params: vec4<f32>,
};

@group(0) @binding(0) var screen_texture: texture_2d<f32>;
@group(0) @binding(1) var screen_sampler: sampler;
@group(0) @binding(2) var<uniform> sun: SunEffectsPost;
@if(MULTISAMPLED)
@group(0) @binding(3) var depth_texture: texture_depth_multisampled_2d;
@else
@group(0) @binding(3) var depth_texture: texture_depth_2d;

@if(HAS_VISIBILITY_TEX)
@group(0) @binding(4) var visibility_texture: texture_2d<f32>;

@if(HAS_SHAFTS_TEX)
@group(0) @binding(5) var shafts_texture: texture_2d<f32>;

fn view_ray(uv: vec2<f32>) -> vec3<f32> {
    let ndc = vec2<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    return vec3<f32>(ndc.x * sun.proj.x, ndc.y * sun.proj.y, -1.0);
}

fn project_sun_uv(s: vec3<f32>) -> vec2<f32> {
    let sun_ndc = vec2<f32>(s.x / (-s.z) / sun.proj.x, s.y / (-s.z) / sun.proj.y);
    return vec2<f32>(sun_ndc.x * 0.5 + 0.5, 0.5 - sun_ndc.y * 0.5);
}

fn sun_on_screen_weight(sun_uv: vec2<f32>) -> f32 {
    let outside = max(max(-sun_uv.x, sun_uv.x - 1.0), max(-sun_uv.y, sun_uv.y - 1.0));
    return 1.0 - smoothstep(0.0, OFFSCREEN_UV_MARGIN, outside);
}

// Sentinel log2 depth key for sky pixels: separated by +2.0 above the farthest world geometry
// so distant skyline silhouettes never bleed across bilateral upsample edges.
fn sky_depth_key() -> f32 {
    return log2(max(sun.proj.w, 1.0)) + 2.0;
}

// Encodes scale-invariant log2 linear ray distance for depth-aware bilateral upsampling
// (or `sky_depth_key()` when reverse-Z depth is cleared / beyond `sun.proj.w`).
fn ray_depth_key(uv: vec2<f32>, dims: vec2<f32>) -> f32 {
    let c = clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0));
    let px = vec2<i32>(min(c * dims, dims - vec2<f32>(1.0)));
    let d = textureLoad(depth_texture, px, 0);
    let sky_key = sky_depth_key();
    if d <= 1e-9 {
        return sky_key;
    }
    let dist = max(sun.proj.z, 1e-3) / d * length(view_ray(c));
    if dist >= sun.proj.w {
        return sky_key;
    }
    return log2(max(dist, 0.25));
}

// Whether the scene at `uv` is sky: reverse-Z depth 0 (cleared) or a ray distance beyond every
// world surface (the sky is drawn at >= `SKY_FACE_RADIUS`, see `render/sky.rs`).
fn is_sky(uv: vec2<f32>, dims: vec2<f32>) -> bool {
    let c = clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0));
    let px = vec2<i32>(min(c * dims, dims - vec2<f32>(1.0)));
    let d = textureLoad(depth_texture, px, 0);
    if d <= 1e-9 {
        return true;
    }
    let dist = max(sun.proj.z, 1e-3) / d * length(view_ray(c));
    return dist >= sun.proj.w;
}

// Interleaved gradient noise (Jimenez 2014) for per-pixel ray-march jitter.
fn ign(p: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
}

fn ghost(uv: vec2<f32>, center: vec2<f32>, radius: f32, aspect: f32) -> f32 {
    let d = length((uv - center) * vec2<f32>(aspect, 1.0));
    let body = 1.0 - smoothstep(radius * 0.7, radius, d);
    let rim = smoothstep(radius * 0.55, radius * 0.92, d);
    return body * (0.55 + 0.45 * rim);
}

// Pass 1 (1x1 Rgba16Float): compute solar disc visibility and cloud-veiled brightness once/frame.
@if(PASS_VISIBILITY)
@fragment
fn visibility_fragment(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let strength = sun.sun_view.w;
    let s = sun.sun_view.xyz;
    if strength <= 0.0 || s.z > -0.05 {
        return vec4<f32>(0.0, 0.05, 0.0, 0.0);
    }
    let sun_uv = project_sun_uv(s);
    let on_screen = sun_on_screen_weight(sun_uv);
    if on_screen <= 0.0 {
        return vec4<f32>(0.0, 0.05, 0.0, 0.0);
    }

    let dims = vec2<f32>(textureDimensions(depth_texture));
    // Visibility and veiled brightness of the solar disc (taps over ~1.6 disc radii).
    let ang = sun.params.w;
    let tap_r = vec2<f32>(
        ang * 1.6 / (2.0 * sun.proj.x * -s.z),
        ang * 1.6 / (2.0 * sun.proj.y * -s.z),
    );
    var vis = 0.0;
    var sky_rad = 0.0;
    for (var i = 0u; i < VIS_TAPS; i += 1u) {
        let fi = f32(i) + 0.5;
        let rr = sqrt(fi / f32(VIS_TAPS));
        let a = fi * GOLDEN_ANGLE;
        let tap = sun_uv + vec2<f32>(cos(a), sin(a)) * rr * tap_r;
        if is_sky(tap, dims) {
            vis += 1.0;
            let c = clamp(tap, vec2<f32>(0.0), vec2<f32>(1.0));
            sky_rad += dot(textureSampleLevel(screen_texture, screen_sampler, c, 0.0).rgb, LUMA);
        }
    }
    let vis_frac = vis / f32(VIS_TAPS);
    // How much of the unveiled HDR disc survives the clouds (1 = clear sky, ~0 = storm deck),
    // on a perceptual (sqrt) scale so a veiled overcast sun still glares visibly.
    let ratio = sky_rad / max(vis, 1.0) / max(sun.sun_color.a * 0.3, 1e-3);
    let brightness = sqrt(clamp(ratio, 0.0, 1.0));
    let source = vis_frac * brightness * on_screen * strength;
    // Reference cloud/sky luminance for the shaft modulation (disc excluded by the cap).
    let sky_ref = clamp(sky_rad / max(vis, 1.0), 0.05, 1.0);
    let shaft_w = sun.params.x * strength * on_screen * mix(0.35, 1.0, brightness);
    return vec4<f32>(source, sky_ref, shaft_w, brightness);
}

// Pass 2 (half-res Rg16Float): crepuscular raymarch + log2 depth key for bilateral upsampling.
@if(PASS_SHAFTS)
@fragment
fn shafts_fragment(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(textureDimensions(depth_texture));
    let depth_key = ray_depth_key(in.uv, dims);

    let s = sun.sun_view.xyz;
    if sun.sun_view.w <= 0.0 || s.z > -0.05 {
        return vec4<f32>(0.0, depth_key, 0.0, 1.0);
    }

    let vis_data = textureLoad(visibility_texture, vec2<i32>(0, 0), 0);
    let sky_ref = vis_data.y;
    let shaft_w = vis_data.z;

    let dir = normalize(view_ray(in.uv));
    let cos_t = dot(dir, s);
    if shaft_w <= 1e-4 || cos_t <= 0.3 {
        return vec4<f32>(0.0, depth_key, 0.0, 1.0);
    }

    let sun_uv = project_sun_uv(s);
    let to_sun = sun_uv - in.uv;
    let delta = to_sun * (0.92 / f32(RAY_STEPS));
    var coord = in.uv + delta * ign(in.position.xy);
    var decay = 1.0;
    var acc = 0.0;
    for (var i = 0u; i < RAY_STEPS; i += 1u) {
        coord += delta;
        // In-scattering is proportional to the *unshadowed* part of the path toward the sun
        // (sky samples), lightly modulated by cloud brightness so the shafts carry the
        // cloud structure. Relative, not absolute, so dark ET skies still get shafts.
        if is_sky(coord, dims) {
            let c = clamp(coord, vec2<f32>(0.0), vec2<f32>(1.0));
            let l = dot(textureSampleLevel(screen_texture, screen_sampler, c, 0.0).rgb, LUMA);
            acc += (0.7 + 0.3 * min(l / max(sky_ref, 1e-3), 2.0)) * decay;
        }
        decay *= 0.955;
    }
    let phase_t = clamp((cos_t - 0.3) / 0.7, 0.0, 1.0);
    let phase = phase_t * phase_t * phase_t;
    let shaft = (acc * SHAFT_NORM_INV) * (phase * shaft_w);
    return vec4<f32>(shaft, depth_key, 0.0, 1.0);
}

// Depth-aware 2x2 bilateral upsample of the half-res shaft buffer (`.r` = shaft, `.g` = depth).
@if(HAS_SHAFTS_TEX)
fn sample_shaft_bilateral(uv: vec2<f32>, center_key: f32) -> f32 {
    let shaft_dims_u = textureDimensions(shafts_texture);
    let shaft_dims = vec2<f32>(shaft_dims_u);
    let max_px = vec2<i32>(shaft_dims_u) - vec2<i32>(1);
    let fpos = uv * shaft_dims - vec2<f32>(0.5);
    let base = vec2<i32>(floor(fpos));
    let f = clamp(fpos - floor(fpos), vec2<f32>(0.0), vec2<f32>(1.0));

    let p00 = clamp(base + vec2<i32>(0, 0), vec2<i32>(0), max_px);
    let p10 = clamp(base + vec2<i32>(1, 0), vec2<i32>(0), max_px);
    let p01 = clamp(base + vec2<i32>(0, 1), vec2<i32>(0), max_px);
    let p11 = clamp(base + vec2<i32>(1, 1), vec2<i32>(0), max_px);

    let s00 = textureLoad(shafts_texture, p00, 0).rg;
    let s10 = textureLoad(shafts_texture, p10, 0).rg;
    let s01 = textureLoad(shafts_texture, p01, 0).rg;
    let s11 = textureLoad(shafts_texture, p11, 0).rg;
    if max(max(s00.x, s10.x), max(s01.x, s11.x)) <= 1e-5 {
        return 0.0;
    }

    let sw00 = (1.0 - f.x) * (1.0 - f.y);
    let sw10 = f.x * (1.0 - f.y);
    let sw01 = (1.0 - f.x) * f.y;
    let sw11 = f.x * f.y;

    let d00 = abs(center_key - s00.y);
    let d10 = abs(center_key - s10.y);
    let d01 = abs(center_key - s01.y);
    let d11 = abs(center_key - s11.y);

    let w00 = sw00 * exp(-d00 * d00 * BILATERAL_DEPTH_SHARPNESS);
    let w10 = sw10 * exp(-d10 * d10 * BILATERAL_DEPTH_SHARPNESS);
    let w01 = sw01 * exp(-d01 * d01 * BILATERAL_DEPTH_SHARPNESS);
    let w11 = sw11 * exp(-d11 * d11 * BILATERAL_DEPTH_SHARPNESS);

    let w_sum = w00 + w10 + w01 + w11;
    if w_sum > 1e-4 {
        return (s00.x * w00 + s10.x * w10 + s01.x * w01 + s11.x * w11) / w_sum;
    }

    // Fallback when all four half-res taps lie on another depth layer (e.g. a 1px silhouette).
    var best_d = d00;
    var best_s = s00.x;
    if d10 < best_d {
        best_d = d10;
        best_s = s10.x;
    }
    if d01 < best_d {
        best_d = d01;
        best_s = s01.x;
    }
    if d11 < best_d {
        best_s = s11.x;
    }
    return best_s;
}

// Pass 3 (full-res HDR): bilateral shaft upsample + veiling glare + lens ghosts.
@if(PASS_COMPOSITE)
@fragment
fn composite_fragment(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let src = textureSample(screen_texture, screen_sampler, in.uv);
    let strength = sun.sun_view.w;
    let s = sun.sun_view.xyz;
    // Sun behind (or beside) the camera: nothing to draw.
    if strength <= 0.0 || s.z > -0.05 {
        return src;
    }
    let vis_data = textureLoad(visibility_texture, vec2<i32>(0, 0), 0);
    let source = vis_data.x;
    let shaft_w = vis_data.z;
    if shaft_w <= 1e-4 && source <= 1e-4 {
        return src;
    }

    var color = max(src.rgb, vec3<f32>(0.0));
    let aspect = sun.proj.x / max(sun.proj.y, 1e-4);
    let sun_uv = project_sun_uv(s);

    let dir = normalize(view_ray(in.uv));
    let cos_t = dot(dir, s);

    // 1. Bilaterally upsampled crepuscular rays (forward-scattering lobe; skipped far from sun).
    if shaft_w > 1e-4 && cos_t > 0.3 {
        let dims = vec2<f32>(textureDimensions(depth_texture));
        let center_key = ray_depth_key(in.uv, dims);
        let pixel_is_sky = center_key >= sky_depth_key() - 0.5;
        let shaft = sample_shaft_bilateral(in.uv, center_key);
        // Sky pixels already carry the in-sky aureole: keep shafts mostly on the occluded scene.
        let sky_scale = select(1.0, 0.4, pixel_is_sky);
        color += sun.sun_color.rgb * (shaft * sky_scale);
    }

    // 2. Veiling glare of the visible sun (eye / lens point-spread function).
    let glare_w = sun.params.y * source;
    if glare_w > 1e-4 {
        let theta_deg = degrees(atan2(length(cross(dir, s)), cos_t));
        let t2 = theta_deg * theta_deg;
        let psf = 1.6 / (1.0 + t2 * 6.0) + 0.16 / (1.0 + t2 * 0.08) + 0.025 / (1.0 + theta_deg * 0.2);
        color += sun.sun_color.rgb * (psf * glare_w);
    }

    // 3. Lens ghosts along the sun -> frame-centre axis (subtle, chromatic).
    let ghost_w = sun.params.z * source;
    if ghost_w > 1e-4 {
        let axis = vec2<f32>(0.5) - sun_uv;
        var g = vec3<f32>(0.0);
        g += vec3<f32>(0.55, 0.75, 1.00) * ghost(in.uv, sun_uv + axis * 0.55, 0.030, aspect);
        g += vec3<f32>(1.00, 0.82, 0.55) * ghost(in.uv, sun_uv + axis * 1.25, 0.065, aspect) * 0.6;
        g += vec3<f32>(0.65, 1.00, 0.78) * ghost(in.uv, sun_uv + axis * 1.60, 0.022, aspect);
        g += vec3<f32>(0.85, 0.70, 1.00) * ghost(in.uv, sun_uv + axis * 2.05, 0.110, aspect) * 0.35;
        color += g * sun.sun_color.rgb * ghost_w;
    }

    return vec4<f32>(color, src.a);
}
