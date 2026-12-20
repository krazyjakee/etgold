//! Diffuse texture loading, mip generation, negative-path caching, and GPU image upload helpers.

use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::image::ImageSampler;
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use etgold_shader::normalize_shader_name;
use etgold_vfs::Vfs;
use image::RgbaImage;

use super::TextureCache;
use crate::render::bsp_loader::{
    ImageSink, create_missing_texture_image, decode_rgba, decode_rgba_from_vfs,
    fingerprint_vfs_texture, read_vfs_texture_bytes,
};
use crate::render::image_quality::{
    CACHED_TEX_FLAG_COMPRESSED_DDS, CACHED_TEX_FLAG_HAS_ALPHA, CachedTextureKind, MAX_TEXTURE_DIM,
    MipFilterMode, NormalMipLengths, PendingStreamRegistration, StreamedMipTail,
    TextureDiskCacheKey, TextureLoadFlags, apply_picmip, build_downsampled_rgba_mip_image,
    build_normal_texture_image_from_raw, build_orm_texture_image_from_raw,
    build_texture_image_with_filter, build_texture_image_with_options,
    compress_normal_mip_image_bc5, compress_orm_mip_image_bc1, compress_rgba8_mip_image_bcn,
    load_cached_texture, max_dim_cap_skips, parse_compressed_dds, streaming_base_mip_skip,
    texture_disk_cache_path,
};

#[derive(Clone)]
pub(super) struct CachedDiffuse {
    pub(super) handle: Handle<Image>,
    pub(super) found: bool,
    pub(super) has_alpha: bool,
    pub(super) is_jpeg: bool,
    pub(super) dims: Option<(u32, u32)>,
    /// [`TextureCache::generation`] of the last lookup.
    pub(super) generation: u32,
    /// Streaming metadata retained so map switches sharing an HD texture re-register it with the
    /// new map's spatial surface bounds.
    pub(super) stream_reg: Option<PendingStreamRegistration>,
}

fn path_is_jpeg(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower.ends_with(".jpg") || lower.ends_with(".jpeg")
}

fn rgba_has_alpha(rgba: &RgbaImage) -> bool {
    rgba.as_raw()
        .as_chunks::<4>()
        .0
        .iter()
        .any(|px| px[3] < 255)
}

