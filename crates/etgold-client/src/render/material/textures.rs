//! CPU procedural normal, height, cavity AO, and metallic-roughness map generation plus linear
//! texture samplers used by `Q3EnhancedMaterial` and the BSP texture cache.

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_shader::MaterialClass;

use crate::render::image_quality::mip_chain_total_bytes;

/// Default maximum side length (px) for procedural multi-scale PBR maps (`_n`, `_orm`, `_h`).
pub(crate) const DEFAULT_PROCEDURAL_PBR_MAX_DIM: u32 = 512;

/// Precomputed multi-scale luminance pyramid (fine, medium, broad) used to derive tangent-space
/// normal maps, normalized height maps, local-contrast roughness maps, and cavity AO without
/// repeating the blur passes.
pub(crate) struct MultiscaleLuma {
    width: u32,
    height: u32,
    luma: Vec<f32>,
    med: Vec<f32>,
    broad: Vec<f32>,
}

impl MultiscaleLuma {
    pub(crate) fn from_diffuse(diffuse: &image::RgbaImage) -> Self {
        Self::from_diffuse_capped(diffuse, DEFAULT_PROCEDURAL_PBR_MAX_DIM)
    }

    /// Builds a luminance pyramid from `diffuse`, downscaling so neither axis exceeds `max_dim`
    /// (allowing tight VRAM budgets to scale procedural PBR maps down cleanly).
    pub(crate) fn from_diffuse_capped(diffuse: &image::RgbaImage, max_dim: u32) -> Self {
        let cap = max_dim.max(64);
        let resized;
        let src = if diffuse.width() > cap || diffuse.height() > cap {
            let scale = (cap as f32 / diffuse.width().max(diffuse.height()) as f32).min(1.0);
            let nw = ((diffuse.width() as f32 * scale).round() as u32).max(1);
            let nh = ((diffuse.height() as f32 * scale).round() as u32).max(1);
            resized =
                image::imageops::resize(diffuse, nw, nh, image::imageops::FilterType::Triangle);
            &resized
        } else {
            diffuse
        };

        let (width, height, luma) = luminance_buffer(src);
        let w = width as usize;
        let h = height as usize;
        let med = box_blur_wrap(&luma, w, h, 1);
        let broad = box_blur_wrap(&med, w, h, 3);
        Self {
            width,
            height,
            luma,
            med,
            broad,
        }
    }

    /// Longest side length (px) of this luminance pyramid.
    #[must_use]
    pub(crate) const fn max_side(&self) -> u32 {
        if self.width >= self.height {
            self.width
        } else {
            self.height
        }
    }

    /// Returns a downscaled copy of this luminance pyramid capped to `max_dim` on its longest axis
    /// (used when a tight VRAM budget scales procedural PBR maps down to `256px`, #120).
    #[must_use]
    pub(crate) fn downscaled_to(&self, max_dim: u32) -> Self {
        let cap = max_dim.max(64);
        let mut w = self.width as usize;
        let mut h = self.height as usize;
        let mut luma = self.luma.clone();
        while (w as u32) > cap || (h as u32) > cap {
            let nw = (w / 2).max(1);
            let nh = (h / 2).max(1);
            let mut next = vec![0.0_f32; nw * nh];
            let max_x = w.saturating_sub(1);
            let max_y = h.saturating_sub(1);
            for y in 0..nh {
                let y0 = (y * 2).min(max_y) * w;
                let y1 = (y * 2 + 1).min(max_y) * w;
                for x in 0..nw {
                    let x0 = (x * 2).min(max_x);
                    let x1 = (x * 2 + 1).min(max_x);
                    next[y * nw + x] =
                        (luma[y0 + x0] + luma[y0 + x1] + luma[y1 + x0] + luma[y1 + x1]) * 0.25;
                }
            }
            luma = next;
            w = nw;
            h = nh;
        }
        let med = box_blur_wrap(&luma, w, h, 1);
        let broad = box_blur_wrap(&med, w, h, 3);
        Self {
            width: w as u32,
            height: h as u32,
            luma,
            med,
            broad,
        }
    }

