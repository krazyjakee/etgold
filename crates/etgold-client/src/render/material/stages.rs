//! Q3 / W:ET stage translation: cull / blend / alpha modes, lighting model, vertex colour
//! encoding, stage-layer planning, `tcMod` folding and `rgbGen` / `alphaGen` waves.

use bevy::prelude::*;
use bevy::render::render_resource::Face;
use etgold_shader::eval::{blend_factor_code, evaluate_alpha_gen, evaluate_rgb_gen};
use etgold_shader::{
    AlphaFunc, AlphaGen, BlendFactor, BlendFunc, CullMode, MapSource, RgbGen, ShaderDef,
    ShaderStage, SurfaceParms, TcGen, TcMod, WaveForm, WaveFunc,
};

use super::*;
use crate::render::lighting::lightmap_texel_to_linear_hdr;

/// Map a Quake 3 / W:ET [`CullMode`] to Bevy `(cull_mode, double_sided)`.
///
/// - `CullMode::Front` (`CT_FRONT_SIDED`): renders front faces, culls back faces (`Some(Face::Back)`).
/// - `CullMode::Back` (`CT_BACK_SIDED`): renders back faces, culls front faces (`Some(Face::Front)`).
/// - `CullMode::None`: renders both sides with normal flipping (`None`, `double_sided = true`).
#[must_use]
pub const fn map_cull_mode(cull: CullMode) -> (Option<Face>, bool) {
    match cull {
        CullMode::Front => (Some(Face::Back), false),
        CullMode::Back => (Some(Face::Front), false),
        CullMode::None => (None, true),
    }
}

/// Returns `true` for `blendFunc GL_ZERO GL_ONE_MINUS_SRC_COLOR` (`dst * (1 - src)`).
#[must_use]
pub fn is_inverse_filter(blend: BlendFunc) -> bool {
    matches!(
        (blend.src, blend.dst),
        (BlendFactor::Zero, BlendFactor::OneMinusSrcColor)
    )
}

/// `blendFunc` of the first visible stage when it blends against the world (i.e. it is the
/// shader's first stage; after a `$lightmap` stage it blends against the lightmap instead).
#[must_use]
pub fn world_blend_func(shader: &ShaderDef) -> Option<BlendFunc> {
    let first = shader.stages.first()?;
    if matches!(first.map, Some(MapSource::Lightmap)) {
        return None;
    }
    first.blend_func
}

/// Returns `true` for standard alpha-blending (`blendFunc blend` / premultiplied) that covers
/// the framebuffer proportionally to source alpha rather than purely adding or multiplying.
#[must_use]
const fn is_alpha_blend(blend: BlendFunc) -> bool {
    matches!(
        (blend.src, blend.dst),
        (BlendFactor::SrcAlpha, BlendFactor::OneMinusSrcAlpha)
            | (BlendFactor::One, BlendFactor::OneMinusSrcAlpha)
            | (BlendFactor::OneMinusSrcAlpha, BlendFactor::SrcAlpha)
    )
}

/// Returns `true` when Stage 0 is additive against the framebuffer (`GL_ONE GL_ONE` /
/// `GL_SRC_ALPHA GL_ONE`) and a subsequent visible stage covers it with an alpha blend
/// (`blendFunc blend`, e.g. `battery/ocean_*` and `radios_sd/screen_*_fx`).
#[must_use]
pub(super) fn has_alpha_blend_overlay_after_additive_base(shader: &ShaderDef) -> bool {
    world_blend_func(shader).is_some_and(BlendFunc::is_additive)
        && shader.stages.iter().skip(1).any(|s| {
            !matches!(s.map, Some(MapSource::Lightmap)) && s.blend_func.is_some_and(is_alpha_blend)
        })
}

/// Returns `true` if the surface multiplies the framebuffer (`filter` / inverse filter).
#[must_use]
pub fn is_multiplicative_surface(shader: &ShaderDef) -> bool {
    world_blend_func(shader).is_some_and(|b| b.is_filter() || is_inverse_filter(b))
}

/// `AlphaMode::Mask` cutoff of `alphaFunc GT0` (`GL_GREATER 0`): one 8-bit alpha step.
pub const Q3_ALPHA_GT0_CUTOFF: f32 = 1.0 / 255.0;

