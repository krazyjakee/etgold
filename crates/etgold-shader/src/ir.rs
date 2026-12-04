//! Semantic Intermediate Representation (IR) for Quake 3 / Wolfenstein: Enemy Territory shaders.

use std::cmp::Ordering;

use bitflags::bitflags;
use glam::Vec3;

use crate::pbr::PbrSurfaceHint;

bitflags! {
    /// Surface and content parameter flags parsed from `surfaceparm <flag>` directives.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct SurfaceParms: u64 {
        const SOLID        = 1 << 0;
        const LAVA         = 1 << 1;
        const SLIME        = 1 << 2;
        const WATER        = 1 << 3;
        const FOG          = 1 << 4;
        const AREAPORTAL   = 1 << 5;
        const PLAYERCLIP   = 1 << 6;
        const MONSTERCLIP  = 1 << 7;
        const NODROP       = 1 << 8;
        const ORIGIN       = 1 << 9;
        const DETAIL       = 1 << 10;
        const STRUCTURAL   = 1 << 11;
        const TRANSLUCENT  = 1 << 12;
        const LADDER       = 1 << 13;
        const NODAMAGE     = 1 << 14;
        const SLICK        = 1 << 15;
        const SKY          = 1 << 16;
        const NODRAW       = 1 << 17;
        const POINTLIGHT   = 1 << 18;
        const NOLIGHTMAP   = 1 << 19;
        const NODLIGHT     = 1 << 20;
        const NOSTEPS      = 1 << 21;
        const METALSTEPS   = 1 << 22;
        const WOODSTEPS    = 1 << 23;
        const GRASSSTEPS   = 1 << 24;
        const GRAVELSTEPS  = 1 << 25;
        const CARPETSTEPS  = 1 << 26;
        const SNOWSTEPS    = 1 << 27;
        const ROOFSTEPS    = 1 << 28;
        const RUBBLESTEPS  = 1 << 29;
        const GLASS        = 1 << 30;
        const ALPHASHADOW  = 1 << 31;
        const NOIMPACT     = 1 << 32;
        const NOMARKS      = 1 << 33;
        const NONSOLID     = 1 << 34;
        /// ETGold extension: stone footsteps (`stonesteps`, stock typos `stoneteps` / `rocksteps`).
        ///
        /// Not an ET engine surface flag (the stock renderer ignores these tokens); kept as a
        /// material hint so PBR derivation can treat the surface as stone.
        const STONESTEPS   = 1 << 35;
    }
}

/// Face culling mode from `cull <front|back|none|disable|twosided>`.
///
/// Follows Quake 3 / W:ET convention:
/// - [`CullMode::Front`] is the default (`CT_FRONT_SIDED`: front faces are rendered, back faces culled).
/// - [`CullMode::Back`] renders back faces (`CT_BACK_SIDED`: front faces culled).
/// - [`CullMode::None`] disables face culling (`cull none`, `cull disable`, `cull twosided`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CullMode {
    #[default]
    Front,
    Back,
    None,
}

/// Draw-order sort priority parsed from `sort <name|number>`.
///
/// Lower values are drawn earlier. Standard Quake 3 / W:ET constants are provided on [`SortKey`].
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct SortKey(pub f32);

impl SortKey {
    pub const PORTAL: Self = Self(1.0);
    pub const SKY: Self = Self(2.0);
    pub const OPAQUE: Self = Self(3.0);
    pub const DECAL: Self = Self(4.0);
    pub const SEETHROUGH: Self = Self(5.0);
    pub const BANNER: Self = Self(6.0);
    pub const UNDERWATER: Self = Self(8.0);
    pub const ADDITIVE: Self = Self(9.0);
    pub const NEAREST: Self = Self(16.0);

    /// Returns the underlying numeric sort key.
    #[must_use]
    pub const fn as_f32(self) -> f32 {
        self.0
    }

