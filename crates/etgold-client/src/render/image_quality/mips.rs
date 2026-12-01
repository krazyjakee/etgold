//! CPU mip chains (ET:Legacy `R_MipMap` box filter and the linear-light HQ filter), `r_picmip`,
//! sRGB lookup tables and the RGBA / `R8Unorm` texture image builders.

use std::sync::LazyLock;

use bevy::asset::RenderAssetUsages;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use image::RgbaImage;

use super::*;

/// Number of levels in a full mip chain down to 1×1.
#[must_use]
pub fn mip_level_count(width: u32, height: u32) -> u32 {
    32 - width.max(height).max(1).leading_zeros()
}

/// ET:Legacy `R_MipMap` 2×2 box filter: halves a `C`-channel `w × h` byte slice into `dst`
/// (sized `nw * nh * C`); 1-wide images average pairs along their long axis.
pub(super) fn downsample_half_box<const C: usize>(src: &[u8], w: usize, h: usize, dst: &mut [u8]) {
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let (max_x, max_y) = (w.saturating_sub(1), h.saturating_sub(1));
    for y in 0..nh {
        let y0 = (y * 2).min(max_y) * w;
        let y1 = (y * 2 + 1).min(max_y) * w;
        for x in 0..nw {
            let x0 = (x * 2).min(max_x);
            let x1 = (x * 2 + 1).min(max_x);
            let taps = [(y0 + x0) * C, (y0 + x1) * C, (y1 + x0) * C, (y1 + x1) * C];
            let d = (y * nw + x) * C;
            for c in 0..C {
                let sum: u32 = taps.iter().map(|&i| u32::from(src[i + c])).sum();
                dst[d + c] = ((sum + 2) >> 2) as u8;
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
    downsample_half_box::<4>(src.as_raw(), w as usize, h as usize, &mut out);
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

pub(super) const fn format_bytes_per_pixel(format: TextureFormat) -> usize {
    match format {
        TextureFormat::R8Unorm => 1,
        _ => 4,
    }
}

pub(super) fn fallback_1x1_image(format: TextureFormat, bpp: usize) -> Image {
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
static LINEAR_TO_SRGB_LUT: LazyLock<[u8; 4096]> =
    LazyLock::new(|| std::array::from_fn(|i| linear_to_srgb_u8_exact(i as f32 / 4095.0)));

/// Decodes an sRGB channel byte to linear light via [`SRGB_TO_LINEAR_LUT`].
#[inline]
#[must_use]
pub fn srgb_u8_to_linear(v: u8) -> f32 {
    SRGB_TO_LINEAR_LUT[usize::from(v)]
}

/// Encodes a linear-light value to sRGB `u8` with the exact IEC 61966-2-1 curve (one `powf`;
/// use [`linear_to_srgb_u8`] in per-texel loops where the LUT's quantisation is acceptable).
#[must_use]
pub fn linear_to_srgb_u8_exact(linear: f32) -> u8 {
    let s = if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    };
    (s.clamp(0.0, 1.0) * 255.0).round() as u8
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
pub(super) fn downsample_half_srgb_linear_hq(
    src: &[u8],
    w: usize,
    h: usize,
    clamped: bool,
    dst: &mut [u8],
) {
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

/// Halves a `bpp`-byte-per-pixel slice into `dst`: box filter for `R8Unorm` and classic RGBA,
/// the linear-light HQ filter when `srgb_linear_hq` (#18).
fn downsample_half_into(
    src: &[u8],
    w: usize,
    h: usize,
    bpp: usize,
    srgb_linear_hq: bool,
    clamped: bool,
    dst: &mut [u8],
) {
    if bpp == 1 {
        downsample_half_box::<1>(src, w, h, dst);
    } else if srgb_linear_hq {
        downsample_half_srgb_linear_hq(src, w, h, clamped, dst);
    } else {
        downsample_half_box::<4>(src, w, h, dst);
    }
}

/// Halves a validated `width × height` buffer until both sides fit [`MAX_TEXTURE_DIM`] (#362).
pub(super) fn halve_to_max_texture_dim(
    width: u32,
    height: u32,
    mut raw: Vec<u8>,
    bpp: usize,
    srgb_linear_hq: bool,
    clamped: bool,
) -> (u32, u32, Vec<u8>) {
    let (mut w, mut h) = (width, height);
    while w > MAX_TEXTURE_DIM || h > MAX_TEXTURE_DIM {
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let mut next = vec![0_u8; nw as usize * nh as usize * bpp];
        downsample_half_into(
            &raw,
            w as usize,
            h as usize,
            bpp,
            srgb_linear_hq,
            clamped,
            &mut next,
        );
        raw = next;
        (w, h) = (nw, nh);
    }
    (w, h, raw)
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
        let prev = &prev_buf[prev_start..prev_end];
        downsample_half_into(prev, w, h, bpp, srgb_linear_hq, clamped, dst);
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
    raw: Vec<u8>,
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
    let (w, h, mut raw) =
        halve_to_max_texture_dim(width, height, raw, bpp, srgb_linear_hq, clamped);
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
