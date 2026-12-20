// ETGold boat wake ribbon material (Bevy 0.20 WESL fragment shader; CPU side:
// `render/vehicles/wake.rs`).
//
// Renders a continuous world-locked hydrodynamic wake behind watercraft and swimming amphibious
// vehicles:
// - Outer diverging Kelvin V-wave arms with organic chop, analytical normal slopes catching sun
//   specular glints + sky Fresnel sheen, darkened wave troughs, and lacy breaking crest foam.
// - Central turbulent propeller wash with boiling cellular whitewater and subtle aerated
//   subsurface bubble scatter tinted by the map's water body.
// - Feathered diagonal ripples linking the prop wash to the V-arms.
// - Port/starboard bow-wave cheek wings (`vcolor.b > 0.5`) curling cleanly outside the hull beam
//   without ever clipping into open-well decks, seamlessly joining the stern wake at the transom.

import bevy_pbr::render::{
    forward_io::VertexOutput,
    mesh_view_bindings::{globals, view},
};
@if(TONEMAP_IN_SHADER) import bevy_core_pipeline::tonemapping::tone_mapping;

struct BoatWakeUniform {
    // rgb = locally lit foam/highlight tint (linear), a = master opacity scale (0..1)
    foam_color: vec4<f32>,
    // rgb = map water body tint (linear), a = sun specular strength (0..1)
    water_tint: vec4<f32>,
    // xyz = normalized Bevy sun direction (toward sun), w = per-boat deterministic seed
    sun_dir: vec4<f32>,
    // rgb = linear global fog colour, a = fog mode (0 = none, 1 = linear, 2 = exp)
    fog_color: vec4<f32>,
    // x = fog start (linear) or density (exp), y = fog end (linear), z/w = unused (time via globals.time)
    fog_and_time: vec4<f32>,
};

@group(constants::MATERIAL_BIND_GROUP) @binding(0)
var<uniform> wake: BoatWakeUniform;

fn wake_hash21(p: vec2<f32>) -> f32 {
    let q = fract(p * vec2<f32>(127.1, 311.7));
    let r = q + dot(q, q + vec2<f32>(19.19, 47.23));
    return fract(r.x * r.y);
}

