// ETGold night lighting post-process (`r_expNightLighting`).
//
// Runs on the linear HDR scene colour after bloom and before tonemapping (fullscreen triangle):
//
// 1. Analytic single-scattering lamp glow: for up to 8 visible street-lamp / corona sources the
//    closed-form integral of inverse-square in-scattered radiance along the view ray gives the
//    soft misty halo real lamps have in night air, without volumetric shadow maps.
// 2. Mesopic / scotopic (Purkinje) vision: below the lamp-lit luminance range, colour drains
//    toward a rod-weighted, cool blue-grey response so moonlit stone reads cold and desaturated
//    while lamp pools keep their full warm colour.

import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput;

const MAX_LAMPS: u32 = 8u;
const HALF_PI: f32 = 1.5707964;

struct NightLightingPost {
    // x = Purkinje strength (0..1), y = mesopic low luminance, z = mesopic high luminance,
    // w = active lamp count.
    params: vec4<f32>,
    // rgb = luminance-normalized moonlight tint, a = moonlit midrange dimming (0..1).
    moon_tint: vec4<f32>,
    // x = tan(fov_x / 2), y = tan(fov_y / 2), z = maximum glow contribution, w = unused.
    proj: vec4<f32>,
    // xyz = lamp position in view space (Bevy units), w = minimum ray distance (bulb radius).
    lamp_pos: array<vec4<f32>, 8>,
    // rgb = lamp scattering radiance scale, a = unused.
    lamp_col: array<vec4<f32>, 8>,
};

@group(0) @binding(0) var screen_texture: texture_2d<f32>;
@group(0) @binding(1) var screen_sampler: sampler;
@group(0) @binding(2) var<uniform> night: NightLightingPost;

// In-scattered radiance of an isotropic point light along the view ray `dir` (unit, view space)
// from the eye to infinity: integral of 1 / (h^2 + (t - t0)^2) dt = (pi/2 + atan(t0 / h)) / h.
fn lamp_scatter(dir: vec3<f32>, lamp: vec4<f32>) -> f32 {
    let p = lamp.xyz;
    let t0 = dot(p, dir);
    let h2 = max(dot(p, p) - t0 * t0, lamp.w * lamp.w);
    let h = sqrt(h2);
    return (HALF_PI + atan(t0 / h)) / h;
}

@fragment
fn fragment(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let src = textureSample(screen_texture, screen_sampler, in.uv);
    var color = max(src.rgb, vec3<f32>(0.0));

    // 1. Lamp in-scattering (added before the vision response so the glow itself is warm).
    let lamp_count = min(u32(night.params.w), MAX_LAMPS);
    if lamp_count > 0u {
        let ndc = vec2<f32>(in.uv.x * 2.0 - 1.0, 1.0 - in.uv.y * 2.0);
        let dir = normalize(vec3<f32>(ndc.x * night.proj.x, ndc.y * night.proj.y, -1.0));
        var glow = vec3<f32>(0.0);
        for (var i = 0u; i < lamp_count; i += 1u) {
            glow += night.lamp_col[i].rgb * lamp_scatter(dir, night.lamp_pos[i]);
        }
        // Soft-clip so a lamp right in front of the eye never floods the frame.
        let cap = max(night.proj.z, 1e-3);
        glow = glow / (vec3<f32>(1.0) + glow / cap);
        color += glow;
    }

    // 2. Purkinje shift: rods dominate below the mesopic range, blue-weighted and colourless.
    let strength = night.params.x;
    if strength > 0.0 {
        let lum = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
        let rod = max(dot(color, vec3<f32>(0.04, 0.58, 0.38)), 0.0);
        let scotopic = night.moon_tint.rgb * rod;
        let s = (1.0 - smoothstep(night.params.y, night.params.z, lum)) * strength;
        color = mix(color, scotopic, s);

        // Dim the moonlit midrange (walls, cobbles under moonlight) while leaving deep shadows
        // (readability) and lamp pools (contrast) untouched: widens the lamp/moonlight ratio.
        // Monotonic: the 4x luminance ramp outpaces the <= 25% dimming ramp.
        let band = smoothstep(0.015, 0.06, lum) * (1.0 - smoothstep(0.15, night.params.z, lum));
        color *= 1.0 - night.moon_tint.a * band;
    }

    return vec4<f32>(color, src.a);
}
