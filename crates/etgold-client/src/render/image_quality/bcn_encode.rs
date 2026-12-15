//! Fast, zero-dependency pure-Rust GPU block compression (BC1 / BC3 / BC5) for processed texture
//! mip chains.
//!
//! Compresses `Rgba8UnormSrgb` diffuse textures to `Bc1RgbaUnormSrgb` (8× smaller when opaque) or
//! `Bc3RgbaUnormSrgb` (4× smaller when translucent/cutout), and `Rgba8Unorm` tangent-space normal
//! maps to `Bc5RgUnorm` (4× smaller, 2-channel RG), reducing both on-disk `.etx` cache size and
//! runtime GPU VRAM / texture memory bandwidth on older GPUs.

use bevy::image::Image;
use bevy::render::render_resource::TextureFormat;

#[inline]
fn pack_rgb565(r: u8, g: u8, b: u8) -> u16 {
    ((u16::from(r) >> 3) << 11) | ((u16::from(g) >> 2) << 5) | (u16::from(b) >> 3)
}

#[inline]
fn unpack_rgb565(c: u16) -> [i32; 3] {
    let r5 = i32::from((c >> 11) & 0x1f);
    let g6 = i32::from((c >> 5) & 0x3f);
    let b5 = i32::from(c & 0x1f);
    [
        (r5 << 3) | (r5 >> 2),
        (g6 << 2) | (g6 >> 4),
        (b5 << 3) | (b5 >> 2),
    ]
}

/// Encodes one 4×4 RGBA8 block as 8-byte opaque BC1 (4-color interpolation mode).
fn encode_bc1_block(pixels: &[[u8; 4]; 16]) -> [u8; 8] {
    // Bounding-box endpoints shrunk slightly inward (inset = 1/16) — fast, clean quality on
    // architectural & foliage diffuse maps without iterative cluster-fit cost.
    let mut min_rgb = [255u8; 3];
    let mut max_rgb = [0u8; 3];
    for p in pixels {
        for c in 0..3 {
            if p[c] < min_rgb[c] {
                min_rgb[c] = p[c];
            }
            if p[c] > max_rgb[c] {
                max_rgb[c] = p[c];
            }
        }
    }
    let inset = [
        (max_rgb[0] - min_rgb[0]) >> 4,
        (max_rgb[1] - min_rgb[1]) >> 4,
        (max_rgb[2] - min_rgb[2]) >> 4,
    ];
    let c_max = [
        max_rgb[0].saturating_sub(inset[0]),
        max_rgb[1].saturating_sub(inset[1]),
        max_rgb[2].saturating_sub(inset[2]),
    ];
    let c_min = [
        min_rgb[0].saturating_add(inset[0]),
        min_rgb[1].saturating_add(inset[1]),
        min_rgb[2].saturating_add(inset[2]),
    ];

    let mut e0 = pack_rgb565(c_max[0], c_max[1], c_max[2]);
    let mut e1 = pack_rgb565(c_min[0], c_min[1], c_min[2]);
    if e0 < e1 {
        std::mem::swap(&mut e0, &mut e1);
    }

    let mut out = [0u8; 8];
    out[0..2].copy_from_slice(&e0.to_le_bytes());
    out[2..4].copy_from_slice(&e1.to_le_bytes());

    if e0 == e1 {
        // Solid block: all indices 0.
        return out;
    }

    let p0 = unpack_rgb565(e0);
    let p1 = unpack_rgb565(e1);
    let palette = [
        p0,
        p1,
        [
            (2 * p0[0] + p1[0] + 1) / 3,
            (2 * p0[1] + p1[1] + 1) / 3,
            (2 * p0[2] + p1[2] + 1) / 3,
        ],
        [
            (p0[0] + 2 * p1[0] + 1) / 3,
            (p0[1] + 2 * p1[1] + 1) / 3,
            (p0[2] + 2 * p1[2] + 1) / 3,
        ],
    ];

    let mut indices = 0u32;
    for (i, px) in pixels.iter().enumerate() {
        let r = i32::from(px[0]);
        let g = i32::from(px[1]);
        let b = i32::from(px[2]);
        let mut best_idx = 0u32;
        let mut best_err = i32::MAX;
        for (idx, col) in palette.iter().enumerate() {
            let dr = r - col[0];
            let dg = g - col[1];
            let db = b - col[2];
            // Perceptual weighting (2, 4, 1) prioritizes green luminance fidelity.
            let err = 2 * dr * dr + 4 * dg * dg + db * db;
            if err < best_err {
                best_err = err;
                best_idx = idx as u32;
            }
        }
        indices |= best_idx << (i * 2);
    }
    out[4..8].copy_from_slice(&indices.to_le_bytes());
    out
}

