//! CPU reference evaluation of Quake 3 / W:ET shader stage semantics.
//!
//! These pure functions mirror ET:Legacy's fixed-function pipeline (`tr_shade.c`,
//! `tr_shade_calc.c`) so that the GPU implementation in the client renderer (`q3_enhanced.wgsl`
//! and the CPU deform system) can be unit-tested without a GPU:
//! - per-stage `blendFunc` evaluation and N-stage composition ([`apply_blend`],
//!   [`composite_stages`]);
//! - `rgbGen` / `alphaGen` evaluation ([`evaluate_rgb_gen`], [`evaluate_alpha_gen`]);
//! - `animMap` frame selection ([`anim_map_frame`]);
//! - `deformVertexes wave/move/bulge/normal/projectionShadow` ([`apply_vertex_deforms`],
//!   [`apply_vertex_deforms_with_normals`], [`projection_shadow_deform`]), `text0..7`
//!   ([`deform_hides_surface`]) and `autosprite` / `autosprite2` re-orientation
//!   ([`autosprite_quad`], [`autosprite2_quad`]).
//!
//! All vectors are in id Tech 3 Z-up world space unless noted otherwise; the autosprite helpers
//! are coordinate-system agnostic as long as all inputs share one space.

use glam::{Vec2, Vec3, Vec4};

use crate::ir::{
    AlphaGen, BlendFactor, BlendFunc, DeformVertexes, MapSource, RgbGen, ShaderDef, ShaderStage,
    WaveForm, WaveFunc,
};

/// Numeric GPU code for a [`BlendFactor`]; must stay in sync with `q3_enhanced.wgsl`.
#[must_use]
pub const fn blend_factor_code(factor: BlendFactor) -> u32 {
    match factor {
        BlendFactor::Zero => 0,
        BlendFactor::One => 1,
        BlendFactor::SrcColor => 2,
        BlendFactor::OneMinusSrcColor => 3,
        BlendFactor::DstColor => 4,
        BlendFactor::OneMinusDstColor => 5,
        BlendFactor::SrcAlpha => 6,
        BlendFactor::OneMinusSrcAlpha => 7,
        BlendFactor::DstAlpha => 8,
        BlendFactor::OneMinusDstAlpha => 9,
        BlendFactor::SrcAlphaSaturate => 10,
    }
}

/// Per-channel weight of a GL blend factor given the incoming `src` and framebuffer `dst` colors.
#[must_use]
pub fn blend_factor_weight(factor: BlendFactor, src: Vec4, dst: Vec4) -> Vec4 {
    match factor {
        BlendFactor::Zero => Vec4::ZERO,
        BlendFactor::One => Vec4::ONE,
        BlendFactor::SrcColor => src,
        BlendFactor::OneMinusSrcColor => Vec4::ONE - src,
        BlendFactor::DstColor => dst,
        BlendFactor::OneMinusDstColor => Vec4::ONE - dst,
        BlendFactor::SrcAlpha => Vec4::splat(src.w),
        BlendFactor::OneMinusSrcAlpha => Vec4::splat(1.0 - src.w),
        BlendFactor::DstAlpha => Vec4::splat(dst.w),
        BlendFactor::OneMinusDstAlpha => Vec4::splat(1.0 - dst.w),
        BlendFactor::SrcAlphaSaturate => {
            let f = src.w.min(1.0 - dst.w);
            Vec4::new(f, f, f, 1.0)
        }
    }
}

/// Evaluates the GL blend equation `src * f_src + dst * f_dst`, clamped to `[0, 1]` like an
/// 8-bit framebuffer. `None` means no `blendFunc` (`GL_ONE, GL_ZERO`: replace).
#[must_use]
pub fn apply_blend(func: Option<BlendFunc>, src: Vec4, dst: Vec4) -> Vec4 {
    let Some(func) = func else {
        return src.clamp(Vec4::ZERO, Vec4::ONE);
    };
    let out = src * blend_factor_weight(func.src, src, dst)
        + dst * blend_factor_weight(func.dst, src, dst);
    out.clamp(Vec4::ZERO, Vec4::ONE)
}

