//! CPU mirrors of `q3_enhanced.wgsl` functions, used by tests to pin GPU/CPU parity.

use bevy::mesh::MeshTag;
use bevy::prelude::*;

use super::*;
use crate::render::fog::srgb_encode_vec3;

/// [`MeshTag`] carrying an entity's `shaderRGBA` (`refEntity_t::shaderRGBA`) for
/// `rgbGen` / `alphaGen entity` stages (#278). The colour is stored bit-inverted so untagged
/// meshes (tag `0`) read opaque white, the colour ETGold assumed before.
#[must_use]
pub fn entity_color_mesh_tag(shader_rgba: [u8; 4]) -> MeshTag {
    MeshTag::new(!u32::from_le_bytes(shader_rgba))
}

/// CPU mirror of the shader's entity colour decode (`unpack4x8unorm(~tag)`).
#[must_use]
pub fn entity_color_from_mesh_tag(tag: u32) -> Vec4 {
    let [r, g, b, a] = (!tag).to_le_bytes();
    Vec4::new(r.into(), g.into(), b.into(), a.into()) / 255.0
}

/// CPU mirror of `q3_wave` in `q3_enhanced.wgsl` (used by tests to pin GPU/CPU parity with
/// [`WaveForm::evaluate`]).
#[must_use]
pub fn gpu_wave_reference(code: u32, wave: Vec4, time_sec: f32) -> f32 {
    let raw = wave.z + time_sec * wave.w;
    let t = raw - raw.floor();
    let v = match code {
        Q3_WAVE_SIN => (t * std::f32::consts::TAU).sin(),
        Q3_WAVE_TRIANGLE => {
            if t < 0.25 {
                4.0 * t
            } else if t < 0.75 {
                2.0 - 4.0 * t
            } else {
                4.0 * t - 4.0
            }
        }
        Q3_WAVE_SQUARE => {
            if t < 0.5 {
                1.0
            } else {
                -1.0
            }
        }
        Q3_WAVE_SAWTOOTH => t,
        Q3_WAVE_INVERSE_SAWTOOTH => 1.0 - t,
        _ => return 1.0,
    };
    (wave.x + wave.y * v).clamp(0.0, 1.0)
}

/// ET:Legacy `RB_CalcFogTexCoords` + `RB_FogPass` for the point `pos` (id Tech 3 Z-up) seen
/// from `eye` looking along `forward`: `(fog colour, blend alpha)` of the first volume
/// containing `pos`, or zero alpha outside every volume and while `eye` is inside the volume
/// (the camera-wide fog of [`crate::render::fog::GlobalFogState::effective`] covers that).
/// Mirror of `q3_brush_fog` in `q3_enhanced.wgsl`.
#[must_use]
pub fn brush_fog(volumes: &[Q3FogVolumeUniform], pos: Vec3, eye: Vec3, forward: Vec3) -> Vec4 {
    for v in volumes.iter().take(Q3_MAX_FOG_VOLUMES) {
        let (mins, maxs) = (v.mins.truncate(), v.maxs.truncate());
        if pos.cmplt(mins - Vec3::ONE).any() || pos.cmpgt(maxs + Vec3::ONE).any() {
            continue;
        }
        if eye.cmpge(mins).all() && eye.cmple(maxs).all() {
            return Vec4::ZERO;
        }
        let tc_scale = v.mins.w;
        let s = (pos - eye).dot(forward) * tc_scale;
        let (mut t, mut eye_t) = (0.0, 1.0);
        if v.maxs.w > 0.5 {
            let n = v.surface.truncate();
            t = (v.surface.w - pos.dot(n)) * tc_scale;
            eye_t = (v.surface.w - eye.dot(n)) * tc_scale;
        }
        if eye_t >= 0.0 {
            t += eye_t;
        }
        return v.color.truncate().extend(fog_image_alpha(s, t));
    }
    Vec4::ZERO
}

/// CPU mirror of `q3_hash21` in `q3_enhanced.wgsl` (WGSL `fract(x) = x - floor(x)`).
#[inline]
#[must_use]
fn q3_hash21_cpu(p: Vec2) -> f32 {
    let fract = |v: f32| v - v.floor();
    let p3 = Vec3::new(
        fract(p.x * 0.1031),
        fract(p.y * 0.1031),
        fract(p.x * 0.1031),
    );
    let d = p3.dot(Vec3::new(p3.y, p3.z, p3.x) + Vec3::splat(33.33));
    fract((p3.x + p3.y) * d)
}

