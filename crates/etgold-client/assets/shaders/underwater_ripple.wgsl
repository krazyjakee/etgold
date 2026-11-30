// ETGold underwater submerged post-process shader (Enhanced / Ultra + Visual Lab boost):
// Multi-octave organic fluid refraction, plunge surge pulse, peripheral water-lens RGB chromatic
// dispersion, depth-aware Beer-Lambert spectral absorption, volumetric underwater crepuscular
// sun shafts, caustic shimmer, drifting micro-motes, deep-water vignette, and post-surfacing
// lens water droplets/runoff.
//
// Runs in Core3d PostProcess after tonemapping and before FXAA / SMAA / CAS (fullscreen triangle).
// Center crosshair stays steady and crisp so swimming combat remains sharp and readable.

import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput;

struct UnderwaterRipple {
    // x = UV refraction amplitude, y = time (s), z = caustic/mote amount, w = submersion (0..1).
    params0: vec4<f32>,
    // rgb = linear water/slime/lava tint, a = tint / absorption mix.
    tint: vec4<f32>,
    // x = peripheral chromatic dispersion, y = vignette strength,
    // z = post-surfacing lens droplet wetness (0..1), w = normalized depth (0..1).
    params1: vec4<f32>,
    // xy = screen-space light-shaft origin UV, z = shaft intensity (0..1),
    // w = medium kind (0 = water, 1 = slime, 2 = lava).
    sun_screen: vec4<f32>,
};

@group(0) @binding(0) var screen_texture: texture_2d<f32>;
@group(0) @binding(1) var screen_sampler: sampler;
@group(0) @binding(2) var<uniform> ripple: UnderwaterRipple;

// Screen-space caustic shimmer temporarily disabled alongside world-space caustics.
const UW_CAUSTIC_SHIMMER_ENABLED: bool = false;

fn uw_hash21(p: vec2<f32>) -> f32 {
    let q = fract(p * vec2<f32>(123.34, 456.21));
    let r = q + dot(q, q + vec2<f32>(45.32));
    return fract(r.x * r.y);
}

// Evaluates one tiled layer of animated lens water droplets sliding gently downward after
// surfacing. Returns (offset_u, offset_v, specular_highlight).
fn uw_droplet_layer(uv: vec2<f32>, aspect: f32, t: f32, grid: vec2<f32>, fall_speed: f32, seed: f32) -> vec3<f32> {
    let p = vec2<f32>(uv.x * aspect, uv.y) * grid;
    let col = floor(p.x);
    let col_rand = uw_hash21(vec2<f32>(col, seed));
    let y_scroll = p.y - t * fall_speed * (0.65 + col_rand * 0.70) - col_rand * 11.3;
    let cell = vec2<f32>(col, floor(y_scroll));
    let local = vec2<f32>(fract(p.x) - 0.5, fract(y_scroll) - 0.5);

    let h1 = uw_hash21(cell + vec2<f32>(seed * 3.1, 7.3));
    let h2 = uw_hash21(cell + vec2<f32>(19.7, seed * 5.9));
    // Sparse droplets so the view stays clean while clearly wet.
    if h1 < 0.42 {
        return vec3<f32>(0.0);
    }

    let wobble = sin(y_scroll * 1.8 + h2 * 6.283) * 0.08;
    let center = vec2<f32>((h1 - 0.71) * 0.75 + wobble, (h2 - 0.5) * 0.42);
    let d = local - center;
    // Slight vertical elongation gives a natural teardrop silhouette.
    let shaped = vec2<f32>(d.x * 1.15, d.y * select(0.92, 0.72, d.y < 0.0));
    let radius = 0.13 + (h2 * 0.11);
    let dist = length(shaped);
    let mask = smoothstep(radius, radius * 0.25, dist);
    if mask <= 0.001 {
        return vec3<f32>(0.0);
    }

    let n = shaped / max(radius, 1e-4);
    let spec = pow(clamp(dot(n, normalize(vec2<f32>(-0.35, -0.75))), 0.0, 1.0), 5.0) * mask;
    return vec3<f32>(-n.x * mask, -n.y * mask, spec);
}

// Evaluates subtle drifting underwater micro-motes / plankton bokeh glints.
fn uw_micro_motes(p: vec2<f32>, t: f32) -> f32 {
    let q = p * 7.5 + vec2<f32>(sin(t * 0.25) * 0.6, t * 0.18);
    let cell = floor(q);
    let local = fract(q) - vec2<f32>(0.5);
    let h1 = uw_hash21(cell + vec2<f32>(11.3, 29.1));
    let h2 = uw_hash21(cell + vec2<f32>(47.9, 13.7));
    if h1 < 0.62 {
        return 0.0;
    }
    let drift = vec2<f32>(
        sin(t * (0.7 + h2 * 0.6) + h1 * 6.283) * 0.22,
        cos(t * (0.5 + h1 * 0.5) + h2 * 6.283) * 0.22,
    );
    let dist = length(local - drift);
    let size = 0.045 + h2 * 0.055;
    let twinkle = 0.55 + 0.45 * sin(t * 2.1 + h1 * 19.0);
    return smoothstep(size, size * 0.15, dist) * twinkle;
}

