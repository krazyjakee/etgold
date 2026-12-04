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

use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use bevy::render::view::{ColorGrading, ColorGradingGlobal, ColorGradingSection};
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_shader::ShaderDef;

use super::lighting::DEFAULT_LIGHTMAP_OVERBRIGHT;
use crate::hardware_profile::HardwareTier;
use crate::ui::CvarStore;

mod dds;
mod disk_cache;
mod mips;
mod normals;
mod streaming;
use dds::bc_block_bytes;
pub use dds::{CompressedDdsImage, parse_compressed_dds, slice_uncompressed_mip_chain};
pub use disk_cache::{
    CACHED_TEX_FLAG_COMPRESSED_DDS, CACHED_TEX_FLAG_COSMETIC_SIDECAR, CACHED_TEX_FLAG_HAS_ALPHA,
    CACHED_TEX_FLAG_HAS_AUTHORED_METALLIC, CACHED_TEX_FLAG_ORM_OCCLUSION, CachedTextureEntry,
    CachedTextureKind, MAX_TEXTURE_CACHE_FILE_BYTES, TEXTURE_CACHE_FORMAT_VERSION,
    TEXTURE_CACHE_MAGIC, TEXTURE_CACHE_SUBDIR, TextureDiskCacheKey, decode_cached_texture,
    disk_cache_entry_exists, encode_cached_texture, hash_file_metadata_sig, hash_pbr_params,
    load_cached_texture, load_cached_texture_at_path, save_cached_texture,
    save_cached_texture_slice, texture_disk_cache_dir, texture_disk_cache_path,
};
pub(crate) use mips::mip_chain_total_bytes;
pub use mips::{
    apply_picmip, build_texture_image, build_texture_image_from_raw,
    build_texture_image_with_filter, build_texture_image_with_options, linear_to_srgb_u8,
    linear_to_srgb_u8_exact, mip_level_count, srgb_u8_to_linear,
};
use mips::{
    downsample_half_box, fallback_1x1_image, format_bytes_per_pixel, halve_to_max_texture_dim,
    mip_chain_total_bytes_bpp,
};
pub use normals::{
    NormalMipLengths, build_normal_texture_image_from_raw, build_orm_texture_image_from_raw,
};
pub use streaming::{
    PendingStreamRegistration, SidecarMapKind, StreamReloadSource, StreamSurfaceBound,
    StreamedMipTail, StreamedMipTailData, TextureStreamingState, update_texture_streaming_system,
};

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
/// Minimum seconds between opposite streaming transitions on one texture (zero-thrash hysteresis).
pub const STREAMING_COOLDOWN_SECS: f32 = 0.75;
/// CPU memory cap for compact reduced mip tails kept for instant zero-I/O demotions (64 MiB).
pub const STREAMING_COLD_TAIL_BUDGET_BYTES: usize = 64 * 1024 * 1024;
/// Minimum elapsed seconds between periodic texture-streaming replan ticks (~10 Hz, #99, #120).
pub const STREAMING_PLAN_INTERVAL_SECS: f32 = 0.1;
/// Camera translation distance (units) that triggers an immediate streaming replan (#99, #120).
pub const STREAMING_REPLAN_MOVE_DIST: f32 = 64.0;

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
    // #36 optional etgold-only `.glb` overrides beside `.md3`/`.mdc` static props
    ("cl_modelOverrides", "1"),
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
        let clamped = matches!(
            &image.sampler,
            ImageSampler::Descriptor(desc) if desc.address_mode_u == ImageAddressMode::ClampToEdge
        );
        image.sampler = ImageSampler::Descriptor(self.sampler_descriptor(clamped, has_mips));
        true
    }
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

/// Reduced resident base mip dimension cap for distant/off-PVS HD textures under `budget_mb` (#18).
#[must_use]
pub const fn streaming_base_dim_for_budget_mb(budget_mb: u32) -> u32 {
    if budget_mb <= 256 { 256 } else { 512 }
}

