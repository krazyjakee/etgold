//! CPU reference evaluation of Quake 3 / W:ET shader stage semantics.
//!
//! These pure functions mirror ET:Legacy's fixed-function pipeline (`tr_shade.c`,
//! `tr_shade_calc.c`) so that the GPU implementation in the client renderer (`q3_enhanced.wgsl`
//! and the CPU deform system) can be unit-tested without a GPU:
//! - per-stage `blendFunc` evaluation and N-stage composition ([`apply_blend`],
//!   [`composite_stages`]);
//! - `rgbGen` / `alphaGen` evaluation ([`evaluate_rgb_gen`], [`evaluate_alpha_gen`]);
//! - `animMap` frame selection ([`anim_map_frame`]);
//! - `tcGen environment` ([`environment_tex_coord`]);
//! - full per-vertex `rgbGen` / `alphaGen` semantics including entity colours, `lightingSpecular`,
//!   `portal` and `normalzfade` ([`evaluate_rgb_gen_with`], [`evaluate_alpha_gen_with`]);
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
/// `1` (ETGold has no hardware-gamma overbright); see [`evaluate_rgb_gen_with`] for the full
/// per-entity semantics. `lightingDiffuse` evaluates to white (lit with real-time lights).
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
/// renderer multiplies them in per fragment ([`evaluate_alpha_gen_with`] is the CPU reference).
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

/// ET:Legacy `RB_CalcSpecularAlpha` light origin ("FIXME: track dynamically" in the reference).
pub const SPECULAR_LIGHT_ORIGIN: Vec3 = Vec3::new(-960.0, 1980.0, 96.0);

/// Per-vertex inputs of the entity- and view-dependent `rgbGen` / `alphaGen` modes
/// (ET:Legacy `ComputeColors`). All vectors are in the space of the tessellated vertices
/// (world space for world surfaces).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StageGenInputs {
    /// Vertex colour (`tess.vertexColors`) in `[0, 1]`.
    pub vertex: Vec4,
    /// Entity `shaderRGBA` in `[0, 1]` (`refEntity_t::shaderRGBA`).
    pub entity_rgba: Vec4,
    /// `tr.identityLight` (`1 / (1 << overbrightBits)`).
    pub identity_light: f32,
    /// Vertex position.
    pub position: Vec3,
    /// Vertex normal.
    pub normal: Vec3,
    /// Viewer origin.
    pub view_origin: Vec3,
    /// `refEntity_t::fireRiseDir` (`alphaGen normalzfade` up axis; zero means `+Z`).
    pub fire_rise_dir: Vec3,
    /// Shader time in seconds.
    pub time_sec: f32,
}

impl StageGenInputs {
    /// Inputs of the world entity (`tr.worldEntity`: zeroed `shaderRGBA`, no overbright) for a
    /// vertex at `position` with `normal`, seen from `view_origin`.
    #[must_use]
    pub fn world(position: Vec3, normal: Vec3, view_origin: Vec3, time_sec: f32) -> Self {
        Self {
            vertex: Vec4::ONE,
            entity_rgba: Vec4::ZERO,
            identity_light: 1.0,
            position,
            normal,
            view_origin,
            fire_rise_dir: Vec3::Z,
            time_sec,
        }
    }
}

/// Evaluates a stage `rgbGen` exactly like ET:Legacy `ComputeColors` (`CGEN_*`).
///
/// `rgbGen lightingDiffuse` needs the entity light grid; it evaluates to white here (the
/// renderer lights such stages with real-time lights).
#[must_use]
pub fn evaluate_rgb_gen_with(rgb_gen: &RgbGen, inputs: &StageGenInputs) -> Vec3 {
    let vertex = inputs.vertex.truncate().clamp(Vec3::ZERO, Vec3::ONE);
    let entity = inputs.entity_rgba.truncate().clamp(Vec3::ZERO, Vec3::ONE);
    match *rgb_gen {
        RgbGen::Identity | RgbGen::Environment | RgbGen::LightingDiffuse => Vec3::ONE,
        RgbGen::IdentityLighting => Vec3::splat(inputs.identity_light.clamp(0.0, 1.0)),
        RgbGen::Entity => entity,
        RgbGen::OneMinusEntity => Vec3::ONE - entity,
        // `RB_CalcWaveColor` scales the clamped wave by `tr.identityLight`.
        RgbGen::Wave(wave) => Vec3::splat(
            clamped_wave(&wave, inputs.time_sec) * inputs.identity_light.clamp(0.0, 1.0),
        ),
        RgbGen::Vertex => vertex * inputs.identity_light.clamp(0.0, 1.0),
        RgbGen::ExactVertex => vertex,
        RgbGen::OneMinusVertex => (Vec3::ONE - vertex) * inputs.identity_light.clamp(0.0, 1.0),
        RgbGen::Const(c) => c.clamp(Vec3::ZERO, Vec3::ONE),
    }
}

