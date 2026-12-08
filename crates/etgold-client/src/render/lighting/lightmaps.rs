//! Baked lightmaps: ET `R_ColorShiftLightingBytes` texel conversion, `Rgba16Float` encoding and
//! the embedded-slab / external `lm_XXXX` atlas packers behind [`build_map_lightmaps`].

use bevy::asset::RenderAssetUsages;
use bevy::image::ImageSampler;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_bsp::{BspLightmap, BspMap, LIGHTMAP_HEIGHT, LIGHTMAP_WIDTH};
use etgold_vfs::Vfs;
use image::{ImageFormat, RgbaImage};

use crate::render::bsp_loader::ImageSink;

use super::*;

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
/// overbright Q3Map2 lightmap texels. Keeps sunlit snow and desert sandstone punchy above
/// `1.0` for HDR tonemapping without blowing out diffuse albedo or triggering bloom on walls.
pub const LIGHTMAP_HDR_MAX_PEAK: f32 = 1.55;

/// Half-saturation overflow excess (`max / 255 - 1`) for the smooth HDR overbright headroom curve
/// in [`lightmap_texel_to_linear_hdr_unclamped`].
const LIGHTMAP_HDR_OVERBRIGHT_KNEE: f32 = 1.25;

/// Convert a single gamma-encoded Quake 3 lightmap RGB8 texel into linear HDR RGB, preserving
/// hue and real HDR headroom above `1.0` (up to [`LIGHTMAP_HDR_MAX_PEAK`]) when `overbright_scale`
/// overflows `255`.
///
/// Below the `255` overflow point (shadows and midtones), this is identical to
#[inline]
fn gamma_22_lut() -> &'static [f32; 256] {
    static LUT: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
    LUT.get_or_init(|| std::array::from_fn(|i| (i as f32 / 255.0).powf(2.2)))
}

#[inline]
fn gamma_22_fast(unit: f32) -> f32 {
    let clamped = unit.clamp(0.0, 1.0);
    let scaled = clamped * 255.0;
    let idx = scaled as usize;
    let lut = gamma_22_lut();
    if idx >= 255 {
        return lut[255];
    }
    let frac = scaled - idx as f32;
    if frac <= 1e-6 {
        lut[idx]
    } else {
        lut[idx] + (lut[idx + 1] - lut[idx]) * frac
    }
}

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
        return c.map(|v| gamma_22_fast(v / 255.0));
    }
    let norm = 255.0 / max;
    let base = c.map(|v| gamma_22_fast((v * norm) / 255.0));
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

/// Byte stride of an `Rgba16Float` pixel (`4 × 2` bytes).
pub(super) const F16_BYTES_PER_PIXEL: usize = 8;

/// `Rgba16Float` little-endian encoding of `(1.0, 1.0, 1.0, 1.0)` (`0x3C00` per channel).
const F16_WHITE_PIXEL: [u8; F16_BYTES_PER_PIXEL] = [0x00, 0x3C, 0x00, 0x3C, 0x00, 0x3C, 0x00, 0x3C];

/// Appends one RGB8 lightmap texel as an `Rgba16Float` pixel with un-clamped HDR overbright
/// headroom (see [`lightmap_texel_to_linear_hdr_unclamped`]).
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

/// Builds an `Rgba16Float` HDR lightmap [`Image`] from encoded half-float pixels.
fn lightmap_hdr_image(width: u32, height: u32, bytes: Vec<u8>) -> Image {
    let mut image = Image::new(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        bytes,
        TextureFormat::Rgba16Float,
        // Lightmaps are never read back on the CPU: drop the main-world copy after upload.
        RenderAssetUsages::RENDER_WORLD,
    );
    // Canonical linear clamp-to-edge sampler (no label), shared by every page.
    image.sampler = ImageSampler::linear();
    image
}

/// Maximum number of external `maps/<map>/lm_XXXX.*` lightmaps scanned for an untrusted BSP.
/// Stock W:ET maps use far fewer than 100.
pub const MAX_EXTERNAL_LIGHTMAPS: usize = 1024;

/// Maximum source dimension accepted when decoding an external lightmap before downscaling to
/// [`MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM`].
const MAX_EXTERNAL_LIGHTMAP_SOURCE_DIM: u32 = MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM * 2;

