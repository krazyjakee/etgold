//! Procedural multi-scale normal, height, and metallic-roughness PBR synthesis.

use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use etgold_shader::{MaterialClass, normalize_shader_name};
use etgold_vfs::Vfs;
use image::RgbaImage;

use super::super::{CachedImage, CachedRoughness, TextureCache, image_vram_bytes};
use super::sidecar::ResolvedSidecar;
use super::upload::UploadedPbr;
use crate::render::bsp_loader::{ImageSink, create_missing_texture_image};
use crate::render::image_quality::{
    CACHED_TEX_FLAG_COSMETIC_SIDECAR, CACHED_TEX_FLAG_HAS_AUTHORED_METALLIC,
    CACHED_TEX_FLAG_ORM_OCCLUSION, MAX_TEXTURE_DIM, SidecarMapKind, StreamReloadSource,
    TextureLoadFlags, disk_cache_entry_exists, parse_compressed_dds,
};
use crate::render::material::{
    MultiscaleLuma, Q3EnhancedMaterial, compose_metallic_roughness_sidecars,
};

impl TextureCache {
    /// Sets whether POM is effectively enabled: only then do POM-eligible materials get a height
    /// map at build time. With POM off, eligible materials are remembered instead and their height
    /// maps are generated lazily if POM is switched on later.
    pub fn set_pom_heights(&mut self, enabled: bool) {
        self.pom_heights = enabled;
    }

    /// Whether POM-eligible materials currently get height maps at build time.
    #[must_use]
    pub const fn pom_heights(&self) -> bool {
        self.pom_heights
    }

    /// Remembers a POM-eligible material built without a height map.
    pub fn note_pom_height_source(&mut self, material: AssetId<Q3EnhancedMaterial>, path: &str) {
        self.pom_height_sources.push((material, path.to_owned()));
    }

    /// Number of POM-eligible materials still waiting for a lazily generated height map.
    #[must_use]
    pub fn pending_pom_heights(&self) -> usize {
        self.pom_height_sources.len()
    }

    /// Lazily generates (or loads the cached / `_h` sidecar) height maps of up to `budget`
    /// pending POM-eligible materials and attaches them, so switching `r_expPom` on mid-map does
    /// not need a reload. Enables build-time heights for later materials. Returns how many
    /// materials received a height map.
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

    /// Decodes the picmipped source image procedural PBR maps of `texture_path` derive from
    /// (decoded once and shared by the normal, roughness and height maps).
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
            || self
                .parent
                .as_deref()
                .is_some_and(|p| p.normals.contains_key(&base_key))
            || disk_dir.is_some_and(|dir| {
                let key = self.normal_disk_cache_key(None, &base_key, material_class);
                disk_cache_entry_exists(dir, &key)
            });
        let r_key = roughness_key(base_key.clone(), base_roughness, metallic, material_class);
        let has_rough = !want_rough
            || self.roughness.contains_key(&r_key)
            || self
                .parent
                .as_deref()
                .is_some_and(|p| p.roughness.contains_key(&r_key))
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
            || self
                .parent
                .as_deref()
                .is_some_and(|p| p.heights.contains_key(&base_key))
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
    /// from `pyramid` (decoded from `texture_path` when `None`).
    ///
    /// When `want_height` is `false` (POM off or non-POM surface), skips generating, uploading,
    /// and caching the procedural height map.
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
        if let Some(parent_cached) = self
            .parent
            .as_deref()
            .and_then(|p| p.normals.get(&base_key))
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
                self.normals.insert(base_key, entry);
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
        // cosmetic PBR `.pk3` packs), then VFS drop-in override `<path>_n.<ext>`, then
        // class-tuned multi-scale procedural.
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
            if self.multiscale_normals
                && want_height
                && !self.heights.contains_key(&base_key)
                && !self
                    .parent
                    .as_deref()
                    .is_some_and(|p| p.heights.contains_key(&base_key))
            {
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
            let is_jpeg = self
                .cached_diffuse_is_jpeg(texture_path)
                .unwrap_or_else(|| {
                    let lower = texture_path.trim().to_ascii_lowercase();
                    lower.ends_with(".jpg") || lower.ends_with(".jpeg")
                });
            let src_max_side = pyramid.max_side();
            // Never emboss 8×8 JPEG DCT macroblocks from tiny fallback textures (<= 64px, e.g.
            // `models/mapobjects/light/pendant_sd.jpg`) into visible 3D squares (#213).
            if is_jpeg && src_max_side <= 64 {
                return None;
            }
            let (w, h, raw) = if is_jpeg && src_max_side <= 128 {
                pyramid.deblocked_normal_rgba(material_class.normal_strength() * 0.35)
            } else if src_max_side <= 64 {
                pyramid.deblocked_normal_rgba(material_class.normal_strength() * 0.55)
            } else {
                pyramid.normal_rgba(material_class.normal_strength())
            };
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

    /// Loads an optional cosmetic height map (`_h` sidecar, or multi-scale height from `pyramid`,
    /// decoded from `texture_path` when `None`) as a 1-channel `R8Unorm` texture.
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
        if let Some(parent_cached) = self
            .parent
            .as_deref()
            .and_then(|p| p.heights.get(&base_key))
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
                self.heights.insert(base_key, entry);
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

    /// Class-aware metallic-roughness loader returning `(handle, has_authored_metallic)`, with
    /// procedural channels derived from `pyramid` (decoded from `texture_path` when `None`) using
    /// [`MaterialClass::roughness_range`] and local contrast/edge variance.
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
        if let Some(parent_cached) = self
            .parent
            .as_deref()
            .and_then(|p| p.roughness.get(&cache_key))
        {
            let handle = parent_cached.handle.clone();
            let has_m = parent_cached.has_authored_metallic;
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
                self.roughness.insert(cache_key, entry);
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
                // uncompressed maps in lockstep with diffuse.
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