    pub(crate) fn height_map(&self) -> Image {
        let len = (self.width as usize) * (self.height as usize);
        let mut height_buf = vec![0.0_f32; len];
        let mut min_h = f32::INFINITY;
        let mut max_h = f32::NEG_INFINITY;
        for i in 0..len {
            let v = self.luma[i] * 0.45 + self.med[i] * 0.35 + self.broad[i] * 0.20;
            height_buf[i] = v;
            min_h = min_h.min(v);
            max_h = max_h.max(v);
        }
        let inv_span = if (max_h - min_h) > 1e-4 {
            1.0 / (max_h - min_h)
        } else {
            0.0
        };
        let mut height_bytes = vec![0_u8; len];
        for (dst, &val) in height_bytes.iter_mut().zip(&height_buf) {
            let norm = if inv_span > 0.0 {
                ((val - min_h) * inv_span).clamp(0.0, 1.0)
            } else {
                0.5
            };
            *dst = (norm * 255.0).round().clamp(0.0, 255.0) as u8;
        }
        single_level_image(
            self.width,
            self.height,
            height_bytes,
            TextureFormat::R8Unorm,
            "q3_multiscale_height",
        )
    }

    /// Tangent-space RGBA8 normal pixels allocated with room for the full mip chain.
    pub(crate) fn normal_rgba(&self, strength: f32) -> (u32, u32, Vec<u8>) {
        let w = self.width as usize;
        let h = self.height as usize;
        let scale = strength.max(0.0);

        // Precompute wrapping +/-1 and +/-2 indices once per axis (zero divisions in inner loop).
        let xm1 = wrap_indices(w, -1);
        let xp1 = wrap_indices(w, 1);
        let xm2 = wrap_indices(w, -2);
        let xp2 = wrap_indices(w, 2);
        let ym1 = wrap_indices(h, -1);
        let yp1 = wrap_indices(h, 1);
        let ym2 = wrap_indices(h, -2);
        let yp2 = wrap_indices(h, 2);

        let mut normal_bytes = Vec::with_capacity(mip_chain_total_bytes(self.width, self.height));
        normal_bytes.resize(w * h * 4, 0);
        for y in 0..h {
            let row = y * w;
            let row_m1 = ym1[y] * w;
            let row_p1 = yp1[y] * w;
            let row_m2 = ym2[y] * w;
            let row_p2 = yp2[y] * w;
            for x in 0..w {
                let xl1 = xm1[x];
                let xr1 = xp1[x];
                let xl2 = xm2[x];
                let xr2 = xp2[x];
                // Blend fine, medium, and broad gradients for crisp mortar + smooth curvature.
                let gx_f = self.luma[row + xr1] - self.luma[row + xl1];
                let gy_f = self.luma[row_p1 + x] - self.luma[row_m1 + x];
                let gx_m = self.med[row + xr1] - self.med[row + xl1];
                let gy_m = self.med[row_p1 + x] - self.med[row_m1 + x];
                let gx_b = self.broad[row + xr2] - self.broad[row + xl2];
                let gy_b = self.broad[row_p2 + x] - self.broad[row_m2 + x];

                let nx = -(gx_f * 0.55 + gx_m * 0.75 + gx_b * 0.95) * scale;
                let ny = -(gy_f * 0.55 + gy_m * 0.75 + gy_b * 0.95) * scale;
                let nz = 1.0_f32;
                let inv_len = 1.0 / (nx * nx + ny * ny + nz * nz).sqrt();

                let base = (row + x) * 4;
                normal_bytes[base] = ((nx * inv_len * 0.5 + 0.5) * 255.0)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                normal_bytes[base + 1] = ((ny * inv_len * 0.5 + 0.5) * 255.0)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                normal_bytes[base + 2] = ((nz * inv_len * 0.5 + 0.5) * 255.0)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                normal_bytes[base + 3] = 255;
            }
        }
        (self.width, self.height, normal_bytes)
    }