/// Decoder allocation cap (64 MiB) for a single untrusted external lightmap.
const MAX_EXTERNAL_LIGHTMAP_DECODE_ALLOC: u64 = 64 * 1024 * 1024;

/// Total decoded-pixel budget across all external lightmaps of one map: sixteen full
/// 2048² atlas pages (≈512 MiB as `Rgba16Float`). Each file is capped individually, but a
/// malicious `.pk3` can ship up to [`MAX_EXTERNAL_LIGHTMAPS`] tiny, highly-compressible
/// 2048² images (≈32 GiB decoded), so loading stops once this running total is exceeded.
pub const MAX_EXTERNAL_LIGHTMAP_TOTAL_PIXELS: u64 =
    16 * (MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM as u64) * (MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM as u64);

/// Adds a `width × height` lightmap to the running external-lightmap pixel total, returning
/// the new total, or `None` once [`MAX_EXTERNAL_LIGHTMAP_TOTAL_PIXELS`] would be exceeded.
pub(super) fn add_external_lightmap_pixels(used: u64, width: u32, height: u32) -> Option<u64> {
    used.checked_add(u64::from(width) * u64::from(height))
        .filter(|&total| total <= MAX_EXTERNAL_LIGHTMAP_TOTAL_PIXELS)
}

/// Ensures an external lightmap does not exceed [`MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM`] on either axis,
/// downscaling proportionally when oversized.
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
/// limits, downscaling to [`MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM`] if needed.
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

