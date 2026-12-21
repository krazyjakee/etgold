// ETGold thermal shimmer / heat haze post-process shader (Bevy 0.20 WESL; CPU side:
// `render/visual_lab/thermal_shimmer.rs`).
//
// Runs in `Core3dSystems::PostProcess` before tonemapping when `r_expThermalShimmer` is active
// (`ET Gold` default; bypassed in `Classic` and `r_expDisabledMaps`) and at least one visible
// heat plume or sunlit desert horizon shimmer is active.
//
// Features:
// - Upward-convecting multi-octave turbulent refraction plumes above fire barrels, torches,
//   flamethrower fires, burning wrecks, and fresh explosions (up to 8 projected screen-space
//   sources).
// - Depth-tested against the main scene depth buffer (single-sampled or MSAA): foreground walls,
//   characters, and the first-person viewmodel (`linear_depth < viewmodel_near`) never smear.
// - Subtle far-distance horizon mirage shimmer on hot, sunlit desert maps (e.g. Oasis).
// - Gentle center-crosshair attenuation so aiming across flames stays sharp and readable.

import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput;

const MAX_THERMAL_SOURCES: u32 = 8u;

struct ThermalShimmerUniform {
    // x = animation time (s), y = active plume count (0..=8),
    // z = desert horizon shimmer strength (0..1), w = camera near plane (Quake units).
    params: vec4<f32>,
    // x = horizon screen-Y UV (0..1), y = viewmodel near depth cutoff (Quake units),
    // z = horizon shimmer start depth (Quake units), w = viewport aspect (width / height).
    horizon: vec4<f32>,
    // xy = plume center UV, zw = (half-width U, half-height V) in UV space.
    plume_uv: array<vec4<f32>, 8>,
    // x = linear view depth of plume, y = world radius (depth test slack),
    // z = shimmer strength (0..1), w = convection speed multiplier.
    plume_depth: array<vec4<f32>, 8>,
};

@group(0) @binding(0) var screen_texture: texture_2d<f32>;
@group(0) @binding(1) var screen_sampler: sampler;
@if(MULTISAMPLED) @group(0) @binding(2) var depth_texture: texture_depth_multisampled_2d;
@if(!MULTISAMPLED) @group(0) @binding(2) var depth_texture: texture_depth_2d;
@group(0) @binding(3) var<uniform> shimmer: ThermalShimmerUniform;

fn ts_load_depth_raw(uv: vec2<f32>, dims: vec2<i32>) -> f32 {
    let max_coord = max(dims - vec2<i32>(1), vec2<i32>(0));
    let coord = clamp(vec2<i32>(uv * vec2<f32>(dims)), vec2<i32>(0), max_coord);
    return textureLoad(depth_texture, coord, 0);
}

// Infinite reverse-Z perspective projection: raw_depth == 0 is far sky infinity.
fn ts_linear_depth(raw_depth: f32, near_plane: f32) -> f32 {
    if raw_depth <= 1e-6 {
        return 1.0e6;
    }
    return near_plane / raw_depth;
}

// Smooth rising 2D thermal convection turbulence vector in [-1, 1]^2.
fn ts_convection(p: vec2<f32>, t: f32, seed: f32) -> vec2<f32> {
    // Scroll upward (+p.y in top-down UV means shifting phase with +t).
    let y1 = p.y * 14.0 + t * 5.8 + seed * 3.1;
    let x1 = p.x * 11.0 - seed * 2.3;
    let ox = sin(y1 + sin(x1 * 1.3 - t * 2.4) * 1.45)
        + 0.50 * sin(y1 * 2.15 - x1 * 1.7 + t * 3.7);
    let oy = cos(x1 * 1.2 + y1 * 0.85 + sin(y1 * 0.7 + t * 1.9) * 1.1)
        + 0.45 * cos(y1 * 1.9 + x1 * 2.1 - t * 3.1);
    return vec2<f32>(ox, oy) * (1.0 / 1.5);
}