    /// Total ordering suitable for sorting draw items.
    #[must_use]
    pub fn total_cmp(self, other: Self) -> Ordering {
        self.0.total_cmp(&other.0)
    }

    /// Parse a named Q3/W:ET sort key (case-insensitive).
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("portal") {
            Some(Self::PORTAL)
        } else if name.eq_ignore_ascii_case("sky") {
            Some(Self::SKY)
        } else if name.eq_ignore_ascii_case("opaque") {
            Some(Self::OPAQUE)
        } else if name.eq_ignore_ascii_case("decal") {
            Some(Self::DECAL)
        } else if name.eq_ignore_ascii_case("seethrough") {
            Some(Self::SEETHROUGH)
        } else if name.eq_ignore_ascii_case("banner") {
            Some(Self::BANNER)
        } else if name.eq_ignore_ascii_case("underwater") {
            Some(Self::UNDERWATER)
        } else if name.eq_ignore_ascii_case("additive") {
            Some(Self::ADDITIVE)
        } else if name.eq_ignore_ascii_case("nearest") {
            Some(Self::NEAREST)
        } else {
            None
        }
    }
}

impl Default for SortKey {
    fn default() -> Self {
        Self::OPAQUE
    }
}

/// Skybox and cloud dome configuration from `skyParms <farbox> <cloudheight> <nearbox>`.
#[derive(Debug, Clone, PartialEq)]
pub struct SkyParms {
    /// Base path of the 6-face skybox (`_rt`, `_lf`, `_bk`, `_ft`, `_up`, `_dn`), or `None` for `-`.
    pub farbox: Option<String>,
    /// Cloud dome height (defaults to `128.0` when `-`).
    pub cloud_height: f32,
    /// Optional inner/near skybox base path, or `None` for `-`.
    pub nearbox: Option<String>,
}

impl Default for SkyParms {
    fn default() -> Self {
        Self {
            farbox: None,
            cloud_height: 128.0,
            nearbox: None,
        }
    }
}

/// Directional sun light extracted from `q3map_sun` or `q3map_sunExt`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SunLightDef {
    /// Normalized or linear RGB sun color.
    pub color: Vec3,
    /// Radiant intensity from the shader script.
    pub intensity: f32,
    /// Azimuth angle in degrees in the Quake 3 XY plane (`0` = +X, `90` = +Y).
    pub yaw_deg: f32,
    /// Elevation angle in degrees above the XY horizon (`90` = +Z straight up).
    pub pitch_deg: f32,
    /// Optional penumbra deviance in degrees (`q3map_sunExt`).
    pub deviance: Option<f32>,
    /// Optional filter sample count (`q3map_sunExt`).
    pub samples: Option<u32>,
}

impl SunLightDef {
    /// Returns the unit vector pointing **toward** the sun in Quake 3 Z-up coordinates.
    ///
    /// Negate this vector to obtain the direction of incoming light rays.
    #[must_use]
    pub fn sun_direction_zup(&self) -> Vec3 {
        let yaw = self.yaw_deg.to_radians();
        let pitch = self.pitch_deg.to_radians();
        let cos_pitch = pitch.cos();
        Vec3::new(yaw.cos() * cos_pitch, yaw.sin() * cos_pitch, pitch.sin()).normalize_or_zero()
    }
}

/// Volumetric fog parameters from `fogParms ( r g b ) <depthForOpaque>`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FogParms {
    /// Fog RGB color.
    pub color: Vec3,
    /// Distance in world units at which fog reaches full opacity.
    pub depth_for_opaque: f32,
}

/// Fixed sky/cloud fog from `skyfogvars ( r g b ) <density>`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkyFogParms {
    /// Fog RGB color.
    pub color: Vec3,
    /// Exponential fog density (`0.0..=1.0` per ET:Legacy `R_SetFog(FOG_SKY, ...)`).
    pub density: f32,
}

