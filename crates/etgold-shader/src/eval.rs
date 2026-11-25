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
//! - `deformVertexes wave/move/bulge` ([`apply_vertex_deforms`]) and `autosprite` /
//!   `autosprite2` re-orientation ([`autosprite_quad`], [`autosprite2_quad`]).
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

/// Evaluates a stage `rgbGen` for one vertex (`vertex_rgb` in `[0, 1]`) at `time_sec`.
///
/// Entity colours are assumed white (world surfaces). View-dependent lighting modes
/// (`lightingDiffuse`) evaluate to white; the renderer lights them with real-time lights.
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

/// Evaluates a stage `alphaGen` for one vertex (`vertex_alpha` in `[0, 1]`) at `time_sec`.
///
/// View-dependent modes (`lightingSpecular`, `portal`, `normalzfade`) evaluate to opaque.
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

/// Applies the positional `deformVertexes` (`wave`, `move`, `bulge`) in declaration order to
/// `positions` (Z-up world space), matching `RB_CalcDeformVertexes`, `RB_CalcMoveVertexes`
/// and `RB_CalcBulgeVertexes`. `normals`/`uvs` are indexed like `positions`; missing entries
/// default to `+Z` / `(0, 0)`. Camera-dependent deforms are ignored here.
pub fn apply_vertex_deforms(
    deforms: &[DeformVertexes],
    positions: &mut [Vec3],
    normals: &[Vec3],
    uvs: &[Vec2],
    time_sec: f32,
) {
    for deform in deforms {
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
            DeformVertexes::AutoSprite
            | DeformVertexes::AutoSprite2
            | DeformVertexes::Normal { .. }
            | DeformVertexes::ProjectionShadow => {}
        }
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
mod tests {
    use super::*;
    use crate::parse_shader_script;

    fn approx(a: Vec4, b: Vec4) -> bool {
        (a - b).abs().max_element() < 1e-4
    }

    #[test]
    fn blend_equations_match_gl_fixed_function() {
        let src = Vec4::new(0.5, 0.25, 1.0, 0.25);
        let dst = Vec4::new(0.2, 0.4, 0.6, 1.0);
        // add
        assert!(approx(
            apply_blend(Some(BlendFunc::ADD), src, dst),
            Vec4::new(0.7, 0.65, 1.0, 1.0)
        ));
        // filter (lightmap multiply)
        assert!(approx(
            apply_blend(Some(BlendFunc::FILTER), src, dst),
            src * dst
        ));
        // blend (alpha lerp)
        let lerp = src * 0.25 + dst * 0.75;
        assert!(approx(apply_blend(Some(BlendFunc::BLEND), src, dst), lerp));
        // detail 2x modulate (GL_DST_COLOR GL_SRC_COLOR)
        let detail = BlendFunc::new(BlendFactor::DstColor, BlendFactor::SrcColor);
        assert!(approx(
            apply_blend(Some(detail), Vec4::splat(0.5), dst),
            dst.clamp(Vec4::ZERO, Vec4::ONE)
        ));
        // no blendFunc replaces
        assert!(approx(apply_blend(None, src, dst), src));
        // GPU codes are unique
        let codes: std::collections::HashSet<u32> = [
            BlendFactor::Zero,
            BlendFactor::One,
            BlendFactor::SrcColor,
            BlendFactor::OneMinusSrcColor,
            BlendFactor::DstColor,
            BlendFactor::OneMinusDstColor,
            BlendFactor::SrcAlpha,
            BlendFactor::OneMinusSrcAlpha,
            BlendFactor::DstAlpha,
            BlendFactor::OneMinusDstAlpha,
            BlendFactor::SrcAlphaSaturate,
        ]
        .into_iter()
        .map(blend_factor_code)
        .collect();
        assert_eq!(codes.len(), 11);
    }

    #[test]
    fn three_plus_stage_shader_composites_every_stage() {
        let shaders = parse_shader_script(
            r"
            textures/test/four_stage
            {
                {
                    map textures/test/base.tga
                }
                {
                    map textures/test/layer.tga
                    blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
                    alphaGen vertex
                }
                {
                    map $lightmap
                    blendFunc GL_DST_COLOR GL_ZERO
                }
                {
                    map textures/test/glow.tga
                    blendFunc add
                }
            }
            ",
        );
        let shader = &shaders[0];
        let texels = [
            Vec4::new(0.8, 0.6, 0.4, 1.0),
            Vec4::new(0.2, 0.9, 0.2, 1.0),
            Vec4::new(0.5, 0.5, 0.5, 1.0),
            Vec4::new(0.1, 0.0, 0.0, 1.0),
        ];
        let vertex = Vec4::new(1.0, 1.0, 1.0, 0.5);
        let out = composite_stages(shader, &texels, vertex, 0.0);
        let mixed = texels[0] * 0.5 + texels[1] * 0.5;
        let expected = (mixed * texels[2] + texels[3]).truncate();
        assert!(
            (out.truncate() - expected).abs().max_element() < 1e-4,
            "{out:?}"
        );

        // Perturbing any single stage changes the final pixel.
        for i in 0..texels.len() {
            let mut t = texels;
            t[i] = Vec4::new(0.0, 0.3, 1.0, 1.0);
            let changed = composite_stages(shader, &t, vertex, 0.0);
            assert!(
                (changed - out).abs().max_element() > 1e-3,
                "stage {i} did not contribute"
            );
        }
    }

    #[test]
    fn terrain_vertex_alpha_selects_layers() {
        let shaders = parse_shader_script(
            r"
            textures/mp_siwa/lmterrain_0to1
            {
                { map textures/a.tga
                  rgbgen identity }
                { map textures/b.tga
                  rgbgen identity
                  alphaGen vertex
                  blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA }
                { map $lightmap
                  blendFunc GL_DST_COLOR GL_ZERO }
                { map textures/detail.tga
                  blendFunc GL_DST_COLOR GL_SRC_COLOR
                  detail
                  tcMod scale 6 6 }
            }
            ",
        );
        let a = Vec4::new(0.9, 0.8, 0.6, 1.0);
        let b = Vec4::new(0.3, 0.5, 0.2, 1.0);
        let lm = Vec4::splat(1.0);
        let neutral_detail = Vec4::splat(0.5);
        let texels = [a, b, lm, neutral_detail];
        let at0 = composite_stages(&shaders[0], &texels, Vec4::new(1.0, 1.0, 1.0, 0.0), 0.0);
        let at1 = composite_stages(&shaders[0], &texels, Vec4::new(1.0, 1.0, 1.0, 1.0), 0.0);
        assert!((at0.truncate() - a.truncate()).abs().max_element() < 1e-4);
        assert!((at1.truncate() - b.truncate()).abs().max_element() < 1e-4);
    }

    #[test]
    fn rgb_and_alpha_gens_follow_et_semantics() {
        let v = Vec3::new(0.25, 0.5, 0.75);
        assert_eq!(evaluate_rgb_gen(&RgbGen::Identity, v, 3.0), Vec3::ONE);
        assert_eq!(evaluate_rgb_gen(&RgbGen::Environment, v, 3.0), Vec3::ONE);
        assert_eq!(evaluate_rgb_gen(&RgbGen::Vertex, v, 0.0), v);
        assert_eq!(evaluate_rgb_gen(&RgbGen::ExactVertex, v, 0.0), v);
        assert_eq!(
            evaluate_rgb_gen(&RgbGen::OneMinusVertex, v, 0.0),
            Vec3::ONE - v
        );
        let wave = WaveForm {
            func: WaveFunc::Sawtooth,
            base: 0.0,
            amplitude: 2.0,
            phase: 0.0,
            freq: 1.0,
        };
        // Clamped to [0, 1] like RB_CalcWaveColor.
        assert_eq!(evaluate_rgb_gen(&RgbGen::Wave(wave), v, 0.75), Vec3::ONE);
        assert!((evaluate_rgb_gen(&RgbGen::Wave(wave), v, 0.25).x - 0.5).abs() < 1e-5);
        assert_eq!(evaluate_alpha_gen(&AlphaGen::Vertex, 0.3, 0.0), 0.3);
        assert!((evaluate_alpha_gen(&AlphaGen::OneMinusVertex, 0.3, 0.0) - 0.7).abs() < 1e-6);
        assert_eq!(evaluate_alpha_gen(&AlphaGen::Const(2.0), 0.3, 0.0), 1.0);
        assert_eq!(evaluate_alpha_gen(&AlphaGen::Identity, 0.3, 0.0), 1.0);
    }

    #[test]
    fn anim_map_cycles_at_declared_frequency() {
        // `animMap 10 f1 .. f8` (textures/sfx/wilsflame1): 10 frames per second.
        assert_eq!(anim_map_frame(0.0, 10.0, 8), 0);
        assert_eq!(anim_map_frame(0.099, 10.0, 8), 0);
        assert_eq!(anim_map_frame(0.1, 10.0, 8), 1);
        assert_eq!(anim_map_frame(0.75, 10.0, 8), 7);
        assert_eq!(anim_map_frame(0.8, 10.0, 8), 0);
        assert_eq!(anim_map_frame(1.25, 10.0, 8), 4);
        // One full cycle takes frame_count / frequency seconds.
        let frames: Vec<usize> = (0..16)
            .map(|i| anim_map_frame(i as f32 * 0.1 + 0.05, 10.0, 8))
            .collect();
        assert_eq!(frames, vec![0, 1, 2, 3, 4, 5, 6, 7, 0, 1, 2, 3, 4, 5, 6, 7]);
        // Degenerate inputs never panic.
        assert_eq!(anim_map_frame(5.0, 10.0, 0), 0);
        assert_eq!(anim_map_frame(5.0, 10.0, 1), 0);
        assert_eq!(anim_map_frame(-1.0, 10.0, 4), 0);
        assert_eq!(anim_map_frame(f32::NAN, 10.0, 4), 0);
        assert!(anim_map_frame(1e30, 1e30, 4) < 4);
    }

    #[test]
    fn environment_tex_coords_follow_view_reflection() {
        // Looking straight at a wall facing +X: reflection points back at the viewer -> center.
        let st = environment_tex_coord(Vec3::ZERO, Vec3::X, Vec3::new(100.0, 0.0, 0.0));
        assert!((st - Vec2::splat(0.5)).abs().max_element() < 1e-5);
        // Viewer offset along +Y moves s, along +Z moves t (opposite sign).
        let st_y = environment_tex_coord(Vec3::ZERO, Vec3::X, Vec3::new(100.0, 100.0, 0.0));
        assert!(st_y.x < 0.5 && (st_y.y - 0.5).abs() < 1e-5);
        let st_z = environment_tex_coord(Vec3::ZERO, Vec3::X, Vec3::new(100.0, 0.0, 100.0));
        assert!(st_z.y > 0.5 && (st_z.x - 0.5).abs() < 1e-5);
    }

    #[test]
    fn positional_deforms_match_et_math() {
        let wave = WaveForm {
            func: WaveFunc::Sin,
            base: 0.0,
            amplitude: 3.0,
            phase: 0.0,
            freq: 0.0,
        };
        // freq == 0: uniform offset along the normal by the wave value at phase 0 (sin(0) = 0).
        let mut p = [Vec3::new(1.0, 2.0, 3.0)];
        apply_vertex_deforms(
            &[DeformVertexes::Wave { div: 30.0, wave }],
            &mut p,
            &[Vec3::Z],
            &[],
            1.0,
        );
        assert!((p[0] - Vec3::new(1.0, 2.0, 3.0)).length() < 1e-5);

        // Move: whole surface translated by offset * wave.
        let move_wave = WaveForm {
            func: WaveFunc::Square,
            base: 0.0,
            amplitude: 1.0,
            phase: 0.0,
            freq: 1.0,
        };
        let mut p = [Vec3::ZERO, Vec3::ONE];
        apply_vertex_deforms(
            &[DeformVertexes::Move {
                offset: Vec3::new(0.0, 0.0, 10.0),
                wave: move_wave,
            }],
            &mut p,
            &[],
            &[],
            0.25,
        );
        assert_eq!(p, [Vec3::new(0.0, 0.0, 10.0), Vec3::new(1.0, 1.0, 11.0)]);

        // Wave with spread: vertices at different positions get different phases.
        let spread_wave = WaveForm {
            func: WaveFunc::Sin,
            base: 0.0,
            amplitude: 2.0,
            phase: 0.0,
            freq: 0.5,
        };
        let mut p = [Vec3::ZERO, Vec3::new(7.5, 0.0, 0.0)];
        apply_vertex_deforms(
            &[DeformVertexes::Wave {
                div: 30.0,
                wave: spread_wave,
            }],
            &mut p,
            &[Vec3::Z, Vec3::Z],
            &[],
            0.0,
        );
        assert!(p[0].z.abs() < 1e-5);
        // phase offset = 7.5 / 30 = 0.25 -> sin(TAU * 0.25) = 1 -> +2 along normal.
        assert!((p[1].z - 2.0).abs() < 1e-4);

        // Bulge: sin(s * width + t * speed) * height along the normal.
        let mut p = [Vec3::ZERO];
        apply_vertex_deforms(
            &[DeformVertexes::Bulge {
                width: std::f32::consts::FRAC_PI_2,
                height: 4.0,
                speed: 0.0,
            }],
            &mut p,
            &[Vec3::X],
            &[Vec2::new(1.0, 0.0)],
            0.0,
        );
        assert!((p[0] - Vec3::new(4.0, 0.0, 0.0)).length() < 1e-4);
    }

    #[test]
    fn autosprite_quads_face_the_camera() {
        // A 32x32 flag quad lying in the XZ plane.
        let corners = [
            Vec3::new(-16.0, 0.0, 16.0),
            Vec3::new(16.0, 0.0, 16.0),
            Vec3::new(16.0, 0.0, -16.0),
            Vec3::new(-16.0, 0.0, -16.0),
        ];
        // Camera looking along +X: left = +Y, up = +Z (ET axis[1], axis[2]).
        let left = Vec3::Y;
        let up = Vec3::Z;
        let forward = Vec3::X;
        let q = autosprite_quad(corners, left, up);
        let normal = (q[1] - q[0]).cross(q[3] - q[0]).normalize();
        assert!(
            normal.cross(forward).length() < 1e-4,
            "quad normal {normal:?} not parallel to view"
        );
        // Centroid preserved; half-extent = radius = |c0 - mid| * 0.707.
        let mid = (q[0] + q[1] + q[2] + q[3]) * 0.25;
        assert!(mid.length() < 1e-4);
        let r = (16.0_f32 * 16.0 * 2.0).sqrt() * 0.707;
        assert!((q[0] - (left + up) * r).length() < 1e-3);
        // Every corner lies in the view plane through the centroid.
        for c in q {
            assert!(c.dot(forward).abs() < 1e-4);
        }

        // Rotating the camera rotates the sprite with it.
        let left2 = Vec3::new(-1.0, 1.0, 0.0).normalize();
        let forward2 = Vec3::new(1.0, 1.0, 0.0).normalize();
        let q2 = autosprite_quad(corners, left2, up);
        let n2 = (q2[1] - q2[0]).cross(q2[3] - q2[0]).normalize();
        assert!(n2.cross(forward2).length() < 1e-4);
    }

    #[test]
    fn autosprite2_pivots_around_long_axis() {
        // A tall 8x64 beam in the XZ plane (long axis = Z).
        let corners = [
            Vec3::new(-4.0, 0.0, 64.0),
            Vec3::new(4.0, 0.0, 64.0),
            Vec3::new(4.0, 0.0, 0.0),
            Vec3::new(-4.0, 0.0, 0.0),
        ];
        // Camera looking along +X: the beam must rotate to span Y instead of X.
        let q = autosprite2_quad(corners, Vec3::X);
        for c in q {
            assert!(c.x.abs() < 1e-4, "corner {c:?} not pivoted into view plane");
        }
        // Long axis endpoints preserved (z extents unchanged), width preserved.
        assert!((q[0].z - 64.0).abs() < 1e-4 && (q[3].z).abs() < 1e-4);
        assert!(((q[0] - q[1]).length() - 8.0).abs() < 1e-4);
        assert!(((q[2] - q[3]).length() - 8.0).abs() < 1e-4);
        // Not self-intersecting: both short edges oriented the same way.
        assert!((q[1] - q[0]).dot(q[2] - q[3]) > 0.0);
        // Degenerate view along the axis leaves geometry unchanged.
        assert_eq!(autosprite2_quad(corners, Vec3::Z), corners);
    }

    #[test]
    fn deform_classification_helpers() {
        assert!(has_autosprite(&[DeformVertexes::AutoSprite2]));
        assert!(!has_autosprite(&[DeformVertexes::ProjectionShadow]));
        assert!(has_positional_deform(&[DeformVertexes::Bulge {
            width: 1.0,
            height: 1.0,
            speed: 1.0
        }]));
        assert!(!has_positional_deform(&[DeformVertexes::AutoSprite]));
    }
}