fn wake_noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (vec2<f32>(3.0) - 2.0 * f);
    let a = wake_hash21(i);
    let b = wake_hash21(i + vec2<f32>(1.0, 0.0));
    let c = wake_hash21(i + vec2<f32>(0.0, 1.0));
    let d = wake_hash21(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

// Multi-octave ridged cellular foam that reads like aerated whitewater & lacy bubble webs.
fn wake_lacy_foam(p: vec2<f32>, seed: f32) -> f32 {
    let s = vec2<f32>(seed * 1.73, seed * 2.91);
    let n1 = wake_noise(p * 3.1 + s);
    let n2 = wake_noise(p * 6.8 - s * 0.65 + vec2<f32>(n1 * 1.35, -n1 * 1.05));
    let n3 = wake_noise(p * 14.5 + s * 1.25);
    let ridge = 1.0 - abs(n2 * 2.0 - 1.0);
    return clamp(n1 * 0.40 + ridge * 0.40 + n3 * 0.24, 0.0, 1.0);
}

fn wake_safe_norm(v: vec3<f32>, fallback: vec3<f32>) -> vec3<f32> {
    let l2 = dot(v, v);
    if l2 <= 1e-8 {
        return fallback;
    }
    return v * inverseSqrt(l2);
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4<f32> {
    var vcolor = vec4<f32>(0.0, 1.0, 0.0, 1.0);
@if(VERTEX_COLORS) {
    vcolor = in.color;
}
    let age = clamp(vcolor.r, 0.0, 1.0);
    // Reserve headroom for the outside of turns and heavier hulls even at full speed.
    let intensity = clamp(vcolor.g, 0.0, 1.5);
    let foam_density = 0.55 + 0.45 * intensity;
    let bow_flag = clamp(vcolor.b, 0.0, 1.0);
    let geom_mask = clamp(vcolor.a, 0.0, 1.0);
    let master_alpha = clamp(wake.foam_color.a, 0.0, 1.0);

    if master_alpha <= 0.002 || intensity <= 0.005 || geom_mask <= 0.002 || age >= 0.998 {
        discard;
    }

    let u = clamp(in.uv.x, 0.0, 1.0);
    let v = in.uv.y;
    let signed_s = u * 2.0 - 1.0;
    let side = abs(signed_s);
    let side_sign = select(-1.0, 1.0, signed_s >= 0.0);

    let outer_fade = 1.0 - smoothstep(0.86, 1.0, side);
    if outer_fade <= 0.002 {
        discard;
    }

    let seed = wake.sun_dir.w;
    let t_sec = globals.time;
    let lit_foam = wake.foam_color.rgb;
    let water_body = wake.water_tint.rgb;
    let sun_strength = clamp(wake.water_tint.a, 0.0, 1.0);
    let sun_dir = wake_safe_norm(wake.sun_dir.xyz, normalize(vec3<f32>(0.35, 0.85, 0.35)));
    let base_n = wake_safe_norm(in.world_normal, vec3<f32>(0.0, 1.0, 0.0));
    let view_vec = view.world_position - in.world_position.xyz;
    let view_dist = length(view_vec);
    let view_dir = wake_safe_norm(view_vec, vec3<f32>(0.0, 1.0, 0.0));

    var lateral_axis = vec3<f32>(1.0, 0.0, 0.0);
@if(VERTEX_TANGENTS) {
    lateral_axis = wake_safe_norm(in.world_tangent.xyz, vec3<f32>(1.0, 0.0, 0.0));
}
    let outward_dir = lateral_axis * side_sign;

    // Organic cross-wake chop so Kelvin V-arms read as living water waves, not rigid stripes.
    let chop = (wake_noise(vec2<f32>(v * 1.35 + seed, side * 2.4 - t_sec * 0.28)) - 0.5) * 0.095
        + (wake_noise(vec2<f32>(v * 3.4 - seed * 1.7, side * 4.8 + t_sec * 0.42)) - 0.5) * 0.042;
    let sw = clamp(side + chop * (0.35 + 0.65 * side), 0.0, 1.06);

    // --- 1. Outer Diverging Kelvin V-Wave Arms ---
    let crest_pos = mix(0.75, 0.83, age);
    let crest_width = mix(0.115, 0.165, age);
    let dc = (sw - crest_pos) / crest_width;
    let crest_env = exp(-dc * dc);

    let wave_phase = (sw - crest_pos) * 18.5 - age * 3.4 + chop * 4.8;
    let kelvin_h = cos(wave_phase) * crest_env;
    let kelvin_slope = -sin(wave_phase) * crest_env * mix(0.62, 0.24, age);

    var crest_foam = 0.0;
    if crest_env > 0.004 {
        let crest_uv = vec2<f32>(
            signed_s * 3.2 - side_sign * age * 0.85,
            v * 1.55 - t_sec * 0.16,
        );
        let lace = wake_lacy_foam(crest_uv, seed);
        let froth = smoothstep(mix(0.20, 0.68, age), mix(0.68, 0.86, age), lace);
        let breaking = mix(0.24 * (1.0 - age), 1.0, froth);
        crest_foam = crest_env * breaking * smoothstep(0.06, 0.50, intensity);
    }

    // --- 2. Bow-Wave Shoulder Curl (only on cheek wings) ---
    var bow_foam = 0.0;
    if bow_flag > 0.0 && side > 0.54 && side < 0.98 {
        let band = smoothstep(0.54, 0.66, side) * (1.0 - smoothstep(0.84, 0.98, side));
        let bow_uv = vec2<f32>(signed_s * 4.4, v * 2.1 - t_sec * 0.65);
        let lace = wake_lacy_foam(bow_uv, seed + 5.3);
        bow_foam = bow_flag * band * (0.38 + 0.62 * smoothstep(0.24, 0.74, lace));
    }

    // --- 3. Central Turbulent Propeller Wash ---
    // The ribbon already expands. Reduce the wash's share as the outer crests separate.
    let stern_weight = 1.0 - bow_flag;
    let wash_width = mix(0.30, 0.17, age);
    var prop_wash = 0.0;
    var aeration = 0.0;
    if stern_weight > 0.0 && sw < wash_width {
        let radial = 1.0 - smoothstep(wash_width * 0.22, wash_width, sw);
        let wash_uv = vec2<f32>(signed_s * 4.0, v * 2.0 + t_sec * 0.42);
        let lace = wake_lacy_foam(wash_uv, seed + 13.7);
        // Reuse the fourth wash noise sample for world-sized gaps between foam islands.
        // Leave the underlying aeration visible after the white foam has broken up.
        let patch_uv = in.world_position.xz * 0.035 + vec2<f32>(seed, -seed);
        let patches = wake_noise(patch_uv);
        let breakup = smoothstep(0.05, 0.75, age);
        let bubbles = mix(lace, patches, 0.15 + 0.40 * breakup);
        let froth = smoothstep(0.16 + 0.46 * breakup, 0.64 + 0.14 * breakup, bubbles);
        let wash = radial * stern_weight;
        prop_wash = wash * mix(0.18 * (1.0 - breakup), 1.0, froth);
        aeration = wash * (1.0 - age * 0.85) * 0.46;
    }

    // --- 4. Feathered Diagonal Ripples Between Prop Wash & V-Arms ---
    let feather_band = smoothstep(0.20, 0.40, side) * (1.0 - smoothstep(0.70, 0.86, side)) * stern_weight;
    let feather_phase = (v * 3.4 - side * 4.4) * 2.2 - t_sec * 1.1;
    let feather_h = sin(feather_phase) * feather_band * (1.0 - age * 0.65);
    let feather_slope = cos(feather_phase) * feather_band * 0.28 * (1.0 - age * 0.65);

    // Analytical normal shading (sun specular glint + sky Fresnel + subtle darkened wave trough).
    let total_slope = kelvin_slope + feather_slope;
    let perturbed_n = wake_safe_norm(base_n + outward_dir * total_slope, base_n);
    let half_vec = wake_safe_norm(sun_dir + view_dir, sun_dir);
    let ndh = max(dot(perturbed_n, half_vec), 0.0);
    let ndv = max(dot(perturbed_n, view_dir), 0.05);
    let ndl = max(dot(base_n, sun_dir), 0.15);
    let fresnel = 0.05 + 0.95 * pow(1.0 - ndv, 4.0);
    let sun_spec = pow(ndh, 48.0) * sun_strength * 1.35;

    let wave_crest = smoothstep(0.06, 0.90, kelvin_h) + smoothstep(0.18, 0.95, feather_h) * 0.45;
    let wave_trough = smoothstep(0.08, 0.85, -kelvin_h);

    let total_foam = clamp(
        (max(crest_foam, bow_foam) * 0.95 + prop_wash * 0.88) * foam_density + wave_crest * 0.18,
        0.0,
        1.0,
    );

    // Blend deep wave trough -> aerated turquoise-tinted subsurface bubbles -> sunlit whitewater foam.
    let trough_col = water_body * 0.46;
    let sky_sheen = mix(water_body * 1.32, lit_foam, 0.50 + 0.36 * fresnel);
    let aerated_col = mix(
        water_body * 1.38 + vec3<f32>(0.025, 0.085, 0.10) * max(lit_foam.g, 0.25),
        lit_foam,
        0.44,
    );
    let sun_lift = 1.0 + sun_strength * 0.24 * ndl;
    let foam_col = lit_foam * sun_lift;

    var out_rgb = mix(trough_col, sky_sheen, smoothstep(-0.35, 0.45, kelvin_h + feather_h * 0.4));
    out_rgb = mix(out_rgb, aerated_col, clamp(aeration * 0.85, 0.0, 0.85));
    out_rgb = mix(out_rgb, foam_col, smoothstep(0.14, 0.78, total_foam));
    out_rgb += lit_foam * sun_spec * clamp(crest_env * 0.80 + abs(feather_h) * 0.35 + bow_foam * 0.45, 0.0, 1.0);

    let wave_vis = clamp(
        total_foam * 0.84
            + aeration * 0.44
            + wave_crest * (0.28 + 0.32 * fresnel)
            + wave_trough * 0.18
            + sun_spec * 0.42 * (crest_env + abs(feather_h) * 0.5),
        0.0,
        1.0,
    );

    let age_env = pow(1.0 - age, 1.32);
    let speed_env = smoothstep(0.02, 0.42, intensity);
    var out_alpha = master_alpha * wave_vis * outer_fade * geom_mask * age_env * (0.30 + 0.70 * speed_env);

    // Per-pixel global distance fog so long wakes melt cleanly into bay / ocean haze.
    let fog_mode = wake.fog_color.a;
    var fog_alpha = 0.0;
    if fog_mode > 0.5 && fog_mode < 1.5 {
        let f_start = wake.fog_and_time.x;
        let f_end = max(wake.fog_and_time.y, f_start + 1.0);
        fog_alpha = clamp((view_dist - f_start) / (f_end - f_start), 0.0, 1.0);
    } else if fog_mode >= 1.5 {
        let density = max(wake.fog_and_time.x, 0.0);
        fog_alpha = clamp(1.0 - exp(-density * view_dist), 0.0, 1.0);
    }
    if fog_alpha > 0.0 {
        out_rgb = mix(out_rgb, wake.fog_color.rgb, fog_alpha);
        out_alpha *= (1.0 - fog_alpha * 0.52);
    }

    if out_alpha <= 0.004 {
        discard;
    }

    var color = vec4<f32>(out_rgb, clamp(out_alpha, 0.0, 1.0));
@if(TONEMAP_IN_SHADER) {
    color = vec4<f32>(tone_mapping(vec4<f32>(color.rgb, 1.0), view.color_grading).rgb, color.a);
}
    return color;
}
