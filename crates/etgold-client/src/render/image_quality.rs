//! Texture image quality and brightness (#64): CPU mip chains (ET:Legacy `R_MipMap`),
//! `r_picmip` downscaling that honours `nopicmip`/`nomipmaps`, `r_textureMode` filtering,
//! anisotropy, and the `r_gamma` / `r_intensity` / `r_mapOverBrightBits` brightness pipeline.
//!
//! Cvars live in [`crate::ui::CvarStore`]; [`register_render_cvars_system`] registers their
//! defaults at startup and [`sync_render_cvars_system`] mirrors them into the
//! [`RenderCvarState`] resource consumed by the renderer. `r_picmip`, `r_textureMode`,
//! anisotropy and `r_mapOverBrightBits` are latched (applied at the next map load, like ET's
//! `CVAR_LATCH`), except that filter/anisotropy changes also retune already-loaded textures.
//! `r_gamma` / `r_intensity` apply live through a camera [`ColorGrading`] post step, which
//! works in windowed mode (ET:Legacy's shader-based gamma).

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::render::view::{ColorGrading, ColorGradingGlobal, ColorGradingSection};
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_shader::ShaderDef;
use image::RgbaImage;

use super::lighting::DEFAULT_LIGHTMAP_OVERBRIGHT;
use crate::ui::CvarStore;

/// Stock `r_mapOverBrightBits` default.
pub const DEFAULT_MAP_OVERBRIGHT_BITS: i32 = 2;

/// ET:Legacy renderer1's stock `r_gamma` (`tr_cvars.c`: `"1.3"`). The reference client applies
/// it through its gamma program even in windowed mode, so matching it is part of the stock look.
pub const DEFAULT_GAMMA: f32 = 1.3;
/// Highest supported anisotropy clamp (`r_ext_max_anisotropy`).
pub const MAX_ANISOTROPY: u16 = 16;

/// Renderer cvars registered by [`register_render_cvars_system`] (`name`, default, flags).
///
/// Latched behaviour is implemented by the renderer itself (values are applied at the next
/// map load) rather than with [`CvarFlags::LATCH`], so console changes stay visible.
pub const RENDER_CVAR_DEFAULTS: &[(&str, &str)] = &[
    // #64 image quality & brightness
    ("r_picmip", "0"),
    ("r_textureMode", "GL_LINEAR_MIPMAP_LINEAR"),
    ("r_ext_texture_filter_anisotropic", "1"),
    ("r_ext_max_anisotropy", "8"),
    ("r_gamma", "1.3"),
    ("r_intensity", "1"),
    ("r_mapOverBrightBits", "2"),
    // #38 / #66 sky, foliage, flares & coronas
    ("r_fastsky", "0"),
    ("cg_skybox", "1"),
    ("r_drawfoliage", "1"),
    ("r_flares", "1"),
    ("r_flareFade", "7"),
    ("r_flareSize", "40"),
    ("cg_coronas", "1"),
    ("cg_coronafardist", "1536"),
];

/// GL texture filter modes accepted by `r_textureMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Reflect)]
pub enum TextureFilterMode {
    /// `GL_NEAREST` (no mipmaps).
    Nearest,
    /// `GL_LINEAR` (no mipmaps).
    Linear,
    /// `GL_NEAREST_MIPMAP_NEAREST`.
    NearestMipmapNearest,
    /// `GL_LINEAR_MIPMAP_NEAREST` (bilinear).
    LinearMipmapNearest,
    /// `GL_NEAREST_MIPMAP_LINEAR`.
    NearestMipmapLinear,
    /// `GL_LINEAR_MIPMAP_LINEAR` (trilinear, default).
    #[default]
    LinearMipmapLinear,
}

