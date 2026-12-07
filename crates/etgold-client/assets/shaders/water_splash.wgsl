// ETGold realistic water splash material (Bevy 0.20 WESL fragment shader; CPU side:
// `render/splash.rs`).
//
// Renders three physical splash layers on water surfaces (`r_expWaterSplashes`, graduated into
// `ET Gold` and bypassed in `Classic`):
// - Style 0 (Ripples): dispersive concentric capillary/gravity wave crests with organic azimuthal
//   perturbation, analytical radial normal slopes catching sun + sky specular glints, and subtle
//   darkened wave troughs.
// - Style 1 (Foam): animated dual-octave lacy whitewater breakup that boils near impact and
//   dissolves outward into perforated frothy filaments tinted by the map's water body.
// - Style 2 (Crown): short-lived 3D flaring liquid splash skirt whose jagged upper rim tears into
//   droplets with translucent water absorption, grazing Fresnel reflection, and frothy rim tips.

import bevy_pbr::render::{
    forward_io::VertexOutput,
    mesh_view_bindings::view,
};
@if(TONEMAP_IN_SHADER) import bevy_core_pipeline::tonemapping::tone_mapping;

struct WaterSplashUniform {
    // x = normalized age t (0..1), y = style (0 = ripples, 1 = foam, 2 = crown),
    // z = per-splash random seed, w = base alpha (0..1)
    params: vec4<f32>,
    // rgb = locally lit foam/highlight tint (linear), a = final world radius (Quake units)
    color: vec4<f32>,
    // rgb = map water body tint (linear), a = sun specular strength (0..1)
    water_tint: vec4<f32>,
    // xyz = normalized Bevy sun direction (toward sun), w = global fog opacity at splash (0..1)
    sun_dir: vec4<f32>,
    // rgb = linear global fog colour
    fog_color: vec4<f32>,
};

@group(constants::MATERIAL_BIND_GROUP) @binding(0)
var<uniform> splash: WaterSplashUniform;

const SPLASH_TAU: f32 = 6.28318530718;

fn splash_hash21(p: vec2<f32>) -> f32 {
    let q = fract(p * vec2<f32>(127.1, 311.7));
    let r = q + dot(q, q + vec2<f32>(19.19, 47.23));
    return fract(r.x * r.y);
}

