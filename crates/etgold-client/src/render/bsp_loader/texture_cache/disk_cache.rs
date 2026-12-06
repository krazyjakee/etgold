//! Persistent `.etx` processed-texture disk-cache helpers and streamed cold-tail builder.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use bevy::prelude::*;
use etgold_vfs::Vfs;

use super::{TextureCache, vfs_content_signature};
use crate::render::image_quality::{
    STREAMING_COLD_TAIL_BUDGET_BYTES, StreamedMipTail, TextureDiskCacheKey,
    save_cached_texture_slice, schedule_texture_cache_prune,
};

impl TextureCache {
    /// Explicitly configures (or disables with `None`) the persistent on-disk processed-texture
    /// cache directory (`<fs_homepath>/cache/textures`).
    pub fn set_disk_cache_dir(&mut self, dir: Option<std::path::PathBuf>) {
        if let Some(ref cache_dir) = dir {
            schedule_texture_cache_prune(cache_dir.clone());
        }
        self.disk_cache_dir = dir;
        self.disk_cache_override = true;
    }

    /// Active persistent on-disk processed-texture cache directory, if configured.
    #[must_use]
    pub fn disk_cache_dir(&self) -> Option<&std::path::Path> {
        self.disk_cache_dir.as_deref()
    }

    /// Stable VFS content signature (`self.vfs_sig` when synced, else computed from `vfs`).
    #[must_use]
    pub(crate) fn effective_vfs_sig(&self, vfs: &Vfs) -> u64 {
        if self.vfs_sig != 0 {
            self.vfs_sig
        } else {
            vfs_content_signature(vfs)
        }
    }

    /// Deterministic 64-bit hash of discovered cosmetic PBR `.pk3` sidecar packs (`0` when none).
    #[must_use]
    pub(crate) fn sidecar_packs_hash(&self) -> u64 {
        if self.sidecar_packs_sig.is_empty() {
            return 0;
        }
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.sidecar_packs_sig.hash(&mut hasher);
        hasher.finish() | 1
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn persist_image_to_disk_cache(
        &self,
        key: Option<&TextureDiskCacheKey>,
        image: &Image,
        full_width: u32,
        full_height: u32,
        mip_skip: u32,
        flags: u32,
    ) -> Option<(std::path::PathBuf, [u8; 16])> {
        let cache_dir = self.disk_cache_dir.as_deref()?;
        let key = key?;
        let data = image.data.as_deref()?;
        match save_cached_texture_slice(
            cache_dir,
            key,
            image.texture_descriptor.format,
            image.texture_descriptor.size.width,
            image.texture_descriptor.size.height,
            image.texture_descriptor.mip_level_count,
            full_width,
            full_height,
            mip_skip,
            flags,
            data,
        ) {
            Ok(path) => Some((path, key.digest_128())),
            Err(err) => {
                tracing::debug!(
                    texture = %key.entry_path,
                    %err,
                    "failed to persist processed texture disk cache"
                );
                None
            }
        }
    }

    /// Creates a streamed demotion tail: zero-RAM-copy [`StreamedMipTail::from_disk_cache`] when
    /// `disk_tail` was persisted, else a single flat shared `Arc<[u8]>` within
    /// [`STREAMING_COLD_TAIL_BUDGET_BYTES`].
    pub(super) fn build_mip_tail(
        &mut self,
        image: &Image,
        base_skip: u32,
        disk_tail: Option<(std::path::PathBuf, [u8; 16])>,
    ) -> Option<StreamedMipTail> {
        if base_skip == 0 {
            return None;
        }
        let w = image.texture_descriptor.size.width;
        let h = image.texture_descriptor.size.height;
        let mips = image.texture_descriptor.mip_level_count;
        let fmt = image.texture_descriptor.format;
        if let Some((path, key_digest)) = disk_tail {
            return Some(StreamedMipTail::from_disk_cache(
                w, h, mips, fmt, base_skip, path, key_digest,
            ));
        }
        let data = image.data.as_deref()?;
        if self.cold_tail_bytes.saturating_add(data.len()) <= STREAMING_COLD_TAIL_BUDGET_BYTES {
            self.cold_tail_bytes = self.cold_tail_bytes.saturating_add(data.len());
            Some(StreamedMipTail::from_shared_bytes(
                w,
                h,
                mips,
                fmt,
                base_skip,
                Arc::from(data),
            ))
        } else {
            None
        }
    }
}