/// Global map / underwater fog from `fogvars ( r g b ) <value>` and
/// `waterfogvars ( r g b ) <value>`.
///
/// ET:Legacy `tr_shader.c` semantics: `value > 1` is a linear fog whose far distance is
/// `value` world units; `0 < value <= 1` is an exponential (`GL_EXP`) fog density. For
/// `waterfogvars`, `value == 0` means "use the map fog values except the colour".
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FogVars {
    /// Fog RGB color.
    pub color: Vec3,
    /// Linear far distance (`> 1`) or exponential density (`<= 1`).
    pub value: f32,
}

impl FogVars {
    /// Returns `true` if this is a linear (distance) fog (`value > 1`).
    #[must_use]
    pub fn is_linear(&self) -> bool {
        self.value > 1.0
    }

    /// Linear fog far distance in world units, if this is a linear fog.
    #[must_use]
    pub fn linear_far(&self) -> Option<f32> {
        self.is_linear().then_some(self.value)
    }

    /// Exponential fog density, if this is an exponential fog (`0 < value <= 1`).
    #[must_use]
    pub fn exp_density(&self) -> Option<f32> {
        (self.value > 0.0 && self.value <= 1.0).then_some(self.value)
    }
}

/// Foliage / detail distance fade from `distanceCull <inner> <outer> <alphaThreshold>`.
///
/// ET:Legacy `RB_SurfaceFoliage`: `alpha = (outer - z) / (outer - inner)`; instances whose
/// alpha falls below `alpha_threshold` are culled, the rest are drawn with that alpha.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DistanceCull {
    /// Distance at which the fade starts (fully opaque closer than this).
    pub inner: f32,
    /// Distance at which the fade reaches zero.
    pub outer: f32,
    /// Alpha below which instances are culled.
    pub alpha_threshold: f32,
}

impl DistanceCull {
    /// Builds a validated `distanceCull`; returns `None` when `outer <= inner` (ET disables it).
    #[must_use]
    pub fn new(inner: f32, outer: f32, alpha_threshold: f32) -> Option<Self> {
        (outer - inner > 0.0).then_some(Self {
            inner,
            outer,
            alpha_threshold,
        })
    }

    /// `1 / (outer - inner)` (ET `distanceCull[3]`).
    #[must_use]
    pub fn inv_range(&self) -> f32 {
        1.0 / (self.outer - self.inner).max(1e-3)
    }

    /// Fade alpha at view depth `z` (unclamped above `1.0`, like ET).
    #[must_use]
    pub fn alpha_at(&self, z: f32) -> f32 {
        (self.outer - z) * self.inv_range()
    }

    /// Returns `true` if an instance at view depth `z` is drawn.
    #[cfg(test)]
    #[must_use]
    pub fn is_visible_at(&self, z: f32) -> bool {
        self.alpha_at(z) >= self.alpha_threshold
    }
}

/// Waveform generator function used by `deformVertexes`, `rgbGen`, `alphaGen`, and `tcMod stretch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WaveFunc {
    Sin,
    Triangle,
    Square,
    Sawtooth,
    InverseSawtooth,
    Noise,
}

/// Periodic waveform matching id Tech 3 `waveForm_t`: `base + amplitude * func(phase + time * freq)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaveForm {
    pub func: WaveFunc,
    pub base: f32,
    pub amplitude: f32,
    pub phase: f32,
    pub freq: f32,
}

