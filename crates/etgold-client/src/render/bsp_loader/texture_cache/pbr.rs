//! Visual Lab PBR maps of [`TextureCache`]: drop-in / cosmetic sidecar (`_n`, `_r`, `_m`, `_orm`,
//! `_ao`, `_h`; #14, #202) or procedural multi-scale normal, ORM and POM height maps (#15, #193),
//! with BC5/BC7 `.dds` pass-through, lockstep HD sidecar streaming, Toksvig roughness folding,
//! persistent disk caching, and `r_textureVramBudgetMb` VRAM accounting (#112, #120).

use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use etgold_shader::{MaterialClass, normalize_shader_name};
use etgold_vfs::Vfs;
use image::RgbaImage;
use sha2::{Digest, Sha256};

use super::{CachedImage, CachedOptionalImage, CachedRoughness, TextureCache, image_vram_bytes};
use crate::render::bsp_loader::{ImageSink, create_missing_texture_image, decode_rgba};
use crate::render::image_quality::{
    CACHED_TEX_FLAG_COMPRESSED_DDS, CACHED_TEX_FLAG_COSMETIC_SIDECAR,
    CACHED_TEX_FLAG_HAS_AUTHORED_METALLIC, CACHED_TEX_FLAG_ORM_OCCLUSION, CachedTextureKind,
    CompressedDdsImage, MAX_TEXTURE_DIM, NormalMipLengths, PendingStreamRegistration,
    SidecarMapKind, StreamReloadSource, StreamedMipTail, TextureDiskCacheKey, TextureLoadFlags,
    build_downsampled_normal_mip_image, build_downsampled_orm_mip_image,
    build_downsampled_r8_mip_image, disk_cache_entry_exists, hash_file_metadata_sig,
    hash_pbr_params, load_cached_texture, max_dim_cap_skips, parse_compressed_dds,
    streaming_base_mip_skip, texture_disk_cache_path,
};
use crate::render::material::{
    MultiscaleLuma, Q3EnhancedMaterial, compose_metallic_roughness_sidecars,
};
use crate::render::visual_lab::assets::{
    CosmeticSidecarPacks, resolve_cosmetic_sidecar_with_packs,
};

/// Maximum raw file size (bytes) accepted for a loose cosmetic PBR sidecar texture (`64 MiB`).
const MAX_SIDECAR_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Supported loose cosmetic PBR sidecar extensions in precedence order (matching `sidecar.rs`).
const SIDECAR_IMAGE_EXTS: [&str; 4] = ["png", "tga", "jpg", "dds"];

fn is_safe_sidecar_base(base_key: &str) -> bool {
    !base_key.is_empty()
        && !base_key.starts_with('/')
        && !base_key.contains("..")
        && !base_key.contains(':')
}

struct UploadedPbr {
    handle: Handle<Image>,
    vram_bytes: u64,
    stream_reg: Option<PendingStreamRegistration>,
    normal_lengths: Option<NormalMipLengths>,
}

struct DiskLoadedPbr {
    handle: Handle<Image>,
    vram_bytes: u64,
    stream_reg: Option<PendingStreamRegistration>,
    raw_flags: u32,
}

enum ResolvedSidecar {
    CompressedDds {
        dds: CompressedDdsImage,
        reload: StreamReloadSource,
    },
    DecodedRgba {
        rgba: RgbaImage,
        reload: StreamReloadSource,
    },
}

impl TextureCache {
    /// Configures Visual Lab PBR generation & local cosmetic sidecar options for the next map load.
    ///
    /// When `sidecar_root` is `<homepath>/etgold_pbr`, also discovers optional cosmetic PBR `.pk3`
    /// packs under `<homepath>/etgold-packs/{etgold-pbr,etgold-hd}/installed/` strictly outside
    /// `etgold_vfs::Vfs` (`#14`). Loose files under `sidecar_root` always take precedence.
    pub fn configure_visual_lab(
        &mut self,
        multiscale_normals: bool,
        sidecar_root: Option<std::path::PathBuf>,
    ) {
        let next_sig = sidecar_root
            .as_deref()
            .map(CosmeticSidecarPacks::discover_signature_from_sidecar_root)
            .unwrap_or_default();
        let packs_changed = next_sig != self.sidecar_packs_sig;
        // Avoid 24–28 failed `stat()` syscalls per texture when `<homepath>/etgold_pbr` doesn't
        // exist on disk (`.pk3` sidecar packs are still discovered relative to `sidecar_root`).
        let existing_sidecar_root = sidecar_root.as_ref().filter(|p| p.is_dir()).cloned();

        if self.multiscale_normals != multiscale_normals
            || self.sidecar_root != existing_sidecar_root
            || packs_changed
        {
            self.normals.clear();
            self.roughness.clear();
            self.heights.clear();
            self.occlusions.clear();
            self.fixed_pbr_vram_bytes = 0;
            self.last_normal_lengths = None;
            self.multiscale_normals = multiscale_normals;
            self.sidecar_packs = if next_sig.is_empty() {
                None
            } else {
                sidecar_root
                    .as_deref()
                    .and_then(CosmeticSidecarPacks::from_sidecar_root)
            };
            self.sidecar_packs_sig = next_sig;
            self.sidecar_root = existing_sidecar_root;
        }
        self.sidecar_hits = 0;
    }

    /// Maximum procedural PBR map dimension (`_n` / `_orm` / `_h`) under the active VRAM budget
    /// tier (`256px` on tight `<= 256 MiB` budgets, `512px` otherwise, #120).
    #[must_use]
    pub const fn procedural_pbr_max_dim(&self) -> u32 {
        if self.streaming_base_dim != 0 && self.streaming_base_dim <= 256 {
            256
        } else {
            512
        }
    }

