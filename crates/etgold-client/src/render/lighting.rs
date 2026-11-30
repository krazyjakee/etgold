//! Hybrid Lighting Pipeline: baked IBSP v47 HDR lightmaps, volumetric lightgrid sampling,
//! real-time directional sun with Cascaded Shadow Maps, and budgeted static point lights.

use std::borrow::Cow;

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::RenderLayers;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::light::DirectionalLightShadowMap;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_bsp::{BspEntity, BspLightmap, BspMap, LIGHTMAP_HEIGHT, LIGHTMAP_WIDTH};
use etgold_shader::{ShaderLibrary, SunLightDef};
use etgold_vfs::Vfs;
use image::{ImageFormat, RgbaImage};

use super::bsp_loader::{
    ImageSink, LoadedMapAssets, PvsCluster, PvsCullByLayers, all_scene_layers,
};
use super::coords::{bevy_to_et_pos, et_to_bevy_normal, et_to_bevy_pos};
use super::material::{
    LightgridVariantKey, ModelMaterialCache, Q3EnhancedMaterial, Q3MaterialAnimations,
};
use super::models::ModelMaterial;
use super::presets::RenderSettings;
use super::visual_lab::VisualLabConfig;

/// Default gamma-space lightmap / vertex-light overbright multiplier: ET:Legacy shifts lightmap
/// and vertex-colour bytes left by `r_mapOverBrightBits - tr.overbrightBits` (stock `2 - 0`)
/// in `R_ColorShiftLightingBytes`, i.e. `x4`, normalising by colour instead of saturating.
pub const DEFAULT_LIGHTMAP_OVERBRIGHT: f32 = 4.0;

/// Maximum number of static world point lights spawned from BSP entities at Ultra quality.
pub const MAX_STATIC_POINT_LIGHTS: usize = 32;

/// Render layer seen by no camera, only by the map sun's CSM cascades: the merged depth-only
/// world shadow casters ([`super::bsp_loader::SunShadowCasterBatch`], #213) live here, so the
/// per-material world batches can skip the shadow passes.
pub const SUN_SHADOW_CASTER_LAYER: usize = 27;

/// Render layers of the map sun: the main scene view (layer `0`, which also selects the views
/// it lights and the dynamic shadow casters) plus [`SUN_SHADOW_CASTER_LAYER`].
#[must_use]
pub fn sun_render_layers() -> RenderLayers {
    RenderLayers::from_layers(&[0, SUN_SHADOW_CASTER_LAYER])
}

/// Marker component for all entities spawned as part of the currently loaded map so they can
/// be cleanly despawned on map change.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct MapEntity;

/// Component attached to the map's primary directional sun light storing its calibrated base
/// illuminance for live preset scaling.
#[derive(Component, Debug, Clone, Copy)]
pub struct MapSunLight {
    /// Calibrated base illuminance in lux before preset multiplier.
    pub base_illuminance: f32,
}

/// Component attached to static world atmospheric point lights with their priority budget rank.
#[derive(Component, Debug, Clone, Copy)]
pub struct MapPointLight {
    /// Priority rank (`0` = highest priority); hidden when `budget_rank >= preset.max_point_lights`.
    /// Re-ranked by proximity on night maps (`render::night::night_lamp_budget_system`).
    pub budget_rank: usize,
    /// Static load-time priority rank ([`Self::budget_rank`] is restored to it outside night).
    pub static_rank: usize,
    /// True when sourced from a fire/flame/torch/campfire entity (eligible for Visual Lab flicker, `#191`).
    pub is_fire: bool,
    /// Unmodulated base luminous power in lumens.
    pub base_intensity: f32,
    /// Unmodulated base light colour.
    pub base_color: Color,
    /// Deterministic per-entity phase offset for organic flame flicker.
    pub flicker_phase: f32,
}

/// Convert a single gamma-encoded Quake 3 lightmap / vertex-light RGB8 texel into linear RGB.
///
/// Mirrors ET:Legacy `R_ColorShiftLightingBytes`: the byte colour is scaled by
/// `overbright_scale` **in gamma space** (stock `x4`) and, when a channel overflows 255, the
/// whole colour is normalised by its maximum (hue preserved, never saturated to white). The
/// result is then linearised, so `texture_linear * light_linear` reproduces ET's gamma-space
/// `texture * lightmap` modulation exactly (up to the 2.2 power approximation of sRGB). A unit
/// material exposure therefore matches the stock renderer; values never exceed `1.0`.
#[inline]
#[must_use]
pub fn lightmap_texel_to_linear_hdr(rgb: [u8; 3], overbright_scale: f32) -> [f32; 3] {
    let scale = if overbright_scale.is_finite() {
        overbright_scale.max(0.0)
    } else {
        DEFAULT_LIGHTMAP_OVERBRIGHT
    };
    let mut c = [
        f32::from(rgb[0]) * scale,
        f32::from(rgb[1]) * scale,
        f32::from(rgb[2]) * scale,
    ];
    let max = c[0].max(c[1]).max(c[2]);
    if max > 255.0 {
        let norm = 255.0 / max;
        for v in &mut c {
            *v *= norm;
        }
    }
    c.map(|v| (v / 255.0).clamp(0.0, 1.0).powf(2.2))
}

/// Maximum linear HDR peak returned by [`lightmap_texel_to_linear_hdr_unclamped`] for strongly
/// overbright Q3Map2 lightmap texels (`#11`). Keeps sunlit snow and desert sandstone punchy above
/// `1.0` for HDR tonemapping without blowing out diffuse albedo or triggering bloom on walls.
pub const LIGHTMAP_HDR_MAX_PEAK: f32 = 1.55;

/// Half-saturation overflow excess (`max / 255 - 1`) for the smooth HDR overbright headroom curve
/// in [`lightmap_texel_to_linear_hdr_unclamped`] (`#11`).
const LIGHTMAP_HDR_OVERBRIGHT_KNEE: f32 = 1.25;

/// Convert a single gamma-encoded Quake 3 lightmap RGB8 texel into linear HDR RGB, preserving
/// hue and real HDR headroom above `1.0` (up to [`LIGHTMAP_HDR_MAX_PEAK`]) when `overbright_scale`
/// overflows `255` (`#11`).
///
/// Below the `255` overflow point (shadows and midtones), this is identical to
/// [`lightmap_texel_to_linear_hdr`]. Above `255`, the hue-normalized SDR base color is scaled by
/// a smooth monotonic factor in `(1.0, LIGHTMAP_HDR_MAX_PEAK)` so sunlit snow and sandstone keep
/// real HDR dynamic range in `ET Gold`, while `Classic` (`Q3_FLAG_ET_GAMMA_LIGHT`) divides out
/// `max > 1.0` in `q3_enhanced.wgsl` to stay bit-faithful to stock ET:Legacy.
#[inline]
#[must_use]
pub fn lightmap_texel_to_linear_hdr_unclamped(rgb: [u8; 3], overbright_scale: f32) -> [f32; 3] {
    let scale = if overbright_scale.is_finite() {
        overbright_scale.max(0.0)
    } else {
        DEFAULT_LIGHTMAP_OVERBRIGHT
    };
    let c = [
        f32::from(rgb[0]) * scale,
        f32::from(rgb[1]) * scale,
        f32::from(rgb[2]) * scale,
    ];
    let max = c[0].max(c[1]).max(c[2]);
    if max <= 255.0 {
        return c.map(|v| (v / 255.0).clamp(0.0, 1.0).powf(2.2));
    }
    let norm = 255.0 / max;
    let base = c.map(|v| ((v * norm) / 255.0).clamp(0.0, 1.0).powf(2.2));
    let excess = (max / 255.0 - 1.0).max(0.0);
    let headroom =
        1.0 + (LIGHTMAP_HDR_MAX_PEAK - 1.0) * (excess / (excess + LIGHTMAP_HDR_OVERBRIGHT_KNEE));
    base.map(|v| v * headroom)
}

/// Encode an IEEE 754 `f32` into an IEEE 754 binary16 (`f16`) bit pattern for `Rgba16Float`
/// GPU textures without requiring an external crate.
#[must_use]
pub fn f32_to_f16_bits(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mantissa = bits & 0x007F_FFFF;

    if exp == 255 {
        // Inf or NaN
        return if mantissa == 0 {
            sign | 0x7C00
        } else {
            sign | 0x7E00 | ((mantissa >> 13) as u16).max(1)
        };
    }

    let unbiased = exp - 127;
    if unbiased > 15 {
        // Overflow -> clamp to max finite f16 (65504.0) to avoid HDR infinities in lightmaps.
        return sign | 0x7BFF;
    }
    if unbiased < -14 {
        // Subnormal or underflow to zero.
        if unbiased < -24 {
            return sign;
        }
        let full_mantissa = mantissa | 0x0080_0000;
        let shift = (-14 - unbiased) as u32 + 13;
        let sub = (full_mantissa >> shift) as u16;
        return sign | sub;
    }

    let half_exp = ((unbiased + 15) as u16) << 10;
    let half_mantissa = (mantissa >> 13) as u16;
    // Round-to-nearest-even for the truncated lower 13 bits.
    let round_bit = (mantissa >> 12) & 1;
    let sticky = mantissa & 0x0FFF;
    let rounded = if round_bit == 1 && (sticky != 0 || (half_mantissa & 1) == 1) {
        (half_exp | half_mantissa).wrapping_add(1)
    } else {
        half_exp | half_mantissa
    };
    sign | rounded
}

/// Encodes a linear `[0, 1]` value with the exact sRGB transfer function into an 8-bit code.
///
/// Lightmaps are stored as `Rgba8UnormSrgb` (#213): the GPU's hardware sRGB decode returns the
/// linear value of [`lightmap_texel_to_linear_hdr`] (which never exceeds `1.0`) at half the
/// VRAM and texture bandwidth of `Rgba16Float`, filtered in linear space exactly like before.
#[inline]
#[must_use]
pub fn linear_to_srgb_u8(linear: f32) -> u8 {
    let l = if linear.is_finite() {
        linear.clamp(0.0, 1.0)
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

/// Appends one RGB8 lightmap texel as an `Rgba8UnormSrgb` pixel (see [`linear_to_srgb_u8`]).
#[inline]
fn push_lightmap_texel(bytes: &mut Vec<u8>, rgb: [u8; 3], overbright_scale: f32) {
    let linear = lightmap_texel_to_linear_hdr(rgb, overbright_scale);
    bytes.extend_from_slice(&[
        linear_to_srgb_u8(linear[0]),
        linear_to_srgb_u8(linear[1]),
        linear_to_srgb_u8(linear[2]),
        255,
    ]);
}

/// `Rgba8UnormSrgb` pixels of a 128×128 IBSP lightmap slab (missing texels are white).
fn bsp_lightmap_srgb_bytes(lightmap: &BspLightmap, overbright_scale: f32) -> Vec<u8> {
    let pixel_count = LIGHTMAP_WIDTH * LIGHTMAP_HEIGHT;
    let mut bytes = Vec::with_capacity(pixel_count * 4);
    for idx in 0..pixel_count {
        let base = idx * 3;
        let rgb = match lightmap.data.get(base..base + 3) {
            Some(px) => [px[0], px[1], px[2]],
            None => [255, 255, 255],
        };
        push_lightmap_texel(&mut bytes, rgb, overbright_scale);
    }
    bytes
}

/// Linear clamp-to-edge sampler shared by every lightmap image / atlas page (canonical, no
/// per-image label, so the backend shares one sampler object, #204).
fn lightmap_sampler(_label: &str) -> ImageSampler {
    ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: None,
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        ..Default::default()
    })
}

/// Byte stride of an `Rgba16Float` pixel (`4 × 2` bytes).
const F16_BYTES_PER_PIXEL: usize = 8;

/// `Rgba16Float` little-endian encoding of `(1.0, 1.0, 1.0, 1.0)` (`0x3C00` per channel).
const F16_WHITE_PIXEL: [u8; F16_BYTES_PER_PIXEL] = [0x00, 0x3C, 0x00, 0x3C, 0x00, 0x3C, 0x00, 0x3C];

/// Appends one RGB8 lightmap texel as an `Rgba16Float` pixel with un-clamped HDR overbright
/// headroom (see [`lightmap_texel_to_linear_hdr_unclamped`], `#11`).
#[inline]
fn push_lightmap_texel_f16(bytes: &mut Vec<u8>, rgb: [u8; 3], overbright_scale: f32) {
    let linear = lightmap_texel_to_linear_hdr_unclamped(rgb, overbright_scale);
    let one = f32_to_f16_bits(1.0);
    for bits in [
        f32_to_f16_bits(linear[0]),
        f32_to_f16_bits(linear[1]),
        f32_to_f16_bits(linear[2]),
        one,
    ] {
        bytes.extend_from_slice(&bits.to_le_bytes());
    }
}

/// `Rgba16Float` pixels of a 128×128 IBSP lightmap slab (missing texels are unit white).
fn bsp_lightmap_f16_bytes(lightmap: &BspLightmap, overbright_scale: f32) -> Vec<u8> {
    let pixel_count = LIGHTMAP_WIDTH * LIGHTMAP_HEIGHT;
    let mut bytes = Vec::with_capacity(pixel_count * F16_BYTES_PER_PIXEL);
    for idx in 0..pixel_count {
        let base = idx * 3;
        let rgb = match lightmap.data.get(base..base + 3) {
            Some(px) => [px[0], px[1], px[2]],
            None => [255, 255, 255],
        };
        push_lightmap_texel_f16(&mut bytes, rgb, overbright_scale);
    }
    bytes
}