impl TextureFilterMode {
    /// Parses an `r_textureMode` value (case-insensitive, with or without the `GL_` prefix).
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let upper = value.trim().to_ascii_uppercase();
        let name = upper.strip_prefix("GL_").unwrap_or(&upper);
        Some(match name {
            "NEAREST" => Self::Nearest,
            "LINEAR" => Self::Linear,
            "NEAREST_MIPMAP_NEAREST" => Self::NearestMipmapNearest,
            "LINEAR_MIPMAP_NEAREST" => Self::LinearMipmapNearest,
            "NEAREST_MIPMAP_LINEAR" => Self::NearestMipmapLinear,
            "LINEAR_MIPMAP_LINEAR" => Self::LinearMipmapLinear,
            _ => return None,
        })
    }

    /// `(mag, min, mipmap)` filters.
    #[must_use]
    pub const fn filters(self) -> (ImageFilterMode, ImageFilterMode, ImageFilterMode) {
        use ImageFilterMode::{Linear, Nearest};
        match self {
            Self::Nearest => (Nearest, Nearest, Nearest),
            Self::Linear => (Linear, Linear, Nearest),
            Self::NearestMipmapNearest => (Nearest, Nearest, Nearest),
            Self::LinearMipmapNearest => (Linear, Linear, Nearest),
            Self::NearestMipmapLinear => (Nearest, Nearest, Linear),
            Self::LinearMipmapLinear => (Linear, Linear, Linear),
        }
    }

    /// Whether the mode samples mip levels at all.
    #[must_use]
    pub const fn uses_mipmaps(self) -> bool {
        !matches!(self, Self::Nearest | Self::Linear)
    }
}

/// Texture sampling quality derived from `r_picmip`, `r_textureMode` and anisotropy cvars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Reflect)]
pub struct TextureQuality {
    /// `r_picmip`: number of halvings applied to picmip-eligible textures (`0..=3`).
    pub picmip: u32,
    /// `r_textureMode` filtering.
    pub filter: TextureFilterMode,
    /// Requested anisotropy clamp (`1` = off, up to [`MAX_ANISOTROPY`]).
    pub anisotropy: u16,
}

impl Default for TextureQuality {
    fn default() -> Self {
        Self {
            picmip: 0,
            filter: TextureFilterMode::LinearMipmapLinear,
            anisotropy: 8,
        }
    }
}

impl TextureQuality {
    /// Anisotropy clamp actually used for a sampler: wgpu requires every filter to be linear
    /// for `anisotropy_clamp > 1`, and only powers of two up to 16 are portable.
    #[must_use]
    pub fn effective_anisotropy(&self, has_mips: bool) -> u16 {
        let all_linear = matches!(self.filter, TextureFilterMode::LinearMipmapLinear) && has_mips;
        if !all_linear || self.anisotropy <= 1 {
            return 1;
        }
        let clamped = self.anisotropy.min(MAX_ANISOTROPY);
        1 << (15 - clamped.leading_zeros())
    }

    /// Sampler descriptor for a texture with or without a mip chain.
    #[must_use]
    pub fn sampler_descriptor(
        &self,
        label: &str,
        clamped: bool,
        has_mips: bool,
    ) -> ImageSamplerDescriptor {
        let address = if clamped {
            ImageAddressMode::ClampToEdge
        } else {
            ImageAddressMode::Repeat
        };
        let (mag, min, mip) = self.filter.filters();
        // Textures without mips (`nomipmaps`) always sample level 0.
        let mipmap_filter = if has_mips {
            mip
        } else {
            ImageFilterMode::Nearest
        };
        ImageSamplerDescriptor {
            label: Some(label.to_owned()),
            address_mode_u: address,
            address_mode_v: address,
            address_mode_w: address,
            mag_filter: mag,
            min_filter: min,
            mipmap_filter,
            lod_max_clamp: if has_mips && self.filter.uses_mipmaps() {
                32.0
            } else {
                0.0
            },
            anisotropy_clamp: self.effective_anisotropy(has_mips),
            ..Default::default()
        }
    }

    /// Re-applies filtering/anisotropy to an already-created image, keeping its address mode
    /// and label.
    pub fn retune_image_sampler(&self, image: &mut Image) {
        let has_mips = image.texture_descriptor.mip_level_count > 1;
        let (clamped, label) = match &image.sampler {
            ImageSampler::Descriptor(desc) => (
                desc.address_mode_u == ImageAddressMode::ClampToEdge,
                desc.label.clone().unwrap_or_default(),
            ),
            ImageSampler::Default => (false, String::new()),
        };
        image.sampler =
            ImageSampler::Descriptor(self.sampler_descriptor(&label, clamped, has_mips));
    }
}