    /// Deblocked tangent-space RGBA8 normal pixels that omit fine 1-pixel differences so
    /// 8×8 JPEG DCT macroblocks on low-resolution fallback textures (`<= 128px`) are never
    /// embossed into square 3D bumps (`#213`).
    pub(crate) fn deblocked_normal_rgba(&self, strength: f32) -> (u32, u32, Vec<u8>) {
        let w = self.width as usize;
        let h = self.height as usize;
        let scale = strength.max(0.0);

        let xm1 = wrap_indices(w, -1);
        let xp1 = wrap_indices(w, 1);
        let xm2 = wrap_indices(w, -2);
        let xp2 = wrap_indices(w, 2);
        let ym1 = wrap_indices(h, -1);
        let yp1 = wrap_indices(h, 1);
        let ym2 = wrap_indices(h, -2);
        let yp2 = wrap_indices(h, 2);

        let mut normal_bytes = Vec::with_capacity(mip_chain_total_bytes(self.width, self.height));
        normal_bytes.resize(w * h * 4, 0);
        for y in 0..h {
            let row = y * w;
            let row_m1 = ym1[y] * w;
            let row_p1 = yp1[y] * w;
            let row_m2 = ym2[y] * w;
            let row_p2 = yp2[y] * w;
            for x in 0..w {
                let gx_m = self.med[row + xp1[x]] - self.med[row + xm1[x]];
                let gy_m = self.med[row_p1 + x] - self.med[row_m1 + x];
                let gx_b = self.broad[row + xp2[x]] - self.broad[row + xm2[x]];
                let gy_b = self.broad[row_p2 + x] - self.broad[row_m2 + x];

                let nx = -(gx_m * 0.40 + gx_b * 0.85) * scale;
                let ny = -(gy_m * 0.40 + gy_b * 0.85) * scale;
                let nz = 1.0_f32;
                let inv_len = 1.0 / (nx * nx + ny * ny + nz * nz).sqrt();

                let base = (row + x) * 4;
                normal_bytes[base] = ((nx * inv_len * 0.5 + 0.5) * 255.0)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                normal_bytes[base + 1] = ((ny * inv_len * 0.5 + 0.5) * 255.0)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                normal_bytes[base + 2] = ((nz * inv_len * 0.5 + 0.5) * 255.0)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                normal_bytes[base + 3] = 255;
            }
        }
        (self.width, self.height, normal_bytes)
    }

    fn normal_map(&self) -> Image {
        let (width, height, normal_bytes) = self.normal_rgba(1.0);
        single_level_image(
            width,
            height,
            normal_bytes,
            TextureFormat::Rgba8Unorm,
            "q3_multiscale_normal",
        )
    }

    /// Procedural glTF ORM pixels (`R = cavity AO`, `G = roughness`, `B = metallic`, `A = 255`)
    /// derived from local contrast/edge variance and broad-vs-fine luminance dips, bounded to the
    /// physical roughness range of `class`.
    pub(crate) fn roughness_orm_rgba(
        &self,
        base_roughness: f32,
        metallic: f32,
        class: MaterialClass,
    ) -> (u32, u32, Vec<u8>) {
        let w = self.width as usize;
        let h = self.height as usize;

        let (lo, hi) = if class == MaterialClass::Generic {
            let (def_lo, def_hi) = class.roughness_range();
            if base_roughness >= def_lo && base_roughness <= def_hi {
                (def_lo, def_hi)
            } else {
                (
                    (base_roughness - 0.14).max(0.089),
                    (base_roughness + 0.14).min(1.0),
                )
            }
        } else {
            class.roughness_range()
        };
        let anchor = base_roughness.clamp(lo, hi);
        let half_span = (hi - lo) * 0.5;
        let base_metallic = metallic.clamp(0.0, 1.0);
        let ao_strength = class.cavity_ao_strength();

        let xm1 = wrap_indices(w, -1);
        let xp1 = wrap_indices(w, 1);
        let ym1 = wrap_indices(h, -1);
        let yp1 = wrap_indices(h, 1);

        let mut out = Vec::with_capacity(mip_chain_total_bytes(self.width, self.height));
        out.resize(w * h * 4, 0);

        for y in 0..h {
            let row = y * w;
            let row_m1 = ym1[y] * w;
            let row_p1 = yp1[y] * w;
            for x in 0..w {
                let idx = row + x;
                let fine = self.luma[idx];
                let med = self.med[idx];
                let broad = self.broad[idx];

                let gx = self.luma[row + xp1[x]] - self.luma[row + xm1[x]];
                let gy = self.luma[row_p1 + x] - self.luma[row_m1 + x];
                let edge = gx.hypot(gy).min(1.0);

                // High local contrast / edges and dark crevices become rougher; smooth, worn
                // surfaces become smoother while remaining within physical class bounds.
                let local_var =
                    ((fine - med).abs() * 2.2 + (med - broad).abs() * 1.4 + edge * 0.45)
                        .clamp(0.0, 1.0);
                let broad_dip = (broad - fine).max(0.0);
                let wear = (fine - broad).max(0.0);

                let variation = (local_var - 0.32) * 0.95 + broad_dip * 1.15 - wear * 0.65
                    + (0.5 - broad) * 0.25;
                let rough = (anchor + variation * half_span).clamp(lo, hi);
                let rough_byte = (rough * 255.0).round().clamp(0.0, 255.0) as u8;

                // Deep dark crevices on bare metal pick up slight grime/oxidation attenuation.
                let eff_metallic = base_metallic * (1.0 - 0.25 * broad_dip.min(0.6));
                let metal_byte = (eff_metallic * 255.0).round().clamp(0.0, 255.0) as u8;

                let ao_byte = cavity_ao_byte(fine, med, broad, ao_strength);
                let base = idx * 4;
                out[base] = ao_byte;
                out[base + 1] = rough_byte;
                out[base + 2] = metal_byte;
                out[base + 3] = 255;
            }
        }
        (self.width, self.height, out)
    }
}

