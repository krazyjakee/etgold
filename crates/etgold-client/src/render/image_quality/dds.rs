//! GPU block-compressed (BC1/BC3/BC5/BC7) `.dds` pass-through and mip-chain slicing (#18).

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageSampler, ImageSamplerDescriptor};
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};

use super::*;

/// Block size in bytes for supported GPU block-compressed texture formats (`None` for uncompressed).
#[must_use]
pub const fn bc_block_bytes(format: TextureFormat) -> Option<usize> {
    match format {
        TextureFormat::Bc1RgbaUnorm | TextureFormat::Bc1RgbaUnormSrgb => Some(8),
        TextureFormat::Bc3RgbaUnorm
        | TextureFormat::Bc3RgbaUnormSrgb
        | TextureFormat::Bc5RgUnorm
        | TextureFormat::Bc7RgbaUnorm
        | TextureFormat::Bc7RgbaUnormSrgb => Some(16),
        _ => None,
    }
}

/// Parsed GPU-compressed 2D `.dds` texture (BC7, BC3/DXT5, BC1/DXT1, BC5) ready to upload without
/// re-expanding to RGBA8 (~4× lower VRAM footprint, #18).
#[derive(Debug, Clone)]
pub struct CompressedDdsImage {
    /// Width of mip level 0.
    pub width: u32,
    /// Height of mip level 0.
    pub height: u32,
    /// Number of mip levels contained in [`Self::data`].
    pub mip_level_count: u32,
    /// GPU block-compressed format.
    pub format: TextureFormat,
    /// Compressed block size in bytes (`8` for BC1, `16` for BC3/BC5/BC7).
    pub block_bytes: usize,
    /// Conservative alpha-presence hint (`false` for BC5 normal/two-channel maps).
    pub has_alpha: bool,
    /// Contiguous GPU mip chain `0..mip_level_count`.
    pub data: Vec<u8>,
}

fn bc_mip_level_bytes(w: u32, h: u32, block_bytes: usize) -> Option<usize> {
    let bw = (w.max(1).div_ceil(4)) as usize;
    let bh = (h.max(1).div_ceil(4)) as usize;
    bw.checked_mul(bh)?.checked_mul(block_bytes)
}

impl CompressedDdsImage {
    /// Slices mip levels `skip_levels..mip_level_count` without decompressing, clamping
    /// `skip_levels` so the resulting base level stays block-aligned (`w % 4 == 0 && h % 4 == 0`).
    #[must_use]
    pub fn slice_from_mip(&self, skip_levels: u32) -> Option<(u32, u32, u32, Vec<u8>)> {
        let mut offset = 0usize;
        let mut w = self.width;
        let mut h = self.height;
        let mut skipped = 0u32;
        let max_skip = skip_levels.min(self.mip_level_count.saturating_sub(1));
        while skipped < max_skip {
            let nw = (w / 2).max(1);
            let nh = (h / 2).max(1);
            if !nw.is_multiple_of(4) || !nh.is_multiple_of(4) {
                break;
            }
            let level_bytes = bc_mip_level_bytes(w, h, self.block_bytes)?;
            offset = offset.checked_add(level_bytes)?;
            w = nw;
            h = nh;
            skipped += 1;
        }
        if offset > self.data.len() {
            return None;
        }
        let remaining_mips = self.mip_level_count.saturating_sub(skipped).max(1);
        Some((w, h, remaining_mips, self.data[offset..].to_vec()))
    }

    /// Converts this compressed DDS texture (starting at `skip_levels`) into a Bevy [`Image`].
    #[must_use]
    pub fn to_bevy_image(
        &self,
        skip_levels: u32,
        sampler: ImageSamplerDescriptor,
        asset_usage: RenderAssetUsages,
    ) -> Option<Image> {
        let (w, h, mip_count, sliced) = self.slice_from_mip(skip_levels)?;
        let mut image = Image::new_uninit(
            Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            self.format,
            asset_usage,
        );
        image.texture_descriptor.mip_level_count = mip_count;
        image.sampler = ImageSampler::Descriptor(sampler);
        image.data = Some(sliced);
        Some(image)
    }
}