impl WaveForm {
    /// Evaluate the waveform at `time_sec` seconds, matching Quake 3 / W:ET table conventions.
    #[must_use]
    pub fn evaluate(&self, time_sec: f32) -> f32 {
        let raw = self.phase + time_sec * self.freq;
        if !raw.is_finite() {
            return self.base;
        }
        let t = raw.rem_euclid(1.0);
        let wave = match self.func {
            WaveFunc::Sin => (t * std::f32::consts::TAU).sin(),
            WaveFunc::Triangle => {
                if t < 0.25 {
                    4.0 * t
                } else if t < 0.75 {
                    2.0 - 4.0 * t
                } else {
                    4.0 * t - 4.0
                }
            }
            WaveFunc::Square => {
                if t < 0.5 {
                    1.0
                } else {
                    -1.0
                }
            }
            WaveFunc::Sawtooth => t,
            WaveFunc::InverseSawtooth => 1.0 - t,
            WaveFunc::Noise => smooth_value_noise_1d(raw),
        };
        self.base + self.amplitude * wave
    }
}

/// Deterministic smooth 1D value noise in `[-1.0, 1.0]` for `WaveFunc::Noise`.
pub(crate) fn smooth_value_noise_1d(x: f32) -> f32 {
    let i0 = x.floor();
    let f = x - i0;
    let u = f * f * (3.0 - 2.0 * f);
    let idx0 = i0 as i64;
    let idx1 = idx0.wrapping_add(1);
    let v0 = hash_to_signed_unit(idx0);
    let v1 = hash_to_signed_unit(idx1);
    v0 + (v1 - v0) * u
}

/// Deterministic hash of `n` mapped to `[-1.0, 1.0]` (shared by the noise helpers).
pub(crate) const fn smooth_value_noise_1d_hash(n: i64) -> f32 {
    hash_to_signed_unit(n)
}

const fn hash_to_signed_unit(n: i64) -> f32 {
    let mut x = (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    // Map upper 24 bits to [-1.0, 1.0]
    let unit = ((x >> 40) as f32) / ((1u32 << 24) as f32);
    unit * 2.0 - 1.0
}

/// Procedural vertex deformation from `deformVertexes <kind> ...`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DeformVertexes {
    Wave {
        div: f32,
        wave: WaveForm,
    },
    AutoSprite,
    AutoSprite2,
    Bulge {
        width: f32,
        height: f32,
        speed: f32,
    },
    Move {
        offset: Vec3,
        wave: WaveForm,
    },
    Normal {
        amplitude: f32,
        frequency: f32,
    },
    ProjectionShadow,
    /// `deformVertexes text0` .. `text7`: replaces the quad with `refdef.text[n]` glyphs
    /// (ET:Legacy `DeformText`); the index is `0..=7`.
    Text(u8),
}

/// Texture source for a [`ShaderStage`].
#[derive(Debug, Clone, PartialEq)]
pub enum MapSource {
    /// Standard repeating texture (`map <path>`).
    Map(String),
    /// Clamped-to-edge texture (`clampMap <path>`).
    ClampMap(String),
    /// Frame-animated texture sequence (`animMap <freq> <frames...>`).
    AnimMap { frequency: f32, frames: Vec<String> },
    /// Streaming RoQ cinematic video texture (`videoMap <path>`).
    VideoMap(String),
    /// Built-in BSP lightmap (`map $lightmap`).
    Lightmap,
    /// Built-in solid white 1x1 texture (`map $whiteimage`).
    WhiteImage,
    /// W:ET `implicitMap` diffuse texture (resolved `-` -> shader name).
    ImplicitMap(String),
    /// W:ET `implicitMask` alpha-tested texture (resolved `-` -> shader name).
    ImplicitMask(String),
    /// W:ET `implicitBlend` alpha-blended texture (resolved `-` -> shader name).
    ImplicitBlend(String),
}

impl MapSource {
    /// Returns the primary texture path if this map source references a concrete image asset.
    #[must_use]
    pub fn primary_texture(&self) -> Option<&str> {
        match self {
            Self::Map(p)
            | Self::ClampMap(p)
            | Self::ImplicitMap(p)
            | Self::ImplicitMask(p)
            | Self::ImplicitBlend(p) => Some(p.as_str()),
            Self::AnimMap { frames, .. } => frames.first().map(String::as_str),
            Self::VideoMap(_) | Self::Lightmap | Self::WhiteImage => None,
        }
    }

