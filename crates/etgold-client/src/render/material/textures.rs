//! CPU procedural normal, height, and metallic-roughness map generation plus linear texture
//! samplers used by `Q3EnhancedMaterial` and the BSP texture cache.

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};

use crate::render::image_quality::mip_chain_total_bytes;

/// Precomputed multi-scale luminance pyramid (fine, medium, broad) used to derive tangent-space
/// normal maps and normalized height maps without repeating the blur passes.
struct MultiscaleLuma {
    width: u32,
    height: u32,
    luma: Vec<f32>,
    med: Vec<f32>,
    broad: Vec<f32>,
}

impl MultiscaleLuma {
    fn from_diffuse(diffuse: &image::RgbaImage) -> Self {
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

    fn height_map(&self) -> Image {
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

    fn normal_map(&self) -> Image {
        let w = self.width as usize;
        let h = self.height as usize;

        // Precompute wrapping +/-1 and +/-2 indices once per axis (zero divisions in inner loop).
        let wrap_step = |len: usize, delta: isize| -> Vec<usize> {
            (0..len)
                .map(|i| (i as isize + delta).rem_euclid(len as isize) as usize)
                .collect()
        };
        let xm1 = wrap_step(w, -1);
        let xp1 = wrap_step(w, 1);
        let xm2 = wrap_step(w, -2);
        let xp2 = wrap_step(w, 2);
        let ym1 = wrap_step(h, -1);
        let yp1 = wrap_step(h, 1);
        let ym2 = wrap_step(h, -2);
        let yp2 = wrap_step(h, 2);

        let mut normal_bytes = vec![0_u8; w * h * 4];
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

                let nx = -(gx_f * 0.55 + gx_m * 0.75 + gx_b * 0.95);
                let ny = -(gy_f * 0.55 + gy_m * 0.75 + gy_b * 0.95);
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
        single_level_image(
            self.width,
            self.height,
            normal_bytes,
            TextureFormat::Rgba8Unorm,
            "q3_multiscale_normal",
        )
    }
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
/// Automatically downscales inputs larger than `512px` before processing so high-res custom maps
/// never blow past map-load time budgets.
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

/// Generate a fast CPU procedural tangent-space normal map from a diffuse [`image::RgbaImage`]
/// using a seamless-wrapping 3×3 Sobel gradient kernel.
///
/// Output format is linear `TextureFormat::Rgba8Unorm` (OpenGL/Bevy `+Y` up normal convention)
/// with repeating linear filtering.
#[must_use]
pub fn generate_procedural_normal_map(diffuse: &image::RgbaImage) -> Image {
    let (width, height, out) = procedural_normal_rgba(diffuse);
    single_level_image(
        width,
        height,
        out,
        TextureFormat::Rgba8Unorm,
        "q3_procedural_normal",
    )
}

/// Pixels of [`generate_procedural_normal_map`]: `(width, height, RGBA8 level 0)`, allocated with
/// room for the full mip chain so it can be appended in place (#211).
#[must_use]
pub fn procedural_normal_rgba(diffuse: &image::RgbaImage) -> (u32, u32, Vec<u8>) {
    let (width, height, luma) = luminance_buffer(diffuse);
    let w = width as usize;
    let h = height as usize;

    // Seamless wrap without per-tap divisions (#211): neighbour column / row indices.
    let wrap_prev = |i: usize, n: usize| if i == 0 { n - 1 } else { i - 1 };
    let wrap_next = |i: usize, n: usize| if i + 1 == n { 0 } else { i + 1 };

    // Tuned Sobel strength giving subtle brick/stone/metal relief without specular fireflies.
    const STRENGTH: f32 = 0.65;
    let mut out = Vec::with_capacity(mip_chain_total_bytes(width, height));
    out.resize(w * h * 4, 0);

    for y in 0..h {
        let row_t = wrap_prev(y, h) * w;
        let row_m = y * w;
        let row_b = wrap_next(y, h) * w;
        for x in 0..w {
            let xl = wrap_prev(x, w);
            let xr = wrap_next(x, w);

            let tl = luma[row_t + xl];
            let tc = luma[row_t + x];
            let tr = luma[row_t + xr];
            let ml = luma[row_m + xl];
            let mr = luma[row_m + xr];
            let bl = luma[row_b + xl];
            let bc = luma[row_b + x];
            let br = luma[row_b + xr];

            let gx = (tr + 2.0 * mr + br) - (tl + 2.0 * ml + bl);
            let gy = (bl + 2.0 * bc + br) - (tl + 2.0 * tc + tr);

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

/// Generate a procedural glTF/Bevy-compatible metallic-roughness map (`G = roughness`,
/// `B = metallic`) derived from diffuse luminance variation and a base
/// [`etgold_shader::PbrSurfaceHint`].
#[must_use]
pub fn generate_procedural_roughness_map(
    diffuse: &image::RgbaImage,
    base_roughness: f32,
    metallic: f32,
) -> Image {
    let (width, height, out) = procedural_roughness_rgba(diffuse, base_roughness, metallic);
    single_level_image(
        width,
        height,
        out,
        TextureFormat::Rgba8Unorm,
        "q3_procedural_roughness",
    )
}

/// Pixels of [`generate_procedural_roughness_map`]: `(width, height, RGBA8 level 0)`, allocated
/// with room for the full mip chain (#211).
#[must_use]
pub fn procedural_roughness_rgba(
    diffuse: &image::RgbaImage,
    base_roughness: f32,
    metallic: f32,
) -> (u32, u32, Vec<u8>) {
    let width = diffuse.width().max(1);
    let height = diffuse.height().max(1);
    let w = width as usize;
    let h = height as usize;
    let mut out = Vec::with_capacity(mip_chain_total_bytes(width, height));
    out.resize(w * h * 4, 0);
    let metal_byte = (metallic.clamp(0.0, 1.0) * 255.0).round() as u8;

    for (idx, px) in diffuse.pixels().enumerate() {
        let luma =
            (0.2126 * f32::from(px[0]) + 0.7152 * f32::from(px[1]) + 0.0722 * f32::from(px[2]))
                / 255.0;
        // Darker crevices become slightly rougher; brighter worn areas slightly smoother.
        let delta = (0.5 - luma) * 0.22;
        let rough = (base_roughness + delta).clamp(0.089, 1.0);
        let rough_byte = (rough * 255.0).round().clamp(0.0, 255.0) as u8;

        let base = idx * 4;
        out[base] = 255;
        out[base + 1] = rough_byte;
        out[base + 2] = metal_byte;
        out[base + 3] = 255;
    }
    (width, height, out)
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
        // Green channel = roughness, Blue channel = metallic (~217).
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

    #[test]
    fn multiscale_normals_and_heights_are_bounded_clean_and_follow_mortar_relief() {
        // 64x64 brick wall: bright noisy bricks, dark 2-texel mortar lines.
        let is_mortar = |x: u32, y: u32| {
            let row = y / 16;
            let shift = if row.is_multiple_of(2) { 0 } else { 16 };
            y % 16 < 2 || (x + shift) % 32 < 2
        };
        let wall = RgbaImage::from_fn(64, 64, |x, y| {
            if is_mortar(x, y) {
                Rgba([45, 42, 40, 255])
            } else {
                let hash = (x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663)) % 61;
                let v = 165 + hash as u8;
                Rgba([v, v - 15, v - 30, 255])
            }
        });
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

        // Cleaner than the single-pass Sobel map: less pixel-to-pixel normal noise on the noisy
        // brick faces (fewer specular fireflies).
        let (sw, sh, sobel) = procedural_normal_rgba(&wall);
        let sobel_rough = normal_roughness(&sobel, sw as usize, sh as usize);
        let multi_rough = normal_roughness(nb, 64, 64);
        assert!(
            multi_rough < sobel_rough * 0.8,
            "multi-scale {multi_rough} vs Sobel {sobel_rough}"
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

        // Large custom textures are downscaled to <= 512 px before CPU extraction.
        let big = RgbaImage::from_pixel(1024, 256, Rgba([90, 90, 90, 255]));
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
}
