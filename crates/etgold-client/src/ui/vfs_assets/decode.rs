//! Bounded image decoding and pixel post-processing (egui premultiply, crosshair enhancement,
//! alpha-weighted mips, filter-mask conversion).

use super::*;

/// Maximum decoded UI image width or height (pixels) from untrusted VFS assets.
pub(super) const MAX_DECODED_IMAGE_DIM: u32 = 4096;
/// Maximum memory budget (bytes) allowed when decoding a single UI image.
pub(super) const MAX_DECODED_IMAGE_ALLOC: u64 = 64 * 1024 * 1024;
pub(super) fn ui_image_decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODED_IMAGE_DIM);
    limits.max_image_height = Some(MAX_DECODED_IMAGE_DIM);
    limits.max_alloc = Some(MAX_DECODED_IMAGE_ALLOC);
    limits
}

pub(super) fn decode_with_limits(bytes: &[u8], format: Option<ImageFormat>) -> Option<RgbaImage> {
    let mut reader = match format {
        Some(fmt) => ImageReader::with_format(std::io::Cursor::new(bytes), fmt),
        None => ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .ok()?,
    };
    reader.limits(ui_image_decode_limits());
    let rgba = reader.decode().ok()?.to_rgba8();
    if rgba.width() == 0
        || rgba.height() == 0
        || rgba.width() > MAX_DECODED_IMAGE_DIM
        || rgba.height() > MAX_DECODED_IMAGE_DIM
    {
        return None;
    }
    Some(rgba)
}

/// Decodes `.tga` / `.jpg` / `.png` bytes to RGBA8 (TGA has no magic, so use the extension),
/// enforcing dimension and allocation limits on untrusted assets.
#[must_use]
pub fn decode_rgba(bytes: &[u8], path: &str) -> Option<RgbaImage> {
    if let Some((_, ext)) = path.rsplit_once('.')
        && let Some(format) = ImageFormat::from_extension(ext)
        && let Some(img) = decode_with_limits(bytes, Some(format))
    {
        return Some(img);
    }
    decode_with_limits(bytes, None)
}

/// `sRGB -> linear` for every 8-bit channel value (the exact `powf(2.4)` curve, computed once).
pub(super) static SRGB_TO_LINEAR: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|c| {
        let s = c as f32 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    })
});