/// Safely parses a GPU block-compressed `.dds` buffer (BC7 / BC3 / BC1 / BC5, DX10 or legacy
/// FourCC) without panicking or OOMing on untrusted assets (#18). Returns `None` for unsupported,
/// uncompressed, non-2D, non-4px-aligned, or truncated inputs so callers fall back to RGBA8 decode.
#[must_use]
pub fn parse_compressed_dds(
    bytes: &[u8],
    srgb_color: bool,
    max_dim: u32,
) -> Option<CompressedDdsImage> {
    if bytes.len() < 128 || &bytes[0..4] != b"DDS " {
        return None;
    }
    let header_size = u32::from_le_bytes(bytes[4..8].try_into().ok()?);
    if header_size != 124 {
        return None;
    }
    let height = u32::from_le_bytes(bytes[12..16].try_into().ok()?);
    let width = u32::from_le_bytes(bytes[16..20].try_into().ok()?);
    let mip_raw = u32::from_le_bytes(bytes[28..32].try_into().ok()?);
    let pf_flags = u32::from_le_bytes(bytes[80..84].try_into().ok()?);
    let fourcc = &bytes[84..88];
    let caps2 = u32::from_le_bytes(bytes[112..116].try_into().ok()?);
    // Reject cubemaps / volume textures.
    const DDSCAPS2_CUBEMAP: u32 = 0x200;
    const DDSCAPS2_VOLUME: u32 = 0x200000;
    if (caps2 & (DDSCAPS2_CUBEMAP | DDSCAPS2_VOLUME)) != 0 {
        return None;
    }
    // `DDPF_FOURCC = 0x4`.
    if (pf_flags & 0x4) == 0 {
        return None;
    }
    if width == 0
        || height == 0
        || width > max_dim
        || height > max_dim
        || !width.is_multiple_of(4)
        || !height.is_multiple_of(4)
    {
        return None;
    }

    let (format, block_bytes, has_alpha, data_offset): (TextureFormat, usize, bool, usize) =
        if fourcc == b"DX10" {
            if bytes.len() < 148 {
                return None;
            }
            let dxgi_format = u32::from_le_bytes(bytes[128..132].try_into().ok()?);
            let resource_dim = u32::from_le_bytes(bytes[132..136].try_into().ok()?);
            let array_size = u32::from_le_bytes(bytes[140..144].try_into().ok()?);
            // `D3D10_RESOURCE_DIMENSION_TEXTURE2D == 3`.
            if resource_dim != 3 || array_size != 1 {
                return None;
            }
            match dxgi_format {
                // DXGI_FORMAT_BC7_UNORM (98) / DXGI_FORMAT_BC7_UNORM_SRGB (99)
                98 | 99 => (
                    if srgb_color {
                        TextureFormat::Bc7RgbaUnormSrgb
                    } else {
                        TextureFormat::Bc7RgbaUnorm
                    },
                    16,
                    true,
                    148,
                ),
                // DXGI_FORMAT_BC1_UNORM (71) / DXGI_FORMAT_BC1_UNORM_SRGB (72)
                71 | 72 => (
                    if srgb_color {
                        TextureFormat::Bc1RgbaUnormSrgb
                    } else {
                        TextureFormat::Bc1RgbaUnorm
                    },
                    8,
                    true,
                    148,
                ),
                // DXGI_FORMAT_BC3_UNORM (77) / DXGI_FORMAT_BC3_UNORM_SRGB (78)
                77 | 78 => (
                    if srgb_color {
                        TextureFormat::Bc3RgbaUnormSrgb
                    } else {
                        TextureFormat::Bc3RgbaUnorm
                    },
                    16,
                    true,
                    148,
                ),
                // DXGI_FORMAT_BC5_UNORM (83)
                83 => (TextureFormat::Bc5RgUnorm, 16, false, 148),
                _ => return None,
            }
        } else {
            match fourcc {
                b"DXT1" => (
                    if srgb_color {
                        TextureFormat::Bc1RgbaUnormSrgb
                    } else {
                        TextureFormat::Bc1RgbaUnorm
                    },
                    8,
                    true,
                    128,
                ),
                b"DXT5" => (
                    if srgb_color {
                        TextureFormat::Bc3RgbaUnormSrgb
                    } else {
                        TextureFormat::Bc3RgbaUnorm
                    },
                    16,
                    true,
                    128,
                ),
                b"ATI2" | b"BC5U" => (TextureFormat::Bc5RgUnorm, 16, false, 128),
                _ => return None,
            }
        };

    let max_mips = mip_level_count(width, height);
    let mip_count = mip_raw.max(1).min(max_mips);
    let mut total_bytes = 0usize;
    let mut w = width;
    let mut h = height;
    for _ in 0..mip_count {
        let level_bytes = bc_mip_level_bytes(w, h, block_bytes)?;
        total_bytes = total_bytes.checked_add(level_bytes)?;
        if total_bytes > MAX_COMPRESSED_DDS_BYTES {
            return None;
        }
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }

    let end = data_offset.checked_add(total_bytes)?;
    if bytes.len() < end {
        return None;
    }

    Some(CompressedDdsImage {
        width,
        height,
        mip_level_count: mip_count,
        format,
        block_bytes,
        has_alpha,
        data: bytes[data_offset..end].to_vec(),
    })
}

/// Slices mip levels `skip_levels..levels` out of an already-built uncompressed mip chain buffer.
#[must_use]
pub fn slice_uncompressed_mip_chain(
    full_width: u32,
    full_height: u32,
    bpp: usize,
    full_data: &[u8],
    skip_levels: u32,
) -> Option<(u32, u32, u32, Vec<u8>)> {
    if full_width == 0 || full_height == 0 || bpp == 0 {
        return None;
    }
    let total_mips = mip_level_count(full_width, full_height);
    let clamped_skip = skip_levels.min(total_mips.saturating_sub(1));
    let mut offset = 0usize;
    let mut w = full_width;
    let mut h = full_height;
    for _ in 0..clamped_skip {
        let level_bytes = (w as usize).checked_mul(h as usize)?.checked_mul(bpp)?;
        offset = offset.checked_add(level_bytes)?;
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    if offset > full_data.len() {
        return None;
    }
    let remaining_mips = total_mips.saturating_sub(clamped_skip).max(1);
    Some((w, h, remaining_mips, full_data[offset..].to_vec()))
}