/// Evaluates a stage `alphaGen` exactly like ET:Legacy `ComputeColors` (`AGEN_*`), including
/// `lightingSpecular` (`RB_CalcSpecularAlpha`), `portal` and `normalzfade`.
#[must_use]
pub fn evaluate_alpha_gen_with(alpha_gen: &AlphaGen, inputs: &StageGenInputs) -> f32 {
    match *alpha_gen {
        AlphaGen::Identity => 1.0,
        AlphaGen::Entity => inputs.entity_rgba.w.clamp(0.0, 1.0),
        AlphaGen::OneMinusEntity => 1.0 - inputs.entity_rgba.w.clamp(0.0, 1.0),
        AlphaGen::Wave(wave) => clamped_wave(&wave, inputs.time_sec),
        AlphaGen::Vertex => inputs.vertex.w.clamp(0.0, 1.0),
        AlphaGen::OneMinusVertex => 1.0 - inputs.vertex.w.clamp(0.0, 1.0),
        AlphaGen::Const(a) => a.clamp(0.0, 1.0),
        AlphaGen::LightingSpecular => {
            specular_alpha(inputs.position, inputs.normal, inputs.view_origin)
        }
        AlphaGen::Portal(range) => portal_alpha(inputs.position, inputs.view_origin, range),
        AlphaGen::NormalZFade {
            alpha,
            threshold,
            range,
        } => {
            let up = if inputs.fire_rise_dir == Vec3::ZERO {
                Vec3::Z
            } else {
                inputs.fire_rise_dir
            };
            normal_z_fade_alpha(inputs.normal.dot(up), alpha, threshold, range)
        }
    }
}

/// ET:Legacy `RB_CalcSpecularAlpha` for one vertex: `(reflect(light) . viewer)^4`, clamped.
#[must_use]
pub fn specular_alpha(position: Vec3, normal: Vec3, view_origin: Vec3) -> f32 {
    let light_dir = (SPECULAR_LIGHT_ORIGIN - position).normalize_or_zero();
    let d = normal.dot(light_dir);
    let reflected = normal * (2.0 * d) - light_dir;
    let viewer = view_origin - position;
    let len = viewer.length();
    if len <= f32::EPSILON {
        return 0.0;
    }
    let l = reflected.dot(viewer) / len;
    if l < 0.0 {
        0.0
    } else {
        (l * l * l * l).min(1.0)
    }
}

/// ET:Legacy `AGEN_PORTAL`: `distance(position, view_origin) / range`, clamped to `[0, 1]`.
#[must_use]
pub fn portal_alpha(position: Vec3, view_origin: Vec3, range: f32) -> f32 {
    if range <= 0.0 {
        return 1.0;
    }
    ((position - view_origin).length() / range).clamp(0.0, 1.0)
}

