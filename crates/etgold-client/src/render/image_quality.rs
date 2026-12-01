//! Texture image quality and brightness (#64): CPU mip chains (ET:Legacy `R_MipMap`),
//! `r_picmip` downscaling that honours `nopicmip`/`nomipmaps`, `r_textureMode` filtering,
//! anisotropy, and the `r_gamma` / `r_intensity` / `r_mapOverBrightBits` brightness pipeline.
//!
//! Cvars live in [`crate::ui::CvarStore`]; [`register_render_cvars_system`] registers their
//! defaults at startup and [`sync_render_cvars_system`] mirrors them into the
//! [`RenderCvarState`] resource consumed by the renderer. `r_picmip`, `r_textureMode`,
//! anisotropy and `r_mapOverBrightBits` are latched (applied at the next map load, like ET's
//! `CVAR_LATCH`), except that filter/anisotropy changes also retune already-loaded textures.
//! `r_gamma` / `r_intensity` apply live through a camera [`ColorGrading`], which works in
//! windowed mode (ET:Legacy's shader-based gamma): HDR presets grade in Bevy's tonemapping post
//! pass, SDR presets (Classic) grade in-shader so they keep the no-post-pass fast path (#208).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::render::view::{ColorGrading, ColorGradingGlobal, ColorGradingSection};
use bevy::tasks::{AsyncComputeTaskPool, Task};
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_shader::ShaderDef;
use image::RgbaImage;

use super::coords::bevy_to_et_pos;
use super::lighting::DEFAULT_LIGHTMAP_OVERBRIGHT;
use super::presets::{RenderSettings, VisualPreset};
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::ui::CvarStore;

/// Stock `r_mapOverBrightBits` default.
pub const DEFAULT_MAP_OVERBRIGHT_BITS: i32 = 2;

/// ET:Legacy renderer1's stock `r_gamma` (`tr_cvars.c`: `"1.3"`). The reference client applies
/// it through its gamma program even in windowed mode, so matching it is part of the stock look.
pub const DEFAULT_GAMMA: f32 = 1.3;
/// Highest supported anisotropy clamp (`r_ext_max_anisotropy`).
pub const MAX_ANISOTROPY: u16 = 16;
/// Maximum accepted texture dimension (width or height) for decoded/uploaded textures (#360).
pub const MAX_TEXTURE_DIM: u32 = 4096;
/// Default `r_textureStreaming` value (`ET Gold` enables distance-based HD mip streaming, `#18`).
pub const DEFAULT_TEXTURE_STREAMING: bool = true;
/// Default `r_textureVramBudgetMb` value (`0` = auto-tuned from detected `HardwareTier`, `#18`).
pub const DEFAULT_TEXTURE_VRAM_BUDGET_MB: u32 = 0;
/// Minimum explicit manual VRAM budget (MiB) for `r_textureVramBudgetMb` (`#18`).
pub const MIN_TEXTURE_VRAM_BUDGET_MB: u32 = 64;
/// Maximum explicit manual VRAM budget (MiB) for `r_textureVramBudgetMb` (`#18`).
pub const MAX_TEXTURE_VRAM_BUDGET_MB: u32 = 4096;
/// Selectable VRAM budget presets exposed in **Options → SYSTEM → Graphics** (`0` = Auto, `#18`).
pub const TEXTURE_VRAM_BUDGET_OPTIONS_MB: &[u32] = &[0, 256, 512, 1024, 2048];
/// Maximum compressed `.dds` payload size accepted from untrusted packs (`64 MiB`).
const MAX_COMPRESSED_DDS_BYTES: usize = 64 * 1024 * 1024;
/// Maximum HD texture mip promotions started per frame (`#18`).
pub const STREAMING_MAX_PROMOTIONS_PER_FRAME: usize = 2;
/// Maximum HD texture mip demotions executed per frame (`#18`).
pub const STREAMING_MAX_DEMOTIONS_PER_FRAME: usize = 4;
/// Maximum concurrent background mip-streaming decode tasks (`#18`).
pub const STREAMING_MAX_IN_FLIGHT_DECODES: usize = 4;
/// Smooth `lod_min_clamp` transition rate in mip levels per second (~0.17s per mip step, `#18`).
pub const STREAMING_LOD_FADE_SPEED: f32 = 6.0;
/// Minimum seconds between opposite streaming transitions on one texture (zero-thrash hysteresis).
pub const STREAMING_COOLDOWN_SECS: f32 = 0.75;
/// CPU memory cap for compact reduced mip tails kept for instant zero-I/O demotions (64 MiB).
pub const STREAMING_COLD_TAIL_BUDGET_BYTES: usize = 64 * 1024 * 1024;

/// Renderer cvars registered by [`register_render_cvars_system`] (`name`, default), archived.
///
/// Names in [`LATCHED_RENDER_CVARS`] are additionally [`CvarFlags::LATCH`]: console changes
/// stay pending until `vid_restart` applies them (then [`super::apply_latched_render_cvars`]
/// rebuilds textures / lightmaps).
pub const RENDER_CVAR_DEFAULTS: &[(&str, &str)] = &[
    // #64 image quality & brightness
    ("r_picmip", "0"),
    ("r_textureMode", "GL_LINEAR_MIPMAP_LINEAR"),
    ("r_ext_texture_filter_anisotropic", "1"),
    ("r_ext_max_anisotropy", "8"),
    ("r_gamma", "1.3"),
    ("r_intensity", "1"),
    ("r_mapOverBrightBits", "2"),
    ("r_overBrightBits", "0"),
    // #18 distance-based HD texture LOD / mip streaming & VRAM budget
    ("r_textureStreaming", "1"),
    ("r_textureVramBudgetMb", "0"),
    // #286 dynamic lights (`R_AddLightToScene` drops every dlight at `0`)
    ("r_dynamiclight", "1"),
    // #279 BSP brush fog volumes (`RB_FogPass` is skipped at `0`)
    ("r_wolffog", "1"),
    // #38 / #66 sky, foliage, flares & coronas
    ("r_fastsky", "0"),
    ("cg_skybox", "1"),
    ("r_drawfoliage", "1"),
    ("r_flares", "1"),
    ("r_flareFade", "7"),
    ("r_flareSize", "40"),
    ("cg_coronas", "1"),
    ("cg_coronafardist", "1536"),
    // #81 / #213 `.md3` / `.mdm` level of detail
    ("r_lodbias", "0"),
    ("r_lodscale", "5"),
    // #27 "ERROR" marker on models that fail to load
    ("r_showMissingModels", "1"),
];

/// [`RENDER_CVAR_DEFAULTS`] entries registered with [`CvarFlags::LATCH`] (`vid_restart`).
pub const LATCHED_RENDER_CVARS: &[&str] = &[
    "r_picmip",
    "r_mapOverBrightBits",
    "r_overBrightBits",
    "r_textureMode",
    "r_ext_max_anisotropy",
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
    ///
    /// Descriptors are canonical (no per-texture label, #204): every texture with the same
    /// address mode / mip presence / quality yields an identical descriptor, so the backend's
    /// sampler cache (wgpu-hal Vulkan / DX12) shares one sampler object between them instead of
    /// approaching `maxSamplerAllocationCount` across a multi-map campaign.
    #[must_use]
    pub fn sampler_descriptor(&self, clamped: bool, has_mips: bool) -> ImageSamplerDescriptor {
        self.sampler_descriptor_with_lod_min(clamped, has_mips, 0.0)
    }

    /// Canonical sampler descriptor with a quantized `lod_min_clamp` for smooth mip-streaming
    /// transitions (#18, #204).
    #[must_use]
    pub fn sampler_descriptor_with_lod_min(
        &self,
        clamped: bool,
        has_mips: bool,
        lod_min_clamp: f32,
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
        let allow_mips = has_mips && self.filter.uses_mipmaps();
        ImageSamplerDescriptor {
            label: None,
            address_mode_u: address,
            address_mode_v: address,
            address_mode_w: address,
            mag_filter: mag,
            min_filter: min,
            mipmap_filter,
            lod_min_clamp: if allow_mips {
                quantize_lod_clamp(lod_min_clamp)
            } else {
                0.0
            },
            lod_max_clamp: if allow_mips { 32.0 } else { 0.0 },
            anisotropy_clamp: self.effective_anisotropy(has_mips),
            ..Default::default()
        }
    }

    /// Re-applies filtering/anisotropy to an already-created image, keeping its address mode.
    ///
    /// Returns `false` when the image's pixels already moved to the GPU
    /// (`RenderAssetUsages::RENDER_WORLD`, #204): such an image cannot be re-extracted with a
    /// new sampler and must be decoded again instead.
    pub fn retune_image_sampler(&self, image: &mut Image) -> bool {
        if image.data.is_none() {
            return false;
        }
        let has_mips = image.texture_descriptor.mip_level_count > 1;
        let (clamped, lod_min) = match &image.sampler {
            ImageSampler::Descriptor(desc) => (
                desc.address_mode_u == ImageAddressMode::ClampToEdge,
                desc.lod_min_clamp,
            ),
            ImageSampler::Default => (false, 0.0),
        };
        image.sampler = ImageSampler::Descriptor(
            self.sampler_descriptor_with_lod_min(clamped, has_mips, lod_min),
        );
        true
    }
}

/// Quantizes `lod_min_clamp` to 0.25-mip increments in `[0.0, 4.0]` so smooth mip-streaming fades
/// share a tiny canonical set of GPU sampler descriptors (#18, #204).
#[must_use]
pub fn quantize_lod_clamp(lod: f32) -> f32 {
    if !lod.is_finite() || lod <= 0.0 {
        return 0.0;
    }
    ((lod.clamp(0.0, 4.0) * 4.0).round() * 0.25).clamp(0.0, 4.0)
}

/// Mipmap generation filter quality (#18).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Reflect)]
pub enum MipFilterMode {
    /// Stock ET:Legacy `R_MipMap` 2×2 sRGB-byte box filter (preserved for `VisualPreset::Classic`).
    ClassicBox,
    /// Linear-light separable 4-tap Mitchell-Netravali pre-filtered downsampler with
    /// alpha-weighted premultiplication (#18).
    #[default]
    LinearHighQuality,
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

/// Downsamples an RGBA8 slice `(w × h)` by 2× into `dst` (sized `nw * nh * 4`) using ET:Legacy's
/// `R_MipMap` 2×2 box filter.
fn downsample_half_slice(src: &[u8], w: usize, h: usize, dst: &mut [u8]) {
    let nw = (w / 2).max(1);
    let nh = (h / 2).max(1);
    let stride = w * 4;
    if w >= 2 && h >= 2 {
        for y in 0..nh {
            let row0 = (y * 2) * stride;
            let row1 = row0 + stride;
            let dst_row = y * nw * 4;
            for x in 0..nw {
                let i00 = row0 + x * 8;
                let i01 = i00 + 4;
                let i10 = row1 + x * 8;
                let i11 = i10 + 4;
                let d = dst_row + x * 4;
                dst[d] = ((u32::from(src[i00])
                    + u32::from(src[i01])
                    + u32::from(src[i10])
                    + u32::from(src[i11])
                    + 2)
                    >> 2) as u8;
                dst[d + 1] = ((u32::from(src[i00 + 1])
                    + u32::from(src[i01 + 1])
                    + u32::from(src[i10 + 1])
                    + u32::from(src[i11 + 1])
                    + 2)
                    >> 2) as u8;
                dst[d + 2] = ((u32::from(src[i00 + 2])
                    + u32::from(src[i01 + 2])
                    + u32::from(src[i10 + 2])
                    + u32::from(src[i11 + 2])
                    + 2)
                    >> 2) as u8;
                dst[d + 3] = ((u32::from(src[i00 + 3])
                    + u32::from(src[i01 + 3])
                    + u32::from(src[i10 + 3])
                    + u32::from(src[i11 + 3])
                    + 2)
                    >> 2) as u8;
            }
        }
    } else {
        let max_x = w.saturating_sub(1);
        let max_y = h.saturating_sub(1);
        for y in 0..nh {
            let y0 = (y * 2).min(max_y) * stride;
            let y1 = (y * 2 + 1).min(max_y) * stride;
            let dst_row = y * nw * 4;
            for x in 0..nw {
                let x0 = (x * 2).min(max_x) * 4;
                let x1 = (x * 2 + 1).min(max_x) * 4;
                let i00 = y0 + x0;
                let i01 = y0 + x1;
                let i10 = y1 + x0;
                let i11 = y1 + x1;
                let d = dst_row + x * 4;
                for c in 0..4 {
                    dst[d + c] = ((u32::from(src[i00 + c])
                        + u32::from(src[i01 + c])
                        + u32::from(src[i10 + c])
                        + u32::from(src[i11 + c])
                        + 2)
                        >> 2) as u8;
                }
            }
        }
    }
}

/// ET:Legacy `R_MipMap`: halves an RGBA8 image with a 2×2 box filter (1-wide images average
/// pairs along their long axis).
#[must_use]
pub fn downsample_half(src: &RgbaImage) -> RgbaImage {
    let (w, h) = src.dimensions();
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = vec![0_u8; (nw as usize) * (nh as usize) * 4];
    downsample_half_slice(src.as_raw(), w as usize, h as usize, &mut out);
    RgbaImage::from_raw(nw, nh, out).expect("exact RGBA8 mip buffer length")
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

/// Downsamples a 1-channel `R8Unorm` slice `(w × h)` by 2× into `dst` (sized `nw * nh`) using a
/// 2×2 box filter.
fn downsample_half_slice_r8(src: &[u8], w: usize, h: usize, dst: &mut [u8]) {
    let nw = (w / 2).max(1);
    let nh = (h / 2).max(1);
    if w >= 2 && h >= 2 {
        for y in 0..nh {
            let row0 = (y * 2) * w;
            let row1 = row0 + w;
            let dst_row = y * nw;
            for x in 0..nw {
                let i00 = row0 + x * 2;
                let i01 = i00 + 1;
                let i10 = row1 + x * 2;
                let i11 = i10 + 1;
                dst[dst_row + x] = ((u32::from(src[i00])
                    + u32::from(src[i01])
                    + u32::from(src[i10])
                    + u32::from(src[i11])
                    + 2)
                    >> 2) as u8;
            }
        }
    } else {
        let max_x = w.saturating_sub(1);
        let max_y = h.saturating_sub(1);
        for y in 0..nh {
            let y0 = (y * 2).min(max_y) * w;
            let y1 = (y * 2 + 1).min(max_y) * w;
            let dst_row = y * nw;
            for x in 0..nw {
                let x0 = (x * 2).min(max_x);
                let x1 = (x * 2 + 1).min(max_x);
                dst[dst_row + x] = ((u32::from(src[y0 + x0])
                    + u32::from(src[y0 + x1])
                    + u32::from(src[y1 + x0])
                    + u32::from(src[y1 + x1])
                    + 2)
                    >> 2) as u8;
            }
        }
    }
}

const fn format_bytes_per_pixel(format: TextureFormat) -> usize {
    match format {
        TextureFormat::R8Unorm => 1,
        _ => 4,
    }
}

fn fallback_1x1_image(format: TextureFormat, bpp: usize) -> Image {
    Image::new(
        Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        vec![255_u8; bpp],
        format,
        RenderAssetUsages::default(),
    )
}

pub(crate) fn mip_chain_total_bytes_bpp(width: u32, height: u32, bpp: usize) -> usize {
    let (mut w, mut h) = (width as usize, height as usize);
    if w == 0 || h == 0 || bpp == 0 {
        return 0;
    }
    let mut total = 0usize;
    loop {
        let level_bytes = w.saturating_mul(h).saturating_mul(bpp);
        total = total.saturating_add(level_bytes);
        if w <= 1 && h <= 1 {
            break;
        }
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    total
}

pub(crate) fn mip_chain_total_bytes(width: u32, height: u32) -> usize {
    mip_chain_total_bytes_bpp(width, height, 4)
}

/// Fast 256-entry IEC 61966-2-1 sRGB `u8` -> linear `f32` lookup table (#18).
static SRGB_TO_LINEAR_LUT: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let c = i as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    })
});

/// Fast 4096-entry linear `[0.0, 1.0]` -> sRGB `u8` lookup table (sub-0.5-LSB accuracy, #18).
static LINEAR_TO_SRGB_LUT: LazyLock<[u8; 4096]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let lin = i as f32 / 4095.0;
        let srgb = if lin <= 0.003_130_8 {
            lin * 12.92
        } else {
            1.055 * lin.powf(1.0 / 2.4) - 0.055
        };
        (srgb * 255.0).round().clamp(0.0, 255.0) as u8
    })
});

/// Decodes an sRGB channel byte to linear light via [`SRGB_TO_LINEAR_LUT`].
#[inline]
#[must_use]
pub fn srgb_u8_to_linear(v: u8) -> f32 {
    SRGB_TO_LINEAR_LUT[usize::from(v)]
}