/// Maps monotonic ramp stop `k in 0..=7` (`0 = a0`, `7 = a1`, `1..=6` interpolated) to BC4 index.
const BC4_RAMP_TO_IDX: [u64; 8] = [0, 2, 3, 4, 5, 6, 7, 1];

/// Encodes one 4×4 single-channel block as 8-byte BC4 (used by BC3 alpha and BC5 R/G).
fn encode_bc4_block(values: &[u8; 16]) -> [u8; 8] {
    let mut min_v = 255u8;
    let mut max_v = 0u8;
    for &v in values {
        if v < min_v {
            min_v = v;
        }
        if v > max_v {
            max_v = v;
        }
    }
    let mut out = [0u8; 8];
    out[0] = max_v;
    out[1] = min_v;
    if max_v == min_v {
        return out;
    }

    // O(1) ramp quantization for the 8-value linear ramp (`a0 > a1`):
    // `ramp[k] = ((7 - k) * a0 + k * a1 + 3) / 7 = a0 - (k * range + 3) / 7`.
    // Nearest ramp stop is `k = ((a0 - v) * 14 + range) / (2 * range)`, computed with one
    // 21-bit fixed-point reciprocal per block (exact for all `range in 1..=255`, since
    // `max_n * (denom - 1) = (15 * 255) * 509 = 1_946_925 < 2^21`).
    let a0 = u32::from(max_v);
    let range = u32::from(max_v - min_v);
    let denom = range * 2;
    let mul = ((1u32 << 21) + denom - 1) / denom;

    let mut bits = 0u64;
    for (i, &v) in values.iter().enumerate() {
        let d = a0 - u32::from(v);
        let k = (((d * 14 + range) * mul) >> 21) as usize;
        bits |= BC4_RAMP_TO_IDX[k & 7] << (i * 3);
    }
    let packed = bits.to_le_bytes();
    out[2..8].copy_from_slice(&packed[0..6]);
    out
}

#[inline]
fn gather_4x4_block(src: &[u8], w: usize, h: usize, bx: usize, by: usize) -> [[u8; 4]; 16] {
    let mut block = [[0u8; 4]; 16];
    if bx + 4 <= w && by + 4 <= h {
        for dy in 0..4 {
            let row_start = ((by + dy) * w + bx) * 4;
            let row = &src[row_start..row_start + 16];
            let dst = dy * 4;
            block[dst] = [row[0], row[1], row[2], row[3]];
            block[dst + 1] = [row[4], row[5], row[6], row[7]];
            block[dst + 2] = [row[8], row[9], row[10], row[11]];
            block[dst + 3] = [row[12], row[13], row[14], row[15]];
        }
        return block;
    }
    for dy in 0..4 {
        let y = (by + dy).min(h - 1);
        let row = y * w;
        for dx in 0..4 {
            let x = (bx + dx).min(w - 1);
            let base = (row + x) * 4;
            block[dy * 4 + dx] = [src[base], src[base + 1], src[base + 2], src[base + 3]];
        }
    }
    block
}

fn encode_mip_level_bc1(src: &[u8], w: usize, h: usize, dst: &mut Vec<u8>) {
    let bw = w.div_ceil(4);
    let bh = h.div_ceil(4);
    for by in 0..bh {
        for bx in 0..bw {
            let block = gather_4x4_block(src, w, h, bx * 4, by * 4);
            dst.extend_from_slice(&encode_bc1_block(&block));
        }
    }
}

fn encode_mip_level_bc3(src: &[u8], w: usize, h: usize, dst: &mut Vec<u8>) {
    let bw = w.div_ceil(4);
    let bh = h.div_ceil(4);
    for by in 0..bh {
        for bx in 0..bw {
            let block = gather_4x4_block(src, w, h, bx * 4, by * 4);
            let mut alphas = [0u8; 16];
            for i in 0..16 {
                alphas[i] = block[i][3];
            }
            dst.extend_from_slice(&encode_bc4_block(&alphas));
            dst.extend_from_slice(&encode_bc1_block(&block));
        }
    }
}