/// Builds an `Rgba16Float` HDR lightmap [`Image`] from encoded half-float pixels (`#11`).
fn lightmap_hdr_image(width: u32, height: u32, bytes: Vec<u8>, label: &str) -> Image {
    let mut image = Image::new(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        bytes,
        TextureFormat::Rgba16Float,
        // Lightmaps are never read back on the CPU: drop the main-world copy after upload (#204).
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = lightmap_sampler(label);
    image
}

/// Builds an `Rgba8UnormSrgb` lightmap [`Image`] from encoded pixels.
fn lightmap_image(width: u32, height: u32, bytes: Vec<u8>, label: &str) -> Image {
    let mut image = Image::new(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        bytes,
        TextureFormat::Rgba8UnormSrgb,
        // Lightmaps are never read back on the CPU: drop the main-world copy after upload (#204).
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = lightmap_sampler(label);
    image
}

/// Decode a single 128×128 IBSP v47 RGB8 [`BspLightmap`] slab into a filterable
/// `Rgba8UnormSrgb` Bevy [`Image`] (hardware-decoded to linear) with linear clamp-to-edge
/// sampling.
#[must_use]
pub fn decode_bsp_lightmap(lightmap: &BspLightmap, overbright_scale: f32) -> Image {
    lightmap_image(
        LIGHTMAP_WIDTH as u32,
        LIGHTMAP_HEIGHT as u32,
        bsp_lightmap_srgb_bytes(lightmap, overbright_scale),
        "bsp_lightmap_sampler",
    )
}

/// Maximum number of external `maps/<map>/lm_XXXX.*` lightmaps scanned for an untrusted BSP
/// (#360). Stock W:ET maps use far fewer than 100.
pub const MAX_EXTERNAL_LIGHTMAPS: usize = 1024;

/// Maximum source dimension accepted when decoding an external lightmap before downscaling to
/// [`MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM`] (#360).
const MAX_EXTERNAL_LIGHTMAP_SOURCE_DIM: u32 = MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM * 2;

/// Decoder allocation cap (64 MiB) for a single untrusted external lightmap (#360).
const MAX_EXTERNAL_LIGHTMAP_DECODE_ALLOC: u64 = 64 * 1024 * 1024;

/// Ensures an external lightmap does not exceed [`MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM`] on either axis,
/// downscaling proportionally when oversized (#360).
fn cap_external_lightmap_rgba(rgba: RgbaImage) -> RgbaImage {
    let (w, h) = rgba.dimensions();
    if w <= MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM && h <= MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM {
        return rgba;
    }
    let scale = f64::from(MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM) / f64::from(w.max(h));
    let nw = ((f64::from(w) * scale).round() as u32).clamp(1, MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
    let nh = ((f64::from(h) * scale).round() as u32).clamp(1, MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
    image::imageops::resize(&rgba, nw, nh, image::imageops::FilterType::Triangle)
}

/// Decodes an external lightmap from untrusted `.pk3` bytes with explicit dimension and memory
/// limits, downscaling to [`MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM`] if needed (#360).
fn decode_external_lightmap_rgba(bytes: &[u8], fmt: ImageFormat) -> Option<RgbaImage> {
    let make_limits = || {
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_EXTERNAL_LIGHTMAP_SOURCE_DIM);
        limits.max_image_height = Some(MAX_EXTERNAL_LIGHTMAP_SOURCE_DIM);
        limits.max_alloc = Some(MAX_EXTERNAL_LIGHTMAP_DECODE_ALLOC);
        limits
    };
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), fmt);
    reader.limits(make_limits());
    let img = reader
        .decode()
        .or_else(|_| {
            let mut guessed = image::ImageReader::new(std::io::Cursor::new(bytes))
                .with_guessed_format()
                .map_err(image::ImageError::IoError)?;
            guessed.limits(make_limits());
            guessed.decode()
        })
        .ok()?;
    Some(cap_external_lightmap_rgba(img.to_rgba8()))
}

/// Encodes an [`RgbaImage`] into `(width, height, Rgba8UnormSrgb)` bytes, downscaling if either
/// dimension exceeds [`MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM`] and using checked buffer sizing (#360).
fn rgba_lightmap_srgb_bytes(rgba: &RgbaImage, overbright_scale: f32) -> (u32, u32, Vec<u8>) {
    let downscaled;
    let src = if rgba.width() > MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM
        || rgba.height() > MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM
    {
        let scale =
            f64::from(MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM) / f64::from(rgba.width().max(rgba.height()));
        let nw = ((f64::from(rgba.width()) * scale).round() as u32)
            .clamp(1, MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
        let nh = ((f64::from(rgba.height()) * scale).round() as u32)
            .clamp(1, MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
        downscaled = image::imageops::resize(rgba, nw, nh, image::imageops::FilterType::Triangle);
        &downscaled
    } else {
        rgba
    };
    let width = src.width().clamp(1, MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
    let height = src.height().clamp(1, MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
    let Some(byte_len) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return (1, 1, vec![255; 4]);
    };
    let mut bytes = Vec::with_capacity(byte_len);
    for px in src.pixels() {
        push_lightmap_texel(&mut bytes, [px[0], px[1], px[2]], overbright_scale);
    }
    // Degenerate (0-sized) sources still yield a valid 1×1 white texel.
    bytes.resize(byte_len, 255);
    (width, height, bytes)
}

/// Encodes an [`RgbaImage`] into `(width, height, Rgba16Float)` bytes with un-clamped HDR
/// overbright headroom (`#11`), downscaling if either dimension exceeds
/// [`MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM`] and using checked buffer sizing (`#360`).
fn rgba_lightmap_f16_bytes(rgba: &RgbaImage, overbright_scale: f32) -> (u32, u32, Vec<u8>) {
    let downscaled;
    let src = if rgba.width() > MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM
        || rgba.height() > MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM
    {
        let scale =
            f64::from(MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM) / f64::from(rgba.width().max(rgba.height()));
        let nw = ((f64::from(rgba.width()) * scale).round() as u32)
            .clamp(1, MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
        let nh = ((f64::from(rgba.height()) * scale).round() as u32)
            .clamp(1, MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
        downscaled = image::imageops::resize(rgba, nw, nh, image::imageops::FilterType::Triangle);
        &downscaled
    } else {
        rgba
    };
    let width = src.width().clamp(1, MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
    let height = src.height().clamp(1, MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
    let Some(byte_len) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(F16_BYTES_PER_PIXEL))
    else {
        return (1, 1, F16_WHITE_PIXEL.to_vec());
    };
    let mut bytes = Vec::with_capacity(byte_len);
    for px in src.pixels() {
        push_lightmap_texel_f16(&mut bytes, [px[0], px[1], px[2]], overbright_scale);
    }
    // Degenerate (0-sized) sources still yield a valid 1×1 unit-white half-float texel.
    while bytes.len() + F16_BYTES_PER_PIXEL <= byte_len {
        bytes.extend_from_slice(&F16_WHITE_PIXEL);
    }
    bytes.truncate(byte_len);
    (width, height, bytes)
}

/// Decode an arbitrary-resolution RGB/RGBA external lightmap image (such as W:ET's
/// `maps/<map>/lm_0000.tga` 512×512 lightmaps) into an `Rgba8UnormSrgb` Bevy [`Image`].
#[must_use]
pub fn decode_rgba_lightmap(rgba: &RgbaImage, overbright_scale: f32) -> Image {
    let (width, height, bytes) = rgba_lightmap_srgb_bytes(rgba, overbright_scale);
    lightmap_image(width, height, bytes, "bsp_external_lightmap_sampler")
}

/// Internal 128×128 lightmap tiles per atlas page row (`16 × 128 = 2048` px, the WebGL2 /
/// downlevel `max_texture_dimension_2d` floor).
pub const LIGHTMAP_ATLAS_TILES_PER_ROW: usize = 16;
/// Internal lightmap tiles per atlas page (`2048 × 2048`).
pub const LIGHTMAP_ATLAS_TILES_PER_PAGE: usize =
    LIGHTMAP_ATLAS_TILES_PER_ROW * LIGHTMAP_ATLAS_TILES_PER_ROW;

/// Placement of one BSP `lightmap_num` inside [`MapLightmaps::pages`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LightmapTile {
    /// Index into [`MapLightmaps::pages`].
    pub page: usize,
    /// Normalised rectangle of the lightmap inside its page (`0..1`).
    pub uv_rect: Rect,
    /// Half-texel inset in tile-local UV space (`0.5 / tile_w`, `0.5 / tile_h`) used to clamp
    /// [`Self::remap`] away from neighbouring atlas tiles (#364).
    pub inset: Vec2,
}

impl LightmapTile {
    /// Half-texel inset in tile-local UV space for a `width × height` tile.
    #[inline]
    #[must_use]
    pub fn half_texel_inset(width: u32, height: u32) -> Vec2 {
        Vec2::new(0.5 / width.max(1) as f32, 0.5 / height.max(1) as f32)
    }

    /// Maps a face lightmap coordinate (`UV_1`, relative to its own lightmap) into page space,
    /// clamping to `[self.inset, 1.0 - self.inset]` so bilinear filtering never samples across
    /// neighbouring atlas tile seams (#364).
    #[inline]
    #[must_use]
    pub fn remap(&self, uv: Vec2) -> Vec2 {
        let inset = self.inset.clamp(Vec2::ZERO, Vec2::splat(0.5));
        let lo = inset;
        let hi = Vec2::ONE - inset;
        let clamped = Vec2::new(
            if uv.x.is_finite() {
                uv.x.clamp(lo.x, hi.x)
            } else {
                0.5
            },
            if uv.y.is_finite() {
                uv.y.clamp(lo.y, hi.y)
            } else {
                0.5
            },
        );
        self.uv_rect.min + clamped * self.uv_rect.size()
    }
}

/// Map lightmaps packed into atlas pages (#213): both embedded 128×128 slabs and external
/// W:ET `lm_XXXX` images (typically 256×256–512×512) are packed into 2048×2048-capped atlas
/// pages so world batches no longer split per lightmap.
#[derive(Debug, Clone, Default)]
pub struct MapLightmaps {
    /// GPU lightmap pages.
    pub pages: Vec<Handle<Image>>,
    /// Placement of each BSP `lightmap_num`.
    pub tiles: Vec<LightmapTile>,
}

impl MapLightmaps {
    /// Placement of BSP lightmap `lightmap_num`, if decoded.
    #[must_use]
    pub fn tile(&self, lightmap_num: i32) -> Option<LightmapTile> {
        usize::try_from(lightmap_num)
            .ok()
            .and_then(|idx| self.tiles.get(idx).copied())
    }

    /// Number of decoded BSP lightmaps.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tiles.len()
    }

    /// Returns `true` when the map has no decoded lightmaps.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }
}

/// One packed atlas page: `(width, height, Rgba8UnormSrgb pixels)`.
pub type LightmapAtlasPage = (u32, u32, Vec<u8>);

/// Packs fixed 128×128 lightmap slabs with arbitrary `bpp` (`4` for `Rgba8UnormSrgb`, `8` for
/// `Rgba16Float`) into 2048²-capped atlas pages initialized with `fill_pixel`.
fn pack_lightmap_atlas_with_bpp(
    slabs: &[Vec<u8>],
    bpp: usize,
    fill_pixel: &[u8],
) -> (Vec<LightmapAtlasPage>, Vec<LightmapTile>) {
    const TILE: usize = LIGHTMAP_WIDTH;
    let mut pages = Vec::new();
    let mut tiles = Vec::with_capacity(slabs.len());
    for (page_idx, chunk) in slabs.chunks(LIGHTMAP_ATLAS_TILES_PER_PAGE).enumerate() {
        let cols = chunk.len().min(LIGHTMAP_ATLAS_TILES_PER_ROW);
        let rows = chunk.len().div_ceil(LIGHTMAP_ATLAS_TILES_PER_ROW);
        let (width, height) = (cols * TILE, rows * LIGHTMAP_HEIGHT);
        let mut pixels = Vec::with_capacity(width * height * bpp);
        for _ in 0..(width * height) {
            pixels.extend_from_slice(fill_pixel);
        }
        let row_bytes = TILE * bpp;
        for (i, slab) in chunk.iter().enumerate() {
            let col = i % LIGHTMAP_ATLAS_TILES_PER_ROW;
            let row = i / LIGHTMAP_ATLAS_TILES_PER_ROW;
            for y in 0..LIGHTMAP_HEIGHT {
                let src = y * row_bytes;
                let dst = ((row * LIGHTMAP_HEIGHT + y) * width + col * TILE) * bpp;
                if let (Some(s), Some(d)) = (
                    slab.get(src..src + row_bytes),
                    pixels.get_mut(dst..dst + row_bytes),
                ) {
                    d.copy_from_slice(s);
                }
            }
            let min = Vec2::new(
                (col * TILE) as f32 / width as f32,
                (row * LIGHTMAP_HEIGHT) as f32 / height as f32,
            );
            let max = Vec2::new(
                ((col + 1) * TILE) as f32 / width as f32,
                ((row + 1) * LIGHTMAP_HEIGHT) as f32 / height as f32,
            );
            tiles.push(LightmapTile {
                page: page_idx,
                uv_rect: Rect::from_corners(min, max),
                inset: LightmapTile::half_texel_inset(
                    LIGHTMAP_WIDTH as u32,
                    LIGHTMAP_HEIGHT as u32,
                ),
            });
        }
        pages.push((width as u32, height as u32, pixels));
    }
    (pages, tiles)
}

/// Packs `slabs` (encoded 128×128 `Rgba8UnormSrgb` pixel buffers) into atlas page images,
/// returning the pages and each slab's tile placement.
#[must_use]
pub fn pack_lightmap_atlas(slabs: &[Vec<u8>]) -> (Vec<LightmapAtlasPage>, Vec<LightmapTile>) {
    pack_lightmap_atlas_with_bpp(slabs, 4, &[255_u8; 4])
}

/// Maximum dimension of a packed external lightmap atlas page (matches the 16 × 128 = 2048 px
/// floor used for embedded IBSP slabs).
pub const MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM: u32 =
    (LIGHTMAP_ATLAS_TILES_PER_ROW * LIGHTMAP_WIDTH) as u32;

/// Sanitizes one raw `(width, height, bytes)` atlas input so every tile stays within
/// [`MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM`] without unchecked allocation (#360).
fn sanitize_atlas_input_with_bpp<'a>(
    w: u32,
    h: u32,
    bytes: &'a [u8],
    bpp: usize,
    fill_pixel: &[u8],
) -> (u32, u32, Cow<'a, [u8]>) {
    let w = w.max(1);
    let h = h.max(1);
    if w <= MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM && h <= MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM {
        return (w, h, Cow::Borrowed(bytes));
    }
    if bpp == 4 {
        let expected = (w as usize)
            .checked_mul(h as usize)
            .and_then(|n| n.checked_mul(4));
        if expected == Some(bytes.len())
            && (bytes.len() as u64) <= MAX_EXTERNAL_LIGHTMAP_DECODE_ALLOC
            && let Some(raw) = RgbaImage::from_raw(w, h, bytes.to_vec())
        {
            let capped = cap_external_lightmap_rgba(raw);
            let (cw, ch) = capped.dimensions();
            return (cw.max(1), ch.max(1), Cow::Owned(capped.into_raw()));
        }
    }
    // Untrusted oversized/mismatched buffer: degrade safely to a 1×1 white texel instead of OOM.
    (1, 1, Cow::Owned(fill_pixel.to_vec()))
}

/// Shelf-packs variable-sized lightmap buffers with byte stride `bpp` (`4` for `Rgba8UnormSrgb`,
/// `8` for `Rgba16Float`) into atlas pages capped at
/// [`MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM`]×[`MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM`].
fn pack_rgba_lightmap_atlas_with_bpp(
    inputs: &[(u32, u32, Vec<u8>)],
    bpp: usize,
    fill_pixel: &[u8],
) -> (Vec<LightmapAtlasPage>, Vec<LightmapTile>) {
    struct Shelf {
        y: u32,
        height: u32,
        next_x: u32,
    }
    struct OpenPage {
        width: u32,
        height: u32,
        shelves: Vec<Shelf>,
        placements: Vec<(usize, u32, u32, u32, u32)>,
    }

    if inputs.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let sanitized: Vec<(u32, u32, Cow<'_, [u8]>)> = inputs
        .iter()
        .map(|(w, h, bytes)| sanitize_atlas_input_with_bpp(*w, *h, bytes, bpp, fill_pixel))
        .collect();

    let mut tiles = vec![
        LightmapTile {
            page: 0,
            uv_rect: Rect::new(0.0, 0.0, 1.0, 1.0),
            inset: Vec2::ZERO,
        };
        sanitized.len()
    ];
    let mut pages_out: Vec<LightmapAtlasPage> = Vec::new();
    let mut open_pages: Vec<OpenPage> = Vec::new();

    // Sort indices by descending height, then descending width, for tight shelf packing.
    let mut order: Vec<usize> = (0..sanitized.len()).collect();
    order.sort_by(|&a, &b| {
        sanitized[b]
            .1
            .cmp(&sanitized[a].1)
            .then_with(|| sanitized[b].0.cmp(&sanitized[a].0))
            .then_with(|| a.cmp(&b))
    });

    for idx in order {
        let (w, h, _) = sanitized[idx];

        let mut placed = false;
        for page in &mut open_pages {
            if let Some(shelf) = page
                .shelves
                .iter_mut()
                .find(|s| s.height >= h && s.next_x + w <= MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM)
            {
                let x = shelf.next_x;
                let y = shelf.y;
                shelf.next_x += w;
                page.width = page.width.max(shelf.next_x);
                page.placements.push((idx, x, y, w, h));
                placed = true;
                break;
            }
            if page.height + h <= MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM {
                let y = page.height;
                page.shelves.push(Shelf {
                    y,
                    height: h,
                    next_x: w,
                });
                page.width = page.width.max(w);
                page.height += h;
                page.placements.push((idx, 0, y, w, h));
                placed = true;
                break;
            }
        }
        if !placed {
            open_pages.push(OpenPage {
                width: w,
                height: h,
                shelves: vec![Shelf {
                    y: 0,
                    height: h,
                    next_x: w,
                }],
                placements: vec![(idx, 0, 0, w, h)],
            });
        }
    }

    for page in open_pages {
        let page_idx = pages_out.len();
        let pw = page.width.clamp(1, MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
        let ph = page.height.clamp(1, MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
        let pixel_count = (pw as usize).checked_mul(ph as usize).unwrap_or(1);
        let byte_len = pixel_count.checked_mul(bpp).unwrap_or(bpp);
        let mut pixels = Vec::with_capacity(byte_len);
        for _ in 0..(byte_len / bpp) {
            pixels.extend_from_slice(fill_pixel);
        }
        for (idx, ox, oy, w, h) in page.placements {
            let src = sanitized[idx].2.as_ref();
            let row_bytes = (w as usize).saturating_mul(bpp);
            for row in 0..(h as usize) {
                let Some(s_off) = row.checked_mul(row_bytes) else {
                    break;
                };
                let Some(d_off) = (oy as usize)
                    .checked_add(row)
                    .and_then(|y| y.checked_mul(pw as usize))
                    .and_then(|off| off.checked_add(ox as usize))
                    .and_then(|px| px.checked_mul(bpp))
                else {
                    break;
                };
                if let (Some(s), Some(d)) = (
                    src.get(s_off..s_off.saturating_add(row_bytes)),
                    pixels.get_mut(d_off..d_off.saturating_add(row_bytes)),
                ) {
                    d.copy_from_slice(s);
                }
            }
            let min = Vec2::new(ox as f32 / pw as f32, oy as f32 / ph as f32);
            let max = Vec2::new((ox + w) as f32 / pw as f32, (oy + h) as f32 / ph as f32);
            tiles[idx] = LightmapTile {
                page: page_idx,
                uv_rect: Rect::from_corners(min, max),
                inset: LightmapTile::half_texel_inset(w, h),
            };
        }
        pages_out.push((pw, ph, pixels));
    }

    (pages_out, tiles)
}

/// Shelf-packs variable-sized `Rgba8UnormSrgb` lightmaps (`(width, height, rgba_bytes)`) into
/// atlas pages capped at [`MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM`]×[`MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM`],
/// returning the packed pages and each input lightmap's tile placement in original index order.
#[must_use]
pub fn pack_rgba_lightmap_atlas(
    inputs: &[(u32, u32, Vec<u8>)],
) -> (Vec<LightmapAtlasPage>, Vec<LightmapTile>) {
    pack_rgba_lightmap_atlas_with_bpp(inputs, 4, &[255_u8; 4])
}

/// Decodes raw external W:ET lightmap files (`maps/<map>/lm_0000.tga`…) into
/// `(width, height, Rgba16Float)` HDR buffers ready for atlas packing (`#11`).
fn decode_external_map_lightmap_buffers(
    bsp: &BspMap,
    vfs: &Vfs,
    map_name: &str,
    overbright_scale: f32,
) -> Vec<(u32, u32, Vec<u8>)> {
    let max_lm = bsp
        .faces
        .iter()
        .filter_map(|f| usize::try_from(f.lightmap_num).ok())
        .filter(|&idx| idx < MAX_EXTERNAL_LIGHTMAPS)
        .max();
    let Some(max_idx) = max_lm else {
        return Vec::new();
    };

    let normalized = map_name.trim().replace('\\', "/");
    let stem = normalized
        .strip_prefix("maps/")
        .unwrap_or(&normalized)
        .strip_suffix(".bsp")
        .unwrap_or(normalized.strip_prefix("maps/").unwrap_or(&normalized));

    let mut buffers = Vec::new();
    for idx in 0..=max_idx {
        let mut decoded = None;
        for (ext, fmt) in [
            ("tga", ImageFormat::Tga),
            ("jpg", ImageFormat::Jpeg),
            ("png", ImageFormat::Png),
        ] {
            let path = format!("maps/{stem}/lm_{idx:04}.{ext}");
            if let Ok(bytes) = vfs.read_bytes(&path)
                && let Some(rgba) = decode_external_lightmap_rgba(&bytes, fmt)
            {
                decoded = Some(rgba);
                break;
            }
        }
        if let Some(rgba) = decoded {
            buffers.push(rgba_lightmap_f16_bytes(&rgba, overbright_scale));
        } else {
            break;
        }
    }
    buffers
}

/// Decodes the map's lightmaps into [`MapLightmaps`]: both embedded IBSP slabs and external
/// W:ET lightmaps (`maps/<map>/lm_0000.tga`…) are packed into 2048²-capped `Rgba16Float` HDR
/// atlas pages preserving real overbright headroom above `1.0` (`#11`).
pub fn build_map_lightmaps<S: ImageSink + ?Sized>(
    bsp: &BspMap,
    vfs: &Vfs,
    map_name: &str,
    images: &mut S,
    overbright_scale: f32,
) -> MapLightmaps {
    if !bsp.lightmaps.is_empty() {
        let slabs: Vec<Vec<u8>> = bsp
            .lightmaps
            .iter()
            .map(|lm| bsp_lightmap_f16_bytes(lm, overbright_scale))
            .collect();
        let (pages, tiles) =
            pack_lightmap_atlas_with_bpp(&slabs, F16_BYTES_PER_PIXEL, &F16_WHITE_PIXEL);
        let pages = pages
            .into_iter()
            .map(|(w, h, pixels)| {
                images.add_image(lightmap_hdr_image(w, h, pixels, "bsp_lightmap_atlas"))
            })
            .collect();
        return MapLightmaps { pages, tiles };
    }
    let externals = decode_external_map_lightmap_buffers(bsp, vfs, map_name, overbright_scale);
    let (pages, tiles) =
        pack_rgba_lightmap_atlas_with_bpp(&externals, F16_BYTES_PER_PIXEL, &F16_WHITE_PIXEL);
    let pages = pages
        .into_iter()
        .map(|(w, h, pixels)| {
            images.add_image(lightmap_hdr_image(
                w,
                h,
                pixels,
                "bsp_external_lightmap_atlas",
            ))
        })
        .collect();
    MapLightmaps { pages, tiles }
}

/// Decode all internal 128×128 lightmap slabs from a [`BspMap`] into GPU-ready Bevy [`Image`] handles.
pub fn decode_all_bsp_lightmaps<S: ImageSink + ?Sized>(
    bsp: &BspMap,
    images: &mut S,
    overbright_scale: f32,
) -> Vec<Handle<Image>> {
    bsp.lightmaps
        .iter()
        .map(|lm| images.add_image(decode_bsp_lightmap(lm, overbright_scale)))
        .collect()
}

/// Decode either embedded IBSP lightmap slabs or W:ET external lightmaps (`maps/<map>/lm_0000.tga`…).
pub fn decode_all_map_lightmaps<S: ImageSink + ?Sized>(
    bsp: &BspMap,
    vfs: &Vfs,
    map_name: &str,
    images: &mut S,
    overbright_scale: f32,
) -> Vec<Handle<Image>> {
    if !bsp.lightmaps.is_empty() {
        return decode_all_bsp_lightmaps(bsp, images, overbright_scale);
    }

    let max_lm = bsp
        .faces
        .iter()
        .filter_map(|f| usize::try_from(f.lightmap_num).ok())
        .filter(|&idx| idx < MAX_EXTERNAL_LIGHTMAPS)
        .max();
    let Some(max_idx) = max_lm else {
        return Vec::new();
    };

    let normalized = map_name.trim().replace('\\', "/");
    let stem = normalized
        .strip_prefix("maps/")
        .unwrap_or(&normalized)
        .strip_suffix(".bsp")
        .unwrap_or(normalized.strip_prefix("maps/").unwrap_or(&normalized));

    let mut handles = Vec::new();
    for idx in 0..=max_idx {
        let mut decoded = None;
        for (ext, fmt) in [
            ("tga", ImageFormat::Tga),
            ("jpg", ImageFormat::Jpeg),
            ("png", ImageFormat::Png),
        ] {
            let path = format!("maps/{stem}/lm_{idx:04}.{ext}");
            if let Ok(bytes) = vfs.read_bytes(&path)
                && let Some(rgba) = decode_external_lightmap_rgba(&bytes, fmt)
            {
                decoded = Some(rgba);
                break;
            }
        }
        if let Some(rgba) = decoded {
            handles.push(images.add_image(decode_rgba_lightmap(&rgba, overbright_scale)));
        } else {
            break;
        }
    }

    handles
}

#[inline]
fn lightgrid_sample_to_color(ambient: glam::Vec3, directed: glam::Vec3) -> Color {
    if ambient.length_squared() <= 1e-6 && directed.length_squared() <= 1e-6 {
        return Color::srgb(0.35, 0.35, 0.35);
    }

    // IBSP v47 lightgrid cells are stored divided by 4 (`r_mapOverBrightBits = 2`), just like
    // lightmaps (`R_ColorShiftLightingBytes`). Applying the same hue-preserving overbright shift
    // and ET's `r_ambientScale` (0.5) keeps dynamic model albedos in the `[0.3, 1.0]` sRGB range
    // instead of crushing them to `0.04–0.22` linear where specular glare washes out paint color.
    let amb = color_shift_lighting(ambient, DEFAULT_LIGHTMAP_OVERBRIGHT) * ET_AMBIENT_SCALE;
    let dir = color_shift_lighting(directed, DEFAULT_LIGHTMAP_OVERBRIGHT) * 0.5;
    let combined = amb + dir;

    Color::srgb(
        combined.x.clamp(0.0, 1.0),
        combined.y.clamp(0.0, 1.0),
        combined.z.clamp(0.0, 1.0),
    )
}

/// Sample the BSP volumetric lightgrid at `et_pos`, falling back to `et_pos + (0, 0, 32)`
/// (entity hull/crate midpoint, matching W:ET `R_SetupEntityLighting`) when a ground-level
/// origin sits inside an unlit/solid voxel (#317).
#[inline]
fn sample_lightgrid_for_entity(bsp: &BspMap, et_pos: glam::Vec3) -> etgold_bsp::LightGridSample {
    let sample = bsp.sample_lightgrid(et_pos);
    if sample.ambient.length_squared() <= 1e-6 && sample.directed.length_squared() <= 1e-6 {
        let raised = bsp.sample_lightgrid(et_pos + glam::Vec3::new(0.0, 0.0, 32.0));
        if raised.ambient.length_squared() > 1e-6 || raised.directed.length_squared() > 1e-6 {
            return raised;
        }
    }
    sample
}

/// Sample the BSP volumetric lightgrid at a native id Tech 3 Z-up position (`et_pos`)
/// and return a Bevy [`Color`] for lighting dynamic entities, weapons, and player models.
#[must_use]
pub fn sample_lightgrid_color(bsp: &BspMap, et_pos: glam::Vec3) -> Color {
    if bsp.light_grid.is_empty() {
        return Color::srgb(0.65, 0.65, 0.65);
    }

    let sample = sample_lightgrid_for_entity(bsp, et_pos);
    lightgrid_sample_to_color(sample.ambient, sample.directed)
}

/// Sample the BSP volumetric lightgrid at a Bevy Y-up world position, returning both the
/// combined tint [`Color`] and primary incoming light direction in Bevy Y-up space.
#[must_use]
pub fn sample_lightgrid_bevy(bsp: &BspMap, bevy_pos: Vec3) -> (Color, Vec3) {
    if bsp.light_grid.is_empty() {
        return (Color::srgb(0.65, 0.65, 0.65), Vec3::Y);
    }
    let et_pos = bevy_to_et_pos(bevy_pos);
    let sample = sample_lightgrid_for_entity(bsp, et_pos);
    let color = lightgrid_sample_to_color(sample.ambient, sample.directed);
    let dir_bevy = et_to_bevy_normal(sample.direction);
    let safe_dir = if dir_bevy.length_squared() > 1e-6 {
        dir_bevy
    } else {
        Vec3::Y
    };
    (color, safe_dir)
}

/// Minimum sRGB floor applied to dynamic lightgrid shading so indoor models retain readable
/// silhouette while still contrasting strongly with sunlit outdoor lightgrid cells.
const LIGHTGRID_MIN_FLOOR: f32 = 0.22;

#[inline]
fn lightgrid_tint_from_sample(sample: etgold_bsp::LightGridSample) -> Color {
    let raw = lightgrid_sample_to_color(sample.ambient, sample.directed).to_srgba();
    Color::srgb(
        raw.red.clamp(LIGHTGRID_MIN_FLOOR, 1.0),
        raw.green.clamp(LIGHTGRID_MIN_FLOOR, 1.0),
        raw.blue.clamp(LIGHTGRID_MIN_FLOOR, 1.0),
    )
}

#[inline]
fn lightgrid_directional_from_sample(sample: etgold_bsp::LightGridSample) -> (Vec3, Vec3, Vec3) {
    let to_lin = |v: glam::Vec3, floor: f32| -> Vec3 {
        let s = Color::srgb(
            v.x.clamp(floor, 1.0),
            v.y.clamp(floor, 1.0),
            v.z.clamp(floor, 1.0),
        )
        .to_linear();
        Vec3::new(s.red, s.green, s.blue)
    };
    let amb_g =
        color_shift_lighting(sample.ambient, DEFAULT_LIGHTMAP_OVERBRIGHT) * ET_AMBIENT_SCALE;
    let dir_g = color_shift_lighting(sample.directed, DEFAULT_LIGHTMAP_OVERBRIGHT);
    let lit_g = (amb_g + dir_g).min(glam::Vec3::ONE);
    let ambient = to_lin(amb_g, LIGHTGRID_MIN_FLOOR);
    let directed = (to_lin(lit_g, 0.0) - ambient).max(Vec3::ZERO);
    let raw_dir = et_to_bevy_normal(sample.direction);
    let dir_bevy = if raw_dir.is_finite() && raw_dir.length_squared() > 1e-6 {
        raw_dir.normalize()
    } else {
        Vec3::Y
    };
    (ambient, directed, dir_bevy)
}

/// Default probe half-span (Quake units) for estimating the 3D BSP lightgrid spatial irradiance
/// gradient around a dynamic model hull (`#12`).
pub const LIGHTGRID_HULL_PROBE_STEP: f32 = 48.0;

/// Default maximum hull offset clamp radius (Quake units) used when evaluating the per-fragment
/// 3D spatial lightgrid irradiance gradient in `q3_enhanced.wgsl` (`#12`).
pub const LIGHTGRID_DEFAULT_HULL_RADIUS: f32 = 128.0;

/// Directional BSP lightgrid irradiance-volume sample at an entity's world origin plus its local
/// 3D spatial irradiance gradient for smooth hull shading across shadow boundaries (`#12`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LightgridVolumeSample {
    /// Linear ambient irradiance at the entity centre (enforcing `LIGHTGRID_MIN_FLOOR`).
    pub ambient: Vec3,
    /// Linear directed irradiance at the entity centre.
    pub directed: Vec3,
    /// Normalized incoming dominant light direction in Bevy Y-up space.
    pub dir_bevy: Vec3,
    /// World-space relative irradiance gradient `(dI/dx, dI/dy, dI/dz)` in Bevy Y-up space
    /// (fractional irradiance change per Quake unit across the model hull).
    pub gradient_bevy: Vec3,
}

/// Sample the BSP volumetric lightgrid at `et_pos` plus 6 axis-aligned hull probes (`±probe_step`
/// along ET X/Y/Z, skipping solid/unlit zero voxels) to produce directional irradiance AND a
/// smooth 3D spatial irradiance gradient for large dynamic models (`#12`).
#[must_use]
pub fn sample_lightgrid_irradiance_volume_et(
    bsp: &BspMap,
    et_pos: glam::Vec3,
    probe_step: f32,
) -> Option<LightgridVolumeSample> {
    if bsp.light_grid.is_empty() {
        return None;
    }
    let center = sample_lightgrid_for_entity(bsp, et_pos);
    Some(sample_lightgrid_irradiance_volume_from_center(
        bsp, et_pos, center, probe_step,
    ))
}

fn sample_lightgrid_irradiance_volume_from_center(
    bsp: &BspMap,
    et_pos: glam::Vec3,
    center: etgold_bsp::LightGridSample,
    probe_step: f32,
) -> LightgridVolumeSample {
    let (ambient, directed, dir_bevy) = lightgrid_directional_from_sample(center);

    let lum_w = Vec3::new(0.2126, 0.7152, 0.0722);
    let center_lum = (ambient + directed * 0.5).dot(lum_w).max(0.03);
    let step = if probe_step.is_finite() {
        probe_step.clamp(16.0, 96.0)
    } else {
        LIGHTGRID_HULL_PROBE_STEP
    };

    let probe_lum = |offset_et: glam::Vec3| -> Option<f32> {
        let s = bsp.sample_lightgrid(et_pos + offset_et);
        // Skip solid/unlit zero voxels inside adjacent walls so hulls standing next to walls
        // never inherit a false black gradient.
        if s.ambient.length_squared() <= 1e-6 && s.directed.length_squared() <= 1e-6 {
            return None;
        }
        let (a, d, _) = lightgrid_directional_from_sample(s);
        Some((a + d * 0.5).dot(lum_w))
    };

    let axis_grad = |axis: glam::Vec3| -> f32 {
        match (probe_lum(axis * step), probe_lum(-axis * step)) {
            (Some(pos), Some(neg)) => (pos - neg) / (2.0 * step * center_lum),
            (Some(pos), None) => ((pos - center_lum) / (step * center_lum)) * 0.75,
            (None, Some(neg)) => ((center_lum - neg) / (step * center_lum)) * 0.75,
            (None, None) => 0.0,
        }
    };

    let grad_et = glam::Vec3::new(
        axis_grad(glam::Vec3::X),
        axis_grad(glam::Vec3::Y),
        axis_grad(glam::Vec3::Z),
    );
    let max_g = LightgridVariantKey::MAX_GRADIENT;
    let raw_bevy = et_to_bevy_pos(grad_et);
    let gradient_bevy = Vec3::new(
        if raw_bevy.x.is_finite() {
            raw_bevy.x.clamp(-max_g, max_g)
        } else {
            0.0
        },
        if raw_bevy.y.is_finite() {
            raw_bevy.y.clamp(-max_g, max_g)
        } else {
            0.0
        },
        if raw_bevy.z.is_finite() {
            raw_bevy.z.clamp(-max_g, max_g)
        } else {
            0.0
        },
    );

    LightgridVolumeSample {
        ambient,
        directed,
        dir_bevy,
        gradient_bevy,
    }
}

/// Sample the BSP volumetric lightgrid at `et_pos`, returning both the calibrated flat tint and
/// (when a lightgrid lump is present) the full [`LightgridVolumeSample`] with 3D hull gradient.
#[must_use]
pub fn sample_lightgrid_volume_et_combined(
    bsp: &BspMap,
    et_pos: glam::Vec3,
) -> (Color, Option<LightgridVolumeSample>) {
    if bsp.light_grid.is_empty() {
        return (Color::srgb(0.65, 0.65, 0.65), None);
    }
    let center = sample_lightgrid_for_entity(bsp, et_pos);
    let tint = lightgrid_tint_from_sample(center);
    let vol = sample_lightgrid_irradiance_volume_from_center(
        bsp,
        et_pos,
        center,
        LIGHTGRID_HULL_PROBE_STEP,
    );
    (tint, Some(vol))
}

/// Sample the BSP volumetric lightgrid once at a native ET Z-up position, returning both the
/// calibrated multiplicative flat tint and (when a lightgrid lump is present) the directional
/// shading tuple `(ambient_linear, directed_linear, dir_bevy)`.
#[must_use]
pub fn sample_lightgrid_et_combined(
    bsp: &BspMap,
    et_pos: glam::Vec3,
) -> (Color, Option<(Vec3, Vec3, Vec3)>) {
    if bsp.light_grid.is_empty() {
        return (Color::srgb(0.65, 0.65, 0.65), None);
    }
    let sample = sample_lightgrid_for_entity(bsp, et_pos);
    (
        lightgrid_tint_from_sample(sample),
        Some(lightgrid_directional_from_sample(sample)),
    )
}

/// Sample the BSP volumetric lightgrid at a native ET Z-up position and return a calibrated
/// multiplicative tint [`Color`] suitable for modulating dynamic models alongside real-time
/// sun and point lights.
#[must_use]
pub fn lightgrid_et_tint(bsp: &BspMap, et_pos: glam::Vec3) -> Color {
    if bsp.light_grid.is_empty() {
        return Color::srgb(0.65, 0.65, 0.65);
    }
    lightgrid_tint_from_sample(sample_lightgrid_for_entity(bsp, et_pos))
}

/// Sample the BSP volumetric lightgrid at an ET Z-up position and return directional shading
/// `(ambient_linear, directed_linear, dir_bevy)` for Visual Lab (`#189`).
///
/// Returns `None` when the map has no lightgrid lump so callers fall back cleanly to flat tint.
/// Guards against degenerate/NaN lightgrid directions and enforces `LIGHTGRID_MIN_FLOOR`.
#[must_use]
pub fn sample_lightgrid_directional_et(
    bsp: &BspMap,
    et_pos: glam::Vec3,
) -> Option<(Vec3, Vec3, Vec3)> {
    if bsp.light_grid.is_empty() {
        return None;
    }
    Some(lightgrid_directional_from_sample(
        sample_lightgrid_for_entity(bsp, et_pos),
    ))
}

/// ET:Legacy `r_ambientScale` default: lightgrid ambient is halved for entity lighting.
const ET_AMBIENT_SCALE: f32 = 0.5;

/// ET `RF_MINLIGHT` ambient add for view weapons (`tr.identityLight * 32`, identity light `1`
/// without hardware overbright) in normalized byte units.
const ET_MINLIGHT_ADD: f32 = 32.0 / 255.0;

/// `R_ColorShiftLightingBytes` on a normalized lightgrid colour: scale by `overbright` in gamma
/// space and, when a channel overflows, normalise by the maximum (hue preserved).
fn color_shift_lighting(rgb: glam::Vec3, overbright: f32) -> glam::Vec3 {
    let c = rgb.max(glam::Vec3::ZERO) * overbright.max(0.0);
    let max = c.max_element();
    if max > 1.0 { c / max } else { c }
}

/// ET:Legacy `rgbGen lightingDiffuse` shading of the first-person weapon and hands from a raw
/// (gamma, `[0, 1]`) lightgrid `ambient` / `directed` sample, as
/// `(ambient_linear, directed_linear)` for the directional lightgrid shader path (`#189`).
///
/// Mirrors the stock renderer: both colours are overbright-shifted on load
/// (`R_ColorShiftLightingBytes`, `overbright` = [`RenderSettings::lightmap_overbright`]),
/// ambient is scaled by `r_ambientScale` and gets the `RF_MINLIGHT` add, and a vertex facing
/// the light receives `min(1, ambient + directed)` (gamma space, `RB_CalcDiffuseColor`). The
/// result is linearised so the shader's `ambient + directed * n.l` hits the same lit / unlit
/// extremes.
#[must_use]
pub fn et_lighting_diffuse_linear(
    ambient: glam::Vec3,
    directed: glam::Vec3,
    overbright: f32,
) -> (Vec3, Vec3) {
    let ambient_g = (color_shift_lighting(ambient, overbright) * ET_AMBIENT_SCALE
        + glam::Vec3::splat(ET_MINLIGHT_ADD))
    .min(glam::Vec3::ONE);
    let lit_g = (ambient_g + color_shift_lighting(directed, overbright)).min(glam::Vec3::ONE);
    let to_lin = |v: glam::Vec3| -> Vec3 {
        let l = Color::srgb(v.x, v.y, v.z).to_linear();
        Vec3::new(l.red, l.green, l.blue)
    };
    let ambient_lin = to_lin(ambient_g);
    let directed_lin = (to_lin(lit_g) - ambient_lin).max(Vec3::ZERO);
    (ambient_lin, directed_lin)
}

/// Samples the lightgrid at an ET Z-up eye position and returns ET-calibrated first-person
/// viewmodel shading `(ambient_linear, directed_linear, dir_bevy)` (see
/// [`et_lighting_diffuse_linear`]), or `None` on maps without a lightgrid.
#[must_use]
pub fn sample_viewmodel_lightgrid_et(
    bsp: &BspMap,
    et_pos: glam::Vec3,
    overbright: f32,
) -> Option<(Vec3, Vec3, Vec3)> {
    if bsp.light_grid.is_empty() {
        return None;
    }
    let sample = sample_lightgrid_for_entity(bsp, et_pos);
    let (ambient, directed) =
        et_lighting_diffuse_linear(sample.ambient, sample.directed, overbright);
    let raw_dir = et_to_bevy_normal(sample.direction);
    let dir_bevy = if raw_dir.is_finite() && raw_dir.length_squared() > 1e-6 {
        raw_dir.normalize()
    } else {
        Vec3::Y
    };
    Some((ambient, directed, dir_bevy))
}

/// Sample the BSP volumetric lightgrid at a Bevy Y-up position and return a calibrated
/// multiplicative tint [`Color`] for dynamic entities, characters, weapons, and viewmodels.
#[must_use]
pub fn lightgrid_entity_tint(bsp: &BspMap, bevy_pos: Vec3) -> Color {
    lightgrid_et_tint(bsp, bevy_to_et_pos(bevy_pos))
}

/// Multiply two colors channel-wise in sRGB space (preserving `base`'s alpha).
#[must_use]
pub fn multiply_srgb_colors(base: Color, tint: Color) -> Color {
    let a = base.to_srgba();
    let b = tint.to_srgba();
    Color::srgba(
        (a.red * b.red).clamp(0.0, 1.0),
        (a.green * b.green).clamp(0.0, 1.0),
        (a.blue * b.blue).clamp(0.0, 1.0),
        a.alpha,
    )
}

/// Quantize a lightgrid tint to 5-bit per channel RGB (`0..=31`) to avoid redundant GPU material
/// uploads when a dynamic entity moves within a uniform lightgrid region.
#[must_use]
pub fn quantize_lightgrid_color(color: Color) -> [u8; 3] {
    let s = color.to_srgba();
    let q = |v: f32| (v.clamp(0.0, 1.0) * 31.0).round() as u8;
    [q(s.red), q(s.green), q(s.blue)]
}

/// Marks a dynamic model root (or a single mesh entity) lit by the BSP volumetric lightgrid
/// (#206).
///
/// [`update_dynamic_lightgrid_system`] samples the lightgrid once at this entity's world
/// position and points every lit mesh of its hierarchy (descendants carrying
/// [`LightgridTemplate`], and the entity itself) at the shared [`ModelMaterialCache`] variant
/// of its template for that lightgrid bucket. Material assets are never mutated per entity, so
/// identical models in the same bucket keep identical handles and batch. An entity carrying a
/// mesh material but no [`LightgridTemplate`] uses that material as its template.
#[derive(Component, Debug, Clone, Default)]
pub struct LightgridLit {
    /// Last applied quantized flat lightgrid colour (avoids re-sampling within a bucket).
    last_quantized: [u8; 3],
    /// Whether directional lightgrid mode (`#189`) was applied on the last update.
    last_directional: bool,
    /// Last applied `(StandardMaterial, Q3EnhancedMaterial)` variant keys.
    keys: Option<(LightgridVariantKey, LightgridVariantKey)>,
    /// Template of this entity's own material when it carries no [`LightgridTemplate`]
    /// (captured on the first update).
    own_template: Option<ModelMaterial>,
}

impl LightgridLit {
    /// A [`LightgridLit`] that has not sampled the lightgrid yet.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            last_quantized: [0; 3],
            last_directional: false,
            keys: None,
            own_template: None,
        }
    }

    /// Creates a pre-seeded [`LightgridLit`] whose initial variant keys were already applied at
    /// spawn time (e.g. static `misc_gamemodel`s), avoiding a redundant frame-1 rescan.
    #[must_use]
    pub const fn with_keys(
        last_quantized: [u8; 3],
        last_directional: bool,
        keys: (LightgridVariantKey, LightgridVariantKey),
    ) -> Self {
        Self {
            last_quantized,
            last_directional,
            keys: Some(keys),
            own_template: None,
        }
    }

    /// Last applied `(StandardMaterial, Q3EnhancedMaterial)` lightgrid variant keys.
    #[must_use]
    pub const fn keys(&self) -> Option<(LightgridVariantKey, LightgridVariantKey)> {
        self.keys
    }
}

/// Shared template material of a lightgrid-lit mesh (#206): its [`MeshMaterial3d`] handle is
/// swapped for the template's lightgrid variant chosen by the nearest [`LightgridLit`] ancestor.
#[derive(Component, Debug, Clone)]
pub struct LightgridTemplate(pub ModelMaterial);

/// Mesh material handles of a lightgrid-lit entity.
type LightgridTargetData = (
    Option<&'static LightgridTemplate>,
    Option<&'static mut MeshMaterial3d<StandardMaterial>>,
    Option<&'static mut MeshMaterial3d<Q3EnhancedMaterial>>,
);

/// Asset access of [`update_dynamic_lightgrid_system`].
#[derive(bevy::ecs::system::SystemParam)]
pub struct LightgridMaterialAssets<'w> {
    cache: ResMut<'w, ModelMaterialCache>,
    animations: ResMut<'w, Q3MaterialAnimations>,
    std_materials: ResMut<'w, Assets<StandardMaterial>>,
    q3_materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
}

impl LightgridMaterialAssets<'_> {
    /// Points `std_mat` / `q3_mat` at `template`'s variant for `keys` (handle swap in place).
    fn apply(
        &mut self,
        template: &ModelMaterial,
        (flat_key, q3_key): (LightgridVariantKey, LightgridVariantKey),
        std_mat: Option<Mut<MeshMaterial3d<StandardMaterial>>>,
        q3_mat: Option<Mut<MeshMaterial3d<Q3EnhancedMaterial>>>,
    ) {
        let variant = template.lightgrid_variant(
            flat_key,
            q3_key,
            &mut self.cache,
            &mut self.std_materials,
            &mut self.q3_materials,
            &mut self.animations,
        );
        match (variant, std_mat, q3_mat) {
            (ModelMaterial::Standard(handle), Some(mut mat), _) => {
                if mat.0 != handle {
                    mat.0 = handle;
                }
            }
            (ModelMaterial::Enhanced(handle), _, Some(mut mat)) if mat.0 != handle => {
                mat.0 = handle;
            }
            _ => {}
        }
    }
}

/// Lightgrid variant keys at `et_pos`, or `None` while the quantized keys and mode are unchanged.
///
/// Inspects `&**lit` read-only before mutably dereferencing `lit`, so entities moving within the
/// same quantized lightgrid bucket never falsely mark [`LightgridLit`] as `Changed`.
fn lightgrid_keys(
    bsp: &BspMap,
    et_pos: glam::Vec3,
    lit: &mut Mut<'_, LightgridLit>,
    use_directional: bool,
    force_refresh: bool,
) -> Option<(LightgridVariantKey, LightgridVariantKey)> {
    // Use single-center directional lightgrid sampling for moving entities to avoid 6 extra
    // per-frame hull probes and 13D `ModelMaterialCache` variant-key churn.
    let (tint, dir_opt) = if bsp.light_grid.is_empty() {
        (Color::srgb(0.65, 0.65, 0.65), None)
    } else if use_directional {
        sample_lightgrid_et_combined(bsp, et_pos)
    } else {
        let sample = sample_lightgrid_for_entity(bsp, et_pos);
        (lightgrid_tint_from_sample(sample), None)
    };
    let quantized = quantize_lightgrid_color(tint);
    let flat = LightgridVariantKey::Flat(quantized);
    // Directional lightgrid shading (#189) is a `Q3EnhancedMaterial` feature;
    // `StandardMaterial`s keep the flat tint.
    let q3 = if use_directional {
        dir_opt.map_or(flat, |(ambient, directed, dir_bevy)| {
            LightgridVariantKey::directional(ambient, directed, dir_bevy)
        })
    } else {
        flat
    };
    let keys = (flat, q3);
    let current: &LightgridLit = lit;
    if !force_refresh
        && current.keys == Some(keys)
        && current.last_quantized == quantized
        && current.last_directional == use_directional
    {
        return None;
    }
    let lit = &mut **lit;
    lit.last_quantized = quantized;
    lit.last_directional = use_directional;
    lit.keys = Some(keys);
    Some(keys)
}

#[allow(clippy::too_many_arguments)]
fn apply_lightgrid_to_root(
    root: Entity,
    global_tf: &GlobalTransform,
    lit: &mut Mut<'_, LightgridLit>,
    bsp: &BspMap,
    use_directional: bool,
    force_refresh: bool,
    assets: &mut LightgridMaterialAssets<'_>,
    children: &Query<&Children>,
    targets: &mut Query<LightgridTargetData>,
) {
    let et_pos = bevy_to_et_pos(global_tf.translation());
    let Some(keys) = lightgrid_keys(bsp, et_pos, lit, use_directional, force_refresh) else {
        return;
    };
    // The root itself: its explicit template, or its own material captured once.
    if let Ok((template, std_mat, q3_mat)) = targets.get_mut(root) {
        let template = match template {
            Some(t) => Some(t.0.clone()),
            None => {
                if lit.own_template.is_none() {
                    lit.own_template = match (&std_mat, &q3_mat) {
                        (Some(m), _) => Some(ModelMaterial::Standard(m.0.clone())),
                        (_, Some(m)) => Some(ModelMaterial::Enhanced(m.0.clone())),
                        _ => None,
                    };
                }
                lit.own_template.clone()
            }
        };
        if let Some(template) = template {
            assets.apply(&template, keys, std_mat, q3_mat);
        }
    }
    for child in children.iter_descendants(root) {
        if let Ok((Some(template), std_mat, q3_mat)) = targets.get_mut(child) {
            let template = template.0.clone();
            assets.apply(&template, keys, std_mat, q3_mat);
        }
    }
}

/// Frames between [`ModelMaterialCache::prune_unused_variants`] checks.
const LIGHTGRID_VARIANT_PRUNE_FRAMES: u32 = 1024;

/// All [`LightgridLit`] roots (used on full map/mode refresh and ancestor lookup).
type LightgridAllRootsQuery<'w, 's> =
    Query<'w, 's, (Entity, &'static GlobalTransform, &'static mut LightgridLit)>;

/// Steady-state [`LightgridLit`] roots whose transform moved or that were just spawned, so Bevy
/// skips static prop chunks completely when `!refresh_all`.
type LightgridChangedRootsQuery<'w, 's> = Query<
    'w,
    's,
    (Entity, &'static GlobalTransform, &'static mut LightgridLit),
    Or<(Changed<GlobalTransform>, Added<LightgridLit>)>,
>;

/// `PostUpdate` (after `TransformSystems::Propagate`): samples the loaded BSP volumetric
/// lightgrid once per moved or newly spawned [`LightgridLit`] root and swaps the
/// [`MeshMaterial3d`] handle of every lit mesh under it for the shared [`ModelMaterialCache`]
/// variant of its [`LightgridTemplate`]. Whenever the BSP carries a lightgrid lump, dynamic
/// [`Q3EnhancedMaterial`]s use directional lightgrid irradiance (matching the baked BSP lightmap
/// radiosity pass so characters, vehicles and props integrate seamlessly with world walls);
/// maps without a lightgrid fall back to flat tinting. Templates spawned later under an
/// already-lit root pick up its current variant. Unused variants are pruned periodically.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn update_dynamic_lightgrid_system(
    loaded_map: Res<LoadedMapAssets>,
    _visual_lab: Option<Res<VisualLabConfig>>,
    _settings: Option<Res<RenderSettings>>,
    mut assets: LightgridMaterialAssets,
    mut root_sets: ParamSet<(LightgridAllRootsQuery, LightgridChangedRootsQuery)>,
    added_templates: Query<Entity, Added<LightgridTemplate>>,
    children: Query<&Children>,
    parents: Query<&ChildOf>,
    mut targets: Query<LightgridTargetData>,
    mut last_dir_mode: Local<bool>,
    mut frames: Local<u32>,
) {
    *frames = frames.wrapping_add(1);
    if frames.is_multiple_of(LIGHTGRID_VARIANT_PRUNE_FRAMES)
        && assets.cache.variant_count() >= ModelMaterialCache::VARIANT_SOFT_LIMIT / 2
    {
        assets.cache.prune_unused_variants();
    }
    let Some(bsp) = loaded_map.bsp.as_deref() else {
        return;
    };
    // Always use directional BSP lightgrid irradiance when the map provides a lightgrid lump so
    // characters, vehicles, crates and props share the exact baked radiosity lighting as walls
    // rather than getting flooded by flat `GlobalAmbientLight`.
    let use_directional = !bsp.light_grid.is_empty();
    let refresh_all = loaded_map.is_changed() || use_directional != *last_dir_mode;
    *last_dir_mode = use_directional;

    if refresh_all {
        for (root, global_tf, mut lit) in &mut root_sets.p0() {
            apply_lightgrid_to_root(
                root,
                global_tf,
                &mut lit,
                bsp,
                use_directional,
                true,
                &mut assets,
                &children,
                &mut targets,
            );
        }
    } else {
        for (root, global_tf, mut lit) in &mut root_sets.p1() {
            apply_lightgrid_to_root(
                root,
                global_tf,
                &mut lit,
                bsp,
                use_directional,
                false,
                &mut assets,
                &children,
                &mut targets,
            );
        }
    }

    // Lit meshes attached after their root was sampled (late attachments, respawned parts).
    if !added_templates.is_empty() {
        let all_roots = root_sets.p0();
        for entity in &added_templates {
            let keys = std::iter::once(entity)
                .chain(parents.iter_ancestors(entity))
                .find_map(|e| all_roots.get(e).ok().and_then(|(_, _, lit)| lit.keys));
            let Some(keys) = keys else {
                continue;
            };
            if let Ok((Some(template), std_mat, q3_mat)) = targets.get_mut(entity) {
                let template = template.0.clone();
                assets.apply(&template, keys, std_mat, q3_mat);
            }
        }
    }
}

/// `Update` (after the map loader, before map-scoped model spawners): drops every
/// [`ModelMaterialCache`] entry when a new BSP is loaded, so templates and variants built with
/// the previous map's textures are released (#206). Live entities keep their own handles.
pub fn clear_model_material_cache_on_map_change_system(
    loaded_map: Res<LoadedMapAssets>,
    mut cache: ResMut<ModelMaterialCache>,
    mut last_bsp: Local<Option<usize>>,
) {
    if !loaded_map.is_changed() {
        return;
    }
    let ptr = loaded_map
        .bsp
        .as_ref()
        .map(|bsp| std::sync::Arc::as_ptr(bsp) as usize);
    if *last_bsp != ptr {
        *last_bsp = ptr;
        cache.clear();
    }
}

/// Locate the directional sun definition (`q3map_sun` / `q3map_sunExt`) for a [`BspMap`]
/// by inspecting sky shaders referenced by the map in [`ShaderLibrary`].
#[must_use]
pub fn find_map_sun_light(bsp: &BspMap, shaders: &ShaderLibrary) -> Option<SunLightDef> {
    // First pass: check shaders actually referenced by this BSP.
    for bsp_shader in &bsp.shaders {
        if let Some(def) = shaders.get(&bsp_shader.name)
            && def.is_sky()
            && let Some(sun) = def.sun_light
        {
            return Some(sun);
        }
    }

    // Second pass: check any referenced shader with a sun definition even if missing surfaceparm sky.
    for bsp_shader in &bsp.shaders {
        if let Some(def) = shaders.get(&bsp_shader.name)
            && let Some(sun) = def.sun_light
        {
            return Some(sun);
        }
    }

    None
}

/// Locate the sky `sunshader` name (e.g. `textures/skies_sd/full_moon2`) for a [`BspMap`].
#[must_use]
pub fn find_map_sun_shader<'a>(bsp: &BspMap, shaders: &'a ShaderLibrary) -> Option<&'a str> {
    for bsp_shader in &bsp.shaders {
        if let Some(def) = shaders.get(&bsp_shader.name)
            && def.is_sky()
            && let Some(sun_shader) = def.sun_shader.as_deref()
        {
            return Some(sun_shader);
        }
    }
    for bsp_shader in &bsp.shaders {
        if let Some(def) = shaders.get(&bsp_shader.name)
            && let Some(sun_shader) = def.sun_shader.as_deref()
        {
            return Some(sun_shader);
        }
    }
    None
}