/// Per-texture mip policy from the referencing shader (`nopicmip`, `nomipmaps`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextureLoadFlags {
    /// Whether `r_picmip` may downscale the texture (`false` for `nopicmip`).
    pub allow_picmip: bool,
    /// Whether a mip chain is generated (`false` for `nomipmaps`).
    pub mipmaps: bool,
}

impl Default for TextureLoadFlags {
    fn default() -> Self {
        Self {
            allow_picmip: true,
            mipmaps: true,
        }
    }
}

impl TextureLoadFlags {
    /// Flags for textures referenced by `shader` (ET: `nomipmaps` implies `nopicmip`).
    #[must_use]
    pub fn for_shader(shader: &ShaderDef) -> Self {
        Self {
            allow_picmip: !shader.no_picmip && !shader.no_mipmaps,
            mipmaps: !shader.no_mipmaps,
        }
    }

    /// Flags for UI / HUD style images that are never picmipped and need no mips.
    #[must_use]
    pub const fn ui() -> Self {
        Self {
            allow_picmip: false,
            mipmaps: false,
        }
    }

    /// Number of picmip halvings to apply for `quality`.
    #[must_use]
    pub fn picmip_levels(&self, quality: &TextureQuality) -> u32 {
        if self.allow_picmip {
            quality.picmip.min(3)
        } else {
            0
        }
    }
}

/// Number of levels in a full mip chain down to 1×1.
#[must_use]
pub fn mip_level_count(width: u32, height: u32) -> u32 {
    32 - width.max(height).max(1).leading_zeros()
}

/// Dimensions after `levels` picmip halvings (ET `scaled_width >>= r_picmip`, minimum 1).
#[must_use]
pub fn picmip_extent(width: u32, height: u32, levels: u32) -> (u32, u32) {
    let shift = levels.min(31);
    ((width >> shift).max(1), (height >> shift).max(1))
}

/// ET:Legacy `R_MipMap`: halves an RGBA8 image with a 2×2 box filter (1-wide images average
/// pairs along their long axis).
#[must_use]
pub fn downsample_half(src: &RgbaImage) -> RgbaImage {
    let (w, h) = src.dimensions();
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = RgbaImage::new(nw, nh);
    for y in 0..nh {
        for x in 0..nw {
            let xs = [(x * 2).min(w - 1), (x * 2 + 1).min(w - 1)];
            let ys = [(y * 2).min(h - 1), (y * 2 + 1).min(h - 1)];
            let mut acc = [0_u32; 4];
            for &sy in &ys {
                for &sx in &xs {
                    let p = src.get_pixel(sx, sy).0;
                    for c in 0..4 {
                        acc[c] += u32::from(p[c]);
                    }
                }
            }
            out.put_pixel(x, y, image::Rgba(acc.map(|v| ((v + 2) / 4) as u8)));
        }
    }
    out
}

/// Applies `levels` picmip halvings (no-op for `0`).
#[must_use]
pub fn apply_picmip(rgba: RgbaImage, levels: u32) -> RgbaImage {
    let mut img = rgba;
    for _ in 0..levels {
        if img.width() <= 1 && img.height() <= 1 {
            break;
        }
        img = downsample_half(&img);
    }
    img
}

/// Generates the full mip chain of `rgba` (level 0 first).
#[must_use]
pub fn generate_mip_chain(rgba: &RgbaImage) -> Vec<RgbaImage> {
    let levels = mip_level_count(rgba.width(), rgba.height());
    let mut chain = Vec::with_capacity(levels as usize);
    chain.push(rgba.clone());
    while chain.len() < levels as usize {
        let next = downsample_half(chain.last().expect("non-empty chain"));
        chain.push(next);
    }
    chain
}