#[inline]
fn cavity_ao_byte(fine: f32, med: f32, broad: f32, strength: f32) -> u8 {
    if strength <= 0.0 {
        return 255;
    }
    let dip = ((broad - fine).max(0.0) * 0.7 + (broad - med).max(0.0) * 0.3).clamp(0.0, 1.0);
    let ao = (1.0 - dip * strength * 1.6).clamp(0.45, 1.0);
    (ao * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Precomputes wrapping `(i + delta) mod len` indices once per axis.
fn wrap_indices(len: usize, delta: isize) -> Vec<usize> {
    (0..len)
        .map(|i| (i as isize + delta).rem_euclid(len as isize) as usize)
        .collect()
}

/// Computes perceptual luminance (`[0, 1]`) for every pixel of `diffuse`.
fn luminance_buffer(diffuse: &image::RgbaImage) -> (u32, u32, Vec<f32>) {
    let width = diffuse.width().max(1);
    let height = diffuse.height().max(1);
    let mut luma = vec![0.0_f32; (width as usize) * (height as usize)];
    for (idx, px) in diffuse.pixels().enumerate() {
        luma[idx] =
            (0.2126 * f32::from(px[0]) + 0.7152 * f32::from(px[1]) + 0.0722 * f32::from(px[2]))
                / 255.0;
    }
    (width, height, luma)
}

/// Separable wrapping 1D box blur using an O(1) sliding window per pixel (no per-tap modulo).
fn box_blur_wrap(input: &[f32], w: usize, h: usize, radius: usize) -> Vec<f32> {
    let mut tmp = vec![0.0_f32; w * h];
    let mut out = vec![0.0_f32; w * h];
    let inv_kernel = 1.0 / (radius * 2 + 1) as f32;
    let wrap = |i: isize, n: usize| -> usize { i.rem_euclid(n as isize) as usize };
    let r = radius as isize;

    // Horizontal pass.
    if w > radius * 2 + 1 {
        for y in 0..h {
            let row = y * w;
            let mut acc = 0.0_f32;
            for d in -r..=r {
                acc += input[row + wrap(d, w)];
            }
            tmp[row] = acc * inv_kernel;
            for x in 1..w {
                let sub_x = if x > radius {
                    x - radius - 1
                } else {
                    x + w - radius - 1
                };
                let add_x = if x + radius < w {
                    x + radius
                } else {
                    x + radius - w
                };
                acc += input[row + add_x] - input[row + sub_x];
                tmp[row + x] = acc * inv_kernel;
            }
        }
    } else {
        for y in 0..h {
            let row = y * w;
            for x in 0..w {
                let mut acc = 0.0_f32;
                for d in -r..=r {
                    acc += input[row + wrap(x as isize + d, w)];
                }
                tmp[row + x] = acc * inv_kernel;
            }
        }
    }

    // Vertical pass (cache-friendly row-major accumulation).
    if h > radius * 2 + 1 {
        let mut col_acc = vec![0.0_f32; w];
        for d in -r..=r {
            let sy = wrap(d, h) * w;
            for x in 0..w {
                col_acc[x] += tmp[sy + x];
            }
        }
        for x in 0..w {
            out[x] = col_acc[x] * inv_kernel;
        }
        for y in 1..h {
            let sub_row = (if y > radius {
                y - radius - 1
            } else {
                y + h - radius - 1
            }) * w;
            let add_row = (if y + radius < h {
                y + radius
            } else {
                y + radius - h
            }) * w;
            let dst_row = y * w;
            for x in 0..w {
                col_acc[x] += tmp[add_row + x] - tmp[sub_row + x];
                out[dst_row + x] = col_acc[x] * inv_kernel;
            }
        }
    } else {
        for y in 0..h {
            let dst_row = y * w;
            for x in 0..w {
                let mut acc = 0.0_f32;
                for d in -r..=r {
                    acc += tmp[wrap(y as isize + d, h) * w + x];
                }
                out[dst_row + x] = acc * inv_kernel;
            }
        }
    }
    out
}

/// Generates a multi-scale Gaussian procedural tangent-space normal map AND normalized height map
/// from `diffuse` (`#193`).
///
/// Inputs larger than `512px` are downscaled first so high-res custom maps never blow past
/// map-load time budgets.
#[must_use]
pub fn generate_multiscale_normal_and_height_map(diffuse: &image::RgbaImage) -> (Image, Image) {
    let pyramid = MultiscaleLuma::from_diffuse(diffuse);
    (pyramid.normal_map(), pyramid.height_map())
}

fn resized_or_borrow(
    img: &image::RgbaImage,
    w: u32,
    h: u32,
) -> std::borrow::Cow<'_, image::RgbaImage> {
    if img.dimensions() == (w, h) {
        std::borrow::Cow::Borrowed(img)
    } else {
        std::borrow::Cow::Owned(image::imageops::resize(
            img,
            w,
            h,
            image::imageops::FilterType::Triangle,
        ))
    }
}

/// Composes a linear glTF/Bevy RGBA8 metallic-roughness texture (`R = AO`, `G = roughness`,
/// `B = metallic`, `A = 255`) from any independent subset of cosmetic PBR sidecars (`_orm`,
/// `_r`, `_m`), an optional VFS `<base>_r` override, and optional procedural ORM fallback pixels
/// (`#14`).
///
/// Channel precedence:
/// - `R` (AO): `_orm.r` > `vfs_r.r` > procedural cavity AO > `255`
/// - `G` (roughness): `_r.g` > `_orm.g` > `vfs_r.g` > procedural roughness > `fallback_roughness`
/// - `B` (metallic): `_m.r` > `_orm.b` > procedural metallic (or `vfs_r.b` for bare VFS overrides)
///   > `fallback_metallic`
#[must_use]
pub fn compose_metallic_roughness_sidecars(
    sidecar_orm: Option<&image::RgbaImage>,
    sidecar_r: Option<&image::RgbaImage>,
    sidecar_m: Option<&image::RgbaImage>,
    vfs_r: Option<&image::RgbaImage>,
    procedural_orm: Option<(u32, u32, &[u8])>,
    fallback_roughness: f32,
    fallback_metallic: f32,
) -> image::RgbaImage {
    let (w, h) = sidecar_r
        .map(image::RgbaImage::dimensions)
        .or_else(|| sidecar_orm.map(image::RgbaImage::dimensions))
        .or_else(|| sidecar_m.map(image::RgbaImage::dimensions))
        .or_else(|| vfs_r.map(image::RgbaImage::dimensions))
        .or_else(|| procedural_orm.map(|(pw, ph, _)| (pw, ph)))
        .unwrap_or((1, 1));
    let w = w.max(1);
    let h = h.max(1);

    let mut out = if let Some(orm) = sidecar_orm {
        resized_or_borrow(orm, w, h).into_owned()
    } else if sidecar_r.is_none()
        && let Some(vr) = vfs_r
    {
        resized_or_borrow(vr, w, h).into_owned()
    } else if let Some((pw, ph, raw)) = procedural_orm
        && let Some(proc_img) = image::RgbaImage::from_raw(pw, ph, raw.to_vec())
    {
        resized_or_borrow(&proc_img, w, h).into_owned()
    } else {
        let r_u8 = (fallback_roughness.clamp(0.089, 1.0) * 255.0).round() as u8;
        let m_u8 = (fallback_metallic.clamp(0.0, 1.0) * 255.0).round() as u8;
        image::RgbaImage::from_pixel(w, h, image::Rgba([255, r_u8, m_u8, 255]))
    };

    if let Some(r_img) = sidecar_r {
        let r_res = resized_or_borrow(r_img, w, h);
        for (dst, src) in out.pixels_mut().zip(r_res.pixels()) {
            dst[1] = src[1];
        }
    }
    if let Some(m_img) = sidecar_m {
        let m_res = resized_or_borrow(m_img, w, h);
        for (dst, src) in out.pixels_mut().zip(m_res.pixels()) {
            dst[2] = src[0];
        }
    }
    for dst in out.pixels_mut() {
        dst[3] = 255;
    }
    out
}

/// Single-level linear image with a repeating sampler.
fn single_level_image(
    width: u32,
    height: u32,
    data: Vec<u8>,
    format: TextureFormat,
    label: &str,
) -> Image {
    let mut image = Image::new(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        format,
        RenderAssetUsages::default(),
    );
    image.sampler = repeating_linear_sampler(label);
    image
}

/// Repeating trilinear sampler used for tiled world textures and procedural PBR maps.
#[must_use]
pub fn repeating_linear_sampler(label: &str) -> ImageSampler {
    ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some(label.to_owned()),
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        address_mode_w: ImageAddressMode::Repeat,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: 8,
        ..Default::default()
    })
}

#[cfg(test)]
#[path = "textures_tests.rs"]
mod tests;