/// Evaluates the constant (per-material) part of a stage `rgbGen` for one vertex (`vertex_rgb`
/// in `[0, 1]`) at `time_sec`.
///
/// Entity colours are assumed white (the usual model `shaderRGBA`) and `tr.identityLight` is
/// `1` (ETGold has no hardware-gamma overbright). `lightingDiffuse` evaluates to white (lit with
/// real-time lights).
#[must_use]
pub fn evaluate_rgb_gen(rgb_gen: &RgbGen, vertex_rgb: Vec3, time_sec: f32) -> Vec3 {
    match *rgb_gen {
        RgbGen::Identity
        | RgbGen::IdentityLighting
        | RgbGen::Environment
        | RgbGen::Entity
        | RgbGen::LightingDiffuse => Vec3::ONE,
        RgbGen::OneMinusEntity => Vec3::ZERO,
        // ET `RB_CalcWaveColor` clamps the waveform to [0, 1].
        RgbGen::Wave(wave) => Vec3::splat(clamped_wave(&wave, time_sec)),
        RgbGen::Vertex | RgbGen::ExactVertex => vertex_rgb.clamp(Vec3::ZERO, Vec3::ONE),
        RgbGen::OneMinusVertex => Vec3::ONE - vertex_rgb.clamp(Vec3::ZERO, Vec3::ONE),
        RgbGen::Const(c) => c.clamp(Vec3::ZERO, Vec3::ONE),
    }
}

/// Evaluates the constant (per-material) part of a stage `alphaGen` for one vertex
/// (`vertex_alpha` in `[0, 1]`) at `time_sec`.
///
/// View-dependent modes (`lightingSpecular`, `portal`, `normalzfade`) evaluate to `1`: the
/// renderer multiplies them in per fragment.
/// Entity alpha is assumed opaque.
#[must_use]
pub fn evaluate_alpha_gen(alpha_gen: &AlphaGen, vertex_alpha: f32, time_sec: f32) -> f32 {
    match *alpha_gen {
        AlphaGen::Identity
        | AlphaGen::Entity
        | AlphaGen::LightingSpecular
        | AlphaGen::Portal(_)
        | AlphaGen::NormalZFade { .. } => 1.0,
        AlphaGen::OneMinusEntity => 0.0,
        AlphaGen::Wave(wave) => clamped_wave(&wave, time_sec),
        AlphaGen::Vertex => vertex_alpha.clamp(0.0, 1.0),
        AlphaGen::OneMinusVertex => 1.0 - vertex_alpha.clamp(0.0, 1.0),
        AlphaGen::Const(a) => a.clamp(0.0, 1.0),
    }
}

fn clamped_wave(wave: &WaveForm, time_sec: f32) -> f32 {
    let v = wave.evaluate(time_sec);
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        1.0
    }
}

/// Final colour a stage feeds into the blend unit: `texel * (rgbGen, alphaGen)` (GL_MODULATE).
#[must_use]
pub fn evaluate_stage_color(stage: &ShaderStage, texel: Vec4, vertex: Vec4, time_sec: f32) -> Vec4 {
    let rgb = evaluate_rgb_gen(&stage.rgb_gen, vertex.truncate(), time_sec);
    let a = evaluate_alpha_gen(&stage.alpha_gen, vertex.w, time_sec);
    texel * rgb.extend(a)
}

/// CPU "golden" reference of ET's multi-pass stage iterator for a single pixel.
///
/// `texels[i]` is the sampled colour of `shader.stages[i]` (for `$lightmap` stages: the
/// lightmap texel); missing entries sample white. The framebuffer starts as opaque black and
/// every stage is blended with its own `blendFunc` (`None` replaces).
#[must_use]
pub fn composite_stages(shader: &ShaderDef, texels: &[Vec4], vertex: Vec4, time_sec: f32) -> Vec4 {
    shader
        .stages
        .iter()
        .enumerate()
        .fold(Vec4::new(0.0, 0.0, 0.0, 1.0), |dst, (i, stage)| {
            let texel = texels.get(i).copied().unwrap_or(Vec4::ONE);
            let src = if matches!(stage.map, Some(MapSource::Lightmap)) {
                texel
            } else {
                evaluate_stage_color(stage, texel, vertex, time_sec)
            };
            apply_blend(stage.blend_func, src, dst)
        })
}