/// Build a Bevy [`Transform`] whose forward direction (`-Z`) points along incoming sun rays
/// originating from `sun_dir_zup` (id Tech 3 vector pointing *toward* the sun).
#[must_use]
pub fn sun_transform_from_zup_dir(sun_dir_zup: glam::Vec3) -> Transform {
    let toward_sun = et_to_bevy_normal(sun_dir_zup);
    let dir = if toward_sun.is_finite() && toward_sun.length_squared() > 1e-6 {
        toward_sun.normalize()
    } else {
        Vec3::new(0.4, 0.85, 0.35).normalize()
    };
    let up = if dir.y.abs() > 0.98 { Vec3::X } else { Vec3::Y };
    Transform::from_translation(dir * 100.0).looking_at(Vec3::ZERO, up)
}

/// Candidate static point light extracted from BSP entity definitions.
#[derive(Debug, Clone, Copy)]
struct StaticLightCandidate {
    origin_et: glam::Vec3,
    color_rgb: [f32; 3],
    radius_et: f32,
    priority: f32,
    is_fire: bool,
}

/// Scan `bsp.entities` for static world light emitters (`light`, `corona`, torches/fires)
/// and return up to `max_lights` prioritized candidates.
fn extract_static_point_lights(bsp: &BspMap, max_lights: usize) -> Vec<StaticLightCandidate> {
    let mut candidates = Vec::new();

    for ent in &bsp.entities {
        let Some(classname) = ent.classname() else {
            continue;
        };
        let Some(origin_et) = ent.origin() else {
            continue;
        };
        if !origin_et.is_finite() {
            continue;
        }

        let lower = classname.to_ascii_lowercase();
        let is_explicit_light =
            lower == "light" || lower == "corona" || lower == "dlight" || lower == "lightjunior";
        let is_fire_or_lamp = lower.contains("fire")
            || lower.contains("flame")
            || lower.contains("torch")
            || lower.contains("campfire")
            || lower.contains("lamp");

        if !is_explicit_light && !is_fire_or_lamp {
            continue;
        }

        let raw_intensity = ent
            .get_f32("light")
            .filter(|v| v.is_finite())
            .or_else(|| ent.get_f32("_light").filter(|v| v.is_finite()))
            .unwrap_or_else(|| {
                if lower == "corona" {
                    // Honour `corona` `scale` so elevated streetlamps (e.g. `scale 3` on radar)
                    // reach the courtyard ground beneath them while small indoor bulbs stay local.
                    let scale = ent
                        .get_f32("scale")
                        .filter(|v| v.is_finite())
                        .unwrap_or(1.0)
                        .clamp(0.4, 4.0);
                    (200.0 * scale.sqrt()).clamp(160.0, 400.0)
                } else if is_fire_or_lamp {
                    240.0
                } else {
                    200.0
                }
            });
        if !raw_intensity.is_finite() || raw_intensity <= 1.0 {
            continue;
        }

        let color = parse_entity_light_color(ent, is_fire_or_lamp);
        let radius_et = (raw_intensity * 1.45).clamp(180.0, 768.0);
        // Prefer fire/coronas and brighter lights within our fixed pool budget.
        let bonus = if is_fire_or_lamp || lower == "corona" {
            1.5
        } else {
            1.0
        };

        let is_fire_only = lower.contains("fire")
            || lower.contains("flame")
            || lower.contains("torch")
            || lower.contains("campfire");
        candidates.push(StaticLightCandidate {
            origin_et,
            color_rgb: color,
            radius_et,
            priority: raw_intensity.min(100_000.0) * bonus,
            is_fire: is_fire_only,
        });
    }

    candidates.sort_by(|a, b| b.priority.total_cmp(&a.priority));
    candidates.truncate(max_lights);
    candidates
}