/// Derive a Bevy [`AlphaMode`] from a compiled Quake 3 / W:ET [`ShaderDef`].
#[must_use]
pub fn map_alpha_mode(shader: &ShaderDef) -> AlphaMode {
    if is_fog_only_shader(shader) {
        return AlphaMode::Blend;
    }
    // Translucent liquid surfaces (`surfaceparm water`, e.g. Oasis `siwa_water` which combines
    // `blendFunc blend` + `alphaFunc GE128`) must use `AlphaMode::Blend` so Bevy renders them in
    // the transmissive/transparent pass after `view_transmission_texture` is populated rather
    // than in the opaque/alpha-mask pass.
    if shader.pbr_hint.is_water {
        return AlphaMode::Blend;
    }

    let primary_stage = primary_diffuse_stage(shader);

    if let Some(stage) = primary_stage {
        if let Some(alpha_func) = stage.alpha_func {
            return match alpha_func {
                // `GL_GREATER 0`: only fully transparent texels are rejected.
                AlphaFunc::Gt0 => AlphaMode::Mask(Q3_ALPHA_GT0_CUTOFF),
                // `LT128` passes `alpha < 0.5`: the shader inverts the tested alpha under
                // `Q3_FLAG_ALPHA_LT128`, so both share the `0.5` cutoff.
                AlphaFunc::Ge128 | AlphaFunc::Lt128 => AlphaMode::Mask(0.5),
            };
        }

        if matches!(stage.map, Some(MapSource::ImplicitMask(_))) {
            return AlphaMode::Mask(0.5);
        }

        // A stage's blendFunc only blends against the world when nothing is drawn beneath it,
        // i.e. when it is the first stage. After a `$lightmap` stage it blends against the
        // lightmap and the surface stays opaque.
        let is_first_stage = shader
            .stages
            .first()
            .is_some_and(|first| std::ptr::eq(first, stage));
        if is_first_stage && let Some(blend) = stage.blend_func {
            if blend.is_additive() {
                return if has_alpha_blend_overlay_after_additive_base(shader) {
                    AlphaMode::Blend
                } else {
                    AlphaMode::Add
                };
            }
            if blend.is_filter() || is_inverse_filter(blend) {
                // `blendFunc filter` decals multiply the framebuffer; inverse filters
                // (`GL_ZERO GL_ONE_MINUS_SRC_COLOR` tyre tracks) multiply by `1 - src`, which
                // the shader outputs under `Q3_FLAG_BASE_INVERT_FILTER`.
                return AlphaMode::Multiply;
            }
            if blend.is_translucent() {
                return AlphaMode::Blend;
            }
        }

        if matches!(stage.map, Some(MapSource::ImplicitBlend(_))) {
            return AlphaMode::Blend;
        }
    }

    if shader.pbr_hint.is_water
        || shader.pbr_hint.is_glass
        || (primary_stage.is_none() && shader.surface_parms.contains(SurfaceParms::TRANSLUCENT))
    {
        return AlphaMode::Blend;
    }

    AlphaMode::Opaque
}

/// Compute a Bevy material `depth_bias` from Q3 `polygonOffset` and `SortKey`.
#[must_use]
pub fn depth_bias_from_shader(shader: &ShaderDef) -> f32 {
    if shader.polygon_offset {
        return 4.0;
    }
    let key = shader.sort.as_f32();
    if key > 3.5 {
        // Subtle ordering hint for decals / banners / translucent layers. Keep strictly below 1.0
        // so `depth_bias as i32 == 0` in Bevy's `StandardMaterialKey` (avoiding extra Vulkan
        // pipelines per translucent sort key) while still biasing `Transparent3d` float sorting.
        ((key - 3.0) * 0.05).clamp(0.0, 0.95)
    } else {
        0.0
    }
}

/// Extract the primary visible (non-lightmap) stage from a [`ShaderDef`], if any.
#[must_use]
pub fn primary_diffuse_stage(shader: &ShaderDef) -> Option<&ShaderStage> {
    shader
        .stages
        .iter()
        .find(|s| !matches!(s.map, Some(MapSource::Lightmap)))
}

/// Returns `true` if a BSP lightmap should be attached to faces using `shader`.
///
/// ET:Legacy only modulates by a lightmap when the shader has a `$lightmap` / `implicit*`
/// stage; shaders without stages fall back to the default diffuse + lightmap shader.
/// Attaching a lightmap to any other shader (`rgbGen vertex` props, fullbright signs, water)
/// paints whatever the compiler left in that lightmap region (often black) over it.
#[must_use]
pub fn shader_uses_lightmap(shader: &ShaderDef) -> bool {
    if is_fog_only_shader(shader) {
        return false;
    }
    shader.stages.is_empty() || shader.expects_lightmap()
}