/// Selects the `animMap` frame index exactly like ET:Legacy `R_BindAnimatedImage`:
/// `floor(time * frequency)` wrapped by the frame count (negative indices clamp to frame 0).
#[must_use]
pub fn anim_map_frame(time_sec: f32, frequency: f32, frame_count: usize) -> usize {
    if frame_count <= 1 {
        return 0;
    }
    let raw = f64::from(time_sec) * f64::from(frequency);
    if !raw.is_finite() || raw < 0.0 {
        return 0;
    }
    // `raw` is finite and non-negative here; saturating float->int casts are well-defined.
    let index = raw.floor() as u64;
    (index % frame_count as u64) as usize
}

/// Returns `true` if `deforms` contains a camera-facing `autosprite` / `autosprite2` deform.
#[must_use]
pub fn has_autosprite(deforms: &[DeformVertexes]) -> bool {
    deforms
        .iter()
        .any(|d| matches!(d, DeformVertexes::AutoSprite | DeformVertexes::AutoSprite2))
}

/// Returns `true` if `deforms` contains a time-varying deform the CPU deform system must
/// re-evaluate every frame (`wave`, `move`, `bulge`, `normal`).
#[must_use]
pub fn has_animated_deform(deforms: &[DeformVertexes]) -> bool {
    has_positional_deform(deforms)
        || deforms
            .iter()
            .any(|d| matches!(d, DeformVertexes::Normal { .. }))
}

/// Returns `true` if `deforms` perturbs vertex normals (`deformVertexes normal`).
#[must_use]
pub fn has_normal_deform(deforms: &[DeformVertexes]) -> bool {
    deforms
        .iter()
        .any(|d| matches!(d, DeformVertexes::Normal { .. }))
}

/// Returns `true` if the stock renderer draws nothing for a surface with `deforms`:
/// `deformVertexes text0..7` replaces the quad with `refdef.text[n]` glyphs (`DeformText`), and
/// the ET cgame never fills `refdef.text`, so the tessellation is cleared.
#[must_use]
pub fn deform_hides_surface(deforms: &[DeformVertexes]) -> bool {
    deforms.iter().any(|d| matches!(d, DeformVertexes::Text(_)))
}

/// Returns `true` if `deforms` contains a time-varying positional deform (`wave`, `move`, `bulge`).
#[must_use]
pub fn has_positional_deform(deforms: &[DeformVertexes]) -> bool {
    deforms.iter().any(|d| {
        matches!(
            d,
            DeformVertexes::Wave { .. }
                | DeformVertexes::Move { .. }
                | DeformVertexes::Bulge { .. }
        )
    })
}

/// Applies the positional `deformVertexes` in declaration order to `positions` (Z-up world
/// space), matching `RB_CalcDeformVertexes`, `RB_CalcMoveVertexes`, `RB_CalcBulgeVertexes`
/// and `RB_ProjectionShadowDeform` (world entity). `normals`/`uvs` are indexed like
/// `positions`; missing entries default to `+Z` / `(0, 0)`. A `deformVertexes normal` pass
/// perturbs a scratch copy of `normals` that later passes use (use
/// [`apply_vertex_deforms_with_normals`] to keep the perturbed normals). Camera-dependent
/// deforms (`autosprite*`) are ignored here.
pub fn apply_vertex_deforms(
    deforms: &[DeformVertexes],
    positions: &mut [Vec3],
    normals: &[Vec3],
    uvs: &[Vec2],
    time_sec: f32,
) {
    if has_normal_deform(deforms) {
        let mut scratch = normals.to_vec();
        apply_vertex_deforms_with_normals(deforms, positions, &mut scratch, uvs, time_sec);
        return;
    }
    for deform in deforms {
        apply_positional_deform(deform, positions, normals, uvs, time_sec);
    }
}

/// [`apply_vertex_deforms`] writing `deformVertexes normal` perturbations into `normals`
/// (ET:Legacy `RB_CalcDeformNormals`), so later passes and lighting see them.
pub fn apply_vertex_deforms_with_normals(
    deforms: &[DeformVertexes],
    positions: &mut [Vec3],
    normals: &mut [Vec3],
    uvs: &[Vec2],
    time_sec: f32,
) {
    for deform in deforms {
        if let DeformVertexes::Normal {
            amplitude,
            frequency,
        } = *deform
        {
            deform_normals(positions, normals, amplitude, frequency, time_sec);
        } else {
            apply_positional_deform(deform, positions, normals, uvs, time_sec);
        }
    }
}

