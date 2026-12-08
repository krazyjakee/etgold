//! PBR texture upload, disk-cache hydration, and streamable sidecar registration.

use bevy::asset::RenderAssetUsages;
use bevy::prelude::*;
use image::RgbaImage;

use super::super::{TextureCache, image_vram_bytes};
use super::sidecar::ResolvedSidecar;
use crate::render::bsp_loader::ImageSink;
use crate::render::image_quality::{
    CACHED_TEX_FLAG_COMPRESSED_DDS, CACHED_TEX_FLAG_COSMETIC_SIDECAR, CompressedDdsImage,
    NormalMipLengths, PendingStreamRegistration, SidecarMapKind, StreamReloadSource,
    StreamedMipTail, TextureDiskCacheKey, TextureLoadFlags, build_downsampled_normal_mip_image,
    build_downsampled_orm_mip_image, build_downsampled_r8_mip_image,
    compress_normal_mip_image_bc5, compress_orm_mip_image_bc1, load_cached_texture,
    max_dim_cap_skips, streaming_base_mip_skip, texture_disk_cache_path,
};

pub(super) struct UploadedPbr {
    pub(super) handle: Handle<Image>,
    pub(super) vram_bytes: u64,
    pub(super) stream_reg: Option<PendingStreamRegistration>,
    pub(super) normal_lengths: Option<NormalMipLengths>,
}

pub(super) struct DiskLoadedPbr {
    pub(super) handle: Handle<Image>,
    pub(super) vram_bytes: u64,
    pub(super) stream_reg: Option<PendingStreamRegistration>,
    pub(super) raw_flags: u32,
}