fn parse_entity_light_color(ent: &BspEntity, warm_default: bool) -> [f32; 3] {
    if let Some(c) = ent
        .get_vec3("_color")
        .or_else(|| ent.get_vec3("color"))
        .filter(|v| v.is_finite())
    {
        let max_c = c.x.max(c.y).max(c.z);
        if max_c > 1.0 && max_c.is_finite() {
            return [
                (c.x / max_c).clamp(0.0, 1.0),
                (c.y / max_c).clamp(0.0, 1.0),
                (c.z / max_c).clamp(0.0, 1.0),
            ];
        }
        return [
            c.x.clamp(0.0, 1.0),
            c.y.clamp(0.0, 1.0),
            c.z.clamp(0.0, 1.0),
        ];
    }

    if warm_default {
        [1.0, 0.68, 0.34]
    } else {
        [1.0, 0.93, 0.82]
    }
}

/// Reference `q3map_sun` intensity corresponding to standard outdoor daylight (`1_650` base lux).
const REFERENCE_SUN_INTENSITY: f32 = 150.0;

/// Calibrated base directional sun illuminance (lux) at [`REFERENCE_SUN_INTENSITY`] (`#317`).
const REFERENCE_SUN_BASE_LUX: f32 = 1_650.0;

/// Maps a sky shader's raw `q3map_sun` / `q3map_sunExt` `intensity` to a calibrated base
/// directional illuminance in lux before preset / mood multipliers (`#11`).
///
/// Spans the full dynamic range of stock and custom W:ET maps smoothly without flattening night
/// and overcast maps onto a shared floor: stormy night (`radar = 10` → ~233 lux), moonlit night
/// (`goldrush = 60` → ~739 lux), overcast (`railgun = 90` → ~1_043 lux, `battery = 140` → ~1_549),
/// blazing desert (`oasis = 180` → ~1_954 lux), up to bright custom skies (`250` → ~2_662 lux,
/// capped at `1.8×` reference).
#[must_use]
pub fn sun_base_illuminance_from_intensity(raw_intensity: f32) -> f32 {
    let raw = if raw_intensity.is_finite() {
        raw_intensity.max(0.0)
    } else {
        REFERENCE_SUN_INTENSITY
    };
    let normalized = raw / REFERENCE_SUN_INTENSITY;
    let factor = (0.08 + 0.92 * normalized).clamp(0.08, 1.80);
    REFERENCE_SUN_BASE_LUX * factor
}