/// How a surface receives its baked (static) lighting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Q3LightingModel {
    /// Baked BSP lightmap (`$lightmap` stage on a lightmapped face).
    Lightmap,
    /// Baked lighting stored in BSP vertex colours: `$lightmap` / `implicit*` shaders on
    /// `LIGHTMAP_BY_VERTEX` faces (ET `rgbGen exactVertex` substitution) and `rgbGen vertex`
    /// / `exactVertex` stages.
    VertexLight,
    /// Real-time lighting only (`rgbGen lightingDiffuse`, water, glass).
    Realtime,
    /// Unlit: a stage without lightmap modulation is drawn at texture brightness in ET.
    Fullbright,
}

/// Selects the [`Q3LightingModel`] for `shader` on a face batch with/without a lightmap.
#[must_use]
pub fn lighting_model(shader: &ShaderDef, has_lightmap: bool) -> Q3LightingModel {
    let base_rgb = primary_diffuse_stage(shader).map_or(RgbGen::Identity, |s| s.rgb_gen);
    let vertex_rgb = matches!(base_rgb, RgbGen::Vertex | RgbGen::ExactVertex);

    if shader_uses_lightmap(shader) {
        return if has_lightmap {
            Q3LightingModel::Lightmap
        } else {
            Q3LightingModel::VertexLight
        };
    }
    // When Stage 0 uses `rgbGen vertex` (e.g. `battery/ocean_*` specular pass) but a later
    // alpha-blended albedo stage specifies a non-vertex `rgbGen` (e.g. `sea_bright_na` with
    // `rgbGen identity`), vertex colour only tints Stage 0 (`Q3_FLAG_VERTEX_TINT`) rather than
    // multiplying the entire composited surface.
    let vertex_overridden_by_layer = vertex_rgb
        && shader.stages.iter().skip(1).any(|s| {
            !matches!(s.map, Some(MapSource::Lightmap))
                && s.blend_func.is_some_and(is_alpha_blend)
                && !matches!(s.rgb_gen, RgbGen::Vertex | RgbGen::ExactVertex)
        });
    if vertex_rgb && !vertex_overridden_by_layer {
        return Q3LightingModel::VertexLight;
    }
    if shader.pbr_hint.is_water
        || shader.pbr_hint.is_glass
        || shader.is_sky()
        || matches!(
            base_rgb,
            RgbGen::LightingDiffuse | RgbGen::Entity | RgbGen::OneMinusEntity
        )
    {
        return Q3LightingModel::Realtime;
    }
    Q3LightingModel::Fullbright
}

/// How the BSP vertex RGB channel is encoded into `Mesh::ATTRIBUTE_COLOR`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VertexRgbUse {
    /// Neutral white (vertex RGB unused).
    Neutral,
    /// Calibrated linear HDR baked light (same curve as lightmaps).
    Light,
    /// Linearised albedo tint in `[0, 1]`.
    Tint,
}

/// Vertex colour encoding for a face batch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VertexColorEncoding {
    /// RGB channel usage.
    pub rgb: VertexRgbUse,
    /// Whether vertex alpha is preserved (any stage uses `alphaGen vertex` / `oneMinusVertex`).
    pub alpha: bool,
    /// Lightmap overbright calibration used for [`VertexRgbUse::Light`].
    pub overbright: f32,
}

impl Default for VertexColorEncoding {
    fn default() -> Self {
        Self::NEUTRAL
    }
}

impl VertexColorEncoding {
    /// Neutral white encoding (vertex colours ignored).
    pub const NEUTRAL: Self = Self {
        rgb: VertexRgbUse::Neutral,
        alpha: false,
        overbright: 1.0,
    };