    fn pbr_source_checksum(&self, vfs: Option<&Vfs>, base_key: &str, suffixes: &[&str]) -> u64 {
        let vfs_sig = match vfs {
            Some(v) => self.effective_vfs_sig(v),
            None => self.vfs_sig,
        };
        let mut hasher = Sha256::new();
        hasher.update(b"ETGPBRSRC1");
        hasher.update(vfs_sig.to_le_bytes());
        hasher.update(self.sidecar_packs_hash().to_le_bytes());
        if let Some(root) = self.sidecar_root.as_deref()
            && is_safe_sidecar_base(base_key)
        {
            for &suffix in suffixes {
                for ext in SIDECAR_IMAGE_EXTS {
                    let full = root.join(format!("{base_key}{suffix}.{ext}"));
                    let sig = hash_file_metadata_sig(&full);
                    if sig != 0 {
                        hasher.update(suffix.as_bytes());
                        hasher.update(ext.as_bytes());
                        hasher.update(sig.to_le_bytes());
                        break;
                    }
                }
            }
        }
        let digest = hasher.finalize();
        u64::from_le_bytes([
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
        ]) | 1
    }

    fn pbr_stream_base_dim(&self) -> u32 {
        if self.streaming_enabled {
            self.streaming_base_dim.max(256)
        } else {
            0
        }
    }

    fn normal_disk_cache_key(
        &self,
        vfs: Option<&Vfs>,
        base_key: &str,
        material_class: MaterialClass,
    ) -> TextureDiskCacheKey {
        TextureDiskCacheKey {
            source_checksum: self.pbr_source_checksum(vfs, base_key, &["_n"]),
            entry_path: base_key.to_owned(),
            kind: CachedTextureKind::Normal,
            picmip: TextureLoadFlags::default().picmip_levels(&self.quality),
            mip_filter: self.mip_filter,
            mipmaps: true,
            clamped: false,
            base_dim: self.pbr_stream_base_dim(),
            target_skip: 0,
            supports_bc: self.supports_bc_compression,
            pbr_params_hash: hash_pbr_params(
                material_class as u8,
                0,
                0,
                self.multiscale_normals,
                self.procedural_pbr_max_dim(),
                self.streaming_enabled,
            ),
        }
    }

    fn roughness_disk_cache_key(
        &self,
        vfs: Option<&Vfs>,
        base_key: &str,
        base_roughness: f32,
        metallic: f32,
        material_class: MaterialClass,
    ) -> TextureDiskCacheKey {
        let r_q = (base_roughness.clamp(0.0, 1.0) * 100.0).round() as u8;
        let m_q = (metallic.clamp(0.0, 1.0) * 100.0).round() as u8;
        TextureDiskCacheKey {
            source_checksum: self.pbr_source_checksum(vfs, base_key, &["_orm", "_r", "_m"]),
            entry_path: base_key.to_owned(),
            kind: CachedTextureKind::Orm,
            picmip: TextureLoadFlags::default().picmip_levels(&self.quality),
            mip_filter: self.mip_filter,
            mipmaps: true,
            clamped: false,
            base_dim: self.pbr_stream_base_dim(),
            target_skip: 0,
            supports_bc: self.supports_bc_compression,
            pbr_params_hash: hash_pbr_params(
                material_class as u8,
                r_q,
                m_q,
                self.multiscale_normals,
                self.procedural_pbr_max_dim(),
                self.streaming_enabled,
            ),
        }
    }

    fn height_disk_cache_key(&self, vfs: Option<&Vfs>, base_key: &str) -> TextureDiskCacheKey {
        TextureDiskCacheKey {
            source_checksum: self.pbr_source_checksum(vfs, base_key, &["_h"]),
            entry_path: base_key.to_owned(),
            kind: CachedTextureKind::Height,
            picmip: TextureLoadFlags::default().picmip_levels(&self.quality),
            mip_filter: self.mip_filter,
            mipmaps: true,
            clamped: false,
            base_dim: self.pbr_stream_base_dim(),
            target_skip: 0,
            supports_bc: self.supports_bc_compression,
            pbr_params_hash: hash_pbr_params(
                0,
                0,
                0,
                self.multiscale_normals,
                self.procedural_pbr_max_dim(),
                self.streaming_enabled,
            ),
        }
    }

    fn occlusion_disk_cache_key(&self, base_key: &str) -> TextureDiskCacheKey {
        TextureDiskCacheKey {
            source_checksum: self.pbr_source_checksum(None, base_key, &["_ao", "_orm"]),
            entry_path: base_key.to_owned(),
            kind: CachedTextureKind::Occlusion,
            picmip: TextureLoadFlags::default().picmip_levels(&self.quality),
            mip_filter: self.mip_filter,
            mipmaps: true,
            clamped: false,
            base_dim: self.pbr_stream_base_dim(),
            target_skip: 0,
            supports_bc: self.supports_bc_compression,
            pbr_params_hash: hash_pbr_params(0, 0, 0, false, 0, self.streaming_enabled),
        }
    }

    fn resolve_sidecar_reload_source_only(
        &self,
        base_key: &str,
        suffix: &'static str,
        kind: SidecarMapKind,
        is_cosmetic_sidecar: bool,
    ) -> StreamReloadSource {
        if let Some(root) = self.sidecar_root.as_deref()
            && is_safe_sidecar_base(base_key)
        {
            for ext in SIDECAR_IMAGE_EXTS {
                let full = root.join(format!("{base_key}{suffix}.{ext}"));
                if full.is_file() {
                    return StreamReloadSource::SidecarFile { path: full, kind };
                }
            }
        }
        if is_cosmetic_sidecar && let Some(packs) = self.sidecar_packs.as_ref() {
            return StreamReloadSource::SidecarPack {
                packs: Arc::clone(packs),
                base_key: base_key.to_owned(),
                suffix,
                kind,
            };
        }
        StreamReloadSource::VfsPbr {
            vfs_path: format!("{base_key}{suffix}"),
            kind,
        }
    }