    /// Returns the RoQ video path if this map source is a `videoMap` stage.
    #[must_use]
    pub fn video_map(&self) -> Option<&str> {
        match self {
            Self::VideoMap(p) => Some(p.as_str()),
            _ => None,
        }
    }
}

/// OpenGL-compatible blend factor for [`BlendFunc`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlendFactor {
    One,
    Zero,
    SrcColor,
    OneMinusSrcColor,
    DstColor,
    OneMinusDstColor,
    SrcAlpha,
    OneMinusSrcAlpha,
    DstAlpha,
    OneMinusDstAlpha,
    SrcAlphaSaturate,
}

/// Stage blend equation `(src_factor, dst_factor)` from `blendFunc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlendFunc {
    pub src: BlendFactor,
    pub dst: BlendFactor,
}

impl BlendFunc {
    /// `blendFunc add` -> `(GL_ONE, GL_ONE)`.
    pub const ADD: Self = Self {
        src: BlendFactor::One,
        dst: BlendFactor::One,
    };
    /// `blendFunc filter` -> `(GL_DST_COLOR, GL_ZERO)`.
    pub const FILTER: Self = Self {
        src: BlendFactor::DstColor,
        dst: BlendFactor::Zero,
    };
    /// `blendFunc blend` -> `(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA)`.
    pub const BLEND: Self = Self {
        src: BlendFactor::SrcAlpha,
        dst: BlendFactor::OneMinusSrcAlpha,
    };

    /// Creates a new explicit `(src, dst)` blend function.
    #[must_use]
    pub const fn new(src: BlendFactor, dst: BlendFactor) -> Self {
        Self { src, dst }
    }

    /// Returns `true` for additive glow/emissive blending modes.
    #[must_use]
    pub const fn is_additive(self) -> bool {
        matches!(
            (self.src, self.dst),
            (BlendFactor::One, BlendFactor::One)
                | (BlendFactor::SrcAlpha, BlendFactor::One)
                | (BlendFactor::One, BlendFactor::OneMinusSrcColor)
        )
    }

    /// Returns `true` for multiplicative lightmap / filter blending modes.
    #[must_use]
    pub const fn is_filter(self) -> bool {
        matches!(
            (self.src, self.dst),
            (BlendFactor::DstColor, BlendFactor::Zero)
                | (BlendFactor::Zero, BlendFactor::SrcColor)
                | (BlendFactor::DstColor, BlendFactor::SrcColor)
        )
    }

    /// Returns `true` if this blend mode does not fully overwrite destination pixels.
    #[must_use]
    pub const fn is_translucent(self) -> bool {
        !matches!((self.src, self.dst), (BlendFactor::One, BlendFactor::Zero))
    }
}

/// Alpha test comparison function from `alphaFunc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlphaFunc {
    /// Pass when alpha > 0.
    Gt0,
    /// Pass when alpha < 0.5 (128 / 255).
    Lt128,
    /// Pass when alpha >= 0.5 (128 / 255).
    Ge128,
}

/// Depth buffer comparison function from `depthFunc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DepthFunc {
    #[default]
    Lequal,
    Equal,
    Less,
    Greater,
    Gequal,
    Always,
}

/// Stage RGB color generator from `rgbGen`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum RgbGen {
    #[default]
    Identity,
    IdentityLighting,
    Wave(WaveForm),
    Entity,
    OneMinusEntity,
    Vertex,
    ExactVertex,
    OneMinusVertex,
    LightingDiffuse,
    Const(Vec3),
    /// Stock W:ET script typo `rgbGen environment` (`models_mapobjects.shader`).
    ///
    /// ET:Legacy rejects it as an unknown `rgbGen` parameter and keeps the stage default, so
    /// consumers must evaluate it exactly like [`RgbGen::Identity`].
    Environment,
}