/// ET `AGEN_NORMALZFADE` for `dot = normal . up`: a triangle ramp from `lowest` to `highest`
/// peaking at `alpha` (entity alpha assumed opaque; the `-1000` zombie fade is entity-driven).
#[must_use]
pub fn normal_z_fade_alpha(dot: f32, alpha: f32, lowest: f32, highest: f32) -> f32 {
    if dot >= highest || dot <= lowest {
        return 0.0;
    }
    let half = (highest - lowest) * 0.5;
    if half <= 0.0 {
        return 0.0;
    }
    let peak = alpha.clamp(0.0, 1.0);
    let a = if dot < lowest + half {
        peak * ((dot - lowest) / half)
    } else {
        peak * (1.0 - (dot - lowest - half) / half)
    };
    a.clamp(0.0, 1.0)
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

/// ET:Legacy `RB_CalcEnvironmentTexCoords` for world surfaces (identity entity orientation).
///
/// `position`, `normal` and `view_origin` are in id Tech 3 Z-up world space.
#[must_use]
pub fn environment_tex_coord(position: Vec3, normal: Vec3, view_origin: Vec3) -> Vec2 {
    let viewer = (view_origin - position).normalize_or_zero();
    let d2 = 2.0 * normal.dot(viewer);
    let reflected = normal * d2 - viewer;
    Vec2::new(0.5 + reflected.y * 0.5, 0.5 - reflected.z * 0.5)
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
    for (p, n) in positions.iter().zip(normals.iter_mut()) {
        let q = *p * SCALE;
        let dx = noise_4d(q.x, q.y, q.z, t);
        let dy = noise_4d(100.0 + q.x, q.y, q.z, t);
        let dz = noise_4d(200.0 + q.x, q.y, q.z, t);
        let perturbed = *n + Vec3::new(dx, dy, dz) * amplitude;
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

/// Deterministic 4D lattice value noise in `[-1, 1]` with the structure of ET:Legacy
/// `R_NoiseGet4f` (256-entry value table indexed through a permutation, quadrilinear blend).
/// The reference tables come from the C library `rand()`, so the exact values are
/// platform-specific; a fixed hash stands in for them.
#[must_use]
pub fn noise_4d(x: f32, y: f32, z: f32, t: f32) -> f32 {
    fn perm(i: i64) -> i64 {
        // `s_noise_perm[i & 255]`: a value in `0..=255`.
        let h = crate::ir::smooth_value_noise_1d_hash(i & 255);
        ((h + 1.0) * 127.5) as i64 & 255
    }
    fn value(ix: i64, iy: i64, iz: i64, it: i64) -> f32 {
        let index = perm(ix + perm(iy + perm(iz + perm(it))));
        crate::ir::smooth_value_noise_1d_hash(index + 4096)
    }
    let (fx, fy, fz, ft) = (x.floor(), y.floor(), z.floor(), t.floor());
    if !(fx.is_finite() && fy.is_finite() && fz.is_finite() && ft.is_finite()) {
        return 0.0;
    }
    let (ix, iy, iz, it) = (fx as i64, fy as i64, fz as i64, ft as i64);
    let (dx, dy, dz, dt) = (x - fx, y - fy, z - fz, t - ft);
    let lerp = |a: f32, b: f32, f: f32| a + (b - a) * f;
    let mut layer = [0.0_f32; 2];
    for (i, slot) in layer.iter_mut().enumerate() {
        let it = it + i as i64;
        let front = lerp(
            lerp(value(ix, iy, iz, it), value(ix + 1, iy, iz, it), dx),
            lerp(value(ix, iy + 1, iz, it), value(ix + 1, iy + 1, iz, it), dx),
            dy,
        );
        let back = lerp(
            lerp(value(ix, iy, iz + 1, it), value(ix + 1, iy, iz + 1, it), dx),
            lerp(
                value(ix, iy + 1, iz + 1, it),
                value(ix + 1, iy + 1, iz + 1, it),
                dx,
            ),
            dy,
        );
        *slot = lerp(front, back, dz);
    }
    lerp(layer[0], layer[1], dt)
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
                            |raw| (raw.rem_euclid(1.0) * std::f32::consts::TAU).sin(),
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
                                let t = raw.rem_euclid(1.0);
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
                            |raw| if raw.rem_euclid(1.0) < 0.5 { 1.0 } else { -1.0 },
                        );
                    }
                    WaveFunc::Sawtooth => {
                        apply_wave_deform_loop(
                            positions,
                            normals,
                            spread,
                            time_phase,
                            wave,
                            |raw| raw.rem_euclid(1.0),
                        );
                    }
                    WaveFunc::InverseSawtooth => {
                        apply_wave_deform_loop(
                            positions,
                            normals,
                            spread,
                            time_phase,
                            wave,
                            |raw| 1.0 - raw.rem_euclid(1.0),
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