    /// Chooses the encoding for `shader` on a batch with/without a lightmap (issue #39):
    /// neutral white for `rgbGen identity`-style surfaces, calibrated vertex light for
    /// vertex-lit surfaces, an albedo tint for `rgbGen vertex` on lightmapped surfaces, and
    /// raw vertex alpha whenever a stage uses `alphaGen vertex`.
    #[must_use]
    pub fn for_shader(shader: &ShaderDef, has_lightmap: bool, overbright: f32) -> Self {
        let model = lighting_model(shader, has_lightmap);
        let stage_rgb_vertex = |s: &ShaderStage| {
            matches!(
                s.rgb_gen,
                RgbGen::Vertex | RgbGen::ExactVertex | RgbGen::OneMinusVertex
            )
        };
        let rgb = match model {
            Q3LightingModel::VertexLight => VertexRgbUse::Light,
            _ if shader.stages.iter().any(stage_rgb_vertex) => VertexRgbUse::Tint,
            _ => VertexRgbUse::Neutral,
        };
        let alpha = shader
            .stages
            .iter()
            .any(|s| matches!(s.alpha_gen, AlphaGen::Vertex | AlphaGen::OneMinusVertex));
        Self {
            rgb,
            alpha,
            overbright,
        }
    }

    /// Encodes one BSP RGBA8 vertex colour.
    #[must_use]
    pub fn encode(&self, rgba: [u8; 4]) -> [f32; 4] {
        let [r, g, b] = match self.rgb {
            VertexRgbUse::Neutral => [1.0; 3],
            // ET colour-shifts every world vertex colour (`R_ColorShiftLightingBytes`), so
            // `rgbGen vertex` tints use the same normalised overbright curve as baked light.
            VertexRgbUse::Light | VertexRgbUse::Tint => {
                lightmap_texel_to_linear_hdr([rgba[0], rgba[1], rgba[2]], self.overbright)
            }
        };
        let a = if self.alpha {
            f32::from(rgba[3]) / 255.0
        } else {
            1.0
        };
        [r, g, b, a]
    }
}

/// Visible stages composited by [`Q3EnhancedMaterial`]: the base stage plus up to
/// [`Q3_MAX_STAGE_LAYERS`] following non-lightmap stages that reference an image.
#[derive(Debug, Clone, Default)]
pub struct Q3StagePlan<'a> {
    /// Base stage sampled through `StandardMaterial::base_color_texture`.
    pub base: Option<&'a ShaderStage>,
    /// Extra layers in draw order.
    pub layers: Vec<&'a ShaderStage>,
    /// Number of visible stages dropped because they exceed [`Q3_MAX_STAGE_LAYERS`].
    pub dropped: usize,
}

/// Builds the [`Q3StagePlan`] for `shader`.
#[must_use]
pub fn plan_stage_layers(shader: &ShaderDef) -> Q3StagePlan<'_> {
    let Some(base_idx) = shader
        .stages
        .iter()
        .position(|s| !matches!(s.map, Some(MapSource::Lightmap)))
    else {
        return Q3StagePlan::default();
    };

    let mut plan = Q3StagePlan {
        base: shader.stages.get(base_idx),
        ..Q3StagePlan::default()
    };
    for stage in &shader.stages[base_idx + 1..] {
        let visible = matches!(
            stage.map,
            Some(
                MapSource::Map(_)
                    | MapSource::ClampMap(_)
                    | MapSource::AnimMap { .. }
                    | MapSource::VideoMap(_)
                    | MapSource::WhiteImage
                    | MapSource::ImplicitMap(_)
                    | MapSource::ImplicitMask(_)
                    | MapSource::ImplicitBlend(_)
            )
        );
        if !visible {
            continue;
        }
        if plan.layers.len() < Q3_MAX_STAGE_LAYERS {
            plan.layers.push(stage);
        } else {
            plan.dropped += 1;
        }
    }
    plan
}

/// Texture paths (all `animMap` frames, or the single image) referenced by a stage.
#[must_use]
pub fn stage_texture_frames(stage: &ShaderStage) -> Vec<&str> {
    match &stage.map {
        Some(MapSource::AnimMap { frames, .. }) => frames.iter().map(String::as_str).collect(),
        Some(other) => other.primary_texture().into_iter().collect(),
        None => Vec::new(),
    }
}