/// ET:Legacy `RB_CalcDeformNormals`: adds 4D lattice noise of the vertex position and time to
/// every normal component, then renormalizes.
pub fn deform_normals(
    positions: &[Vec3],
    normals: &mut [Vec3],
    amplitude: f32,
    frequency: f32,
    time_sec: f32,
) {
    const SCALE: f32 = 0.98;
    let t = time_sec * frequency;
    let ft = t.floor();
    if !ft.is_finite() {
        for (_, n) in positions.iter().zip(normals.iter_mut()) {
            let perturbed = *n + Vec3::ZERO * amplitude;
            if perturbed.is_finite() {
                *n = perturbed.normalize_or(*n);
            }
        }
        return;
    }
    let it0 = (ft as i64 as usize) & 255;
    let it1 = (it0 + 1) & 255;
    let dt = t - ft;
    let pits = [NOISE_PERM[it0] as usize, NOISE_PERM[it1] as usize];

    for (p, n) in positions.iter().zip(normals.iter_mut()) {
        let q = *p * SCALE;
        let delta = if q.x.abs() < 1e6 && q.y.is_finite() && q.z.is_finite() {
            noise_4d_triple_x(q.x, q.y, q.z, dt, pits)
        } else {
            Vec3::new(
                noise_4d(q.x, q.y, q.z, t),
                noise_4d(100.0 + q.x, q.y, q.z, t),
                noise_4d(200.0 + q.x, q.y, q.z, t),
            )
        };
        let perturbed = *n + delta * amplitude;
        if perturbed.is_finite() {
            *n = perturbed.normalize_or(*n);
        }
    }
}

/// ET:Legacy `RB_ProjectionShadowDeform`: flattens `positions` onto the shadow plane along the
/// entity light direction. `ground` is the entity-local world up axis and `ground_dist` the
/// entity origin height above `shadowPlane`; light directions shallower than 60 degrees are
/// steepened like the reference.
pub fn projection_shadow_deform(
    positions: &mut [Vec3],
    light_dir: Vec3,
    ground: Vec3,
    ground_dist: f32,
) {
    let mut light_dir = light_dir;
    let mut d = light_dir.dot(ground);
    // Don't let the shadows get too long or go negative.
    if d < 0.5 {
        light_dir += ground * (0.5 - d);
        d = light_dir.dot(ground);
    }
    if d.abs() <= f32::EPSILON {
        return;
    }
    let light = light_dir / d;
    for p in positions.iter_mut() {
        let h = p.dot(ground) + ground_dist;
        *p -= light * h;
    }
}

const fn build_noise_perm() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        // `s_noise_perm[i & 255]`: a value in `0..=255`.
        let h = crate::ir::smooth_value_noise_1d_hash(i as i64);
        table[i] = (((h + 1.0) * 127.5) as i64 & 255) as u8;
        i += 1;
    }
    table
}

const fn build_noise_vals() -> [f32; 256] {
    let mut table = [0.0_f32; 256];
    let mut i = 0usize;
    while i < 256 {
        table[i] = crate::ir::smooth_value_noise_1d_hash(i as i64 + 4096);
        i += 1;
    }
    table
}

const NOISE_PERM: [u8; 256] = build_noise_perm();
const NOISE_VALS: [f32; 256] = build_noise_vals();

