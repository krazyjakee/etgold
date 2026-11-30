//! CPU procedural normal, height, cavity AO, and metallic-roughness map generation plus linear
//! texture samplers used by `Q3EnhancedMaterial` and the BSP texture cache.

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_shader::MaterialClass;

use crate::render::image_quality::{
    build_normal_texture_image_from_raw, build_orm_texture_image_from_raw, mip_chain_total_bytes,
};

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
        const MAX_DIM: u32 = 512;
        let resized;
        let src = if diffuse.width() > MAX_DIM || diffuse.height() > MAX_DIM {
            let scale = (MAX_DIM as f32 / diffuse.width().max(diffuse.height()) as f32).min(1.0);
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

    /// Tangent-space RGBA8 normal pixels allocated with room for the full mip chain (#211).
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

    /// Indirect cavity ambient occlusion (`R8Unorm`) inferred from broad-vs-fine luminance dips.
    #[allow(dead_code)]
    fn cavity_ao_r8(&self, strength: f32) -> (u32, u32, Vec<u8>) {
        let len = (self.width as usize) * (self.height as usize);
        let mut ao = vec![255_u8; len];
        for i in 0..len {
            ao[i] = cavity_ao_byte(self.luma[i], self.med[i], self.broad[i], strength);
        }
        (self.width, self.height, ao)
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
/// Automatically downscales inputs larger than `1024px` before processing so high-res custom maps
/// never blow past map-load time budgets while preserving crisp 1K relief on HD textures.
#[must_use]
pub fn generate_multiscale_normal_and_height_map(diffuse: &image::RgbaImage) -> (Image, Image) {
    let pyramid = MultiscaleLuma::from_diffuse(diffuse);
    (pyramid.normal_map(), pyramid.height_map())
}

/// Generates only the multi-scale procedural tangent-space normal map from `diffuse` (`#193`),
/// skipping height-map normalization and allocation when POM height data is not needed.
#[must_use]
pub fn generate_multiscale_normal_map(diffuse: &image::RgbaImage) -> Image {
    MultiscaleLuma::from_diffuse(diffuse).normal_map()
}

/// Generates only the multi-scale normalized `R8Unorm` height map from `diffuse` (`#193`),
/// skipping normal-map gradient computation and allocation when only POM height data is needed.
#[must_use]
pub fn generate_multiscale_height_map(diffuse: &image::RgbaImage) -> Image {
    MultiscaleLuma::from_diffuse(diffuse).height_map()
}

/// Generate a CPU procedural tangent-space normal map from a diffuse [`image::RgbaImage`]
/// using the multi-scale gradient pyramid (`MultiscaleLuma`) with default generic strength.
///
/// Output format is linear `TextureFormat::Rgba8Unorm` (OpenGL/Bevy `+Y` up normal convention)
/// with repeating linear filtering.
#[must_use]
pub fn generate_procedural_normal_map(diffuse: &image::RgbaImage) -> Image {
    let (width, height, out) = procedural_normal_rgba(diffuse, MaterialClass::Generic);
    single_level_image(
        width,
        height,
        out,
        TextureFormat::Rgba8Unorm,
        "q3_procedural_normal",
    )
}

/// Multi-scale procedural tangent-space normal pixels scaled by [`MaterialClass::normal_strength`]:
/// `(width, height, RGBA8 level 0)`, allocated with room for the full mip chain (#211, #15).
#[must_use]
pub fn procedural_normal_rgba(
    diffuse: &image::RgbaImage,
    class: MaterialClass,
) -> (u32, u32, Vec<u8>) {
    MultiscaleLuma::from_diffuse(diffuse).normal_rgba(class.normal_strength())
}

/// Generate a procedural glTF/Bevy-compatible ORM metallic-roughness map (`R = cavity AO`,
/// `G = roughness`, `B = metallic`) derived from multi-scale local contrast/edge variance and
/// a base [`etgold_shader::PbrSurfaceHint`].
#[must_use]
pub fn generate_procedural_roughness_map(
    diffuse: &image::RgbaImage,
    base_roughness: f32,
    metallic: f32,
) -> Image {
    let (width, height, out) =
        procedural_roughness_rgba(diffuse, base_roughness, metallic, MaterialClass::Generic);
    single_level_image(
        width,
        height,
        out,
        TextureFormat::Rgba8Unorm,
        "q3_procedural_roughness",
    )
}

/// Pixels of [`generate_procedural_roughness_map`] bounded to `class`'s physical roughness range
/// and packing cavity AO into the `R` channel: `(width, height, RGBA8 level 0)`, allocated with
/// room for the full mip chain (#211, #15).
#[must_use]
pub fn procedural_roughness_rgba(
    diffuse: &image::RgbaImage,
    base_roughness: f32,
    metallic: f32,
    class: MaterialClass,
) -> (u32, u32, Vec<u8>) {
    MultiscaleLuma::from_diffuse(diffuse).roughness_orm_rgba(base_roughness, metallic, class)
}

/// Procedural indirect cavity ambient occlusion pixels (`R8Unorm`) inferred from broad-vs-fine
/// luminance dips, modulated by [`MaterialClass::cavity_ao_strength`] (#15).
#[allow(dead_code)]
#[must_use]
pub fn procedural_cavity_ao_r8(
    diffuse: &image::RgbaImage,
    class: MaterialClass,
) -> (u32, u32, Vec<u8>) {
    MultiscaleLuma::from_diffuse(diffuse).cavity_ao_r8(class.cavity_ao_strength())
}

/// Generates a standalone linear `R8Unorm` indirect cavity ambient occlusion map from `diffuse`
/// modulated by `class` (#15).
#[allow(dead_code)]
#[must_use]
pub fn generate_procedural_cavity_ao_map(
    diffuse: &image::RgbaImage,
    class: MaterialClass,
) -> Image {
    let (width, height, data) = procedural_cavity_ao_r8(diffuse, class);
    single_level_image(
        width,
        height,
        data,
        TextureFormat::R8Unorm,
        "q3_procedural_cavity_ao",
    )
}

/// Generates paired procedural tangent-space normal and glTF ORM (`R = cavity AO`,
/// `G = roughness`, `B = metallic`) mip-mapped [`Image`]s from a single [`MultiscaleLuma`] pyramid,
/// renormalizing normal mip vectors and folding Toksvig normal variance into the ORM roughness mip
/// chain (`#18`).
#[allow(dead_code)]
#[must_use]
pub fn generate_procedural_normal_and_orm_with_toksvig_mips(
    diffuse: &image::RgbaImage,
    base_roughness: f32,
    metallic: f32,
    class: MaterialClass,
) -> (Image, Image) {
    let pyramid = MultiscaleLuma::from_diffuse(diffuse);
    let (nw, nh, normal_raw) = pyramid.normal_rgba(class.normal_strength());
    let (mut normal_img, normal_lengths) =
        build_normal_texture_image_from_raw(nw, nh, normal_raw, true);
    normal_img.sampler = repeating_linear_sampler("q3_procedural_normal_toksvig");

    let (rw, rh, orm_raw) = pyramid.roughness_orm_rgba(base_roughness, metallic, class);
    let mut orm_img =
        build_orm_texture_image_from_raw(rw, rh, orm_raw, true, Some(&normal_lengths));
    orm_img.sampler = repeating_linear_sampler("q3_procedural_orm_toksvig");

    (normal_img, orm_img)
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

/// Clamped linear sampler used for `clampMap` shader stages.
#[must_use]
pub fn clamped_linear_sampler(label: &str) -> ImageSampler {
    ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some(label.to_owned()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    /// Legacy single-pass 3x3 Sobel normal generator kept as a noise baseline in tests.
    fn sobel_normal_rgba(diffuse: &image::RgbaImage) -> (u32, u32, Vec<u8>) {
        let (width, height, luma) = luminance_buffer(diffuse);
        let w = width as usize;
        let h = height as usize;
        let wrap_prev = |i: usize, n: usize| if i == 0 { n - 1 } else { i - 1 };
        let wrap_next = |i: usize, n: usize| if i + 1 == n { 0 } else { i + 1 };
        const STRENGTH: f32 = 0.65;
        let mut out = vec![0_u8; w * h * 4];
        for y in 0..h {
            let row_t = wrap_prev(y, h) * w;
            let row_m = y * w;
            let row_b = wrap_next(y, h) * w;
            for x in 0..w {
                let xl = wrap_prev(x, w);
                let xr = wrap_next(x, w);
                let gx = (luma[row_t + xr] + 2.0 * luma[row_m + xr] + luma[row_b + xr])
                    - (luma[row_t + xl] + 2.0 * luma[row_m + xl] + luma[row_b + xl]);
                let gy = (luma[row_b + xl] + 2.0 * luma[row_b + x] + luma[row_b + xr])
                    - (luma[row_t + xl] + 2.0 * luma[row_t + x] + luma[row_t + xr]);
                let nx = -gx * STRENGTH;
                let ny = -gy * STRENGTH;
                let nz = 1.0_f32;
                let inv_len = 1.0 / (nx * nx + ny * ny + nz * nz).sqrt();
                let base = (row_m + x) * 4;
                out[base] = ((nx * inv_len * 0.5 + 0.5) * 255.0)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                out[base + 1] = ((ny * inv_len * 0.5 + 0.5) * 255.0)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                out[base + 2] = ((nz * inv_len * 0.5 + 0.5) * 255.0)
                    .round()
                    .clamp(0.0, 255.0) as u8;
                out[base + 3] = 255;
            }
        }
        (width, height, out)
    }

    fn make_brick_wall() -> RgbaImage {
        let is_mortar = |x: u32, y: u32| {
            let row = y / 16;
            let shift = if row.is_multiple_of(2) { 0 } else { 16 };
            y % 16 < 2 || (x + shift) % 32 < 2
        };
        RgbaImage::from_fn(64, 64, |x, y| {
            if is_mortar(x, y) {
                Rgba([45, 42, 40, 255])
            } else {
                let hash = (x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663)) % 61;
                let v = 165 + hash as u8;
                Rgba([v, v - 15, v - 30, 255])
            }
        })
    }

    #[test]
    fn procedural_normal_map_of_flat_image_is_unit_z_up() {
        let flat = RgbaImage::from_pixel(8, 8, Rgba([128, 128, 128, 255]));
        let normal_img = generate_procedural_normal_map(&flat);
        assert_eq!(normal_img.texture_descriptor.size.width, 8);
        assert_eq!(normal_img.texture_descriptor.size.height, 8);
        assert_eq!(
            normal_img.texture_descriptor.format,
            TextureFormat::Rgba8Unorm
        );

        let data = normal_img.data.as_ref().expect("normal map pixel buffer");
        assert_eq!(data.len(), 8 * 8 * 4);
        for chunk in data.as_chunks::<4>().0 {
            assert!((i16::from(chunk[0]) - 128).abs() <= 1);
            assert!((i16::from(chunk[1]) - 128).abs() <= 1);
            assert_eq!(chunk[2], 255);
            assert_eq!(chunk[3], 255);
        }
    }

    #[test]
    fn procedural_normal_map_responds_to_luminance_edges() {
        let mut step = RgbaImage::from_pixel(8, 8, Rgba([20, 20, 20, 255]));
        for y in 0..8 {
            for x in 4..8 {
                step.put_pixel(x, y, Rgba([235, 235, 235, 255]));
            }
        }
        let normal_img = generate_procedural_normal_map(&step);
        let data = normal_img.data.as_ref().expect("normal map data");

        // Pixel on the vertical bright-edge boundary (x=3, y=4) must tilt away from +X (R < 128).
        let idx = (4 * 8 + 3) * 4;
        assert!(
            data[idx] < 100,
            "expected leftward normal tilt on rising X step, got R={}",
            data[idx]
        );
        // Z component remains positive and finite.
        assert!(data[idx + 2] > 128);
    }

    #[test]
    fn procedural_roughness_map_encodes_roughness_in_green_and_metallic_in_blue() {
        let img = RgbaImage::from_pixel(4, 4, Rgba([200, 200, 200, 255]));
        let mr = generate_procedural_roughness_map(&img, 0.4, 0.85);
        assert_eq!(mr.texture_descriptor.format, TextureFormat::Rgba8Unorm);
        let data = mr.data.as_ref().expect("mr pixel data");
        // Red = cavity AO (255 on flat), Green = roughness, Blue = metallic (~217).
        assert_eq!(data[0], 255);
        assert!(data[1] > 20 && data[1] < 200);
        assert!((i16::from(data[2]) - 217).abs() <= 2);
    }

    /// Mean absolute pixel-to-pixel change of the decoded tangent-space normal XY: the
    /// high-frequency normal noise that shows up as specular fireflies.
    fn normal_roughness(bytes: &[u8], w: usize, h: usize) -> f32 {
        let n = |x: usize, y: usize| {
            let i = (y * w + x) * 4;
            (
                f32::from(bytes[i]) / 127.5 - 1.0,
                f32::from(bytes[i + 1]) / 127.5 - 1.0,
            )
        };
        let mut acc = 0.0;
        let mut count = 0.0;
        for y in 0..h {
            for x in 0..w - 1 {
                let (ax, ay) = n(x, y);
                let (bx, by) = n(x + 1, y);
                acc += (ax - bx).abs() + (ay - by).abs();
                count += 1.0;
            }
        }
        acc / count
    }

    /// Mean XY tilt magnitude of an RGBA8 tangent-space normal map.
    fn mean_normal_tilt(bytes: &[u8]) -> f32 {
        let mut acc = 0.0_f32;
        let mut count = 0.0_f32;
        for px in bytes.as_chunks::<4>().0 {
            let nx = f32::from(px[0]) / 127.5 - 1.0;
            let ny = f32::from(px[1]) / 127.5 - 1.0;
            acc += nx.hypot(ny);
            count += 1.0;
        }
        acc / count.max(1.0)
    }

    #[test]
    fn multiscale_normals_and_heights_are_bounded_clean_and_follow_mortar_relief() {
        let is_mortar = |x: u32, y: u32| {
            let row = y / 16;
            let shift = if row.is_multiple_of(2) { 0 } else { 16 };
            y % 16 < 2 || (x + shift) % 32 < 2
        };
        let wall = make_brick_wall();
        let (normal, height) = generate_multiscale_normal_and_height_map(&wall);
        for img in [&normal, &height] {
            assert_eq!(img.texture_descriptor.size.width, 64);
            assert_eq!(img.texture_descriptor.size.height, 64);
        }
        assert_eq!(normal.texture_descriptor.format, TextureFormat::Rgba8Unorm);
        assert_eq!(height.texture_descriptor.format, TextureFormat::R8Unorm);
        let nb = normal.data.as_ref().expect("normal pixels");
        let hb = height.data.as_ref().expect("height pixels");
        assert_eq!(hb.len(), 64 * 64);

        // Single-map entry points must match the combined generator bit-for-bit.
        let normal_only = generate_multiscale_normal_map(&wall);
        let height_only = generate_multiscale_height_map(&wall);
        assert_eq!(
            normal_only.texture_descriptor.size,
            normal.texture_descriptor.size
        );
        assert_eq!(
            normal_only.texture_descriptor.format,
            normal.texture_descriptor.format
        );
        assert_eq!(normal_only.data, normal.data);
        assert_eq!(
            height_only.texture_descriptor.size,
            height.texture_descriptor.size
        );
        assert_eq!(
            height_only.texture_descriptor.format,
            height.texture_descriptor.format
        );
        assert_eq!(height_only.data, height.data);

        // Every normal is unit length (8-bit quantization aside) and faces outwards: no
        // inverted or grazing normals that would blow up POM / specular.
        for px in nb.as_chunks::<4>().0 {
            let v = Vec3::new(
                f32::from(px[0]) / 127.5 - 1.0,
                f32::from(px[1]) / 127.5 - 1.0,
                f32::from(px[2]) / 127.5 - 1.0,
            );
            assert!((v.length() - 1.0).abs() < 0.03, "normal {v:?}");
            assert!(v.z > 0.5, "normal tilts too far: {v:?}");
            assert_eq!(px[3], 255);
        }

        // Heights use the full range and put mortar clearly below the bricks.
        let (mut mortar, mut brick, mut nm, mut nb_count) = (0.0, 0.0, 0.0, 0.0);
        let (mut lo, mut hi) = (255u8, 0u8);
        for y in 0..64u32 {
            for x in 0..64u32 {
                let v = hb[(y * 64 + x) as usize];
                lo = lo.min(v);
                hi = hi.max(v);
                if is_mortar(x, y) {
                    mortar += f32::from(v);
                    nm += 1.0;
                } else {
                    brick += f32::from(v);
                    nb_count += 1.0;
                }
            }
        }
        assert_eq!((lo, hi), (0, 255), "normalized height range");
        let (mortar, brick) = (mortar / nm, brick / nb_count);
        assert!(brick - mortar > 60.0, "mortar {mortar} vs brick {brick}");

        // Default procedural normals now use MultiscaleLuma and are cleaner than legacy Sobel.
        let (sw, sh, sobel) = sobel_normal_rgba(&wall);
        let (pw, ph, default_proc) = procedural_normal_rgba(&wall, MaterialClass::Generic);
        let sobel_rough = normal_roughness(&sobel, sw as usize, sh as usize);
        let multi_rough = normal_roughness(nb, 64, 64);
        let default_rough = normal_roughness(&default_proc, pw as usize, ph as usize);
        assert!(
            multi_rough < sobel_rough * 0.8,
            "multi-scale {multi_rough} vs Sobel {sobel_rough}"
        );
        assert!(
            default_rough < sobel_rough * 0.8,
            "default multiscale {default_rough} vs Sobel {sobel_rough}"
        );

        // A flat texture gives flat normals and a mid height (POM no-op), never NaN bytes.
        let flat = RgbaImage::from_pixel(16, 16, Rgba([120, 120, 120, 255]));
        let (fnorm, fheight) = generate_multiscale_normal_and_height_map(&flat);
        for px in fnorm.data.as_ref().unwrap().as_chunks::<4>().0 {
            assert_eq!(&px[..3], &[128, 128, 255]);
        }
        assert_eq!(fheight.texture_descriptor.format, TextureFormat::R8Unorm);
        assert_eq!(fheight.data.as_ref().unwrap().len(), 16 * 16);
        for &b in fheight.data.as_ref().unwrap() {
            assert_eq!(b, 128);
        }

        // Large textures are downscaled to <= 512 px before CPU extraction.
        let big = RgbaImage::from_pixel(2048, 512, Rgba([90, 90, 90, 255]));
        let (bn, bh) = generate_multiscale_normal_and_height_map(&big);
        assert_eq!(
            (
                bn.texture_descriptor.size.width,
                bn.texture_descriptor.size.height
            ),
            (512, 128)
        );
        assert_eq!(bh.texture_descriptor.size.width, 512);
        assert_eq!(bh.texture_descriptor.format, TextureFormat::R8Unorm);
        assert_eq!(bh.data.as_ref().unwrap().len(), 512 * 128);
    }

    #[test]
    fn per_class_multiscale_normals_scale_relief_by_material_class() {
        let wall = make_brick_wall();
        let (_, _, stone) = procedural_normal_rgba(&wall, MaterialClass::RoughStone);
        let (_, _, painted) = procedural_normal_rgba(&wall, MaterialClass::PaintedArmor);
        let (_, _, snow) = procedural_normal_rgba(&wall, MaterialClass::Snow);
        let (_, _, glass) = procedural_normal_rgba(&wall, MaterialClass::Glass);

        let t_stone = mean_normal_tilt(&stone);
        let t_painted = mean_normal_tilt(&painted);
        let t_snow = mean_normal_tilt(&snow);
        let t_glass = mean_normal_tilt(&glass);

        assert!(
            t_stone > t_painted * 1.5,
            "stone {t_stone} should have much crisper relief than painted armor {t_painted}"
        );
        assert!(
            t_painted > t_glass * 2.5,
            "painted armor {t_painted} should exceed near-flat glass {t_glass}"
        );
        assert!(
            t_snow > t_glass * 2.0 && t_snow < t_stone * 0.6,
            "snow {t_snow} should have subtle grain between glass {t_glass} and stone {t_stone}"
        );
    }

    #[test]
    fn procedural_roughness_respects_material_class_bounds_and_local_contrast() {
        let wall = make_brick_wall();
        let is_mortar = |x: u32, y: u32| {
            let row = y / 16;
            let shift = if row.is_multiple_of(2) { 0 } else { 16 };
            y % 16 < 2 || (x + shift) % 32 < 2
        };

        for class in [
            MaterialClass::RoughStone,
            MaterialClass::WetStone,
            MaterialClass::BareMetal,
            MaterialClass::PaintedArmor,
            MaterialClass::Snow,
        ] {
            let (base_r, base_m, _) = class.base_pbr();
            let (min_r, max_r) = class.roughness_range();
            let (_, _, orm) = procedural_roughness_rgba(&wall, base_r, base_m, class);

            let mut lo = f32::INFINITY;
            let mut hi = f32::NEG_INFINITY;
            for px in orm.as_chunks::<4>().0 {
                let r = f32::from(px[1]) / 255.0;
                lo = lo.min(r);
                hi = hi.max(r);
                assert!(
                    r >= min_r - 0.005 && r <= max_r + 0.005,
                    "{class:?} roughness {r} escaped bounds [{min_r}, {max_r}]"
                );
            }
            assert!(
                hi - lo > 0.04,
                "{class:?} should exhibit contrast-driven roughness variance ({lo}..{hi})"
            );
        }

        // Mortar crevices must be rougher than brick faces on RoughStone.
        let (base_r, base_m, _) = MaterialClass::RoughStone.base_pbr();
        let (_, _, orm) =
            procedural_roughness_rgba(&wall, base_r, base_m, MaterialClass::RoughStone);
        let (mut mortar_r, mut brick_r, mut nm, mut nb) = (0.0, 0.0, 0.0, 0.0);
        for y in 0..64u32 {
            for x in 0..64u32 {
                let r = f32::from(orm[((y * 64 + x) * 4 + 1) as usize]) / 255.0;
                if is_mortar(x, y) {
                    mortar_r += r;
                    nm += 1.0;
                } else {
                    brick_r += r;
                    nb += 1.0;
                }
            }
        }
        assert!(
            mortar_r / nm > brick_r / nb + 0.02,
            "mortar roughness {} should exceed brick roughness {}",
            mortar_r / nm,
            brick_r / nb
        );
    }

    #[test]
    fn procedural_cavity_ao_darkens_crevices_and_matches_orm_red_channel() {
        let wall = make_brick_wall();
        let is_mortar = |x: u32, y: u32| {
            let row = y / 16;
            let shift = if row.is_multiple_of(2) { 0 } else { 16 };
            y % 16 < 2 || (x + shift) % 32 < 2
        };

        let ao_img = generate_procedural_cavity_ao_map(&wall, MaterialClass::RoughStone);
        assert_eq!(ao_img.texture_descriptor.format, TextureFormat::R8Unorm);
        let ao_bytes = ao_img.data.as_ref().expect("cavity ao bytes");
        assert_eq!(ao_bytes.len(), 64 * 64);

        let (base_r, base_m, _) = MaterialClass::RoughStone.base_pbr();
        let (_, _, orm) =
            procedural_roughness_rgba(&wall, base_r, base_m, MaterialClass::RoughStone);
        for (i, &b) in ao_bytes.iter().enumerate() {
            assert_eq!(orm[i * 4], b, "ORM R channel must match cavity AO");
            assert!(b >= 114, "cavity AO must not crush crevices to black: {b}");
        }

        let (mut mortar_ao, mut brick_ao, mut nm, mut nb) = (0.0, 0.0, 0.0, 0.0);
        for y in 0..64u32 {
            for x in 0..64u32 {
                let v = f32::from(ao_bytes[(y * 64 + x) as usize]);
                if is_mortar(x, y) {
                    mortar_ao += v;
                    nm += 1.0;
                } else {
                    brick_ao += v;
                    nb += 1.0;
                }
            }
        }
        assert!(
            brick_ao / nb - mortar_ao / nm > 20.0,
            "mortar AO {} should be visibly darker than brick AO {}",
            mortar_ao / nm,
            brick_ao / nb
        );

        // Flat surfaces and smooth glass must stay fully unoccluded (255).
        let flat = RgbaImage::from_pixel(16, 16, Rgba([128, 128, 128, 255]));
        let (_, _, flat_ao) = procedural_cavity_ao_r8(&flat, MaterialClass::RoughStone);
        assert!(flat_ao.iter().all(|&v| v == 255));
        let (_, _, glass_ao) = procedural_cavity_ao_r8(&wall, MaterialClass::Glass);
        assert!(glass_ao.iter().all(|&v| v == 255));
    }

    #[test]
    fn compose_metallic_roughness_sidecars_handles_independent_m_r_and_orm() {
        let wall = make_brick_wall();
        let (pw, ph, proc_orm) =
            procedural_roughness_rgba(&wall, 0.72, 0.0, MaterialClass::RoughStone);

        // (a) Independent `_m` alone keeps procedural AO/roughness and writes metallic into B.
        let m_only = RgbaImage::from_pixel(8, 8, Rgba([220, 220, 220, 255]));
        let composed_m = compose_metallic_roughness_sidecars(
            None,
            None,
            Some(&m_only),
            None,
            Some((pw, ph, &proc_orm)),
            0.72,
            0.0,
        );
        assert_eq!(composed_m.dimensions(), (8, 8));
        assert!(composed_m.pixels().all(|p| p[2] == 220 && p[3] == 255));
        assert!(composed_m.pixels().all(|p| p[1] >= 120));

        // (b) Independent `_r` alone writes roughness into G and keeps procedural/fallback metallic.
        let r_only = RgbaImage::from_pixel(4, 4, Rgba([96, 96, 96, 255]));
        let composed_r_dielectric =
            compose_metallic_roughness_sidecars(None, Some(&r_only), None, None, None, 0.72, 0.0);
        assert_eq!(composed_r_dielectric.get_pixel(0, 0).0, [255, 96, 0, 255]);

        let (_, _, metal_proc) =
            procedural_roughness_rgba(&wall, 0.35, 0.85, MaterialClass::BareMetal);
        let composed_r_metal = compose_metallic_roughness_sidecars(
            None,
            Some(&r_only),
            None,
            None,
            Some((pw, ph, &metal_proc)),
            0.35,
            0.85,
        );
        assert_eq!(composed_r_metal.get_pixel(0, 0).0[1], 96);
        assert!(composed_r_metal.get_pixel(0, 0).0[2] > 150);

        // (c) Packed `_orm` preserves R=AO, G=Roughness, B=Metallic; explicit `_m` overrides B.
        let orm = RgbaImage::from_pixel(4, 4, Rgba([180, 140, 30, 128]));
        let composed_orm =
            compose_metallic_roughness_sidecars(Some(&orm), None, None, None, None, 0.7, 0.0);
        assert_eq!(composed_orm.get_pixel(0, 0).0, [180, 140, 30, 255]);

        let composed_orm_override = compose_metallic_roughness_sidecars(
            Some(&orm),
            None,
            Some(&m_only),
            None,
            None,
            0.7,
            0.0,
        );
        assert_eq!(
            composed_orm_override.get_pixel(0, 0).0,
            [180, 140, 220, 255]
        );
    }

    #[test]
    fn procedural_normal_and_orm_with_toksvig_mips_renormalizes_and_roughens_far_mips() {
        let wall = make_brick_wall();
        let (normal, orm) = generate_procedural_normal_and_orm_with_toksvig_mips(
            &wall,
            0.35,
            0.0,
            MaterialClass::RoughStone,
        );
        assert_eq!(normal.texture_descriptor.mip_level_count, 7);
        assert_eq!(orm.texture_descriptor.mip_level_count, 7);

        // Compare Toksvig-AA ORM mip 3 mean roughness against non-Toksvig ORM mip 3.
        let (_, _, raw_orm) =
            procedural_roughness_rgba(&wall, 0.35, 0.0, MaterialClass::RoughStone);
        let plain_orm = build_orm_texture_image_from_raw(64, 64, raw_orm, true, None);
        let mip_offset_3 = (64 * 64 + 32 * 32 + 16 * 16) * 4;
        let mip3_len = 8 * 8 * 4;
        let mean_g = |img: &Image| -> f32 {
            let data = img.data.as_ref().unwrap();
            let sum: u32 = data[mip_offset_3..mip_offset_3 + mip3_len]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|px| u32::from(px[1]))
                .sum();
            sum as f32 / (8.0 * 8.0)
        };
        assert!(
            mean_g(&orm) > mean_g(&plain_orm),
            "Toksvig AA must increase distant roughness on brick relief: aa={}, plain={}",
            mean_g(&orm),
            mean_g(&plain_orm)
        );

        // Every renormalized normal mip texel at mip 3 remains unit length.
        let n_data = normal.data.as_ref().unwrap();
        for px in n_data[mip_offset_3..mip_offset_3 + mip3_len]
            .as_chunks::<4>()
            .0
        {
            let nx = f32::from(px[0]) * (2.0 / 255.0) - 1.0;
            let ny = f32::from(px[1]) * (2.0 / 255.0) - 1.0;
            let nz = f32::from(px[2]) * (2.0 / 255.0) - 1.0;
            let len = (nx * nx + ny * ny + nz * nz).sqrt();
            assert!((len - 1.0).abs() < 0.03, "unit normal expected, got {len}");
        }
    }
}