/// Maximum procedural PBR map dimension (`_n` / `_orm` / `_h`) for a VRAM budget in MiB (#120).
///
/// Tight VRAM budgets (`<= 256 MiB`) scale procedural PBR maps down to `256px` (4× lower VRAM);
/// higher budgets keep the `512px` ceiling.
#[must_use]
pub const fn procedural_pbr_max_dim_for_budget_mb(budget_mb: u32) -> u32 {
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

/// Returns `(capped_width, capped_height, cap_skips)` after halving until both axes fit
/// [`MAX_TEXTURE_DIM`].
#[must_use]
pub fn max_dim_cap_skips(width: u32, height: u32) -> (u32, u32, u32) {
    let (mut w, mut h) = (width, height);
    let mut skips = 0u32;
    while w > MAX_TEXTURE_DIM || h > MAX_TEXTURE_DIM {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
        skips += 1;
    }
    (w, h, skips)
}

/// Returns `(width, height)` after `skip_levels` halvings (never below `1×1` for non-zero inputs).
#[must_use]
pub const fn mip_dimensions_at_skip(width: u32, height: u32, skip_levels: u32) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (0, 0);
    }
    let shift = if skip_levels > 31 { 31 } else { skip_levels };
    let sw = width >> shift;
    let sh = height >> shift;
    (if sw == 0 { 1 } else { sw }, if sh == 0 { 1 } else { sh })
}