/// Deterministic 4D lattice value noise in `[-1, 1]` with the structure of ET:Legacy
/// `R_NoiseGet4f` (256-entry value table indexed through a permutation, quadrilinear blend).
/// The reference tables come from the C library `rand()`, so the exact values are
/// platform-specific; a fixed hash stands in for them.
#[must_use]
pub fn noise_4d(x: f32, y: f32, z: f32, t: f32) -> f32 {
    let (fx, fy, fz, ft) = (x.floor(), y.floor(), z.floor(), t.floor());
    if !(fx.is_finite() && fy.is_finite() && fz.is_finite() && ft.is_finite()) {
        return 0.0;
    }
    let ix0 = (fx as i64 as usize) & 255;
    let iy0 = (fy as i64 as usize) & 255;
    let iz0 = (fz as i64 as usize) & 255;
    let it0 = (ft as i64 as usize) & 255;
    let ix1 = (ix0 + 1) & 255;
    let iy1 = (iy0 + 1) & 255;
    let iz1 = (iz0 + 1) & 255;
    let it1 = (it0 + 1) & 255;

    let (dx, dy, dz, dt) = (x - fx, y - fy, z - fz, t - ft);
    let lerp = |a: f32, b: f32, f: f32| a + (b - a) * f;
    let val = |ix: usize, piy: usize| NOISE_VALS[NOISE_PERM[(ix + piy) & 255] as usize];

    let pits = [NOISE_PERM[it0] as usize, NOISE_PERM[it1] as usize];
    let mut layer = [0.0_f32; 2];
    for (slot, pit) in layer.iter_mut().zip(pits) {
        let piz0 = NOISE_PERM[(iz0 + pit) & 255] as usize;
        let piz1 = NOISE_PERM[(iz1 + pit) & 255] as usize;

        let piy00 = NOISE_PERM[(iy0 + piz0) & 255] as usize;
        let piy10 = NOISE_PERM[(iy1 + piz0) & 255] as usize;
        let front = lerp(
            lerp(val(ix0, piy00), val(ix1, piy00), dx),
            lerp(val(ix0, piy10), val(ix1, piy10), dx),
            dy,
        );

        let piy01 = NOISE_PERM[(iy0 + piz1) & 255] as usize;
        let piy11 = NOISE_PERM[(iy1 + piz1) & 255] as usize;
        let back = lerp(
            lerp(val(ix0, piy01), val(ix1, piy01), dx),
            lerp(val(ix0, piy11), val(ix1, piy11), dx),
            dy,
        );
        *slot = lerp(front, back, dz);
    }
    lerp(layer[0], layer[1], dt)
}

/// Evaluates `noise_4d` simultaneously at `(x, y, z, t)`, `(100 + x, y, z, t)`, and
/// `(200 + x, y, z, t)` with pre-hoisted `t` parameters (`dt`, `pits`), computing the shared
/// `y`/`z`/`t` floor and permutation lookups once per vertex instead of three times.
#[inline]
fn noise_4d_triple_x(x: f32, y: f32, z: f32, dt: f32, pits: [usize; 2]) -> Vec3 {
    let (fx, fy, fz) = (x.floor(), y.floor(), z.floor());
    let ix0_a = (fx as i64 as usize) & 255;
    let ix0_b = (ix0_a + 100) & 255;
    let ix0_c = (ix0_a + 200) & 255;
    let ix1_a = (ix0_a + 1) & 255;
    let ix1_b = (ix0_b + 1) & 255;
    let ix1_c = (ix0_c + 1) & 255;

    let iy0 = (fy as i64 as usize) & 255;
    let iy1 = (iy0 + 1) & 255;
    let iz0 = (fz as i64 as usize) & 255;
    let iz1 = (iz0 + 1) & 255;

    let (dx, dy, dz) = (x - fx, y - fy, z - fz);
    let lerp = |a: f32, b: f32, f: f32| a + (b - a) * f;
    let val = |ix: usize, piy: usize| NOISE_VALS[NOISE_PERM[(ix + piy) & 255] as usize];

    let mut layers = [Vec3::ZERO; 2];
    for (slot, pit) in layers.iter_mut().zip(pits) {
        let piz0 = NOISE_PERM[(iz0 + pit) & 255] as usize;
        let piz1 = NOISE_PERM[(iz1 + pit) & 255] as usize;

        let piy00 = NOISE_PERM[(iy0 + piz0) & 255] as usize;
        let piy10 = NOISE_PERM[(iy1 + piz0) & 255] as usize;
        let piy01 = NOISE_PERM[(iy0 + piz1) & 255] as usize;
        let piy11 = NOISE_PERM[(iy1 + piz1) & 255] as usize;

        let eval_channel = |ix0: usize, ix1: usize| {
            let front = lerp(
                lerp(val(ix0, piy00), val(ix1, piy00), dx),
                lerp(val(ix0, piy10), val(ix1, piy10), dx),
                dy,
            );
            let back = lerp(
                lerp(val(ix0, piy01), val(ix1, piy01), dx),
                lerp(val(ix0, piy11), val(ix1, piy11), dx),
                dy,
            );
            lerp(front, back, dz)
        };

        *slot = Vec3::new(
            eval_channel(ix0_a, ix1_a),
            eval_channel(ix0_b, ix1_b),
            eval_channel(ix0_c, ix1_c),
        );
    }
    layers[0] + (layers[1] - layers[0]) * dt
}

