//! Texture image quality and brightness: CPU mip chains (ET:Legacy `R_MipMap`),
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
//! pass, SDR presets (Classic) grade in-shader so they keep the no-post-pass fast path.

use std::sync::LazyLock;

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::render::view::{ColorGrading, ColorGradingGlobal, ColorGradingSection};
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_shader::ShaderDef;
use image::{ImageFormat, RgbaImage};

use super::lighting::DEFAULT_LIGHTMAP_OVERBRIGHT;
use crate::ui::CvarStore;

/// Stock `r_mapOverBrightBits` default.
pub const DEFAULT_MAP_OVERBRIGHT_BITS: i32 = 2;

/// ET:Legacy renderer1's stock `r_gamma` (`tr_cvars.c`: `"1.3"`). The reference client applies
/// it through its gamma program even in windowed mode, so matching it is part of the stock look.
pub const DEFAULT_GAMMA: f32 = 1.3;
/// Highest supported anisotropy clamp (`r_ext_max_anisotropy`).
pub const MAX_ANISOTROPY: u16 = 16;
/// Maximum accepted texture dimension (width or height) for decoded/uploaded textures.
pub const MAX_TEXTURE_DIM: u32 = 4096;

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
    /// Descriptors are canonical (no per-texture label): every texture with the same
    /// address mode / mip presence / quality yields an identical descriptor, so the backend's
    /// sampler cache (wgpu-hal Vulkan / DX12) shares one sampler object between them instead of
    /// approaching `maxSamplerAllocationCount` across a multi-map campaign.
    #[must_use]
    pub fn sampler_descriptor(&self, clamped: bool, has_mips: bool) -> ImageSamplerDescriptor {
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
            label: None,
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

    /// Re-applies filtering/anisotropy to an already-created image, keeping its address mode.
    ///
    /// Returns `false` when the image's pixels already moved to the GPU
    /// (`RenderAssetUsages::RENDER_WORLD`): such an image cannot be re-extracted with a
    /// new sampler and must be decoded again instead.
    pub fn retune_image_sampler(&self, image: &mut Image) -> bool {
        if image.data.is_none() {
            return false;
        }
        let has_mips = image.texture_descriptor.mip_level_count > 1;
        let clamped = match &image.sampler {
            ImageSampler::Descriptor(desc) => desc.address_mode_u == ImageAddressMode::ClampToEdge,
            ImageSampler::Default => false,
        };
        image.sampler = ImageSampler::Descriptor(self.sampler_descriptor(clamped, has_mips));
        true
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

/// Appends mip levels `1..levels` into `data` (which already contains level 0 of `width × height`
/// pixels at `bpp` bytes per pixel) in place without intermediate `RgbaImage` allocations.
fn append_mip_chain_in_place_bpp(data: &mut Vec<u8>, width: u32, height: u32, bpp: usize) -> u32 {
    let levels = mip_level_count(width, height);
    let total = mip_chain_total_bytes_bpp(width, height, bpp);
    if let Some(extra) = total.checked_sub(data.len()) {
        data.reserve(extra);
    }
    let mut prev_start = 0usize;
    let mut w = width as usize;
    let mut h = height as usize;
    let mut prev_end = w.saturating_mul(h).saturating_mul(bpp);
    for _ in 1..levels {
        let nw = (w / 2).max(1);
        let nh = (h / 2).max(1);
        let next_bytes = nw.saturating_mul(nh).saturating_mul(bpp);
        data.resize(prev_end.saturating_add(next_bytes), 0);
        let (prev_buf, dst) = data.split_at_mut(prev_end);
        if bpp == 1 {
            downsample_half_slice_r8(&prev_buf[prev_start..prev_end], w, h, dst);
        } else {
            downsample_half_slice(&prev_buf[prev_start..prev_end], w, h, dst);
        }
        prev_start = prev_end;
        prev_end = prev_end.saturating_add(next_bytes);
        w = nw;
        h = nh;
    }
    levels
}

/// Builds a 2D [`Image`] from an owned pixel buffer `raw` (`Rgba8*` or 1-channel `R8Unorm`)
/// without cloning level 0, appending a CPU-generated mip chain directly into `raw` when
/// `mipmaps` is set. Invalid dimensions/lengths degrade safely to a valid `1×1` texture and
/// dimensions exceeding [`MAX_TEXTURE_DIM`] are downscaled before mip generation.
#[must_use]
pub fn build_texture_image_from_raw(
    width: u32,
    height: u32,
    mut raw: Vec<u8>,
    format: TextureFormat,
    mipmaps: bool,
) -> Image {
    let bpp = format_bytes_per_pixel(format);
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(bpp));
    if width == 0 || height == 0 || expected != Some(raw.len()) {
        return fallback_1x1_image(format, bpp);
    }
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
        let levels = append_mip_chain_in_place_bpp(&mut raw, w, h, bpp);
        image.texture_descriptor.mip_level_count = levels;
    }
    image.data = Some(raw);
    image
}