/// Encodes a linear-light `[0.0, 1.0]` value to sRGB `u8` via [`LINEAR_TO_SRGB_LUT`].
#[inline]
#[must_use]
pub fn linear_to_srgb_u8(v: f32) -> u8 {
    if !v.is_finite() || v <= 0.0 {
        return 0;
    }
    if v >= 1.0 {
        return 255;
    }
    let idx = (v * 4095.0).round() as usize;
    LINEAR_TO_SRGB_LUT[idx.min(4095)]
}

/// Normalized positive-weight 4-tap Mitchell-Netravali (`B = 1/3, C = 1/3`) 2× downsampling
/// kernel evaluated at offsets `{-1.5, -0.5, +0.5, +1.5}` (`t = 0.75, 0.25`). Strictly positive
/// weights guarantee zero ringing overshoot and safe alpha-weighted premultiplication (#18).
const HQ_MIP_W_INNER: f32 = 0.376_672_24;
const HQ_MIP_W_OUTER: f32 = 0.123_327_76;
/// Floor on the per-texel RGB weight in the alpha-weighted HQ mip filter, so fully transparent
/// neighbourhoods still average their stored colour rather than collapsing to black.
const HQ_MIP_MIN_RGB_WEIGHT: f32 = 1.0 / 65_536.0;

/// Applies the 4-tap Mitchell-Netravali weights across five accumulator channels.
#[inline]
fn hq_mip_tap(p0: [f32; 5], p1: [f32; 5], p2: [f32; 5], p3: [f32; 5]) -> [f32; 5] {
    std::array::from_fn(|c| {
        p0[c] * HQ_MIP_W_OUTER
            + p1[c] * HQ_MIP_W_INNER
            + p2[c] * HQ_MIP_W_INNER
            + p3[c] * HQ_MIP_W_OUTER
    })
}

#[inline]
fn sample_axis_index(coord: isize, len: usize, clamped: bool) -> usize {
    if len <= 1 {
        return 0;
    }
    if clamped {
        coord.clamp(0, (len - 1) as isize) as usize
    } else {
        coord.rem_euclid(len as isize) as usize
    }
}

/// Downsamples an `Rgba8UnormSrgb` slice `(w × h)` by 2× into `dst` (sized `nw * nh * 4`) in
/// linear light using a separable 4-tap Mitchell-Netravali pre-filtered kernel with wrap/clamp
/// awareness and alpha-weighted premultiplication so cutout foliage never gets dark halo fringes
/// (#18).
fn downsample_half_srgb_linear_hq(src: &[u8], w: usize, h: usize, clamped: bool, dst: &mut [u8]) {
    let nw = (w / 2).max(1);
    let nh = (h / 2).max(1);
    if w == 0 || h == 0 || src.len() < w * h * 4 || dst.len() < nw * nh * 4 {
        return;
    }
    let srgb_lut = &*SRGB_TO_LINEAR_LUT;
    let lin_lut = &*LINEAR_TO_SRGB_LUT;
    let stride = w * 4;

    // Channels: premultiplied linear RGB, true alpha, and the RGB weight. The RGB weight has a
    // tiny floor so regions whose alpha is uniformly zero (opaque shaders whose TGA alpha channel
    // was left blank, e.g. `logs_sd/ring`) fall back to an unweighted average instead of going
    // black from mip 1 down; next to any real coverage the floor is negligible, so cutout edges
    // keep their halo-free colour.
    let read_premul = |row_off: usize, x: usize| -> [f32; 5] {
        let i = row_off + x * 4;
        let a = f32::from(src[i + 3]) * (1.0 / 255.0);
        let wgt = a.max(HQ_MIP_MIN_RGB_WEIGHT);
        [
            srgb_lut[usize::from(src[i])] * wgt,
            srgb_lut[usize::from(src[i + 1])] * wgt,
            srgb_lut[usize::from(src[i + 2])] * wgt,
            a,
            wgt,
        ]
    };

    let horiz_pass = |sy: usize, out_row: &mut [[f32; 5]]| {
        let row_off = sy * stride;
        if w == 1 {
            out_row[0] = read_premul(row_off, 0);
            return;
        }
        for (dx, slot) in out_row.iter_mut().enumerate().take(nw) {
            let base = (dx * 2) as isize;
            let (x0, x1, x2, x3) = if dx > 0 && dx * 2 + 2 < w {
                (dx * 2 - 1, dx * 2, dx * 2 + 1, dx * 2 + 2)
            } else {
                (
                    sample_axis_index(base - 1, w, clamped),
                    sample_axis_index(base, w, clamped),
                    sample_axis_index(base + 1, w, clamped),
                    sample_axis_index(base + 2, w, clamped),
                )
            };
            *slot = hq_mip_tap(
                read_premul(row_off, x0),
                read_premul(row_off, x1),
                read_premul(row_off, x2),
                read_premul(row_off, x3),
            );
        }
    };

    let encode_pixel = |acc: [f32; 5], out: &mut [u8]| {
        let a = acc[3].clamp(0.0, 1.0);
        let wgt = acc[4];
        if wgt > 0.0 {
            let inv_w = 1.0 / wgt;
            let encode = |c: f32| -> u8 {
                let lin = (c * inv_w).clamp(0.0, 1.0);
                lin_lut[((lin * 4095.0).round() as usize).min(4095)]
            };
            out[0] = encode(acc[0]);
            out[1] = encode(acc[1]);
            out[2] = encode(acc[2]);
        } else {
            out[0] = 0;
            out[1] = 0;
            out[2] = 0;
        }
        out[3] = (a * 255.0).round().clamp(0.0, 255.0) as u8;
    };

    if h == 1 {
        let mut row0 = vec![[0.0_f32; 5]; nw];
        horiz_pass(0, &mut row0);
        for (dx, &acc) in row0.iter().enumerate() {
            encode_pixel(acc, &mut dst[dx * 4..dx * 4 + 4]);
        }
        return;
    }

    // 4-row sliding cache (<= 128 KiB even for 4K textures) keeps memory bounded and cache-hot.
    let mut rows = [
        vec![[0.0_f32; 5]; nw],
        vec![[0.0_f32; 5]; nw],
        vec![[0.0_f32; 5]; nw],
        vec![[0.0_f32; 5]; nw],
    ];
    let mut tags = [usize::MAX; 4];
    let mut row0_cache: Option<Vec<[f32; 5]>> = None;

    for dy in 0..nh {
        let base = (dy * 2) as isize;
        let want = [
            sample_axis_index(base - 1, h, clamped),
            sample_axis_index(base, h, clamped),
            sample_axis_index(base + 1, h, clamped),
            sample_axis_index(base + 2, h, clamped),
        ];
        if tags[2] == want[0] && tags[3] == want[1] {
            rows.swap(0, 2);
            rows.swap(1, 3);
            tags.swap(0, 2);
            tags.swap(1, 3);
        }
        for s in 0..4 {
            let sy = want[s];
            if tags[s] != sy {
                if sy == 0 {
                    if let Some(ref cached) = row0_cache {
                        rows[s].copy_from_slice(cached);
                    } else {
                        horiz_pass(0, &mut rows[s]);
                        row0_cache = Some(rows[s].clone());
                    }
                } else {
                    horiz_pass(sy, &mut rows[s]);
                }
                tags[s] = sy;
            }
        }
        let dst_row = dy * nw * 4;
        for dx in 0..nw {
            let acc = hq_mip_tap(rows[0][dx], rows[1][dx], rows[2][dx], rows[3][dx]);
            let d = dst_row + dx * 4;
            encode_pixel(acc, &mut dst[d..d + 4]);
        }
    }
}

/// Downsamples an sRGB `RgbaImage` by 2× in linear light using the 4-tap alpha-weighted
/// Mitchell-Netravali filter (#18).
#[must_use]
pub fn downsample_half_linear_srgb(src: &RgbaImage, clamped: bool) -> RgbaImage {
    let (w, h) = src.dimensions();
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = vec![0_u8; (nw as usize) * (nh as usize) * 4];
    downsample_half_srgb_linear_hq(src.as_raw(), w as usize, h as usize, clamped, &mut out);
    RgbaImage::from_raw(nw, nh, out).expect("exact RGBA8 mip buffer length")
}

/// Returns `(all_transparent, all_black)` for the 1-pixel outer perimeter of an RGBA8 image.
/// Used for `clampmap` mip chains so decals/ripples with pure transparent or pure black edges
/// never bleed bright interior pixels into clamped outer border texels across lower mip levels.
fn clamped_rgba_border_kind(src: &[u8], w: usize, h: usize) -> (bool, bool) {
    if w < 4 || h < 4 || src.len() < w.saturating_mul(h).saturating_mul(4) {
        return (false, false);
    }
    let mut all_transparent = true;
    let mut all_black = true;
    let mut check = |x: usize, y: usize| {
        let i = (y * w + x) * 4;
        if src[i + 3] > 1 {
            all_transparent = false;
        }
        if src[i] > 1 || src[i + 1] > 1 || src[i + 2] > 1 {
            all_black = false;
        }
    };
    for x in 0..w {
        check(x, 0);
        check(x, h - 1);
    }
    for y in 1..h - 1 {
        check(0, y);
        check(w - 1, y);
    }
    (all_transparent, all_black)
}

/// Preserves a clean transparent or black 1-pixel outer perimeter on a downsampled `clampmap` mip.
fn enforce_clamped_rgba_border(
    dst: &mut [u8],
    w: usize,
    h: usize,
    border_transparent: bool,
    border_black: bool,
) {
    if (!border_transparent && !border_black) || w < 3 || h < 3 || dst.len() < w * h * 4 {
        return;
    }
    let mut clear = |x: usize, y: usize| {
        let i = (y * w + x) * 4;
        dst[i] = 0;
        dst[i + 1] = 0;
        dst[i + 2] = 0;
        if border_transparent {
            dst[i + 3] = 0;
        }
    };
    for x in 0..w {
        clear(x, 0);
        clear(x, h - 1);
    }
    for y in 1..h - 1 {
        clear(0, y);
        clear(w - 1, y);
    }
}

/// Appends mip levels `1..levels` into `data` (which already contains level 0 of `width × height`
/// pixels at `bpp` bytes per pixel) in place without intermediate `RgbaImage` allocations.
fn append_mip_chain_in_place_bpp(
    data: &mut Vec<u8>,
    width: u32,
    height: u32,
    bpp: usize,
    srgb_linear_hq: bool,
    clamped: bool,
) -> u32 {
    let levels = mip_level_count(width, height);
    let total = mip_chain_total_bytes_bpp(width, height, bpp);
    if let Some(extra) = total.checked_sub(data.len()) {
        data.reserve(extra);
    }
    let mut prev_start = 0usize;
    let mut w = width as usize;
    let mut h = height as usize;
    let mut prev_end = w.saturating_mul(h).saturating_mul(bpp);
    let (border_transparent, border_black) = if clamped && bpp == 4 {
        clamped_rgba_border_kind(&data[..prev_end.min(data.len())], w, h)
    } else {
        (false, false)
    };
    for _ in 1..levels {
        let nw = (w / 2).max(1);
        let nh = (h / 2).max(1);
        let next_bytes = nw.saturating_mul(nh).saturating_mul(bpp);
        data.resize(prev_end.saturating_add(next_bytes), 0);
        let (prev_buf, dst) = data.split_at_mut(prev_end);
        if bpp == 1 {
            downsample_half_slice_r8(&prev_buf[prev_start..prev_end], w, h, dst);
        } else if srgb_linear_hq {
            downsample_half_srgb_linear_hq(&prev_buf[prev_start..prev_end], w, h, clamped, dst);
        } else {
            downsample_half_slice(&prev_buf[prev_start..prev_end], w, h, dst);
        }
        if bpp == 4 {
            enforce_clamped_rgba_border(dst, nw, nh, border_transparent, border_black);
        }
        prev_start = prev_end;
        prev_end = prev_end.saturating_add(next_bytes);
        w = nw;
        h = nh;
    }
    levels
}

/// Builds a 2D [`Image`] from an owned pixel buffer `raw` (`Rgba8*` or 1-channel `R8Unorm`)
/// using the specified [`MipFilterMode`] and address-mode awareness (`clamped`) (#18, #360, #362).
#[must_use]
pub fn build_texture_image_with_options(
    width: u32,
    height: u32,
    mut raw: Vec<u8>,
    format: TextureFormat,
    mipmaps: bool,
    clamped: bool,
    filter_mode: MipFilterMode,
) -> Image {
    let bpp = format_bytes_per_pixel(format);
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(bpp));
    if width == 0 || height == 0 || expected != Some(raw.len()) {
        return fallback_1x1_image(format, bpp);
    }
    let srgb_linear_hq =
        format == TextureFormat::Rgba8UnormSrgb && filter_mode == MipFilterMode::LinearHighQuality;
    let (mut w, mut h) = (width, height);
    while w > MAX_TEXTURE_DIM || h > MAX_TEXTURE_DIM {
        let nw = (w / 2).max(1);
        let nh = (h / 2).max(1);
        let Some(next_bytes) = (nw as usize)
            .checked_mul(nh as usize)
            .and_then(|px| px.checked_mul(bpp))
        else {
            return fallback_1x1_image(format, bpp);
        };
        let mut next = vec![0_u8; next_bytes];
        if bpp == 1 {
            downsample_half_slice_r8(&raw, w as usize, h as usize, &mut next);
        } else if srgb_linear_hq {
            downsample_half_srgb_linear_hq(&raw, w as usize, h as usize, clamped, &mut next);
        } else {
            downsample_half_slice(&raw, w as usize, h as usize, &mut next);
        }
        raw = next;
        w = nw;
        h = nh;
    }
    let size = Extent3d {
        width: w,
        height: h,
        depth_or_array_layers: 1,
    };
    let mut image = Image::new_uninit(
        size,
        TextureDimension::D2,
        format,
        RenderAssetUsages::default(),
    );
    if mipmaps {
        let levels = append_mip_chain_in_place_bpp(&mut raw, w, h, bpp, srgb_linear_hq, clamped);
        image.texture_descriptor.mip_level_count = levels;
    }
    image.data = Some(raw);
    image
}

/// Builds a 2D [`Image`] from an owned pixel buffer `raw` (`Rgba8*` or 1-channel `R8Unorm`)
/// without cloning level 0, appending a CPU-generated mip chain directly into `raw` when
/// `mipmaps` is set. Invalid dimensions/lengths degrade safely to a valid `1×1` texture and
/// dimensions exceeding [`MAX_TEXTURE_DIM`] are downscaled before mip generation (#360, #362).
#[must_use]
pub fn build_texture_image_from_raw(
    width: u32,
    height: u32,
    raw: Vec<u8>,
    format: TextureFormat,
    mipmaps: bool,
) -> Image {
    build_texture_image_with_options(
        width,
        height,
        raw,
        format,
        mipmaps,
        false,
        MipFilterMode::ClassicBox,
    )
}

/// Builds a 2D [`Image`] from `rgba`, with a CPU-generated mip chain when `mipmaps` is set.
#[must_use]
pub fn build_texture_image(rgba: &RgbaImage, format: TextureFormat, mipmaps: bool) -> Image {
    build_texture_image_with_filter(rgba, format, mipmaps, false, MipFilterMode::ClassicBox)
}

/// Builds a 2D [`Image`] from `rgba` using the requested [`MipFilterMode`] and `clamped` edge mode
/// (#18).
#[must_use]
pub fn build_texture_image_with_filter(
    rgba: &RgbaImage,
    format: TextureFormat,
    mipmaps: bool,
    clamped: bool,
    filter_mode: MipFilterMode,
) -> Image {
    let width = rgba.width();
    let height = rgba.height();
    let bpp = format_bytes_per_pixel(format);
    let within_cap = width <= MAX_TEXTURE_DIM && height <= MAX_TEXTURE_DIM;
    let data = if width == 0 || height == 0 {
        Vec::new()
    } else if bpp == 1 {
        let cap = if mipmaps && within_cap {
            mip_chain_total_bytes_bpp(width, height, 1)
        } else {
            (width as usize).saturating_mul(height as usize)
        };
        let mut buf = Vec::with_capacity(cap);
        buf.extend(rgba.pixels().map(|p| p[0]));
        buf
    } else if mipmaps && within_cap {
        let mut buf = Vec::with_capacity(mip_chain_total_bytes_bpp(width, height, 4));
        buf.extend_from_slice(rgba.as_raw());
        buf
    } else {
        rgba.as_raw().clone()
    };
    build_texture_image_with_options(width, height, data, format, mipmaps, clamped, filter_mode)
}

// ---------------------------------------------------------------------------------------------
// Normal-map mip renormalization & Toksvig specular anti-aliasing (#18)
// ---------------------------------------------------------------------------------------------