/// Builds a 2D [`Image`] from `rgba`, with a CPU-generated mip chain when `mipmaps` is set.
#[must_use]
pub fn build_texture_image(rgba: &RgbaImage, format: TextureFormat, mipmaps: bool) -> Image {
    let width = rgba.width().max(1);
    let height = rgba.height().max(1);
    let size = Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let mut image = Image::new_uninit(
        size,
        TextureDimension::D2,
        format,
        RenderAssetUsages::default(),
    );
    if rgba.width() == 0 || rgba.height() == 0 {
        image.data = Some(vec![255; 4]);
        return image;
    }
    if mipmaps {
        let chain = generate_mip_chain(rgba);
        let total: usize = chain.iter().map(|l| l.as_raw().len()).sum();
        let mut data = Vec::with_capacity(total);
        for level in &chain {
            data.extend_from_slice(level.as_raw());
        }
        image.texture_descriptor.mip_level_count = chain.len() as u32;
        image.data = Some(data);
    } else {
        image.data = Some(rgba.as_raw().clone());
    }
    image
}

/// Brightness settings from `r_gamma`, `r_intensity` and `r_mapOverBrightBits`.
#[derive(Debug, Clone, Copy, PartialEq, Reflect)]
pub struct BrightnessSettings {
    /// `r_gamma` (`0.5..=3.0`, `1.0` = neutral).
    pub gamma: f32,
    /// `r_intensity` (`>= 1.0` in ET; `1.0` = neutral).
    pub intensity: f32,
    /// `r_mapOverBrightBits` (`0..=4`, default 2).
    pub map_overbright_bits: i32,
}

impl Default for BrightnessSettings {
    fn default() -> Self {
        Self {
            gamma: DEFAULT_GAMMA,
            intensity: 1.0,
            map_overbright_bits: DEFAULT_MAP_OVERBRIGHT_BITS,
        }
    }
}

impl BrightnessSettings {
    /// Sanitised copy (ET clamps gamma to `0.5..=3.0`).
    #[must_use]
    pub fn clamped(self) -> Self {
        Self {
            gamma: if self.gamma.is_finite() {
                self.gamma.clamp(0.5, 3.0)
            } else {
                1.0
            },
            intensity: if self.intensity.is_finite() {
                self.intensity.clamp(0.25, 4.0)
            } else {
                1.0
            },
            map_overbright_bits: self.map_overbright_bits.clamp(0, 4),
        }
    }

    /// Whether gamma / intensity leave the image untouched.
    #[must_use]
    pub fn is_neutral_grading(&self) -> bool {
        let c = self.clamped();
        (c.gamma - 1.0).abs() < 1e-3 && (c.intensity - 1.0).abs() < 1e-3
    }

    /// Lightmap overbright scale for the active `r_mapOverBrightBits` (see
    /// [`lightmap_overbright_from_bits`]).
    #[must_use]
    pub fn lightmap_overbright(&self) -> f32 {
        lightmap_overbright_from_bits(self.map_overbright_bits)
    }

    /// Post-tonemap-input colour grading reproducing ET's gamma table on linear HDR colour:
    /// display-space `x^(1/gamma)` equals linear-space `x^(1/gamma)`, and `r_intensity` is an
    /// exposure offset of `log2(intensity)` stops.
    ///
    /// Bevy's sectional grading follows ASC CDL and applies `pow(x, 1 / section.gamma)`, so the
    /// section gamma is `r_gamma` itself (passing `1 / r_gamma` darkened the image instead).
    #[must_use]
    pub fn color_grading(&self) -> ColorGrading {
        let c = self.clamped();
        let section = ColorGradingSection {
            gamma: c.gamma,
            ..default()
        };
        ColorGrading {
            global: ColorGradingGlobal {
                exposure: c.intensity.log2(),
                ..default()
            },
            shadows: section,
            midtones: section,
            highlights: section,
        }
    }
}