fn encode_mip_level_bc5(src: &[u8], w: usize, h: usize, dst: &mut Vec<u8>) {
    let bw = w.div_ceil(4);
    let bh = h.div_ceil(4);
    for by in 0..bh {
        for bx in 0..bw {
            let block = gather_4x4_block(src, w, h, bx * 4, by * 4);
            let mut rs = [0u8; 16];
            let mut gs = [0u8; 16];
            for i in 0..16 {
                rs[i] = block[i][0];
                gs[i] = block[i][1];
            }
            dst.extend_from_slice(&encode_bc4_block(&rs));
            dst.extend_from_slice(&encode_bc4_block(&gs));
        }
    }
}

/// Attempts to GPU-block-compress an `Rgba8UnormSrgb` mip-chain [`Image`] into
/// `Bc1RgbaUnormSrgb` (when opaque, 8× smaller) or `Bc3RgbaUnormSrgb` (when translucent, 4×
/// smaller). Returns the original image unchanged if dimensions aren't `>= 4` multiples of 4 or
/// the format isn't `Rgba8UnormSrgb`.
#[must_use]
pub fn compress_rgba8_mip_image_bcn(mut image: Image, has_alpha: bool) -> Image {
    let w0 = image.texture_descriptor.size.width;
    let h0 = image.texture_descriptor.size.height;
    let mips = image.texture_descriptor.mip_level_count.max(1);
    if image.texture_descriptor.format != TextureFormat::Rgba8UnormSrgb
        || w0 < 4
        || h0 < 4
        || !w0.is_multiple_of(4)
        || !h0.is_multiple_of(4)
    {
        return image;
    }
    let Some(src) = image.data.as_deref() else {
        return image;
    };

    let target_format = if has_alpha {
        TextureFormat::Bc3RgbaUnormSrgb
    } else {
        TextureFormat::Bc1RgbaUnormSrgb
    };
    let block_bytes = if has_alpha { 16usize } else { 8usize };

    let mut expected_src = 0usize;
    let mut expected_dst = 0usize;
    let mut w = w0 as usize;
    let mut h = h0 as usize;
    for _ in 0..mips {
        expected_src += w * h * 4;
        expected_dst += w.div_ceil(4) * h.div_ceil(4) * block_bytes;
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    if src.len() != expected_src {
        return image;
    }

    let mut dst = Vec::with_capacity(expected_dst);
    let mut offset = 0usize;
    w = w0 as usize;
    h = h0 as usize;
    for _ in 0..mips {
        let level_len = w * h * 4;
        let slice = &src[offset..offset + level_len];
        if has_alpha {
            encode_mip_level_bc3(slice, w, h, &mut dst);
        } else {
            encode_mip_level_bc1(slice, w, h, &mut dst);
        }
        offset += level_len;
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }

    image.texture_descriptor.format = target_format;
    image.data = Some(dst);
    image
}

/// Attempts to GPU-block-compress a linear `Rgba8Unorm` glTF ORM / metallic-roughness mip-chain
/// [`Image`] into `Bc1RgbaUnorm` (8× smaller on disk and in VRAM). Returns the original image
/// unchanged if dimensions aren't `>= 4` multiples of 4 or the format isn't `Rgba8Unorm`.
#[must_use]
pub fn compress_orm_mip_image_bc1(mut image: Image) -> Image {
    let w0 = image.texture_descriptor.size.width;
    let h0 = image.texture_descriptor.size.height;
    let mips = image.texture_descriptor.mip_level_count.max(1);
    if image.texture_descriptor.format != TextureFormat::Rgba8Unorm
        || w0 < 4
        || h0 < 4
        || !w0.is_multiple_of(4)
        || !h0.is_multiple_of(4)
    {
        return image;
    }
    let Some(src) = image.data.as_deref() else {
        return image;
    };

    let mut expected_src = 0usize;
    let mut expected_dst = 0usize;
    let mut w = w0 as usize;
    let mut h = h0 as usize;
    for _ in 0..mips {
        expected_src += w * h * 4;
        expected_dst += w.div_ceil(4) * h.div_ceil(4) * 8;
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    if src.len() != expected_src {
        return image;
    }

    let mut dst = Vec::with_capacity(expected_dst);
    let mut offset = 0usize;
    w = w0 as usize;
    h = h0 as usize;
    for _ in 0..mips {
        let level_len = w * h * 4;
        let slice = &src[offset..offset + level_len];
        encode_mip_level_bc1(slice, w, h, &mut dst);
        offset += level_len;
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }

    image.texture_descriptor.format = TextureFormat::Bc1RgbaUnorm;
    image.data = Some(dst);
    image
}

/// Attempts to GPU-block-compress a tangent-space linear `Rgba8Unorm` normal map [`Image`] into
/// 2-channel `Bc5RgUnorm` (4× smaller). Returns the original image unchanged if dimensions aren't
/// `>= 4` multiples of 4 or the format isn't `Rgba8Unorm`.
#[must_use]
pub fn compress_normal_mip_image_bc5(mut image: Image) -> Image {
    let w0 = image.texture_descriptor.size.width;
    let h0 = image.texture_descriptor.size.height;
    let mips = image.texture_descriptor.mip_level_count.max(1);
    if image.texture_descriptor.format != TextureFormat::Rgba8Unorm
        || w0 < 4
        || h0 < 4
        || !w0.is_multiple_of(4)
        || !h0.is_multiple_of(4)
    {
        return image;
    }
    let Some(src) = image.data.as_deref() else {
        return image;
    };

    let mut expected_src = 0usize;
    let mut expected_dst = 0usize;
    let mut w = w0 as usize;
    let mut h = h0 as usize;
    for _ in 0..mips {
        expected_src += w * h * 4;
        expected_dst += w.div_ceil(4) * h.div_ceil(4) * 16;
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    if src.len() != expected_src {
        return image;
    }

    let mut dst = Vec::with_capacity(expected_dst);
    let mut offset = 0usize;
    w = w0 as usize;
    h = h0 as usize;
    for _ in 0..mips {
        let level_len = w * h * 4;
        let slice = &src[offset..offset + level_len];
        encode_mip_level_bc5(slice, w, h, &mut dst);
        offset += level_len;
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }

    image.texture_descriptor.format = TextureFormat::Bc5RgUnorm;
    image.data = Some(dst);
    image
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::asset::RenderAssetUsages;
    use bevy::render::render_resource::{Extent3d, TextureDimension};

    #[test]
    fn bc1_and_bc3_compress_mip_chain_with_exact_byte_sizes() {
        let mut img = Image::new_fill(
            Extent3d {
                width: 8,
                height: 8,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            &[200, 120, 40, 255],
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::default(),
        );
        // 8x8 + 4x4 + 2x2 + 1x1 = (64 + 16 + 4 + 1) * 4 = 340 bytes
        img.texture_descriptor.mip_level_count = 4;
        img.data = Some(vec![180u8; (64 + 16 + 4 + 1) * 4]);

        let bc1 = compress_rgba8_mip_image_bcn(img.clone(), false);
        assert_eq!(
            bc1.texture_descriptor.format,
            TextureFormat::Bc1RgbaUnormSrgb
        );
        // (4 + 1 + 1 + 1) blocks * 8 bytes = 56 bytes
        assert_eq!(bc1.data.as_ref().unwrap().len(), 56);

        let bc3 = compress_rgba8_mip_image_bcn(img, true);
        assert_eq!(
            bc3.texture_descriptor.format,
            TextureFormat::Bc3RgbaUnormSrgb
        );
        // (4 + 1 + 1 + 1) blocks * 16 bytes = 112 bytes
        assert_eq!(bc3.data.as_ref().unwrap().len(), 112);
    }

    #[test]
    fn bc5_compress_normal_mip_chain_with_exact_byte_size() {
        let mut img = Image::new_fill(
            Extent3d {
                width: 8,
                height: 8,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            &[128, 128, 255, 255],
            TextureFormat::Rgba8Unorm,
            RenderAssetUsages::default(),
        );
        img.texture_descriptor.mip_level_count = 2;
        img.data = Some(vec![128u8; (64 + 16) * 4]);

        let bc5 = compress_normal_mip_image_bc5(img);
        assert_eq!(bc5.texture_descriptor.format, TextureFormat::Bc5RgUnorm);
        // (4 + 1) blocks * 16 bytes = 80 bytes
        assert_eq!(bc5.data.as_ref().unwrap().len(), 80);
    }

    #[test]
    fn bc1_compress_orm_mip_chain_with_exact_byte_size() {
        let mut img = Image::new_fill(
            Extent3d {
                width: 8,
                height: 8,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            &[255, 180, 0, 255],
            TextureFormat::Rgba8Unorm,
            RenderAssetUsages::default(),
        );
        img.texture_descriptor.mip_level_count = 2;
        img.data = Some(vec![200u8; (64 + 16) * 4]);

        let bc1 = compress_orm_mip_image_bc1(img);
        assert_eq!(bc1.texture_descriptor.format, TextureFormat::Bc1RgbaUnorm);
        // (4 + 1) blocks * 8 bytes = 40 bytes
        assert_eq!(bc1.data.as_ref().unwrap().len(), 40);
    }

    #[test]
    fn bc4_o1_quantizer_achieves_optimal_error_across_all_ranges() {
        for range in 0u16..=255 {
            let a1 = 255u16.saturating_sub(range) / 2;
            let a0 = a1 + range;
            let a0_i = i32::from(a0 as u8);
            let a1_i = i32::from(a1 as u8);
            let palette = [
                a0_i,
                a1_i,
                (6 * a0_i + a1_i + 3) / 7,
                (5 * a0_i + 2 * a1_i + 3) / 7,
                (4 * a0_i + 3 * a1_i + 3) / 7,
                (3 * a0_i + 4 * a1_i + 3) / 7,
                (2 * a0_i + 5 * a1_i + 3) / 7,
                (a0_i + 6 * a1_i + 3) / 7,
            ];

            // Test every value in `a1..=a0` in 14-sample batches anchored by `(a0, a1)`.
            let mut v = a1;
            while v <= a0 {
                let mut block = [a0 as u8; 16];
                block[0] = a0 as u8;
                block[1] = a1 as u8;
                let mut filled = 2usize;
                while filled < 16 && v <= a0 {
                    block[filled] = v as u8;
                    filled += 1;
                    v += 1;
                }
                let encoded = encode_bc4_block(&block);
                assert_eq!(encoded[0], a0 as u8);
                assert_eq!(encoded[1], a1 as u8);
                let mut packed = [0u8; 8];
                packed[0..6].copy_from_slice(&encoded[2..8]);
                let bits = u64::from_le_bytes(packed);
                for (i, &sample) in block.iter().enumerate() {
                    let idx = ((bits >> (i * 3)) & 7) as usize;
                    let decoded = if a0 == a1 { a0_i } else { palette[idx] };
                    let got_err = (i32::from(sample) - decoded).abs();
                    let min_err = if a0 == a1 {
                        0
                    } else {
                        palette
                            .iter()
                            .map(|&p| (i32::from(sample) - p).abs())
                            .min()
                            .unwrap()
                    };
                    assert_eq!(
                        got_err, min_err,
                        "range={range} a1={a1} a0={a0} sample={sample} idx={idx}"
                    );
                }
            }
        }
    }

    #[test]
    fn gather_4x4_block_matches_for_interior_and_edge_blocks() {
        let w = 6usize;
        let h = 5usize;
        let mut src = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                src.extend_from_slice(&[x as u8, y as u8, (x + y) as u8, 255]);
            }
        }
        // Interior fast path: (0, 0) fits within 6x5.
        let interior = gather_4x4_block(&src, w, h, 0, 0);
        for dy in 0..4 {
            for dx in 0..4 {
                assert_eq!(
                    interior[dy * 4 + dx],
                    [dx as u8, dy as u8, (dx + dy) as u8, 255]
                );
            }
        }
        // Edge clamped path: (4, 4) clamps to x=5, y=4.
        let edge = gather_4x4_block(&src, w, h, 4, 4);
        for dy in 0..4 {
            for dx in 0..4 {
                let x = (4 + dx).min(w - 1) as u8;
                let y = (4 + dy).min(h - 1) as u8;
                assert_eq!(edge[dy * 4 + dx], [x, y, x + y, 255]);
            }
        }
    }
}