/// Stage alpha generator from `alphaGen`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum AlphaGen {
    #[default]
    Identity,
    Wave(WaveForm),
    Entity,
    OneMinusEntity,
    Vertex,
    OneMinusVertex,
    LightingSpecular,
    Portal(f32),
    Const(f32),
    /// Wolfenstein: Enemy Territory `alphaGen normalzfade <alpha> <lowest> <highest>`.
    ///
    /// `threshold` / `range` hold ET's `zFadeBounds[0]` / `zFadeBounds[1]`: the lower and upper
    /// bounds of `dot(normal, up)` across which the alpha ramps up to `alpha` and back to `0`.
    NormalZFade {
        alpha: f32,
        threshold: f32,
        range: f32,
    },
}

/// Texture coordinate generation mode from `tcGen`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum TcGen {
    #[default]
    Base,
    Lightmap,
    Environment,
    Vector {
        s: Vec3,
        t: Vec3,
    },
}

/// Texture coordinate modifier from `tcMod`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TcMod {
    Scroll {
        s: f32,
        t: f32,
    },
    Rotate(f32),
    Scale {
        s: f32,
        t: f32,
    },
    Turb {
        base: f32,
        amplitude: f32,
        phase: f32,
        freq: f32,
    },
    Stretch(WaveForm),
    Transform {
        m00: f32,
        m01: f32,
        m10: f32,
        m11: f32,
        t0: f32,
        t1: f32,
    },
    EntityTranslate,
    Swap,
}

/// Compiled IR for a single render stage `{ ... }` within a [`ShaderDef`].
#[derive(Debug, Clone, PartialEq)]
pub struct ShaderStage {
    pub map: Option<MapSource>,
    pub blend_func: Option<BlendFunc>,
    pub alpha_func: Option<AlphaFunc>,
    pub depth_write: bool,
    pub depth_func: DepthFunc,
    pub rgb_gen: RgbGen,
    pub alpha_gen: AlphaGen,
    pub tc_gen: TcGen,
    pub tc_mods: Vec<TcMod>,
    pub is_detail: bool,
    pub fog: Option<bool>,
}

impl Default for ShaderStage {
    fn default() -> Self {
        Self {
            map: None,
            blend_func: None,
            alpha_func: None,
            depth_write: true,
            depth_func: DepthFunc::Lequal,
            rgb_gen: RgbGen::Identity,
            alpha_gen: AlphaGen::Identity,
            tc_gen: TcGen::Base,
            tc_mods: Vec::new(),
            is_detail: false,
            fog: None,
        }
    }
}

/// Complete compiled semantic IR for a Quake 3 / W:ET shader definition.
#[derive(Debug, Clone, PartialEq)]
pub struct ShaderDef {
    /// Shader path/name (forward-slash normalized, e.g. `"textures/skies/sd_goldrush"`).
    pub name: String,
    /// Bitflags aggregated from `surfaceparm` directives.
    pub surface_parms: SurfaceParms,
    /// Face culling mode.
    pub cull: CullMode,
    /// Effective draw-order sort key.
    pub sort: SortKey,
    /// Optional skybox and cloud parameters (`skyParms`).
    pub sky_parms: Option<SkyParms>,
    /// Optional directional sun light (`q3map_sun` / `q3map_sunExt`).
    pub sun_light: Option<SunLightDef>,
    /// Optional sky sun/moon sprite shader (`sunshader`, e.g. `textures/skies_sd/full_moon2`).
    pub sun_shader: Option<String>,
    /// Optional volumetric fog parameters (`fogParms`).
    pub fog_parms: Option<FogParms>,
    /// Optional fixed sky/cloud fog (`skyfogvars`).
    pub sky_fog: Option<SkyFogParms>,
    /// Optional global map fog (`fogvars`).
    pub fog_vars: Option<FogVars>,
    /// Optional underwater fog (`waterfogvars`).
    pub water_fog_vars: Option<FogVars>,
    /// Optional foliage distance fade (`distanceCull`).
    pub distance_cull: Option<DistanceCull>,
    /// Optional q3map2 terrain base shader (`q3map_baseshader <name>`), resolved by
    /// [`crate::ShaderLibrary::resolve_base_shaders`].
    pub base_shader: Option<String>,
    /// Vertex deformation passes (`deformVertexes`).
    pub deform_vertexes: Vec<DeformVertexes>,
    /// Whether `polygonOffset` is enabled (typically decals).
    pub polygon_offset: bool,
    /// Whether `nomipmaps` is set.
    pub no_mipmaps: bool,
    /// Whether `nopicmip` is set.
    pub no_picmip: bool,
    /// Whether `nofog` is set at the surface level.
    pub no_fog: bool,
    /// Optional editor preview image (`qer_editorimage`).
    pub editor_image: Option<String>,
    /// Optional emissive surface light strength (`q3map_surfacelight`).
    pub surface_light: Option<f32>,
    /// Ordered render stages.
    pub stages: Vec<ShaderStage>,
    /// Automatically derived PBR material hints for v1.0 `Q3EnhancedMaterial`.
    pub pbr_hint: PbrSurfaceHint,
}

