//! Quake 3 / W:ET shader stage planning, `tcMod` / `rgbGen` / `alphaGen` extraction,
//! uniform packing, and [`Q3EnhancedMaterial`] construction.

use bevy::pbr::ExtendedMaterial;
use bevy::prelude::{AlphaMode, Color, Handle, Image, LinearRgba, StandardMaterial, Vec4};
use bevy::render::render_resource::Face;
use etgold_shader::eval::{
    blend_factor_code, evaluate_alpha_gen, evaluate_rgb_gen, has_autosprite,
};
use etgold_shader::{
    AlphaFunc, AlphaGen, BlendFactor, BlendFunc, CullMode, MapSource, RgbGen, ShaderDef,
    ShaderStage, SurfaceParms, TcGen, TcMod, WaveForm, WaveFunc,
};

use super::*;
use crate::render::presets::{RenderSettings, VisualPreset};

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
fn has_alpha_blend_overlay_after_additive_base(shader: &ShaderDef) -> bool {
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

    // Prefer the first non-lightmap stage when classifying transparency.
    let primary_stage = shader
        .stages
        .iter()
        .find(|s| !matches!(s.map, Some(MapSource::Lightmap)));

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
            VertexRgbUse::Light => crate::render::lighting::lightmap_texel_to_linear_hdr(
                [rgba[0], rgba[1], rgba[2]],
                self.overbright,
            ),
            // ET colour-shifts every world vertex colour (`R_ColorShiftLightingBytes`), so
            // `rgbGen vertex` tints use the same normalised overbright curve (never above 1).
            VertexRgbUse::Tint => crate::render::lighting::lightmap_texel_to_linear_hdr(
                [rgba[0], rgba[1], rgba[2]],
                self.overbright,
            ),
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

/// Folds a stage's static `tcMod`s (`scale`, `transform`, `swap`) into an affine
/// `(tc_matrix, tc_offset.xy)` and collects time-based mods (`scroll`, `rotate`, `turb`).
///
/// Mods are folded in declaration order: a `scroll` velocity is carried through every later
/// Maximum absolute UV scroll speed (`tcMod scroll`) accepted from untrusted shaders.
pub(super) const MAX_TCMOD_SCROLL_RATE: f32 = 256.0;
/// Maximum absolute UV rotation speed in degrees/sec (`tcMod rotate`).
pub(super) const MAX_TCMOD_ROTATE_DEG_PER_SEC: f32 = 7200.0;
/// Maximum absolute UV turbulence amplitude (`tcMod turb`).
pub(super) const MAX_TCMOD_TURB_AMP: f32 = 16.0;
/// Maximum absolute UV turbulence frequency (`tcMod turb`).
pub(super) const MAX_TCMOD_TURB_FREQ: f32 = 256.0;
/// Maximum absolute `tcMod stretch` wave frequency.
pub(super) const MAX_TCMOD_WAVE_FREQ: f32 = 256.0;
/// Maximum `animMap` playback frequency in frames/sec.
pub(super) const MAX_ANIM_MAP_FREQ: f32 = 240.0;
/// Wrap period (seconds) for CPU shader wave clocks (1 hour, preserving sub-ms `f32` precision
/// on long matches while matching Bevy's `elapsed_secs_wrapped`).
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
/// wrapped modulo [`SHADER_CLOCK_WRAP_SECS`] so long matches never drift on `f32` ULP steps.
#[inline]
#[must_use]
pub fn wrap_shader_clock_f32(elapsed_sec: f64) -> f32 {
    if !elapsed_sec.is_finite() || elapsed_sec < 0.0 {
        return 0.0;
    }
    elapsed_sec.rem_euclid(SHADER_CLOCK_WRAP_SECS) as f32
}

/// Selects the `animMap` frame index using full `f64` elapsed time and modular period wrapping so
/// long matches stay drift-free, while guarding zero/negative/non-finite/extreme frequencies.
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
/// ([`Q3_EXT_ENTITY_MASK`]).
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

/// Build the [`Q3EnhancedUniform`] from a [`ShaderDef`] and active [`RenderSettings`].
#[must_use]
pub fn extract_q3_uniform(
    shader: &ShaderDef,
    has_lightmap: bool,
    settings: &RenderSettings,
) -> Q3EnhancedUniform {
    let mut u = Q3EnhancedUniform {
        runtime: Vec4::new(-1.0, 1.0, settings.water_quality(), 1.0),
        ..Default::default()
    };

    if shader.pbr_hint.is_water {
        u.flags |= Q3_FLAG_IS_WATER;
    }
    if shader.pbr_hint.is_glass {
        u.flags |= Q3_FLAG_IS_GLASS;
    }
    if shader.pbr_hint.is_emissive {
        u.flags |= Q3_FLAG_IS_EMISSIVE;
    }
    if has_lightmap {
        u.flags |= Q3_FLAG_HAS_LIGHTMAP;
    }

    if let Some(stage) = primary_diffuse_stage(shader) {
        // Same folding as the composited layers: full static affine (`scale` / `transform` /
        // `swap`) plus scroll / rotate / turb.
        let (tc_matrix, tc_offset, tc_anim) = stage_tc_params(stage);
        u.base_tc_matrix = tc_matrix;
        u.base_tc_offset = Vec4::new(tc_offset.x, tc_offset.y, 0.0, 0.0);
        u.tc_mod_a = Vec4::new(tc_offset.z, tc_offset.w, tc_anim.x, tc_anim.y);
        u.tc_mod_b = Vec4::new(tc_anim.z, tc_anim.w, 1.0, 1.0);
        if stage
            .tc_mods
            .iter()
            .any(|m| matches!(m, TcMod::Turb { .. }))
        {
            u.flags |= Q3_FLAG_HAS_TC_TURB;
        }
        u.stage_ext[0] = build_stage_ext(stage);
        if stage.alpha_func == Some(AlphaFunc::Lt128) {
            u.flags |= Q3_FLAG_ALPHA_LT128;
        }

        if matches!(stage.rgb_gen, RgbGen::Wave(_)) || matches!(stage.alpha_gen, AlphaGen::Wave(_))
        {
            u.flags |= Q3_FLAG_HAS_WAVE_RGB;
        }
    }

    let model = lighting_model(shader, has_lightmap);
    match model {
        Q3LightingModel::VertexLight => u.flags |= Q3_FLAG_VERTEX_LIGHT | Q3_FLAG_BAKED_LIGHT,
        Q3LightingModel::Fullbright => u.flags |= Q3_FLAG_FULLBRIGHT,
        Q3LightingModel::Lightmap => u.flags |= Q3_FLAG_BAKED_LIGHT,
        Q3LightingModel::Realtime => {}
    }
    u.flags = preset_shader_flags(u.flags, settings);
    u.light_params.x = settings.lightmap_exposure();
    if let Some(cull) = shader.distance_cull {
        u.flags |= Q3_FLAG_DISTANCE_CULL;
        u.fade_params = Vec4::new(cull.outer, cull.inv_range(), cull.alpha_threshold, 0.0);
    }

    let plan = plan_stage_layers(shader);
    if let Some(base) = plan.base {
        u.base_color_mod = material_gen_color_mod(base.rgb_gen, base.alpha_gen, 0.0);
        if model != Q3LightingModel::VertexLight
            && matches!(base.rgb_gen, RgbGen::Vertex | RgbGen::ExactVertex)
        {
            u.flags |= Q3_FLAG_VERTEX_TINT;
        }
        match base.alpha_gen {
            AlphaGen::Vertex => u.flags |= Q3_FLAG_BASE_ALPHA_VERTEX,
            AlphaGen::OneMinusVertex => u.flags |= Q3_FLAG_BASE_ALPHA_ONE_MINUS_VERTEX,
            _ => {}
        }
        if base.tc_gen == TcGen::Environment {
            u.flags |= Q3_FLAG_BASE_TCGEN_ENV;
        }
    }
    let post_light = plan_post_light_layers(shader, &plan.layers);
    let post_blend = post_light
        .iter()
        .zip(plan.layers.iter())
        .any(|(&post, stage)| post && !is_plain_additive(stage.blend_func));
    for (idx, (slot, stage)) in u.layers.iter_mut().zip(plan.layers.iter()).enumerate() {
        *slot = build_stage_layer(stage, 0.0);
        slot.color = material_gen_color_mod(stage.rgb_gen, stage.alpha_gen, 0.0);
        u.stage_ext[idx + 1] = build_stage_ext(stage);
        if post_light[idx] {
            slot.modes.z |= Q3_LAYER_POST_LIGHT;
            // Any post-light layer that reads the lit colour (screen blends, decals after the
            // lightmap) switches every post-light layer to ordered full-factor blending.
            if post_blend {
                u.stage_ext[idx + 1].modes.x |= Q3_EXT_POST_BLEND;
            }
        } else {
            slot.modes.z &= !Q3_LAYER_POST_LIGHT;
        }
    }
    if plan.dropped > 0 {
        tracing::warn!(
            shader = %shader.name,
            dropped = plan.dropped,
            max_layers = Q3_MAX_STAGE_LAYERS,
            "shader has more visible stages than the material composites; extra stages are not drawn"
        );
    }
    // `rgbGen wave` / `alphaGen wave` run on the GPU from `globals.time`; the static
    // `base_color_mod` / layer `color` keep the t = 0 value for `noise` (CPU-updated) waves.
    // Slot 0 is the base stage; plans without a base stage have no layers either.
    let mut wave_funcs = [0_u32; Q3_MAX_STAGE_LAYERS + 1];
    let stages = plan
        .base
        .into_iter()
        .chain(plan.layers.iter().copied())
        .enumerate();
    for (slot, stage) in stages {
        let (funcs, rgb, alpha) = stage_gpu_waves(stage.rgb_gen, stage.alpha_gen);
        wave_funcs[slot] = funcs;
        u.rgb_waves[slot] = rgb;
        u.alpha_waves[slot] = alpha;
    }
    u.wave_funcs = UVec4::from_array(wave_funcs);
    u.light_params.y = plan.layers.len() as f32;
    if (u.flags & Q3_FLAG_BASE_TCGEN_ENV) != 0
        || u.layers
            .iter()
            .any(|l| (l.modes.z & Q3_LAYER_ACTIVE) != 0 && l.modes.w == Q3_TCGEN_ENVIRONMENT)
    {
        u.flags |= Q3_FLAG_NEEDS_ENV_UV;
    }

    if let Some(blend) = world_blend_func(shader) {
        if is_inverse_filter(blend) {
            u.flags |= Q3_FLAG_BASE_INVERT_FILTER | Q3_FLAG_BASE_OPAQUE_ALPHA;
        } else if blend.is_filter() {
            u.flags |= Q3_FLAG_BASE_OPAQUE_ALPHA;
        }
    }
    u.flags |= depth_state_flags(shader);
    if receives_fog_pass(shader) {
        u.flags |= Q3_FLAG_FOG_PASS;
    }
    let fog_only = is_fog_only_shader(shader);
    if fog_only {
        u.flags |= Q3_FLAG_FOG_ONLY;
    }

    // Give water a gentle default scroll/turbulence if the stock shader did not specify tcMod
    // (only genuinely see-through water: see `derive_pbr_hint`).
    if shader.pbr_hint.is_water
        && (u.flags & Q3_FLAG_HAS_TC_TURB) == 0
        && u.tc_mod_a.x.abs() < 1e-6
        && u.tc_mod_a.y.abs() < 1e-6
    {
        u.tc_mod_a.x = 0.03;
        u.tc_mod_a.y = 0.02;
    }

    let alpha_mode = map_alpha_mode(shader);
    if matches!(alpha_mode, AlphaMode::Mask(_)) {
        u.flags |= Q3_FLAG_ALPHA_MASK;
    }
    if shader_uses_global_fog(shader) && !fog_only {
        if alpha_mode == AlphaMode::Add {
            u.flags |= Q3_FLAG_ADDITIVE_FOG;
        } else if !matches!(alpha_mode, AlphaMode::Multiply) {
            u.flags |= Q3_FLAG_GLOBAL_FOG;
        }
    }
    if has_alpha_blend_overlay_after_additive_base(shader) {
        u.flags |= Q3_FLAG_LAYER_COVERAGE;
    }
    if shader.polygon_offset {
        u.flags |= Q3_FLAG_POLYGON_OFFSET;
    }
    if (u.flags & Q3_FLAG_HAS_TC_TURB) != 0
        || u.tc_mod_a.truncate() != Vec3::ZERO
        || u.tc_mod_b.z != 1.0
        || u.tc_mod_b.w != 1.0
        || u.base_tc_matrix != Vec4::new(1.0, 0.0, 0.0, 1.0)
        || u.base_tc_offset.x != 0.0
        || u.base_tc_offset.y != 0.0
        || (u.stage_ext[0].modes.x & (Q3_EXT_TCGEN_VECTOR | Q3_EXT_TCGEN_LIGHTMAP | Q3_EXT_STRETCH))
            != 0
    {
        u.flags |= Q3_FLAG_HAS_TC_MOD;
    }

    u
}

/// For each planned layer, whether it composites after lighting (`Q3_LAYER_POST_LIGHT`).
///
/// A layer is drawn after lighting when ET draws it after the last `$lightmap` stage and its
/// blend does not commute with the lightmap multiply (additive glow, alpha-blended decals,
/// screen blends); every later layer then follows it after lighting, in declared order.
/// Additive layers of surfaces without a later `$lightmap` stay unlit glows unless an albedo
/// layer follows (e.g. `road_puddle1` blends `puddle_specular` onto `envmap_radar`, masks both
/// with the opaque road texture and modulates the composite by `$lightmap`). Destination
/// scaling layers (filters, detail) composite before lighting: the result is the same.
#[must_use]
pub fn plan_post_light_layers(shader: &ShaderDef, layers: &[&ShaderStage]) -> Vec<bool> {
    let last_lightmap_idx = shader
        .stages
        .iter()
        .rposition(|s| matches!(s.map, Some(MapSource::Lightmap)));
    let position = |stage: &ShaderStage| shader.stages.iter().position(|s| std::ptr::eq(s, stage));
    let mut post = vec![false; layers.len()];
    let mut chained = false;
    for (idx, stage) in layers.iter().enumerate() {
        let pos = position(stage);
        let after_lightmap = matches!((pos, last_lightmap_idx), (Some(p), Some(lm)) if p > lm);
        let scales_dst = stage.blend_func.is_some_and(blend_scales_destination);
        if after_lightmap && !scales_dst && stage.blend_func.is_some() {
            chained = true;
        }
        if chained {
            post[idx] = true;
            continue;
        }
        if stage.blend_func.is_some_and(BlendFunc::is_additive) {
            let followed_by_albedo = layers[idx + 1..]
                .iter()
                .any(|next| !next.blend_func.is_some_and(BlendFunc::is_additive));
            let followed_by_lightmap = matches!(
                (pos, last_lightmap_idx),
                (Some(p), Some(lm)) if p < lm
            );
            post[idx] = !followed_by_albedo && !followed_by_lightmap;
        }
    }
    post
}

/// Whether ET draws the brush fog pass over `shader` inside a localized fog volume
/// (`GeneratePermanentShader` `fogPass`: sort `<= SS_SEE_THROUGH` or `surfaceparm fog`;
/// `RB_FogPass` skips `nofog` shaders). Additive / multiplicative surfaces never carry it.
#[must_use]
pub fn receives_fog_pass(shader: &ShaderDef) -> bool {
    if shader.no_fog {
        return false;
    }
    let pass = shader.sort.as_f32() <= etgold_shader::SortKey::SEETHROUGH.as_f32()
        || shader.surface_parms.contains(SurfaceParms::FOG);
    pass && matches!(
        map_alpha_mode(shader),
        AlphaMode::Opaque | AlphaMode::Mask(_) | AlphaMode::Blend
    )
}

/// Whether `shader` is a stageless fog volume shader (`fogparms` / `surfaceparm fog` without
/// stages): ET renders nothing but the brush fog pass on its surfaces.
#[must_use]
pub fn is_fog_only_shader(shader: &ShaderDef) -> bool {
    shader.stages.is_empty()
        && !shader.no_fog
        && (shader.fog_parms.is_some() || shader.surface_parms.contains(SurfaceParms::FOG))
}

/// Whether Bevy's distance fog (ET's GL fog of `fogvars` / `CS_FOGVARS`) applies to `shader`:
/// `nofog` shaders are only fogged through stages with `fog on` (`R_FogOn` per stage in
/// `RB_IterateStagesGeneric`; `fog off` only matters on `nofog` shaders).
#[must_use]
pub fn shader_uses_global_fog(shader: &ShaderDef) -> bool {
    !shader.no_fog
        || plan_stage_layers(shader)
            .base
            .is_some_and(|stage| stage.fog == Some(true))
}

/// Pipeline depth flags of `shader` ([`Q3_FLAG_DEPTH_WRITE_ON`] / `_OFF`, [`Q3_FLAG_DEPTH_EQUAL`]):
/// ET writes depth for every stage with `depthWrite` (default on without `blendFunc`), so a
/// translucent surface with an explicit `depthWrite` stage writes depth and an opaque surface
/// whose stages all blend without `depthWrite` does not. The first stage's `depthFunc` selects
/// the depth test.
#[must_use]
pub fn depth_state_flags(shader: &ShaderDef) -> u32 {
    let Some(first) = shader.stages.first() else {
        return 0;
    };
    let mut flags = 0;
    let writes_depth = shader.stages.iter().any(|s| s.depth_write);
    let translucent = matches!(
        map_alpha_mode(shader),
        AlphaMode::Blend | AlphaMode::Add | AlphaMode::Multiply | AlphaMode::Premultiplied
    );
    if translucent && writes_depth {
        flags |= Q3_FLAG_DEPTH_WRITE_ON;
    } else if !translucent && !writes_depth {
        flags |= Q3_FLAG_DEPTH_WRITE_OFF;
    }
    if first.depth_func == etgold_shader::DepthFunc::Equal {
        flags |= Q3_FLAG_DEPTH_EQUAL;
    }
    flags
}

/// Applies every settings-dependent flag ([`Q3_FLAG_ET_GAMMA_LIGHT`], [`Q3_FLAG_SDR_GRADING`]).
#[must_use]
pub fn preset_shader_flags(flags: u32, settings: &RenderSettings) -> u32 {
    with_sdr_grading(
        with_et_gamma_light(flags, settings.preset),
        settings.sdr_shader_grading(),
    )
}

/// Sets or clears [`Q3_FLAG_SDR_GRADING`].
#[must_use]
pub const fn with_sdr_grading(flags: u32, enabled: bool) -> u32 {
    if enabled {
        flags | Q3_FLAG_SDR_GRADING
    } else {
        flags & !Q3_FLAG_SDR_GRADING
    }
}

/// Sets [`Q3_FLAG_ET_GAMMA_LIGHT`] for baked-lit surfaces in the Classic preset only.
#[must_use]
pub const fn with_et_gamma_light(flags: u32, preset: VisualPreset) -> u32 {
    if (flags & Q3_FLAG_BAKED_LIGHT) != 0 && matches!(preset, VisualPreset::Classic) {
        flags | Q3_FLAG_ET_GAMMA_LIGHT
    } else {
        flags & !Q3_FLAG_ET_GAMMA_LIGHT
    }
}

/// [`Q3EnhancedMaterial`] wrapping a plain `base` [`StandardMaterial`] with a neutral extension
/// (no stages, waves, `tcMod` or lightmap: it shades exactly like `base`) plus the
/// settings-dependent flags, so unscripted model textures and flat-coloured fallbacks receive the
/// Classic preset's in-shader SDR `r_gamma` / `r_intensity` grading like every scripted surface
/// (#208; Bevy grades plain `StandardMaterial`s only in its HDR tonemapping pass).
/// [`update_q3_materials_system`] keeps the flags in sync with live preset / gamma changes.
#[must_use]
pub fn plain_q3_material(base: StandardMaterial, settings: &RenderSettings) -> Q3EnhancedMaterial {
    let mut base_flags = 0u32;
    if base.fog_enabled {
        if base.alpha_mode == AlphaMode::Add {
            base_flags |= Q3_FLAG_ADDITIVE_FOG;
        } else if !matches!(base.alpha_mode, AlphaMode::Multiply) {
            base_flags |= Q3_FLAG_GLOBAL_FOG;
        }
    }
    let params = Q3EnhancedUniform {
        runtime: Vec4::new(-1.0, 1.0, settings.water_quality(), 1.0),
        flags: preset_shader_flags(base_flags, settings),
        light_params: Vec4::new(settings.lightmap_exposure(), 0.0, 0.0, 0.0),
        exp_info: UVec4::new(0, Q3_SURF_NEUTRAL, Q3_META_IS_DYNAMIC_MODEL, 0),
        ..Default::default()
    };
    ExtendedMaterial {
        base: StandardMaterial {
            lightmap_exposure: settings.lightmap_exposure(),
            fog_enabled: false,
            ..base
        },
        extension: Q3EnhancedExtension {
            params,
            ..Default::default()
        },
    }
}

/// Classifies `shader` into a [`Q3_SURF_*`] micro-detail category.
#[must_use]
pub fn classify_surface_category(shader: &ShaderDef) -> u32 {
    let parms = shader.surface_parms;
    let lower = shader.name.to_ascii_lowercase();
    if parms.contains(SurfaceParms::METALSTEPS)
        || lower.contains("metal")
        || lower.contains("steel")
        || lower.contains("iron")
        || lower.contains("chrome")
        || lower.contains("pipe")
        || lower.contains("tank")
        || lower.contains("weapon")
    {
        Q3_SURF_METAL
    } else if parms.contains(SurfaceParms::WOODSTEPS)
        || lower.contains("wood")
        || lower.contains("plank")
        || lower.contains("crate")
        || lower.contains("timber")
    {
        Q3_SURF_WOOD
    } else if parms.contains(SurfaceParms::GRASSSTEPS)
        || lower.contains("foliage")
        || lower.contains("leaf")
        || lower.contains("leaves")
        || lower.contains("bush")
        || lower.contains("fern")
    {
        Q3_SURF_FOLIAGE
    } else if parms.contains(SurfaceParms::CARPETSTEPS)
        || lower.contains("cloth")
        || lower.contains("fabric")
        || lower.contains("flag")
        || lower.contains("banner")
        || lower.contains("curtain")
    {
        Q3_SURF_CLOTH
    } else if parms.contains(SurfaceParms::SNOWSTEPS)
        || parms.contains(SurfaceParms::SLICK)
        || lower.contains("snow")
        || lower.contains("ice")
    {
        Q3_SURF_SNOW
    } else if parms.intersects(SurfaceParms::GRAVELSTEPS | SurfaceParms::RUBBLESTEPS)
        || lower.contains("dirt")
        || lower.contains("sand")
        || lower.contains("mud")
        || lower.contains("gravel")
        || lower.contains("terrain")
    {
        Q3_SURF_DIRT
    } else if parms.intersects(SurfaceParms::ROOFSTEPS | SurfaceParms::STONESTEPS)
        || lower.contains("stone")
        || lower.contains("brick")
        || lower.contains("concrete")
        || lower.contains("rock")
        || lower.contains("cobble")
        || lower.contains("bunker")
        || lower.contains("castle")
        || lower.contains("wall")
        || lower.contains("sandbag")
    {
        Q3_SURF_STONE
    } else {
        Q3_SURF_NEUTRAL
    }
}

/// Computes custom-map-safe eligibility bitflags (`Q3_META_*`) for Visual Lab features.
#[must_use]
pub fn compute_exp_meta_flags(
    shader: &ShaderDef,
    has_lightmap: bool,
    diffuse_dims: Option<(u32, u32)>,
) -> u32 {
    let mut meta = 0u32;
    let hint = shader.pbr_hint;
    let alpha_mode = map_alpha_mode(shader);
    let model = lighting_model(shader, has_lightmap);
    let cat = classify_surface_category(shader);
    let lower = shader.name.to_ascii_lowercase();

    let is_high_res = diffuse_dims.is_some_and(|(w, h)| w >= 1024 || h >= 1024);
    let is_sign_or_decal = shader.polygon_offset
        || matches!(alpha_mode, AlphaMode::Add | AlphaMode::Multiply)
        || matches!(model, Q3LightingModel::Fullbright)
        || lower.contains("sign")
        || lower.contains("poster")
        || lower.contains("decal")
        || lower.contains("gfx/");

    // #192 Micro-detail: exclude decals, fullbright signs, water, glass, and >=1024px HD textures.
    if !hint.is_water && !hint.is_glass && !shader.is_sky() && !is_sign_or_decal && !is_high_res {
        meta |= Q3_META_ALLOW_MICRO_DETAIL;
    }

    // #193 POM: strictly opaque, static, non-deformed, non-scrolling architectural surfaces.
    let has_tc_anim = primary_diffuse_stage(shader).is_some_and(|st| {
        st.tc_gen == TcGen::Environment
            || st.tc_mods.iter().any(|m| {
                matches!(
                    m,
                    TcMod::Scroll { .. }
                        | TcMod::Rotate(_)
                        | TcMod::Turb { .. }
                        | TcMod::Stretch(_)
                )
            })
    });
    let is_arch_cat = matches!(cat, Q3_SURF_STONE | Q3_SURF_WOOD | Q3_SURF_DIRT);
    if alpha_mode == AlphaMode::Opaque
        && !hint.is_water
        && !hint.is_glass
        && !is_sign_or_decal
        && shader.deform_vertexes.is_empty()
        && !has_tc_anim
        && is_arch_cat
    {
        meta |= Q3_META_ALLOW_POM;
    }

    // #195 Foliage sway: STRICTLY non-solid / alpha-masked / distanceCull / double-sided foliage
    // or banners — NEVER opaque single-sided solid brushwork (even if named "grass" or "tree").
    let is_banner = lower.contains("flag") || lower.contains("banner") || lower.contains("curtain");
    let is_foliage_name = cat == Q3_SURF_FOLIAGE
        || lower.contains("plant")
        || lower.contains("shrub")
        || lower.contains("vine")
        || lower.contains("weed")
        || lower.contains("branch")
        || lower.contains("foliage");
    let non_solid_or_cutout = shader.distance_cull.is_some()
        || matches!(alpha_mode, AlphaMode::Mask(_) | AlphaMode::Blend)
        || shader.surface_parms.contains(SurfaceParms::NONSOLID)
        || shader.cull == CullMode::None;

    if (shader.distance_cull.is_some() || ((is_foliage_name || is_banner) && non_solid_or_cutout))
        && !hint.is_water
        && !hint.is_glass
        && !shader.polygon_offset
    {
        meta |= Q3_META_ALLOW_FOLIAGE_SWAY;
    }
    if is_foliage_name || is_banner || shader.distance_cull.is_some() {
        meta |= Q3_META_ALLOW_FOLIAGE_BACKLIGHT;
    }

    let baked = matches!(
        model,
        Q3LightingModel::Lightmap | Q3LightingModel::VertexLight
    );
    if baked && hint.metallic > 0.25 {
        meta |= Q3_META_BAKED_METAL;
    }

    meta
}

/// Parameters bundled for constructing a [`Q3EnhancedMaterial`].
pub struct Q3MaterialBuildInputs<'a> {
    pub shader: &'a ShaderDef,
    pub diffuse_texture: Handle<Image>,
    pub normal_texture: Option<Handle<Image>>,
    pub roughness_texture: Option<Handle<Image>>,
    pub height_texture: Option<Handle<Image>>,
    pub diffuse_dims: Option<(u32, u32)>,
    pub has_lightmap: bool,
    pub settings: &'a RenderSettings,
    /// Initial textures of the composited stage layers (see [`plan_stage_layers`]).
    pub layer_textures: [Option<Handle<Image>>; Q3_MAX_STAGE_LAYERS],
}