/// `r_mapOverBrightBits` → linear lightmap scale.
///
/// ET shifts lightmap and vertex-light bytes left by `r_mapOverBrightBits - r_overBrightBits`
/// (stock `2 - 0`) in gamma space, normalising overflow by colour
/// ([`super::lighting::lightmap_texel_to_linear_hdr`]). The stock value `2` gives
/// [`DEFAULT_LIGHTMAP_OVERBRIGHT`] (`x4`); every bit doubles / halves it.
#[must_use]
pub fn lightmap_overbright_from_bits(bits: i32) -> f32 {
    let bits = bits.clamp(0, 4);
    DEFAULT_LIGHTMAP_OVERBRIGHT * 2.0_f32.powi(bits - DEFAULT_MAP_OVERBRIGHT_BITS)
}

/// CPU reference of ET's `R_SetColorMappings` gamma × intensity tables applied to an 8-bit
/// display value (`s_gammatable[s_intensitytable[i]]`).
#[must_use]
pub fn gamma_lut(gamma: f32, intensity: f32) -> [u8; 256] {
    let b = BrightnessSettings {
        gamma,
        intensity,
        map_overbright_bits: DEFAULT_MAP_OVERBRIGHT_BITS,
    }
    .clamped();
    let mut lut = [0_u8; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let j = ((i as f32) * b.intensity).min(255.0);
        let g = if (b.gamma - 1.0).abs() < 1e-6 {
            j
        } else {
            255.0 * (j / 255.0).powf(1.0 / b.gamma) + 0.5
        };
        *slot = g.clamp(0.0, 255.0) as u8;
    }
    lut
}

/// Snapshot of the renderer cvars, mirrored from [`CvarStore`] each frame.
#[derive(Resource, Debug, Clone, PartialEq, Reflect)]
#[reflect(Resource)]
pub struct RenderCvarState {
    /// `r_picmip` / `r_textureMode` / anisotropy.
    pub texture: TextureQuality,
    /// `r_gamma` / `r_intensity` / `r_mapOverBrightBits`.
    pub brightness: BrightnessSettings,
    /// `r_fastsky`: draw a flat sky colour instead of the skybox / clouds.
    pub fast_sky: bool,
    /// `cg_skybox`: render sky portals (`CS_SKYBOXORG`).
    pub sky_portal: bool,
    /// `r_drawfoliage`: foliage height scale (`0` disables foliage; clamped to `0..=2`).
    pub draw_foliage: f32,
    /// `r_flares`: BSP flare surfaces.
    pub flares: bool,
    /// `r_flareFade`: fade rate (per second).
    pub flare_fade: f32,
    /// `r_flareSize`: flare size in 640-wide virtual pixels.
    pub flare_size: f32,
    /// `cg_coronas`: `0` off, `1` on (traced within `cg_coronafardist`), `2` trace everything.
    pub coronas: i32,
    /// `cg_coronafardist`: corona trace distance.
    pub corona_far_dist: f32,
}

impl Default for RenderCvarState {
    fn default() -> Self {
        Self {
            texture: TextureQuality::default(),
            brightness: BrightnessSettings::default(),
            fast_sky: false,
            sky_portal: true,
            draw_foliage: 1.0,
            flares: true,
            flare_fade: 7.0,
            flare_size: 40.0,
            coronas: 1,
            corona_far_dist: 1536.0,
        }
    }
}