impl ShaderDef {
    /// Returns `true` if this shader should be skipped during world rendering (`nodraw` or `sky` without stages).
    #[must_use]
    pub fn is_nodraw(&self) -> bool {
        self.surface_parms.contains(SurfaceParms::NODRAW)
    }

    /// Returns `true` if this shader represents a sky surface.
    #[must_use]
    pub fn is_sky(&self) -> bool {
        self.surface_parms.contains(SurfaceParms::SKY) || self.sky_parms.is_some()
    }

    /// Returns `true` if the stock renderer would modulate this shader by a lightmap (an explicit
    /// `$lightmap` stage or a W:ET `implicitMap` / `implicitMask` / `implicitBlend` stage).
    ///
    /// On faces without a lightmap (`LIGHTMAP_BY_VERTEX`) ET:Legacy replaces that modulation with
    /// `rgbGen exactVertex`, i.e. the BSP vertex colours carry the baked lighting.
    #[must_use]
    pub fn expects_lightmap(&self) -> bool {
        self.stages.iter().any(|s| {
            matches!(
                s.map,
                Some(
                    MapSource::Lightmap
                        | MapSource::ImplicitMap(_)
                        | MapSource::ImplicitMask(_)
                        | MapSource::ImplicitBlend(_)
                )
            )
        })
    }

    /// Returns the first non-lightmap texture path referenced by this shader, falling back to `editor_image`.
    #[must_use]
    pub fn primary_diffuse_texture(&self) -> Option<&str> {
        self.stages
            .iter()
            .find_map(|s| s.map.as_ref().and_then(MapSource::primary_texture))
            .or(self.editor_image.as_deref())
    }

    /// Returns the primary material surface texture path, skipping `$lightmap` and
    /// `tcGen environment` reflection stages (e.g. `envmap_radar.tga`) so PBR classification and
    /// procedural normal/roughness generation inspect the actual surface texture
    /// (`road_puddle1.tga`, `metal_ref1.tga`, `snow_var01_big.tga`).
    #[must_use]
    pub fn primary_material_texture(&self) -> Option<&str> {
        self.stages
            .iter()
            .filter(|s| !matches!(s.tc_gen, TcGen::Environment))
            .find_map(|s| s.map.as_ref().and_then(MapSource::primary_texture))
            .or(self.editor_image.as_deref())
            .or_else(|| self.primary_diffuse_texture())
    }

    /// Returns the first `videoMap` RoQ path referenced by this shader, if any.
    #[cfg(test)]
    #[must_use]
    pub fn first_video_map(&self) -> Option<&str> {
        self.stages
            .iter()
            .find_map(|s| s.map.as_ref().and_then(MapSource::video_map))
    }
}