impl TextureCache {
    /// Returns cached `(width, height)` dimensions of a diffuse texture, if known.
    #[must_use]
    pub fn cached_diffuse_dims(
        &self,
        texture_path: &str,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> Option<(u32, u32)> {
        let key = (normalize_shader_name(texture_path), clamped, flags);
        self.diffuse
            .get(&key)
            .or_else(|| self.parent.as_deref().and_then(|p| p.diffuse.get(&key)))
            .and_then(|c| c.dims)
    }

    /// Returns cached `(width, height)` dimensions of `texture_path` across any cached sampler /
    /// load-flag variant (used by `.egwsurf` brush projection so pre-decoded textures never
    /// re-read their header from VFS).
    #[must_use]
    pub fn cached_diffuse_dims_any(&self, texture_path: &str) -> Option<(u32, u32)> {
        let stem = normalize_shader_name(texture_path);
        let default_key = (stem.clone(), false, TextureLoadFlags::default());
        if let Some(dims) = self
            .diffuse
            .get(&default_key)
            .or_else(|| {
                self.parent
                    .as_deref()
                    .and_then(|p| p.diffuse.get(&default_key))
            })
            .and_then(|c| c.dims)
        {
            return Some(dims);
        }
        for ((key_stem, _, _), entry) in &self.diffuse {
            if key_stem == &stem
                && let Some(dims) = entry.dims
            {
                return Some(dims);
            }
        }
        if let Some(parent) = self.parent.as_deref() {
            for ((key_stem, _, _), entry) in &parent.diffuse {
                if key_stem == &stem
                    && let Some(dims) = entry.dims
                {
                    return Some(dims);
                }
            }
        }
        None
    }

    /// Returns whether a cached diffuse texture carries any transparent pixels (`alpha < 255`),
    /// if the texture was found in the VFS.
    #[must_use]
    pub fn cached_diffuse_has_alpha(
        &self,
        texture_path: &str,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> Option<bool> {
        let key = (normalize_shader_name(texture_path), clamped, flags);
        self.diffuse
            .get(&key)
            .or_else(|| self.parent.as_deref().and_then(|p| p.diffuse.get(&key)))
            .filter(|c| c.found)
            .map(|c| c.has_alpha)
    }

    /// Returns whether a cached diffuse texture resolved from a lossy `.jpg`/`.jpeg` source.
    #[must_use]
    pub(super) fn cached_diffuse_is_jpeg(&self, texture_path: &str) -> Option<bool> {
        let stem = normalize_shader_name(texture_path);
        for ((key_stem, _, _), entry) in &self.diffuse {
            if key_stem == &stem && entry.found {
                return Some(entry.is_jpeg);
            }
        }
        if let Some(parent) = self.parent.as_deref() {
            for ((key_stem, _, _), entry) in &parent.diffuse {
                if key_stem == &stem && entry.found {
                    return Some(entry.is_jpeg);
                }
            }
        }
        None
    }

    /// Applies the active quality's sampler and marks `image` GPU-only.
    pub(super) fn finish_image(&self, mut image: Image, clamped: bool) -> Image {
        let has_mips = image.texture_descriptor.mip_level_count > 1;
        image.sampler =
            ImageSampler::Descriptor(self.quality.sampler_descriptor(clamped, has_mips));
        image.asset_usage = RenderAssetUsages::RENDER_WORLD;
        image
    }

    /// Builds a GPU-only image (with mip chain unless `flags.mipmaps` is off) and sampler.
    fn make_image(
        &self,
        rgba: &RgbaImage,
        format: TextureFormat,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> Image {
        let image =
            build_texture_image_with_filter(rgba, format, flags.mipmaps, clamped, self.mip_filter);
        self.finish_image(image, clamped)
    }

    /// Builds a GPU-only image from owned RGBA8 bytes without cloning level 0.
    pub(super) fn make_image_from_raw(
        &self,
        width: u32,
        height: u32,
        raw: Vec<u8>,
        format: TextureFormat,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> Image {
        let image = build_texture_image_with_options(
            width,
            height,
            raw,
            format,
            flags.mipmaps,
            clamped,
            self.mip_filter,
        );
        self.finish_image(image, clamped)
    }

    /// Resolves a per-file source provenance hash for `texture_path` using the exact same
    /// layer-precedence candidate resolution as [`read_vfs_texture_bytes`], so stock textures from
    /// `pak0.pk3` share one `.etx` cache entry across custom maps while higher-precedence HD
    /// overrides (e.g. `.webp`/`.png` overriding stock `.jpg`/`.tga`) never hit stale stock cache
    /// entries.
    pub(super) fn texture_source_checksum(&self, vfs: &Vfs, texture_path: &str) -> u64 {
        if let Some(sig) = fingerprint_vfs_texture(vfs, texture_path) {
            return sig;
        }
        self.effective_vfs_sig(vfs)
    }

    /// Builds a GPU-only linear tangent-space normal map, renormalizing mip vectors and returning
    /// [`NormalMipLengths`] in `ET Gold` for Toksvig roughness folding. Compresses to `Bc5RgUnorm`
    /// (4× smaller on disk and in VRAM) when GPU BCn compression is supported.
    pub(super) fn make_normal_image_with_lengths(
        &self,
        width: u32,
        height: u32,
        raw: Vec<u8>,
    ) -> (Image, Option<NormalMipLengths>) {
        if self.mip_filter == MipFilterMode::LinearHighQuality {
            let (image, lengths) = build_normal_texture_image_from_raw(width, height, raw, true);
            let image = if self.supports_bc_compression {
                compress_normal_mip_image_bc5(image)
            } else {
                image
            };
            (self.finish_image(image, false), Some(lengths))
        } else {
            let flags = TextureLoadFlags::default();
            let image = self.make_image_from_raw(
                width,
                height,
                raw,
                TextureFormat::Rgba8Unorm,
                false,
                flags,
            );
            let image = if self.supports_bc_compression {
                compress_normal_mip_image_bc5(image)
            } else {
                image
            };
            (image, None)
        }
    }

    /// Builds a GPU-only linear glTF ORM map, optionally folding Toksvig normal variance from
    /// `normal_lengths` into each mip level's roughness channel.
    pub(super) fn make_orm_image_with_lengths(
        &self,
        width: u32,
        height: u32,
        raw: Vec<u8>,
        normal_lengths: Option<&NormalMipLengths>,
    ) -> Image {
        if self.mip_filter == MipFilterMode::LinearHighQuality {
            let image = build_orm_texture_image_from_raw(width, height, raw, true, normal_lengths);
            let image = if self.supports_bc_compression {
                compress_orm_mip_image_bc1(image)
            } else {
                image
            };
            self.finish_image(image, false)
        } else {
            let flags = TextureLoadFlags::default();
            let image = self.make_image_from_raw(
                width,
                height,
                raw,
                TextureFormat::Rgba8Unorm,
                false,
                flags,
            );
            if self.supports_bc_compression {
                compress_orm_mip_image_bc1(image)
            } else {
                image
            }
        }
    }

    /// Applies `r_picmip` to a texture loaded with default [`TextureLoadFlags`].
    pub(super) fn picmip(&self, rgba: RgbaImage) -> RgbaImage {
        apply_picmip(
            rgba,
            TextureLoadFlags::default().picmip_levels(&self.quality),
        )
    }

    /// Uploads a decoded RGBA8 sRGB image (e.g. embedded `.glb` base colour or emissive texture)
    /// with active `r_picmip`, mip chain, and sampler settings.
    pub(crate) fn upload_srgb_rgba(
        &self,
        images: &mut impl ImageSink,
        rgba: RgbaImage,
    ) -> Handle<Image> {
        let has_alpha = rgba_has_alpha(&rgba);
        let rgba = self.picmip(rgba);
        let image = self.make_image(
            &rgba,
            TextureFormat::Rgba8UnormSrgb,
            false,
            TextureLoadFlags::default(),
        );
        let image = if self.supports_bc_compression {
            compress_rgba8_mip_image_bcn(image, has_alpha)
        } else {
            image
        };
        images.add_image(image)
    }

    /// Uploads a decoded RGBA8 linear tangent-space normal map (e.g. embedded `.glb` normal map)
    /// with active `r_picmip`, renormalized mip chain, and sampler settings.
    pub(crate) fn upload_normal_rgba(
        &self,
        images: &mut impl ImageSink,
        rgba: RgbaImage,
    ) -> Handle<Image> {
        let rgba = self.picmip(rgba);
        let (width, height) = rgba.dimensions();
        let (image, _) = self.make_normal_image_with_lengths(width, height, rgba.into_raw());
        images.add_image(image)
    }

    /// Uploads a decoded RGBA8 linear ORM / metallic-roughness / occlusion map (e.g. embedded
    /// `.glb` PBR map) with active `r_picmip`, mip chain, and sampler settings.
    pub(crate) fn upload_linear_orm_rgba(
        &self,
        images: &mut impl ImageSink,
        rgba: RgbaImage,
    ) -> Handle<Image> {
        let rgba = self.picmip(rgba);
        let (width, height) = rgba.dimensions();
        let image = self.make_orm_image_with_lengths(width, height, rgba.into_raw(), None);
        images.add_image(image)
    }

    /// Canonical negative-cache key for [`Self::missing_paths`]: strips standard image extensions
    /// (`.tga`, `.jpg`, `.jpeg`, `.png`, `.dds`) because VFS texture lookup always probes all of
    /// them together, so a miss on `foo.tga` proves `foo` and `foo.png` are also absent.
    #[inline]
    pub(super) fn missing_path_key(path: &str) -> String {
        let lower = path.trim().replace('\\', "/").to_ascii_lowercase();
        for ext in [".tga", ".jpg", ".jpeg", ".png", ".webp", ".dds"] {
            if let Some(stem) = lower.strip_suffix(ext) {
                return stem.to_owned();
            }
        }
        lower
    }

    #[inline]
    pub(super) fn is_missing_path(&self, key: &str) -> bool {
        self.missing_paths.contains(key)
            || self
                .parent
                .as_deref()
                .is_some_and(|p| p.missing_paths.contains(key))
    }

    /// Resolves and reads raw bytes for `path` from `vfs` at most once, checking and updating
    /// [`Self::missing_paths`] before touching the VFS so absent textures are never re-probed
    /// across layers and extensions.
    pub(super) fn read_vfs_bytes_cached(
        &mut self,
        vfs: &Vfs,
        path: &str,
    ) -> Option<(String, Vec<u8>)> {
        let key = Self::missing_path_key(path);
        if self.is_missing_path(&key) {
            return None;
        }
        #[cfg(test)]
        {
            self.vfs_texture_reads += 1;
        }
        let found = read_vfs_texture_bytes(vfs, path);
        if found.is_none() {
            self.missing_paths.insert(key);
        }
        found
    }

    /// Decodes RGBA8 pixels directly from already-read `(resolved, bytes)` without re-reading the
    /// winning VFS entry. Only falls back to [`decode_rgba_from_vfs`] if the winning entry itself
    /// was malformed so another extension can recover gracefully.
    pub(super) fn decode_read_vfs_bytes(
        &mut self,
        vfs: &Vfs,
        path: &str,
        resolved: &str,
        bytes: &[u8],
    ) -> Option<RgbaImage> {
        if let Some(rgba) = decode_rgba(bytes, resolved) {
            return Some(rgba);
        }
        #[cfg(test)]
        {
            self.vfs_texture_reads += 1;
        }
        let decoded = decode_rgba_from_vfs(vfs, path);
        if decoded.is_none() {
            self.missing_paths.insert(Self::missing_path_key(path));
        }
        decoded
    }

    /// Decodes `path` from the VFS, remembering absent paths.
    pub(super) fn decode_vfs(&mut self, vfs: &Vfs, path: &str) -> Option<RgbaImage> {
        let key = Self::missing_path_key(path);
        if self.is_missing_path(&key) {
            return None;
        }
        #[cfg(test)]
        {
            self.vfs_texture_reads += 1;
        }
        let decoded = decode_rgba_from_vfs(vfs, path);
        if decoded.is_none() {
            self.missing_paths.insert(key);
        }
        decoded
    }

    /// Return (or lazily create) the high-contrast magenta/charcoal checkerboard fallback image.
    pub fn missing_fallback<S: ImageSink + ?Sized>(&mut self, images: &mut S) -> Handle<Image> {
        self.missing_fallback
            .get_or_insert_with(|| images.add_image(create_missing_texture_image()))
            .clone()
    }

    /// Load and cache a diffuse texture from `Vfs`, returning `(Handle<Image>, Option<Arc<RgbaImage>>)`.
    /// Never panics on missing or malformed image files; falls back to the checkerboard image.
    ///
    /// Note: decoded RGBA pixels are returned transiently on cache miss for procedural PBR map
    /// generation and are not retained permanently in the cache.
    pub fn load_diffuse<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        clamped: bool,
    ) -> (Handle<Image>, Option<Arc<RgbaImage>>) {
        let flags = TextureLoadFlags::default();
        self.load_diffuse_with_streaming(vfs, images, texture_path, clamped, flags, true)
    }

    /// Load and cache a diffuse texture from `Vfs`, returning `(Handle<Image>, has_alpha)` where
    /// `has_alpha` is `true` iff any decoded pixel has `alpha < 255` (`false` for fallback).
    ///
    /// Used for dynamic/prop `.md3`/`.mdm` models that spawn after world streaming registration,
    /// so it loads at full resolution (`allow_streaming = false`) unless the caller opted into
    /// static world-prop streaming via [`Self::set_static_model_streaming`].
    pub fn load_diffuse_with_alpha<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        clamped: bool,
    ) -> (Handle<Image>, bool) {
        let flags = TextureLoadFlags::default();
        let key = (normalize_shader_name(texture_path), clamped, flags);
        let allow_streaming = self.static_model_streaming;
        let (handle, _) = self.load_diffuse_with_streaming(
            vfs,
            images,
            texture_path,
            clamped,
            flags,
            allow_streaming,
        );
        let has_alpha = self
            .diffuse
            .get(&key)
            .or_else(|| self.parent.as_deref().and_then(|p| p.diffuse.get(&key)))
            .is_some_and(|c| c.has_alpha);
        (handle, has_alpha)
    }

    /// [`Self::load_diffuse`] honouring a shader's `nopicmip` / `nomipmaps` flags, with explicit
    /// opt-in/out for HD distance mip streaming (`allow_streaming = false` for dynamic
    /// models/weapons that should stay full-res).
    pub fn load_diffuse_with_streaming<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        clamped: bool,
        flags: TextureLoadFlags,
        allow_streaming: bool,
    ) -> (Handle<Image>, Option<Arc<RgbaImage>>) {
        let normalized_key = normalize_shader_name(texture_path);
        let key = (normalized_key.clone(), clamped, flags);
        let generation = self.generation;
        if let Some(cached) = self.diffuse.get_mut(&key) {
            cached.generation = generation;
            let handle = cached.handle.clone();
            let reg = (self.streaming_enabled && allow_streaming)
                .then(|| cached.stream_reg.clone())
                .flatten();
            if let Some(reg) = reg {
                self.pending_stream_entries.push(reg);
            }
            return (handle, None);
        }
        if let Some(parent_cached) = self.parent.as_deref().and_then(|p| p.diffuse.get(&key)) {
            let handle = parent_cached.handle.clone();
            let reg = (self.streaming_enabled && allow_streaming)
                .then(|| parent_cached.stream_reg.clone())
                .flatten();
            let needs_touch = parent_cached.generation != generation;
            let touched = needs_touch.then(|| {
                let mut entry = parent_cached.clone();
                entry.generation = generation;
                entry
            });
            if let Some(reg) = reg {
                self.pending_stream_entries.push(reg);
            }
            if let Some(entry) = touched {
                self.diffuse.insert(key, entry);
            }
            return (handle, None);
        }

        let stream_base_dim =
            if self.streaming_enabled && allow_streaming && flags.mipmaps && flags.allow_picmip {
                self.streaming_base_dim.max(256)
            } else {
                0
            };
        let diffuse_cache_key = self.disk_cache_dir.as_ref().map(|_| TextureDiskCacheKey {
            source_checksum: self.texture_source_checksum(vfs, texture_path),
            entry_path: normalized_key.clone(),
            kind: CachedTextureKind::Diffuse,
            picmip: flags.picmip_levels(&self.quality),
            mip_filter: self.mip_filter,
            mipmaps: flags.mipmaps,
            clamped,
            base_dim: stream_base_dim,
            target_skip: 0,
            supports_bc: self.supports_bc_compression,
            pbr_params_hash: 0,
        });

        // Fast persistent on-disk processed-texture cache hit: bypasses VFS zip/PNG/JPG/TGA
        // decoding and HQ mip generation completely.
        if let (Some(cache_dir), Some(cache_key)) =
            (self.disk_cache_dir.as_deref(), diffuse_cache_key.as_ref())
            && let Some(cached_tex) = load_cached_texture(cache_dir, cache_key)
        {
            let has_alpha = cached_tex.has_alpha();
            let compressed_dds = cached_tex.compressed_dds();
            let full_w = cached_tex.full_width;
            let full_h = cached_tex.full_height;
            let base_skip = cached_tex.mip_skip;
            let fmt = cached_tex.format;
            let w = cached_tex.width;
            let h = cached_tex.height;
            let mips = cached_tex.mip_level_count;
            let sampler = self.quality.sampler_descriptor(clamped, mips > 1);
            let image = cached_tex.into_bevy_image(sampler);
            let handle = images.add_image(image);
            let stream_reg = (base_skip > 0 && stream_base_dim > 0).then(|| {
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
                    vfs_path: texture_path.to_owned(),
                    normalized_key: normalized_key.clone(),
                    full_width: full_w,
                    full_height: full_h,
                    format: fmt,
                    clamped,
                    flags,
                    mip_filter: self.mip_filter,
                    compressed_dds,
                    current_mip_skip: base_skip,
                    base_mip_skip: base_skip,
                    demoted_tail: Some(tail),
                    reload_source: None,
                }
            });
            if let Some(ref reg) = stream_reg {
                self.pending_stream_entries.push(reg.clone());
            }
            self.diffuse.insert(
                key,
                CachedDiffuse {
                    handle: handle.clone(),
                    found: true,
                    has_alpha,
                    is_jpeg: path_is_jpeg(texture_path),
                    dims: Some((full_w, full_h)),
                    generation,
                    stream_reg,
                },
            );
            return (handle, None);
        }

        // Single VFS read: check `missing_paths` first, resolve & read bytes once, take the fast
        // GPU BCn `.dds` pass-through (~4x lower VRAM) when applicable, else decode the exact same
        // bytes to RGBA8 without re-reading / re-inflating from `.pk3`.
        let raw_vfs = self.read_vfs_bytes_cached(vfs, texture_path);
        if self.supports_bc_compression
            && let Some((ref resolved, ref bytes)) = raw_vfs
            && resolved.to_ascii_lowercase().ends_with(".dds")
            && let Some(dds) = parse_compressed_dds(bytes, true, MAX_TEXTURE_DIM)
            && (flags.mipmaps || dds.mip_level_count == 1)
        {
            let picmip = flags.picmip_levels(&self.quality);
            if let Some((full_w, full_h, full_mips, _)) = dds.slice_from_mip(picmip) {
                let base_skip = if stream_base_dim > 0 && full_mips > 1 {
                    streaming_base_mip_skip(full_w, full_h, stream_base_dim)
                } else {
                    0
                };
                let total_skip = picmip.saturating_add(base_skip);
                let has_mips = dds.mip_level_count.saturating_sub(total_skip) > 1;
                let sampler = self.quality.sampler_descriptor(clamped, has_mips);
                if let Some(image) =
                    dds.to_bevy_image(total_skip, sampler, RenderAssetUsages::RENDER_WORLD)
                {
                    let cache_flags = CACHED_TEX_FLAG_COMPRESSED_DDS
                        | if dds.has_alpha {
                            CACHED_TEX_FLAG_HAS_ALPHA
                        } else {
                            0
                        };
                    let disk_tail = self.persist_image_to_disk_cache(
                        diffuse_cache_key.as_ref(),
                        &image,
                        full_w,
                        full_h,
                        base_skip,
                        cache_flags,
                    );
                    let tail = self.build_mip_tail(&image, base_skip, disk_tail);
                    let fmt = image.texture_descriptor.format;
                    let handle = images.add_image(image);
                    let stream_reg = (base_skip > 0).then(|| PendingStreamRegistration {
                        handle: handle.clone(),
                        vfs_path: texture_path.to_owned(),
                        normalized_key: normalized_key.clone(),
                        full_width: full_w,
                        full_height: full_h,
                        format: fmt,
                        clamped,
                        flags,
                        mip_filter: self.mip_filter,
                        compressed_dds: true,
                        current_mip_skip: base_skip,
                        base_mip_skip: base_skip,
                        demoted_tail: tail,
                        reload_source: None,
                    });
                    if let Some(ref reg) = stream_reg {
                        self.pending_stream_entries.push(reg.clone());
                    }
                    self.diffuse.insert(
                        key,
                        CachedDiffuse {
                            handle: handle.clone(),
                            found: true,
                            has_alpha: dds.has_alpha,
                            is_jpeg: false,
                            dims: Some((dds.width, dds.height)),
                            generation,
                            stream_reg,
                        },
                    );
                    return (handle, None);
                }
            }
        }

        let resolved_is_jpeg = raw_vfs
            .as_ref()
            .is_some_and(|(resolved, _)| path_is_jpeg(resolved));
        let decoded_rgba = raw_vfs.and_then(|(resolved, bytes)| {
            self.decode_read_vfs_bytes(vfs, texture_path, &resolved, &bytes)
        });
        let (entry, transient_rgba) = match decoded_rgba {
            Some(rgba) => {
                if self.record_diffuse_averages
                    && !self.diffuse_averages.contains_key(&normalized_key)
                    && !self
                        .parent
                        .as_deref()
                        .is_some_and(|p| p.diffuse_averages.contains_key(&normalized_key))
                    && let Some(avg) =
                        crate::render::egw_world::stock::average_rgba_linear_rgb(&rgba)
                {
                    self.diffuse_averages.insert(normalized_key.clone(), avg);
                }
                let dims = Some(rgba.dimensions());
                let has_alpha = rgba_has_alpha(&rgba);
                let rgba = apply_picmip(rgba, flags.picmip_levels(&self.quality));
                let (full_w, full_h, _) = max_dim_cap_skips(rgba.width(), rgba.height());
                let base_skip = if stream_base_dim > 0 {
                    streaming_base_mip_skip(full_w, full_h, stream_base_dim)
                } else {
                    0
                };
                let image = if base_skip > 0 {
                    // Downsample directly to `base_dim` before generating mips instead of
                    // computing and discarding mips `0..base_skip-1`.
                    self.finish_image(
                        build_downsampled_rgba_mip_image(
                            &rgba,
                            TextureFormat::Rgba8UnormSrgb,
                            true,
                            clamped,
                            self.mip_filter,
                            base_skip,
                        ),
                        clamped,
                    )
                } else {
                    self.make_image(&rgba, TextureFormat::Rgba8UnormSrgb, clamped, flags)
                };
                // GPU BC1 (8× smaller, opaque) / BC3 (4× smaller, alpha) compression cuts both
                // `.etx` disk cache size and GPU VRAM/bandwidth dramatically on older hardware.
                let image = if self.supports_bc_compression {
                    compress_rgba8_mip_image_bcn(image, has_alpha)
                } else {
                    image
                };
                let uploaded_format = image.texture_descriptor.format;
                let cache_flags = if has_alpha {
                    CACHED_TEX_FLAG_HAS_ALPHA
                } else {
                    0
                };
                let disk_tail = self.persist_image_to_disk_cache(
                    diffuse_cache_key.as_ref(),
                    &image,
                    full_w,
                    full_h,
                    base_skip,
                    cache_flags,
                );
                let tail = self.build_mip_tail(&image, base_skip, disk_tail);
                let handle = images.add_image(image);
                let stream_reg = (base_skip > 0).then(|| PendingStreamRegistration {
                    handle: handle.clone(),
                    vfs_path: texture_path.to_owned(),
                    normalized_key,
                    full_width: full_w,
                    full_height: full_h,
                    format: uploaded_format,
                    clamped,
                    flags,
                    mip_filter: self.mip_filter,
                    compressed_dds: false,
                    current_mip_skip: base_skip,
                    base_mip_skip: base_skip,
                    demoted_tail: tail,
                    reload_source: None,
                });
                if let Some(ref reg) = stream_reg {
                    self.pending_stream_entries.push(reg.clone());
                }
                (
                    CachedDiffuse {
                        handle,
                        found: true,
                        has_alpha,
                        is_jpeg: resolved_is_jpeg,
                        dims,
                        generation,
                        stream_reg,
                    },
                    Some(Arc::new(rgba)),
                )
            }
            None => {
                tracing::debug!(
                    texture = texture_path,
                    "texture missing in VFS; using fallback checkerboard"
                );
                (
                    CachedDiffuse {
                        handle: self.missing_fallback(images),
                        found: false,
                        has_alpha: false,
                        is_jpeg: false,
                        dims: None,
                        generation,
                        stream_reg: None,
                    },
                    None,
                )
            }
        };

        let handle = entry.handle.clone();
        self.diffuse.insert(key, entry);
        (handle, transient_rgba)
    }

