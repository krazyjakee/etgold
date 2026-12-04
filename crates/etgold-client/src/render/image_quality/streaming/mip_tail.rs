//! Compact reduced base-mip tails, reload sources, and pending registrations for HD streaming.

use std::path::PathBuf;
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};

use crate::render::image_quality::{MipFilterMode, TextureLoadFlags, load_cached_texture_at_path};
use crate::render::visual_lab::assets::CosmeticSidecarPacks;

/// World-space bounding sphere and BSP PVS clusters of a surface group referencing a streamed HD
/// texture.
#[derive(Debug, Clone)]
pub struct StreamSurfaceBound {
    /// Bounding sphere center in Bevy world space.
    pub center: Vec3,
    /// Bounding sphere radius in Bevy/Quake units.
    pub radius: f32,
    /// Sorted unique BSP PVS clusters touching this surface group (empty = always visible).
    pub clusters: Vec<i32>,
}

/// Backing storage for a compact reduced base-mip tail used for fast demotion.
#[derive(Debug, Clone)]
pub enum StreamedMipTailData {
    /// Single flat shared byte buffer (`Arc<[u8]>`), avoiding `Arc<Vec<u8>>` double-indirection
    /// and spare capacity while sharing one allocation across cache and streaming entries.
    Shared(Arc<[u8]>),
    /// Pre-built `.etx` file already persisted in the on-disk texture cache: zero extra RAM copy
    /// at map load; demotion reads the verified mip chain directly from disk.
    DiskCached { path: PathBuf, key_digest: [u8; 16] },
}

/// Compact reduced base-mip tail retained (within `STREAMING_COLD_TAIL_BUDGET_BYTES`, or backed
/// by an on-disk `.etx` cache file) so demoting a texture back down to its distant base mip needs
/// zero VFS decoding or mip generation.
#[derive(Debug, Clone)]
pub struct StreamedMipTail {
    /// Width of the reduced base mip level.
    pub width: u32,
    /// Height of the reduced base mip level.
    pub height: u32,
    /// Number of mip levels in [`Self::data`].
    pub mip_level_count: u32,
    /// GPU texture format.
    pub format: TextureFormat,
    /// Top mip levels skipped relative to full resolution.
    pub mip_skip: u32,
    /// Shared byte slice or on-disk `.etx` reference.
    pub data: StreamedMipTailData,
}

impl StreamedMipTail {
    /// Wraps an already-shared flat byte slice (`Arc<[u8]>`) without cloning its bytes.
    #[must_use]
    pub const fn from_shared_bytes(
        width: u32,
        height: u32,
        mip_level_count: u32,
        format: TextureFormat,
        mip_skip: u32,
        data: Arc<[u8]>,
    ) -> Self {
        Self {
            width,
            height,
            mip_level_count,
            format,
            mip_skip,
            data: StreamedMipTailData::Shared(data),
        }
    }

    /// Creates a zero-RAM-copy tail backed by an already-persisted `.etx` cache file.
    #[must_use]
    pub const fn from_disk_cache(
        width: u32,
        height: u32,
        mip_level_count: u32,
        format: TextureFormat,
        mip_skip: u32,
        path: PathBuf,
        key_digest: [u8; 16],
    ) -> Self {
        Self {
            width,
            height,
            mip_level_count,
            format,
            mip_skip,
            data: StreamedMipTailData::DiskCached { path, key_digest },
        }
    }