fn clamped_rgba_border_kind_direct(src: &[u8], w: usize, h: usize) -> (bool, bool) {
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

fn enforce_clamped_rgba_border_direct(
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

/// Downsamples `rgba` directly by `skip_levels` into a single level-0 buffer pre-sized for the
/// remaining mip chain (`skip_levels..1×1`), avoiding allocating or filtering discarded mips
/// `0..skip_levels-1` (#120).
fn downsample_rgba_direct(
    rgba: &image::RgbaImage,
    skip_levels: u32,
    srgb_linear_hq: bool,
    clamped: bool,
) -> (u32, u32, Vec<u8>) {
    let (w, h) = rgba.dimensions();
    let (sw, sh) = mip_dimensions_at_skip(w, h, skip_levels);
    if sw == 0 || sh == 0 {
        return (0, 0, Vec::new());
    }
    let (w_u, h_u, sw_u, sh_u) = (w as usize, h as usize, sw as usize, sh as usize);
    let raw = rgba.as_raw();
    let (border_transparent, border_black) = if clamped {
        clamped_rgba_border_kind_direct(raw, w_u, h_u)
    } else {
        (false, false)
    };
    let mut out = Vec::with_capacity(mip_chain_total_bytes_bpp(sw, sh, 4));
    out.resize(sw_u * sh_u * 4, 0);

    if srgb_linear_hq {
        const MIN_RGB_WEIGHT: f32 = 1.0 / 65_536.0;
        for dy in 0..sh_u {
            let y0 = (dy * h_u) / sh_u;
            let y1 = (((dy + 1) * h_u) / sh_u).max(y0 + 1).min(h_u);
            for dx in 0..sw_u {
                let x0 = (dx * w_u) / sw_u;
                let x1 = (((dx + 1) * w_u) / sw_u).max(x0 + 1).min(w_u);
                let mut r_acc = 0.0_f32;
                let mut g_acc = 0.0_f32;
                let mut b_acc = 0.0_f32;
                let mut a_acc = 0.0_f32;
                let mut w_acc = 0.0_f32;
                let mut count = 0.0_f32;
                for sy in y0..y1 {
                    let row = sy * w_u * 4;
                    for sx in x0..x1 {
                        let i = row + sx * 4;
                        let a = f32::from(raw[i + 3]) * (1.0 / 255.0);
                        let wgt = a.max(MIN_RGB_WEIGHT);
                        r_acc += srgb_u8_to_linear(raw[i]) * wgt;
                        g_acc += srgb_u8_to_linear(raw[i + 1]) * wgt;
                        b_acc += srgb_u8_to_linear(raw[i + 2]) * wgt;
                        a_acc += a;
                        w_acc += wgt;
                        count += 1.0;
                    }
                }
                let dst = (dy * sw_u + dx) * 4;
                if w_acc > 0.0 {
                    let inv_w = 1.0 / w_acc;
                    out[dst] = linear_to_srgb_u8(r_acc * inv_w);
                    out[dst + 1] = linear_to_srgb_u8(g_acc * inv_w);
                    out[dst + 2] = linear_to_srgb_u8(b_acc * inv_w);
                }
                out[dst + 3] = ((a_acc / count.max(1.0)) * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    } else {
        for dy in 0..sh_u {
            let y0 = (dy * h_u) / sh_u;
            let y1 = (((dy + 1) * h_u) / sh_u).max(y0 + 1).min(h_u);
            for dx in 0..sw_u {
                let x0 = (dx * w_u) / sw_u;
                let x1 = (((dx + 1) * w_u) / sw_u).max(x0 + 1).min(w_u);
                let mut r_sum = 0u32;
                let mut g_sum = 0u32;
                let mut b_sum = 0u32;
                let mut a_sum = 0u32;
                let mut count = 0u32;
                for sy in y0..y1 {
                    let row = sy * w_u * 4;
                    for sx in x0..x1 {
                        let i = row + sx * 4;
                        r_sum += u32::from(raw[i]);
                        g_sum += u32::from(raw[i + 1]);
                        b_sum += u32::from(raw[i + 2]);
                        a_sum += u32::from(raw[i + 3]);
                        count += 1;
                    }
                }
                let half = count / 2;
                let dst = (dy * sw_u + dx) * 4;
                out[dst] = ((r_sum + half) / count) as u8;
                out[dst + 1] = ((g_sum + half) / count) as u8;
                out[dst + 2] = ((b_sum + half) / count) as u8;
                out[dst + 3] = ((a_sum + half) / count) as u8;
            }
        }
    }

    if clamped {
        enforce_clamped_rgba_border_direct(&mut out, sw_u, sh_u, border_transparent, border_black);
    }
    (sw, sh, out)
}

/// Downsamples a tangent-space RGBA8 normal map directly by `skip_levels`, averaging unpacked
/// normal vectors and renormalizing each output texel (#120).
fn downsample_normal_rgba_direct(rgba: &image::RgbaImage, skip_levels: u32) -> (u32, u32, Vec<u8>) {
    let (w, h) = rgba.dimensions();
    let (sw, sh) = mip_dimensions_at_skip(w, h, skip_levels);
    if sw == 0 || sh == 0 {
        return (0, 0, Vec::new());
    }
    let (w_u, h_u, sw_u, sh_u) = (w as usize, h as usize, sw as usize, sh as usize);
    let raw = rgba.as_raw();
    let mut out = Vec::with_capacity(mip_chain_total_bytes_bpp(sw, sh, 4));
    out.resize(sw_u * sh_u * 4, 0);

    for dy in 0..sh_u {
        let y0 = (dy * h_u) / sh_u;
        let y1 = (((dy + 1) * h_u) / sh_u).max(y0 + 1).min(h_u);
        for dx in 0..sw_u {
            let x0 = (dx * w_u) / sw_u;
            let x1 = (((dx + 1) * w_u) / sw_u).max(x0 + 1).min(w_u);
            let mut sx_acc = 0.0_f32;
            let mut sy_acc = 0.0_f32;
            let mut sz_acc = 0.0_f32;
            for sy in y0..y1 {
                let row = sy * w_u * 4;
                for sx in x0..x1 {
                    let i = row + sx * 4;
                    let nx = f32::from(raw[i]) * (2.0 / 255.0) - 1.0;
                    let ny = f32::from(raw[i + 1]) * (2.0 / 255.0) - 1.0;
                    let nz = f32::from(raw[i + 2]) * (2.0 / 255.0) - 1.0;
                    let len = (nx * nx + ny * ny + nz * nz).sqrt();
                    if len > 1e-5 {
                        sx_acc += nx / len;
                        sy_acc += ny / len;
                        sz_acc += nz / len;
                    } else {
                        sz_acc += 1.0;
                    }
                }
            }
            let len = (sx_acc * sx_acc + sy_acc * sy_acc + sz_acc * sz_acc).sqrt();
            let (ux, uy, uz) = if len > 1e-5 {
                (sx_acc / len, sy_acc / len, sz_acc / len)
            } else {
                (0.0, 0.0, 1.0)
            };
            let dst = (dy * sw_u + dx) * 4;
            out[dst] = ((ux * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
            out[dst + 1] = ((uy * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
            out[dst + 2] = ((uz * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
            out[dst + 3] = 255;
        }
    }
    (sw, sh, out)
}

/// Downsamples the red channel of `rgba` directly by `skip_levels` into a single `R8Unorm` level-0
/// buffer pre-sized for the remaining mip chain (#120).
fn downsample_r8_direct(rgba: &image::RgbaImage, skip_levels: u32) -> (u32, u32, Vec<u8>) {
    let (w, h) = rgba.dimensions();
    let (sw, sh) = mip_dimensions_at_skip(w, h, skip_levels);
    if sw == 0 || sh == 0 {
        return (0, 0, Vec::new());
    }
    let (w_u, h_u, sw_u, sh_u) = (w as usize, h as usize, sw as usize, sh as usize);
    let raw = rgba.as_raw();
    let mut out = Vec::with_capacity(mip_chain_total_bytes_bpp(sw, sh, 1));
    out.resize(sw_u * sh_u, 0);

    for dy in 0..sh_u {
        let y0 = (dy * h_u) / sh_u;
        let y1 = (((dy + 1) * h_u) / sh_u).max(y0 + 1).min(h_u);
        for dx in 0..sw_u {
            let x0 = (dx * w_u) / sw_u;
            let x1 = (((dx + 1) * w_u) / sw_u).max(x0 + 1).min(w_u);
            let mut sum = 0u32;
            let mut count = 0u32;
            for sy in y0..y1 {
                let row = sy * w_u * 4;
                for sx in x0..x1 {
                    sum += u32::from(raw[row + sx * 4]);
                    count += 1;
                }
            }
            out[dy * sw_u + dx] = ((sum + count / 2) / count) as u8;
        }
    }
    (sw, sh, out)
}

/// Builds a 2D [`Image`] downsampled directly by `skip_levels` before generating mips, avoiding
/// allocating and computing discarded mips `0..skip_levels-1` (#120).
#[must_use]
pub fn build_downsampled_rgba_mip_image(
    rgba: &image::RgbaImage,
    format: TextureFormat,
    mipmaps: bool,
    clamped: bool,
    filter_mode: MipFilterMode,
    skip_levels: u32,
) -> Image {
    if rgba.width() == 0 || rgba.height() == 0 {
        return fallback_1x1_image(format, format_bytes_per_pixel(format));
    }
    let (_, _, cap_skips) = max_dim_cap_skips(rgba.width(), rgba.height());
    let total_skip = cap_skips.saturating_add(skip_levels);
    if total_skip == 0 {
        return build_texture_image_with_filter(rgba, format, mipmaps, clamped, filter_mode);
    }
    let srgb_linear_hq =
        format == TextureFormat::Rgba8UnormSrgb && filter_mode == MipFilterMode::LinearHighQuality;
    let (sw, sh, buf) = downsample_rgba_direct(rgba, total_skip, srgb_linear_hq, clamped);
    build_texture_image_with_options(sw, sh, buf, format, mipmaps, clamped, filter_mode)
}

/// Builds a tangent-space normal [`Image`] downsampled directly by `skip_levels` before generating
/// renormalized mips (plus [`NormalMipLengths`] in `LinearHighQuality` mode, #120).
#[must_use]
pub fn build_downsampled_normal_mip_image(
    rgba: &image::RgbaImage,
    mip_filter: MipFilterMode,
    skip_levels: u32,
) -> (Image, Option<NormalMipLengths>) {
    if rgba.width() == 0 || rgba.height() == 0 {
        return (fallback_1x1_image(TextureFormat::Rgba8Unorm, 4), None);
    }
    let (_, _, cap_skips) = max_dim_cap_skips(rgba.width(), rgba.height());
    let total_skip = cap_skips.saturating_add(skip_levels);
    let (sw, sh, buf) = if total_skip > 0 {
        downsample_normal_rgba_direct(rgba, total_skip)
    } else {
        let mut raw = Vec::with_capacity(mip_chain_total_bytes_bpp(rgba.width(), rgba.height(), 4));
        raw.extend_from_slice(rgba.as_raw());
        (rgba.width(), rgba.height(), raw)
    };
    if mip_filter == MipFilterMode::LinearHighQuality {
        let (image, lengths) = build_normal_texture_image_from_raw(sw, sh, buf, true);
        (image, Some(lengths))
    } else {
        let image = build_texture_image_with_options(
            sw,
            sh,
            buf,
            TextureFormat::Rgba8Unorm,
            true,
            false,
            mip_filter,
        );
        (image, None)
    }
}

/// Builds a linear glTF ORM [`Image`] downsampled directly by `skip_levels` before generating
/// mips (folding Toksvig variance from `normal_lengths` in `LinearHighQuality` mode, #120).
#[must_use]
pub fn build_downsampled_orm_mip_image(
    rgba: &image::RgbaImage,
    mip_filter: MipFilterMode,
    skip_levels: u32,
    normal_lengths: Option<&NormalMipLengths>,
) -> Image {
    if rgba.width() == 0 || rgba.height() == 0 {
        return fallback_1x1_image(TextureFormat::Rgba8Unorm, 4);
    }
    let (_, _, cap_skips) = max_dim_cap_skips(rgba.width(), rgba.height());
    let total_skip = cap_skips.saturating_add(skip_levels);
    let (sw, sh, buf) = if total_skip > 0 {
        downsample_rgba_direct(rgba, total_skip, false, false)
    } else {
        let mut raw = Vec::with_capacity(mip_chain_total_bytes_bpp(rgba.width(), rgba.height(), 4));
        raw.extend_from_slice(rgba.as_raw());
        (rgba.width(), rgba.height(), raw)
    };
    if mip_filter == MipFilterMode::LinearHighQuality {
        build_orm_texture_image_from_raw(sw, sh, buf, true, normal_lengths)
    } else {
        build_texture_image_with_options(
            sw,
            sh,
            buf,
            TextureFormat::Rgba8Unorm,
            true,
            false,
            mip_filter,
        )
    }
}

/// Builds a linear single-channel `R8Unorm` [`Image`] (height / occlusion sidecar) downsampled
/// directly by `skip_levels` before generating mips (#120).
#[must_use]
pub fn build_downsampled_r8_mip_image(rgba: &image::RgbaImage, skip_levels: u32) -> Image {
    if rgba.width() == 0 || rgba.height() == 0 {
        return fallback_1x1_image(TextureFormat::R8Unorm, 1);
    }
    let (_, _, cap_skips) = max_dim_cap_skips(rgba.width(), rgba.height());
    let total_skip = cap_skips.saturating_add(skip_levels);
    let (sw, sh, buf) = if total_skip > 0 {
        downsample_r8_direct(rgba, total_skip)
    } else {
        let mut raw = Vec::with_capacity(mip_chain_total_bytes_bpp(rgba.width(), rgba.height(), 1));
        raw.extend(rgba.pixels().map(|p| p[0]));
        (rgba.width(), rgba.height(), raw)
    };
    build_texture_image_with_options(
        sw,
        sh,
        buf,
        TextureFormat::R8Unorm,
        true,
        false,
        MipFilterMode::ClassicBox,
    )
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
    /// `cl_modelOverrides`: render optional `.glb` overrides beside static `.md3`/`.mdc` props
    /// (#36); set to `0` to fall back to the `.md3`/`.mdc` for comparison.
    pub model_overrides: bool,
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
            model_overrides: true,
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
            model_overrides: i("cl_modelOverrides", 1) != 0,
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

#[cfg(test)]
mod tests;