/// CPU mirror of `q3_noise2` in `q3_enhanced.wgsl`.
#[inline]
#[must_use]
fn q3_noise2_cpu(p: Vec2) -> f32 {
    let i = p.floor();
    let f = p - i;
    let u = f * f * (Vec2::splat(3.0) - 2.0 * f);
    let a = q3_hash21_cpu(i);
    let b = q3_hash21_cpu(i + Vec2::X);
    let c = q3_hash21_cpu(i + Vec2::Y);
    let d = q3_hash21_cpu(i + Vec2::ONE);
    a.lerp(b, u.x).lerp(c.lerp(d, u.x), u.y)
}

/// CPU mirror of `q3_water_fbm` in `q3_enhanced.wgsl`.
#[must_use]
fn q3_water_fbm_cpu(mut p: Vec2) -> f32 {
    let mut acc = 0.0_f32;
    let mut amp = 0.55_f32;
    for _ in 0..3 {
        acc += q3_noise2_cpu(p) * amp;
        let rx = 0.8 * p.x + 0.6 * p.y;
        let ry = -0.6 * p.x + 0.8 * p.y;
        p = Vec2::new(rx, ry) * 2.07 + Vec2::new(17.3, 9.2);
        amp *= 0.48;
    }
    acc.clamp(0.0, 1.0)
}

/// Smooth Hermite interpolation mirroring WGSL `smoothstep`.
#[inline]
#[must_use]
fn smoothstep_cpu(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-6)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// CPU mirror of `Q3WaterWaveSample` in `q3_enhanced.wgsl` (#5).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaterWaveSampleCpu {
    /// Analytical horizontal wave slope `(dh/dx, dh/dz)`.
    pub slope: Vec2,
    /// Normalized wave height in `[0, 1]`.
    pub height: f32,
    /// Wave crest factor in `[0, 1]`.
    pub crest: f32,
}

/// CPU mirror of `sample_water_waves` in `q3_enhanced.wgsl` (#5): multi-scale world-space domain
/// warping before octave 0, cross-directional swell breakup, and relaxed mid-range distance AA.
#[must_use]
pub fn sample_water_waves_cpu(
    world_xz: Vec2,
    time_sec: f32,
    quality: f32,
    cam_dist: f32,
    flow: Vec2,
    exp_waves: bool,
) -> WaterWaveSampleCpu {
    let flow_len = flow.length();
    let flow_dir = if flow_len > 0.02 {
        flow / flow_len.max(1e-4)
    } else {
        Vec2::new(0.84, 0.54)
    };
    let advect = flow_dir * (flow_len * 36.0).min(28.0) * time_sec;
    let p_base = world_xz - advect;

    let warp_t = time_sec * 0.14;
    let macro_p = p_base * 0.0042;
    let warp_macro = Vec2::new(
        q3_noise2_cpu(macro_p + Vec2::new(warp_t, -warp_t * 0.7)) - 0.5,
        q3_noise2_cpu(macro_p + Vec2::new(19.7 - warp_t * 0.6, 7.3 + warp_t * 0.9)) - 0.5,
    ) * 68.0;
    let mid_p = p_base * 0.0135;
    let warp_mid = Vec2::new(
        q3_noise2_cpu(mid_p + Vec2::new(-warp_t * 1.3, warp_t * 1.1)) - 0.5,
        q3_noise2_cpu(mid_p + Vec2::new(5.9 + warp_t * 1.2, 23.1 - warp_t * 0.8)) - 0.5,
    ) * 24.0;
    let p = p_base + warp_macro + warp_mid;

    const DIRS: [Vec2; 7] = [
        Vec2::new(0.866, 0.500),
        Vec2::new(-0.574, 0.819),
        Vec2::new(0.259, -0.966),
        Vec2::new(-0.927, -0.375),
        Vec2::new(0.731, -0.682),
        Vec2::new(-0.342, 0.940),
        Vec2::new(0.978, 0.208),
    ];
    const FREQS: [f32; 7] = [0.019, 0.031, 0.050, 0.082, 0.132, 0.215, 0.345];
    const SPEEDS: [f32; 7] = [1.25, 1.68, 2.15, 2.74, 3.42, 4.18, 5.10];
    const AMPS: [f32; 7] = [0.082, 0.080, 0.074, 0.064, 0.050, 0.036, 0.024];

    let octaves = if quality >= 0.75 { 7 } else { 5 };
    let exp_boost = if exp_waves { 1.22 } else { 1.0 };

    let mut slope = Vec2::ZERO;
    let mut height = 0.0_f32;
    let mut weight_sum = 0.0_f32;
    let mut domain_warp = Vec2::ZERO;

    for i in 0..octaves {
        let d = DIRS[i];
        let perp = Vec2::new(-d.y, d.x);
        let f = FREQS[i];
        let dist_aa = 1.0 / (1.0 + cam_dist * f * 0.0038);
        let env_p = p_base * (f * 0.32)
            + Vec2::new(i as f32 * 11.3, i as f32 * 5.7)
            + perp * (time_sec * 0.18);
        let group_env = 0.55 + 0.90 * q3_noise2_cpu(env_p);
        let phase = (p + domain_warp).dot(d) * f + time_sec * SPEEDS[i] + i as f32 * 1.91;
        let (s, c) = phase.sin_cos();

        let u = (0.5 + 0.5 * s).max(1e-4);
        let sharp = u.powf(1.5);
        let dsharp_du = 1.5 * u.sqrt();
        let a = AMPS[i] * dist_aa * exp_boost * group_env;

        let grad = c * dsharp_du * a;
        slope += d * grad;
        height += (sharp * 2.0 - 1.0) * a;
        weight_sum += a;

        domain_warp += (d * (c * 14.0) + perp * (s * 16.0)) * dist_aa;
    }

    let norm_h = ((height / weight_sum.max(1e-4)) * 0.5 + 0.5).clamp(0.0, 1.0);
    let crest = smoothstep_cpu(0.58, 0.96, norm_h);
    WaterWaveSampleCpu {
        slope: slope * 0.78_f32.lerp(1.15, quality),
        height: norm_h,
        crest,
    }
}