@fragment
fn fragment(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let uv = in.uv;
    let count = min(u32(max(shimmer.params.y, 0.0) + 0.5), MAX_THERMAL_SOURCES);
    let horizon_strength = clamp(shimmer.params.z, 0.0, 1.0);
    if count == 0u && horizon_strength <= 0.001 {
        return textureSampleLevel(screen_texture, screen_sampler, uv, 0.0);
    }

    let near_plane = max(shimmer.params.w, 0.5);
    let vm_near = max(shimmer.horizon.y, 16.0);
    let depth_dims = vec2<i32>(textureDimensions(depth_texture));
    let raw_depth = ts_load_depth_raw(uv, depth_dims);
    let linear_depth = ts_linear_depth(raw_depth, near_plane);

    // Never distort the depth-compressed first-person weapon viewmodel.
    if linear_depth < vm_near {
        return textureSampleLevel(screen_texture, screen_sampler, uv, 0.0);
    }

    let t = shimmer.params.x;
    let aspect = max(shimmer.horizon.w, 0.5);
    let center_dist = length(uv - vec2<f32>(0.5));
    // Keep the exact crosshair steady while preserving clear shimmer across nearby flames.
    let reticle_calm = mix(0.38, 1.0, smoothstep(0.025, 0.14, center_dist));

    var total_offset = vec2<f32>(0.0);
    var min_plume_depth = 1.0e6;
    var active_weight = 0.0;

    for (var i = 0u; i < count; i++) {
        let p_uv = shimmer.plume_uv[i];
        let p_info = shimmer.plume_depth[i];
        let strength = p_info.z;
        if strength <= 0.001 {
            continue;
        }
        let plume_depth = p_info.x;
        let depth_slack = p_info.y * 0.85;
        // Skip pixels belonging to foreground geometry standing in front of this heat source.
        if linear_depth < plume_depth - depth_slack {
            continue;
        }

        let delta = uv - p_uv.xy;
        let rx = max(p_uv.z, 1e-4);
        let ry = max(p_uv.w, 1e-4);
        // Chimney shape: narrower near the flame base (delta.y > 0 in top-down UV), flaring
        // slightly as hot air rises above the center (delta.y < 0).
        let ny = delta.y / ry;
        if abs(ny) >= 1.15 {
            continue;
        }
        let flare = mix(1.25, 0.72, clamp(ny * 0.5 + 0.5, 0.0, 1.0));
        let nx = delta.x / (rx * flare);
        let r2 = nx * nx + ny * ny;
        if r2 >= 1.0 {
            continue;
        }

        let radial = 1.0 - r2;
        let envelope = radial * radial * smoothstep(1.0, 0.15, ny);
        let speed = max(p_info.w, 0.5);
        let wave = ts_convection(vec2<f32>(nx * 0.65, ny * 0.95), t * speed, f32(i) + 1.0);

        // Peak distortion ~0.0055 UV horizontally, slightly subtler vertically.
        let mag = 0.0052 * strength * envelope * reticle_calm;
        total_offset += vec2<f32>(wave.x * mag, wave.y * mag * 0.65);
        active_weight = max(active_weight, envelope * strength);
        min_plume_depth = min(min_plume_depth, plume_depth - depth_slack);
    }

    // Subtle distant horizon mirage shimmer on hot, sunlit desert maps (excludes sky & near geo).
    if horizon_strength > 0.001 && raw_depth > 1e-6 {
        let horizon_start = max(shimmer.horizon.z, 400.0);
        let dist_mask = smoothstep(horizon_start, horizon_start * 2.2, linear_depth);
        // Concentrate softly around the horizon band so steep floor/ceiling angles stay calm.
        let horizon_y = shimmer.horizon.x;
        let dy = (uv.y - horizon_y) * (1.0 / 0.24);
        let band = exp(-(dy * dy));
        let h_weight = horizon_strength * dist_mask * band * reticle_calm;
        if h_weight > 0.001 {
            let hp = vec2<f32>(uv.x * aspect * 2.2, uv.y * 3.4);
            let h_wave = ts_convection(hp, t * 0.62, 13.7);
            total_offset += vec2<f32>(h_wave.x * 0.0011, h_wave.y * 0.0016) * h_weight;
            active_weight = max(active_weight, h_weight * 0.45);
            min_plume_depth = min(min_plume_depth, horizon_start * 0.85);
        }
    }

    if active_weight <= 0.001 {
        return textureSampleLevel(screen_texture, screen_sampler, uv, 0.0);
    }

    // Clamp max UV displacement so even overlapping explosions stay physically cohesive.
    let offset_len = length(total_offset);
    let max_offset = 0.0095;
    if offset_len > max_offset {
        total_offset *= max_offset / offset_len;
    }

    let sample_uv = clamp(uv + total_offset, vec2<f32>(0.0005), vec2<f32>(0.9995));

    // Reject samples that would pull foreground geometry or the viewmodel into the heat plume.
    let sample_raw_depth = ts_load_depth_raw(sample_uv, depth_dims);
    let sample_linear_depth = ts_linear_depth(sample_raw_depth, near_plane);
    if sample_linear_depth < vm_near || sample_linear_depth < min_plume_depth {
        return textureSampleLevel(screen_texture, screen_sampler, uv, 0.0);
    }

    return textureSampleLevel(screen_texture, screen_sampler, sample_uv, 0.0);
}