/// Per-mip average unnormalized normal vector lengths (`|avg_n| ∈ [0, 1]`, quantized to `u8`)
/// recorded during tangent-space normal mip generation for Toksvig roughness-variance folding
/// (#18).
#[derive(Debug, Clone, Default)]
pub struct NormalMipLengths {
    /// Width of mip level 0.
    pub base_width: u32,
    /// Height of mip level 0.
    pub base_height: u32,
    /// Mip levels `1..mip_level_count`: `(width, height, quantized |avg_n| bytes)`.
    pub levels: Vec<(u32, u32, Vec<u8>)>,
}

impl NormalMipLengths {
    /// Samples the recorded average normal vector length `|avg_n| ∈ [0, 1]` for mip level
    /// `mip_level` (`>= 1`), remapping `(x, y)` from `(dst_w, dst_h)` when the paired roughness map
    /// has different base dimensions. Returns `1.0` for mip 0 or missing levels.
    #[must_use]
    pub fn sample_length(&self, mip_level: usize, x: u32, y: u32, dst_w: u32, dst_h: u32) -> f32 {
        let Some(idx) = mip_level.checked_sub(1) else {
            return 1.0;
        };
        let Some((nw, nh, buf)) = self.levels.get(idx) else {
            return 1.0;
        };
        if *nw == 0 || *nh == 0 || dst_w == 0 || dst_h == 0 || buf.is_empty() {
            return 1.0;
        }
        let sx =
            ((u64::from(x) * u64::from(*nw)) / u64::from(dst_w)).min(u64::from(*nw - 1)) as usize;
        let sy =
            ((u64::from(y) * u64::from(*nh)) / u64::from(dst_h)).min(u64::from(*nh - 1)) as usize;
        let offset = sy.saturating_mul(*nw as usize).saturating_add(sx);
        buf.get(offset)
            .map_or(1.0, |&b| f32::from(b) * (1.0 / 255.0))
    }
}

/// Converts a mip texel's average tangent-space normal vector length `|avg_n| ∈ (0, 1]` into
/// Toksvig GGX roughness variance (`0.0` when normals are parallel, monotonically increasing as
/// sub-pixel normal variance grows, #18).
#[must_use]
pub fn toksvig_roughness_variance(avg_normal_length: f32) -> f32 {
    if !avg_normal_length.is_finite() || avg_normal_length >= 0.9999 {
        return 0.0;
    }
    let r = avg_normal_length.clamp(0.1, 1.0);
    (((1.0 - r) / r) * 0.5).clamp(0.0, 1.0)
}

/// Folds Toksvig normal variance from `avg_normal_length` into perceptual roughness
/// (`r_mip = sqrt(r^2 + variance)`, #18).
#[must_use]
pub fn apply_toksvig_roughness(base_roughness: f32, avg_normal_length: f32) -> f32 {
    let r = if base_roughness.is_finite() {
        base_roughness.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let var = toksvig_roughness_variance(avg_normal_length);
    (r * r + var).sqrt().clamp(0.0, 1.0)
}

#[inline]
fn unpack_tangent_normal(r: u8, g: u8, b: u8) -> [f32; 3] {
    let nx = f32::from(r) * (2.0 / 255.0) - 1.0;
    let ny = f32::from(g) * (2.0 / 255.0) - 1.0;
    let nz = f32::from(b) * (2.0 / 255.0) - 1.0;
    let len = (nx * nx + ny * ny + nz * nz).sqrt();
    if len > 1e-5 {
        [nx / len, ny / len, nz / len]
    } else {
        [0.0, 0.0, 1.0]
    }
}

/// Builds a linear `Rgba8Unorm` tangent-space normal map [`Image`] whose mip levels are generated
/// by averaging unnormalized normal vectors, renormalizing each mip texel, and returning per-mip
/// average vector lengths [`NormalMipLengths`] for Toksvig specular anti-aliasing (#18).
#[must_use]
pub fn build_normal_texture_image_from_raw(
    width: u32,
    height: u32,
    mut raw: Vec<u8>,
    mipmaps: bool,
) -> (Image, NormalMipLengths) {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4));
    if width == 0 || height == 0 || expected != Some(raw.len()) {
        return (
            fallback_1x1_image(TextureFormat::Rgba8Unorm, 4),
            NormalMipLengths::default(),
        );
    }

    let (mut w, mut h) = (width, height);
    let mut vecs: Vec<[f32; 3]> = raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| unpack_tangent_normal(px[0], px[1], px[2]))
        .collect();

    while w > MAX_TEXTURE_DIM || h > MAX_TEXTURE_DIM {
        let nw = (w / 2).max(1);
        let nh = (h / 2).max(1);
        let mut next_vecs = vec![[0.0_f32; 3]; (nw as usize) * (nh as usize)];
        let mut next_raw = vec![0_u8; (nw as usize) * (nh as usize) * 4];
        downsample_normal_vectors(
            &vecs,
            w as usize,
            h as usize,
            &mut next_vecs,
            &mut next_raw,
            None,
        );
        // Re-unitize before mip 0 so MAX_TEXTURE_DIM capping starts with unit normals.
        for v in &mut next_vecs {
            let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            if len > 1e-5 {
                v[0] /= len;
                v[1] /= len;
                v[2] /= len;
            } else {
                *v = [0.0, 0.0, 1.0];
            }
        }
        vecs = next_vecs;
        raw = next_raw;
        w = nw;
        h = nh;
    }

    let size = Extent3d {
        width: w,
        height: h,
        depth_or_array_layers: 1,
    };
    let mut image = Image::new_uninit(
        size,
        TextureDimension::D2,
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::default(),
    );
    let mut lengths = NormalMipLengths {
        base_width: w,
        base_height: h,
        levels: Vec::new(),
    };

    if mipmaps {
        let levels = mip_level_count(w, h);
        let total = mip_chain_total_bytes_bpp(w, h, 4);
        if let Some(extra) = total.checked_sub(raw.len()) {
            raw.reserve(extra);
        }
        lengths.levels.reserve(levels.saturating_sub(1) as usize);
        let mut cur_w = w as usize;
        let mut cur_h = h as usize;
        for _ in 1..levels {
            let nw = (cur_w / 2).max(1);
            let nh = (cur_h / 2).max(1);
            let next_bytes = nw.saturating_mul(nh).saturating_mul(4);
            let prev_end = raw.len();
            raw.resize(prev_end.saturating_add(next_bytes), 0);
            let mut next_vecs = vec![[0.0_f32; 3]; nw * nh];
            let mut len_bytes = vec![255_u8; nw * nh];
            downsample_normal_vectors(
                &vecs,
                cur_w,
                cur_h,
                &mut next_vecs,
                &mut raw[prev_end..],
                Some(&mut len_bytes),
            );
            lengths.levels.push((nw as u32, nh as u32, len_bytes));
            vecs = next_vecs;
            cur_w = nw;
            cur_h = nh;
        }
        image.texture_descriptor.mip_level_count = levels;
    }
    image.data = Some(raw);
    (image, lengths)
}