/// Inputs to [`evaluate_water_shading_breakdown`]: a deterministic CPU mirror of `water_hq_active`
/// in `q3_enhanced.wgsl` separating body, reflection, depth, and foam contributions (#5).
#[derive(Debug, Clone, Copy)]
pub struct WaterShadingInputs {
    /// World XZ coordinate of the water fragment (Bevy space).
    pub world_xz: Vec2,
    /// Shader clock in seconds.
    pub time_sec: f32,
    /// Active water quality in `0..=1`.
    pub water_quality: f32,
    /// Camera distance to water fragment.
    pub cam_dist: f32,
    /// View direction from fragment toward camera (unit Bevy Y-up vector).
    pub view_dir: Vec3,
    /// Authored composited water RGBA (linear RGB, coverage alpha).
    pub authored_albedo: Vec4,
    /// `Q3EnhancedUniform::water_tint` (`rgb` tint, `w` Fresnel scale).
    pub water_tint: Vec4,
    /// Whether the water shader uses `Q3_FLAG_LAYER_COVERAGE` (e.g. Battery `ocean_*`).
    pub is_layered_ocean: bool,
    /// Refracted underwater background colour (post-exposure linear).
    pub refracted_bg: Vec3,
    /// Optical ray depth along refracted view (Quake units).
    pub optical_depth: f32,
    /// Vertical water depth above seabed (Quake units).
    pub vertical_depth: f32,
    /// Active `waterfogvars` tint (`rgb` linear, `w` > 0.01 when valid).
    pub water_fog: Vec4,
    /// Post-exposure `GlobalAmbientLight` linear RGB.
    pub ambient_lin: Vec3,
    /// Post-exposure primary directional sun linear RGB (before `0.18 * ndl` scale).
    pub sun_color_lin: Vec3,
    /// Normalized direction toward primary sun (Bevy Y-up).
    pub sun_dir: Vec3,
    /// Optional active distance fog colour (linear RGB) and alpha (`0` when fog is off).
    pub map_fog_linear: Option<Vec4>,
    /// Optional Visual Lab sky probe tint (linear RGB).
    pub ibl_sky_tint: Option<Vec3>,
    /// Depth absorption scale (`exp_wind.w`, `0` uses default `0.0135`).
    pub depth_absorption_scale: f32,
}

/// Separated water shading contributions returned by [`evaluate_water_shading_breakdown`] (#5).
#[derive(Debug, Clone, Copy)]
pub struct WaterShadingBreakdown {
    /// Water body contribution (refraction + Beer-Lambert scatter + authored sea layer, linear).
    pub body: Vec3,
    /// Calibrated dielectric Fresnel weight in `[0.02, 0.62]`.
    pub fresnel: f32,
    /// Beer-Lambert optical transmittance `(r, g, b)` at `optical_depth`.
    pub depth_transmittance: Vec3,
    /// Shoreline contact foam blend factor in `[0, 0.58]`.
    pub foam_amount: f32,
    /// Overcast-calibrated shoreline foam colour (linear).
    pub foam_color: Vec3,
    /// Final composited water colour (linear, before distance fog).
    pub final_linear: Vec3,
    /// Final composited water colour encoded to display sRGB (`0..=1`, before distance fog).
    pub final_srgb: Vec3,
}

