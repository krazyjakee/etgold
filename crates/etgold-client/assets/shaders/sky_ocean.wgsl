// ETGold 3D Skybox Horizon Ocean Shader (Bevy 0.20 WESL extension over StandardMaterial).
//
// Evaluates the exact same world-scale multi-octave wave spectrum (`sample_water_waves`),
// Beer-Lambert deep ocean scatter, dielectric Fresnel reflection (`q3_water_sky_fallback`),
// and sun glint as playable `[[world.water]]` surfaces in `q3_enhanced.wgsl` so open-sea
// maps transition seamlessly across the playable world boundary from every altitude, viewing
// angle, and sun azimuth before dissolving into `[world.skybox_3d.fog]` at the horizon.

import bevy_pbr::render::{
    forward_io::{VertexOutput, FragmentOutput},
    mesh_view_bindings::{globals, lights, view},
};
@if(DISTANCE_FOG)
import bevy_pbr::render::mesh_view_bindings::fog;

struct SkyOceanUniform {
    // x = vista_scale (e.g. 0.0625), y = water_quality (0..1), zw = portal_origin_xz (Bevy XZ)
    scale_and_origin: vec4<f32>,
    // xy = world_origin_xz (Bevy XZ), z = fresnel_strength, w = ibl_intensity
    world_origin_and_fresnel: vec4<f32>,
    // rgb = linear deep water fog color (`exp_water_fog.rgb`), a = active (> 0.5)
    water_fog: vec4<f32>,
    // rgb = linear sky reflection tint (`exp_sky_tint.rgb`), a = ibl_w (0..1)
    sky_tint: vec4<f32>,
    // rgb = authored water surface linear albedo mean, a = authored water opacity
    authored_albedo: vec4<f32>,
    // xy = water scroll flow (tc_mod_a.xy), z = exp_waves (>0.5), w = flags bitmask as f32:
    //   bit 0 (1): exp_ibl active, bit 1 (2): env_map_branch active
    flow_and_flags: vec4<f32>,
    // rgb = main camera GlobalAmbientLight linear color * brightness (before view.exposure), a = valid (>0.5)
    main_ambient: vec4<f32>,
}

@group(constants::MATERIAL_BIND_GROUP) @binding(100)
var<uniform> sky_ocean: SkyOceanUniform;
@group(constants::MATERIAL_BIND_GROUP) @binding(101)
var water_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(102)
var water_sampler: sampler;

const SKY_OCEAN_SPREAD_CS: array<vec2<f32>, 7> = array<vec2<f32>, 7>(
    vec2<f32>(1.0000000, 0.0000000),
    vec2<f32>(0.8678192, 0.4968801),
    vec2<f32>(0.8196480, -0.5728675),
    vec2<f32>(0.5816831, 0.8134155),
    vec2<f32>(0.4356824, -0.9001004),
    vec2<f32>(-0.4610727, 0.8873624),
    vec2<f32>(-0.1288445, -0.9916648),
);

const SKY_OCEAN_WARP_CS: array<vec2<f32>, 7> = array<vec2<f32>, 7>(
    vec2<f32>(1.0000000, 0.0000000),
    vec2<f32>(-0.7306023, 0.6828032),
    vec2<f32>(0.0675595, -0.9977152),
    vec2<f32>(0.6318840, 0.7750629),
    vec2<f32>(-0.9908714, -0.1348103),
    vec2<f32>(0.8159819, -0.5780775),
    vec2<f32>(-0.2014451, 0.9794998),
);

const SKY_OCEAN_FREQS: array<f32, 7> = array<f32, 7>(0.017, 0.029, 0.047, 0.078, 0.127, 0.208, 0.337);
const SKY_OCEAN_SPEEDS: array<f32, 7> = array<f32, 7>(0.95, 1.24, 1.58, 2.04, 2.60, 3.33, 4.24);
const SKY_OCEAN_AMPS: array<f32, 7> = array<f32, 7>(0.090, 0.082, 0.072, 0.060, 0.048, 0.036, 0.026);