/// Encodes an [`RgbaImage`] into `(width, height, Rgba16Float)` bytes with un-clamped HDR
/// overbright headroom, downscaling if either dimension exceeds
/// [`MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM`].
fn rgba_lightmap_f16_bytes(rgba: RgbaImage, overbright_scale: f32) -> (u32, u32, Vec<u8>) {
    let src = cap_external_lightmap_rgba(rgba);
    if src.width() == 0 || src.height() == 0 {
        return (1, 1, F16_WHITE_PIXEL.to_vec());
    }
    let mut bytes = Vec::with_capacity(src.as_raw().len() * 2);
    for px in src.pixels() {
        push_lightmap_texel_f16(&mut bytes, [px[0], px[1], px[2]], overbright_scale);
    }
    (src.width(), src.height(), bytes)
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
    /// [`Self::remap`] away from neighbouring atlas tiles.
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
    /// neighbouring atlas tile seams.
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

/// Map lightmaps packed into atlas pages: both embedded 128×128 slabs and external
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

/// One packed atlas page: `(width, height, Rgba16Float pixels)`.
type LightmapAtlasPage = (u32, u32, Vec<u8>);

/// Packs fixed 128×128 `Rgba16Float` lightmap slabs into 2048²-capped atlas pages (unit white
/// where no slab lands).
pub(super) fn pack_lightmap_atlas(
    slabs: &[Vec<u8>],
) -> (Vec<LightmapAtlasPage>, Vec<LightmapTile>) {
    const TILE: usize = LIGHTMAP_WIDTH;
    const BPP: usize = F16_BYTES_PER_PIXEL;
    let mut pages = Vec::new();
    let mut tiles = Vec::with_capacity(slabs.len());
    for (page_idx, chunk) in slabs.chunks(LIGHTMAP_ATLAS_TILES_PER_PAGE).enumerate() {
        let cols = chunk.len().min(LIGHTMAP_ATLAS_TILES_PER_ROW);
        let rows = chunk.len().div_ceil(LIGHTMAP_ATLAS_TILES_PER_ROW);
        let (width, height) = (cols * TILE, rows * LIGHTMAP_HEIGHT);
        let mut pixels = F16_WHITE_PIXEL.repeat(width * height);
        let row_bytes = TILE * BPP;
        for (i, slab) in chunk.iter().enumerate() {
            let col = i % LIGHTMAP_ATLAS_TILES_PER_ROW;
            let row = i / LIGHTMAP_ATLAS_TILES_PER_ROW;
            for y in 0..LIGHTMAP_HEIGHT {
                let src = y * row_bytes;
                let dst = ((row * LIGHTMAP_HEIGHT + y) * width + col * TILE) * BPP;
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

/// Maximum dimension of a packed external lightmap atlas page (matches the 16 × 128 = 2048 px
/// floor used for embedded IBSP slabs).
pub const MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM: u32 =
    (LIGHTMAP_ATLAS_TILES_PER_ROW * LIGHTMAP_WIDTH) as u32;

/// Sanitizes one raw `(width, height, bytes)` atlas input: inputs exceeding
/// [`MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM`] (already capped at decode) degrade to a 1×1 white texel
/// instead of an unchecked allocation.
fn sanitize_atlas_input(w: u32, h: u32, bytes: &[u8]) -> (u32, u32, &[u8]) {
    let (w, h) = (w.max(1), h.max(1));
    if w <= MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM && h <= MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM {
        (w, h, bytes)
    } else {
        (1, 1, &F16_WHITE_PIXEL)
    }
}

/// Shelf-packs variable-sized `Rgba16Float` lightmap buffers into atlas pages capped at
/// [`MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM`]×[`MAX_EXTERNAL_LIGHTMAP_ATLAS_DIM`], returning each
/// input's tile placement in original index order.
pub(super) fn pack_rgba_lightmap_atlas(
    inputs: &[(u32, u32, Vec<u8>)],
) -> (Vec<LightmapAtlasPage>, Vec<LightmapTile>) {
    const BPP: usize = F16_BYTES_PER_PIXEL;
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

    let sanitized: Vec<(u32, u32, &[u8])> = inputs
        .iter()
        .map(|(w, h, bytes)| sanitize_atlas_input(*w, *h, bytes))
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
        let mut pixels = F16_WHITE_PIXEL.repeat(pw as usize * ph as usize);
        for (idx, ox, oy, w, h) in page.placements {
            let src = sanitized[idx].2;
            let row_bytes = (w as usize).saturating_mul(BPP);
            for row in 0..(h as usize) {
                let Some(s_off) = row.checked_mul(row_bytes) else {
                    break;
                };
                let Some(d_off) = (oy as usize)
                    .checked_add(row)
                    .and_then(|y| y.checked_mul(pw as usize))
                    .and_then(|off| off.checked_add(ox as usize))
                    .and_then(|px| px.checked_mul(BPP))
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

/// Decodes raw external W:ET lightmap files (`maps/<map>/lm_0000.tga`…) into
/// `(width, height, Rgba16Float)` HDR buffers ready for atlas packing.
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
    let mut used_pixels = 0u64;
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
        let Some(rgba) = decoded else {
            break;
        };
        let (w, h) = rgba.dimensions();
        let Some(total) = add_external_lightmap_pixels(used_pixels, w, h) else {
            tracing::warn!(
                map = %stem,
                lightmap = idx,
                budget_pixels = MAX_EXTERNAL_LIGHTMAP_TOTAL_PIXELS,
                "external lightmaps exceed total pixel budget; skipping remaining lightmaps"
            );
            break;
        };
        used_pixels = total;
        buffers.push(rgba_lightmap_f16_bytes(rgba, overbright_scale));
    }
    buffers
}

/// Decodes the map's lightmaps into [`MapLightmaps`]: both embedded IBSP slabs and external
/// W:ET lightmaps (`maps/<map>/lm_0000.tga`…) are packed into 2048²-capped `Rgba16Float` HDR
/// atlas pages preserving real overbright headroom above `1.0`.
pub fn build_map_lightmaps<S: ImageSink + ?Sized>(
    bsp: &BspMap,
    vfs: &Vfs,
    map_name: &str,
    images: &mut S,
    overbright_scale: f32,
) -> MapLightmaps {
    let (pages, tiles) = if bsp.lightmaps.is_empty() {
        pack_rgba_lightmap_atlas(&decode_external_map_lightmap_buffers(
            bsp,
            vfs,
            map_name,
            overbright_scale,
        ))
    } else {
        let slabs: Vec<Vec<u8>> = bsp
            .lightmaps
            .iter()
            .map(|lm| bsp_lightmap_f16_bytes(lm, overbright_scale))
            .collect();
        pack_lightmap_atlas(&slabs)
    };
    let pages = pages
        .into_iter()
        .map(|(w, h, pixels)| images.add_image(lightmap_hdr_image(w, h, pixels)))
        .collect();
    MapLightmaps { pages, tiles }
}