/// `true` when Bevy draws a surface of `shader` unlit (`StandardMaterial::unlit`): fullbright
/// and vertex-lit stages and framebuffer multipliers. Unlit materials never sample their
/// normal / metallic-roughness maps, so none are generated for them.
#[must_use]
pub fn material_is_unlit(shader: &ShaderDef, has_lightmap: bool) -> bool {
    is_fog_only_shader(shader)
        || matches!(
            lighting_model(shader, has_lightmap),
            Q3LightingModel::Fullbright | Q3LightingModel::VertexLight
        )
        || is_multiplicative_surface(shader)
}

/// Final `(perceptual_roughness, metallic)` scalars of a [`Q3EnhancedMaterial`] for `shader`,
/// with (`roughness_textured`) or without a metallic-roughness map.
#[must_use]
pub fn standard_pbr_scalars(
    shader: &ShaderDef,
    has_lightmap: bool,
    settings: &RenderSettings,
    roughness_textured: bool,
) -> (f32, f32) {
    let hint = shader.pbr_hint;
    // When a roughness/metallic texture is attached, Bevy multiplies scalar * texel.
    // Set scalar roughness/metallic to 1.0 when the procedural map already bakes them,
    // or use the direct hint values when no roughness map is present.
    let (perceptual_roughness, metallic) = if roughness_textured {
        (1.0, if hint.metallic > 0.01 { 1.0 } else { 0.0 })
    } else {
        (
            hint.roughness.clamp(0.089, 1.0),
            hint.metallic.clamp(0.0, 1.0),
        )
    };

    // Classic reproduces ET's `texture * light` exactly: PBR hints would darken lightmapped
    // "metal" surfaces (Bevy scales lightmap diffuse by `1 - metallic`) and add sun specular.
    // Enhanced / Ultra damp metalness (`* 0.3`) when no environment map is active: without IBL,
    // a 0.8-metallic surface loses 80% of its diffuse albedo and reflects only harsh sun glare
    // (Visual Lab IBL boosts baked metal back up via `Q3_META_BAKED_METAL`).
    if settings.preset == VisualPreset::Classic {
        return (perceptual_roughness, 0.0);
    }
    let _ = has_lightmap;
    (perceptual_roughness, metallic * 0.3)
}