/// Spawn the complete hybrid lighting setup for a loaded [`BspMap`]:
/// - Calibrated real-time [`DirectionalLight`] with Cascaded Shadow Maps derived from `q3map_sun`
/// - Budgeted pool of subtle atmospheric [`PointLight`]s from BSP entities
/// - Updated [`GlobalAmbientLight`] and [`DirectionalLightShadowMap`]
///
/// Returns the list of spawned light entity IDs.
pub fn spawn_map_lighting(
    commands: &mut Commands,
    bsp: &BspMap,
    shaders: &ShaderLibrary,
    settings: &RenderSettings,
    ambient: &mut GlobalAmbientLight,
    shadow_map: &mut DirectionalLightShadowMap,
) -> Vec<Entity> {
    let profile = settings.profile();
    let mut spawned = Vec::new();

    ambient.color = Color::srgb(0.95, 0.91, 0.85);
    ambient.brightness = profile.ambient_brightness;
    ambient.affects_lightmapped_meshes = false;
    shadow_map.size = profile.shadow_map_size;

    // 1. Directional Sun Light with Cascaded Shadow Maps tuned for Quake-unit world scale.
    let (sun_color, base_illuminance, sun_transform) = match find_map_sun_light(bsp, shaders) {
        Some(sun) => {
            let safe_rgb = if sun.color.is_finite() {
                sun.color
            } else {
                glam::Vec3::new(1.0, 0.96, 0.88)
            };
            let max_c = safe_rgb.x.max(safe_rgb.y).max(safe_rgb.z).max(1e-4);
            let norm_c = if max_c > 1.0 {
                safe_rgb / max_c
            } else {
                safe_rgb
            };
            let color = Color::srgb(
                norm_c.x.clamp(0.0, 1.0),
                norm_c.y.clamp(0.0, 1.0),
                norm_c.z.clamp(0.0, 1.0),
            );
            // Calibrate sun illuminance smoothly across stormy night -> blazing desert (#11) so
            // each map retains distinct specular highlights and dynamic-model shadow contrast.
            let base_lux = sun_base_illuminance_from_intensity(sun.intensity);
            let transform = sun_transform_from_zup_dir(sun.sun_direction_zup());
            tracing::info!(
                yaw = sun.yaw_deg,
                pitch = sun.pitch_deg,
                intensity = sun.intensity,
                base_lux,
                "spawned map directional sun from q3map_sun"
            );
            (color, base_lux, transform)
        }
        None => {
            let default_dir = glam::Vec3::new(0.45, 0.35, 0.82).normalize();
            (
                Color::srgb(1.0, 0.96, 0.88),
                1_600.0,
                sun_transform_from_zup_dir(default_dir),
            )
        }
    };

    let cascade_config = super::presets::sun_cascade_config(&profile);

    let sun_entity = commands
        .spawn((
            Name::new("MapSunLight"),
            MapEntity,
            MapSunLight { base_illuminance },
            DirectionalLight {
                color: sun_color,
                illuminance: base_illuminance * profile.sun_illuminance_scale,
                shadow_maps_enabled: profile.directional_shadows,
                // Baked BSP lightmaps supply diffuse GI & baked shadows; keep real-time sun
                // driving specular highlights, dynamic models, and crisp CSM shadows without
                // double-darkening lightmapped worldspawn geometry.
                affects_lightmapped_mesh_diffuse: false,
                shadow_depth_bias: 0.4,
                shadow_normal_bias: 2.5,
                ..default()
            },
            cascade_config,
            sun_transform,
            sun_render_layers(),
        ))
        .id();
    spawned.push(sun_entity);

    // 2. Budgeted pool of subtle atmospheric PointLights from BSP entities.
    let candidates = extract_static_point_lights(bsp, MAX_STATIC_POINT_LIGHTS);
    for (rank, light) in candidates.into_iter().enumerate() {
        let vis = if rank < profile.max_point_lights {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
        let pos_bevy = et_to_bevy_pos(light.origin_et);
        // Scale luminous power to Quake units (1m ≈ 36 units -> distance^2 is ~1300x larger).
        // Static BSP `light`/`corona` emitters are already baked into the BSP lightmap, so keep
        // `affects_lightmapped_mesh_diffuse: false` to provide specular highlights on wet/metallic
        // surfaces and illuminate dynamic models/players without double-lighting baked walls (#4).
        let lumens = (light.radius_et * light.radius_et * 360.0).clamp(6_000_000.0, 120_000_000.0);

        let base_color = Color::srgb(light.color_rgb[0], light.color_rgb[1], light.color_rgb[2]);
        let phase = (light.origin_et.x * 0.13 + light.origin_et.y * 0.29 + rank as f32 * 1.7)
            .rem_euclid(std::f32::consts::TAU);
        // PVS (#214): every cluster the light's range box touches. A light none of whose
        // clusters is potentially visible cannot reach a visible surface, so the PVS system
        // drops it from the views' render layers (the budget keeps owning `Visibility`).
        let reach = glam::Vec3::splat(light.radius_et);
        let pvs = PvsCluster::from_clusters(
            bsp.box_clusters(light.origin_et - reach, light.origin_et + reach),
        );
        let entity = commands
            .spawn((
                Name::new(format!("MapPointLight_{rank}")),
                MapEntity,
                MapPointLight {
                    budget_rank: rank,
                    static_rank: rank,
                    is_fire: light.is_fire,
                    base_intensity: lumens,
                    base_color,
                    flicker_phase: phase,
                },
                PointLight {
                    color: base_color,
                    intensity: lumens,
                    range: light.radius_et,
                    radius: 28.0,
                    shadow_maps_enabled: false,
                    affects_lightmapped_mesh_diffuse: false,
                    ..default()
                },
                Transform::from_translation(pos_bevy),
                vis,
                pvs,
                PvsCullByLayers,
                all_scene_layers(),
            ))
            .id();
        spawned.push(entity);
    }

    spawned
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_bsp::LIGHTMAP_BYTES;

    #[test]
    fn viewmodel_lighting_diffuse_matches_et_lit_and_shadowed_extremes() {
        use glam::Vec3 as G;
        // Sunlit outdoor cell (oasis-like bytes): overbright x4 saturates the lit side.
        let (amb, dir) = et_lighting_diffuse_linear(G::splat(0.2), G::splat(0.32), 4.0);
        assert!(
            (amb.x + dir.x - 1.0).abs() < 1e-4,
            "lit side = min(1, ambient + directed)"
        );
        // Ambient: (0.2 * 4) * 0.5 + 32/255 gamma.
        let expect = Color::srgb(0.4 + 32.0 / 255.0, 0.0, 0.0).to_linear().red;
        assert!((amb.x - expect).abs() < 1e-3);
        // Pitch-black cell keeps the RF_MINLIGHT floor and gets no directed light.
        let (amb, dir) = et_lighting_diffuse_linear(G::ZERO, G::ZERO, 4.0);
        assert!(amb.x > 0.0 && dir == Vec3::ZERO);
        // Hue is preserved when the overbright shift overflows.
        let (_, dir) = et_lighting_diffuse_linear(G::ZERO, G::new(0.5, 0.25, 0.0), 4.0);
        assert!(dir.x > dir.y && dir.z < 1e-6);
    }

    #[test]
    fn f32_to_f16_bits_encodes_key_values_accurately() {
        assert_eq!(f32_to_f16_bits(0.0), 0x0000);
        assert_eq!(f32_to_f16_bits(1.0), 0x3C00);
        assert_eq!(f32_to_f16_bits(2.0), 0x4000);
        assert_eq!(f32_to_f16_bits(0.5), 0x3800);
        assert_eq!(f32_to_f16_bits(-1.0), 0xBC00);
        // Clamps overflow cleanly instead of emitting +Inf.
        assert_eq!(f32_to_f16_bits(100_000.0), 0x7BFF);
    }

    #[test]
    fn lightmap_hdr_conversion_preserves_monotonicity_and_overbright() {
        let black = lightmap_texel_to_linear_hdr([0, 0, 0], DEFAULT_LIGHTMAP_OVERBRIGHT);
        let mid = lightmap_texel_to_linear_hdr([128, 128, 128], DEFAULT_LIGHTMAP_OVERBRIGHT);
        let white = lightmap_texel_to_linear_hdr([255, 255, 255], DEFAULT_LIGHTMAP_OVERBRIGHT);

        assert_eq!(black, [0.0, 0.0, 0.0]);
        // x4 in gamma space: 128 overflows and normalises to full white, like ET.
        assert!((mid[0] - 1.0).abs() < 1e-5);
        assert!((white[0] - 1.0).abs() < 1e-5);
        // A dark texel (16) becomes 64/255 in gamma space before linearisation.
        let dark = lightmap_texel_to_linear_hdr([16, 16, 16], DEFAULT_LIGHTMAP_OVERBRIGHT);
        assert!((dark[0] - (64.0_f32 / 255.0).powf(2.2)).abs() < 1e-5);
        // Overflow normalises by colour instead of saturating each channel.
        let warm = lightmap_texel_to_linear_hdr([128, 64, 32], DEFAULT_LIGHTMAP_OVERBRIGHT);
        assert!((warm[0] - 1.0).abs() < 1e-5);
        assert!((warm[1] - (127.5_f32 / 255.0).powf(2.2)).abs() < 1e-3);
        assert!(warm[2] < warm[1]);
    }

    #[test]
    fn decode_bsp_lightmap_produces_128x128_rgba8_srgb_image() {
        let lm = BspLightmap {
            data: vec![128; LIGHTMAP_BYTES],
        };
        let img = decode_bsp_lightmap(&lm, 2.0);
        assert_eq!(img.texture_descriptor.size.width, LIGHTMAP_WIDTH as u32);
        assert_eq!(img.texture_descriptor.size.height, LIGHTMAP_HEIGHT as u32);
        assert_eq!(img.texture_descriptor.format, TextureFormat::Rgba8UnormSrgb);
        assert_eq!(
            img.data.as_ref().map(Vec::len),
            Some(LIGHTMAP_WIDTH * LIGHTMAP_HEIGHT * 4)
        );
    }

    /// Exact sRGB EOTF (what the GPU applies when sampling `Rgba8UnormSrgb`).
    fn srgb_u8_to_linear(code: u8) -> f32 {
        let c = f32::from(code) / 255.0;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    #[test]
    fn srgb_lightmap_encoding_round_trips_within_one_code() {
        for byte in 0..=255_u8 {
            let linear = lightmap_texel_to_linear_hdr([byte; 3], DEFAULT_LIGHTMAP_OVERBRIGHT)[0];
            let code = linear_to_srgb_u8(linear);
            let decoded = srgb_u8_to_linear(code);
            // The hardware-decoded value is within about half an 8-bit sRGB step of the
            // previous `Rgba16Float` value.
            let lo = srgb_u8_to_linear(code.saturating_sub(1));
            let hi = srgb_u8_to_linear(code.saturating_add(1));
            assert!(linear >= lo - 1e-6 && linear <= hi + 1e-6, "byte {byte}");
            assert!((decoded - linear).abs() <= 0.6 * (hi - lo), "byte {byte}");
        }
        assert_eq!(linear_to_srgb_u8(0.0), 0);
        assert_eq!(linear_to_srgb_u8(1.0), 255);
        assert_eq!(linear_to_srgb_u8(f32::NAN), 0);
    }

    #[test]
    fn lightmap_atlas_packs_slabs_into_shared_pages() {
        let slab = |v: u8| vec![v; LIGHTMAP_WIDTH * LIGHTMAP_HEIGHT * 4];
        let slabs: Vec<Vec<u8>> = (0..18).map(|i| slab(i as u8)).collect();
        let (pages, tiles) = pack_lightmap_atlas(&slabs);
        assert_eq!(pages.len(), 1);
        let (w, h, pixels) = &pages[0];
        assert_eq!((*w, *h), (2048, 256));
        assert_eq!(tiles.len(), 18);
        // Tile 17 sits in row 1, column 1.
        let t = tiles[17];
        assert_eq!(t.page, 0);
        assert_eq!(t.uv_rect.min, Vec2::new(128.0 / 2048.0, 0.5));
        assert_eq!(t.uv_rect.max, Vec2::new(256.0 / 2048.0, 1.0));
        let texel = ((128 + 5) * 2048 + 128 + 7) * 4;
        assert_eq!(pixels[texel], 17);
        // Remapping keeps texel centres on the same texel (identical bilinear weights), while
        // clamping edge / out-of-range UVs to the half-texel inset so neighbours never bleed (#364).
        let uv = Vec2::new(7.5 / 128.0, 5.5 / 128.0);
        let page_uv = t.remap(uv);
        assert!((page_uv.x * 2048.0 - (128.0 + 7.5)).abs() < 1e-3);
        assert!((page_uv.y * 256.0 - (128.0 + 5.5)).abs() < 1e-3);
        let clamped_lo = t.remap(Vec2::new(-0.25, 0.0));
        let clamped_hi = t.remap(Vec2::new(1.5, 1.0));
        assert!((clamped_lo.x * 2048.0 - (128.0 + 0.5)).abs() < 1e-3);
        assert!((clamped_lo.y * 256.0 - (128.0 + 0.5)).abs() < 1e-3);
        assert!((clamped_hi.x * 2048.0 - (256.0 - 0.5)).abs() < 1e-3);
        assert!((clamped_hi.y * 256.0 - (256.0 - 0.5)).abs() < 1e-3);
        assert!(t.remap(Vec2::new(f32::NAN, f32::INFINITY)).is_finite());

        // More than one page worth of slabs spills into a second page.
        let many: Vec<Vec<u8>> = (0..LIGHTMAP_ATLAS_TILES_PER_PAGE + 1)
            .map(|_| slab(1))
            .collect();
        let (pages, tiles) = pack_lightmap_atlas(&many);
        assert_eq!(pages.len(), 2);
        assert_eq!((pages[0].0, pages[0].1), (2048, 2048));
        assert_eq!((pages[1].0, pages[1].1), (128, 128));
        assert_eq!(tiles.last().map(|t| t.page), Some(1));
    }

    #[test]
    fn external_lightmap_atlas_packs_mixed_sizes_and_spills_pages() {
        let make = |w: u32, h: u32, tag: u8| -> (u32, u32, Vec<u8>) {
            (w, h, vec![tag; (w as usize) * (h as usize) * 4])
        };
        // Mix of 256×256 and 512×512 (like `battery`) packs into a single <= 2048² page.
        let inputs = vec![
            make(256, 256, 10),
            make(512, 512, 20),
            make(256, 256, 30),
            make(256, 256, 40),
        ];
        let (pages, tiles) = pack_rgba_lightmap_atlas(&inputs);
        assert_eq!(pages.len(), 1);
        assert_eq!(tiles.len(), 4);
        let (pw, ph, ref pixels) = pages[0];
        assert!(pw <= MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM && ph <= MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
        for (idx, tag) in [10u8, 20, 30, 40].into_iter().enumerate() {
            let tile = tiles[idx];
            assert_eq!(tile.page, 0);
            let center = tile.remap(Vec2::splat(0.5));
            let px = ((center.x * pw as f32) as u32).min(pw - 1);
            let py = ((center.y * ph as f32) as u32).min(ph - 1);
            let off = ((py * pw + px) * 4) as usize;
            assert_eq!(pixels[off], tag, "tile {idx} pixel tag mismatch");
        }

        // Five 1024×1024 lightmaps overflow a 2048×2048 page into two pages.
        let big: Vec<_> = (0..5).map(|i| make(1024, 1024, i as u8 + 1)).collect();
        let (pages, tiles) = pack_rgba_lightmap_atlas(&big);
        assert_eq!(pages.len(), 2);
        assert_eq!(tiles.iter().filter(|t| t.page == 0).count(), 4);
        assert_eq!(tiles.iter().filter(|t| t.page == 1).count(), 1);

        // Untrusted bogus/oversized dimensions never OOM and stay capped to MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM (#360).
        let bogus = vec![(u32::MAX, u32::MAX, Vec::new())];
        let (pages, tiles) = pack_rgba_lightmap_atlas(&bogus);
        assert_eq!(pages.len(), 1);
        assert!(pages[0].0 <= MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
        assert!(pages[0].1 <= MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM);
        assert_eq!(tiles.len(), 1);
    }

    #[test]
    fn non_finite_entity_lights_and_sun_directions_are_sanitized() {
        let mut bsp = two_cell_lightgrid_bsp();
        bsp.entities = etgold_bsp::parse_entities(
            r#"{
"classname" "light"
"origin" "NaN 0 0"
"light" "300"
}
{
"classname" "light"
"origin" "10 20 30"
"light" "inf"
}
{
"classname" "light"
"origin" "10 20 30"
"light" "300"
"_color" "NaN inf 0.5"
}
"#,
        )
        .expect("entities");
        let lights = extract_static_point_lights(&bsp, 8);
        assert_eq!(lights.len(), 2);
        assert!(lights.iter().all(|l| l.origin_et.is_finite()
            && l.radius_et.is_finite()
            && l.priority.is_finite()
            && l.color_rgb.iter().all(|c| c.is_finite())));

        let tf = sun_transform_from_zup_dir(glam::Vec3::new(f32::NAN, f32::INFINITY, 0.0));
        assert!(tf.translation.is_finite() && tf.rotation.is_finite());
    }

    #[test]
    fn sun_transform_points_incoming_rays_from_sun_toward_origin() {
        // Sun directly overhead (+Z in ET -> +Y in Bevy) shines straight down (-Y in Bevy).
        let t = sun_transform_from_zup_dir(glam::Vec3::Z);
        let light_ray_dir = t.forward().as_vec3();
        assert!((light_ray_dir - Vec3::NEG_Y).length() < 1e-4);

        // Sun in East (+X in ET -> +X in Bevy) shines West (-X in Bevy).
        let t_east = sun_transform_from_zup_dir(glam::Vec3::X);
        let ray_east = t_east.forward().as_vec3();
        assert!((ray_east - Vec3::NEG_X).length() < 1e-4);
    }

    #[test]
    fn lightgrid_sampling_distinguishes_bright_outdoor_and_dim_indoor_cells() {
        let bsp = two_cell_lightgrid_bsp();

        let indoor = lightgrid_entity_tint(&bsp, et_to_bevy_pos(glam::Vec3::new(0.0, 0.0, 0.0)));
        let outdoor = lightgrid_entity_tint(&bsp, et_to_bevy_pos(glam::Vec3::new(64.0, 0.0, 0.0)));
        let indoor_s = indoor.to_srgba();
        let outdoor_s = outdoor.to_srgba();
        assert!(indoor_s.red >= LIGHTGRID_MIN_FLOOR - 1e-4);
        assert!(outdoor_s.red > indoor_s.red + 0.4);
        assert_ne!(
            quantize_lightgrid_color(indoor),
            quantize_lightgrid_color(outdoor)
        );

        let tinted = multiply_srgb_colors(Color::srgba(0.5, 1.0, 0.5, 0.8), outdoor);
        assert!((tinted.to_srgba().alpha - 0.8).abs() < 1e-4);

        // Verify the ECS system points LightgridLit entities at a tinted shared variant.
        let mut app = lightgrid_app(bsp);
        let mat_handle = app
            .world_mut()
            .resource_mut::<Assets<StandardMaterial>>()
            .add(StandardMaterial::default());
        let entity = app
            .world_mut()
            .spawn((
                GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(0.0, 0.0, 0.0))),
                LightgridLit::default(),
                MeshMaterial3d(mat_handle.clone()),
            ))
            .id();
        app.update();

        let current = app
            .world()
            .get::<MeshMaterial3d<StandardMaterial>>(entity)
            .expect("material")
            .0
            .clone();
        assert_ne!(current, mat_handle, "the template itself is never tinted");
        let mats = app.world().resource::<Assets<StandardMaterial>>();
        let mat = mats.get(&current).expect("variant");
        assert!((mat.base_color.to_srgba().red - indoor_s.red).abs() < 2.0 / 31.0);
        assert_eq!(mats.get(&mat_handle).unwrap().base_color, Color::WHITE);
    }

    /// Two-cell lightgrid: dark at ET `x = 0`, bright at ET `x = 64`.
    fn two_cell_lightgrid_bsp() -> BspMap {
        use etgold_bsp::{
            BSP_MAGIC, BSP_VERSION, BspHeader, BspVisData, LUMP_COUNT, LightGrid, LightGridCell,
            LumpDirEntry,
        };

        // 2x1x1 lightgrid: x=0 is dark indoor (ambient 40, directed 20), x=1 is sunlit outdoor.
        let grid = LightGrid {
            origin: glam::Vec3::ZERO,
            cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
            bounds: [2, 1, 1],
            cells: vec![
                LightGridCell {
                    ambient: [40, 35, 30],
                    directed: [20, 20, 20],
                    lat_long: [0, 0],
                },
                LightGridCell {
                    ambient: [200, 190, 175],
                    directed: [240, 230, 200],
                    lat_long: [0, 0],
                },
            ],
        };
        BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: Vec::new(),
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: grid,
            vis_data: BspVisData::default(),
        }
    }

    fn lightgrid_app(bsp: BspMap) -> App {
        let mut app = App::new();
        app.init_resource::<LoadedMapAssets>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Q3EnhancedMaterial>>()
            .init_resource::<ModelMaterialCache>()
            .init_resource::<Q3MaterialAnimations>()
            .add_systems(Update, update_dynamic_lightgrid_system);
        app.world_mut().resource_mut::<LoadedMapAssets>().bsp = Some(std::sync::Arc::new(bsp));
        app
    }

    #[test]
    fn lightgrid_roots_share_cached_variants_and_swap_child_handles_in_place() {
        let mut app = lightgrid_app(two_cell_lightgrid_bsp());
        let template = app
            .world_mut()
            .resource_mut::<Assets<StandardMaterial>>()
            .add(StandardMaterial::default());
        let model = ModelMaterial::Standard(template.clone());
        let spawn_model = |app: &mut App, et_x: f32| {
            let pos = et_to_bevy_pos(glam::Vec3::new(et_x, 0.0, 0.0));
            let root = app
                .world_mut()
                .spawn((
                    Transform::default(),
                    GlobalTransform::from_translation(pos),
                    LightgridLit::default(),
                ))
                .id();
            let child = app
                .world_mut()
                .spawn((
                    MeshMaterial3d(template.clone()),
                    LightgridTemplate(model.clone()),
                    ChildOf(root),
                ))
                .id();
            (root, child)
        };
        let handle = |app: &App, e: Entity| {
            app.world()
                .get::<MeshMaterial3d<StandardMaterial>>(e)
                .unwrap()
                .0
                .clone()
        };
        let (_, a) = spawn_model(&mut app, 0.0);
        let (_, b) = spawn_model(&mut app, 0.0);
        let (far_root, c) = spawn_model(&mut app, 64.0);
        app.update();

        // Same lightgrid bucket -> identical (batchable) variant handles; other bucket differs.
        assert_eq!(handle(&app, a), handle(&app, b));
        assert_ne!(handle(&app, a), handle(&app, c));
        assert_ne!(handle(&app, a), template);
        assert_eq!(
            app.world().resource::<ModelMaterialCache>().variant_count(),
            2
        );
        let mats_before = app.world().resource::<Assets<StandardMaterial>>().len();

        // Moving into the dark bucket swaps the child's handle to the shared variant; no new
        // material asset is created and the template stays untouched.
        let moved = GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::ZERO));
        app.world_mut().entity_mut(far_root).insert(moved);
        app.update();
        assert_eq!(handle(&app, c), handle(&app, a));
        assert_eq!(
            app.world().resource::<Assets<StandardMaterial>>().len(),
            mats_before
        );
        assert_eq!(
            app.world()
                .resource::<Assets<StandardMaterial>>()
                .get(&template)
                .unwrap()
                .base_color,
            Color::WHITE
        );

        // A part attached later under an already-lit root picks up the root's variant.
        let late = app
            .world_mut()
            .spawn((
                MeshMaterial3d(template.clone()),
                LightgridTemplate(model.clone()),
                ChildOf(far_root),
            ))
            .id();
        app.update();
        assert_eq!(handle(&app, late), handle(&app, a));
    }

    /// Lightgrid of `bounds` cells (`cell` units) whose cells come from `cell_at(x, y, z)`.
    fn lightgrid_bsp(
        cell: glam::Vec3,
        bounds: [usize; 3],
        cell_at: impl Fn(usize, usize, usize) -> etgold_bsp::LightGridCell,
    ) -> BspMap {
        let mut bsp = two_cell_lightgrid_bsp();
        let mut cells = Vec::with_capacity(bounds[0] * bounds[1] * bounds[2]);
        for z in 0..bounds[2] {
            for y in 0..bounds[1] {
                for x in 0..bounds[0] {
                    cells.push(cell_at(x, y, z));
                }
            }
        }
        bsp.light_grid = etgold_bsp::LightGrid {
            origin: glam::Vec3::ZERO,
            cell_size: cell,
            bounds,
            cells,
        };
        bsp
    }

    fn assert_finite_sample((amb, dir_col, dir): (Vec3, Vec3, Vec3)) {
        assert!(amb.is_finite() && dir_col.is_finite() && dir.is_finite());
        assert!(
            (dir.length() - 1.0).abs() < 1e-4,
            "unit direction, got {dir:?}"
        );
        let floor = Color::srgb(LIGHTGRID_MIN_FLOOR, 0.0, 0.0).to_linear().red;
        assert!(
            amb.min_element() >= floor - 1e-5,
            "ambient floor, got {amb:?}"
        );
    }

    #[test]
    fn coarse_lightgrid_interpolates_smoothly_without_pops_or_nans() {
        // 2x1x1 grid of 512-unit cells (a coarse custom-map lightgrid): dark bunker cell next to
        // a sunlit one, with different light directions.
        let bsp = lightgrid_bsp(
            glam::Vec3::new(512.0, 512.0, 512.0),
            [2, 1, 1],
            |x, _, _| {
                if x == 0 {
                    etgold_bsp::LightGridCell {
                        ambient: [14, 12, 11],
                        directed: [6, 6, 6],
                        lat_long: [0, 0],
                    }
                } else {
                    etgold_bsp::LightGridCell {
                        ambient: [55, 52, 48],
                        directed: [75, 70, 62],
                        lat_long: [40, 64],
                    }
                }
            },
        );
        let mut prev: Option<(Vec3, Vec3, Vec3)> = None;
        let mut max_step = 0.0_f32;
        for i in 0..=64 {
            let et = glam::Vec3::new(i as f32 * 8.0, 0.0, 0.0);
            let sample = sample_lightgrid_directional_et(&bsp, et).expect("lightgrid");
            assert_finite_sample(sample);
            if let Some((amb, dir_col, dir)) = prev {
                let step = (sample.0 - amb)
                    .abs()
                    .max_element()
                    .max((sample.1 - dir_col).abs().max_element());
                max_step = max_step.max(step);
                // Moving 8 units never swings the light direction abruptly.
                assert!(sample.2.dot(dir) > 0.9, "direction pop at x = {}", et.x);
                // Brightness never decreases walking from the bunker into the sun.
                assert!(sample.0.x >= amb.x - 1e-5);
            }
            prev = Some(sample);
        }
        // 8-unit steps across a 512-unit cell: no lighting pop larger than a few percent.
        assert!(max_step < 0.06, "largest per-step change {max_step}");
        // The flat-tint fallback also stays continuous (bucketed, so at most one 5-bit step).
        let mut prev_q: Option<[u8; 3]> = None;
        for i in 0..=64 {
            let q = quantize_lightgrid_color(lightgrid_et_tint(
                &bsp,
                glam::Vec3::new(i as f32 * 8.0, 0.0, 0.0),
            ));
            if let Some(p) = prev_q {
                for c in 0..3 {
                    assert!(q[c].abs_diff(p[c]) <= 1, "flat tint pop {p:?} -> {q:?}");
                }
            }
            prev_q = Some(q);
        }
    }

    #[test]
    fn dark_interior_lightgrid_keeps_readable_floor_and_safe_direction() {
        // Pitch-black interior (night / `-nolight` compiles): zero ambient, zero directed.
        let bsp = lightgrid_bsp(glam::Vec3::new(64.0, 64.0, 128.0), [3, 3, 2], |_, _, _| {
            etgold_bsp::LightGridCell {
                ambient: [0, 0, 0],
                directed: [0, 0, 0],
                lat_long: [0, 0],
            }
        });
        for p in [
            glam::Vec3::ZERO,
            glam::Vec3::new(70.0, 90.0, 40.0),
            glam::Vec3::new(-500.0, 9000.0, -64.0), // outside the grid: clamped
        ] {
            let (amb, dir_col, dir) =
                sample_lightgrid_directional_et(&bsp, p).expect("lightgrid present");
            assert_finite_sample((amb, dir_col, dir));
            assert_eq!(dir_col, Vec3::ZERO, "no directed light indoors");
            // Flat path keeps the same silhouette floor.
            let tint = lightgrid_et_tint(&bsp, p).to_srgba();
            assert!(tint.red >= LIGHTGRID_MIN_FLOOR - 1e-5);
            // Viewmodel calibration keeps ET's RF_MINLIGHT floor.
            let (vm_amb, vm_dir, _) =
                sample_viewmodel_lightgrid_et(&bsp, p, DEFAULT_LIGHTMAP_OVERBRIGHT).expect("vm");
            assert!(vm_amb.min_element() > 0.0 && vm_dir == Vec3::ZERO);
        }
        // A dim (not black) interior stays clearly darker than a sunlit cell, above the floor.
        let dim = lightgrid_bsp(glam::Vec3::new(64.0, 64.0, 128.0), [1, 1, 1], |_, _, _| {
            etgold_bsp::LightGridCell {
                ambient: [24, 22, 20],
                directed: [8, 8, 7],
                lat_long: [128, 200],
            }
        });
        let (amb, _, _) = sample_lightgrid_directional_et(&dim, glam::Vec3::ZERO).unwrap();
        let sun = sample_lightgrid_directional_et(&two_cell_lightgrid_bsp(), glam::Vec3::X * 64.0)
            .unwrap();
        assert!(amb.x < sun.0.x);
        assert_finite_sample((amb, Vec3::ZERO, Vec3::Y));

        // Verify calibrated sun + ambient against Bevy's default camera exposure matches
        // lightmapped world brightness (~1.0–1.5x) in both sun and shadow (#317).
        let exposure = bevy::camera::Exposure::default().exposure();
        let enhanced = super::super::presets::VisualPreset::EtGold.profile();
        let sun_diffuse =
            (1_650.0 * enhanced.sun_illuminance_scale / std::f32::consts::PI) * exposure;
        let ambient_fill = enhanced.ambient_brightness * exposure;
        let total = sun_diffuse + ambient_fill;
        assert!(
            ambient_fill >= 0.85,
            "shaded dynamic models must not double-darken below lightmaps, got {ambient_fill}"
        );
        assert!(
            (1.2..=1.8).contains(&total),
            "calibrated outdoor sun+ambient factor should match world lightmaps, got {total}"
        );
    }

    #[test]
    fn directional_lightgrid_is_active_by_default_on_lit_q3_models() {
        use crate::render::material::Q3_EXP_DIR_LIGHTGRID;
        let mut app = lightgrid_app(two_cell_lightgrid_bsp());
        app.insert_resource(RenderSettings::with_preset(
            super::super::presets::VisualPreset::EtGold,
        ))
        .init_resource::<VisualLabConfig>();
        let template = app
            .world_mut()
            .resource_mut::<Assets<Q3EnhancedMaterial>>()
            .add(Q3EnhancedMaterial::default());
        let entity = app
            .world_mut()
            .spawn((
                GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(64.0, 0.0, 0.0))),
                LightgridLit::default(),
                MeshMaterial3d(template.clone()),
            ))
            .id();
        let params = |app: &App| {
            let h = &app
                .world()
                .get::<MeshMaterial3d<Q3EnhancedMaterial>>(entity)
                .expect("material")
                .0;
            app.world()
                .resource::<Assets<Q3EnhancedMaterial>>()
                .get(h)
                .expect("variant")
                .extension
                .params
        };

        // Unified directional lightgrid irradiance is active by default (even with Visual Lab off)
        // across both Enhanced and Classic whenever the map provides a lightgrid lump.
        app.update();
        let p = params(&app);
        assert_ne!(p.exp_info.x & Q3_EXP_DIR_LIGHTGRID, 0);
        assert_eq!(p.exp_lg_ambient.w, 1.0);
        assert!(p.exp_lg_dir.truncate().is_finite());
        assert!((p.exp_lg_dir.truncate().length() - 1.0).abs() < 0.02);

        app.insert_resource(RenderSettings::with_preset(
            super::super::presets::VisualPreset::Classic,
        ));
        app.update();
        assert_ne!(params(&app).exp_info.x & Q3_EXP_DIR_LIGHTGRID, 0);

        // The shared template itself is never modified.
        let t = app
            .world()
            .resource::<Assets<Q3EnhancedMaterial>>()
            .get(&template)
            .unwrap()
            .extension
            .params;
        assert_eq!(t.exp_info.x, 0);
    }

    #[test]
    fn lightmap_hdr_unclamped_preserves_midtones_hue_and_overbright_headroom() {
        let scale = DEFAULT_LIGHTMAP_OVERBRIGHT;
        assert_eq!(
            lightmap_texel_to_linear_hdr_unclamped([0, 0, 0], scale),
            [0.0, 0.0, 0.0]
        );
        // Below overflow (max * 4 <= 255): bit-identical to SDR helper.
        assert_eq!(
            lightmap_texel_to_linear_hdr_unclamped([16, 32, 48], scale),
            lightmap_texel_to_linear_hdr([16, 32, 48], scale)
        );
        // Above overflow: monotonic HDR headroom > 1.0 bounded by LIGHTMAP_HDR_MAX_PEAK.
        let mid_bright = lightmap_texel_to_linear_hdr_unclamped([128, 128, 128], scale);
        let peak = lightmap_texel_to_linear_hdr_unclamped([255, 255, 255], scale);
        assert!(mid_bright[0] > 1.0 && mid_bright[0] < peak[0]);
        assert!(peak[0] > 1.3 && peak[0] <= LIGHTMAP_HDR_MAX_PEAK);

        // Hue-preserving: dividing out `max > 1.0` (as Classic does in-shader) recovers the exact
        // SDR hue-normalized texel.
        let warm_hdr = lightmap_texel_to_linear_hdr_unclamped([180, 90, 45], scale);
        let warm_sdr = lightmap_texel_to_linear_hdr([180, 90, 45], scale);
        assert!(warm_hdr[0] > 1.0);
        for c in 0..3 {
            assert!((warm_hdr[c] / warm_hdr[0] - warm_sdr[c]).abs() < 1e-5);
        }

        // Non-finite / negative scales degrade safely without NaNs.
        let nan_safe = lightmap_texel_to_linear_hdr_unclamped([128, 64, 32], f32::NAN);
        assert!(nan_safe.iter().all(|v| v.is_finite()) && nan_safe[0] > 1.0);
        assert_eq!(
            lightmap_texel_to_linear_hdr_unclamped([255, 255, 255], -2.0),
            [0.0, 0.0, 0.0]
        );
    }

    #[test]
    fn build_map_lightmaps_emits_rgba16_float_hdr_atlas_with_overbright_headroom() {
        let mut bsp = two_cell_lightgrid_bsp();
        bsp.lightmaps.push(BspLightmap {
            data: vec![180; LIGHTMAP_BYTES],
        });
        let vfs = Vfs::mount(etgold_vfs::VfsConfig::default()).expect("empty vfs");
        let mut images = Assets::<Image>::default();
        let lm = build_map_lightmaps(
            &bsp,
            &vfs,
            "maps/fueldump.bsp",
            &mut images,
            DEFAULT_LIGHTMAP_OVERBRIGHT,
        );
        assert_eq!(lm.pages.len(), 1);
        assert_eq!(lm.tiles.len(), 1);
        let img = images.get(&lm.pages[0]).expect("hdr atlas page");
        assert_eq!(img.texture_descriptor.format, TextureFormat::Rgba16Float);
        let data = img.data.as_ref().expect("atlas bytes");
        assert_eq!(
            data.len(),
            LIGHTMAP_WIDTH * LIGHTMAP_HEIGHT * F16_BYTES_PER_PIXEL
        );
        let r_bits = u16::from_le_bytes([data[0], data[1]]);
        let a_bits = u16::from_le_bytes([data[6], data[7]]);
        let expected =
            lightmap_texel_to_linear_hdr_unclamped([180, 180, 180], DEFAULT_LIGHTMAP_OVERBRIGHT);
        assert_eq!(r_bits, f32_to_f16_bits(expected[0]));
        assert!(
            r_bits > f32_to_f16_bits(1.0),
            "overbright snow lightmap texel must exceed 1.0 linear HDR"
        );
        assert_eq!(a_bits, f32_to_f16_bits(1.0));
    }

    #[test]
    fn sun_base_illuminance_spans_stock_maps_monotonically() {
        let dark = sun_base_illuminance_from_intensity(0.0);
        let radar = sun_base_illuminance_from_intensity(10.0);
        let goldrush = sun_base_illuminance_from_intensity(60.0);
        let railgun = sun_base_illuminance_from_intensity(90.0);
        let fueldump = sun_base_illuminance_from_intensity(120.0);
        let battery = sun_base_illuminance_from_intensity(140.0);
        let reference = sun_base_illuminance_from_intensity(150.0);
        let oasis = sun_base_illuminance_from_intensity(180.0);
        let bright_custom = sun_base_illuminance_from_intensity(250.0);
        let capped = sun_base_illuminance_from_intensity(600.0);

        assert!(dark > 0.0 && dark < radar);
        assert!(radar < goldrush && goldrush < railgun && railgun < fueldump);
        assert!(fueldump < battery && battery < reference && reference < oasis);
        assert!(oasis < bright_custom && bright_custom < capped);
        assert!((reference - 1_650.0).abs() < 1e-3);
        assert!(
            radar < 400.0,
            "stormy night radar should stay dim, got {radar}"
        );
        assert!(
            goldrush < 900.0,
            "moonlit goldrush should stay cool/dim, got {goldrush}"
        );
        assert!(
            oasis > 1_800.0,
            "desert oasis sun should be strong, got {oasis}"
        );
        assert!((sun_base_illuminance_from_intensity(f32::NAN) - 1_650.0).abs() < 1e-3);
        assert_eq!(sun_base_illuminance_from_intensity(-40.0), dark);
    }

    #[test]
    fn spawn_map_lighting_disables_lightmapped_diffuse_on_static_point_lights() {
        let mut bsp = two_cell_lightgrid_bsp();
        bsp.shaders.push(etgold_bsp::BspShader {
            name: "textures/skies/goldrush_sky".to_owned(),
            surface_flags: 0,
            content_flags: 0,
        });
        bsp.entities = etgold_bsp::parse_entities(
            r#"{
"classname" "light"
"origin" "16 32 64"
"light" "250"
}
{
"classname" "corona"
"origin" "80 32 64"
"scale" "2"
"_color" "1 0.8 0.5"
}
"#,
        )
        .expect("entities");

        let mut shaders = ShaderLibrary::new();
        shaders.add_script(
            r"
            textures/skies/goldrush_sky
            {
                surfaceparm sky
                q3map_sun 0.78 0.84 1.0 60 120 45
            }
            ",
        );

        let mut app = App::new();
        let settings = RenderSettings::default();
        let mut ambient = GlobalAmbientLight::default();
        let mut shadow_map = DirectionalLightShadowMap::default();
        {
            let mut commands = app.world_mut().commands();
            spawn_map_lighting(
                &mut commands,
                &bsp,
                &shaders,
                &settings,
                &mut ambient,
                &mut shadow_map,
            );
        }
        app.world_mut().flush();

        let world = app.world_mut();
        let mut point_q = world.query::<(&MapPointLight, &PointLight)>();
        let points: Vec<_> = point_q.iter(world).collect();
        assert_eq!(points.len(), 2);
        for (_, light) in points {
            assert!(
                !light.affects_lightmapped_mesh_diffuse,
                "static BSP MapPointLights must not double-light baked walls (#4)"
            );
        }

        let mut sun_q = world.query::<(&MapSunLight, &DirectionalLight)>();
        let (sun_meta, dir_light) = sun_q.single(world).expect("map sun");
        assert!(!dir_light.affects_lightmapped_mesh_diffuse);
        assert!(
            (sun_meta.base_illuminance - sun_base_illuminance_from_intensity(60.0)).abs() < 1e-3
        );
    }

    #[test]
    fn lightgrid_irradiance_volume_computes_spatial_hull_gradient_and_skips_solid_walls() {
        // 3x3x3 grid: dark at ET x=0/y=0/z=0, bright along +X, +Y, +Z.
        // Keep byte values in the realistic unsaturated Q3Map2 lightgrid range (under 64 so
        // `DEFAULT_LIGHTMAP_OVERBRIGHT = 4.0` does not clamp every cell to 1.0).
        // Recall ET Z-up -> Bevy Y-up mapping: (+X, +Y, +Z)_et -> (+X, +Z, -Y)_bevy.
        let bsp = lightgrid_bsp(glam::Vec3::new(64.0, 64.0, 64.0), [3, 3, 3], |x, y, z| {
            let base = 10 + (x as u8) * 12 + (y as u8) * 8 + (z as u8) * 10;
            let dir = base / 2;
            etgold_bsp::LightGridCell {
                ambient: [base, base, base],
                directed: [dir, dir, dir],
                lat_long: [48, 32],
            }
        });
        let center_et = glam::Vec3::new(64.0, 64.0, 64.0);
        let vol = sample_lightgrid_irradiance_volume_et(&bsp, center_et, LIGHTGRID_HULL_PROBE_STEP)
            .expect("volume sample");
        assert!(vol.gradient_bevy.is_finite());
        assert!(
            vol.gradient_bevy.x > 0.001,
            "increasing light along +X_et must yield positive Bevy +X gradient: {:?}",
            vol.gradient_bevy
        );
        assert!(
            vol.gradient_bevy.y > 0.001,
            "increasing light along +Z_et must yield positive Bevy +Y gradient: {:?}",
            vol.gradient_bevy
        );
        assert!(
            vol.gradient_bevy.z < -0.001,
            "increasing light along +Y_et must yield negative Bevy -Z gradient: {:?}",
            vol.gradient_bevy
        );

        // Adjacent solid/unlit zero voxel (-X_et = 0) must be skipped instead of pulling a
        // uniformly lit hall next to a wall toward pitch black.
        let wall_bsp = lightgrid_bsp(glam::Vec3::new(64.0, 64.0, 64.0), [3, 1, 1], |x, _, _| {
            if x == 0 {
                etgold_bsp::LightGridCell {
                    ambient: [0, 0, 0],
                    directed: [0, 0, 0],
                    lat_long: [0, 0],
                }
            } else {
                etgold_bsp::LightGridCell {
                    ambient: [80, 78, 72],
                    directed: [60, 56, 50],
                    lat_long: [0, 0],
                }
            }
        });
        let near_wall = sample_lightgrid_irradiance_volume_et(
            &wall_bsp,
            glam::Vec3::new(64.0, 0.0, 0.0),
            LIGHTGRID_HULL_PROBE_STEP,
        )
        .expect("near wall");
        assert!(
            near_wall.gradient_bevy.x.abs() < 0.002,
            "solid wall voxel must not induce a false dark gradient across uniform room: {:?}",
            near_wall.gradient_bevy
        );

        // End-to-end ECS check: a dynamic model standing on a shadow boundary writes a non-zero
        // `exp_lg_grad` with `hull_radius = LIGHTGRID_DEFAULT_HULL_RADIUS`.
        let mut app = lightgrid_app(bsp);
        let template = app
            .world_mut()
            .resource_mut::<Assets<Q3EnhancedMaterial>>()
            .add(Q3EnhancedMaterial::default());
        let entity = app
            .world_mut()
            .spawn((
                GlobalTransform::from_translation(et_to_bevy_pos(center_et)),
                LightgridLit::default(),
                MeshMaterial3d(template),
            ))
            .id();
        app.update();
        let mat_h = &app
            .world()
            .get::<MeshMaterial3d<Q3EnhancedMaterial>>(entity)
            .expect("variant")
            .0;
        let params = app
            .world()
            .resource::<Assets<Q3EnhancedMaterial>>()
            .get(mat_h)
            .expect("material")
            .extension
            .params;
        assert_eq!(params.exp_lg_grad.w, LIGHTGRID_DEFAULT_HULL_RADIUS);
        assert!(params.exp_lg_grad.x > 0.0);
        assert!(params.exp_lg_grad.y > 0.0);
        assert!(params.exp_lg_grad.z < 0.0);
    }
}
