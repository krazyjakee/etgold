//! Visual Lab PBR maps of [`TextureCache`]: drop-in / cosmetic sidecar (`_n`, `_r`, `_m`, `_orm`,
//! `_ao`, `_h`; #14, #202) or procedural multi-scale normal, ORM and POM height maps (#15, #193).

use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use etgold_shader::{MaterialClass, normalize_shader_name};
use etgold_vfs::Vfs;
use image::RgbaImage;

use super::{CachedImage, CachedOptionalImage, CachedRoughness, TextureCache};
use crate::render::bsp_loader::{ImageSink, create_missing_texture_image};
use crate::render::image_quality::TextureLoadFlags;
use crate::render::material::{
    MultiscaleLuma, Q3EnhancedMaterial, compose_metallic_roughness_sidecars,
};
use crate::render::visual_lab::assets::{CosmeticSidecarPacks, resolve_cosmetic_sidecar_with_packs};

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

    /// Luminance pyramid of [`Self::decode_pbr_source`].
    pub(crate) fn decode_pbr_pyramid(&mut self, vfs: &Vfs, texture_path: &str) -> Option<MultiscaleLuma> {
        Some(MultiscaleLuma::from_diffuse(
            &self.decode_pbr_source(vfs, texture_path)?,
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
        !self.normals.contains_key(&base_key)
            || (want_rough
                && !self.roughness.contains_key(&roughness_key(
                    base_key.clone(),
                    base_roughness,
                    metallic,
                    material_class,
                )))
            || (want_height && !self.heights.contains_key(&base_key))
    }

    /// Matte dielectrics (`metallic <= 0.01 && base_roughness >= 0.55`) get no perceptible gain
    /// from a procedural ORM map — Bevy's scalar `perceptual_roughness` / `metallic` avoids
    /// allocating an extra uncompressed texture per wall surface.
    #[inline]
    fn needs_procedural_orm(base_roughness: f32, metallic: f32) -> bool {
        metallic > 0.01 || base_roughness < 0.55
    }

    /// Picmips a single-channel cosmetic sidecar (`_h` height or `_ao`/`_orm` R-channel occlusion)
    /// and uploads its red channel as a linear `R8Unorm` mip-mapped image (`#362`, `#14`).
    fn upload_sidecar_r8<S: ImageSink + ?Sized>(
        &self,
        images: &mut S,
        sidecar: RgbaImage,
    ) -> Handle<Image> {
        let rgba = self.picmip(sidecar);
        let (w, h) = rgba.dimensions();
        let r8: Vec<u8> = rgba.pixels().map(|p| p[0]).collect();
        images.add_image(self.make_image_from_raw(
            w,
            h,
            r8,
            TextureFormat::R8Unorm,
            false,
            TextureLoadFlags::default(),
        ))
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
            return Some(cached.handle.clone());
        }

        // Prefer local Visual Lab cosmetic PBR sidecar (`<homepath>/etgold_pbr/<path>_n.*` or
        // cosmetic PBR `.pk3` packs, #202, #14), then VFS drop-in override `<path>_n.<ext>`,
        // then class-tuned multi-scale procedural.
        let override_base = format!("{base_key}_n");
        let sidecar_n = self.resolve_sidecar(&base_key, "_n");
        if sidecar_n.is_some() {
            self.sidecar_hits += 1;
        }
        let override_rgba = match sidecar_n {
            Some(img) => Some(img),
            None => self.decode_vfs(vfs, &override_base),
        };
        let handle = if let Some(override_rgba) = override_rgba {
            let rgba = self.picmip(override_rgba);
            let (w, h) = rgba.dimensions();
            images.add_image(self.make_normal_image_from_raw(w, h, rgba.into_raw()))
        } else {
            let owned_pyramid;
            let pyramid = match pyramid {
                Some(p) => p,
                None => {
                    owned_pyramid = self.decode_pbr_pyramid(vfs, texture_path)?;
                    &owned_pyramid
                }
            };
            if self.multiscale_normals && want_height && !self.heights.contains_key(&base_key) {
                let sidecar_h = self.resolve_sidecar(&base_key, "_h");
                let h_handle = if let Some(sidecar_h) = sidecar_h {
                    self.sidecar_hits += 1;
                    self.upload_sidecar_r8(images, sidecar_h)
                } else {
                    let height_img = pyramid.height_map();
                    images.add_image(self.with_mips(height_img))
                };
                self.heights.insert(
                    base_key.clone(),
                    CachedImage {
                        handle: h_handle,
                        generation,
                    },
                );
            }
            let (w, h, raw) = pyramid.normal_rgba(material_class.normal_strength());
            images.add_image(self.make_normal_image_from_raw(w, h, raw))
        };

        self.normals.insert(
            base_key,
            CachedImage {
                handle: handle.clone(),
                generation,
            },
        );
        Some(handle)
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
            return Some(cached.handle.clone());
        }
        if let Some(sidecar_h) = self.resolve_sidecar(&base_key, "_h") {
            self.sidecar_hits += 1;
            let handle = self.upload_sidecar_r8(images, sidecar_h);
            self.heights.insert(
                base_key,
                CachedImage {
                    handle: handle.clone(),
                    generation,
                },
            );
            return Some(handle);
        }
        let height_img = match pyramid {
            Some(pyramid) => pyramid.height_map(),
            None => self.decode_pbr_pyramid(vfs, texture_path)?.height_map(),
        };
        let handle = images.add_image(self.with_mips(height_img));
        self.heights.insert(
            base_key,
            CachedImage {
                handle: handle.clone(),
                generation,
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
            return Some((cached.handle.clone(), cached.has_authored_metallic));
        }

        let sidecar_orm = self.resolve_sidecar(&base_key, "_orm");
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

        let vfs_r = if sidecar_r.is_none() && sidecar_orm.is_none() {
            let override_base = format!("{base_key}_r");
            self.decode_vfs(vfs, &override_base)
        } else {
            None
        };

        let handle = if sidecar_orm.is_none()
            && sidecar_r.is_none()
            && sidecar_m.is_none()
            && vfs_r.is_none()
        {
            // Skip procedural ORM synthesis on matte dielectric surfaces: scalar roughness &
            // metallic on StandardMaterial avoid allocating an extra texture per wall surface.
            if !Self::needs_procedural_orm(base_roughness, metallic) {
                return None;
            }
            let owned_pyramid;
            let pyramid = match pyramid {
                Some(p) => p,
                None => {
                    owned_pyramid = self.decode_pbr_pyramid(vfs, texture_path)?;
                    &owned_pyramid
                }
            };
            let (w, h, raw) = pyramid.roughness_orm_rgba(base_roughness, metallic, material_class);
            images.add_image(self.make_orm_image_from_raw(w, h, raw))
        } else {
            // Only synthesize procedural ORM pixels when an un-overridden channel needs them:
            // - `_m` alone (no `_r`, `_orm`, or VFS `_r`) needs procedural roughness in G.
            // - `_r` alone on a heuristic-metal shader (`metallic > 0.01`) needs procedural B.
            let needs_proc_rough = sidecar_r.is_none() && sidecar_orm.is_none() && vfs_r.is_none();
            let needs_proc_metal = sidecar_m.is_none()
                && sidecar_orm.is_none()
                && sidecar_r.is_some()
                && metallic > 0.01;
            let proc_orm = if needs_proc_rough || needs_proc_metal {
                let owned_pyramid;
                let pyramid = match pyramid {
                    Some(p) => Some(p),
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
                sidecar_orm.as_ref(),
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
            let mr_handle = images.add_image(self.make_orm_image_from_raw(
                w,
                h,
                rgba.into_raw()));

            // When `_orm` is present, wire its R channel as `occlusion_texture` (sharing the GPU
            // image handle) unless an explicit `_ao` sidecar overrides it (`#14`).
            if sidecar_orm.is_some() && !self.occlusions.contains_key(&base_key) {
                let ao_handle = if let Some(sidecar_ao) = self.resolve_sidecar(&base_key, "_ao") {
                    self.sidecar_hits += 1;
                    self.upload_sidecar_r8(images, sidecar_ao)
                } else {
                    mr_handle.clone()
                };
                self.occlusions.insert(
                    base_key,
                    CachedOptionalImage {
                        handle: Some(ao_handle),
                        generation,
                    },
                );
            }
            mr_handle
        };

        self.roughness.insert(
            cache_key,
            CachedRoughness {
                handle: handle.clone(),
                has_authored_metallic,
                generation,
            },
        );
        Some((handle, has_authored_metallic))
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
            return cached.handle.clone();
        }
        if self.sidecar_root.is_none() && self.sidecar_packs.is_none() {
            return None;
        }
        let handle = if let Some(sidecar_ao) = self.resolve_sidecar(&base_key, "_ao") {
            self.sidecar_hits += 1;
            Some(self.upload_sidecar_r8(images, sidecar_ao))
        } else if let Some(sidecar_orm) = self.resolve_sidecar(&base_key, "_orm") {
            self.sidecar_hits += 1;
            Some(self.upload_sidecar_r8(images, sidecar_orm))
        } else {
            None
        };
        self.occlusions.insert(
            base_key,
            CachedOptionalImage {
                handle: handle.clone(),
                generation,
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
