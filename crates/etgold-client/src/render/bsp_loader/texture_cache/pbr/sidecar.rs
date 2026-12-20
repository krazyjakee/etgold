//! Cosmetic PBR sidecar resolution (`_n`, `_r`, `_m`, `_orm`, `_ao`, `_h`), disk-cache keys,
//! and occlusion sidecar loading.

use std::sync::Arc;

use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use etgold_shader::{MaterialClass, normalize_shader_name};
use etgold_vfs::Vfs;
use image::RgbaImage;
use sha2::{Digest, Sha256};

use super::super::{CachedOptionalImage, TextureCache};
use crate::render::bsp_loader::{ImageSink, decode_rgba};
use crate::render::image_quality::{
    CACHED_TEX_FLAG_COSMETIC_SIDECAR, CachedTextureKind, CompressedDdsImage, MAX_TEXTURE_DIM,
    SidecarMapKind, StreamReloadSource, TextureDiskCacheKey, TextureLoadFlags,
    hash_file_metadata_sig, hash_pbr_params, parse_compressed_dds,
};
use crate::render::visual_lab::assets::{
    CosmeticSidecarPacks, MAX_SIDECAR_FILE_BYTES, SIDECAR_IMAGE_EXTS,
    resolve_cosmetic_sidecar_with_packs, safe_sidecar_base,
};

pub(super) enum ResolvedSidecar {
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
    /// `etgold_vfs::Vfs`. Loose files under `sidecar_root` always take precedence.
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
    /// tier (`256px` on tight `<= 256 MiB` budgets, `512px` on mid budgets, `1024px` on `>= 1 GiB`
    /// budgets).
    #[must_use]
    pub const fn procedural_pbr_max_dim(&self) -> u32 {
        if self.procedural_pbr_max_dim_override != 0 {
            self.procedural_pbr_max_dim_override
        } else if self.streaming_base_dim != 0 && self.streaming_base_dim <= 256 {
            256
        } else {
            512
        }
    }

    /// Count of cosmetic PBR sidecar textures resolved on the most recently loaded map.
    #[must_use]
    pub const fn sidecar_hits(&self) -> usize {
        self.sidecar_hits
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
            && let Some(safe_base) = safe_sidecar_base(base_key)
        {
            for &suffix in suffixes {
                for ext in SIDECAR_IMAGE_EXTS {
                    let full = root.join(format!("{safe_base}{suffix}.{ext}"));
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

    pub(super) fn normal_disk_cache_key(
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

    pub(super) fn roughness_disk_cache_key(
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

    pub(super) fn height_disk_cache_key(
        &self,
        vfs: Option<&Vfs>,
        base_key: &str,
    ) -> TextureDiskCacheKey {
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

    pub(super) fn occlusion_disk_cache_key(&self, base_key: &str) -> TextureDiskCacheKey {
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

    pub(super) fn resolve_sidecar_reload_source_only(
        &self,
        base_key: &str,
        suffix: &'static str,
        kind: SidecarMapKind,
        is_cosmetic_sidecar: bool,
    ) -> StreamReloadSource {
        if let Some(root) = self.sidecar_root.as_deref()
            && let Some(safe_base) = safe_sidecar_base(base_key)
        {
            for ext in SIDECAR_IMAGE_EXTS {
                let full = root.join(format!("{safe_base}{suffix}.{ext}"));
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

    pub(super) fn resolve_sidecar(&self, base_key: &str, suffix: &str) -> Option<RgbaImage> {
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
    /// GPU block-compressed `.dds` (BC5/BC7/BC3/BC1) directly when supported.
    pub(super) fn resolve_sidecar_with_source(
        &self,
        base_key: &str,
        suffix: &'static str,
        kind: SidecarMapKind,
    ) -> Option<ResolvedSidecar> {
        if self.sidecar_root.is_none() && self.sidecar_packs.is_none() {
            return None;
        }
        if let Some(root) = self.sidecar_root.as_deref()
            && let Some(safe_base) = safe_sidecar_base(base_key)
        {
            for ext in SIDECAR_IMAGE_EXTS {
                let rel = format!("{safe_base}{suffix}.{ext}");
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

    /// Wires an `_orm` sidecar's R channel as `occlusion_texture` (sharing `mr_handle` with zero
    /// extra VRAM) unless an explicit `_ao` sidecar overrides it.
    pub(super) fn populate_orm_occlusion<S: ImageSink + ?Sized>(
        &mut self,
        images: &mut S,
        base_key: &str,
        mr_handle: &Handle<Image>,
        generation: u32,
    ) {
        if self.occlusions.contains_key(base_key)
            || self
                .parent
                .as_deref()
                .is_some_and(|p| p.occlusions.contains_key(base_key))
        {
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
    /// fallback) for `StandardMaterial::occlusion_texture`.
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
        if let Some(parent_cached) = self
            .parent
            .as_deref()
            .and_then(|p| p.occlusions.get(&base_key))
        {
            let handle = parent_cached.handle.clone();
            let reg = self
                .streaming_enabled
                .then(|| parent_cached.stream_reg.clone())
                .flatten();
            let touched = (parent_cached.generation != generation).then(|| {
                let mut entry = parent_cached.clone();
                entry.generation = generation;
                entry
            });
            if let Some(reg) = reg {
                self.pending_stream_entries.push(reg);
            }
            if let Some(entry) = touched {
                self.occlusions.insert(base_key, entry);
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
}