impl RenderCvarState {
    /// Reads every renderer cvar from `reg`, keeping defaults for missing / malformed values.
    #[must_use]
    pub fn from_registry(reg: &CvarRegistry) -> Self {
        let d = Self::default();
        let f = |name: &str, default: f32| {
            reg.get_str(name)
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(default)
        };
        let i = |name: &str, default: i32| {
            reg.get_str(name)
                .and_then(|v| {
                    let v = v.trim();
                    v.parse::<i32>()
                        .ok()
                        .or_else(|| v.parse::<f32>().ok().map(|f| f as i32))
                })
                .unwrap_or(default)
        };
        let anisotropic = i("r_ext_texture_filter_anisotropic", 1) != 0;
        let max_aniso = i("r_ext_max_anisotropy", 8).clamp(1, i32::from(MAX_ANISOTROPY)) as u16;
        Self {
            texture: TextureQuality {
                picmip: i("r_picmip", 0).clamp(0, 3) as u32,
                filter: reg
                    .get_str("r_textureMode")
                    .and_then(TextureFilterMode::parse)
                    .unwrap_or(d.texture.filter),
                anisotropy: if anisotropic { max_aniso } else { 1 },
            },
            brightness: BrightnessSettings {
                gamma: f("r_gamma", DEFAULT_GAMMA),
                intensity: f("r_intensity", 1.0),
                map_overbright_bits: i("r_mapOverBrightBits", DEFAULT_MAP_OVERBRIGHT_BITS),
            }
            .clamped(),
            fast_sky: i("r_fastsky", 0) != 0,
            sky_portal: i("cg_skybox", 1) != 0,
            draw_foliage: f("r_drawfoliage", 1.0).clamp(0.0, 2.0),
            flares: i("r_flares", 1) != 0,
            flare_fade: f("r_flareFade", 7.0).max(0.1),
            flare_size: f("r_flareSize", 40.0).max(0.0),
            coronas: i("cg_coronas", 1).clamp(0, 2),
            corona_far_dist: f("cg_coronafardist", 1536.0).max(0.0),
        }
    }
}

/// Registers [`RENDER_CVAR_DEFAULTS`] into `reg` (archived; existing values are kept).
pub fn register_render_cvars(reg: &mut CvarRegistry) {
    for (name, default) in RENDER_CVAR_DEFAULTS {
        if let Err(err) = reg.register(name, default, CvarFlags::ARCHIVE) {
            tracing::warn!(cvar = name, error = %err, "failed to register renderer cvar");
        }
    }
}

/// Startup system registering renderer cvar defaults into [`CvarStore`] (if present).
pub fn register_render_cvars_system(cvars: Option<ResMut<CvarStore>>) {
    if let Some(mut cvars) = cvars {
        register_render_cvars(&mut cvars.0);
    }
}

/// Mirrors renderer cvars from [`CvarStore`] into [`RenderCvarState`] (only touching the
/// resource when a value actually changed, so change detection drives the consumers).
pub fn sync_render_cvars_system(
    cvars: Option<Res<CvarStore>>,
    mut state: ResMut<RenderCvarState>,
    mut initialized: Local<bool>,
) {
    let Some(cvars) = cvars else {
        return;
    };
    if *initialized && !cvars.is_changed() {
        return;
    }
    *initialized = true;
    let next = RenderCvarState::from_registry(&cvars.0);
    if *state != next {
        *state = next;
    }
}

/// Propagates `r_mapOverBrightBits` into [`super::RenderSettings::lightmap_overbright`]
/// (latched: lightmaps are decoded with it at the next map load). Live gamma / intensity
/// grading is applied to cameras by [`super::presets::apply_render_settings_system`].
pub fn apply_brightness_system(
    state: Res<RenderCvarState>,
    mut settings: ResMut<super::RenderSettings>,
) {
    if !state.is_changed() {
        return;
    }
    let overbright = state.brightness.lightmap_overbright();
    if (settings.lightmap_overbright - overbright).abs() > 1e-4 {
        // Latched: lightmaps are decoded with this scale on the next map load.
        settings.lightmap_overbright = overbright;
    }
}