fn splash_noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (vec2<f32>(3.0) - 2.0 * f);
    let a = splash_hash21(i);
    let b = splash_hash21(i + vec2<f32>(1.0, 0.0));
    let c = splash_hash21(i + vec2<f32>(0.0, 1.0));
    let d = splash_hash21(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

// Dual-octave cellular/lacy foam value in [0, 1] that reads like aerated bubbles & frothy webs.
fn splash_lacy_foam(p: vec2<f32>, seed: f32) -> f32 {
    let s = vec2<f32>(seed * 1.73, seed * 2.91);
    let n1 = splash_noise(p * 3.8 + s);
    let n2 = splash_noise(p * 8.4 - s * 0.65 + vec2<f32>(n1 * 1.4, -n1 * 1.1));
    let n3 = splash_noise(p * 17.5 + s * 1.3);
    // Ridged webbing produces delicate bubbles/lacy gaps instead of blotchy fog.
    let ridge = 1.0 - abs(n2 * 2.0 - 1.0);
    return clamp(n1 * 0.42 + ridge * 0.40 + n3 * 0.24, 0.0, 1.0);
}

fn splash_safe_norm(v: vec3<f32>, fallback: vec3<f32>) -> vec3<f32> {
    let l2 = dot(v, v);
    if l2 <= 1e-8 {
        return fallback;
    }
    return v * inverseSqrt(l2);
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    let t = clamp(splash.params.x, 0.0, 1.0);
    let style = splash.params.y;
    let seed = splash.params.z;
    let base_alpha = clamp(splash.params.w, 0.0, 1.0);
    if base_alpha <= 0.002 || t >= 0.999 {
        discard;
    }

    let view_vec = view.world_position - in.world_position.xyz;
    let view_dir = splash_safe_norm(view_vec, vec3<f32>(0.0, 1.0, 0.0));
    let base_n = splash_safe_norm(in.world_normal, vec3<f32>(0.0, 1.0, 0.0));
    let sun_dir = splash_safe_norm(splash.sun_dir.xyz, normalize(vec3<f32>(0.35, 0.85, 0.35)));
    let sun_strength = clamp(splash.water_tint.a, 0.0, 1.0);
    let lit_foam = splash.color.rgb;
    let water_body = splash.water_tint.rgb;

    var out_rgb = lit_foam;
    var out_alpha = 0.0;

    if style < 0.5 {
        // --- Style 0: Dispersive Specular Water Ripples ---
        let centered = in.uv * 2.0 - vec2<f32>(1.0);
        let r = length(centered);
        if r >= 0.995 || r <= 0.01 {
            discard;
        }
        let theta = atan2(centered.y, centered.x);
        // Subtle azimuthal irregularity breaks up mathematical perfection.
        let wobble = 0.028 * sin(theta * 3.0 + seed * 1.9)
            + 0.018 * sin(theta * 5.0 - seed * 2.7)
            + 0.010 * sin(theta * 9.0 + seed * 4.1);
        let rw = r + wobble * (0.45 + 0.55 * r);

        // Leading gravity wave crest with dispersive trailing capillary waves.
        let packet_center = mix(0.84, 0.72, t);
        let packet_width = mix(0.16, 0.28, t);
        let dist_from_center = (rw - packet_center) / packet_width;
        let packet = exp(-dist_from_center * dist_from_center);
        let radial_fade = smoothstep(0.08, 0.28, r) * (1.0 - smoothstep(0.86, 0.99, r));

        let wave_freq = mix(24.0, 34.0, clamp(splash.color.a / 96.0, 0.0, 1.0));
        let phase = (rw - packet_center) * wave_freq - t * 5.5 + wobble * 4.0;
        let wave_h = sin(phase) * packet;
        let wave_slope = cos(phase) * packet * mix(0.55, 0.22, t);

        // Build tangent radial direction in the water plane for analytical normal tilting.
        let tangent_u = splash_safe_norm(
            cross(base_n, select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 0.0, 1.0), abs(base_n.x) > 0.8)),
            vec3<f32>(1.0, 0.0, 0.0),
        );
        let tangent_v = splash_safe_norm(cross(base_n, tangent_u), vec3<f32>(0.0, 0.0, 1.0));
        let radial_dir = (tangent_u * centered.x + tangent_v * centered.y) / max(r, 1e-4);
        let perturbed_n = splash_safe_norm(base_n + radial_dir * wave_slope, base_n);

        // Specular sun glint + sky Fresnel crest sheen + subtle darkened wave trough.
        let half_vec = splash_safe_norm(sun_dir + view_dir, sun_dir);
        let ndh = max(dot(perturbed_n, half_vec), 0.0);
        let ndv = max(dot(perturbed_n, view_dir), 0.05);
        let fresnel = 0.04 + 0.96 * pow(1.0 - ndv, 4.0);
        let sun_spec = pow(ndh, 52.0) * sun_strength * 1.45;
        let crest = smoothstep(0.05, 0.92, wave_h);
        let trough = smoothstep(0.05, 0.85, -wave_h);

        // Tiny lacy foam sparkle on the steepest leading crest right after impact.
        let crest_lace = splash_lacy_foam(centered * 3.2 + vec2<f32>(t * 0.5), seed);
        let crest_froth = crest * smoothstep(0.45, 0.85, crest_lace) * (1.0 - t) * 0.55;

        let sky_sheen = mix(water_body * 1.35, lit_foam, 0.55 + 0.35 * fresnel);
        let trough_tint = water_body * 0.42;
        let base_col = mix(trough_tint, sky_sheen, smoothstep(-0.35, 0.45, wave_h));
        out_rgb = base_col + lit_foam * (sun_spec + crest_froth * 0.65);

        let wave_vis = clamp(
            crest * (0.58 + 0.42 * fresnel)
                + trough * 0.24
                + sun_spec * 0.55
                + crest_froth * 0.45,
            0.0,
            1.0,
        );
        let time_env = smoothstep(0.0, 0.08, t) * pow(1.0 - t, 1.35);
        out_alpha = base_alpha * wave_vis * radial_fade * time_env;
    } else if style < 1.5 {
        // --- Style 1: Organic Lacy Churning Whitewater Foam ---
        let centered = in.uv * 2.0 - vec2<f32>(1.0);
        let r = length(centered);
        if r >= 0.995 {
            discard;
        }
        let radial_norm = centered / max(r, 1e-4);
        // Advect foam texture gently outward as the whitewater patch spreads and thins.
        let advect = centered * mix(2.2, 3.1, t) - radial_norm * (t * 0.55);
        let lace = splash_lacy_foam(advect, seed);
        let fine = splash_noise(advect * 7.5 + vec2<f32>(seed * 3.1, -t * 1.4));

        // Irregular organic outer silhouette rather than a round disc.
        let edge_noise = (lace - 0.5) * 0.32;
        let radial_mask = 1.0 - smoothstep(0.28 + edge_noise, 0.94, r);

        // Dense churning froth early, dissolving into lacy perforated webbing late.
        let dissolve_lo = mix(0.18, 0.62, t);
        let dissolve_hi = mix(0.68, 0.92, t);
        let foam_density = smoothstep(dissolve_lo, dissolve_hi, lace * 0.82 + fine * 0.26);

        // Subtle rim froth stays brighter while thin inner webs blend into water tint.
        let rim_ring = exp(-pow((r - 0.55) / 0.26, 2.0)) * 0.35 * (1.0 - t * 0.6);
        let froth = clamp(foam_density + rim_ring * lace, 0.0, 1.0);

        let ndl = max(dot(base_n, sun_dir), 0.15);
        let sun_lift = 1.0 + sun_strength * 0.28 * ndl;
        out_rgb = mix(water_body * 0.95 + lit_foam * 0.35, lit_foam * sun_lift, smoothstep(0.15, 0.78, froth));

        let time_env = smoothstep(0.0, 0.09, t) * pow(1.0 - t, 1.55);
        out_alpha = base_alpha * radial_mask * froth * time_env;
    } else {
        // --- Style 2: 3D Flaring Translucent Liquid Splash Crown ---
        // uv.x = azimuth around circumference (0..1), uv.y = height from waterline (0) to rim (1).
        let theta = in.uv.x * SPLASH_TAU;
        let h = in.uv.y;

        // Multi-harmonic tearing splash fingers along the crown rim.
        let fingers = 0.22 * sin(theta * 6.0 + seed * 2.3)
            + 0.14 * sin(theta * 11.0 - seed * 3.7 + t * 2.5)
            + 0.08 * sin(theta * 19.0 + seed * 5.1);
        let sheet_noise = splash_lacy_foam(vec2<f32>(in.uv.x * 4.5, h * 2.4 - t * 1.6), seed);
        let rim_height = clamp(0.62 + fingers + (sheet_noise - 0.5) * 0.24 - t * 0.22, 0.14, 0.98);
        if h > rim_height {
            discard;
        }

        // Torn lacy holes appear in the upper half as the liquid sheet breaks into droplets.
        let tear_zone = smoothstep(0.28, rim_height, h);
        let holes = smoothstep(0.24 + t * 0.38, 0.72, sheet_noise + (1.0 - tear_zone) * 0.45);
        let rim_feather = smoothstep(rim_height, max(rim_height - 0.14, 0.0), h);
        let base_feather = smoothstep(0.0, 0.16, h);

        // Two-sided normal for Fresnel and sun sheen on both inner and outer crown walls.
        let n_facing = select(-base_n, base_n, dot(base_n, view_dir) >= 0.0);
        let ndv = max(dot(n_facing, view_dir), 0.04);
        let fresnel = 0.08 + 0.92 * pow(1.0 - ndv, 3.2);
        let half_vec = splash_safe_norm(sun_dir + view_dir, sun_dir);
        let sun_spec = pow(max(dot(n_facing, half_vec), 0.0), 36.0) * sun_strength * 1.1;

        // Translucent water body near waterline, aerated frothy white at tearing upper rim.
        let tip_froth = smoothstep(rim_height * 0.48, rim_height, h) * 0.75 + sheet_noise * 0.25;
        let liquid_col = mix(water_body * 1.15, lit_foam, clamp(tip_froth * 0.72 + fresnel * 0.48, 0.0, 1.0));
        out_rgb = liquid_col + lit_foam * sun_spec;

        let time_env = smoothstep(0.0, 0.12, t) * pow(1.0 - t, 1.35);
        out_alpha = base_alpha * base_feather * rim_feather * holes * (0.42 + 0.58 * fresnel) * time_env;
    }

    if out_alpha <= 0.004 {
        discard;
    }

    // Apply global map fog linearly so distant splashes blend cleanly into haze.
    let fog_alpha = clamp(splash.sun_dir.w, 0.0, 1.0);
    if fog_alpha > 0.0 {
        out_rgb = mix(out_rgb, splash.fog_color.rgb, fog_alpha);
    }

    var color = vec4<f32>(out_rgb, clamp(out_alpha, 0.0, 1.0));
@if(TONEMAP_IN_SHADER) {
    color = vec4<f32>(tone_mapping(vec4<f32>(color.rgb, 1.0), view.color_grading).rgb, color.a);
}
    return color;
}