/// Evaluates the separated body / reflection / depth / foam breakdown matching `water_hq_active`
/// in `q3_enhanced.wgsl` (#5).
#[must_use]
pub fn evaluate_water_shading_breakdown(inputs: &WaterShadingInputs) -> WaterShadingBreakdown {
    let ws = sample_water_waves_cpu(
        inputs.world_xz,
        inputs.time_sec,
        inputs.water_quality,
        inputs.cam_dist,
        Vec2::ZERO,
        false,
    );
    let n = Vec3::new(ws.slope.x, 1.0, ws.slope.y).normalize_or(Vec3::Y);
    let v = inputs.view_dir.normalize_or(Vec3::Y);

    let amb_lin = inputs
        .ambient_lin
        .clamp(Vec3::splat(0.02), Vec3::splat(1.5));
    let sun_dir = inputs.sun_dir.normalize_or(Vec3::Y);
    let sun_ndl = n.dot(sun_dir).max(0.12);
    let sun_lin = (inputs.sun_color_lin * 0.18 * sun_ndl).clamp(Vec3::ZERO, Vec3::splat(1.1));
    let illum = (amb_lin * 0.30 + sun_lin).clamp(Vec3::splat(0.04), Vec3::splat(0.95));

    let authored_tint =
        inputs.authored_albedo.truncate() * Vec3::ONE.lerp(inputs.water_tint.truncate(), 0.28);
    let default_deep = Vec3::new(0.016, 0.036, 0.048).lerp(authored_tint * 0.72, 0.72);
    let deep_albedo = if inputs.water_fog.w >= 0.01 {
        (inputs.water_fog.truncate() * 0.58).lerp(authored_tint * 0.55, 0.35)
    } else {
        default_deep
    };
    let authored_lum = inputs
        .authored_albedo
        .truncate()
        .dot(Vec3::new(0.2126, 0.7152, 0.0722));
    let wave_shade =
        0.74_f32.lerp(1.24, ws.height) * 0.86_f32.lerp(1.16, (authored_lum * 6.0).clamp(0.0, 1.0));
    let deep_scatter =
        deep_albedo * (illum * 0.90).clamp(Vec3::splat(0.05), Vec3::splat(0.85)) * wave_shade;
    let depth_k = if inputs.depth_absorption_scale > 0.001 {
        inputs.depth_absorption_scale.max(0.005) * 1.15
    } else {
        0.0135
    };
    let sigma = Vec3::new(1.75, 0.96, 0.68) * depth_k;
    let transmittance = Vec3::new(
        (-inputs.optical_depth * sigma.x).exp(),
        (-inputs.optical_depth * sigma.y).exp(),
        (-inputs.optical_depth * sigma.z).exp(),
    );
    let mut body = inputs.refracted_bg * transmittance + deep_scatter * (Vec3::ONE - transmittance);
    let authored_illum = (illum * 1.05).clamp(Vec3::splat(0.18), Vec3::splat(1.05));
    let authored_layer = authored_tint * authored_illum * 0.84_f32.lerp(1.16, ws.height);
    let depth_authored_ramp = smoothstep_cpu(4.0, 40.0, inputs.optical_depth);
    let base_authored_w = if inputs.is_layered_ocean || inputs.authored_albedo.w >= 0.72 {
        0.54
    } else {
        0.28
    };
    let authored_mix =
        (base_authored_w * 0.45_f32.lerp(1.0, depth_authored_ramp)).clamp(0.12, 0.58);
    body = body.lerp(authored_layer, authored_mix);

    let n_dot_v = n.dot(v).clamp(0.0, 1.0);
    let grazing_cap = 0.62_f32.lerp(0.48, (inputs.cam_dist / 2400.0).clamp(0.0, 1.0));
    let fresnel =
        ((0.02 + 0.72 * (1.0 - n_dot_v).powf(4.2)) * inputs.water_tint.w).clamp(0.02, grazing_cap);

    let mut refl_dir = -v - 2.0 * (-v).dot(n) * n;
    refl_dir.y = refl_dir.y.max(0.015);
    refl_dir = refl_dir.normalize_or(Vec3::Y);

    let elev = refl_dir.y.clamp(0.0, 1.0);
    let base_sky =
        (amb_lin * Vec3::new(0.11, 0.14, 0.18)).clamp(Vec3::splat(0.02), Vec3::splat(0.16));
    let mut horizon = base_sky * Vec3::new(1.06, 1.08, 1.10);
    let mut zenith = base_sky * Vec3::new(0.54, 0.64, 0.82);
    if let Some(ibl) = inputs.ibl_sky_tint {
        let ibl_tint = (ibl * 0.90).clamp(Vec3::splat(0.02), Vec3::splat(0.36));
        horizon = horizon.lerp(ibl_tint * Vec3::new(0.88, 0.93, 1.00), 0.65);
        zenith = zenith.lerp(ibl_tint * Vec3::new(0.50, 0.60, 0.78), 0.72);
    }
    if let Some(fog_lin) = inputs.map_fog_linear
        && fog_lin.w > 0.0
    {
        let fog_horizon = (fog_lin.truncate() * 0.65).clamp(Vec3::splat(0.02), Vec3::splat(0.22));
        let fog_mix = 0.42 * fog_lin.w;
        horizon = horizon.lerp(fog_horizon, fog_mix);
        zenith = zenith.lerp(fog_horizon * Vec3::new(0.56, 0.64, 0.78), fog_mix * 0.40);
    }
    let cloud_uv = Vec2::new(refl_dir.x, refl_dir.z) / (elev + 0.28).max(0.28) * 0.85;
    let cloud_var =
        q3_noise2_cpu(cloud_uv) * 0.65 + q3_noise2_cpu(cloud_uv * 2.3 + Vec2::new(4.7, 9.1)) * 0.35;
    let cloud_shade = 0.78_f32.lerp(1.16, cloud_var);
    let mut sky_fb = horizon.lerp(zenith, elev.powf(0.52)) * cloud_shade;
    let sun_align = refl_dir.dot(sun_dir).max(0.0);
    let sun_glow_col = (inputs.sun_color_lin * 0.22).clamp(Vec3::ZERO, Vec3::splat(1.4));
    sky_fb += sun_glow_col * sun_align.powf(14.0) * 0.38;
    sky_fb *= 0.82_f32.lerp(
        1.18,
        (0.5 + ws.slope.dot(Vec2::splat(0.7)) * 1.4).clamp(0.0, 1.0),
    );

    let mut col = body.lerp(sky_fb, fresnel);

    let shore_depth = inputs.optical_depth.min(inputs.vertical_depth * 1.25);
    let f_warp = Vec2::new(
        q3_water_fbm_cpu(
            inputs.world_xz * 0.028 + Vec2::new(inputs.time_sec * 0.07, -inputs.time_sec * 0.05),
        ) - 0.5,
        q3_water_fbm_cpu(
            inputs.world_xz * 0.028
                + Vec2::new(11.4 - inputs.time_sec * 0.06, 6.2 + inputs.time_sec * 0.08),
        ) - 0.5,
    ) * 10.0;
    let fp = inputs.world_xz + f_warp;
    let foam_macro =
        q3_water_fbm_cpu(fp * 0.045 + Vec2::new(inputs.time_sec * 0.11, -inputs.time_sec * 0.09));
    let foam_detail =
        q3_water_fbm_cpu(fp * 0.17 - Vec2::new(inputs.time_sec * 0.16, inputs.time_sec * 0.13));
    let lacy = foam_macro * 0.52 + foam_detail * 0.48;
    let contact_width = 2.5_f32.lerp(8.0, foam_macro);
    let contact_mask =
        (1.0 - smoothstep_cpu(0.4, contact_width, shore_depth)) * smoothstep_cpu(0.36, 0.72, lacy);
    let meniscus =
        (1.0 - smoothstep_cpu(0.2, 3.5, shore_depth)) * smoothstep_cpu(0.28, 0.62, foam_detail);
    let foam_amount = (contact_mask * 0.62 + meniscus * 0.32).clamp(0.0, 0.58);
    let foam_color =
        Vec3::new(0.76, 0.81, 0.86) * (illum * 0.72).clamp(Vec3::splat(0.08), Vec3::splat(0.45));
    col = col.lerp(foam_color, foam_amount);

    WaterShadingBreakdown {
        body,
        fresnel,
        depth_transmittance: transmittance,
        foam_amount,
        foam_color,
        final_linear: col,
        final_srgb: srgb_encode_vec3(col),
    }
}
