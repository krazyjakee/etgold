//! Direct mip-skip downsampling and texture VRAM budget helpers.

use bevy::prelude::Image;
use bevy::render::render_resource::TextureFormat;

use super::dds::bc_block_bytes;
use super::mips::{fallback_1x1_image, format_bytes_per_pixel, mip_chain_total_bytes_bpp};
use super::{
    MAX_TEXTURE_DIM, MAX_TEXTURE_VRAM_BUDGET_MB, MIN_TEXTURE_VRAM_BUDGET_MB, MipFilterMode,
    NormalMipLengths, build_normal_texture_image_from_raw, build_orm_texture_image_from_raw,
    build_texture_image_with_filter, build_texture_image_with_options, linear_to_srgb_u8,
    srgb_u8_to_linear,
};
use crate::hardware_profile::HardwareTier;

/// Estimates GPU VRAM bytes occupied by a 2D texture (uncompressed or BC-compressed) starting at
/// `skip_levels`.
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
/// [`MIN_TEXTURE_VRAM_BUDGET_MB`]..=[`MAX_TEXTURE_VRAM_BUDGET_MB`]).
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
/// (`0` = auto-tuned from `tier`).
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

/// Reduced resident base mip dimension cap for distant/off-PVS HD textures under `budget_mb`.
#[must_use]
pub const fn streaming_base_dim_for_budget_mb(budget_mb: u32) -> u32 {
    if budget_mb <= 256 { 256 } else { 512 }
}

/// Maximum procedural PBR map dimension (`_n` / `_orm` / `_h`) for a VRAM budget in MiB.
///
/// Tight VRAM budgets (`<= 256 MiB`) scale procedural PBR maps down to `256px` (4× lower VRAM),
/// mid budgets (`< 1024 MiB`) use `512px`, and generous budgets (`>= 1024 MiB`) preserve `1024px`
/// so HD diffuse textures keep crisp close-range normal relief.
#[must_use]
pub const fn procedural_pbr_max_dim_for_budget_mb(budget_mb: u32) -> u32 {
    if budget_mb <= 256 {
        256
    } else if budget_mb < 1024 {
        512
    } else {
        1024
    }
}

/// Number of top mip levels to slice off a `(width × height)` HD texture so its distant resident
/// base mip fits within `base_dim` (`0` for textures already `<= base_dim`).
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
/// `0..skip_levels-1`.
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
/// normal vectors and renormalizing each output texel.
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
/// buffer pre-sized for the remaining mip chain.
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
/// allocating and computing discarded mips `0..skip_levels-1`.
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
/// renormalized mips (plus [`NormalMipLengths`] in `LinearHighQuality` mode).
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
/// mips (folding Toksvig variance from `normal_lengths` in `LinearHighQuality` mode).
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
/// directly by `skip_levels` before generating mips.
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
