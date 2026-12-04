//! Texture export: decode the GLB's embedded image, bake the material's base-colour factor,
//! resize to power-of-two dimensions and encode as TGA or JPEG (W:ET 2.60b loads only TGA and
//! JPEG; it has no PNG loader).

use std::io::Cursor;

use image::{ImageFormat, ImageReader, Rgba, RgbaImage, imageops::FilterType};

use crate::manifest::TextureFormat;

/// Largest exported texture edge. W:ET 2.60b era hardware and `r_picmip` handle this safely.
pub const MAX_TEXTURE_DIM: u32 = 1024;
/// Largest accepted source image edge (decoder limit).
const MAX_SOURCE_DIM: u32 = 8192;
/// Edge of the solid-colour texture generated for untextured materials.
const SOLID_TEXTURE_DIM: u32 = 8;
/// JPEG quality.
const JPEG_QUALITY: u8 = 90;

/// Decodes an embedded image (PNG, JPEG, ...) with size limits.
pub fn decode(bytes: &[u8], mime_type: &str) -> Result<RgbaImage, String> {
    let mut reader = match ImageFormat::from_mime_type(mime_type) {
        Some(format) => ImageReader::with_format(Cursor::new(bytes), format),
        None => ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| e.to_string())?,
    };
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_DIM);
    limits.max_image_height = Some(MAX_SOURCE_DIM);
    limits.max_alloc = Some(512 << 20);
    reader.limits(limits);
    let image = reader
        .decode()
        .map_err(|e| format!("cannot decode {mime_type} image: {e}"))?;
    Ok(image.to_rgba8())
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[inline]
pub(crate) fn mix_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[inline]
pub(crate) fn scale_rgb(a: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

#[inline]
pub(crate) fn rgb_to_rgba(c: [f32; 3]) -> Rgba<u8> {
    Rgba([to_u8(c[0]), to_u8(c[1]), to_u8(c[2]), 255])
}

/// Multiplies `image` by a linear RGBA factor (glTF `baseColorFactor` semantics: the texture
/// is sRGB, the factor linear).
pub fn apply_factor(image: &mut RgbaImage, factor: [f32; 4]) {
    if factor == [1.0; 4] {
        return;
    }
    for px in image.pixels_mut() {
        for (channel, f) in px.0.iter_mut().zip(factor).take(3) {
            let linear = srgb_to_linear(f32::from(*channel) / 255.0) * f;
            *channel = to_u8(linear_to_srgb(linear));
        }
        px.0[3] = to_u8(f32::from(px.0[3]) / 255.0 * factor[3]);
    }
}

/// A small texture filled with a linear RGBA colour.
#[must_use]
pub fn solid(factor: [f32; 4]) -> RgbaImage {
    let px = image::Rgba([
        to_u8(linear_to_srgb(factor[0])),
        to_u8(linear_to_srgb(factor[1])),
        to_u8(linear_to_srgb(factor[2])),
        to_u8(factor[3]),
    ]);
    RgbaImage::from_pixel(SOLID_TEXTURE_DIM, SOLID_TEXTURE_DIM, px)
}

/// The power of two nearest to `n` (in log scale), capped at [`MAX_TEXTURE_DIM`].
#[must_use]
pub fn nearest_power_of_two(n: u32) -> u32 {
    let n = n.max(1);
    let up = n.checked_next_power_of_two().unwrap_or(1 << 31);
    let down = if up == n { n } else { up / 2 };
    // Compare n/down with up/n, i.e. n * n with down * up.
    let pick = if u64::from(n) * u64::from(n) >= u64::from(down) * u64::from(up) {
        up
    } else {
        down
    };
    pick.clamp(1, MAX_TEXTURE_DIM)
}

/// Resizes `image` to power-of-two dimensions if needed.
#[must_use]
pub fn to_power_of_two(image: RgbaImage) -> RgbaImage {
    let (w, h) = image.dimensions();
    let (pw, ph) = (nearest_power_of_two(w), nearest_power_of_two(h));
    if (pw, ph) == (w, h) {
        return image;
    }
    tracing::info!(from = ?(w, h), to = ?(pw, ph), "resizing texture to a power of two");
    image::imageops::resize(&image, pw, ph, FilterType::CatmullRom)
}

/// Whether any pixel is not fully opaque.
#[must_use]
pub fn has_alpha(image: &RgbaImage) -> bool {
    image.pixels().any(|p| p.0[3] != 255)
}

/// Encodes `image` in `format`.
pub fn encode(image: &RgbaImage, format: TextureFormat) -> Result<Vec<u8>, String> {
    match format {
        TextureFormat::Tga => Ok(encode_tga(image)),
        TextureFormat::Jpg => {
            let rgb = image::DynamicImage::ImageRgba8(image.clone()).to_rgb8();
            let mut out = Vec::new();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY)
                .encode_image(&rgb)
                .map_err(|e| format!("JPEG encoding failed: {e}"))?;
            Ok(out)
        }
    }
}

/// Uncompressed true-colour TGA (type 2) with the classic bottom-left origin: rows are stored
/// bottom-up and descriptor bit 5 is clear, which is what id Tech 3's `LoadTGA` expects (it
/// ignores the top-left origin flag). 24-bit when fully opaque, 32-bit BGRA otherwise.
#[must_use]
pub fn encode_tga(image: &RgbaImage) -> Vec<u8> {
    let (w, h) = image.dimensions();
    let alpha = has_alpha(image);
    let bpp: u8 = if alpha { 32 } else { 24 };
    let mut out = Vec::with_capacity(18 + (w * h) as usize * usize::from(bpp / 8));
    out.extend_from_slice(&[0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    // Dimensions fit: they are capped at MAX_TEXTURE_DIM.
    out.extend_from_slice(&(w as u16).to_le_bytes());
    out.extend_from_slice(&(h as u16).to_le_bytes());
    out.push(bpp);
    out.push(if alpha { 8 } else { 0 });
    for y in (0..h).rev() {
        for x in 0..w {
            let [r, g, b, a] = image.get_pixel(x, y).0;
            out.extend_from_slice(&[b, g, r]);
            if alpha {
                out.push(a);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_to_nearest_power_of_two() {
        assert_eq!(nearest_power_of_two(1), 1);
        assert_eq!(nearest_power_of_two(256), 256);
        assert_eq!(nearest_power_of_two(300), 256);
        assert_eq!(nearest_power_of_two(400), 512);
        assert_eq!(nearest_power_of_two(5000), MAX_TEXTURE_DIM);
    }

    #[test]
    fn tga_is_bottom_up_bgr() {
        let mut img = RgbaImage::from_pixel(2, 2, image::Rgba([0, 0, 0, 255]));
        img.put_pixel(0, 0, image::Rgba([10, 20, 30, 255])); // top-left
        let tga = encode_tga(&img);
        assert_eq!(tga.len(), 18 + 4 * 3);
        assert_eq!(tga[2], 2);
        assert_eq!(tga[16], 24);
        assert_eq!(tga[17] & 0x20, 0, "bottom-left origin");
        // Top-left pixel is the first pixel of the last stored row.
        assert_eq!(&tga[18 + 2 * 3..18 + 3 * 3], &[30, 20, 10]);
        // The image crate reads it back identically.
        let back = image::load_from_memory_with_format(&tga, ImageFormat::Tga)
            .expect("decode")
            .to_rgba8();
        assert_eq!(back, img);
    }
}