/// Positive fractional part in `[0.0, 1.0)` for finite `raw`, avoiding `fmodf` (`rem_euclid`).
#[inline]
fn fract_positive(raw: f32) -> f32 {
    let phase = raw - raw.floor();
    // Guard against tiny negative values (e.g. `-1e-10`) where `raw - (-1.0)` rounds up to `1.0`.
    if phase >= 1.0 { 0.0 } else { phase }
}

fn apply_positional_deform(
    deform: &DeformVertexes,
    positions: &mut [Vec3],
    normals: &[Vec3],
    uvs: &[Vec2],
    time_sec: f32,
) {
    match *deform {
        DeformVertexes::Wave { div, wave } => {
            if wave.freq == 0.0 {
                let scale = wave.evaluate(time_sec);
                if scale.is_finite() {
                    for (i, p) in positions.iter_mut().enumerate() {
                        let n = normals.get(i).copied().unwrap_or(Vec3::Z);
                        *p += n * scale;
                    }
                }
            } else {
                // ET `ParseDeform`: spread = 1 / div, with div == 0 mapped to 100.
                let spread = if div == 0.0 { 100.0 } else { 1.0 / div };
                let time_phase = time_sec * wave.freq;
                match wave.func {
                    WaveFunc::Sin => {
                        apply_wave_deform_loop(
                            positions,
                            normals,
                            spread,
                            time_phase,
                            wave,
                            |raw| (fract_positive(raw) * std::f32::consts::TAU).sin(),
                        );
                    }
                    WaveFunc::Triangle => {
                        apply_wave_deform_loop(
                            positions,
                            normals,
                            spread,
                            time_phase,
                            wave,
                            |raw| {
                                let t = fract_positive(raw);
                                if t < 0.25 {
                                    4.0 * t
                                } else if t < 0.75 {
                                    2.0 - 4.0 * t
                                } else {
                                    4.0 * t - 4.0
                                }
                            },
                        );
                    }
                    WaveFunc::Square => {
                        apply_wave_deform_loop(
                            positions,
                            normals,
                            spread,
                            time_phase,
                            wave,
                            |raw| if fract_positive(raw) < 0.5 { 1.0 } else { -1.0 },
                        );
                    }
                    WaveFunc::Sawtooth => {
                        apply_wave_deform_loop(
                            positions,
                            normals,
                            spread,
                            time_phase,
                            wave,
                            fract_positive,
                        );
                    }
                    WaveFunc::InverseSawtooth => {
                        apply_wave_deform_loop(
                            positions,
                            normals,
                            spread,
                            time_phase,
                            wave,
                            |raw| 1.0 - fract_positive(raw),
                        );
                    }
                    WaveFunc::Noise => {
                        apply_wave_deform_loop(
                            positions,
                            normals,
                            spread,
                            time_phase,
                            wave,
                            crate::ir::smooth_value_noise_1d,
                        );
                    }
                }
            }
        }
        DeformVertexes::Move { offset, wave } => {
            let scale = wave.evaluate(time_sec);
            if scale.is_finite() {
                let delta = offset * scale;
                for p in positions.iter_mut() {
                    *p += delta;
                }
            }
        }
        DeformVertexes::Bulge {
            width,
            height,
            speed,
        } => {
            let now = time_sec * speed;
            for (i, p) in positions.iter_mut().enumerate() {
                let n = normals.get(i).copied().unwrap_or(Vec3::Z);
                let s = uvs.get(i).map_or(0.0, |uv| uv.x);
                let scale = (s * width + now).sin() * height;
                if scale.is_finite() {
                    *p += n * scale;
                }
            }
        }
        // World entity: zero light direction (steepened to straight down), shadow plane 0.
        DeformVertexes::ProjectionShadow => {
            projection_shadow_deform(positions, Vec3::ZERO, Vec3::Z, 0.0);
        }
        // `normal` is handled by `apply_vertex_deforms_with_normals`; `text*` clears the
        // surface (`deform_hides_surface`); autosprites need the camera.
        DeformVertexes::AutoSprite
        | DeformVertexes::AutoSprite2
        | DeformVertexes::Normal { .. }
        | DeformVertexes::Text(_) => {}
    }
}