#[inline]
pub(super) fn linear_to_srgb_u8(l: f32) -> u8 {
    let s = if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    (s.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[inline]
pub(super) fn smoothstep_f32(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// `PREMUL_SRGB[a * 256 + c]`: channel `c` premultiplied by alpha `a` in linear space and
/// re-encoded to sRGB. Built once from [`SRGB_TO_LINEAR`] with the same formula the per-pixel
/// path used, so the output is bit-identical without any per-pixel `powf`.
pub(super) static PREMUL_SRGB: LazyLock<Box<[u8]>> = LazyLock::new(|| {
    let mut table = vec![0_u8; 256 * 256].into_boxed_slice();
    for (a, row) in table.as_chunks_mut::<256>().0.iter_mut().enumerate() {
        let af = a as f32 / 255.0;
        for (dst, linear) in row.iter_mut().zip(SRGB_TO_LINEAR.iter()) {
            *dst = linear_to_srgb_u8(linear * af);
        }
    }
    table
});

/// `true` when some translucent pixel has non-black RGB, i.e. egui (premultiplied blending)
/// needs its own premultiplied copy.
#[must_use]
pub fn needs_egui_premultiply(raw: &[u8]) -> bool {
    raw.as_chunks::<4>()
        .0
        .iter()
        .any(|p| p[3] < 255 && (p[0] | p[1] | p[2]) != 0)
}

/// Premultiplies sRGB RGB channels by alpha in linear space for `bevy_egui`'s
/// `PREMULTIPLIED_ALPHA_BLENDING` pipeline. Returns `None` when every pixel is already opaque
/// or has zero RGB wherever `a < 255` (allowing the straight-alpha handle to be reused).
#[must_use]
pub fn premultiply_srgb_for_egui(rgba: &RgbaImage) -> Option<Vec<u8>> {
    let raw = rgba.as_raw();
    if !needs_egui_premultiply(raw) {
        return None;
    }
    let lut = &*PREMUL_SRGB;
    let mut out = Vec::with_capacity(raw.len());
    for p in raw.as_chunks::<4>().0 {
        let a = p[3];
        if a == 255 {
            out.extend_from_slice(p);
        } else if a == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            let row = &lut[usize::from(a) * 256..][..256];
            out.push(row[usize::from(p[0])]);
            out.push(row[usize::from(p[1])]);
            out.push(row[usize::from(p[2])]);
            out.push(a);
        }
    }
    Some(out)
}

pub(super) fn build_ui_image(size: UVec2, pixels: Vec<u8>) -> Image {
    let expected = (size.x as usize)
        .saturating_mul(size.y as usize)
        .saturating_mul(4);
    let (width, height, data) = if size.x > 0 && size.y > 0 && pixels.len() == expected {
        (size.x, size.y, pixels)
    } else {
        (1, 1, vec![0, 0, 0, 0])
    };
    let mut image = Image::new(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        // GPU-only: nothing reads UI art back on the CPU, so the pixels are freed after upload.
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::linear();
    image
}

/// Applies a mild luminance-preserving 3×3 unsharp mask to `img` so upscaled tactical maps
/// (`levelshots/<map>_cc`) remain crisp under high compass magnification without color halos.
pub(super) fn sharpen_command_map(img: &mut RgbaImage, strength: f32) {
    let (w, h) = (img.width() as usize, img.height() as usize);
    if w < 3 || h < 3 || strength <= 0.0 {
        return;
    }
    let src = img.as_raw().to_vec();
    let dst = img.as_mut();
    let row_stride = w * 4;
    for y in 1..(h - 1) {
        let row = y * row_stride;
        for x in 1..(w - 1) {
            let idx = row + x * 4;
            let c0 = f32::from(src[idx]);
            let c1 = f32::from(src[idx + 1]);
            let c2 = f32::from(src[idx + 2]);
            let mut b0 = 0.0_f32;
            let mut b1 = 0.0_f32;
            let mut b2 = 0.0_f32;
            for dy in -1_isize..=1 {
                let ny = (y as isize + dy) as usize * row_stride;
                for dx in -1_isize..=1 {
                    let ni = ny + (x as isize + dx) as usize * 4;
                    let wgt = match (dx == 0, dy == 0) {
                        (true, true) => 4.0,
                        (true, false) | (false, true) => 2.0,
                        (false, false) => 1.0,
                    };
                    b0 += f32::from(src[ni]) * wgt;
                    b1 += f32::from(src[ni + 1]) * wgt;
                    b2 += f32::from(src[ni + 2]) * wgt;
                }
            }
            let inv = 1.0 / 16.0;
            let luma_c = 0.299 * c0 + 0.587 * c1 + 0.114 * c2;
            let luma_b = (0.299 * b0 + 0.587 * b1 + 0.114 * b2) * inv;
            let delta = ((luma_c - luma_b) * strength).clamp(-28.0, 28.0);
            dst[idx] = (c0 + delta).clamp(0.0, 255.0).round() as u8;
            dst[idx + 1] = (c1 + delta).clamp(0.0, 255.0).round() as u8;
            dst[idx + 2] = (c2 + delta).clamp(0.0, 255.0).round() as u8;
        }
    }
}

/// Target resolution for upscaled stock crosshair textures (`gfx/2d/crosshair[a-j]` + `_alt`).
pub(super) const CROSSHAIR_TARGET_DIM: u32 = 512;

/// `true` for stock or mod crosshair shader paths (`gfx/2d/crosshair*`).
#[must_use]
pub fn is_crosshair_image_path(path: &str) -> bool {
    let trimmed = path.trim_start_matches('/');
    trimmed
        .get(..16)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("gfx/2d/crosshair"))
}

/// Propagates RGB from opaque/translucent pixels into adjacent fully-transparent (`a == 0`)
/// neighbours so Catmull-Rom upscaling, GPU bilinear filtering, and mipmaps never bleed black
/// fringes around white or coloured crosshair strokes.
pub(super) fn bleed_transparent_rgb(img: &mut RgbaImage, passes: usize) {
    let (w, h) = (img.width() as usize, img.height() as usize);
    if w == 0 || h == 0 || passes == 0 {
        return;
    }
    let raw = img.as_mut();
    let mut filled = vec![false; w * h];
    for (i, px) in raw.as_chunks::<4>().0.iter().enumerate() {
        filled[i] = px[3] > 0;
    }
    let mut next_filled = filled.clone();
    let mut src = raw.to_vec();
    for pass in 0..passes {
        let mut changed = false;
        for y in 0..h {
            let y0 = y.saturating_sub(1);
            let y1 = (y + 1).min(h - 1);
            for x in 0..w {
                let idx = y * w + x;
                if filled[idx] {
                    continue;
                }
                let x0 = x.saturating_sub(1);
                let x1 = (x + 1).min(w - 1);
                let mut sr = 0.0_f32;
                let mut sg = 0.0_f32;
                let mut sb = 0.0_f32;
                let mut sw = 0.0_f32;
                for ny in y0..=y1 {
                    for nx in x0..=x1 {
                        let nidx = ny * w + nx;
                        if !filled[nidx] {
                            continue;
                        }
                        let base = nidx * 4;
                        let spatial = if nx == x || ny == y { 2.0 } else { 1.0 };
                        let weight = if pass == 0 {
                            spatial * (f32::from(src[base + 3]) / 255.0).max(0.05)
                        } else {
                            spatial
                        };
                        sr += f32::from(src[base]) * weight;
                        sg += f32::from(src[base + 1]) * weight;
                        sb += f32::from(src[base + 2]) * weight;
                        sw += weight;
                    }
                }
                if sw > 0.0 {
                    let dst_base = idx * 4;
                    raw[dst_base] = (sr / sw).clamp(0.0, 255.0).round() as u8;
                    raw[dst_base + 1] = (sg / sw).clamp(0.0, 255.0).round() as u8;
                    raw[dst_base + 2] = (sb / sw).clamp(0.0, 255.0).round() as u8;
                    next_filled[idx] = true;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
        filled.copy_from_slice(&next_filled);
        src.copy_from_slice(raw);
    }
}

/// Reconstructs low-resolution (`32x32` / `64x64`) stock crosshair textures into crisp
/// anti-aliased `512x512` assets via RGB edge bleeding, Catmull-Rom upscaling, and
/// local-peak-normalized contour tightening (preserving semi-transparent rings and soft glows
/// while keeping thin strokes, circles, dots, and baked dark outlines sharp).
#[must_use]
pub fn enhance_crosshair_rgba(mut rgba: RgbaImage) -> RgbaImage {
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return rgba;
    }
    bleed_transparent_rgb(&mut rgba, 6);
    let max_dim = w.max(h);
    if max_dim >= CROSSHAIR_TARGET_DIM {
        return rgba;
    }

    let scale = (CROSSHAIR_TARGET_DIM as f32 / max_dim as f32).clamp(1.0, 16.0);
    let tw = ((w as f32 * scale).round() as u32).clamp(1, CROSSHAIR_TARGET_DIM);
    let th = ((h as f32 * scale).round() as u32).clamp(1, CROSSHAIR_TARGET_DIM);

    // Pack local 3x3 source statistics into RGBA: [peak_alpha, alpha_edge, luma_min, luma_max].
    let src = rgba.as_raw();
    let (wu, hu) = (w as usize, h as usize);
    let mut stats_buf = vec![0_u8; wu * hu * 4];
    for y in 0..hu {
        let y0 = y.saturating_sub(1);
        let y1 = (y + 1).min(hu - 1);
        for x in 0..wu {
            let x0 = x.saturating_sub(1);
            let x1 = (x + 1).min(wu - 1);
            let mut min_a = 255_u8;
            let mut max_a = 0_u8;
            let mut min_l = 255_u8;
            let mut max_l = 0_u8;
            let mut has_opaque = false;
            for ny in y0..=y1 {
                for nx in x0..=x1 {
                    let base = (ny * wu + nx) * 4;
                    let a = src[base + 3];
                    min_a = min_a.min(a);
                    max_a = max_a.max(a);
                    if a >= 96 {
                        let l = (0.299 * f32::from(src[base])
                            + 0.587 * f32::from(src[base + 1])
                            + 0.114 * f32::from(src[base + 2]))
                        .round()
                        .clamp(0.0, 255.0) as u8;
                        min_l = min_l.min(l);
                        max_l = max_l.max(l);
                        has_opaque = true;
                    }
                }
            }
            let edge_a = if max_a > 0 {
                smoothstep_f32(
                    0.25,
                    0.70,
                    f32::from(max_a - min_a) / f32::from(max_a).max(5.0),
                )
            } else {
                0.0
            };
            let (lmin, lmax) = if has_opaque { (min_l, max_l) } else { (0, 0) };
            let out = (y * wu + x) * 4;
            stats_buf[out] = max_a;
            stats_buf[out + 1] = (edge_a * 255.0).round() as u8;
            stats_buf[out + 2] = lmin;
            stats_buf[out + 3] = lmax;
        }
    }
    let stats_src = RgbaImage::from_raw(w, h, stats_buf).expect("exact crosshair stats buffer");
    let stats = image::imageops::resize(&stats_src, tw, th, image::imageops::FilterType::Triangle);
    let mut upscaled =
        image::imageops::resize(&rgba, tw, th, image::imageops::FilterType::CatmullRom);

    let hw_a = (1.15 / scale).clamp(0.04, 0.25);
    let hw_rgb = (1.35 / scale).clamp(0.06, 0.28);
    let stats_raw = stats.as_raw();
    let dst = upscaled.as_mut();
    for (i, px) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let sb = i * 4;
        let peak = f32::from(stats_raw[sb]) / 255.0;
        if peak < 0.015 {
            px[3] = 0;
            continue;
        }
        let edge_a = f32::from(stats_raw[sb + 1]) / 255.0;
        let a = f32::from(px[3]) / 255.0;
        let t = (a / peak).clamp(0.0, 1.0);
        let crisp_t = smoothstep_f32(0.5 - hw_a, 0.5 + hw_a, t);
        let a_out = ((t + (crisp_t - t) * edge_a) * peak).clamp(0.0, 1.0);
        px[3] = (a_out * 255.0).round() as u8;

        let lmin = f32::from(stats_raw[sb + 2]) / 255.0;
        let lmax = f32::from(stats_raw[sb + 3]) / 255.0;
        let lrange = lmax - lmin;
        if a_out > 0.15 && lrange > 0.35 {
            let edge_rgb = smoothstep_f32(0.35, 0.70, lrange);
            let r = f32::from(px[0]) / 255.0;
            let g = f32::from(px[1]) / 255.0;
            let b = f32::from(px[2]) / 255.0;
            let luma = 0.299 * r + 0.587 * g + 0.114 * b;
            let lt = ((luma - lmin) / lrange).clamp(0.0, 1.0);
            let crisp_lt = smoothstep_f32(0.5 - hw_rgb, 0.5 + hw_rgb, lt);
            let target = lmin + (lt + (crisp_lt - lt) * edge_rgb) * lrange;
            let delta = target - luma;
            px[0] = ((r + delta).clamp(0.0, 1.0) * 255.0).round() as u8;
            px[1] = ((g + delta).clamp(0.0, 1.0) * 255.0).round() as u8;
            px[2] = ((b + delta).clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }

    bleed_transparent_rgb(&mut upscaled, 2);
    upscaled
}

/// Builds a clamped, trilinear-filtered sRGB [`Image`] with a gamma-correct alpha-weighted
/// mipmap chain so transparent borders never darken at any downscale level.
#[must_use]
pub fn build_alpha_weighted_mip_image(rgba: RgbaImage) -> Image {
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return build_ui_image(UVec2::ONE, vec![0, 0, 0, 0]);
    }
    let levels = mip_level_count(width, height);
    let mut data = Vec::with_capacity(mip_chain_total_bytes(width, height));
    data.extend_from_slice(rgba.as_raw());
    let mut w = width;
    let mut h = height;
    let mut prev_start = 0usize;
    let mut prev_len = (w as usize) * (h as usize) * 4;
    let lut = &*SRGB_TO_LINEAR;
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
        anisotropy_clamp: 8,
        ..Default::default()
    });
    image
}

/// `true` for stock multiplicative reticle masks (`gfx/misc/reticlesimple`,
/// `gfx/misc/binocsimple`) whose `.tga`/`.jpg` assets have no alpha channel and rely on Q3
/// `blendFunc filter` / `GL_ZERO GL_SRC_COLOR`.
pub(super) fn is_known_filter_reticle_path(path: &str) -> bool {
    let key = image_key(path);
    matches!(
        key.as_str(),
        "gfx/misc/reticlesimple" | "gfx/misc/binocsimple"
    )
}

/// `true` when every pixel in `rgba` has full alpha (`255`).
pub(super) fn is_fully_opaque(rgba: &RgbaImage) -> bool {
    rgba.as_raw().as_chunks::<4>().0.iter().all(|p| p[3] == 255)
}

/// Converts a Q3 multiplicative filter mask (`blendFunc filter` / `GL_ZERO GL_SRC_COLOR`:
/// white = transparent lens, black = opaque mask) into an equivalent straight-alpha texture
/// (`rgb = 0, alpha = 1 - linear_luma`) for `bevy_ui`'s standard `SRC_ALPHA, ONE_MINUS_SRC_ALPHA`
/// pipeline (`out = dst * linear_luma`).
#[must_use]
pub fn convert_filter_mask_to_alpha(mut rgba: RgbaImage) -> RgbaImage {
    let lut = &*SRGB_TO_LINEAR;
    for px in rgba.as_mut().as_chunks_mut::<4>().0 {
        let lum = 0.2126 * lut[px[0] as usize]
            + 0.7152 * lut[px[1] as usize]
            + 0.0722 * lut[px[2] as usize];
        px[0] = 0;
        px[1] = 0;
        px[2] = 0;
        px[3] = ((1.0 - lum).clamp(0.0, 1.0) * 255.0).round() as u8;
    }
    rgba
}