/// Applies live `r_textureMode` / anisotropy changes to cached textures; `r_picmip` stays
/// latched until the next map load (see [`super::bsp_loader::TextureCache::set_quality`]).
pub fn apply_texture_filter_system(
    state: Res<RenderCvarState>,
    mut cache: ResMut<super::bsp_loader::TextureCache>,
    mut images: ResMut<Assets<Image>>,
) {
    if !state.is_changed() {
        return;
    }
    let quality = TextureQuality {
        picmip: cache.quality().picmip,
        ..state.texture
    };
    if quality != cache.quality() {
        cache.set_quality(quality, &mut images);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checker(w: u32, h: u32) -> RgbaImage {
        RgbaImage::from_fn(w, h, |x, y| {
            if (x + y) % 2 == 0 {
                image::Rgba([255, 255, 255, 255])
            } else {
                image::Rgba([0, 0, 0, 255])
            }
        })
    }

    #[test]
    fn mip_chain_reaches_1x1_and_averages() {
        assert_eq!(mip_level_count(256, 256), 9);
        assert_eq!(mip_level_count(256, 64), 9);
        assert_eq!(mip_level_count(1, 1), 1);
        assert_eq!(mip_level_count(3, 1), 2);

        let chain = generate_mip_chain(&checker(8, 4));
        let dims: Vec<(u32, u32)> = chain.iter().map(RgbaImage::dimensions).collect();
        assert_eq!(dims, vec![(8, 4), (4, 2), (2, 1), (1, 1)]);
        // A 1-pixel checkerboard averages to mid grey: no aliasing shimmer at a distance.
        let p = chain[1].get_pixel(0, 0).0;
        assert!((126..=129).contains(&p[0]), "{p:?}");
    }

    #[test]
    fn world_textures_get_a_mip_chain() {
        // Acceptance (#64): distant floor textures no longer shimmer -> mip count above 1.
        let img = build_texture_image(&checker(256, 256), TextureFormat::Rgba8UnormSrgb, true);
        assert_eq!(img.texture_descriptor.mip_level_count, 9);
        let expected: usize = (0..9).map(|l| (256_usize >> l).pow(2) * 4).sum();
        assert_eq!(img.data.as_ref().map(Vec::len), Some(expected));

        let flat = build_texture_image(&checker(64, 64), TextureFormat::Rgba8UnormSrgb, false);
        assert_eq!(flat.texture_descriptor.mip_level_count, 1);
        assert_eq!(flat.data.as_ref().map(Vec::len), Some(64 * 64 * 4));
    }

    #[test]
    fn picmip_2_quarters_dimensions_except_nopicmip() {
        let quality = TextureQuality {
            picmip: 2,
            ..TextureQuality::default()
        };
        let normal = TextureLoadFlags::default();
        let nopicmip = TextureLoadFlags {
            allow_picmip: false,
            mipmaps: true,
        };
        assert_eq!(normal.picmip_levels(&quality), 2);
        assert_eq!(nopicmip.picmip_levels(&quality), 0);

        let src = checker(256, 128);
        let scaled = apply_picmip(src.clone(), normal.picmip_levels(&quality));
        assert_eq!(scaled.dimensions(), (64, 32));
        assert_eq!(picmip_extent(256, 128, 2), (64, 32));
        let kept = apply_picmip(src, nopicmip.picmip_levels(&quality));
        assert_eq!(kept.dimensions(), (256, 128));
        // Never below 1 pixel.
        assert_eq!(picmip_extent(2, 1, 3), (1, 1));
    }

    #[test]
    fn shader_flags_map_to_load_flags() {
        let mut lib = etgold_shader::ShaderLibrary::default();
        lib.add_script(
            "models/foliage/grass\n{\n nopicmip\n {\n  map a.tga\n }\n}\n\
             gfx/hud/x\n{\n nomipmaps\n {\n  map b.tga\n }\n}\n\
             textures/x/y\n{\n {\n  map c.tga\n }\n}\n",
        );
        let grass = TextureLoadFlags::for_shader(&lib.get_or_default("models/foliage/grass"));
        assert!(!grass.allow_picmip && grass.mipmaps);
        let hud = TextureLoadFlags::for_shader(&lib.get_or_default("gfx/hud/x"));
        assert!(!hud.allow_picmip && !hud.mipmaps);
        let wall = TextureLoadFlags::for_shader(&lib.get_or_default("textures/x/y"));
        assert_eq!(wall, TextureLoadFlags::default());
    }

    #[test]
    fn texture_mode_and_anisotropy_select_valid_samplers() {
        assert_eq!(
            TextureFilterMode::parse("gl_linear_mipmap_nearest"),
            Some(TextureFilterMode::LinearMipmapNearest)
        );
        assert_eq!(TextureFilterMode::parse("bogus"), None);

        let q = TextureQuality {
            anisotropy: 12,
            ..TextureQuality::default()
        };
        assert_eq!(q.effective_anisotropy(true), 8);
        assert_eq!(q.effective_anisotropy(false), 1);
        let desc = q.sampler_descriptor("t", false, true);
        assert_eq!(desc.anisotropy_clamp, 8);
        assert_eq!(desc.mipmap_filter, ImageFilterMode::Linear);

        // Nearest filtering must never request anisotropy (wgpu validation).
        let nearest = TextureQuality {
            filter: TextureFilterMode::NearestMipmapNearest,
            anisotropy: 16,
            ..TextureQuality::default()
        };
        assert_eq!(
            nearest.sampler_descriptor("t", true, true).anisotropy_clamp,
            1
        );
        assert_eq!(
            TextureQuality {
                anisotropy: 16,
                ..TextureQuality::default()
            }
            .effective_anisotropy(true),
            16
        );
    }

    #[test]
    fn gamma_lut_and_overbright_bits() {
        let identity = gamma_lut(1.0, 1.0);
        assert!(
            identity
                .iter()
                .enumerate()
                .all(|(i, &v)| usize::from(v) == i)
        );
        let bright = gamma_lut(1.5, 1.0);
        assert!(bright[128] > 128 && bright[0] == 0 && bright[255] == 255);
        let intense = gamma_lut(1.0, 2.0);
        assert_eq!(intense[100], 200);
        assert_eq!(intense[200], 255);

        assert!((lightmap_overbright_from_bits(2) - DEFAULT_LIGHTMAP_OVERBRIGHT).abs() < 1e-6);
        assert!(
            (lightmap_overbright_from_bits(3) - 2.0 * DEFAULT_LIGHTMAP_OVERBRIGHT).abs() < 1e-6
        );
        assert!(
            (lightmap_overbright_from_bits(0) - 0.25 * DEFAULT_LIGHTMAP_OVERBRIGHT).abs() < 1e-6
        );
        assert_eq!(
            lightmap_overbright_from_bits(9),
            lightmap_overbright_from_bits(4)
        );

        let b = BrightnessSettings {
            gamma: 2.0,
            intensity: 2.0,
            ..BrightnessSettings::default()
        };
        let grading = b.color_grading();
        // Bevy applies `pow(x, 1 / section.gamma)`: r_gamma 2 must brighten (x^0.5).
        assert!((grading.midtones.gamma - 2.0).abs() < 1e-6);
        assert!((grading.shadows.gamma - 2.0).abs() < 1e-6);
        assert!((grading.global.exposure - 1.0).abs() < 1e-6);
        assert!(!b.is_neutral_grading());
        // Stock ET:Legacy gamma 1.3 is not neutral; gamma 1.0 is.
        assert!(!BrightnessSettings::default().is_neutral_grading());
        assert!(
            BrightnessSettings {
                gamma: 1.0,
                ..BrightnessSettings::default()
            }
            .is_neutral_grading()
        );
        assert!((DEFAULT_LIGHTMAP_OVERBRIGHT - 4.0).abs() < 1e-6);
    }

    #[test]
    fn cvar_state_reads_registry_with_defaults() {
        let mut reg = CvarRegistry::new();
        register_render_cvars(&mut reg);
        assert_eq!(
            RenderCvarState::from_registry(&reg),
            RenderCvarState::default()
        );

        reg.set("r_picmip", "2").expect("set");
        reg.set("r_gamma", "1.6").expect("set");
        reg.set("r_textureMode", "GL_LINEAR_MIPMAP_NEAREST")
            .expect("set");
        reg.set("r_ext_texture_filter_anisotropic", "0")
            .expect("set");
        reg.set("r_fastsky", "1").expect("set");
        reg.set("r_drawfoliage", "5").expect("set");
        let s = RenderCvarState::from_registry(&reg);
        assert_eq!(s.texture.picmip, 2);
        assert!((s.brightness.gamma - 1.6).abs() < 1e-6);
        assert_eq!(s.texture.filter, TextureFilterMode::LinearMipmapNearest);
        assert_eq!(s.texture.anisotropy, 1);
        assert!(s.fast_sky);
        assert_eq!(s.draw_foliage, 2.0);
    }
}