/// Builds a 2D [`Image`] from `rgba`, with a CPU-generated mip chain when `mipmaps` is set.
#[must_use]
pub fn build_texture_image(rgba: &RgbaImage, format: TextureFormat, mipmaps: bool) -> Image {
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
    build_texture_image_from_raw(width, height, data, format, mipmaps)
}

/// Maximum decode buffer allocation for untrusted VFS images (64 MiB).
const MAX_IMAGE_DECODE_ALLOC: u64 = 64 * 1024 * 1024;

static SRGB_TO_LINEAR_LUT: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|i| {
        let s = i as f32 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    })
});

/// Decodes an 8-bit sRGB channel value to linear `[0, 1]` using a precomputed LUT.
#[inline]
#[must_use]
pub(crate) fn srgb_u8_to_linear(v: u8) -> f32 {
    SRGB_TO_LINEAR_LUT[usize::from(v)]
}

/// Encodes a linear `[0, 1]` value with the IEC sRGB transfer function into an 8-bit code.
#[inline]
#[must_use]
pub(crate) fn linear_to_srgb_u8(v: f32) -> u8 {
    let l = if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let encoded = if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Smooth Hermite interpolation in `[0.0, 1.0]`.
#[inline]
#[must_use]
pub(crate) fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if (edge1 - edge0).abs() <= 1e-6 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn decode_image_with_format(
    bytes: &[u8],
    format: Option<ImageFormat>,
    max_dim: u32,
) -> Option<RgbaImage> {
    let mut reader = match format {
        Some(fmt) => image::ImageReader::with_format(std::io::Cursor::new(bytes), fmt),
        None => image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .ok()?,
    };
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(max_dim);
    limits.max_image_height = Some(max_dim);
    limits.max_alloc = Some(MAX_IMAGE_DECODE_ALLOC);
    reader.limits(limits);
    let rgba = reader.decode().ok()?.to_rgba8();
    if rgba.width() == 0 || rgba.height() == 0 || rgba.width() > max_dim || rgba.height() > max_dim
    {
        return None;
    }
    Some(rgba)
}

/// Decodes untrusted image bytes enforcing `max_dim` and a 64 MiB allocation cap.
///
/// Uses the filename extension from `path` first (TGA has no magic header) and falls back to
/// magic-byte sniffing.
#[must_use]
pub(crate) fn decode_image_with_limits(
    bytes: &[u8],
    path: &str,
    max_dim: u32,
) -> Option<RgbaImage> {
    if let Some((_, ext)) = path.rsplit_once('.')
        && let Some(fmt) = ImageFormat::from_extension(ext)
        && let Some(rgba) = decode_image_with_format(bytes, Some(fmt), max_dim)
    {
        return Some(rgba);
    }
    decode_image_with_format(bytes, None, max_dim)
}

/// Builds a clamped, trilinear-filtered GPU-only sRGB [`Image`] with a linear-space
/// alpha-weighted mipmap chain so transparent borders never develop dark halos.
#[must_use]
pub(crate) fn build_alpha_weighted_mip_image(rgba: &RgbaImage, anisotropy: u16) -> Image {
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        let mut img = Image::new(
            Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            vec![0, 0, 0, 0],
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::RENDER_WORLD,
        );
        img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
            label: None,
            address_mode_u: ImageAddressMode::ClampToEdge,
            address_mode_v: ImageAddressMode::ClampToEdge,
            address_mode_w: ImageAddressMode::ClampToEdge,
            mag_filter: ImageFilterMode::Linear,
            min_filter: ImageFilterMode::Linear,
            mipmap_filter: ImageFilterMode::Linear,
            anisotropy_clamp: anisotropy.clamp(1, MAX_ANISOTROPY),
            ..Default::default()
        });
        return img;
    }

    let levels = mip_level_count(width, height);
    let mut data = Vec::with_capacity(mip_chain_total_bytes(width, height));
    data.extend_from_slice(rgba.as_raw());
    let mut w = width;
    let mut h = height;
    let mut prev_start = 0usize;
    let mut prev_len = (w as usize) * (h as usize) * 4;
    let lut = &*SRGB_TO_LINEAR_LUT;

    for _ in 1..levels {
        let nw = (w / 2).max(1);
        let nh = (h / 2).max(1);
        let next_len = (nw as usize) * (nh as usize) * 4;
        let prev_end = prev_start + prev_len;
        data.resize(prev_end + next_len, 0);
        let (prev_buf, dst) = data.split_at_mut(prev_end);
        let src = &prev_buf[prev_start..prev_end];
        let max_x = (w as usize).saturating_sub(1);
        let max_y = (h as usize).saturating_sub(1);
        let stride = (w as usize) * 4;
        for y in 0..(nh as usize) {
            let y0 = (y * 2).min(max_y) * stride;
            let y1 = (y * 2 + 1).min(max_y) * stride;
            let drow = y * (nw as usize) * 4;
            for x in 0..(nw as usize) {
                let x0 = (x * 2).min(max_x) * 4;
                let x1 = (x * 2 + 1).min(max_x) * 4;
                let coords = [y0 + x0, y0 + x1, y1 + x0, y1 + x1];
                let mut a_sum = 0.0_f32;
                let mut lr = 0.0_f32;
                let mut lg = 0.0_f32;
                let mut lb = 0.0_f32;
                let mut ur = 0.0_f32;
                let mut ug = 0.0_f32;
                let mut ub = 0.0_f32;
                for idx in coords {
                    let a = f32::from(src[idx + 3]) / 255.0;
                    let r = lut[usize::from(src[idx])];
                    let g = lut[usize::from(src[idx + 1])];
                    let b = lut[usize::from(src[idx + 2])];
                    a_sum += a;
                    lr += r * a;
                    lg += g * a;
                    lb += b * a;
                    ur += r;
                    ug += g;
                    ub += b;
                }
                let d = drow + x * 4;
                if a_sum > 1e-4 {
                    let inv = 1.0 / a_sum;
                    dst[d] = linear_to_srgb_u8(lr * inv);
                    dst[d + 1] = linear_to_srgb_u8(lg * inv);
                    dst[d + 2] = linear_to_srgb_u8(lb * inv);
                } else {
                    dst[d] = linear_to_srgb_u8(ur * 0.25);
                    dst[d + 1] = linear_to_srgb_u8(ug * 0.25);
                    dst[d + 2] = linear_to_srgb_u8(ub * 0.25);
                }
                dst[d + 3] = (a_sum * 0.25 * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
        prev_start = prev_end;
        prev_len = next_len;
        w = nw;
        h = nh;
    }

    let mut image = Image::new_uninit(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.texture_descriptor.mip_level_count = levels;
    image.data = Some(data);
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: None,
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: anisotropy.clamp(1, MAX_ANISOTROPY),
        ..Default::default()
    });
    image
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
/// (HDR presets) or in-shader for SDR presets.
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
/// Textures whose pixels already live only on the GPU cannot take a new sampler in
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
        // Acceptance: distant floor textures no longer shimmer -> mip count above 1.
        let img = build_texture_image(&checker(256, 256), TextureFormat::Rgba8UnormSrgb, true);
        assert_eq!(img.texture_descriptor.mip_level_count, 9);
        let expected: usize = (0..9).map(|l| (256_usize >> l).pow(2) * 4).sum();
        assert_eq!(img.data.as_ref().map(Vec::len), Some(expected));

        let flat = build_texture_image(&checker(64, 64), TextureFormat::Rgba8UnormSrgb, false);
        assert_eq!(flat.texture_descriptor.mip_level_count, 1);
        assert_eq!(flat.data.as_ref().map(Vec::len), Some(64 * 64 * 4));
    }

    #[test]
    fn r8unorm_mip_chain_and_invalid_inputs_are_handled_safely() {
        // 1-channel R8Unorm height map mip chain.
        let raw_r8 = vec![128_u8; 16 * 8];
        let r8 = build_texture_image_from_raw(16, 8, raw_r8, TextureFormat::R8Unorm, true);
        assert_eq!(r8.texture_descriptor.size.width, 16);
        assert_eq!(r8.texture_descriptor.size.height, 8);
        assert_eq!(r8.texture_descriptor.mip_level_count, 5);
        assert_eq!(
            r8.data.as_ref().map(Vec::len),
            Some(16 * 8 + 8 * 4 + 4 * 2 + 2 + 1)
        );

        // Invalid 0-dimension or length-mismatched buffers degrade to a valid 1×1 texture.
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

        // Oversized textures are downscaled to <= MAX_TEXTURE_DIM before mip allocation.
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
}