    fn load_pbr_from_disk_cache<S: ImageSink + ?Sized>(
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

    fn resolve_sidecar(&self, base_key: &str, suffix: &str) -> Option<RgbaImage> {
        if self.sidecar_root.is_none() && self.sidecar_packs.is_none() {
            return None;
        }
        resolve_cosmetic_sidecar_with_packs(
            self.sidecar_root.as_deref(),
            self.sidecar_packs.as_deref(),
            base_key,
            suffix,
        )
    }

    /// Resolves a cosmetic PBR sidecar along with its reload source for HD streaming, passing
    /// GPU block-compressed `.dds` (BC5/BC7/BC3/BC1) directly when supported (#120).
    fn resolve_sidecar_with_source(
        &self,
        base_key: &str,
        suffix: &'static str,
        kind: SidecarMapKind,
    ) -> Option<ResolvedSidecar> {
        if self.sidecar_root.is_none() && self.sidecar_packs.is_none() {
            return None;
        }
        if let Some(root) = self.sidecar_root.as_deref()
            && is_safe_sidecar_base(base_key)
        {
            for ext in SIDECAR_IMAGE_EXTS {
                let rel = format!("{base_key}{suffix}.{ext}");
                let full = root.join(&rel);
                let Ok(meta) = std::fs::metadata(&full) else {
                    continue;
                };
                if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_SIDECAR_FILE_BYTES {
                    continue;
                }
                let Ok(bytes) = std::fs::read(&full) else {
                    continue;
                };
                if ext == "dds"
                    && self.supports_bc_compression
                    && let Some(dds) = parse_compressed_dds(&bytes, false, MAX_TEXTURE_DIM)
                    && !(kind == SidecarMapKind::Orm && dds.format == TextureFormat::Bc5RgUnorm)
                {
                    return Some(ResolvedSidecar::CompressedDds {
                        dds,
                        reload: StreamReloadSource::SidecarFile { path: full, kind },
                    });
                }
                if let Some(rgba) = decode_rgba(&bytes, &rel) {
                    return Some(ResolvedSidecar::DecodedRgba {
                        rgba,
                        reload: StreamReloadSource::SidecarFile { path: full, kind },
                    });
                }
            }
        }
        if let Some(packs) = self.sidecar_packs.as_ref()
            && let Some(rgba) = packs.resolve(base_key, suffix)
        {
            return Some(ResolvedSidecar::DecodedRgba {
                rgba,
                reload: StreamReloadSource::SidecarPack {
                    packs: Arc::clone(packs),
                    base_key: base_key.to_owned(),
                    suffix,
                    kind,
                },
            });
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn upload_compressed_pbr_dds<S: ImageSink + ?Sized>(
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
    fn upload_streamable_pbr_rgba<S: ImageSink + ?Sized>(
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
                build_downsampled_normal_mip_image(&rgba, self.mip_filter, base_skip)
            }
            SidecarMapKind::Orm => (
                build_downsampled_orm_mip_image(&rgba, self.mip_filter, base_skip, normal_lengths),
                None,
            ),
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
    fn upload_resolved_sidecar<S: ImageSink + ?Sized>(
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

    /// Sets whether POM is effectively enabled (`#193`): only then do POM-eligible materials get
    /// a height map at build time. With POM off, eligible materials are remembered instead and
    /// their height maps are generated lazily if POM is switched on later.
    pub fn set_pom_heights(&mut self, enabled: bool) {
        self.pom_heights = enabled;
    }

    /// Whether POM-eligible materials currently get height maps at build time (`#193`).
    #[must_use]
    pub const fn pom_heights(&self) -> bool {
        self.pom_heights
    }

    /// Remembers a POM-eligible material built without a height map (`#193`).
    pub fn note_pom_height_source(&mut self, material: AssetId<Q3EnhancedMaterial>, path: &str) {
        self.pom_height_sources.push((material, path.to_owned()));
    }

    /// Number of POM-eligible materials still waiting for a lazily generated height map.
    #[must_use]
    pub fn pending_pom_heights(&self) -> usize {
        self.pom_height_sources.len()
    }

    /// Lazily generates (or loads the cached / `_h` sidecar) height maps of up to `budget`
    /// pending POM-eligible materials (`#193`) and attaches them, so switching `r_expPom` on
    /// mid-map does not need a reload. Enables build-time heights for later materials. Returns
    /// how many materials received a height map.
    pub fn generate_pending_pom_heights(
        &mut self,
        vfs: &Vfs,
        images: &mut Assets<Image>,
        materials: &mut Assets<Q3EnhancedMaterial>,
        budget: usize,
    ) -> usize {
        self.pom_heights = true;
        let mut attached = 0;
        let mut spent = 0;
        while spent < budget {
            let Some((id, path)) = self.pom_height_sources.pop() else {
                break;
            };
            // Released (previous map, replaced remap) or already given a height map.
            if materials
                .get(id)
                .is_none_or(|m| m.extension.height_texture.is_some())
            {
                continue;
            }
            spent += 1;
            let Some(height) = self.load_or_generate_height(vfs, images, &path, None) else {
                continue;
            };
            if let Some(mut mat) = materials.get_mut(id) {
                mat.extension.height_texture = Some(height);
                attached += 1;
            }
        }
        attached
    }

    /// Count of cosmetic PBR sidecar textures resolved on the most recently loaded map (`#202`).
    #[must_use]
    pub const fn sidecar_hits(&self) -> usize {
        self.sidecar_hits
    }

    /// Decodes the picmipped source image procedural PBR maps of `texture_path` derive from
    /// (decoded once and shared by the normal, roughness and height maps, #211).
    pub fn decode_pbr_source(&mut self, vfs: &Vfs, texture_path: &str) -> Option<RgbaImage> {
        let raw = self.decode_vfs(vfs, texture_path)?;
        Some(self.picmip(raw))
    }

    /// Luminance pyramid of [`Self::decode_pbr_source`], capped to
    /// [`Self::procedural_pbr_max_dim`].
    pub(crate) fn decode_pbr_pyramid(
        &mut self,
        vfs: &Vfs,
        texture_path: &str,
    ) -> Option<MultiscaleLuma> {
        let src = self.decode_pbr_source(vfs, texture_path)?;
        Some(MultiscaleLuma::from_diffuse_capped(
            &src,
            self.procedural_pbr_max_dim(),
        ))
    }

    /// `true` when a normal / roughness (or, with `want_height`, height) map of
    /// `texture_path` still has to be loaded or generated.
    #[must_use]
    pub fn pbr_maps_missing(
        &self,
        texture_path: &str,
        base_roughness: f32,
        metallic: f32,
        material_class: MaterialClass,
        want_height: bool,
    ) -> bool {
        let base_key = normalize_shader_name(texture_path);
        let want_rough = Self::needs_procedural_orm(base_roughness, metallic)
            || self.sidecar_root.is_some()
            || self.sidecar_packs.is_some();
        let disk_dir = (self.vfs_sig != 0)
            .then_some(self.disk_cache_dir.as_deref())
            .flatten();

        let has_normal = self.normals.contains_key(&base_key)
            || disk_dir.is_some_and(|dir| {
                let key = self.normal_disk_cache_key(None, &base_key, material_class);
                disk_cache_entry_exists(dir, &key)
            });
        let has_rough = !want_rough
            || self.roughness.contains_key(&roughness_key(
                base_key.clone(),
                base_roughness,
                metallic,
                material_class,
            ))
            || disk_dir.is_some_and(|dir| {
                let key = self.roughness_disk_cache_key(
                    None,
                    &base_key,
                    base_roughness,
                    metallic,
                    material_class,
                );
                disk_cache_entry_exists(dir, &key)
            });
        let has_height = !want_height
            || self.heights.contains_key(&base_key)
            || disk_dir.is_some_and(|dir| {
                let key = self.height_disk_cache_key(None, &base_key);
                disk_cache_entry_exists(dir, &key)
            });
        !has_normal || !has_rough || !has_height
    }

    /// Matte dielectrics (`metallic <= 0.01 && base_roughness >= 0.55`) get no perceptible gain
    /// from a procedural ORM map — Bevy's scalar `perceptual_roughness` / `metallic` avoids
    /// allocating an extra uncompressed texture per wall surface.
    #[inline]
    fn needs_procedural_orm(base_roughness: f32, metallic: f32) -> bool {
        metallic > 0.01 || base_roughness < 0.55
    }

    /// Load a drop-in normal map override (`<base>_n.{tga,png,jpg,dds}`) from VFS, or generate
    /// and cache a procedural multi-scale normal map scaled by [`MaterialClass::normal_strength`]
    /// (#15) from `pyramid` (decoded from `texture_path` when `None`).
    ///
    /// When `want_height` is `false` (POM off or non-POM surface), skips generating, uploading,
    /// and caching the procedural height map (#362).
    pub(crate) fn load_or_generate_normal<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        pyramid: Option<&MultiscaleLuma>,
        material_class: MaterialClass,
        want_height: bool,
    ) -> Option<Handle<Image>> {
        let base_key = normalize_shader_name(texture_path);
        let generation = self.generation;
        if let Some(cached) = self.normals.get_mut(&base_key) {
            cached.generation = generation;
            let handle = cached.handle.clone();
            let reg = self
                .streaming_enabled
                .then(|| cached.stream_reg.clone())
                .flatten();
            if let Some(reg) = reg {
                self.pending_stream_entries.push(reg);
            }
            return Some(handle);
        }

        let normal_cache_key = self
            .disk_cache_dir
            .as_ref()
            .map(|_| self.normal_disk_cache_key(Some(vfs), &base_key, material_class));
        if let Some(ref key) = normal_cache_key
            && let Some(loaded) =
                self.load_pbr_from_disk_cache(images, key, &base_key, "_n", SidecarMapKind::Normal)
        {
            if (loaded.raw_flags & CACHED_TEX_FLAG_COSMETIC_SIDECAR) != 0 {
                self.sidecar_hits += 1;
            }
            self.last_normal_lengths = None;
            self.fixed_pbr_vram_bytes = self.fixed_pbr_vram_bytes.saturating_add(loaded.vram_bytes);
            self.normals.insert(
                base_key,
                CachedImage {
                    handle: loaded.handle.clone(),
                    generation,
                    vram_bytes: loaded.vram_bytes,
                    stream_reg: loaded.stream_reg,
                },
            );
            return Some(loaded.handle);
        }

        // Prefer local Visual Lab cosmetic PBR sidecar (`<homepath>/etgold_pbr/<path>_n.*` or
        // cosmetic PBR `.pk3` packs, #202, #14), then VFS drop-in override `<path>_n.<ext>`,
        // then class-tuned multi-scale procedural.
        let override_base = format!("{base_key}_n");
        let vfs_or_sidecar = if let Some(sidecar_n) =
            self.resolve_sidecar_with_source(&base_key, "_n", SidecarMapKind::Normal)
        {
            self.sidecar_hits += 1;
            Some(self.upload_resolved_sidecar(
                images,
                sidecar_n,
                SidecarMapKind::Normal,
                &base_key,
                &override_base,
                None,
                normal_cache_key.as_ref(),
                0,
            )?)
        } else if let Some((resolved, bytes)) = self.read_vfs_bytes_cached(vfs, &override_base) {
            if self.supports_bc_compression
                && resolved.to_ascii_lowercase().ends_with(".dds")
                && let Some(dds) = parse_compressed_dds(&bytes, false, MAX_TEXTURE_DIM)
                && let Some(up) = self.upload_compressed_pbr_dds(
                    images,
                    &dds,
                    &base_key,
                    &override_base,
                    StreamReloadSource::VfsPbr {
                        vfs_path: override_base.clone(),
                        kind: SidecarMapKind::Normal,
                    },
                    normal_cache_key.as_ref(),
                    0,
                )
            {
                Some(up)
            } else {
                self.decode_read_vfs_bytes(vfs, &override_base, &resolved, &bytes)
                    .map(|override_rgba| {
                        self.upload_streamable_pbr_rgba(
                            images,
                            override_rgba,
                            SidecarMapKind::Normal,
                            &base_key,
                            &override_base,
                            StreamReloadSource::VfsPbr {
                                vfs_path: override_base.clone(),
                                kind: SidecarMapKind::Normal,
                            },
                            None,
                            normal_cache_key.as_ref(),
                            0,
                        )
                    })
            }
        } else {
            None
        };
        let uploaded = if let Some(up) = vfs_or_sidecar {
            up
        } else {
            let max_dim = self.procedural_pbr_max_dim();
            let owned_pyramid;
            let pyramid = match pyramid {
                Some(p) if p.max_side() <= max_dim => p,
                Some(p) => {
                    owned_pyramid = p.downscaled_to(max_dim);
                    &owned_pyramid
                }
                None => {
                    owned_pyramid = self.decode_pbr_pyramid(vfs, texture_path)?;
                    &owned_pyramid
                }
            };
            if self.multiscale_normals && want_height && !self.heights.contains_key(&base_key) {
                let height_cache_key = self
                    .disk_cache_dir
                    .as_ref()
                    .map(|_| self.height_disk_cache_key(Some(vfs), &base_key));
                let (h_handle, h_vram, h_reg) = if let Some(ref h_key) = height_cache_key
                    && let Some(loaded) = self.load_pbr_from_disk_cache(
                        images,
                        h_key,
                        &base_key,
                        "_h",
                        SidecarMapKind::SingleChannelR8,
                    ) {
                    if (loaded.raw_flags & CACHED_TEX_FLAG_COSMETIC_SIDECAR) != 0 {
                        self.sidecar_hits += 1;
                    }
                    (loaded.handle, loaded.vram_bytes, loaded.stream_reg)
                } else if let Some(sidecar_h) = self.resolve_sidecar_with_source(
                    &base_key,
                    "_h",
                    SidecarMapKind::SingleChannelR8,
                ) && let Some(up) = self.upload_resolved_sidecar(
                    images,
                    sidecar_h,
                    SidecarMapKind::SingleChannelR8,
                    &base_key,
                    &format!("{base_key}_h"),
                    None,
                    height_cache_key.as_ref(),
                    0,
                ) {
                    self.sidecar_hits += 1;
                    (up.handle, up.vram_bytes, up.stream_reg)
                } else {
                    let height_img = self.with_mips(pyramid.height_map());
                    let hw = height_img.texture_descriptor.size.width;
                    let hh = height_img.texture_descriptor.size.height;
                    let _ = self.persist_image_to_disk_cache(
                        height_cache_key.as_ref(),
                        &height_img,
                        hw,
                        hh,
                        0,
                        0,
                    );
                    let vram = image_vram_bytes(&height_img);
                    (images.add_image(height_img), vram, None)
                };
                self.fixed_pbr_vram_bytes = self.fixed_pbr_vram_bytes.saturating_add(h_vram);
                self.heights.insert(
                    base_key.clone(),
                    CachedImage {
                        handle: h_handle,
                        generation,
                        vram_bytes: h_vram,
                        stream_reg: h_reg,
                    },
                );
            }
            let (w, h, raw) = pyramid.normal_rgba(material_class.normal_strength());
            let (img, lengths) = self.make_normal_image_with_lengths(w, h, raw);
            let nw = img.texture_descriptor.size.width;
            let nh = img.texture_descriptor.size.height;
            let _ = self.persist_image_to_disk_cache(normal_cache_key.as_ref(), &img, nw, nh, 0, 0);
            let vram_bytes = image_vram_bytes(&img);
            UploadedPbr {
                handle: images.add_image(img),
                vram_bytes,
                stream_reg: None,
                normal_lengths: lengths,
            }
        };

        self.last_normal_lengths = uploaded.normal_lengths.map(|l| (base_key.clone(), l));
        self.fixed_pbr_vram_bytes = self
            .fixed_pbr_vram_bytes
            .saturating_add(uploaded.vram_bytes);
        self.normals.insert(
            base_key,
            CachedImage {
                handle: uploaded.handle.clone(),
                generation,
                vram_bytes: uploaded.vram_bytes,
                stream_reg: uploaded.stream_reg,
            },
        );
        Some(uploaded.handle)
    }

    /// Loads an optional cosmetic height map (`_h` sidecar `#202`/`#14`, or multi-scale height
    /// `#193` from `pyramid`, decoded from `texture_path` when `None`) as a 1-channel `R8Unorm`
    /// texture (#362).
    pub(crate) fn load_or_generate_height<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        pyramid: Option<&MultiscaleLuma>,
    ) -> Option<Handle<Image>> {
        let base_key = normalize_shader_name(texture_path);
        let generation = self.generation;
        if let Some(cached) = self.heights.get_mut(&base_key) {
            cached.generation = generation;
            let handle = cached.handle.clone();
            let reg = self
                .streaming_enabled
                .then(|| cached.stream_reg.clone())
                .flatten();
            if let Some(reg) = reg {
                self.pending_stream_entries.push(reg);
            }
            return Some(handle);
        }

        let height_cache_key = self
            .disk_cache_dir
            .as_ref()
            .map(|_| self.height_disk_cache_key(Some(vfs), &base_key));
        if let Some(ref key) = height_cache_key
            && let Some(loaded) = self.load_pbr_from_disk_cache(
                images,
                key,
                &base_key,
                "_h",
                SidecarMapKind::SingleChannelR8,
            )
        {
            if (loaded.raw_flags & CACHED_TEX_FLAG_COSMETIC_SIDECAR) != 0 {
                self.sidecar_hits += 1;
            }
            self.fixed_pbr_vram_bytes = self.fixed_pbr_vram_bytes.saturating_add(loaded.vram_bytes);
            self.heights.insert(
                base_key,
                CachedImage {
                    handle: loaded.handle.clone(),
                    generation,
                    vram_bytes: loaded.vram_bytes,
                    stream_reg: loaded.stream_reg,
                },
            );
            return Some(loaded.handle);
        }

        if let Some(sidecar_h) =
            self.resolve_sidecar_with_source(&base_key, "_h", SidecarMapKind::SingleChannelR8)
            && let Some(up) = self.upload_resolved_sidecar(
                images,
                sidecar_h,
                SidecarMapKind::SingleChannelR8,
                &base_key,
                &format!("{base_key}_h"),
                None,
                height_cache_key.as_ref(),
                0,
            )
        {
            self.sidecar_hits += 1;
            self.fixed_pbr_vram_bytes = self.fixed_pbr_vram_bytes.saturating_add(up.vram_bytes);
            self.heights.insert(
                base_key,
                CachedImage {
                    handle: up.handle.clone(),
                    generation,
                    vram_bytes: up.vram_bytes,
                    stream_reg: up.stream_reg,
                },
            );
            return Some(up.handle);
        }
        let max_dim = self.procedural_pbr_max_dim();
        let owned_pyramid;
        let pyramid = match pyramid {
            Some(p) if p.max_side() <= max_dim => p,
            Some(p) => {
                owned_pyramid = p.downscaled_to(max_dim);
                &owned_pyramid
            }
            None => {
                owned_pyramid = self.decode_pbr_pyramid(vfs, texture_path)?;
                &owned_pyramid
            }
        };
        let height_img = self.with_mips(pyramid.height_map());
        let hw = height_img.texture_descriptor.size.width;
        let hh = height_img.texture_descriptor.size.height;
        let _ =
            self.persist_image_to_disk_cache(height_cache_key.as_ref(), &height_img, hw, hh, 0, 0);
        let vram_bytes = image_vram_bytes(&height_img);
        let handle = images.add_image(height_img);
        self.fixed_pbr_vram_bytes = self.fixed_pbr_vram_bytes.saturating_add(vram_bytes);
        self.heights.insert(
            base_key,
            CachedImage {
                handle: handle.clone(),
                generation,
                vram_bytes,
                stream_reg: None,
            },
        );
        Some(handle)
    }

    /// Class-aware metallic-roughness loader returning `(handle, has_authored_metallic)` (#14,
    /// #15), with procedural channels derived from `pyramid` (decoded from `texture_path` when
    /// `None`) using [`MaterialClass::roughness_range`] and local contrast/edge variance.
    ///
    /// Independently resolves cosmetic `_orm` (packed `R = AO`, `G = Roughness`, `B = Metallic`),
    /// `_r` (roughness), and `_m` (metallic) sidecars (plus VFS `<base>_r` overrides), falling
    /// back to procedural roughness or metallic for whichever channel is not overridden. When
    /// `_orm` is present, its `R` channel also populates the indirect occlusion cache unless an
    /// explicit `_ao` sidecar overrides it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn load_or_generate_roughness<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        pyramid: Option<&MultiscaleLuma>,
        base_roughness: f32,
        metallic: f32,
        material_class: MaterialClass,
    ) -> Option<(Handle<Image>, bool)> {
        let base_key = normalize_shader_name(texture_path);
        let cache_key = roughness_key(base_key.clone(), base_roughness, metallic, material_class);
        let generation = self.generation;
        if let Some(cached) = self.roughness.get_mut(&cache_key) {
            cached.generation = generation;
            let handle = cached.handle.clone();
            let has_m = cached.has_authored_metallic;
            let reg = self
                .streaming_enabled
                .then(|| cached.stream_reg.clone())
                .flatten();
            if let Some(reg) = reg {
                self.pending_stream_entries.push(reg);
            }
            return Some((handle, has_m));
        }

        let normal_lengths = self
            .last_normal_lengths
            .take_if(|(key, _)| key == &base_key)
            .map(|(_, lengths)| lengths);

        let orm_cache_key = self.disk_cache_dir.as_ref().map(|_| {
            self.roughness_disk_cache_key(
                Some(vfs),
                &base_key,
                base_roughness,
                metallic,
                material_class,
            )
        });
        if let Some(ref key) = orm_cache_key
            && let Some(loaded) =
                self.load_pbr_from_disk_cache(images, key, &base_key, "_orm", SidecarMapKind::Orm)
        {
            if (loaded.raw_flags & CACHED_TEX_FLAG_COSMETIC_SIDECAR) != 0 {
                self.sidecar_hits += 1;
            }
            let has_authored_metallic =
                (loaded.raw_flags & CACHED_TEX_FLAG_HAS_AUTHORED_METALLIC) != 0;
            if (loaded.raw_flags & CACHED_TEX_FLAG_ORM_OCCLUSION) != 0 {
                self.populate_orm_occlusion(images, &base_key, &loaded.handle, generation);
            }
            self.fixed_pbr_vram_bytes = self.fixed_pbr_vram_bytes.saturating_add(loaded.vram_bytes);
            self.roughness.insert(
                cache_key,
                CachedRoughness {
                    handle: loaded.handle.clone(),
                    has_authored_metallic,
                    generation,
                    vram_bytes: loaded.vram_bytes,
                    stream_reg: loaded.stream_reg,
                },
            );
            return Some((loaded.handle, has_authored_metallic));
        }

        let sidecar_orm = self.resolve_sidecar_with_source(&base_key, "_orm", SidecarMapKind::Orm);
        let sidecar_r = self.resolve_sidecar(&base_key, "_r");
        let sidecar_m = self.resolve_sidecar(&base_key, "_m");
        if sidecar_orm.is_some() {
            self.sidecar_hits += 1;
        }
        if sidecar_r.is_some() {
            self.sidecar_hits += 1;
        }
        if sidecar_m.is_some() {
            self.sidecar_hits += 1;
        }
        let has_authored_metallic = sidecar_m.is_some() || sidecar_orm.is_some();

        let (handle, vram_bytes, stream_reg) = match (sidecar_orm, sidecar_r, sidecar_m) {
            (Some(orm_res), None, None) => {
                // Pure `_orm` sidecar: pass BC7/BC3/BC1 `.dds` straight through or stream
                // uncompressed maps in lockstep with diffuse (#112, #120).
                let up = self.upload_resolved_sidecar(
                    images,
                    orm_res,
                    SidecarMapKind::Orm,
                    &base_key,
                    &format!("{base_key}_orm"),
                    normal_lengths.as_ref(),
                    orm_cache_key.as_ref(),
                    CACHED_TEX_FLAG_HAS_AUTHORED_METALLIC | CACHED_TEX_FLAG_ORM_OCCLUSION,
                )?;
                self.populate_orm_occlusion(images, &base_key, &up.handle, generation);
                (up.handle, up.vram_bytes, up.stream_reg)
            }
            (None, None, None) => {
                let override_base = format!("{base_key}_r");
                let vfs_override = if let Some((resolved, bytes)) =
                    self.read_vfs_bytes_cached(vfs, &override_base)
                {
                    if self.supports_bc_compression
                        && resolved.to_ascii_lowercase().ends_with(".dds")
                        && let Some(dds) = parse_compressed_dds(&bytes, false, MAX_TEXTURE_DIM)
                        && dds.format != TextureFormat::Bc5RgUnorm
                        && let Some(up) = self.upload_compressed_pbr_dds(
                            images,
                            &dds,
                            &base_key,
                            &override_base,
                            StreamReloadSource::VfsPbr {
                                vfs_path: override_base.clone(),
                                kind: SidecarMapKind::Orm,
                            },
                            orm_cache_key.as_ref(),
                            0,
                        )
                    {
                        Some((up.handle, up.vram_bytes, up.stream_reg))
                    } else {
                        self.decode_read_vfs_bytes(vfs, &override_base, &resolved, &bytes)
                            .map(|mut vfs_r| {
                                for px in vfs_r.pixels_mut() {
                                    px[3] = 255;
                                }
                                let up = self.upload_streamable_pbr_rgba(
                                    images,
                                    vfs_r,
                                    SidecarMapKind::Orm,
                                    &base_key,
                                    &override_base,
                                    StreamReloadSource::VfsPbr {
                                        vfs_path: override_base.clone(),
                                        kind: SidecarMapKind::Orm,
                                    },
                                    normal_lengths.as_ref(),
                                    orm_cache_key.as_ref(),
                                    0,
                                );
                                (up.handle, up.vram_bytes, up.stream_reg)
                            })
                    }
                } else {
                    None
                };
                if let Some(uploaded) = vfs_override {
                    uploaded
                } else {
                    // Skip procedural ORM synthesis on matte dielectric surfaces: scalar roughness
                    // & metallic on StandardMaterial avoid allocating an extra texture per wall.
                    if !Self::needs_procedural_orm(base_roughness, metallic) {
                        return None;
                    }
                    let max_dim = self.procedural_pbr_max_dim();
                    let owned_pyramid;
                    let pyramid = match pyramid {
                        Some(p) if p.max_side() <= max_dim => p,
                        Some(p) => {
                            owned_pyramid = p.downscaled_to(max_dim);
                            &owned_pyramid
                        }
                        None => {
                            owned_pyramid = self.decode_pbr_pyramid(vfs, texture_path)?;
                            &owned_pyramid
                        }
                    };
                    let (w, h, raw) =
                        pyramid.roughness_orm_rgba(base_roughness, metallic, material_class);
                    let img = self.make_orm_image_with_lengths(w, h, raw, normal_lengths.as_ref());
                    let rw = img.texture_descriptor.size.width;
                    let rh = img.texture_descriptor.size.height;
                    let _ = self.persist_image_to_disk_cache(
                        orm_cache_key.as_ref(),
                        &img,
                        rw,
                        rh,
                        0,
                        0,
                    );
                    let vram = image_vram_bytes(&img);
                    (images.add_image(img), vram, None)
                }
            }
            (sidecar_orm, sidecar_r, sidecar_m) => {
                let sidecar_orm_present = sidecar_orm.is_some();
                let sidecar_orm_rgba = match sidecar_orm {
                    Some(ResolvedSidecar::DecodedRgba { rgba, .. }) => Some(rgba),
                    Some(ResolvedSidecar::CompressedDds { .. }) => {
                        self.resolve_sidecar(&base_key, "_orm")
                    }
                    None => None,
                };
                let vfs_r = if sidecar_r.is_none() && sidecar_orm_rgba.is_none() {
                    let override_base = format!("{base_key}_r");
                    self.decode_vfs(vfs, &override_base)
                } else {
                    None
                };
                // Only synthesize procedural ORM pixels when an un-overridden channel needs them:
                // - `_m` alone (no `_r`, `_orm`, or VFS `_r`) needs procedural roughness in G.
                // - `_r` alone on a heuristic-metal shader (`metallic > 0.01`) needs procedural B.
                let needs_proc_rough =
                    sidecar_r.is_none() && sidecar_orm_rgba.is_none() && vfs_r.is_none();
                let needs_proc_metal = sidecar_m.is_none()
                    && sidecar_orm_rgba.is_none()
                    && sidecar_r.is_some()
                    && metallic > 0.01;
                let proc_orm = if needs_proc_rough || needs_proc_metal {
                    let max_dim = self.procedural_pbr_max_dim();
                    let owned_pyramid: Option<MultiscaleLuma>;
                    let pyramid = match pyramid {
                        Some(p) if p.max_side() <= max_dim => Some(p),
                        Some(p) => {
                            owned_pyramid = Some(p.downscaled_to(max_dim));
                            owned_pyramid.as_ref()
                        }
                        None => {
                            owned_pyramid = self.decode_pbr_pyramid(vfs, texture_path);
                            owned_pyramid.as_ref()
                        }
                    };
                    pyramid.map(|p| p.roughness_orm_rgba(base_roughness, metallic, material_class))
                } else {
                    None
                };

                let composed = compose_metallic_roughness_sidecars(
                    sidecar_orm_rgba.as_ref(),
                    sidecar_r.as_ref(),
                    sidecar_m.as_ref(),
                    vfs_r.as_ref(),
                    proc_orm
                        .as_ref()
                        .map(|(pw, ph, data)| (*pw, *ph, data.as_slice())),
                    base_roughness,
                    metallic,
                );
                let rgba = self.picmip(composed);
                let (w, h) = rgba.dimensions();
                let img = self.make_orm_image_with_lengths(
                    w,
                    h,
                    rgba.into_raw(),
                    normal_lengths.as_ref(),
                );
                let rw = img.texture_descriptor.size.width;
                let rh = img.texture_descriptor.size.height;
                let mut persist_flags = CACHED_TEX_FLAG_COSMETIC_SIDECAR;
                if has_authored_metallic {
                    persist_flags |= CACHED_TEX_FLAG_HAS_AUTHORED_METALLIC;
                }
                if sidecar_orm_present {
                    persist_flags |= CACHED_TEX_FLAG_ORM_OCCLUSION;
                }
                let _ = self.persist_image_to_disk_cache(
                    orm_cache_key.as_ref(),
                    &img,
                    rw,
                    rh,
                    0,
                    persist_flags,
                );
                let vram = image_vram_bytes(&img);
                let mr_handle = images.add_image(img);

                if sidecar_orm_present {
                    self.populate_orm_occlusion(images, &base_key, &mr_handle, generation);
                }
                (mr_handle, vram, None)
            }
        };

        self.fixed_pbr_vram_bytes = self.fixed_pbr_vram_bytes.saturating_add(vram_bytes);
        self.roughness.insert(
            cache_key,
            CachedRoughness {
                handle: handle.clone(),
                has_authored_metallic,
                generation,
                vram_bytes,
                stream_reg,
            },
        );
        Some((handle, has_authored_metallic))
    }

    /// Wires an `_orm` sidecar's R channel as `occlusion_texture` (sharing `mr_handle` with zero
    /// extra VRAM) unless an explicit `_ao` sidecar overrides it (`#14`, `#120`).
    fn populate_orm_occlusion<S: ImageSink + ?Sized>(
        &mut self,
        images: &mut S,
        base_key: &str,
        mr_handle: &Handle<Image>,
        generation: u32,
    ) {
        if self.occlusions.contains_key(base_key) {
            return;
        }
        let occ_cache_key = self
            .disk_cache_dir
            .as_ref()
            .map(|_| self.occlusion_disk_cache_key(base_key));
        let (ao_handle, ao_vram, ao_reg) = if let Some(ref key) = occ_cache_key
            && let Some(loaded) = self.load_pbr_from_disk_cache(
                images,
                key,
                base_key,
                "_ao",
                SidecarMapKind::SingleChannelR8,
            ) {
            if (loaded.raw_flags & CACHED_TEX_FLAG_COSMETIC_SIDECAR) != 0 {
                self.sidecar_hits += 1;
            }
            (loaded.handle, loaded.vram_bytes, loaded.stream_reg)
        } else if let Some(sidecar_ao) =
            self.resolve_sidecar_with_source(base_key, "_ao", SidecarMapKind::SingleChannelR8)
            && let Some(up) = self.upload_resolved_sidecar(
                images,
                sidecar_ao,
                SidecarMapKind::SingleChannelR8,
                base_key,
                &format!("{base_key}_ao"),
                None,
                occ_cache_key.as_ref(),
                0,
            )
        {
            self.sidecar_hits += 1;
            (up.handle, up.vram_bytes, up.stream_reg)
        } else {
            (mr_handle.clone(), 0, None)
        };
        self.fixed_pbr_vram_bytes = self.fixed_pbr_vram_bytes.saturating_add(ao_vram);
        self.occlusions.insert(
            base_key.to_owned(),
            CachedOptionalImage {
                handle: Some(ao_handle),
                generation,
                vram_bytes: ao_vram,
                stream_reg: ao_reg,
            },
        );
    }

    /// Loads an optional cosmetic indirect ambient occlusion sidecar (`_ao`, or `_orm` R-channel
    /// fallback) for `StandardMaterial::occlusion_texture` (`#14`).
    pub fn load_occlusion_sidecar<S: ImageSink + ?Sized>(
        &mut self,
        images: &mut S,
        texture_path: &str,
    ) -> Option<Handle<Image>> {
        let base_key = normalize_shader_name(texture_path);
        let generation = self.generation;
        if let Some(cached) = self.occlusions.get_mut(&base_key) {
            cached.generation = generation;
            let handle = cached.handle.clone();
            let reg = self
                .streaming_enabled
                .then(|| cached.stream_reg.clone())
                .flatten();
            if let Some(reg) = reg {
                self.pending_stream_entries.push(reg);
            }
            return handle;
        }
        if self.sidecar_root.is_none() && self.sidecar_packs.is_none() {
            return None;
        }
        let occ_cache_key = self
            .disk_cache_dir
            .as_ref()
            .map(|_| self.occlusion_disk_cache_key(&base_key));
        if let Some(ref key) = occ_cache_key
            && let Some(loaded) = self.load_pbr_from_disk_cache(
                images,
                key,
                &base_key,
                "_ao",
                SidecarMapKind::SingleChannelR8,
            )
        {
            if (loaded.raw_flags & CACHED_TEX_FLAG_COSMETIC_SIDECAR) != 0 {
                self.sidecar_hits += 1;
            }
            self.fixed_pbr_vram_bytes = self.fixed_pbr_vram_bytes.saturating_add(loaded.vram_bytes);
            self.occlusions.insert(
                base_key,
                CachedOptionalImage {
                    handle: Some(loaded.handle.clone()),
                    generation,
                    vram_bytes: loaded.vram_bytes,
                    stream_reg: loaded.stream_reg,
                },
            );
            return Some(loaded.handle);
        }

        let (handle, vram_bytes, stream_reg) = if let Some(sidecar_ao) =
            self.resolve_sidecar_with_source(&base_key, "_ao", SidecarMapKind::SingleChannelR8)
            && let Some(up) = self.upload_resolved_sidecar(
                images,
                sidecar_ao,
                SidecarMapKind::SingleChannelR8,
                &base_key,
                &format!("{base_key}_ao"),
                None,
                occ_cache_key.as_ref(),
                0,
            ) {
            self.sidecar_hits += 1;
            (Some(up.handle), up.vram_bytes, up.stream_reg)
        } else if let Some(sidecar_orm) =
            self.resolve_sidecar_with_source(&base_key, "_orm", SidecarMapKind::SingleChannelR8)
            && let Some(up) = self.upload_resolved_sidecar(
                images,
                sidecar_orm,
                SidecarMapKind::SingleChannelR8,
                &base_key,
                &format!("{base_key}_orm"),
                None,
                occ_cache_key.as_ref(),
                0,
            )
        {
            self.sidecar_hits += 1;
            (Some(up.handle), up.vram_bytes, up.stream_reg)
        } else {
            (None, 0, None)
        };
        self.fixed_pbr_vram_bytes = self.fixed_pbr_vram_bytes.saturating_add(vram_bytes);
        self.occlusions.insert(
            base_key,
            CachedOptionalImage {
                handle: handle.clone(),
                generation,
                vram_bytes,
                stream_reg,
            },
        );
        handle
    }

    /// Rebuilds a procedurally generated single-level map with a mip chain (filtered normals
    /// are renormalised by the PBR shader) directly from its owned pixel buffer.
    fn with_mips(&self, generated: Image) -> Image {
        let size = generated.texture_descriptor.size;
        let format = generated.texture_descriptor.format;
        let Some(data) = generated.data else {
            return create_missing_texture_image();
        };
        self.make_image_from_raw(
            size.width,
            size.height,
            data,
            format,
            false,
            TextureLoadFlags::default(),
        )
    }
}

/// Roughness cache key: `(texture, roughness %, metallic %, material_class)`.
fn roughness_key(
    base_key: String,
    base_roughness: f32,
    metallic: f32,
    material_class: MaterialClass,
) -> (String, u8, u8, MaterialClass) {
    let r_q = (base_roughness.clamp(0.0, 1.0) * 100.0).round() as u8;
    let m_q = (metallic.clamp(0.0, 1.0) * 100.0).round() as u8;
    (base_key, r_q, m_q, material_class)
}