/// Maximum absolute UV scroll speed (`tcMod scroll`) accepted from untrusted shaders (#376).
pub(super) const MAX_TCMOD_SCROLL_RATE: f32 = 256.0;
/// Maximum absolute UV rotation speed in degrees/sec (`tcMod rotate`, #376).
pub(super) const MAX_TCMOD_ROTATE_DEG_PER_SEC: f32 = 7200.0;
/// Maximum absolute UV turbulence amplitude (`tcMod turb`, #376).
pub(super) const MAX_TCMOD_TURB_AMP: f32 = 16.0;
/// Maximum absolute UV turbulence frequency (`tcMod turb`, #376).
pub(super) const MAX_TCMOD_TURB_FREQ: f32 = 256.0;
/// Maximum absolute `tcMod stretch` wave frequency (#376).
pub(super) const MAX_TCMOD_WAVE_FREQ: f32 = 256.0;
/// Maximum `animMap` playback frequency in frames/sec (#376).
pub(super) const MAX_ANIM_MAP_FREQ: f32 = 240.0;
/// Wrap period (seconds) for CPU shader wave clocks (1 hour, preserving sub-ms `f32` precision
/// on long matches while matching Bevy's `elapsed_secs_wrapped`, #376).
const SHADER_CLOCK_WRAP_SECS: f64 = 3600.0;

#[inline]
fn sanitize_tc_rate(value: f32, max_abs: f32) -> f32 {
    if value.is_finite() {
        value.clamp(-max_abs, max_abs)
    } else {
        0.0
    }
}