    /// Load and cache a diffuse texture from `Vfs`, returning `Some(Handle<Image>)` only when the
    /// texture actually exists in `Vfs` (avoiding double decodes when callers need a missing-asset
    /// fallback different from the checkerboard).
    pub fn load_diffuse_if_present<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> Option<Handle<Image>> {
        let key = (normalize_shader_name(texture_path), clamped, flags);
        let generation = self.generation;
        if let Some(cached) = self.diffuse.get_mut(&key) {
            cached.generation = generation;
            return cached.found.then(|| cached.handle.clone());
        }
        if let Some(parent_cached) = self.parent.as_deref().and_then(|p| p.diffuse.get(&key)) {
            let found_handle = parent_cached.found.then(|| parent_cached.handle.clone());
            if parent_cached.generation != generation {
                let mut entry = parent_cached.clone();
                entry.generation = generation;
                self.diffuse.insert(key, entry);
            }
            return found_handle;
        }

        let entry = match self.decode_vfs(vfs, texture_path) {
            Some(rgba) => {
                let has_alpha = rgba_has_alpha(&rgba);
                let rgba = apply_picmip(rgba, flags.picmip_levels(&self.quality));
                let (w, h) = rgba.dimensions();
                let image = self.make_image_from_raw(
                    w,
                    h,
                    rgba.into_raw(),
                    TextureFormat::Rgba8UnormSrgb,
                    clamped,
                    flags,
                );
                CachedDiffuse {
                    handle: images.add_image(image),
                    found: true,
                    has_alpha,
                    is_jpeg: path_is_jpeg(texture_path),
                    dims: Some((w, h)),
                    generation,
                    stream_reg: None,
                }
            }
            None => CachedDiffuse {
                handle: self.missing_fallback(images),
                found: false,
                has_alpha: false,
                is_jpeg: false,
                dims: None,
                generation,
                stream_reg: None,
            },
        };
        let found_handle = entry.found.then(|| entry.handle.clone());
        self.diffuse.insert(key, entry);
        found_handle
    }
}