/// Assemble a complete [`Q3EnhancedMaterial`] combining Bevy [`StandardMaterial`] PBR properties
/// derived from [`etgold_shader::PbrSurfaceHint`] with [`Q3EnhancedExtension`].
#[must_use]
pub fn build_q3_enhanced_material(inputs: Q3MaterialBuildInputs<'_>) -> Q3EnhancedMaterial {
    let hint = inputs.shader.pbr_hint;
    // Camera-facing autosprite quads may present either winding to the camera.
    let (cull_mode, double_sided) = if has_autosprite(&inputs.shader.deform_vertexes) {
        map_cull_mode(CullMode::None)
    } else {
        map_cull_mode(inputs.shader.cull)
    };
    // ET draws vertex-lit surfaces as `texture * vertex light` only: no dynamic sun / ambient
    // (which washed foliage out to white), so they are composited unlit in the shader just
    // like fullbright stages. Framebuffer multipliers (filters) are never lit either.
    let unlit = material_is_unlit(inputs.shader, inputs.has_lightmap);
    let alpha_mode = map_alpha_mode(inputs.shader);
    let depth_bias = depth_bias_from_shader(inputs.shader);

    let base_color = if hint.is_water {
        Color::srgba(0.85, 0.95, 1.0, 0.72)
    } else if hint.is_glass {
        Color::srgba(0.92, 0.96, 1.0, 0.38)
    } else {
        Color::WHITE
    };

    // `q3map_surfacelight` only feeds the light compiler in ET; Classic shows no extra glow
    // (stage-level glow is still composited from the shader's own additive stages).
    let (emissive, emissive_texture) =
        if hint.is_emissive && inputs.settings.preset != VisualPreset::Classic {
            let strength = inputs
                .shader
                .surface_light
                .map(|v| (v / 250.0).clamp(0.8, 4.5))
                .unwrap_or(1.6);
            (
                LinearRgba::rgb(strength, strength * 0.92, strength * 0.80),
                Some(inputs.diffuse_texture.clone()),
            )
        } else {
            (LinearRgba::BLACK, None)
        };

    let (perceptual_roughness, metallic) = standard_pbr_scalars(
        inputs.shader,
        inputs.has_lightmap,
        inputs.settings,
        inputs.roughness_texture.is_some(),
    );
    let classic = inputs.settings.preset == VisualPreset::Classic;
    let (reflectance, metallic_roughness_texture) = if classic {
        (0.0, None)
    } else {
        (hint.reflectance.clamp(0.0, 1.0), inputs.roughness_texture)
    };

    // Stageless fog shaders only carry the brush fog pass (`q3_enhanced.wgsl` outputs the fog
    // colour / alpha); the surface itself is transparent.
    let fog_only = is_fog_only_shader(inputs.shader);
    let base_color = if fog_only {
        Color::srgba(1.0, 1.0, 1.0, 0.0)
    } else {
        base_color
    };
    let water_transmission = if hint.is_water
        && alpha_mode == AlphaMode::Blend
        && inputs.settings.water_quality() > 0.05
    {
        1.0
    } else {
        0.0
    };
    let base = StandardMaterial {
        base_color,
        base_color_texture: Some(inputs.diffuse_texture),
        emissive,
        emissive_texture,
        perceptual_roughness,
        metallic,
        metallic_roughness_texture,
        reflectance,
        specular_transmission: water_transmission,
        normal_map_texture: inputs.normal_texture,
        cull_mode,
        double_sided,
        alpha_mode,
        depth_bias,
        lightmap_exposure: inputs.settings.lightmap_exposure(),
        // Keep Bevy's linear radial `DistanceFog` disabled on `Q3EnhancedMaterial` so
        // `main_pass_post_lighting_processing` never double-fogs; `q3_enhanced.wgsl` blends
        // global fog in display (sRGB gamma) space with view-forward Z depth via
        // `Q3_FLAG_GLOBAL_FOG` (and black attenuation on additive stages via
        // `Q3_FLAG_ADDITIVE_FOG`).
        fog_enabled: false,
        unlit,
        ..default()
    };

    let [layer0_texture, layer1_texture, layer2_texture] = inputs.layer_textures;
    let mut params = extract_q3_uniform(inputs.shader, inputs.has_lightmap, inputs.settings);
    params.exp_info.y = classify_surface_category(inputs.shader);
    params.exp_info.z =
        compute_exp_meta_flags(inputs.shader, inputs.has_lightmap, inputs.diffuse_dims);
    params.exp_lg_directed.w = hint.metallic.clamp(0.0, 1.0);
    let extension = Q3EnhancedExtension {
        params,
        layer0_texture,
        layer1_texture,
        layer2_texture,
        ceiling_texture: None,
        height_texture: inputs.height_texture,
    };

    ExtendedMaterial { base, extension }
}