#[inline]
fn sanitize_tc_finite(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

/// Converts an `f64` elapsed render clock into a finite, precision-preserving `f32` clock
/// wrapped modulo [`SHADER_CLOCK_WRAP_SECS`] so long matches never drift on `f32` ULP steps
/// (`#376`).
#[inline]
#[must_use]
pub fn wrap_shader_clock_f32(elapsed_sec: f64) -> f32 {
    if !elapsed_sec.is_finite() || elapsed_sec < 0.0 {
        return 0.0;
    }
    elapsed_sec.rem_euclid(SHADER_CLOCK_WRAP_SECS) as f32
}

/// Selects the `animMap` frame index using full `f64` elapsed time and modular period wrapping so
/// long matches stay drift-free, while guarding zero/negative/non-finite/extreme frequencies
/// (`#376`).
#[must_use]
pub fn anim_map_frame_f64(time_sec: f64, frequency: f32, frame_count: usize) -> usize {
    if frame_count <= 1 || !time_sec.is_finite() || time_sec < 0.0 {
        return 0;
    }
    if !frequency.is_finite() || frequency <= 0.0 {
        return 0;
    }
    let freq = f64::from(frequency.min(MAX_ANIM_MAP_FREQ));
    let period = (frame_count as f64) / freq;
    if !period.is_finite() || period <= 0.0 {
        return 0;
    }
    let wrapped_t = time_sec.rem_euclid(period);
    let idx = (wrapped_t * freq).floor() as usize;
    idx % frame_count
}

/// Folds a stage's static `tcMod`s (`scale`, `transform`, `swap`) into an affine
/// `(tc_matrix, tc_offset.xy)` and collects time-based mods (`scroll`, `rotate`, `turb`).
///
/// Mods are folded in declaration order: a `scroll` velocity is carried through every later
/// static mod (`scroll` then `scale` scrolls at the scaled speed, like ET), so any sequence of
/// static mods and scrolls is exact. `rotate` / `turb` / `stretch` are applied after the affine
/// in the shader (exact for the common `scale` / `transform` first ordering). `entityTranslate`
/// scrolls by the entity's `shaderTexCoord`, which is zero for world surfaces.
#[must_use]
pub fn stage_tc_params(stage: &ShaderStage) -> (Vec4, Vec4, Vec4) {
    // u' = a*u + b*v + c ; v' = d*u + e*v + f
    let (mut a, mut b, mut c) = (1.0_f32, 0.0_f32, 0.0_f32);
    let (mut d, mut e, mut f) = (0.0_f32, 1.0_f32, 0.0_f32);
    let mut scroll = Vec2::ZERO;
    let mut anim = Vec4::ZERO;
    for tc_mod in &stage.tc_mods {
        match *tc_mod {
            TcMod::Scale { s, t } => {
                let s = sanitize_tc_finite(s, 1.0);
                let t = sanitize_tc_finite(t, 1.0);
                a *= s;
                b *= s;
                c *= s;
                d *= t;
                e *= t;
                f *= t;
                scroll = Vec2::new(
                    sanitize_tc_rate(scroll.x * s, MAX_TCMOD_SCROLL_RATE),
                    sanitize_tc_rate(scroll.y * t, MAX_TCMOD_SCROLL_RATE),
                );
            }
            TcMod::Transform {
                m00,
                m01,
                m10,
                m11,
                t0,
                t1,
            } => {
                let m00 = sanitize_tc_finite(m00, 1.0);
                let m01 = sanitize_tc_finite(m01, 0.0);
                let m10 = sanitize_tc_finite(m10, 0.0);
                let m11 = sanitize_tc_finite(m11, 1.0);
                let t0 = sanitize_tc_finite(t0, 0.0);
                let t1 = sanitize_tc_finite(t1, 0.0);
                // ET RB_CalcTransformTexCoords: s' = s*m00 + t*m10 + t0, t' = s*m01 + t*m11 + t1.
                let (na, nb, nc) = (a * m00 + d * m10, b * m00 + e * m10, c * m00 + f * m10 + t0);
                let (nd, ne, nf) = (a * m01 + d * m11, b * m01 + e * m11, c * m01 + f * m11 + t1);
                (a, b, c, d, e, f) = (na, nb, nc, nd, ne, nf);
                scroll = Vec2::new(
                    sanitize_tc_rate(scroll.x * m00 + scroll.y * m10, MAX_TCMOD_SCROLL_RATE),
                    sanitize_tc_rate(scroll.x * m01 + scroll.y * m11, MAX_TCMOD_SCROLL_RATE),
                );
            }
            TcMod::Swap => {
                (a, b, c, d, e, f) = (d, e, f, a, b, c);
                scroll = Vec2::new(scroll.y, scroll.x);
            }
            TcMod::Scroll { s, t } => {
                scroll = Vec2::new(
                    sanitize_tc_rate(
                        scroll.x + sanitize_tc_rate(s, MAX_TCMOD_SCROLL_RATE),
                        MAX_TCMOD_SCROLL_RATE,
                    ),
                    sanitize_tc_rate(
                        scroll.y + sanitize_tc_rate(t, MAX_TCMOD_SCROLL_RATE),
                        MAX_TCMOD_SCROLL_RATE,
                    ),
                );
            }
            TcMod::Rotate(deg_per_sec) => {
                let max_rad = MAX_TCMOD_ROTATE_DEG_PER_SEC.to_radians();
                let rad = sanitize_tc_rate(deg_per_sec, MAX_TCMOD_ROTATE_DEG_PER_SEC).to_radians();
                anim.x = sanitize_tc_rate(anim.x + rad, max_rad);
            }
            TcMod::Turb {
                amplitude,
                freq,
                phase,
                ..
            } => {
                anim.y = sanitize_tc_rate(amplitude, MAX_TCMOD_TURB_AMP);
                anim.z = sanitize_tc_rate(freq, MAX_TCMOD_TURB_FREQ);
                anim.w = sanitize_tc_finite(phase, 0.0);
            }
            // `stretch` is a time-varying scale about the centre ([`build_stage_ext`]).
            TcMod::Stretch(_) | TcMod::EntityTranslate => {}
        }
    }
    (
        Vec4::new(a, b, d, e),
        Vec4::new(c, f, scroll.x, scroll.y),
        anim,
    )
}

/// Builds the [`Q3StageExtUniform`] of a stage: `tcGen vector`, `tcMod stretch` and the
/// per-fragment `rgbGen oneMinusVertex` / `alphaGen lightingSpecular|portal|normalzfade`.
#[must_use]
pub fn build_stage_ext(stage: &ShaderStage) -> Q3StageExtUniform {
    let mut ext = Q3StageExtUniform::default();
    if matches!(stage.map, Some(MapSource::ClampMap(_))) {
        ext.modes.x |= Q3_EXT_CLAMPMAP;
    }
    match stage.tc_gen {
        TcGen::Vector { s, t } => {
            ext.modes.x |= Q3_EXT_TCGEN_VECTOR;
            ext.tc_vec_s = s.extend(0.0);
            ext.tc_vec_t = t.extend(0.0);
        }
        TcGen::Lightmap if !matches!(stage.map, Some(MapSource::Lightmap)) => {
            ext.modes.x |= Q3_EXT_TCGEN_LIGHTMAP;
        }
        _ => {}
    }
    // One `stretch` per stage is evaluated on the GPU (the last declared).
    if let Some(wave) = stage.tc_mods.iter().rev().find_map(|m| match m {
        TcMod::Stretch(w) => Some(*w),
        _ => None,
    }) {
        ext.modes.x |= Q3_EXT_STRETCH;
        ext.modes.y = gpu_wave_code(wave.func);
        // `noise` has no GPU form: freeze it at its base value.
        let amplitude = if is_cpu_wave(&wave) {
            0.0
        } else {
            sanitize_tc_finite(wave.amplitude, 0.0)
        };
        let base = sanitize_tc_finite(wave.base, 1.0);
        let phase = sanitize_tc_finite(wave.phase, 0.0);
        let freq = sanitize_tc_rate(wave.freq, MAX_TCMOD_WAVE_FREQ);
        ext.tc_stretch = Vec4::new(base, amplitude, phase, freq);
    }
    match stage.rgb_gen {
        RgbGen::OneMinusVertex => ext.modes.x |= Q3_EXT_RGB_ONE_MINUS_VERTEX,
        RgbGen::Entity => ext.modes.x |= Q3_EXT_RGB_ENTITY,
        RgbGen::OneMinusEntity => ext.modes.x |= Q3_EXT_RGB_ONE_MINUS_ENTITY,
        _ => {}
    }
    match stage.alpha_gen {
        AlphaGen::Entity => ext.modes.x |= Q3_EXT_ALPHA_ENTITY,
        AlphaGen::OneMinusEntity => ext.modes.x |= Q3_EXT_ALPHA_ONE_MINUS_ENTITY,
        AlphaGen::LightingSpecular => ext.modes.x |= Q3_EXT_ALPHA_SPECULAR,
        AlphaGen::Portal(range) => {
            ext.modes.x |= Q3_EXT_ALPHA_PORTAL;
            ext.gen_params.x = range;
        }
        AlphaGen::NormalZFade {
            alpha,
            threshold,
            range,
        } => {
            ext.modes.x |= Q3_EXT_ALPHA_NORMALZFADE;
            ext.gen_params = Vec4::new(ext.gen_params.x, alpha, threshold, range);
        }
        _ => {}
    }
    ext
}

/// Returns `true` if a stage blend only scales the destination (`dst * f(src)`: filters,
/// detail `GL_DST_COLOR GL_SRC_COLOR`, `GL_DST_COLOR GL_ONE`, ...). Such stages commute with
/// the `$lightmap` multiply, so they composite before lighting wherever they are declared.
#[must_use]
pub fn blend_scales_destination(blend: BlendFunc) -> bool {
    matches!(blend.src, BlendFactor::Zero | BlendFactor::DstColor)
        && matches!(
            blend.dst,
            BlendFactor::Zero
                | BlendFactor::One
                | BlendFactor::SrcColor
                | BlendFactor::OneMinusSrcColor
                | BlendFactor::SrcAlpha
                | BlendFactor::OneMinusSrcAlpha
        )
}

/// Returns `true` for post-light blends the shader may accumulate additively in linear space
/// (`dst * 1` and a source factor that does not read the destination).
#[must_use]
pub fn is_plain_additive(blend: Option<BlendFunc>) -> bool {
    blend.is_some_and(|b| {
        b.dst == BlendFactor::One
            && matches!(
                b.src,
                BlendFactor::One | BlendFactor::SrcAlpha | BlendFactor::SrcColor
            )
    })
}

/// Builds the GPU parameters of one composited layer at `time_sec`.
#[must_use]
pub fn build_stage_layer(stage: &ShaderStage, time_sec: f32) -> Q3StageLayerUniform {
    let blend = stage.blend_func;
    let (src, dst) = blend.map_or((1, 0), |b| {
        (blend_factor_code(b.src), blend_factor_code(b.dst))
    });

    let mut flags = Q3_LAYER_ACTIVE;
    if matches!(stage.rgb_gen, RgbGen::Vertex | RgbGen::ExactVertex) {
        flags |= Q3_LAYER_RGB_VERTEX;
    }
    match stage.alpha_gen {
        AlphaGen::Vertex => flags |= Q3_LAYER_ALPHA_VERTEX,
        AlphaGen::OneMinusVertex => flags |= Q3_LAYER_ALPHA_ONE_MINUS_VERTEX,
        _ => {}
    }
    if blend.is_some_and(BlendFunc::is_additive) {
        flags |= Q3_LAYER_POST_LIGHT;
    }
    let tcgen = match stage.tc_gen {
        TcGen::Lightmap => Q3_TCGEN_LIGHTMAP,
        TcGen::Environment => Q3_TCGEN_ENVIRONMENT,
        TcGen::Base | TcGen::Vector { .. } => Q3_TCGEN_BASE,
    };

    let (tc_matrix, tc_offset, tc_anim) = stage_tc_params(stage);
    Q3StageLayerUniform {
        modes: UVec4::new(src, dst, flags, tcgen),
        color: stage_color_mod(stage, time_sec),
        tc_matrix,
        tc_offset,
        tc_anim,
    }
}

/// CPU evaluation of a stage's non-vertex `rgbGen` / `alphaGen` (vertex terms are applied on
/// the GPU).
#[must_use]
pub fn stage_color_mod(stage: &ShaderStage, time_sec: f32) -> Vec4 {
    gen_color_mod(stage.rgb_gen, stage.alpha_gen, time_sec)
}

/// [`gen_color_mod`] for [`Q3EnhancedMaterial`] stages: `rgbGen` / `alphaGen entity` terms are
/// neutral (`1`) because `q3_enhanced.wgsl` multiplies the entity colour itself
/// ([`Q3_EXT_ENTITY_MASK`], #278).
#[must_use]
pub fn material_gen_color_mod(rgb_gen: RgbGen, alpha_gen: AlphaGen, time_sec: f32) -> Vec4 {
    let mut c = gen_color_mod(rgb_gen, alpha_gen, time_sec);
    if matches!(rgb_gen, RgbGen::Entity | RgbGen::OneMinusEntity) {
        c = Vec4::new(1.0, 1.0, 1.0, c.w);
    }
    if matches!(alpha_gen, AlphaGen::Entity | AlphaGen::OneMinusEntity) {
        c.w = 1.0;
    }
    c
}

/// [`stage_color_mod`] from the generators alone (no `ShaderStage` construction per frame).
#[must_use]
pub fn gen_color_mod(rgb_gen: RgbGen, alpha_gen: AlphaGen, time_sec: f32) -> Vec4 {
    let rgb = match rgb_gen {
        RgbGen::Vertex | RgbGen::ExactVertex | RgbGen::OneMinusVertex => glam::Vec3::ONE,
        other => evaluate_rgb_gen(&other, glam::Vec3::ONE, time_sec),
    };
    let a = match alpha_gen {
        AlphaGen::Vertex | AlphaGen::OneMinusVertex => 1.0,
        other => evaluate_alpha_gen(&other, 1.0, time_sec),
    };
    Vec4::new(rgb.x, rgb.y, rgb.z, a)
}

/// `Q3_WAVE_*` code of a waveform the shader evaluates from `globals.time`; `noise` stays on
/// the CPU ([`Q3_WAVE_NONE`]).
#[must_use]
pub const fn gpu_wave_code(func: WaveFunc) -> u32 {
    match func {
        WaveFunc::Sin => Q3_WAVE_SIN,
        WaveFunc::Triangle => Q3_WAVE_TRIANGLE,
        WaveFunc::Square => Q3_WAVE_SQUARE,
        WaveFunc::Sawtooth => Q3_WAVE_SAWTOOTH,
        WaveFunc::InverseSawtooth => Q3_WAVE_INVERSE_SAWTOOTH,
        WaveFunc::Noise => Q3_WAVE_NONE,
    }
}

/// Returns `true` if `wave` must be evaluated on the CPU (no GPU equivalent).
#[must_use]
pub const fn is_cpu_wave(wave: &WaveForm) -> bool {
    gpu_wave_code(wave.func) == Q3_WAVE_NONE
}

/// GPU wave parameters of a stage: `(Q3_WAVE_* codes, rgb wave, alpha wave)`; codes pack the
/// `rgbGen` function in bits `0..4` and the `alphaGen` function in bits `4..8`.
#[must_use]
pub fn stage_gpu_waves(rgb_gen: RgbGen, alpha_gen: AlphaGen) -> (u32, Vec4, Vec4) {
    let pack = |w: &WaveForm| Vec4::new(w.base, w.amplitude, w.phase, w.freq);
    let mut funcs = 0;
    let mut rgb = Vec4::ZERO;
    let mut alpha = Vec4::ZERO;
    if let RgbGen::Wave(wave) = rgb_gen {
        funcs |= gpu_wave_code(wave.func);
        rgb = pack(&wave);
    }
    if let AlphaGen::Wave(wave) = alpha_gen {
        funcs |= gpu_wave_code(wave.func) << 4;
        alpha = pack(&wave);
    }
    (funcs, rgb, alpha)
}