#[inline]
fn apply_wave_deform_loop(
    positions: &mut [Vec3],
    normals: &[Vec3],
    spread: f32,
    time_phase: f32,
    wave: WaveForm,
    eval_fn: impl Fn(f32) -> f32,
) {
    for (i, p) in positions.iter_mut().enumerate() {
        let n = normals.get(i).copied().unwrap_or(Vec3::Z);
        let off = (p.x + p.y + p.z) * spread;
        let raw = (wave.phase + off) + time_phase;
        let scale = if raw.is_finite() {
            wave.base + wave.amplitude * eval_fn(raw)
        } else {
            wave.base
        };
        if scale.is_finite() {
            *p += n * scale;
        }
    }
}

/// Texture coordinates of the quad emitted by [`autosprite_quad`] (`RB_AddQuadStamp`).
pub const AUTOSPRITE_QUAD_UVS: [Vec2; 4] = [
    Vec2::new(0.0, 0.0),
    Vec2::new(1.0, 0.0),
    Vec2::new(1.0, 1.0),
    Vec2::new(0.0, 1.0),
];

/// ET:Legacy `AutospriteDeform` for one quad: rebuilds `corners` as a camera-facing square
/// around their centroid with radius `|corner0 - mid| * 0.707`.
///
/// `view_left` / `view_up` are the camera's unit left and up axes. Output order matches
/// [`AUTOSPRITE_QUAD_UVS`]: `mid+L+U`, `mid-L+U`, `mid-L-U`, `mid+L-U`.
#[must_use]
pub fn autosprite_quad(corners: [Vec3; 4], view_left: Vec3, view_up: Vec3) -> [Vec3; 4] {
    let mid = (corners[0] + corners[1] + corners[2] + corners[3]) * 0.25;
    let radius = (corners[0] - mid).length() * 0.707;
    let left = view_left * radius;
    let up = view_up * radius;
    [
        mid + left + up,
        mid - left + up,
        mid - left - up,
        mid + left - up,
    ]
}

/// The six vertex-pair edges of a quad, as in ET:Legacy `edgeVerts`.
const QUAD_EDGES: [[usize; 2]; 6] = [[0, 1], [0, 2], [0, 3], [1, 2], [1, 3], [2, 3]];

/// ET:Legacy `Autosprite2Deform` for one quad: pivots a rectangular quad around its long axis
/// so it faces the camera (`view_forward` = unit camera forward axis).
///
/// Both short edges are re-projected with a shared orientation (instead of ET's index-winding
/// test), so the quad never self-intersects; renderers should draw autosprite2 surfaces
/// double-sided.
#[must_use]
pub fn autosprite2_quad(corners: [Vec3; 4], view_forward: Vec3) -> [Vec3; 4] {
    // Identify the two shortest edges.
    let mut nums = [0usize; 2];
    let mut lengths = [f32::MAX; 2];
    for (j, [a, b]) in QUAD_EDGES.iter().enumerate() {
        let l = (corners[*a] - corners[*b]).length_squared();
        if l < lengths[0] {
            nums[1] = nums[0];
            lengths[1] = lengths[0];
            nums[0] = j;
            lengths[0] = l;
        } else if l < lengths[1] {
            nums[1] = j;
            lengths[1] = l;
        }
    }

    let mids = nums.map(|j| {
        let [a, b] = QUAD_EDGES[j];
        (corners[a] + corners[b]) * 0.5
    });
    let major = mids[1] - mids[0];
    let minor = major.cross(view_forward).normalize_or_zero();
    if minor == Vec3::ZERO {
        // Looking straight down the long axis: nothing sensible to pivot around.
        return corners;
    }

    // Pair the endpoints of both short edges that share a long side, so both edges are
    // re-projected with the same orientation (keeps the quad untwisted).
    let [a0, b0] = QUAD_EDGES[nums[0]];
    let [c, d] = QUAD_EDGES[nums[1]];
    let (a1, b1) = if (corners[c] - corners[a0]).length_squared()
        <= (corners[d] - corners[a0]).length_squared()
    {
        (c, d)
    } else {
        (d, c)
    };
    let side = if (corners[a0] - mids[0]).dot(minor) >= 0.0 {
        1.0
    } else {
        -1.0
    };
    let half0 = 0.5 * lengths[0].max(0.0).sqrt() * side;
    let half1 = 0.5 * lengths[1].max(0.0).sqrt() * side;

    let mut out = corners;
    out[a0] = mids[0] + minor * half0;
    out[b0] = mids[0] - minor * half0;
    out[a1] = mids[1] + minor * half1;
    out[b1] = mids[1] - minor * half1;
    out
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod parity_tests;