fn sky_ocean_hash21(p: vec2<f32>) -> f32 {
    let q = fract(p * vec2<f32>(123.34, 456.21));
    let r = q + dot(q, q + vec2<f32>(45.32));
    return fract(r.x * r.y);
}

fn sky_ocean_noise2(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (vec2<f32>(3.0) - 2.0 * f);
    let a = sky_ocean_hash21(i);
    let b = sky_ocean_hash21(i + vec2<f32>(1.0, 0.0));
    let c = sky_ocean_hash21(i + vec2<f32>(0.0, 1.0));
    let d = sky_ocean_hash21(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

fn sky_ocean_safe_normalize(v: vec3<f32>, fallback: vec3<f32>) -> vec3<f32> {
    let len_sq = dot(v, v);
    return select(fallback, v * inverseSqrt(len_sq), len_sq > 1e-8);
}

struct SkyOceanWaveSample {
    slope: vec2<f32>,
    height: f32,
};

fn sky_ocean_sample_waves(
    world_xz: vec2<f32>,
    time_sec: f32,
    quality: f32,
    cam_dist: f32,
    flow: vec2<f32>,
    exp_waves: bool,
) -> SkyOceanWaveSample {
    let flow_len = length(flow);
    let flow_dir = select(vec2<f32>(0.84, 0.54), flow / max(flow_len, 1e-4), flow_len > 0.02);
    let advect = flow_dir * min(flow_len * 36.0, 5.0) * time_sec;
    let p_base = world_xz - advect;
    let wind_dir = flow_dir;

    let warp_t = time_sec * 0.045;
    let macro_p = p_base * 0.0031;
    let warp = vec2<f32>(
        sky_ocean_noise2(macro_p + vec2<f32>(warp_t, -warp_t * 0.7)) - 0.5,
        sky_ocean_noise2(macro_p + vec2<f32>(19.7 - warp_t * 0.6, 7.3 + warp_t * 0.9)) - 0.5,
    ) * 2.0;

    let patch_drift = wind_dir * (time_sec * 6.0);
    let wind_patch = sky_ocean_noise2((p_base - patch_drift) * 0.0019) * 0.62
        + sky_ocean_noise2((p_base - patch_drift * 1.6) * 0.0057 + vec2<f32>(41.3, 17.9)) * 0.38;
    let chop_gain = mix(0.40, 1.40, smoothstep(0.22, 0.78, wind_patch));

    let octaves = select(5u, 7u, quality >= 0.75);
    let exp_boost = select(1.0, 1.22, exp_waves);

    var slope = vec2<f32>(0.0);
    var height = 0.0;
    var weight_sum = 0.0;
    var disp = vec2<f32>(0.0);

    for (var i = 0u; i < octaves; i = i + 1u) {
        let fi = f32(i);
        let cs = SKY_OCEAN_SPREAD_CS[i];
        let d = vec2<f32>(wind_dir.x * cs.x - wind_dir.y * cs.y, wind_dir.x * cs.y + wind_dir.y * cs.x);
        let perp = vec2<f32>(-d.y, d.x);
        let f = SKY_OCEAN_FREQS[i];
        // Identical distance anti-aliasing curve to `q3_enhanced.wgsl::sample_water_waves`.
        let dist_aa = 1.0 / (1.0 + cam_dist * f * 0.0038);
        if dist_aa < 0.02 {
            break;
        }
        let aa_fade = dist_aa * smoothstep(0.02, 0.04, dist_aa);
        let env_p = p_base * (f * 0.32)
            + vec2<f32>(fi * 11.3, fi * 5.7)
            + perp * (time_sec * 0.18);
        let group_env = 0.50 + 1.0 * sky_ocean_noise2(env_p);
        let warp_phase = dot(warp, SKY_OCEAN_WARP_CS[i]) * 1.6;
        let phase = dot(p_base + disp, d) * f - time_sec * SKY_OCEAN_SPEEDS[i] + warp_phase + fi * 1.91;
        let s = sin(phase);
        let c = cos(phase);

        let u = 0.5 + 0.5 * s;
        let su = sqrt(max(u, 1e-4));
        let sharp = u * su;
        let dsharp_du = 1.5 * su;
        let gain = mix(1.0, chop_gain, min(fi / 3.0, 1.0));
        let a = SKY_OCEAN_AMPS[i] * aa_fade * exp_boost * group_env * gain;

        slope += d * (c * dsharp_du * a);
        height += (sharp * 2.0 - 1.0) * a;
        weight_sum += a;
        disp += d * (c * 0.30 / f) * aa_fade;
    }

    let norm_h = clamp((height / max(weight_sum, 1e-4)) * 0.5 + 0.5, 0.0, 1.0);
    return SkyOceanWaveSample(slope * mix(0.78, 1.15, quality), norm_h);
}

fn sky_ocean_sky_fallback(
    refl_dir: vec3<f32>,
    ambient_lin: vec3<f32>,
    exp_ibl: bool,
    exp_sky_tint: vec3<f32>,
    ibl_intensity: f32,
    ibl_w: f32,
) -> vec3<f32> {
    let elev = clamp(refl_dir.y, 0.0, 1.0);
    let base_sky = clamp(
        ambient_lin * vec3<f32>(0.11, 0.14, 0.18),
        vec3<f32>(0.02),
        vec3<f32>(0.16),
    );
    var horizon = base_sky * vec3<f32>(1.06, 1.08, 1.10);
    var zenith = base_sky * vec3<f32>(0.54, 0.64, 0.82);

    if exp_ibl {
        let ibl_tint = clamp(
            exp_sky_tint * clamp(0.45 + 0.45 * ibl_intensity, 0.0, 1.2) * mix(0.25, 1.0, ibl_w),
            vec3<f32>(0.02),
            vec3<f32>(0.36),
        );
        horizon = mix(horizon, ibl_tint * vec3<f32>(0.88, 0.93, 1.00), 0.65);
        zenith = mix(zenith, ibl_tint * vec3<f32>(0.50, 0.60, 0.78), 0.72);
    }

    let cloud_uv = refl_dir.xz / max(elev + 0.28, 0.28) * 0.85;
    let cloud_var = sky_ocean_noise2(cloud_uv) * 0.65
        + sky_ocean_noise2(cloud_uv * 2.3 + vec2<f32>(4.7, 9.1)) * 0.35;
    let cloud_shade = mix(0.78, 1.16, cloud_var);

    var sky = mix(horizon, zenith, pow(elev, 0.52)) * cloud_shade;
    if lights.n_directional_lights > 0u {
        let sun = lights.directional_lights[0];
        let sun_dir = sky_ocean_safe_normalize(sun.direction_to_light, vec3<f32>(0.0, 1.0, 0.0));
        let sun_align = max(dot(refl_dir, sun_dir), 0.0);
        let sun_col = clamp(sun.color.rgb * view.exposure * 0.22, vec3<f32>(0.0), vec3<f32>(1.4));
        sky += sun_col * pow(sun_align, 14.0) * 0.38;
    }
    return sky;
}

@fragment
fn fragment(in: VertexOutput) -> FragmentOutput {
    let vista_scale = max(sky_ocean.scale_and_origin.x, 1e-4);
    let inv_scale = 1.0 / vista_scale;
    let water_quality = clamp(sky_ocean.scale_and_origin.y, 0.0, 1.0);
    let world_xz = (in.world_position.xz - sky_ocean.scale_and_origin.zw) * inv_scale
        + sky_ocean.world_origin_and_fresnel.xy;
    let to_cam = view.world_position - in.world_position.xyz;
    let portal_dist = length(to_cam);
    let cam_dist = portal_dist * inv_scale;

    let flags = u32(sky_ocean.flow_and_flags.w + 0.5);
    let exp_ibl = (flags & 1u) != 0u;
    let env_map_branch = (flags & 2u) != 0u;
    let has_water_tex = (flags & 4u) != 0u;
    let exp_waves = sky_ocean.flow_and_flags.z > 0.5;

    let ws = sky_ocean_sample_waves(
        world_xz,
        globals.time,
        water_quality,
        cam_dist,
        sky_ocean.flow_and_flags.xy,
        exp_waves,
    );
    let n_wave = normalize(vec3<f32>(ws.slope.x, 1.0, ws.slope.y));
    let v_dir = sky_ocean_safe_normalize(to_cam, vec3<f32>(0.0, 1.0, 0.0));

    // Calibrated scene illumination (exact match to `q3_enhanced.wgsl` lines 4348-4357, using
    // the main camera's `GlobalAmbientLight` rather than the portal camera's boosted island fill).
    let raw_ambient = select(
        lights.ambient_color.rgb,
        sky_ocean.main_ambient.rgb,
        sky_ocean.main_ambient.a > 0.5,
    );
    let raw_ambient_lin = raw_ambient * view.exposure;
    let amb_lin = clamp(raw_ambient_lin, vec3<f32>(0.02), vec3<f32>(1.5));
    var sun_lin = vec3<f32>(0.0);
    var sun_dir = vec3<f32>(0.0, 1.0, 0.0);
    var sun_spec_col = vec3<f32>(0.0);
    if lights.n_directional_lights > 0u {
        let sun = lights.directional_lights[0];
        sun_dir = sky_ocean_safe_normalize(sun.direction_to_light, vec3<f32>(0.0, 1.0, 0.0));
        let sun_ndl = max(dot(n_wave, sun_dir), 0.12);
        sun_lin = clamp(sun.color.rgb * view.exposure * 0.18 * sun_ndl, vec3<f32>(0.0), vec3<f32>(1.1));
        let half_v = sky_ocean_safe_normalize(sun_dir + v_dir, vec3<f32>(0.0, 1.0, 0.0));
        let ndh = max(dot(n_wave, half_v), 0.0);
        let spec_lobe = pow(ndh, 110.0) * 0.45 + pow(ndh, 24.0) * 0.05;
        sun_spec_col = clamp(sun.color.rgb * view.exposure * 0.18, vec3<f32>(0.0), vec3<f32>(1.4)) * spec_lobe;
    }
    let illum = clamp(amb_lin * 0.30 + sun_lin, vec3<f32>(0.04), vec3<f32>(0.95));

    // Deep Beer-Lambert scatter + authored surface layer (exact match to `q3_enhanced.wgsl`).
    // When `water_texture` is bound, sample the live playable water texture directly on the GPU
    // (works natively on BC7/BCn and RGBA8 textures with zero CPU readback) in world-space UVs.
    var authored_tint = sky_ocean.authored_albedo.rgb;
    var authored_alpha = sky_ocean.authored_albedo.a;
    if has_water_tex {
        let flow = sky_ocean.flow_and_flags.xy;
        let tex_uv = world_xz / 512.0 + flow * globals.time;
        // Blend crisp scrolled texels near the playable border with high-mip mean in the far sea.
        let lod = clamp(cam_dist / 4096.0, 0.0, 6.0);
        let texel = textureSampleLevel(water_texture, water_sampler, tex_uv, lod);
        authored_tint = texel.rgb * sky_ocean.authored_albedo.rgb;
        authored_alpha = clamp(texel.a * sky_ocean.authored_albedo.a, 0.0, 1.0);
    }
    let authored_lum = dot(authored_tint, vec3<f32>(0.2126, 0.7152, 0.0722));
    let authored_deep = authored_tint * min(1.0, 0.11 / max(authored_lum, 1e-4));
    let default_deep = mix(vec3<f32>(0.010, 0.036, 0.058), authored_deep, 0.35);
    var deep_albedo = mix(
        default_deep,
        mix(sky_ocean.water_fog.rgb * 0.48, authored_deep, 0.25),
        step(0.01, sky_ocean.water_fog.a),
    );

    // Subtle coral-lagoon turquoise reef halos around distant skybox islands (encoded via
    // vertex color green-vs-blue ratio from `generate_skybox.py`).
@if(VERTEX_COLORS) {
    let vc = in.color.rgb;
    let reef_w = smoothstep(0.88, 0.96, vc.g / max(vc.b, 1e-4)) * step(0.03, vc.g);
    deep_albedo = mix(deep_albedo, vec3<f32>(0.022, 0.155, 0.175), reef_w * 0.65);
}

    let wave_shade = mix(0.48, 1.36, ws.height);
    let deep_scatter = deep_albedo * clamp(illum * 0.95, vec3<f32>(0.06), vec3<f32>(0.88)) * wave_shade;
    let authored_surf = authored_tint * min(1.0, 0.20 / max(authored_lum, 1e-4));
    let authored_illum = clamp(illum * 0.95, vec3<f32>(0.14), vec3<f32>(0.90));
    let authored_layer = authored_surf * authored_illum * mix(0.68, 1.22, ws.height);
    let authored_mix = select(0.20, 0.16, authored_alpha >= 0.72);
    let water_body = mix(deep_scatter, authored_layer, authored_mix);

    // Dielectric Fresnel & sky gradient reflection (exact match to `q3_enhanced.wgsl`).
    let n_dot_v = clamp(dot(n_wave, v_dir), 0.0, 1.0);
    let grazing_cap = mix(0.58, 0.42, clamp(cam_dist / 2400.0, 0.0, 1.0));
    let fresnel_strength = max(sky_ocean.world_origin_and_fresnel.z, 0.0);
    let fresnel = clamp(
        (0.02 + 0.68 * pow(1.0 - n_dot_v, 4.4)) * fresnel_strength,
        0.02,
        grazing_cap,
    );
    var refl_dir = reflect(-v_dir, n_wave);
    refl_dir.y = max(refl_dir.y, 0.015);
    refl_dir = normalize(refl_dir);
    let sky_fb = sky_ocean_sky_fallback(
        refl_dir,
        raw_ambient_lin,
        exp_ibl,
        sky_ocean.sky_tint.rgb,
        sky_ocean.world_origin_and_fresnel.w,
        sky_ocean.sky_tint.a,
    ) * mix(0.70, 1.24, clamp(0.5 + dot(ws.slope, vec2<f32>(0.7, 0.7)) * 1.6, 0.0, 1.0));

    let spec_att = sun_spec_col * mix(0.34, 0.20, clamp(cam_dist / 2400.0, 0.0, 1.0));
    var col = vec3<f32>(0.0);
    if env_map_branch {
        // SkyPortalCamera has no `EnvironmentMapLight` cubemap (to avoid over-lighting distant
        // vista islands), so combine `q3_enhanced.wgsl`'s exact `ibl_fill` (`fresnel * 0.42`)
        // with a Rayleigh-cool sky-cubemap proxy (`fresnel * 0.40`) matching the main camera's
        // `EnvironmentMapLight` specular tint across both steep and grazing ocean angles.
        let ibl_fill = sky_fb * (fresnel * 0.42)
            + sky_fb * vec3<f32>(0.58, 0.94, 1.12) * (fresnel * 0.40);
        let weighted_spec = spec_att * mix(0.30, 0.85, fresnel);
        col = water_body * (1.0 - fresnel * 0.35) + ibl_fill + weighted_spec;
    } else {
        col = mix(water_body, sky_fb, fresnel) + spec_att;
    }

@if(DISTANCE_FOG) {
    if fog.mode == 1u && fog.base_color.a > 0.0 {
        let span = max(fog.be.y - fog.be.x, 1e-4);
        let fog_t = clamp((portal_dist - fog.be.x) / span, 0.0, 1.0) * fog.base_color.a;
        col = mix(col, fog.base_color.rgb, fog_t);
    } else if fog.mode == 2u && fog.base_color.a > 0.0 {
        let fog_t = (1.0 - exp(-portal_dist * max(fog.be.x, 0.0))) * fog.base_color.a;
        col = mix(col, fog.base_color.rgb, fog_t);
    }
}

    var out: FragmentOutput;
    out.color = vec4<f32>(col, 1.0);
    return out;
}