    /// Resident CPU RAM bytes retained by this tail (`0` for [`StreamedMipTailData::DiskCached`]).
    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        match &self.data {
            StreamedMipTailData::Shared(bytes) => bytes.len(),
            StreamedMipTailData::DiskCached { .. } => 0,
        }
    }

    /// Returns the shared byte slice when this tail is RAM-backed (`None` when disk-cached).
    #[must_use]
    pub fn shared_bytes(&self) -> Option<&Arc<[u8]>> {
        match &self.data {
            StreamedMipTailData::Shared(bytes) => Some(bytes),
            StreamedMipTailData::DiskCached { .. } => None,
        }
    }

    /// Builds a GPU-only Bevy [`Image`] from this reduced mip tail (returns `None` when a
    /// disk-cached `.etx` file was removed or corrupted externally so callers fall back to VFS).
    #[must_use]
    pub fn to_bevy_image(&self, sampler: ImageSamplerDescriptor) -> Option<Image> {
        let bytes = match &self.data {
            StreamedMipTailData::Shared(shared) => shared.to_vec(),
            StreamedMipTailData::DiskCached { path, key_digest } => {
                let cached = load_cached_texture_at_path(path, *key_digest)?;
                if cached.width != self.width
                    || cached.height != self.height
                    || cached.mip_level_count != self.mip_level_count
                    || cached.format != self.format
                {
                    return None;
                }
                cached.data
            }
        };
        let mut image = Image::new_uninit(
            Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            self.format,
            RenderAssetUsages::RENDER_WORLD,
        );
        image.texture_descriptor.mip_level_count = self.mip_level_count;
        image.sampler = ImageSampler::Descriptor(sampler);
        image.data = Some(bytes);
        Some(image)
    }
}

/// Channel / mip-generation semantics for a streamed PBR sidecar map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidecarMapKind {
    /// Tangent-space linear normal map (`Rgba8Unorm` renormalized mips or BC5/BC7 `.dds`).
    Normal,
    /// Linear glTF ORM / metallic-roughness map (`Rgba8Unorm` or BC7/BC3/BC1 `.dds`).
    Orm,
    /// Single-channel linear height or occlusion map (`R8Unorm` or BC `.dds`).
    SingleChannelR8,
}

/// Reload source for promoting a streamed PBR sidecar map when it is not a standard VFS sRGB
/// diffuse texture.
#[derive(Debug, Clone)]
pub enum StreamReloadSource {
    /// VFS linear PBR override (`<base>_n` or `<base>_r`).
    VfsPbr {
        vfs_path: String,
        kind: SidecarMapKind,
    },
    /// Loose cosmetic PBR sidecar file on disk (`<homepath>/etgold_pbr/...`).
    SidecarFile { path: PathBuf, kind: SidecarMapKind },
    /// Cosmetic PBR sidecar packaged inside indexed `.pk3` packs.
    SidecarPack {
        packs: Arc<CosmeticSidecarPacks>,
        base_key: String,
        suffix: &'static str,
        kind: SidecarMapKind,
    },
}

/// Deferred registration emitted during off-thread map texture decoding and adopted into
/// [`super::TextureStreamingState`] when the map commits on the main thread.
#[derive(Debug, Clone)]
pub struct PendingStreamRegistration {
    /// Image asset handle shared with world/model materials.
    pub handle: Handle<Image>,
    /// Original VFS texture path for on-demand mip-0 promotion.
    pub vfs_path: String,
    /// Normalized shader/texture stem used to bind spatial world surface bounds.
    pub normalized_key: String,
    /// Full (post-`r_picmip`) width at mip 0.
    pub full_width: u32,
    /// Full (post-`r_picmip`) height at mip 0.
    pub full_height: u32,
    /// GPU texture format (`Rgba8UnormSrgb`, `Bc7RgbaUnormSrgb`, ...).
    pub format: TextureFormat,
    /// Address mode (`ClampToEdge` vs `Repeat`).
    pub clamped: bool,
    /// Per-shader `nopicmip` / `nomipmaps` flags.
    pub flags: TextureLoadFlags,
    /// Mipmap filter used when decoding mip 0 on demand.
    pub mip_filter: MipFilterMode,
    /// `true` when the VFS source is a GPU block-compressed `.dds`.
    pub compressed_dds: bool,
    /// Initial mip skip currently uploaded on the GPU.
    pub current_mip_skip: u32,
    /// Target distant base mip skip.
    pub base_mip_skip: u32,
    /// Optional reduced base-mip backup for instant demotion.
    pub demoted_tail: Option<StreamedMipTail>,
    /// Optional non-diffuse reload source for streamed PBR sidecar maps.
    pub reload_source: Option<StreamReloadSource>,
}