@fragment
fn fragment(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let uv = in.uv;
    let strength = ripple.params0.x;
    let t = ripple.params0.y;
    let caustic_amt = ripple.params0.z;
    let submerge = clamp(ripple.params0.w, 0.0, 1.0);
    let chromatic = ripple.params1.x;
    let vig_strength = ripple.params1.y;
    let wetness = clamp(ripple.params1.z, 0.0, 1.0);
    let depth = clamp(ripple.params1.w, 0.0, 1.0);
    let medium = ripple.sun_screen.w;

    // Fast exact passthrough (used during loading-screen pipeline warmup).
    if strength <= 1e-6 && submerge <= 1e-4 && wetness <= 1e-4 {
        return textureSampleLevel(screen_texture, screen_sampler, uv, 0.0);
    }

    let dims = vec2<f32>(textureDimensions(screen_texture));
    let aspect = dims.x / max(dims.y, 1.0);
    let p = vec2<f32>(uv.x * aspect, uv.y);
    let centered = uv - vec2<f32>(0.5);
    let radial_norm = length(centered) * 2.0;

    // Keep the center reticle calm (0.28) while periphery shows unmistakable liquid lensing (1.0).
    let edge = mix(0.28, 1.0, smoothstep(0.08, 0.92, radial_norm));
    let outer_edge = smoothstep(0.18, 1.15, radial_norm);

    // 1. Multi-octave organic liquid refraction (faster upward convection in lava).
    var offset = vec2<f32>(0.0);
    var w1 = 0.0;
    var w2 = 0.0;
    if submerge > 1e-4 && strength > 1e-6 {
        let convect = select(1.0, 2.2, medium > 1.5);
        w1 = sin(p.y * 24.0 + t * 2.2 * convect + sin(p.x * 8.5 - t * 1.1) * 1.35);
        w2 = cos(p.x * 21.0 - t * 1.85 + sin(p.y * 10.5 + t * 1.35 * convect) * 1.15);
        let w3 = sin((p.x + p.y) * 36.0 - t * 2.9) * 0.42;
        let w4 = cos((p.x - p.y) * 32.0 + t * 2.5) * 0.42;
        offset += vec2<f32>(w1 + w3, w2 + w4) * (0.45 * strength * edge * submerge);
    }

    // 2. Post-surfacing lens water droplets sliding off the viewport.
    var droplet_spec = 0.0;
    if wetness > 1e-4 {
        let drop_edge = mix(0.32, 1.0, smoothstep(0.14, 0.78, radial_norm));
        let d1 = uw_droplet_layer(uv, aspect, t, vec2<f32>(6.5, 4.2), 0.34, 1.0);
        let d2 = uw_droplet_layer(uv, aspect, t, vec2<f32>(11.5, 7.2), 0.22, 4.0);
        let drop_uv = (d1.xy * 0.014 + d2.xy * 0.0085) * wetness * drop_edge;
        offset += drop_uv;
        droplet_spec = (d1.z * 0.20 + d2.z * 0.14) * wetness * drop_edge;
    }

    let suv = clamp(uv + offset, vec2<f32>(0.0005), vec2<f32>(0.9995));

    // 3. Subtle peripheral water-lens RGB chromatic dispersion (zero at crosshair).
    let ca_mag = chromatic * outer_edge * outer_edge * submerge;
    var color = textureSampleLevel(screen_texture, screen_sampler, suv, 0.0);
    if ca_mag > 1e-5 {
        let rdir = centered / max(length(centered), 1e-4);
        let uv_r = clamp(suv + rdir * ca_mag, vec2<f32>(0.0005), vec2<f32>(0.9995));
        let uv_b = clamp(suv - rdir * ca_mag, vec2<f32>(0.0005), vec2<f32>(0.9995));
        color = vec4<f32>(
            textureSampleLevel(screen_texture, screen_sampler, uv_r, 0.0).r,
            color.g,
            textureSampleLevel(screen_texture, screen_sampler, uv_b, 0.0).b,
            color.a,
        );
    }

    var rgb = color.rgb;

    if submerge > 1e-4 {
        let tint_rgb = ripple.tint.rgb;
        let tint_mix = ripple.tint.a;

        // 4. Depth-aware Beer-Lambert spectral absorption (reds fade fastest in water).
        var coeff = vec3<f32>(0.42, 0.14, 0.05);
        if medium > 1.5 {
            // Lava: warm fiery attenuation of cool channels.
            coeff = vec3<f32>(0.03, 0.36, 0.68);
        } else if medium > 0.5 {
            // Slime: murky emerald absorption.
            coeff = vec3<f32>(0.44, 0.08, 0.42);
        }
        let optical_depth = (0.38 + depth * 0.95) * (0.65 + tint_mix * 2.4);
        let absorb = exp(-coeff * optical_depth);
        rgb = mix(rgb, rgb * absorb, submerge * 0.72);

        // Soft ambient liquid tint & subtle scatter veil.
        let veil = tint_rgb * (0.04 + depth * 0.045);
        rgb = mix(rgb, rgb * (0.76 + tint_rgb * 0.65) + veil, clamp(tint_mix * 1.15, 0.0, 0.45) * submerge);

        // 5. Screen-space caustic shimmer (disabled for now) & drifting underwater micro-motes.
        if caustic_amt > 1e-4 {
            let caust_tint = select(
                mix(vec3<f32>(0.38, 0.80, 0.90), max(tint_rgb * 2.2, vec3<f32>(0.25)), 0.45),
                vec3<f32>(1.0, 0.42, 0.10),
                medium > 1.5,
            );
            if UW_CAUSTIC_SHIMMER_ENABLED {
                let luma = dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
                let caust_interference = pow(clamp(0.5 + 0.25 * (w1 * w2), 0.0, 1.0), 4.5);
                let caust_depth = mix(1.0, 0.42, depth);
                let c_boost = caust_interference * caustic_amt * caust_depth * submerge;
                rgb += (rgb * 0.55 + caust_tint * (0.28 + 0.55 * luma)) * c_boost;
            }

            // Drifting underwater micro-motes near screen periphery.
            if medium < 1.5 {
                let mote = uw_micro_motes(p, t) * (0.35 + 0.65 * outer_edge) * caustic_amt * submerge;
                rgb += mix(vec3<f32>(0.55, 0.85, 0.92), caust_tint, 0.5) * (mote * 0.28);
            }
        }

        // 6. Volumetric crepuscular sun shafts / god rays streaming down from the water surface.
        let shaft_int = ripple.sun_screen.z;
        if shaft_int > 1e-4 {
            let to_sun = uv - ripple.sun_screen.xy;
            let to_sun_a = vec2<f32>(to_sun.x * aspect, to_sun.y);
            let angle = atan2(to_sun_a.y, to_sun_a.x);
            let sun_dist = length(to_sun_a);
            // Distance-dependent angular wobble so the spokes are not a rigid symmetric pinwheel
            // (the surface waves that cut the shafts bend them differently along their length).
            let wobble = sin(sun_dist * 5.0 - t * 0.6 + angle * 3.0) * 0.045;
            let a = angle + wobble;
            let ray1 = 0.5 + 0.5 * sin(a * 13.0 + t * 0.55 + sin(a * 5.0 - t * 0.35) * 1.15);
            let ray2 = 0.5 + 0.5 * sin(a * 23.0 - t * 0.72 + cos(a * 8.0 + t * 0.42) * 0.85);
            let ray_band = pow(max(ray1 * 0.62 + ray2 * 0.38, 0.0), 2.3);
            let vert_fade = smoothstep(1.02, 0.02, uv.y);
            let radial_fade = exp(-sun_dist * 1.05);
            let depth_fade = mix(1.0, 0.30, depth);
            // The convergence point is kept above the top edge (`compute_underwater_shaft_screen`);
            // fade the spokes out near it anyway so the collapsing angular bands never show as a
            // pinch at the top of the frame.
            let core_fade = smoothstep(0.03, 0.30, sun_dist);
            let shafts = ray_band * core_fade * vert_fade * (0.35 + 0.65 * radial_fade) * shaft_int
                * depth_fade * submerge;
            let shaft_col = mix(
                vec3<f32>(0.34, 0.80, 0.90),
                max(tint_rgb * 2.5, vec3<f32>(0.22, 0.52, 0.58)),
                0.42,
            );
            rgb += shaft_col * (shafts * 0.22);
        }

        // 7. Depth-responsive peripheral underwater vignette (tinted with deep liquid colour).
        let vig_mask = smoothstep(0.45, 1.38, radial_norm) * vig_strength * (0.78 + 0.38 * depth) * submerge;
        let vig_col = tint_rgb * 0.16;
        rgb = mix(rgb, vig_col, clamp(vig_mask, 0.0, 0.62));
    }

    // Specular glints on post-surfacing lens droplets.
    if droplet_spec > 1e-4 {
        rgb += vec3<f32>(0.78, 0.92, 0.98) * droplet_spec;
    }

    return vec4<f32>(max(rgb, vec3<f32>(0.0)), color.a);
}