impl TextureCache {
    pub(super) fn load_pbr_from_disk_cache<S: ImageSink + ?Sized>(
        &mut self,
        images: &mut S,
        cache_key: &TextureDiskCacheKey,
        base_key: &str,
        suffix: &'static str,
        kind: SidecarMapKind,
    ) -> Option<DiskLoadedPbr> {
        let cache_dir = self.disk_cache_dir.as_deref()?;
        let cached = load_cached_texture(cache_dir, cache_key)?;
        let raw_flags = cached.flags;
        let base_skip = cached.mip_skip;
        let full_w = cached.full_width;
        let full_h = cached.full_height;
        let w = cached.width;
        let h = cached.height;
        let mips = cached.mip_level_count;
        let fmt = cached.format;
        let compressed_dds = cached.compressed_dds();
        let is_cosmetic = cached.is_cosmetic_sidecar();
        let sampler = self.quality.sampler_descriptor(false, mips > 1);
        let image = cached.into_bevy_image(sampler);
        let vram_bytes = if base_skip > 0 && self.streaming_enabled {
            0
        } else {
            image_vram_bytes(&image)
        };
        let handle = images.add_image(image);
        let stream_reg = (base_skip > 0 && self.streaming_enabled).then(|| {
            let tail = StreamedMipTail::from_disk_cache(
                w,
                h,
                mips,
                fmt,
                base_skip,
                texture_disk_cache_path(cache_dir, cache_key),
                cache_key.digest_128(),
            );
            PendingStreamRegistration {
                handle: handle.clone(),
                vfs_path: format!("{base_key}{suffix}"),
                normalized_key: base_key.to_owned(),
                full_width: full_w,
                full_height: full_h,
                format: fmt,
                clamped: false,
                flags: TextureLoadFlags::default(),
                mip_filter: self.mip_filter,
                compressed_dds,
                current_mip_skip: base_skip,
                base_mip_skip: base_skip,
                demoted_tail: Some(tail),
                reload_source: Some(self.resolve_sidecar_reload_source_only(
                    base_key,
                    suffix,
                    kind,
                    is_cosmetic,
                )),
            }
        });
        if let Some(ref reg) = stream_reg {
            self.pending_stream_entries.push(reg.clone());
        }
        Some(DiskLoadedPbr {
            handle,
            vram_bytes,
            stream_reg,
            raw_flags,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn upload_compressed_pbr_dds<S: ImageSink + ?Sized>(
        &mut self,
        images: &mut S,
        dds: &CompressedDdsImage,
        base_key: &str,
        vfs_path: &str,
        reload: StreamReloadSource,
        cache_key: Option<&TextureDiskCacheKey>,
        extra_cache_flags: u32,
    ) -> Option<UploadedPbr> {
        let flags = TextureLoadFlags::default();
        let picmip = flags.picmip_levels(&self.quality);
        let (full_w, full_h, full_mips, _) = dds.slice_from_mip(picmip)?;
        let base_skip = if self.streaming_enabled && full_mips > 1 {
            streaming_base_mip_skip(full_w, full_h, self.streaming_base_dim.max(256))
        } else {
            0
        };
        let total_skip = picmip.saturating_add(base_skip);
        let has_mips = dds.mip_level_count.saturating_sub(total_skip) > 1;
        let sampler = self.quality.sampler_descriptor(false, has_mips);
        let image = dds.to_bevy_image(total_skip, sampler, RenderAssetUsages::RENDER_WORLD)?;
        let fmt = image.texture_descriptor.format;
        let disk_tail = self.persist_image_to_disk_cache(
            cache_key,
            &image,
            full_w,
            full_h,
            base_skip,
            CACHED_TEX_FLAG_COMPRESSED_DDS | extra_cache_flags,
        );
        let tail = self.build_mip_tail(&image, base_skip, disk_tail);
        let vram_bytes = if base_skip > 0 {
            0
        } else {
            image_vram_bytes(&image)
        };
        let handle = images.add_image(image);
        let stream_reg = (base_skip > 0).then(|| PendingStreamRegistration {
            handle: handle.clone(),
            vfs_path: vfs_path.to_owned(),
            normalized_key: base_key.to_owned(),
            full_width: full_w,
            full_height: full_h,
            format: fmt,
            clamped: false,
            flags,
            mip_filter: self.mip_filter,
            compressed_dds: true,
            current_mip_skip: base_skip,
            base_mip_skip: base_skip,
            demoted_tail: tail,
            reload_source: Some(reload),
        });
        if let Some(ref reg) = stream_reg {
            self.pending_stream_entries.push(reg.clone());
        }
        Some(UploadedPbr {
            handle,
            vram_bytes,
            stream_reg,
            normal_lengths: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn upload_streamable_pbr_rgba<S: ImageSink + ?Sized>(
        &mut self,
        images: &mut S,
        rgba: RgbaImage,
        kind: SidecarMapKind,
        base_key: &str,
        vfs_path: &str,
        reload: StreamReloadSource,
        normal_lengths: Option<&NormalMipLengths>,
        cache_key: Option<&TextureDiskCacheKey>,
        extra_cache_flags: u32,
    ) -> UploadedPbr {
        let rgba = self.picmip(rgba);
        let (full_w, full_h, _) = max_dim_cap_skips(rgba.width(), rgba.height());
        let base_skip = if self.streaming_enabled {
            streaming_base_mip_skip(full_w, full_h, self.streaming_base_dim.max(256))
        } else {
            0
        };
        let (img, out_lengths) = match kind {
            SidecarMapKind::Normal => {
                let (img, lengths) =
                    build_downsampled_normal_mip_image(&rgba, self.mip_filter, base_skip);
                let img = if self.supports_bc_compression {
                    compress_normal_mip_image_bc5(img)
                } else {
                    img
                };
                (img, lengths)
            }
            SidecarMapKind::Orm => {
                let img = build_downsampled_orm_mip_image(
                    &rgba,
                    self.mip_filter,
                    base_skip,
                    normal_lengths,
                );
                let img = if self.supports_bc_compression {
                    compress_orm_mip_image_bc1(img)
                } else {
                    img
                };
                (img, None)
            }
            SidecarMapKind::SingleChannelR8 => {
                (build_downsampled_r8_mip_image(&rgba, base_skip), None)
            }
        };
        let image = self.finish_image(img, false);
        let fmt = image.texture_descriptor.format;
        let disk_tail = self.persist_image_to_disk_cache(
            cache_key,
            &image,
            full_w,
            full_h,
            base_skip,
            extra_cache_flags,
        );
        let tail = self.build_mip_tail(&image, base_skip, disk_tail);
        let vram_bytes = if base_skip > 0 {
            0
        } else {
            image_vram_bytes(&image)
        };
        let handle = images.add_image(image);
        let stream_reg = (base_skip > 0).then(|| PendingStreamRegistration {
            handle: handle.clone(),
            vfs_path: vfs_path.to_owned(),
            normalized_key: base_key.to_owned(),
            full_width: full_w,
            full_height: full_h,
            format: fmt,
            clamped: false,
            flags: TextureLoadFlags::default(),
            mip_filter: self.mip_filter,
            compressed_dds: false,
            current_mip_skip: base_skip,
            base_mip_skip: base_skip,
            demoted_tail: tail,
            reload_source: Some(reload),
        });
        if let Some(ref reg) = stream_reg {
            self.pending_stream_entries.push(reg.clone());
        }
        UploadedPbr {
            handle,
            vram_bytes,
            stream_reg,
            normal_lengths: out_lengths,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn upload_resolved_sidecar<S: ImageSink + ?Sized>(
        &mut self,
        images: &mut S,
        sidecar: ResolvedSidecar,
        kind: SidecarMapKind,
        base_key: &str,
        vfs_path: &str,
        normal_lengths: Option<&NormalMipLengths>,
        cache_key: Option<&TextureDiskCacheKey>,
        extra_cache_flags: u32,
    ) -> Option<UploadedPbr> {
        let flags = CACHED_TEX_FLAG_COSMETIC_SIDECAR | extra_cache_flags;
        match sidecar {
            ResolvedSidecar::CompressedDds { dds, reload } => self.upload_compressed_pbr_dds(
                images, &dds, base_key, vfs_path, reload, cache_key, flags,
            ),
            ResolvedSidecar::DecodedRgba { rgba, reload } => Some(self.upload_streamable_pbr_rgba(
                images,
                rgba,
                kind,
                base_key,
                vfs_path,
                reload,
                normal_lengths,
                cache_key,
                flags,
            )),
        }
    }
}