fn downsample_normal_vectors(
    src: &[[f32; 3]],
    w: usize,
    h: usize,
    dst_unnorm: &mut [[f32; 3]],
    dst_rgba: &mut [u8],
    mut dst_lengths: Option<&mut [u8]>,
) {
    let nw = (w / 2).max(1);
    let nh = (h / 2).max(1);
    let max_x = w.saturating_sub(1);
    let max_y = h.saturating_sub(1);
    for y in 0..nh {
        let y0 = (y * 2).min(max_y) * w;
        let y1 = (y * 2 + 1).min(max_y) * w;
        let dst_row = y * nw;
        for x in 0..nw {
            let x0 = (x * 2).min(max_x);
            let x1 = (x * 2 + 1).min(max_x);
            let n00 = src[y0 + x0];
            let n01 = src[y0 + x1];
            let n10 = src[y1 + x0];
            let n11 = src[y1 + x1];
            let avg = [
                (n00[0] + n01[0] + n10[0] + n11[0]) * 0.25,
                (n00[1] + n01[1] + n10[1] + n11[1]) * 0.25,
                (n00[2] + n01[2] + n10[2] + n11[2]) * 0.25,
            ];
            let idx = dst_row + x;
            dst_unnorm[idx] = avg;
            let len = (avg[0] * avg[0] + avg[1] * avg[1] + avg[2] * avg[2]).sqrt();
            if let Some(ref mut len_buf) = dst_lengths {
                len_buf[idx] = (len.clamp(0.0, 1.0) * 255.0).round().clamp(0.0, 255.0) as u8;
            }
            let unit = if len > 1e-5 {
                [avg[0] / len, avg[1] / len, avg[2] / len]
            } else {
                [0.0, 0.0, 1.0]
            };
            let b = idx * 4;
            dst_rgba[b] = ((unit[0] * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
            dst_rgba[b + 1] = ((unit[1] * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
            dst_rgba[b + 2] = ((unit[2] * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
            dst_rgba[b + 3] = 255;
        }
    }
}

/// Builds a linear `Rgba8Unorm` glTF ORM (`R = AO`, `G = roughness`, `B = metallic`, `A = 255`)
/// [`Image`], folding Toksvig normal variance from `normal_lengths` into each mip level's `G`
/// (roughness) channel (`r_mip = sqrt(r^2 + variance)`) so distant surfaces stay free of specular
/// shimmer (#18).
#[must_use]
pub fn build_orm_texture_image_from_raw(
    width: u32,
    height: u32,
    mut raw: Vec<u8>,
    mipmaps: bool,
    normal_lengths: Option<&NormalMipLengths>,
) -> Image {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4));
    if width == 0 || height == 0 || expected != Some(raw.len()) {
        return fallback_1x1_image(TextureFormat::Rgba8Unorm, 4);
    }
    let (mut w, mut h) = (width, height);
    while w > MAX_TEXTURE_DIM || h > MAX_TEXTURE_DIM {
        let nw = (w / 2).max(1);
        let nh = (h / 2).max(1);
        let Some(next_bytes) = (nw as usize)
            .checked_mul(nh as usize)
            .and_then(|px| px.checked_mul(4))
        else {
            return fallback_1x1_image(TextureFormat::Rgba8Unorm, 4);
        };
        let mut next = vec![0_u8; next_bytes];
        downsample_half_slice(&raw, w as usize, h as usize, &mut next);
        raw = next;
        w = nw;
        h = nh;
    }

    let size = Extent3d {
        width: w,
        height: h,
        depth_or_array_layers: 1,
    };
    let mut image = Image::new_uninit(
        size,
        TextureDimension::D2,
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::default(),
    );

    if mipmaps {
        let levels = mip_level_count(w, h);
        let total = mip_chain_total_bytes_bpp(w, h, 4);
        if let Some(extra) = total.checked_sub(raw.len()) {
            raw.reserve(extra);
        }
        let mut prev_start = 0usize;
        let mut cur_w = w as usize;
        let mut cur_h = h as usize;
        let mut prev_end = cur_w.saturating_mul(cur_h).saturating_mul(4);
        for level in 1..levels {
            let nw = (cur_w / 2).max(1);
            let nh = (cur_h / 2).max(1);
            let next_bytes = nw.saturating_mul(nh).saturating_mul(4);
            raw.resize(prev_end.saturating_add(next_bytes), 0);
            let (prev_buf, dst) = raw.split_at_mut(prev_end);
            downsample_half_slice(&prev_buf[prev_start..prev_end], cur_w, cur_h, dst);
            if let Some(nl) = normal_lengths {
                for y in 0..nh {
                    for x in 0..nw {
                        let avg_len = nl.sample_length(
                            level as usize,
                            x as u32,
                            y as u32,
                            nw as u32,
                            nh as u32,
                        );
                        let g_idx = (y * nw + x) * 4 + 1;
                        let r = f32::from(dst[g_idx]) * (1.0 / 255.0);
                        let r_aa = apply_toksvig_roughness(r, avg_len);
                        dst[g_idx] = (r_aa * 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
            prev_start = prev_end;
            prev_end = prev_end.saturating_add(next_bytes);
            cur_w = nw;
            cur_h = nh;
        }
        image.texture_descriptor.mip_level_count = levels;
    }
    image.data = Some(raw);
    image
}

// ---------------------------------------------------------------------------------------------
// GPU-compressed BC7 / BC1 / BC3 / BC5 `.dds` pass-through & mip-chain slicing (#18)
// ---------------------------------------------------------------------------------------------

/// Block size in bytes for supported GPU block-compressed texture formats (`None` for uncompressed).
#[must_use]
pub const fn bc_block_bytes(format: TextureFormat) -> Option<usize> {
    match format {
        TextureFormat::Bc1RgbaUnorm | TextureFormat::Bc1RgbaUnormSrgb => Some(8),
        TextureFormat::Bc3RgbaUnorm
        | TextureFormat::Bc3RgbaUnormSrgb
        | TextureFormat::Bc5RgUnorm
        | TextureFormat::Bc7RgbaUnorm
        | TextureFormat::Bc7RgbaUnormSrgb => Some(16),
        _ => None,
    }
}

/// Returns `true` when `format` is a GPU block-compressed BCn format.
#[must_use]
pub const fn is_bc_compressed_format(format: TextureFormat) -> bool {
    bc_block_bytes(format).is_some()
}

/// Parsed GPU-compressed 2D `.dds` texture (BC7, BC3/DXT5, BC1/DXT1, BC5) ready to upload without
/// re-expanding to RGBA8 (~4× lower VRAM footprint, #18).
#[derive(Debug, Clone)]
pub struct CompressedDdsImage {
    /// Width of mip level 0.
    pub width: u32,
    /// Height of mip level 0.
    pub height: u32,
    /// Number of mip levels contained in [`Self::data`].
    pub mip_level_count: u32,
    /// GPU block-compressed format.
    pub format: TextureFormat,
    /// Compressed block size in bytes (`8` for BC1, `16` for BC3/BC5/BC7).
    pub block_bytes: usize,
    /// Conservative alpha-presence hint (`false` for BC5 normal/two-channel maps).
    pub has_alpha: bool,
    /// Contiguous GPU mip chain `0..mip_level_count`.
    pub data: Vec<u8>,
}

fn bc_mip_level_bytes(w: u32, h: u32, block_bytes: usize) -> Option<usize> {
    let bw = (w.max(1).div_ceil(4)) as usize;
    let bh = (h.max(1).div_ceil(4)) as usize;
    bw.checked_mul(bh)?.checked_mul(block_bytes)
}

impl CompressedDdsImage {
    /// Slices mip levels `skip_levels..mip_level_count` without decompressing, clamping
    /// `skip_levels` so the resulting base level stays block-aligned (`w % 4 == 0 && h % 4 == 0`).
    #[must_use]
    pub fn slice_from_mip(&self, skip_levels: u32) -> Option<(u32, u32, u32, Vec<u8>)> {
        let mut offset = 0usize;
        let mut w = self.width;
        let mut h = self.height;
        let mut skipped = 0u32;
        let max_skip = skip_levels.min(self.mip_level_count.saturating_sub(1));
        while skipped < max_skip {
            let nw = (w / 2).max(1);
            let nh = (h / 2).max(1);
            if !nw.is_multiple_of(4) || !nh.is_multiple_of(4) {
                break;
            }
            let level_bytes = bc_mip_level_bytes(w, h, self.block_bytes)?;
            offset = offset.checked_add(level_bytes)?;
            w = nw;
            h = nh;
            skipped += 1;
        }
        if offset > self.data.len() {
            return None;
        }
        let remaining_mips = self.mip_level_count.saturating_sub(skipped).max(1);
        Some((w, h, remaining_mips, self.data[offset..].to_vec()))
    }

    /// Converts this compressed DDS texture (starting at `skip_levels`) into a Bevy [`Image`].
    #[must_use]
    pub fn to_bevy_image(
        &self,
        skip_levels: u32,
        sampler: ImageSamplerDescriptor,
        asset_usage: RenderAssetUsages,
    ) -> Option<Image> {
        let (w, h, mip_count, sliced) = self.slice_from_mip(skip_levels)?;
        let mut image = Image::new_uninit(
            Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            self.format,
            asset_usage,
        );
        image.texture_descriptor.mip_level_count = mip_count;
        image.sampler = ImageSampler::Descriptor(sampler);
        image.data = Some(sliced);
        Some(image)
    }
}

/// Safely parses a GPU block-compressed `.dds` buffer (BC7 / BC3 / BC1 / BC5, DX10 or legacy
/// FourCC) without panicking or OOMing on untrusted assets (#18). Returns `None` for unsupported,
/// uncompressed, non-2D, non-4px-aligned, or truncated inputs so callers fall back to RGBA8 decode.
#[must_use]
pub fn parse_compressed_dds(
    bytes: &[u8],
    srgb_color: bool,
    max_dim: u32,
) -> Option<CompressedDdsImage> {
    if bytes.len() < 128 || &bytes[0..4] != b"DDS " {
        return None;
    }
    let header_size = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    if header_size != 124 {
        return None;
    }
    let height = u32::from_le_bytes(bytes[12..16].try_into().ok()?);
    let width = u32::from_le_bytes(bytes[16..20].try_into().ok()?);
    let mip_raw = u32::from_le_bytes(bytes[28..32].try_into().ok()?);
    let pf_flags = u32::from_le_bytes(bytes[80..84].try_into().ok()?);
    let fourcc = &bytes[84..88];
    let caps2 = u32::from_le_bytes(bytes[112..116].try_into().ok()?);
    // Reject cubemaps / volume textures.
    const DDSCAPS2_CUBEMAP: u32 = 0x200;
    const DDSCAPS2_VOLUME: u32 = 0x200000;
    if (caps2 & (DDSCAPS2_CUBEMAP | DDSCAPS2_VOLUME)) != 0 {
        return None;
    }
    // `DDPF_FOURCC = 0x4`.
    if (pf_flags & 0x4) == 0 {
        return None;
    }
    if width == 0
        || height == 0
        || width > max_dim
        || height > max_dim
        || !width.is_multiple_of(4)
        || !height.is_multiple_of(4)
    {
        return None;
    }

    let (format, block_bytes, has_alpha, data_offset): (TextureFormat, usize, bool, usize) =
        if fourcc == b"DX10" {
            if bytes.len() < 148 {
                return None;
            }
            let dxgi_format = u32::from_le_bytes(bytes[128..132].try_into().ok()?);
            let resource_dim = u32::from_le_bytes(bytes[132..136].try_into().ok()?);
            let array_size = u32::from_le_bytes(bytes[140..144].try_into().ok()?);
            // `D3D10_RESOURCE_DIMENSION_TEXTURE2D == 3`.
            if resource_dim != 3 || array_size != 1 {
                return None;
            }
            match dxgi_format {
                // DXGI_FORMAT_BC7_UNORM (98) / DXGI_FORMAT_BC7_UNORM_SRGB (99)
                98 | 99 => (
                    if srgb_color {
                        TextureFormat::Bc7RgbaUnormSrgb
                    } else {
                        TextureFormat::Bc7RgbaUnorm
                    },
                    16,
                    true,
                    148,
                ),
                // DXGI_FORMAT_BC1_UNORM (71) / DXGI_FORMAT_BC1_UNORM_SRGB (72)
                71 | 72 => (
                    if srgb_color {
                        TextureFormat::Bc1RgbaUnormSrgb
                    } else {
                        TextureFormat::Bc1RgbaUnorm
                    },
                    8,
                    true,
                    148,
                ),
                // DXGI_FORMAT_BC3_UNORM (77) / DXGI_FORMAT_BC3_UNORM_SRGB (78)
                77 | 78 => (
                    if srgb_color {
                        TextureFormat::Bc3RgbaUnormSrgb
                    } else {
                        TextureFormat::Bc3RgbaUnorm
                    },
                    16,
                    true,
                    148,
                ),
                // DXGI_FORMAT_BC5_UNORM (83)
                83 => (TextureFormat::Bc5RgUnorm, 16, false, 148),
                _ => return None,
            }
        } else {
            match fourcc {
                b"DXT1" => (
                    if srgb_color {
                        TextureFormat::Bc1RgbaUnormSrgb
                    } else {
                        TextureFormat::Bc1RgbaUnorm
                    },
                    8,
                    true,
                    128,
                ),
                b"DXT5" => (
                    if srgb_color {
                        TextureFormat::Bc3RgbaUnormSrgb
                    } else {
                        TextureFormat::Bc3RgbaUnorm
                    },
                    16,
                    true,
                    128,
                ),
                b"ATI2" | b"BC5U" => (TextureFormat::Bc5RgUnorm, 16, false, 128),
                _ => return None,
            }
        };

    let max_mips = mip_level_count(width, height);
    let mip_count = mip_raw.max(1).min(max_mips);
    let mut total_bytes = 0usize;
    let mut w = width;
    let mut h = height;
    for _ in 0..mip_count {
        let level_bytes = bc_mip_level_bytes(w, h, block_bytes)?;
        total_bytes = total_bytes.checked_add(level_bytes)?;
        if total_bytes > MAX_COMPRESSED_DDS_BYTES {
            return None;
        }
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }

    let end = data_offset.checked_add(total_bytes)?;
    if bytes.len() < end {
        return None;
    }

    Some(CompressedDdsImage {
        width,
        height,
        mip_level_count: mip_count,
        format,
        block_bytes,
        has_alpha,
        data: bytes[data_offset..end].to_vec(),
    })
}

/// Slices mip levels `skip_levels..levels` out of an already-built uncompressed mip chain buffer.
#[must_use]
pub fn slice_uncompressed_mip_chain(
    full_width: u32,
    full_height: u32,
    bpp: usize,
    full_data: &[u8],
    skip_levels: u32,
) -> Option<(u32, u32, u32, Vec<u8>)> {
    if full_width == 0 || full_height == 0 || bpp == 0 {
        return None;
    }
    let total_mips = mip_level_count(full_width, full_height);
    let clamped_skip = skip_levels.min(total_mips.saturating_sub(1));
    let mut offset = 0usize;
    let mut w = full_width;
    let mut h = full_height;
    for _ in 0..clamped_skip {
        let level_bytes = (w as usize).checked_mul(h as usize)?.checked_mul(bpp)?;
        offset = offset.checked_add(level_bytes)?;
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    if offset > full_data.len() {
        return None;
    }
    let remaining_mips = total_mips.saturating_sub(clamped_skip).max(1);
    Some((w, h, remaining_mips, full_data[offset..].to_vec()))
}

/// Estimates GPU VRAM bytes occupied by a 2D texture (uncompressed or BC-compressed) starting at
/// `skip_levels` (#18).
#[must_use]
pub fn estimate_texture_vram_bytes(
    width: u32,
    height: u32,
    format: TextureFormat,
    mipmaps: bool,
    skip_levels: u32,
) -> u64 {
    if width == 0 || height == 0 {
        return 0;
    }
    let shift = skip_levels.min(31);
    let mut w = (width >> shift).max(1);
    let mut h = (height >> shift).max(1);
    let bc = bc_block_bytes(format);
    let bpp = format_bytes_per_pixel(format) as u64;
    let mut total = 0u64;
    loop {
        let level_bytes = if let Some(blk) = bc {
            u64::from(w.div_ceil(4))
                .saturating_mul(u64::from(h.div_ceil(4)))
                .saturating_mul(blk as u64)
        } else {
            u64::from(w)
                .saturating_mul(u64::from(h))
                .saturating_mul(bpp)
        };
        total = total.saturating_add(level_bytes);
        if !mipmaps || (w <= 1 && h <= 1) {
            break;
        }
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    total
}

/// Sanitizes an `r_textureVramBudgetMb` cvar value (`0` = Auto, else clamped to
/// [`MIN_TEXTURE_VRAM_BUDGET_MB`]..=[`MAX_TEXTURE_VRAM_BUDGET_MB`], `#18`).
#[must_use]
pub const fn sanitize_texture_vram_budget_mb(raw: i32) -> u32 {
    if raw <= 0 {
        0
    } else {
        let v = raw as u32;
        if v < MIN_TEXTURE_VRAM_BUDGET_MB {
            MIN_TEXTURE_VRAM_BUDGET_MB
        } else if v > MAX_TEXTURE_VRAM_BUDGET_MB {
            MAX_TEXTURE_VRAM_BUDGET_MB
        } else {
            v
        }
    }
}

/// Resolves the active texture streaming VRAM budget in MiB from `r_textureVramBudgetMb`
/// (`0` = auto-tuned from `tier`, `#18`).
#[must_use]
pub const fn effective_texture_vram_budget_mb(cvar_mb: u32, tier: HardwareTier) -> u32 {
    if cvar_mb == 0 {
        tier.auto_texture_vram_budget_mb()
    } else if cvar_mb < MIN_TEXTURE_VRAM_BUDGET_MB {
        MIN_TEXTURE_VRAM_BUDGET_MB
    } else if cvar_mb > MAX_TEXTURE_VRAM_BUDGET_MB {
        MAX_TEXTURE_VRAM_BUDGET_MB
    } else {
        cvar_mb
    }
}

/// Resolves the active texture streaming VRAM budget in bytes (#18).
#[must_use]
pub const fn effective_texture_vram_budget_bytes(cvar_mb: u32, tier: HardwareTier) -> u64 {
    (effective_texture_vram_budget_mb(cvar_mb, tier) as u64) * 1024 * 1024
}

/// Reduced resident base mip dimension cap for distant/off-PVS HD textures under `budget_mb` (#18).
#[must_use]
pub const fn streaming_base_dim_for_budget_mb(budget_mb: u32) -> u32 {
    if budget_mb <= 256 { 256 } else { 512 }
}

/// Number of top mip levels to slice off a `(width × height)` HD texture so its distant resident
/// base mip fits within `base_dim` (`0` for textures already `<= base_dim`, `#18`).
///
/// Stops before crushing the narrow axis of skinny non-square textures (e.g. `256×2048` tree
/// trunks or architectural trims) below `128px`.
#[must_use]
pub fn streaming_base_mip_skip(width: u32, height: u32, base_dim: u32) -> u32 {
    let cap = base_dim.max(64);
    let mut w = width;
    let mut h = height;
    let mut skip = 0u32;
    while w.max(h) > cap && w.min(h) > 128 {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
        skip += 1;
    }
    skip
}

/// Brightness settings from `r_gamma`, `r_intensity`, `r_mapOverBrightBits` and
/// `r_overBrightBits`.
#[derive(Debug, Clone, Copy, PartialEq, Reflect)]
pub struct BrightnessSettings {
    /// `r_gamma` (`0.5..=3.0`, `1.0` = neutral).
    pub gamma: f32,
    /// `r_intensity` (`>= 1.0` in ET; `1.0` = neutral).
    pub intensity: f32,
    /// `r_mapOverBrightBits` (`0..=4`, default 2).
    pub map_overbright_bits: i32,
    /// `r_overBrightBits` (`tr.overbrightBits`, `0..=2`, default 0).
    pub overbright_bits: i32,
}

impl Default for BrightnessSettings {
    fn default() -> Self {
        Self {
            gamma: DEFAULT_GAMMA,
            intensity: 1.0,
            map_overbright_bits: DEFAULT_MAP_OVERBRIGHT_BITS,
            overbright_bits: 0,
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
            overbright_bits: self.overbright_bits.clamp(0, 2),
        }
    }

    /// Lightmap shift `r_mapOverBrightBits - r_overBrightBits` (`R_ColorShiftLightingBytes`,
    /// clamped to `0..=4`).
    #[must_use]
    pub fn effective_lightmap_bits(&self) -> i32 {
        let c = self.clamped();
        (c.map_overbright_bits - c.overbright_bits).clamp(0, 4)
    }

    /// Whether gamma / intensity leave the image untouched.
    #[must_use]
    pub fn is_neutral_grading(&self) -> bool {
        let c = self.clamped();
        (c.gamma - 1.0).abs() < 1e-3 && (c.intensity - 1.0).abs() < 1e-3
    }

    /// Lightmap overbright scale for the active `r_mapOverBrightBits - r_overBrightBits` (see
    /// [`lightmap_overbright_from_bits`]).
    #[must_use]
    pub fn lightmap_overbright(&self) -> f32 {
        lightmap_overbright_from_bits(self.effective_lightmap_bits())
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
    /// `r_lodbias`: added to every computed model LOD (clamped to `-2..=2`).
    pub lod_bias: i32,
    /// `r_lodscale`: projected-radius LOD scale (`R_ComputeLOD` caps it at 20).
    pub lod_scale: f32,
    /// `r_dynamiclight`: `0` drops every dynamic light (`R_AddLightToScene`).
    pub dynamic_lights: bool,
    /// `r_wolffog`: `0` skips the brush fog volume pass (`RB_FogPass`).
    pub wolf_fog: bool,
    /// `r_textureStreaming`: distance-based HD texture LOD / mip streaming (`#18`).
    pub texture_streaming: bool,
    /// `r_textureVramBudgetMb`: VRAM budget in MiB for streamed HD textures (`0` = auto from
    /// detected `HardwareTier`, `#18`).
    pub texture_vram_budget_mb: u32,
    /// `r_showMissingModels`: draw the "ERROR" marker on models that fail to load (#27).
    pub show_missing_models: bool,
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
            lod_bias: 0,
            lod_scale: etgold_models::lod::DEFAULT_LOD_SCALE,
            dynamic_lights: true,
            wolf_fog: true,
            texture_streaming: DEFAULT_TEXTURE_STREAMING,
            texture_vram_budget_mb: DEFAULT_TEXTURE_VRAM_BUDGET_MB,
            show_missing_models: true,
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
                overbright_bits: i("r_overBrightBits", 0),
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
            lod_bias: i("r_lodbias", 0).clamp(-2, 2),
            lod_scale: f("r_lodscale", d.lod_scale).clamp(0.0, 20.0),
            dynamic_lights: i("r_dynamiclight", 1) != 0,
            wolf_fog: i("r_wolffog", 1) != 0,
            texture_streaming: i("r_textureStreaming", 1) != 0,
            texture_vram_budget_mb: sanitize_texture_vram_budget_mb(i(
                "r_textureVramBudgetMb",
                DEFAULT_TEXTURE_VRAM_BUDGET_MB as i32,
            )),
            show_missing_models: i("r_showMissingModels", 1) != 0,
        }
    }
}

/// Registers [`RENDER_CVAR_DEFAULTS`] into `reg` (archived, [`LATCHED_RENDER_CVARS`] latched;
/// existing values are kept).
pub fn register_render_cvars(reg: &mut CvarRegistry) {
    for (name, default) in RENDER_CVAR_DEFAULTS {
        let flags = if LATCHED_RENDER_CVARS.contains(name) {
            CvarFlags::ARCHIVE | CvarFlags::LATCH
        } else {
            CvarFlags::ARCHIVE
        };
        if let Err(err) = reg.register(name, default, flags) {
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

/// Applies pending [`LATCHED_RENDER_CVARS`] once the startup configs are loaded: `exec`
/// `etconfig.cfg` runs after the renderer registered them, and ET's renderer reads them at
/// `R_Init` after the configs (later changes wait for `vid_restart`).
pub fn apply_startup_render_latches_system(
    cvars: Option<ResMut<CvarStore>>,
    config: Option<Res<crate::config::ConfigState>>,
    mut done: Local<bool>,
) {
    if *done || config.is_some_and(|c| !c.is_loaded()) {
        return;
    }
    let Some(mut cvars) = cvars else {
        return;
    };
    *done = true;
    let pending = LATCHED_RENDER_CVARS.iter().any(|n| {
        cvars
            .bypass_change_detection()
            .0
            .get(n)
            .is_some_and(|c| c.latched_value().is_some())
    });
    if pending {
        let _ = cvars.0.apply_latched_matching(|n| {
            LATCHED_RENDER_CVARS
                .iter()
                .any(|l| l.eq_ignore_ascii_case(n))
        });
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

/// Propagates `r_mapOverBrightBits - r_overBrightBits` into
/// [`super::RenderSettings::lightmap_overbright`]
/// (latched: lightmaps are decoded with it at the next map load) and whether `r_gamma` /
/// `r_intensity` are non-neutral into [`super::RenderSettings::brightness_graded`]. Live gamma /
/// intensity grading is applied to cameras by [`super::presets::apply_render_settings_system`]
/// (HDR presets) or in-shader for SDR presets (#208).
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
    let graded = !state.brightness.is_neutral_grading();
    if settings.brightness_graded != graded {
        settings.brightness_graded = graded;
    }
}

/// Applies live `r_textureMode` / anisotropy changes to cached textures; `r_picmip` stays
/// latched until the next map load (see [`super::bsp_loader::TextureCache::set_quality`]).
///
/// Textures whose pixels already live only on the GPU (#204) cannot take a new sampler in
/// place: the cache is dropped and the active map reloaded in the background (like
/// `vid_restart`), so every map texture is decoded again with the new filtering.
pub fn apply_texture_filter_system(
    state: Res<RenderCvarState>,
    mut cache: ResMut<super::bsp_loader::TextureCache>,
    mut images: ResMut<Assets<Image>>,
    loaded_map: Option<Res<super::bsp_loader::LoadedMapAssets>>,
    mut load_map: MessageWriter<super::bsp_loader::LoadMapRequest>,
) {
    if !state.is_changed() {
        return;
    }
    let quality = TextureQuality {
        picmip: cache.quality().picmip,
        ..state.texture
    };
    if quality != cache.quality() && !cache.set_quality(quality, &mut images) {
        cache.clear();
        if let Some(map_name) = loaded_map.as_deref().and_then(|m| m.map_name.as_deref()) {
            tracing::info!(
                map = map_name,
                "texture filtering changed for GPU-resident textures; reloading map textures"
            );
            load_map.write(super::bsp_loader::LoadMapRequest::new(map_name));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Distance-based HD texture LOD / mip streaming & VRAM budget manager (#18)
// ---------------------------------------------------------------------------------------------

/// World-space bounding sphere and BSP PVS clusters of a surface group referencing a streamed HD
/// texture (#18).
#[derive(Debug, Clone)]
pub struct StreamSurfaceBound {
    /// Bounding sphere center in Bevy world space.
    pub center: Vec3,
    /// Bounding sphere radius in Bevy/Quake units.
    pub radius: f32,
    /// Sorted unique BSP PVS clusters touching this surface group (empty = always visible).
    pub clusters: Vec<i32>,
}

/// Compact pre-sliced reduced base-mip buffer retained (within [`STREAMING_COLD_TAIL_BUDGET_BYTES`])
/// so demoting a texture back down to its distant base mip is instant and requires zero VFS I/O.
#[derive(Debug, Clone)]
pub struct StreamedMipTail {
    /// Width of the reduced base mip level.
    pub width: u32,
    /// Height of the reduced base mip level.
    pub height: u32,
    /// Number of mip levels in [`Self::data`].
    pub mip_level_count: u32,
    /// GPU texture format.
    pub format: TextureFormat,
    /// Top mip levels skipped relative to full resolution.
    pub mip_skip: u32,
    /// Contiguous GPU mip chain bytes from `mip_skip` down to `1×1`.
    pub data: Arc<Vec<u8>>,
}

impl StreamedMipTail {
    /// Builds a GPU-only Bevy [`Image`] from this reduced mip tail.
    #[must_use]
    pub fn to_bevy_image(&self, sampler: ImageSamplerDescriptor) -> Image {
        let mut image = Image::new_uninit(
            Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            self.format,
            RenderAssetUsages::RENDER_WORLD,
        );
        image.texture_descriptor.mip_level_count = self.mip_level_count;
        image.sampler = ImageSampler::Descriptor(sampler);
        image.data = Some((*self.data).clone());
        image
    }
}

/// Deferred registration emitted during off-thread map texture decoding and adopted into
/// [`TextureStreamingState`] when the map commits on the main thread (#18).
#[derive(Debug, Clone)]
pub struct PendingStreamRegistration {
    /// Image asset handle shared with world/model materials.
    pub handle: Handle<Image>,
    /// Original VFS texture path for on-demand mip-0 promotion.
    pub vfs_path: String,
    /// Normalized shader/texture stem used to bind spatial world surface bounds.
    pub normalized_key: String,
    /// Full (post-`r_picmip`) width at mip 0.
    pub full_width: u32,
    /// Full (post-`r_picmip`) height at mip 0.
    pub full_height: u32,
    /// GPU texture format (`Rgba8UnormSrgb`, `Bc7RgbaUnormSrgb`, ...).
    pub format: TextureFormat,
    /// Address mode (`ClampToEdge` vs `Repeat`).
    pub clamped: bool,
    /// Per-shader `nopicmip` / `nomipmaps` flags.
    pub flags: TextureLoadFlags,
    /// Mipmap filter used when decoding mip 0 on demand.
    pub mip_filter: MipFilterMode,
    /// `true` when the VFS source is a GPU block-compressed `.dds`.
    pub compressed_dds: bool,
    /// Initial mip skip currently uploaded on the GPU.
    pub current_mip_skip: u32,
    /// Target distant base mip skip.
    pub base_mip_skip: u32,
    /// Optional reduced base-mip backup for instant demotion.
    pub demoted_tail: Option<StreamedMipTail>,
}

/// Live streaming residency record for one HD texture (`max(w, h) > base_dim`, `#18`).
#[derive(Debug, Clone)]
pub struct TextureStreamEntry {
    /// Handle to the live Bevy [`Image`] asset.
    pub handle: Handle<Image>,
    /// Original VFS texture path for async promotion decodes.
    pub vfs_path: String,
    /// Full (post-`r_picmip`) width at mip 0.
    pub full_width: u32,
    /// Full (post-`r_picmip`) height at mip 0.
    pub full_height: u32,
    /// GPU texture format.
    pub format: TextureFormat,
    /// Address mode (`ClampToEdge` vs `Repeat`).
    pub clamped: bool,
    /// Per-shader mip policy (`allow_picmip && mipmaps` for all streamed textures).
    pub flags: TextureLoadFlags,
    /// Mipmap filter used during on-demand promotion.
    pub mip_filter: MipFilterMode,
    /// Whether the source texture is a GPU block-compressed `.dds`.
    pub compressed_dds: bool,
    /// Currently resident GPU mip skip (`0` = full resolution, `>= 1` = reduced base mip).
    pub current_mip_skip: u32,
    /// Distant base mip skip under the active VRAM budget tier.
    pub base_mip_skip: u32,
    /// Active smooth `lod_min_clamp` fade remaining after a promotion (`0.0` = sharp).
    pub lod_min_clamp: f32,
    /// World-space surface bounding spheres and PVS clusters referencing this texture.
    pub bounds: Vec<StreamSurfaceBound>,
    /// Last evaluated distance from the active camera to the nearest visible surface bound.
    pub last_distance: f32,
    /// Whether any surface referencing this texture was in the active camera PVS last frame.
    pub last_in_pvs: bool,
    /// Remaining anti-thrash cooldown seconds before an opposite transition may fire.
    pub cooldown_remaining: f32,
    /// Optional reduced base-mip backup for instant demotion.
    pub demoted_tail: Option<StreamedMipTail>,
    /// Target mip skip of an in-flight async decode task, if any.
    pub in_flight_target_skip: Option<u32>,
}

impl TextureStreamEntry {
    /// Estimated GPU VRAM bytes occupied at mip skip `skip`.
    #[must_use]
    pub fn vram_bytes_at_skip(&self, skip: u32) -> u64 {
        estimate_texture_vram_bytes(
            self.full_width,
            self.full_height,
            self.format,
            self.flags.mipmaps,
            skip,
        )
    }

    /// Estimated GPU VRAM bytes currently resident on the GPU.
    #[must_use]
    pub fn resident_vram_bytes(&self) -> u64 {
        self.vram_bytes_at_skip(self.current_mip_skip)
    }

    /// Evaluates `(nearest_distance, in_pvs)` relative to `cam_pos` and a PVS visibility predicate.
    #[must_use]
    pub fn evaluate_visibility(
        &self,
        cam_pos: Vec3,
        pvs_visible: &impl Fn(&[i32]) -> bool,
    ) -> (f32, bool) {
        if self.bounds.is_empty() {
            // Dynamic/unbounded textures (e.g. props/models) stay eligible near the camera.
            return (256.0, true);
        }
        let mut best_vis_dist = f32::INFINITY;
        let mut any_in_pvs = false;
        let mut best_any_dist = f32::INFINITY;
        for b in &self.bounds {
            let d = (cam_pos.distance(b.center) - b.radius).max(0.0);
            if d < best_any_dist {
                best_any_dist = d;
            }
            if b.clusters.is_empty() || pvs_visible(&b.clusters) {
                any_in_pvs = true;
                if d < best_vis_dist {
                    best_vis_dist = d;
                }
            }
        }
        if any_in_pvs {
            (best_vis_dist, true)
        } else {
            (best_any_dist, false)
        }
    }

    /// Computes desired mip skip for `(distance, in_pvs)` with a wide distance hysteresis band so
    /// camera motion across a threshold never causes promotion/demotion thrashing (#18).
    #[must_use]
    pub fn desired_mip_skip(distance: f32, in_pvs: bool, current_skip: u32, base_skip: u32) -> u32 {
        if base_skip == 0 {
            return 0;
        }
        if !in_pvs {
            return base_skip;
        }
        if base_skip == 1 {
            // 1K -> 512px (or 512px -> 256px): 320-unit hysteresis band [1024, 1344].
            const PROMOTE_0: f32 = 1024.0;
            const DEMOTE_0: f32 = 1344.0;
            return if current_skip == 0 {
                if distance >= DEMOTE_0 { 1 } else { 0 }
            } else if distance <= PROMOTE_0 {
                0
            } else {
                1
            };
        }

        // Multi-step streaming (e.g. 2K -> 1K -> 512px/256px) with per-tier hysteresis bands:
        // mip 0: promote <= 640u,  demote >= 896u  (256u hysteresis)
        // mip 1: promote <= 1408u, demote >= 1792u (384u hysteresis)
        // mip 2: promote <= 2304u, demote >= 2816u (512u hysteresis)
        const PROMOTE: [f32; 3] = [640.0, 1408.0, 2304.0];
        const DEMOTE: [f32; 3] = [896.0, 1792.0, 2816.0];

        let mut target = current_skip.min(base_skip);
        // Check promotions toward finer mips.
        while target > 0 {
            let next = target - 1;
            let thresh = PROMOTE.get(next as usize).copied().unwrap_or(2304.0);
            if distance <= thresh {
                target = next;
            } else {
                break;
            }
        }
        // Check demotions toward coarser mips (only if we didn't just promote).
        if target == current_skip.min(base_skip) {
            while target < base_skip {
                let thresh = DEMOTE.get(target as usize).copied().unwrap_or(2816.0);
                if distance >= thresh {
                    target += 1;
                } else {
                    break;
                }
            }
        }
        target
    }
}

/// Planned per-frame streaming action produced by [`TextureStreamingState::plan_frame_actions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamAction {
    /// Promote `asset_id` to a finer mip skip (`target_skip < current_mip_skip`).
    Promote {
        asset_id: AssetId<Image>,
        target_skip: u32,
    },
    /// Demote `asset_id` to a coarser mip skip (`target_skip > current_mip_skip`).
    Demote {
        asset_id: AssetId<Image>,
        target_skip: u32,
    },
}

/// Runtime telemetry snapshot for [`TextureStreamingState`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextureStreamingStats {
    /// Total estimated GPU VRAM bytes currently occupied by tracked HD textures.
    pub resident_vram_bytes: u64,
    /// Active VRAM budget in bytes.
    pub budget_bytes: u64,
    /// Number of tracked HD textures.
    pub tracked_textures: usize,
    /// Number of HD textures currently promoted above their distant base mip.
    pub promoted_textures: usize,
    /// Cumulative promotions applied.
    pub promotions_total: u64,
    /// Cumulative demotions applied.
    pub demotions_total: u64,
}

struct StreamDecodeResult {
    asset_id: AssetId<Image>,
    target_skip: u32,
    image: Option<Image>,
}

/// Per-frame distance-based HD texture LOD / mip streaming & VRAM residency manager (#18).
#[derive(Resource, Default)]
pub struct TextureStreamingState {
    entries: HashMap<AssetId<Image>, TextureStreamEntry>,
    in_flight: Vec<Task<StreamDecodeResult>>,
    /// Image IDs mutated last frame whose referencing materials must be re-marked modified on
    /// this frame so Bevy 0.20 rebuilds material bind groups strictly *after*
    /// `prepare_assets::<GpuImage>` has installed the new GPU texture view and sampler (`#18`).
    pending_rebind_images: HashSet<AssetId<Image>>,
    cold_tail_bytes: usize,
    stats: TextureStreamingStats,
}

impl TextureStreamingState {
    /// Clears all tracked streaming entries and cancels any pending async decodes (map unload /
    /// `vid_restart`).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.in_flight.clear();
        self.pending_rebind_images.clear();
        self.cold_tail_bytes = 0;
        self.stats = TextureStreamingStats::default();
    }

    /// Number of tracked HD streaming entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no HD textures are tracked for streaming.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Latest residency & budget telemetry snapshot.
    #[must_use]
    pub const fn stats(&self) -> TextureStreamingStats {
        self.stats
    }

    /// Looks up a tracked streaming entry by image [`AssetId`].
    #[must_use]
    pub fn entry(&self, id: AssetId<Image>) -> Option<&TextureStreamEntry> {
        self.entries.get(&id)
    }

    /// Registers a streamed HD texture entry (enforcing [`STREAMING_COLD_TAIL_BUDGET_BYTES`] on
    /// cached demoted tails and never registering `nomipmaps` / `nopicmip` textures).
    pub fn register_entry(&mut self, mut entry: TextureStreamEntry) {
        if !entry.flags.mipmaps || !entry.flags.allow_picmip || entry.base_mip_skip == 0 {
            return;
        }
        if let Some(ref tail) = entry.demoted_tail {
            let tail_len = tail.data.len();
            if self.cold_tail_bytes.saturating_add(tail_len) <= STREAMING_COLD_TAIL_BUDGET_BYTES {
                self.cold_tail_bytes = self.cold_tail_bytes.saturating_add(tail_len);
            } else {
                entry.demoted_tail = None;
            }
        }
        let id = entry.handle.id();
        if let Some(old) = self.entries.insert(id, entry)
            && let Some(old_tail) = old.demoted_tail
        {
            self.cold_tail_bytes = self.cold_tail_bytes.saturating_sub(old_tail.data.len());
        }
        let budget_bytes = self.stats.budget_bytes;
        self.refresh_stats(budget_bytes);
    }

    /// Registers a batch of [`PendingStreamRegistration`] entries and attaches spatial world
    /// surface bounds keyed by normalized texture stem.
    pub fn register_pending(
        &mut self,
        pending: Vec<PendingStreamRegistration>,
        bounds_by_key: &HashMap<String, Vec<StreamSurfaceBound>>,
    ) {
        for reg in pending {
            let bounds = bounds_by_key
                .get(&reg.normalized_key)
                .cloned()
                .unwrap_or_default();
            self.register_entry(TextureStreamEntry {
                handle: reg.handle,
                vfs_path: reg.vfs_path,
                full_width: reg.full_width,
                full_height: reg.full_height,
                format: reg.format,
                clamped: reg.clamped,
                flags: reg.flags,
                mip_filter: reg.mip_filter,
                compressed_dds: reg.compressed_dds,
                current_mip_skip: reg.current_mip_skip,
                base_mip_skip: reg.base_mip_skip,
                lod_min_clamp: 0.0,
                bounds,
                last_distance: f32::INFINITY,
                last_in_pvs: false,
                cooldown_remaining: 0.0,
                demoted_tail: reg.demoted_tail,
                in_flight_target_skip: None,
            });
        }
    }

    /// Updates `base_mip_skip` for all tracked entries when the active VRAM budget tier changes.
    pub fn sync_base_dim(&mut self, base_dim: u32) {
        for entry in self.entries.values_mut() {
            entry.base_mip_skip =
                streaming_base_mip_skip(entry.full_width, entry.full_height, base_dim);
        }
    }

    /// Total estimated VRAM bytes currently resident across all tracked HD textures.
    #[must_use]
    pub fn resident_vram_bytes(&self) -> u64 {
        self.entries
            .values()
            .map(TextureStreamEntry::resident_vram_bytes)
            .sum()
    }

    fn refresh_stats(&mut self, budget_bytes: u64) {
        let mut resident = 0u64;
        let mut promoted = 0usize;
        for entry in self.entries.values() {
            resident = resident.saturating_add(entry.resident_vram_bytes());
            if entry.current_mip_skip < entry.base_mip_skip {
                promoted += 1;
            }
        }
        self.stats.resident_vram_bytes = resident;
        self.stats.budget_bytes = budget_bytes;
        self.stats.tracked_textures = self.entries.len();
        self.stats.promoted_textures = promoted;
    }

    /// Applies a completed transition to `asset_id`'s residency bookkeeping (used both by
    /// [`update_texture_streaming_system`] and deterministic unit tests).
    pub fn mark_transition_complete(&mut self, asset_id: AssetId<Image>, new_skip: u32) {
        if let Some(entry) = self.entries.get_mut(&asset_id) {
            let old_skip = entry.current_mip_skip;
            entry.current_mip_skip = new_skip;
            entry.in_flight_target_skip = None;
            entry.cooldown_remaining = STREAMING_COOLDOWN_SECS;
            if new_skip < old_skip {
                entry.lod_min_clamp = 0.0;
                self.stats.promotions_total = self.stats.promotions_total.saturating_add(1);
            } else if new_skip > old_skip {
                entry.lod_min_clamp = 0.0;
                self.stats.demotions_total = self.stats.demotions_total.saturating_add(1);
            }
        }
        let budget_bytes = self.stats.budget_bytes;
        self.refresh_stats(budget_bytes);
    }

    /// Pure per-frame residency planner: computes distance & PVS priority for every tracked HD
    /// texture, enforces `budget_bytes` (demoting farthest/off-PVS textures first when over
    /// budget), respects hysteresis and anti-thrash cooldowns, and rate-limits promotions &
    /// demotions per frame (#18).
    pub fn plan_frame_actions(
        &mut self,
        cam_pos: Vec3,
        dt: f32,
        budget_bytes: u64,
        enabled: bool,
        pvs_visible: impl Fn(&[i32]) -> bool,
    ) -> Vec<StreamAction> {
        let dt = if dt.is_finite() && dt > 0.0 {
            dt.min(0.25)
        } else {
            0.0
        };
        let mut resident_bytes = 0u64;
        for entry in self.entries.values_mut() {
            entry.cooldown_remaining = (entry.cooldown_remaining - dt).max(0.0);
            let (dist, in_pvs) = entry.evaluate_visibility(cam_pos, &pvs_visible);
            entry.last_distance = dist;
            entry.last_in_pvs = in_pvs;
            resident_bytes = resident_bytes.saturating_add(entry.resident_vram_bytes());
        }
        self.refresh_stats(budget_bytes);

        let mut actions = Vec::new();
        let active_in_flight = self
            .entries
            .values()
            .filter(|e| e.in_flight_target_skip.is_some())
            .count();

        // When streaming is turned off (e.g. `r_textureStreaming 0` or Classic), restore any
        // currently demoted textures back to full mip 0 cleanly (rate-limited).
        if !enabled {
            let mut restore: Vec<(AssetId<Image>, f32)> = self
                .entries
                .iter()
                .filter(|(_, e)| e.current_mip_skip > 0 && e.in_flight_target_skip.is_none())
                .map(|(&id, e)| (id, e.last_distance))
                .collect();
            restore.sort_by(|a, b| a.1.total_cmp(&b.1));
            let cap = STREAMING_MAX_PROMOTIONS_PER_FRAME
                .min(STREAMING_MAX_IN_FLIGHT_DECODES.saturating_sub(active_in_flight));
            for (id, _) in restore.into_iter().take(cap) {
                actions.push(StreamAction::Promote {
                    asset_id: id,
                    target_skip: 0,
                });
            }
            return actions;
        }

        // 1. Over-budget evictions first (ignoring cooldown so the VRAM ceiling is always obeyed).
        let mut demotions = 0usize;
        let mut planned_vram = resident_bytes;
        if planned_vram > budget_bytes {
            let mut evict_candidates: Vec<(AssetId<Image>, bool, f32, u64, u32)> = self
                .entries
                .iter()
                .filter(|(_, e)| {
                    e.current_mip_skip < e.base_mip_skip && e.in_flight_target_skip.is_none()
                })
                .map(|(&id, e)| {
                    (
                        id,
                        e.last_in_pvs,
                        e.last_distance,
                        e.resident_vram_bytes(),
                        e.base_mip_skip,
                    )
                })
                .collect();
            // Evict off-PVS first, then farthest distance, then largest VRAM footprint.
            evict_candidates.sort_by(|a, b| {
                a.1.cmp(&b.1)
                    .then_with(|| b.2.total_cmp(&a.2))
                    .then_with(|| b.3.cmp(&a.3))
            });
            for (id, _, _, cur_bytes, base_skip) in evict_candidates {
                if planned_vram <= budget_bytes || demotions >= STREAMING_MAX_DEMOTIONS_PER_FRAME {
                    break;
                }
                let next_bytes = self.entries[&id].vram_bytes_at_skip(base_skip);
                planned_vram = planned_vram
                    .saturating_sub(cur_bytes)
                    .saturating_add(next_bytes);
                actions.push(StreamAction::Demote {
                    asset_id: id,
                    target_skip: base_skip,
                });
                demotions += 1;
            }
        }

        // 2. Normal hysteresis-gated distance / PVS demotions.
        if demotions < STREAMING_MAX_DEMOTIONS_PER_FRAME {
            let mut demote_candidates: Vec<(AssetId<Image>, bool, f32, u32)> = self
                .entries
                .iter()
                .filter_map(|(&id, e)| {
                    if e.in_flight_target_skip.is_some()
                        || e.cooldown_remaining > 0.0
                        || actions.iter().any(|a| match *a {
                            StreamAction::Demote { asset_id, .. }
                            | StreamAction::Promote { asset_id, .. } => asset_id == id,
                        })
                    {
                        return None;
                    }
                    let desired = TextureStreamEntry::desired_mip_skip(
                        e.last_distance,
                        e.last_in_pvs,
                        e.current_mip_skip,
                        e.base_mip_skip,
                    );
                    (desired > e.current_mip_skip).then_some((
                        id,
                        e.last_in_pvs,
                        e.last_distance,
                        desired,
                    ))
                })
                .collect();
            demote_candidates.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| b.2.total_cmp(&a.2)));
            for (id, _, _, target_skip) in demote_candidates {
                if demotions >= STREAMING_MAX_DEMOTIONS_PER_FRAME {
                    break;
                }
                let entry = &self.entries[&id];
                let cur_bytes = entry.resident_vram_bytes();
                let next_bytes = entry.vram_bytes_at_skip(target_skip);
                planned_vram = planned_vram
                    .saturating_sub(cur_bytes)
                    .saturating_add(next_bytes);
                actions.push(StreamAction::Demote {
                    asset_id: id,
                    target_skip,
                });
                demotions += 1;
            }
        }

        // 3. Distance-sorted promotions strictly within remaining VRAM budget.
        let promo_cap = STREAMING_MAX_PROMOTIONS_PER_FRAME
            .min(STREAMING_MAX_IN_FLIGHT_DECODES.saturating_sub(active_in_flight));
        if promo_cap > 0 && resident_bytes <= budget_bytes && planned_vram < budget_bytes {
            let mut promote_candidates: Vec<(AssetId<Image>, f32, u32)> = self
                .entries
                .iter()
                .filter_map(|(&id, e)| {
                    if e.in_flight_target_skip.is_some()
                        || e.cooldown_remaining > 0.0
                        || actions.iter().any(|a| match *a {
                            StreamAction::Demote { asset_id, .. }
                            | StreamAction::Promote { asset_id, .. } => asset_id == id,
                        })
                    {
                        return None;
                    }
                    let desired = TextureStreamEntry::desired_mip_skip(
                        e.last_distance,
                        e.last_in_pvs,
                        e.current_mip_skip,
                        e.base_mip_skip,
                    );
                    (desired < e.current_mip_skip).then_some((id, e.last_distance, desired))
                })
                .collect();
            promote_candidates.sort_by(|a, b| a.1.total_cmp(&b.1));
            let mut promoted = 0usize;
            for (id, _, desired_skip) in promote_candidates {
                if promoted >= promo_cap {
                    break;
                }
                let entry = &self.entries[&id];
                let cur_bytes = entry.resident_vram_bytes();
                // Try desired skip first; if it would exceed budget, try a coarser intermediate
                // step (`desired_skip + 1 .. current_mip_skip`) so close textures still sharpen
                // smoothly within tight budgets.
                let mut chosen: Option<(u32, u64)> = None;
                for cand_skip in desired_skip..entry.current_mip_skip {
                    let cand_bytes = entry.vram_bytes_at_skip(cand_skip);
                    let delta = cand_bytes.saturating_sub(cur_bytes);
                    if planned_vram.saturating_add(delta) <= budget_bytes {
                        chosen = Some((cand_skip, delta));
                        break;
                    }
                }
                if let Some((target_skip, delta)) = chosen {
                    planned_vram = planned_vram.saturating_add(delta);
                    actions.push(StreamAction::Promote {
                        asset_id: id,
                        target_skip,
                    });
                    promoted += 1;
                }
            }
        }

        actions
    }
}

/// Decodes `vfs_path` from `vfs` at `target_skip` mip levels for [`update_texture_streaming_system`]
/// (runs off-thread on [`AsyncComputeTaskPool`] whenever available, `#18`).
#[allow(clippy::too_many_arguments)]
fn build_streamed_mip_image(
    vfs: &etgold_vfs::Vfs,
    vfs_path: &str,
    quality: TextureQuality,
    flags: TextureLoadFlags,
    clamped: bool,
    mip_filter: MipFilterMode,
    compressed_dds: bool,
    target_skip: u32,
    initial_lod_clamp: f32,
    asset_usage: RenderAssetUsages,
) -> Option<Image> {
    let picmip = flags.picmip_levels(&quality);
    if compressed_dds
        && let Some((resolved, bytes)) = super::bsp_loader::read_vfs_texture_bytes(vfs, vfs_path)
        && resolved.to_ascii_lowercase().ends_with(".dds")
        && let Some(dds) = parse_compressed_dds(&bytes, true, MAX_TEXTURE_DIM)
    {
        let total_skip = picmip.saturating_add(target_skip);
        let has_mips = dds.mip_level_count.saturating_sub(total_skip) > 1;
        let sampler = quality.sampler_descriptor_with_lod_min(clamped, has_mips, initial_lod_clamp);
        if let Some(img) = dds.to_bevy_image(total_skip, sampler, asset_usage) {
            return Some(img);
        }
    }

    let rgba = super::bsp_loader::decode_rgba_from_vfs(vfs, vfs_path)?;
    let rgba = apply_picmip(rgba, picmip);
    let full_img = build_texture_image_with_filter(
        &rgba,
        TextureFormat::Rgba8UnormSrgb,
        flags.mipmaps,
        clamped,
        mip_filter,
    );
    let full_w = full_img.texture_descriptor.size.width;
    let full_h = full_img.texture_descriptor.size.height;
    let full_data = full_img.data?;
    let (w, h, mip_count, sliced) = if target_skip == 0 {
        (
            full_w,
            full_h,
            full_img.texture_descriptor.mip_level_count,
            full_data,
        )
    } else {
        slice_uncompressed_mip_chain(full_w, full_h, 4, &full_data, target_skip)?
    };
    let mut image = Image::new_uninit(
        Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        TextureFormat::Rgba8UnormSrgb,
        asset_usage,
    );
    image.texture_descriptor.mip_level_count = mip_count;
    image.sampler = ImageSampler::Descriptor(quality.sampler_descriptor_with_lod_min(
        clamped,
        mip_count > 1,
        initial_lod_clamp,
    ));
    image.data = Some(sliced);
    Some(image)
}

/// Marks every [`super::material::Q3EnhancedMaterial`] and [`StandardMaterial`] referencing an
/// image in `mutated_images` as modified so Bevy 0.20 rebuilds its GPU bind group with the
/// promoted/demoted `wgpu::TextureView` and updated `lod_min_clamp` sampler (#18).
///
/// Bevy's `PreparedMaterial` only re-prepares material bind groups on `AssetEvent::Modified` for
/// the material itself (not `AssetEvent<Image>`), so mutating `Assets<Image>` alone leaves world
/// surfaces pinned to the initial reduced base-mip texture view.
fn rebind_materials_for_images(
    mutated_images: &HashSet<AssetId<Image>>,
    q3_materials: Option<&mut Assets<super::material::Q3EnhancedMaterial>>,
    std_materials: Option<&mut Assets<StandardMaterial>>,
) {
    if mutated_images.is_empty() {
        return;
    }
    if let Some(q3_mats) = q3_materials {
        let dirty: Vec<AssetId<super::material::Q3EnhancedMaterial>> = q3_mats
            .iter()
            .filter_map(|(id, mat)| {
                let hits = [
                    mat.base.base_color_texture.as_ref(),
                    mat.extension.layer0_texture.as_ref(),
                    mat.extension.layer1_texture.as_ref(),
                    mat.extension.layer2_texture.as_ref(),
                ]
                .into_iter()
                .flatten()
                .any(|h| mutated_images.contains(&h.id()));
                hits.then_some(id)
            })
            .collect();
        for id in dirty {
            let _ = q3_mats.get_mut(id);
        }
    }
    if let Some(std_mats) = std_materials {
        let dirty: Vec<AssetId<StandardMaterial>> = std_mats
            .iter()
            .filter_map(|(id, mat)| {
                mat.base_color_texture
                    .as_ref()
                    .is_some_and(|h| mutated_images.contains(&h.id()))
                    .then_some(id)
            })
            .collect();
        for id in dirty {
            let _ = std_mats.get_mut(id);
        }
    }
}

/// Per-frame distance-based HD texture mip streaming & smooth LOD transition system (#18).
///
/// Runs in `PostUpdate` after `TransformSystems::Propagate`:
/// - Polls completed background mip decode tasks and swaps promoted/demoted textures into
///   `Assets<Image>` with smooth quantized `lod_min_clamp` transitions.
/// - Advances active `lod_min_clamp` fades (`1.0 -> 0.75 -> 0.5 -> 0.25 -> 0.0`) and releases
///   CPU image buffers back to `RenderAssetUsages::RENDER_WORLD` once settled.
/// - Evaluates camera distance & BSP PVS visibility to promote close HD textures within the
///   hardware-tier/user VRAM budget (`r_textureVramBudgetMb`) and demote distant/off-PVS textures.
/// - Re-marks referencing materials as modified whenever an image or its sampler changes so Bevy
///   rebinds the updated GPU texture view and sampler.
/// - Completely bypassed in `VisualPreset::Classic` (and never touches `nomipmaps`/`nopicmip`).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_texture_streaming_system(
    time: Res<Time>,
    settings: Res<RenderSettings>,
    cvars: Res<RenderCvarState>,
    hardware_profile: Option<Res<HardwareProfileState>>,
    loaded_map: Option<Res<super::bsp_loader::LoadedMapAssets>>,
    vfs_res: Option<Res<super::bsp_loader::MapVfsResource>>,
    mut texture_cache: Option<ResMut<super::bsp_loader::TextureCache>>,
    camera_query: Query<
        (&GlobalTransform, &Camera),
        (
            With<Camera3d>,
            Without<super::sky::SkyPortalCamera>,
            Without<super::multiview::MultiviewCamera>,
        ),
    >,
    mut streaming: ResMut<TextureStreamingState>,
    mut images: ResMut<Assets<Image>>,
    mut q3_materials: Option<ResMut<Assets<super::material::Q3EnhancedMaterial>>>,
    mut std_materials: Option<ResMut<Assets<StandardMaterial>>>,
) {
    let streaming = &mut *streaming;

    // 0. Drain any late-loaded world/shader HD textures registered after initial map commit so
    // they can never stay orphaned at their reduced base mip.
    if let Some(cache) = texture_cache.as_deref_mut() {
        let late = cache.take_pending_stream_entries();
        if !late.is_empty() {
            let empty_bounds = HashMap::new();
            streaming.register_pending(late, &empty_bounds);
        }
    }

    // Rebind materials for images mutated on the previous frame now that Bevy's
    // `prepare_assets::<GpuImage>` is guaranteed to have installed the new `wgpu::TextureView`
    // and sampler (`ErasedRenderAssetPlugin::<MeshMaterial3d<M>>` has no PrepareAssets ordering
    // dependency on `GpuImage`, so same-frame material re-prepares can race it).
    let prev_rebinds = std::mem::take(&mut streaming.pending_rebind_images);
    if !prev_rebinds.is_empty() {
        rebind_materials_for_images(
            &prev_rebinds,
            q3_materials.as_deref_mut(),
            std_materials.as_deref_mut(),
        );
    }

    if streaming.entries.is_empty() && streaming.in_flight.is_empty() {
        return;
    }

    let mut mutated_images: HashSet<AssetId<Image>> = HashSet::new();

    // 1. Poll completed background decode tasks.
    let mut still_running = Vec::with_capacity(streaming.in_flight.len());
    let tasks = std::mem::take(&mut streaming.in_flight);
    for mut task in tasks {
        if let Some(done) = bevy::tasks::futures::check_ready(&mut task) {
            let handle = streaming
                .entries
                .get(&done.asset_id)
                .map(|e| e.handle.clone());
            if let Some(new_image) = done.image
                && let Some(handle) = handle
                && let Some(mut slot) = images.get_mut(&handle)
            {
                *slot = new_image;
                mutated_images.insert(done.asset_id);
                streaming.mark_transition_complete(done.asset_id, done.target_skip);
            } else if let Some(entry) = streaming.entries.get_mut(&done.asset_id) {
                entry.in_flight_target_skip = None;
            }
        } else {
            still_running.push(task);
        }
    }
    streaming.in_flight = still_running;

    // 2. Prune entries whose image assets were evicted on map switch / unload.
    let mut removed_tail_bytes = 0usize;
    streaming.entries.retain(|_, entry| {
        let alive = images.get(&entry.handle).is_some();
        if !alive && let Some(ref tail) = entry.demoted_tail {
            removed_tail_bytes = removed_tail_bytes.saturating_add(tail.data.len());
        }
        alive
    });
    streaming.cold_tail_bytes = streaming.cold_tail_bytes.saturating_sub(removed_tail_bytes);
    if streaming.entries.is_empty() {
        let budget_bytes = streaming.stats.budget_bytes;
        streaming.refresh_stats(budget_bytes);
        if !mutated_images.is_empty() {
            rebind_materials_for_images(
                &mutated_images,
                q3_materials.as_deref_mut(),
                std_materials.as_deref_mut(),
            );
            streaming.pending_rebind_images.extend(mutated_images);
        }
        return;
    }

    let dt = time.delta_secs().clamp(0.0, 0.25);
    let quality = cvars.texture;

    let active_cam_tf = camera_query
        .iter()
        .find_map(|(tf, cam)| cam.is_active.then_some(tf))
        .or_else(|| camera_query.iter().next().map(|(tf, _)| tf));
    if let Some(cam_tf) = active_cam_tf {
        let cam_pos = cam_tf.translation();
        let tier = hardware_profile
            .as_deref()
            .map_or(HardwareTier::High, |hp| hp.recommendation.tier);
        let budget_mb = effective_texture_vram_budget_mb(cvars.texture_vram_budget_mb, tier);
        let budget_bytes = (budget_mb as u64) * 1024 * 1024;
        let enabled = cvars.texture_streaming && settings.preset != VisualPreset::Classic;
        if enabled {
            streaming.sync_base_dim(streaming_base_dim_for_budget_mb(budget_mb));
        }

        let bsp = loaded_map.as_deref().and_then(|m| m.bsp.as_deref());
        let cam_cluster = bsp.map_or(-1, |b| b.point_cluster(bevy_to_et_pos(cam_pos)));
        let pvs_check = |clusters: &[i32]| -> bool {
            let Some(bsp) = bsp else {
                return true;
            };
            if cam_cluster < 0 || clusters.is_empty() {
                return true;
            }
            clusters
                .iter()
                .any(|&c| bsp.is_cluster_visible(cam_cluster, c))
        };

        let actions = streaming.plan_frame_actions(cam_pos, dt, budget_bytes, enabled, pvs_check);
        if !actions.is_empty() {
            let vfs = vfs_res.as_deref().map(|r| Arc::clone(&r.vfs));
            for action in actions {
                match action {
                    StreamAction::Demote {
                        asset_id,
                        target_skip,
                    } => {
                        // Fast zero-I/O path when we hold the compact reduced base-mip tail.
                        let fast_img = streaming.entries.get(&asset_id).and_then(|entry| {
                            let tail = entry.demoted_tail.as_ref()?;
                            (tail.mip_skip == target_skip).then(|| {
                                let sampler = quality
                                    .sampler_descriptor(entry.clamped, tail.mip_level_count > 1);
                                (entry.handle.clone(), tail.to_bevy_image(sampler))
                            })
                        });
                        if let Some((handle, demoted_img)) = fast_img {
                            if let Some(mut slot) = images.get_mut(&handle) {
                                *slot = demoted_img;
                                mutated_images.insert(asset_id);
                            }
                            streaming.mark_transition_complete(asset_id, target_skip);
                            continue;
                        }
                        let Some(ref vfs_arc) = vfs else {
                            continue;
                        };
                        let (vfs_path, flags, clamped, mip_filter, compressed_dds) = {
                            let Some(entry) = streaming.entries.get_mut(&asset_id) else {
                                continue;
                            };
                            entry.in_flight_target_skip = Some(target_skip);
                            (
                                entry.vfs_path.clone(),
                                entry.flags,
                                entry.clamped,
                                entry.mip_filter,
                                entry.compressed_dds,
                            )
                        };
                        let vfs_clone = Arc::clone(vfs_arc);
                        if let Some(pool) = AsyncComputeTaskPool::try_get() {
                            streaming.in_flight.push(pool.spawn(async move {
                                let image = build_streamed_mip_image(
                                    &vfs_clone,
                                    &vfs_path,
                                    quality,
                                    flags,
                                    clamped,
                                    mip_filter,
                                    compressed_dds,
                                    target_skip,
                                    0.0,
                                    RenderAssetUsages::RENDER_WORLD,
                                );
                                StreamDecodeResult {
                                    asset_id,
                                    target_skip,
                                    image,
                                }
                            }));
                        } else if let Some(img) = build_streamed_mip_image(
                            &vfs_clone,
                            &vfs_path,
                            quality,
                            flags,
                            clamped,
                            mip_filter,
                            compressed_dds,
                            target_skip,
                            0.0,
                            RenderAssetUsages::RENDER_WORLD,
                        ) {
                            if let Some(handle) =
                                streaming.entries.get(&asset_id).map(|e| e.handle.clone())
                                && let Some(mut slot) = images.get_mut(&handle)
                            {
                                *slot = img;
                                mutated_images.insert(asset_id);
                            }
                            streaming.mark_transition_complete(asset_id, target_skip);
                        } else if let Some(entry) = streaming.entries.get_mut(&asset_id) {
                            entry.in_flight_target_skip = None;
                        }
                    }
                    StreamAction::Promote {
                        asset_id,
                        target_skip,
                    } => {
                        let Some(ref vfs_arc) = vfs else {
                            continue;
                        };
                        let (vfs_path, flags, clamped, mip_filter, compressed_dds) = {
                            let Some(entry) = streaming.entries.get_mut(&asset_id) else {
                                continue;
                            };
                            entry.in_flight_target_skip = Some(target_skip);
                            (
                                entry.vfs_path.clone(),
                                entry.flags,
                                entry.clamped,
                                entry.mip_filter,
                                entry.compressed_dds,
                            )
                        };
                        let vfs_clone = Arc::clone(vfs_arc);
                        if let Some(pool) = AsyncComputeTaskPool::try_get() {
                            streaming.in_flight.push(pool.spawn(async move {
                                let image = build_streamed_mip_image(
                                    &vfs_clone,
                                    &vfs_path,
                                    quality,
                                    flags,
                                    clamped,
                                    mip_filter,
                                    compressed_dds,
                                    target_skip,
                                    0.0,
                                    RenderAssetUsages::RENDER_WORLD,
                                );
                                StreamDecodeResult {
                                    asset_id,
                                    target_skip,
                                    image,
                                }
                            }));
                        } else if let Some(img) = build_streamed_mip_image(
                            &vfs_clone,
                            &vfs_path,
                            quality,
                            flags,
                            clamped,
                            mip_filter,
                            compressed_dds,
                            target_skip,
                            0.0,
                            RenderAssetUsages::RENDER_WORLD,
                        ) {
                            if let Some(handle) =
                                streaming.entries.get(&asset_id).map(|e| e.handle.clone())
                                && let Some(mut slot) = images.get_mut(&handle)
                            {
                                *slot = img;
                                mutated_images.insert(asset_id);
                            }
                            streaming.mark_transition_complete(asset_id, target_skip);
                        } else if let Some(entry) = streaming.entries.get_mut(&asset_id) {
                            entry.in_flight_target_skip = None;
                        }
                    }
                }
            }
        }
    }

    if !mutated_images.is_empty() {
        rebind_materials_for_images(
            &mutated_images,
            q3_materials.as_deref_mut(),
            std_materials.as_deref_mut(),
        );
        streaming.pending_rebind_images.extend(mutated_images);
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
    fn clamped_mip_chain_preserves_transparent_and_black_outer_borders() {
        // 16x16 bright center ring surrounded by pure transparent border pixels (like Radar's
        // `clampmap` puddle ripple decals under `tcMod stretch`).
        let ring = RgbaImage::from_fn(16, 16, |x, y| {
            if (2..14).contains(&x) && (2..14).contains(&y) {
                image::Rgba([255, 255, 255, 255])
            } else {
                image::Rgba([0, 0, 0, 0])
            }
        });
        let img = build_texture_image_with_filter(
            &ring,
            TextureFormat::Rgba8UnormSrgb,
            true,
            true,
            MipFilterMode::LinearHighQuality,
        );
        let data = img.data.as_ref().expect("mip data");
        // Mip 1 (8x8) starts after mip 0 (16x16 * 4 = 1024 bytes); its perimeter must stay clear.
        let mip1 = &data[16 * 16 * 4..16 * 16 * 4 + 8 * 8 * 4];
        for x in 0..8 {
            assert_eq!(&mip1[x * 4..x * 4 + 4], &[0, 0, 0, 0]);
            let bot = (7 * 8 + x) * 4;
            assert_eq!(&mip1[bot..bot + 4], &[0, 0, 0, 0]);
        }
    }

    #[test]
    fn r8unorm_mip_chain_and_invalid_inputs_are_handled_safely() {
        // 1-channel R8Unorm height map mip chain (#362).
        let raw_r8 = vec![128_u8; 16 * 8];
        let r8 = build_texture_image_from_raw(16, 8, raw_r8, TextureFormat::R8Unorm, true);
        assert_eq!(r8.texture_descriptor.size.width, 16);
        assert_eq!(r8.texture_descriptor.size.height, 8);
        assert_eq!(r8.texture_descriptor.mip_level_count, 5);
        assert_eq!(
            r8.data.as_ref().map(Vec::len),
            Some(16 * 8 + 8 * 4 + 4 * 2 + 2 + 1)
        );

        // Invalid 0-dimension or length-mismatched buffers degrade to a valid 1×1 texture (#360).
        let zero = build_texture_image_from_raw(0, 16, Vec::new(), TextureFormat::Rgba8Unorm, true);
        assert_eq!(zero.texture_descriptor.size.width, 1);
        assert_eq!(zero.texture_descriptor.size.height, 1);
        assert_eq!(zero.texture_descriptor.mip_level_count, 1);
        assert_eq!(zero.data.as_ref().map(Vec::len), Some(4));

        let bad_r8 =
            build_texture_image_from_raw(8, 8, vec![0_u8; 3], TextureFormat::R8Unorm, true);
        assert_eq!(bad_r8.texture_descriptor.size.width, 1);
        assert_eq!(bad_r8.texture_descriptor.size.height, 1);
        assert_eq!(bad_r8.data.as_ref().map(Vec::len), Some(1));

        // Oversized textures are downscaled to <= MAX_TEXTURE_DIM before mip allocation (#360).
        let wide_w = MAX_TEXTURE_DIM + 2;
        let wide = build_texture_image_from_raw(
            wide_w,
            2,
            vec![200_u8; (wide_w as usize) * 2],
            TextureFormat::R8Unorm,
            false,
        );
        assert!(wide.texture_descriptor.size.width <= MAX_TEXTURE_DIM);
        assert_eq!(wide.texture_descriptor.size.height, 1);
        assert_eq!(
            wide.data.as_ref().map(Vec::len),
            Some(wide.texture_descriptor.size.width as usize)
        );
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
        let desc = q.sampler_descriptor(false, true);
        assert_eq!(desc.anisotropy_clamp, 8);
        assert_eq!(desc.mipmap_filter, ImageFilterMode::Linear);

        // Nearest filtering must never request anisotropy (wgpu validation).
        let nearest = TextureQuality {
            filter: TextureFilterMode::NearestMipmapNearest,
            anisotropy: 16,
            ..TextureQuality::default()
        };
        assert_eq!(nearest.sampler_descriptor(true, true).anisotropy_clamp, 1);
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
    fn overbright_bits_and_color_grading() {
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
        // `r_picmip` / `r_textureMode` are latched until `vid_restart`.
        assert_eq!(RenderCvarState::from_registry(&reg).texture.picmip, 0);
        reg.apply_latched();
        let s = RenderCvarState::from_registry(&reg);
        assert_eq!(s.texture.picmip, 2);
        assert!((s.brightness.gamma - 1.6).abs() < 1e-6);
        assert_eq!(s.texture.filter, TextureFilterMode::LinearMipmapNearest);
        assert_eq!(s.texture.anisotropy, 1);
        assert!(s.fast_sky);
        assert_eq!(s.draw_foliage, 2.0);
    }

    #[test]
    fn r_overbrightbits_is_tracked_and_latched_with_the_lightmap_cvars() {
        let mut reg = CvarRegistry::new();
        register_render_cvars(&mut reg);
        for name in LATCHED_RENDER_CVARS {
            assert!(
                reg.get(name)
                    .is_some_and(|c| c.flags().contains(CvarFlags::LATCH)),
                "{name} must be latched"
            );
        }
        assert!(
            !reg.get("r_gamma")
                .is_some_and(|c| c.flags().contains(CvarFlags::LATCH))
        );
        let stock = RenderCvarState::from_registry(&reg);
        assert_eq!(stock.brightness.effective_lightmap_bits(), 2);

        // `r_overBrightBits 1` shifts lightmaps by `2 - 1` on the first load too (no clobber).
        reg.set("r_overBrightBits", "1").expect("set");
        reg.apply_latched();
        let s = RenderCvarState::from_registry(&reg);
        assert_eq!(s.brightness.overbright_bits, 1);
        assert_eq!(s.brightness.effective_lightmap_bits(), 1);
        assert!(
            (s.brightness.lightmap_overbright() - 0.5 * stock.brightness.lightmap_overbright())
                .abs()
                < 1e-6
        );
        reg.set("r_overBrightBits", "9").expect("set");
        reg.apply_latched();
        assert_eq!(
            RenderCvarState::from_registry(&reg)
                .brightness
                .effective_lightmap_bits(),
            0
        );
    }

    #[test]
    fn r_dynamiclight_is_registered_and_read() {
        let mut reg = CvarRegistry::new();
        register_render_cvars(&mut reg);
        assert!(RenderCvarState::from_registry(&reg).dynamic_lights);
        reg.set("r_dynamiclight", "0").expect("set");
        assert!(!RenderCvarState::from_registry(&reg).dynamic_lights);
    }

    #[test]
    fn linear_light_srgb_mips_preserve_brightness_unlike_naive_srgb_box() {
        let src = checker(16, 16);
        let box_mip = downsample_half(&src);
        let linear_mip = downsample_half_linear_srgb(&src, false);

        // Naive sRGB 2×2 box averages bytes (255 + 0) / 2 ≈ 128 (~0.216 linear, >2× too dark).
        let box_val = box_mip.get_pixel(2, 2).0[0];
        assert!((126..=129).contains(&box_val), "box={box_val}");

        // Linear-light filter averages 0.5 linear light -> sRGB ~188 (true physical energy).
        let lin_val = linear_mip.get_pixel(2, 2).0[0];
        assert!(
            (185..=190).contains(&lin_val),
            "expected ~188 sRGB for 50% linear energy, got {lin_val}"
        );
        assert!(lin_val > box_val + 50);

        // ClassicBox mode preserves exact stock sRGB box output; LinearHighQuality uses linear LUT.
        let classic_img = build_texture_image_with_filter(
            &src,
            TextureFormat::Rgba8UnormSrgb,
            true,
            false,
            MipFilterMode::ClassicBox,
        );
        let hq_img = build_texture_image_with_filter(
            &src,
            TextureFormat::Rgba8UnormSrgb,
            true,
            false,
            MipFilterMode::LinearHighQuality,
        );
        assert_eq!(classic_img.texture_descriptor.mip_level_count, 5);
        assert_eq!(hq_img.texture_descriptor.mip_level_count, 5);
        let mip1_offset = 16 * 16 * 4;
        let classic_mip1_r = classic_img.data.as_ref().unwrap()[mip1_offset];
        let hq_mip1_r = hq_img.data.as_ref().unwrap()[mip1_offset];
        assert!((126..=129).contains(&classic_mip1_r));
        assert!((185..=190).contains(&hq_mip1_r));
    }

    #[test]
    fn linear_hq_mips_keep_colour_when_alpha_is_uniformly_zero() {
        // Opaque-shader TGAs sometimes ship a blank alpha channel (`logs_sd/ring`, Radar stump
        // tops); alpha weighting must not turn every mip below level 0 black.
        let wood = RgbaImage::from_pixel(8, 8, image::Rgba([160, 120, 60, 0]));
        let mut level = wood;
        for _ in 0..3 {
            level = downsample_half_linear_srgb(&level, false);
            for px in level.pixels() {
                assert!(
                    (i16::from(px[0]) - 160).abs() <= 2
                        && (i16::from(px[1]) - 120).abs() <= 2
                        && (i16::from(px[2]) - 60).abs() <= 2
                        && px[3] == 0,
                    "zero-alpha texture must keep its colour in mips: {px:?}"
                );
            }
        }
    }

    #[test]
    fn linear_hq_mip_alpha_premultiply_prevents_dark_cutout_halos() {
        // Bright green foliage pixels surrounded by transparent black background (typical cutout).
        let leaf = RgbaImage::from_fn(8, 8, |x, y| {
            if (2..6).contains(&x) && (2..6).contains(&y) {
                image::Rgba([40, 220, 40, 255])
            } else {
                image::Rgba([0, 0, 0, 0])
            }
        });
        let naive = downsample_half(&leaf);
        let hq = downsample_half_linear_srgb(&leaf, true);

        // Edge texel adjacent to transparent black: naive darkens green, HQ preserves pure green.
        let hq_edge = hq.get_pixel(0, 0).0;
        let hq_inner = hq.get_pixel(1, 1).0;
        assert!(
            hq_inner[3] >= 190,
            "leaf interior remains opaque: {hq_inner:?}"
        );
        assert!(
            (i16::from(hq_inner[1]) - 220).abs() <= 2,
            "leaf RGB preserved without black halo bleed: {hq_inner:?}"
        );
        if hq_edge[3] > 0 {
            assert!(
                (i16::from(hq_edge[1]) - 220).abs() <= 3,
                "translucent edge keeps pure leaf color instead of dark fringe: {hq_edge:?}"
            );
        }
        // Contrast against a 2×2 boundary block where naive box halves green from 220 to 110.
        let half_cutout = RgbaImage::from_fn(4, 4, |x, _| {
            if x < 2 {
                image::Rgba([0, 220, 0, 255])
            } else {
                image::Rgba([0, 0, 0, 0])
            }
        });
        let naive_half = downsample_half(&half_cutout);
        let hq_half = downsample_half_linear_srgb(&half_cutout, true);
        assert!(naive_half.get_pixel(1, 0).0[1] == 0);
        // Any texel with partial alpha in HQ retains green ≈ 220 (zero black fringe).
        for px in hq_half.pixels() {
            if px[3] > 0 {
                assert!(
                    (i16::from(px[1]) - 220).abs() <= 2,
                    "partial-alpha texel must not darken: {px:?}"
                );
            }
        }
        let _ = naive;
    }

    #[test]
    fn normal_mip_renormalization_and_toksvig_roughness_variance_are_monotonic() {
        // Monotonicity and boundary values of toksvig_roughness_variance.
        assert_eq!(toksvig_roughness_variance(1.0), 0.0);
        assert_eq!(toksvig_roughness_variance(f32::NAN), 0.0);
        let v_95 = toksvig_roughness_variance(0.95);
        let v_80 = toksvig_roughness_variance(0.80);
        let v_50 = toksvig_roughness_variance(0.50);
        assert!(v_95 > 0.0);
        assert!(v_80 > v_95);
        assert!(v_50 > v_80);
        assert!(apply_toksvig_roughness(0.3, 1.0) - 0.3 < 1e-6);
        assert!(apply_toksvig_roughness(0.3, 0.7) > 0.35);

        // Opposing tilted normals (+X / -X checkerboard) lose vector length when averaged.
        let w = 16u32;
        let h = 16u32;
        let mut noisy_normal = Vec::with_capacity((w * h * 4) as usize);
        let mut flat_normal = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let sign = if (x + y) % 2 == 0 { 1.0_f32 } else { -1.0_f32 };
                let nx = 0.75 * sign;
                let nz = (1.0 - nx * nx).sqrt();
                noisy_normal.extend_from_slice(&[
                    ((nx * 0.5 + 0.5) * 255.0).round() as u8,
                    128,
                    ((nz * 0.5 + 0.5) * 255.0).round() as u8,
                    255,
                ]);
                flat_normal.extend_from_slice(&[128, 128, 255, 255]);
            }
        }
        let (noisy_img, noisy_lengths) =
            build_normal_texture_image_from_raw(w, h, noisy_normal, true);
        let (_flat_img, flat_lengths) =
            build_normal_texture_image_from_raw(w, h, flat_normal, true);

        // Every renormalized mip texel stays close to unit length (~1.0), never crushed flat.
        let mip1_start = (w * h * 4) as usize;
        let mip1_end = mip1_start + ((w / 2) * (h / 2) * 4) as usize;
        let noisy_data = noisy_img.data.as_ref().unwrap();
        for px in noisy_data[mip1_start..mip1_end].as_chunks::<4>().0 {
            let nx = f32::from(px[0]) * (2.0 / 255.0) - 1.0;
            let ny = f32::from(px[1]) * (2.0 / 255.0) - 1.0;
            let nz = f32::from(px[2]) * (2.0 / 255.0) - 1.0;
            let len = (nx * nx + ny * ny + nz * nz).sqrt();
            assert!((len - 1.0).abs() < 0.03, "renormalized mip length={len}");
        }

        // Recorded average normal length shrinks for noisy normals and stays ~1.0 for flat.
        let noisy_len1 = noisy_lengths.sample_length(1, 0, 0, w / 2, h / 2);
        let flat_len1 = flat_lengths.sample_length(1, 0, 0, w / 2, h / 2);
        assert!(
            noisy_len1 < 0.75,
            "expected shrunk avg normal length, got {noisy_len1}"
        );
        assert!(
            flat_len1 > 0.99,
            "expected ~1.0 flat normal length, got {flat_len1}"
        );

        // Pairing ORM roughness with noisy normal lengths raises distant mip roughness, while flat
        // normals keep roughness unchanged.
        let base_r_u8 = (0.30 * 255.0_f32).round() as u8;
        let orm_raw: Vec<u8> = (0..(w * h))
            .flat_map(|_| [255, base_r_u8, 0, 255])
            .collect();
        let orm_noisy =
            build_orm_texture_image_from_raw(w, h, orm_raw.clone(), true, Some(&noisy_lengths));
        let orm_flat = build_orm_texture_image_from_raw(w, h, orm_raw, true, Some(&flat_lengths));
        let r_noisy_mip1 = orm_noisy.data.as_ref().unwrap()[mip1_start + 1];
        let r_flat_mip1 = orm_flat.data.as_ref().unwrap()[mip1_start + 1];
        assert!(
            r_noisy_mip1 > r_flat_mip1 + 35,
            "Toksvig AA must roughen noisy normal mips: noisy={r_noisy_mip1}, flat={r_flat_mip1}"
        );
        assert!((i16::from(r_flat_mip1) - i16::from(base_r_u8)).abs() <= 1);
    }

    #[test]
    fn compressed_bc7_dds_parses_slices_and_cuts_vram_4x() {
        // Construct a minimal valid DX10 BC7 1024x1024 DDS with 3 mip levels (1024, 512, 256).
        let w = 1024u32;
        let h = 1024u32;
        let mips = 3u32;
        let mip0_bytes = (w / 4) as usize * (h / 4) as usize * 16;
        let mip1_bytes = (w / 8) as usize * (h / 8) as usize * 16;
        let mip2_bytes = (w / 16) as usize * (h / 16) as usize * 16;
        let mut dds = vec![0u8; 148 + mip0_bytes + mip1_bytes + mip2_bytes];
        dds[0..4].copy_from_slice(b"DDS ");
        dds[4..8].copy_from_slice(&124u32.to_le_bytes());
        dds[12..16].copy_from_slice(&h.to_le_bytes());
        dds[16..20].copy_from_slice(&w.to_le_bytes());
        dds[28..32].copy_from_slice(&mips.to_le_bytes());
        dds[80..84].copy_from_slice(&0x4u32.to_le_bytes()); // DDPF_FOURCC
        dds[84..88].copy_from_slice(b"DX10");
        dds[128..132].copy_from_slice(&99u32.to_le_bytes()); // DXGI_FORMAT_BC7_UNORM_SRGB
        dds[132..136].copy_from_slice(&3u32.to_le_bytes()); // TEXTURE2D
        dds[140..144].copy_from_slice(&1u32.to_le_bytes()); // arraySize = 1

        let parsed = parse_compressed_dds(&dds, true, MAX_TEXTURE_DIM).expect("valid BC7 DDS");
        assert_eq!(parsed.format, TextureFormat::Bc7RgbaUnormSrgb);
        assert_eq!(parsed.width, 1024);
        assert_eq!(parsed.height, 1024);
        assert_eq!(parsed.mip_level_count, 3);

        // Slicing 1 top mip yields a 512x512 BC7 texture without decompressing.
        let (sw, sh, smips, sdata) = parsed.slice_from_mip(1).expect("slice");
        assert_eq!((sw, sh, smips), (512, 512, 2));
        assert_eq!(sdata.len(), mip1_bytes + mip2_bytes);

        // BC7 uses ~4× less VRAM than uncompressed RGBA8.
        let bc7_vram =
            estimate_texture_vram_bytes(2048, 2048, TextureFormat::Bc7RgbaUnormSrgb, true, 0);
        let rgba_vram =
            estimate_texture_vram_bytes(2048, 2048, TextureFormat::Rgba8UnormSrgb, true, 0);
        assert!(
            rgba_vram >= bc7_vram * 3 && bc7_vram * 5 >= rgba_vram,
            "expected ~4x compression: rgba={rgba_vram}, bc7={bc7_vram}"
        );

        // Truncated or non-multiple-of-4 DDS fails cleanly with None (no panic).
        assert!(parse_compressed_dds(&dds[..100], true, MAX_TEXTURE_DIM).is_none());
        assert!(parse_compressed_dds(&dds[..dds.len() - 1], true, MAX_TEXTURE_DIM).is_none());
    }

    #[test]
    fn texture_streaming_budget_hysteresis_and_classic_bypass() {
        let mut images = Assets::<Image>::default();
        let make_handle = |images: &mut Assets<Image>| {
            images.add(build_texture_image_from_raw(
                4,
                4,
                vec![128; 64],
                TextureFormat::Rgba8UnormSrgb,
                true,
            ))
        };

        let mut state = TextureStreamingState::default();
        // `nomipmaps` and `nopicmip` textures must NEVER be registered for streaming.
        let h_nomip = make_handle(&mut images);
        let h_nopic = make_handle(&mut images);
        state.register_entry(TextureStreamEntry {
            handle: h_nomip.clone(),
            vfs_path: "gfx/hud/icon".to_owned(),
            full_width: 2048,
            full_height: 2048,
            format: TextureFormat::Rgba8UnormSrgb,
            clamped: true,
            flags: TextureLoadFlags::ui(),
            mip_filter: MipFilterMode::LinearHighQuality,
            compressed_dds: false,
            current_mip_skip: 0,
            base_mip_skip: 2,
            lod_min_clamp: 0.0,
            bounds: Vec::new(),
            last_distance: 0.0,
            last_in_pvs: true,
            cooldown_remaining: 0.0,
            demoted_tail: None,
            in_flight_target_skip: None,
        });
        state.register_entry(TextureStreamEntry {
            handle: h_nopic.clone(),
            vfs_path: "textures/test/nopicmip".to_owned(),
            full_width: 2048,
            full_height: 2048,
            format: TextureFormat::Rgba8UnormSrgb,
            clamped: false,
            flags: TextureLoadFlags {
                allow_picmip: false,
                mipmaps: true,
            },
            mip_filter: MipFilterMode::LinearHighQuality,
            compressed_dds: false,
            current_mip_skip: 0,
            base_mip_skip: 2,
            lod_min_clamp: 0.0,
            bounds: Vec::new(),
            last_distance: 0.0,
            last_in_pvs: true,
            cooldown_remaining: 0.0,
            demoted_tail: None,
            in_flight_target_skip: None,
        });
        assert!(state.is_empty(), "nomipmaps/nopicmip must bypass streaming");

        // Register two 2048px HD textures starting at base_mip_skip = 2 (512px = ~1.33 MiB each).
        let h_near = make_handle(&mut images);
        let h_far = make_handle(&mut images);
        let mk_hd =
            |handle: Handle<Image>, path: &str, center: Vec3, cluster: i32| TextureStreamEntry {
                handle,
                vfs_path: path.to_owned(),
                full_width: 2048,
                full_height: 2048,
                format: TextureFormat::Rgba8UnormSrgb,
                clamped: false,
                flags: TextureLoadFlags::default(),
                mip_filter: MipFilterMode::LinearHighQuality,
                compressed_dds: false,
                current_mip_skip: 2,
                base_mip_skip: 2,
                lod_min_clamp: 0.0,
                bounds: vec![StreamSurfaceBound {
                    center,
                    radius: 64.0,
                    clusters: vec![cluster],
                }],
                last_distance: f32::INFINITY,
                last_in_pvs: false,
                cooldown_remaining: 0.0,
                demoted_tail: None,
                in_flight_target_skip: None,
            };
        state.register_entry(mk_hd(
            h_near.clone(),
            "textures/hd/near",
            Vec3::new(200.0, 0.0, 0.0),
            1,
        ));
        state.register_entry(mk_hd(
            h_far.clone(),
            "textures/hd/far",
            Vec3::new(400.0, 0.0, 0.0),
            2,
        ));

        // Tight budget: enough for ONE full 2K (~21.3 MiB) + ONE 512px (~1.33 MiB) = 24 MiB,
        // NOT two 2K textures (~42.6 MiB).
        let budget = 24 * 1024 * 1024;
        let actions = state.plan_frame_actions(Vec3::ZERO, 0.016, budget, true, |_| true);
        // Closest texture promotes to mip 0; second texture can only partially promote to mip 1
        // (~5.33 MiB) or stays at base because 21.3 + 5.33 = 26.6 MiB > 24 MiB!
        assert_eq!(
            actions,
            vec![StreamAction::Promote {
                asset_id: h_near.id(),
                target_skip: 0,
            }],
            "closest texture promotes strictly within VRAM budget"
        );
        state.mark_transition_complete(h_near.id(), 0);
        assert!(state.resident_vram_bytes() <= budget);
        assert_eq!(state.entry(h_near.id()).unwrap().lod_min_clamp, 0.0);

        // Hysteresis check: after cooldown fully expires (4 × 0.25s = 1.0s > 0.75s), oscillating at
        // 750u (between 640u promote & 896u demote) still causes ZERO transitions!
        for _ in 0..4 {
            let actions_hyst = state.plan_frame_actions(
                Vec3::new(200.0 + 64.0 + 750.0, 0.0, 0.0),
                0.25,
                budget,
                true,
                |_| true,
            );
            assert!(
                !actions_hyst
                    .iter()
                    .any(|a| matches!(a, StreamAction::Demote { asset_id, .. } if *asset_id == h_near.id())),
                "hysteresis band must prevent thrashing: {actions_hyst:?}"
            );
        }
        assert_eq!(state.entry(h_near.id()).unwrap().cooldown_remaining, 0.0);

        // Shrinking the VRAM budget below current residency forces immediate eviction of promoted
        // textures (even without waiting for cooldown).
        let tiny_budget = 8 * 1024 * 1024;
        let evict =
            state.plan_frame_actions(Vec3::new(200.0, 0.0, 0.0), 0.016, tiny_budget, true, |_| {
                true
            });
        assert_eq!(
            evict,
            vec![StreamAction::Demote {
                asset_id: h_near.id(),
                target_skip: 2,
            }]
        );
        state.mark_transition_complete(h_near.id(), 2);
        assert!(state.resident_vram_bytes() <= tiny_budget);

        // Disabling streaming (e.g. `r_textureStreaming 0` / Classic) restores demoted textures to mip 0.
        let restore = state.plan_frame_actions(Vec3::ZERO, 1.0, tiny_budget, false, |_| true);
        assert_eq!(restore.len(), 2);
        assert!(
            restore
                .iter()
                .all(|a| matches!(a, StreamAction::Promote { target_skip: 0, .. }))
        );
    }

    #[test]
    fn texture_streaming_cvars_and_budget_sanitization() {
        let mut reg = CvarRegistry::new();
        register_render_cvars(&mut reg);
        let default_state = RenderCvarState::from_registry(&reg);
        assert!(default_state.texture_streaming);
        assert_eq!(default_state.texture_vram_budget_mb, 0);

        reg.set("r_textureStreaming", "0").unwrap();
        reg.set("r_textureVramBudgetMb", "512").unwrap();
        let custom = RenderCvarState::from_registry(&reg);
        assert!(!custom.texture_streaming);
        assert_eq!(custom.texture_vram_budget_mb, 512);

        // Auto budget (`0`) resolves from hardware tier; out-of-range values clamp cleanly.
        assert_eq!(
            effective_texture_vram_budget_mb(0, HardwareTier::High),
            1024
        );
        assert_eq!(effective_texture_vram_budget_mb(0, HardwareTier::Mid), 512);
        assert_eq!(effective_texture_vram_budget_mb(0, HardwareTier::Low), 256);
        assert_eq!(
            effective_texture_vram_budget_mb(0, HardwareTier::Software),
            256
        );
        assert_eq!(sanitize_texture_vram_budget_mb(-5), 0);
        assert_eq!(
            sanitize_texture_vram_budget_mb(16),
            MIN_TEXTURE_VRAM_BUDGET_MB
        );
        assert_eq!(
            sanitize_texture_vram_budget_mb(99999),
            MAX_TEXTURE_VRAM_BUDGET_MB
        );
        assert_eq!(streaming_base_dim_for_budget_mb(256), 256);
        assert_eq!(streaming_base_dim_for_budget_mb(512), 512);
        assert_eq!(streaming_base_mip_skip(2048, 2048, 512), 2);
        assert_eq!(streaming_base_mip_skip(1024, 1024, 512), 1);
        assert_eq!(streaming_base_mip_skip(512, 512, 512), 0);
    }
}
