//! Tangent-space normal-map mip renormalization and Toksvig roughness folding into ORM maps.

use bevy::asset::RenderAssetUsages;
use bevy::image::Image;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};

use super::mips::{
    downsample_half_box, fallback_1x1_image, halve_to_max_texture_dim, mip_chain_total_bytes_bpp,
};
use super::*;

/// Per-mip average unnormalized normal vector lengths (`|avg_n| ∈ [0, 1]`, quantized to `u8`)
/// recorded during tangent-space normal mip generation for Toksvig roughness-variance folding.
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
/// sub-pixel normal variance grows).
#[must_use]
pub fn toksvig_roughness_variance(avg_normal_length: f32) -> f32 {
    if !avg_normal_length.is_finite() || avg_normal_length >= 0.9999 {
        return 0.0;
    }
    let r = avg_normal_length.clamp(0.1, 1.0);
    (((1.0 - r) / r) * 0.5).clamp(0.0, 1.0)
}

/// Folds Toksvig normal variance from `avg_normal_length` into perceptual roughness
/// (`r_mip = sqrt(r^2 + variance)`).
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
/// average vector lengths [`NormalMipLengths`] for Toksvig specular anti-aliasing.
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
/// shimmer.
#[must_use]
pub fn build_orm_texture_image_from_raw(
    width: u32,
    height: u32,
    raw: Vec<u8>,
    mipmaps: bool,
    normal_lengths: Option<&NormalMipLengths>,
) -> Image {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4));
    if width == 0 || height == 0 || expected != Some(raw.len()) {
        return fallback_1x1_image(TextureFormat::Rgba8Unorm, 4);
    }
    let (w, h, mut raw) = halve_to_max_texture_dim(width, height, raw, 4, false, false);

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
            downsample_half_box::<4>(&prev_buf[prev_start..prev_end], cur_w, cur_h, dst);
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
