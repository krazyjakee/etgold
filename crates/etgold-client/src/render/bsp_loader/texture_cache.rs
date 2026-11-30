//! BSP & model texture cache (`TextureCache`), off-thread image staging (`StagedImages`),
//! VFS image decoding, and procedural normal/roughness/height generation.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::asset::{AssetHandleProvider, RenderAssetUsages};
use bevy::image::ImageSampler;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_shader::{MaterialClass, normalize_shader_name};
use etgold_vfs::Vfs;
use image::RgbaImage;

use crate::render::image_quality::{
    MAX_TEXTURE_DIM, TextureLoadFlags, TextureQuality, apply_picmip, build_texture_image,
    build_texture_image_from_raw, decode_image_with_limits,
};
use crate::render::material::{
    MultiscaleLuma, Q3EnhancedMaterial, Q3MaterialAnimations, repeating_linear_sampler,
};
use crate::render::visual_lab::resolve_cosmetic_sidecar_image;

/// Supported texture extensions searched in Q3/W:ET priority order.
const TEXTURE_EXTENSIONS: [&str; 5] = ["tga", "jpg", "jpeg", "png", "dds"];

/// [`StagedImages`] on a background map-load worker.
pub trait ImageSink {
    /// Stores `image` and returns its strong handle.
    fn add_image(&mut self, image: Image) -> Handle<Image>;
}

impl ImageSink for Assets<Image> {
    fn add_image(&mut self, image: Image) -> Handle<Image> {
        self.add(image)
    }
}

impl ImageSink for ResMut<'_, Assets<Image>> {
    fn add_image(&mut self, image: Image) -> Handle<Image> {
        self.add(image)
    }
}

/// [`ImageSink`] for map-load workers: reserves [`Assets<Image>`] handles off the main
/// thread and keeps the decoded images until [`Self::commit`] inserts them on the main thread.
pub struct StagedImages {
    pub(super) provider: AssetHandleProvider,
    pub(super) pending: Vec<(Handle<Image>, Image)>,
}

impl StagedImages {
    /// Creates a staging sink reserving handles from `images`.
    #[must_use]
    pub fn new(images: &Assets<Image>) -> Self {
        Self {
            provider: images.get_handle_provider(),
            pending: Vec::new(),
        }
    }

    /// Number of staged images.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// `true` when nothing was staged.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Creates an empty staging sink sharing the same handle provider for parallel worker shards.
    #[must_use]
    pub fn fork(&self) -> Self {
        Self {
            provider: self.provider.clone(),
            pending: Vec::new(),
        }
    }

    /// Appends every staged image from `other` into `self`.
    pub fn extend(&mut self, other: Self) {
        self.pending.extend(other.pending);
    }

    /// Inserts every staged image under its reserved handle.
    pub fn commit(self, images: &mut Assets<Image>) {
        for (handle, image) in self.pending {
            if images.insert(handle.id(), image).is_err() {
                tracing::warn!("staged map image handle expired before upload");
            }
        }
    }
}

impl ImageSink for StagedImages {
    fn add_image(&mut self, image: Image) -> Handle<Image> {
        let handle = self.provider.reserve_handle().typed::<Image>();
        self.pending.push((handle.clone(), image));
        handle
    }
}

/// Frames between a map switch / unload and the [`TextureCache`] sweep: long enough for
/// the despawned map's materials to be dropped and release their image handles.
pub(super) const TEXTURE_EVICTION_DELAY_FRAMES: u8 = 3;

/// `true` when the cache's own clone is the last strong reference to `handle`.
pub(super) fn only_cache_holds(handle: &Handle<Image>) -> bool {
    if let Handle::Strong(strong) = handle {
        Arc::strong_count(strong) <= 1
    } else {
        false
    }
}

#[derive(Clone)]
pub(super) struct CachedDiffuse {
    handle: Handle<Image>,
    found: bool,
    has_alpha: bool,
    dims: Option<(u32, u32)>,
    /// [`TextureCache::generation`] of the last lookup.
    generation: u32,
}

fn rgba_has_alpha(rgba: &RgbaImage) -> bool {
    rgba.as_raw()
        .as_chunks::<4>()
        .0
        .iter()
        .any(|px| px[3] < 255)
}

#[derive(Clone)]
pub(super) struct CachedImage {
    handle: Handle<Image>,
    /// [`TextureCache::generation`] of the last lookup.
    generation: u32,
}

/// Cache of decoded VFS diffuse textures, drop-in/procedural normal maps, roughness maps,
/// height maps, local cosmetic PBR sidecars, and the procedural missing-texture
/// checkerboard fallback.
///
/// Textures get CPU mip chains and `r_picmip` downscaling according to
/// [`TextureCache::quality`] and the per-shader [`TextureLoadFlags`]. Their pixels live only on
/// the GPU after upload (`RenderAssetUsages::RENDER_WORLD`).
///
/// Map-scoped lifetime: every lookup stamps the entry with the current map
/// [`Self::begin_map_generation`]; a few frames after a map switch or unload
/// ([`Self::schedule_eviction`]) entries that the new map never touched and that nothing but the
/// cache references any more are dropped, releasing their VRAM.
#[derive(Resource, Default, Clone)]
pub struct TextureCache {
    pub(super) diffuse: HashMap<(String, bool, TextureLoadFlags), CachedDiffuse>,
    pub(super) normals: HashMap<String, CachedImage>,
    pub(super) roughness: HashMap<(String, u8, u8, MaterialClass), CachedImage>,
    pub(super) heights: HashMap<String, CachedImage>,
    /// Negative cache: VFS image paths known to be absent (missing textures and `_n` /
    /// `_r` override probes), so they are not probed again with every extension.
    pub(super) missing_paths: HashSet<String>,
    pub(super) missing_fallback: Option<Handle<Image>>,
    /// Active picmip / filtering / anisotropy used for new loads.
    pub(super) quality: TextureQuality,
    /// Visual Lab: whether multi-scale Gaussian normal + height synthesis is enabled.
    pub(super) multiscale_normals: bool,
    /// Visual Lab: optional local cosmetic PBR sidecar root (`<homepath>/etgold_pbr`).
    pub(super) sidecar_root: Option<std::path::PathBuf>,
    /// Visual Lab: count of cosmetic sidecar textures resolved on the current map.
    pub(super) sidecar_hits: usize,
    /// Visual Lab: whether POM is effectively enabled, i.e. whether POM-eligible
    /// materials get a height map at build time (never with Visual Lab / POM off).
    pub(super) pom_heights: bool,
    /// Visual Lab: POM-eligible materials built without a height map (POM was off) and
    /// their diffuse texture path, generated lazily once POM is switched on
    /// ([`Self::generate_pending_pom_heights`]).
    pub(super) pom_height_sources: Vec<(AssetId<Q3EnhancedMaterial>, String)>,
    /// Map generation stamped on every lookup.
    pub(super) generation: u32,
    /// Pointer identity of the [`Vfs`] whose textures are currently cached (0 until first sync).
    pub(super) vfs_id: usize,
    /// Bumped by [`Self::clear`] so holders of cached handles can rebuild.
    pub(super) epoch: u32,
    /// Frames left until the scheduled eviction sweep.
    pub(super) evict_in: Option<u8>,
}

impl TextureCache {
    /// Clear cached handles (picmip change, `vid_restart`, mod directory switch).
    pub fn clear(&mut self) {
        self.diffuse.clear();
        self.normals.clear();
        self.roughness.clear();
        self.heights.clear();
        self.missing_paths.clear();
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// Clears cached handles whenever a different [`Vfs`] mount becomes active (mod switch,
    /// `sv_pure` manifest change, or per-map VFS scoping) so textures from one server or custom
    /// map cannot leak into another map.
    pub fn sync_vfs(&mut self, vfs: &Arc<Vfs>) {
        let id = Arc::as_ptr(vfs) as usize;
        if self.vfs_id != id {
            if self.vfs_id != 0 {
                self.clear();
            }
            self.vfs_id = id;
        }
    }

    /// Number of cached diffuse / normal / roughness / height entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.diffuse.len() + self.normals.len() + self.roughness.len() + self.heights.len()
    }

    /// `true` when nothing is cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of cached procedural / drop-in normal and roughness maps.
    #[must_use]
    pub fn pbr_map_count(&self) -> usize {
        self.normals.len() + self.roughness.len()
    }

    /// Incremented whenever [`Self::clear`] drops every handle.
    #[must_use]
    pub const fn epoch(&self) -> u32 {
        self.epoch
    }

    /// Starts a new map generation (map load request or unload): entries not looked up again
    /// become candidates for [`Self::evict_unreferenced`]. Negative lookups are forgotten since
    /// the VFS may have gained paks (downloads) in between.
    pub fn begin_map_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.missing_paths.clear();
        self.pom_height_sources.clear();
    }

    /// Schedules [`Self::evict_unreferenced`] a few frames from now.
    pub fn schedule_eviction(&mut self) {
        self.evict_in = Some(TEXTURE_EVICTION_DELAY_FRAMES);
    }

    /// `true` while an eviction sweep is scheduled.
    #[must_use]
    pub const fn eviction_pending(&self) -> bool {
        self.evict_in.is_some()
    }

    /// Advances the scheduled sweep by one frame; returns the evicted count when it ran.
    pub fn tick_eviction(&mut self) -> Option<usize> {
        let left = self.evict_in?;
        if left > 0 {
            self.evict_in = Some(left - 1);
            return None;
        }
        self.evict_in = None;
        Some(self.evict_unreferenced())
    }

    /// Drops every entry not looked up in the current map generation that only the cache still
    /// references; returns how many entries were evicted.
    pub fn evict_unreferenced(&mut self) -> usize {
        let generation = self.generation;
        let before = self.len();
        self.diffuse
            .retain(|_, c| c.generation == generation || (c.found && !only_cache_holds(&c.handle)));
        let keep = |c: &CachedImage| c.generation == generation || !only_cache_holds(&c.handle);
        self.normals.retain(|_, c| keep(c));
        self.roughness.retain(|_, c| keep(c));
        self.heights.retain(|_, c| keep(c));
        before - self.len()
    }

    /// Copy used by a background map-load worker to decode the textures of a new map.
    /// Existing entries are shared (their handles are cloned), so textures common to both maps
    /// are never decoded twice.
    #[must_use]
    pub fn staging_copy(&self) -> Self {
        let mut copy = self.clone();
        copy.evict_in = None;
        // Workers decode textures only; materials (and their lazy POM sources) are main-thread.
        copy.pom_height_sources = Vec::new();
        copy
    }

    /// Adopts the entries a map-load worker decoded into its [`Self::staging_copy`] (their
    /// images must have been committed to `Assets<Image>` by [`StagedImages::commit`]).
    pub fn absorb_staged(&mut self, staged: Self) {
        if staged.vfs_id != self.vfs_id {
            return;
        }
        fn merge<K: std::hash::Hash + Eq, V>(
            dst: &mut HashMap<K, V>,
            src: HashMap<K, V>,
            generation: impl Fn(&V) -> u32,
            touch: impl Fn(&mut V, u32),
        ) {
            for (key, value) in src {
                match dst.entry(key) {
                    std::collections::hash_map::Entry::Occupied(mut slot) => {
                        let newest = generation(slot.get()).max(generation(&value));
                        touch(slot.get_mut(), newest);
                    }
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(value);
                    }
                }
            }
        }
        let Self {
            diffuse,
            normals,
            roughness,
            heights,
            missing_paths,
            missing_fallback,
            sidecar_hits,
            ..
        } = staged;
        merge(
            &mut self.diffuse,
            diffuse,
            |c| c.generation,
            |c, g| c.generation = g,
        );
        let image_gen = |c: &CachedImage| c.generation;
        let image_touch = |c: &mut CachedImage, g: u32| c.generation = g;
        merge(&mut self.normals, normals, image_gen, image_touch);
        merge(&mut self.roughness, roughness, image_gen, image_touch);
        merge(&mut self.heights, heights, image_gen, image_touch);
        self.missing_paths.extend(missing_paths);
        if self.missing_fallback.is_none() {
            self.missing_fallback = missing_fallback;
        }
        self.sidecar_hits = self.sidecar_hits.max(sidecar_hits);
    }

    /// Configures Visual Lab PBR generation & local cosmetic sidecar options for the next map load.
    pub fn configure_visual_lab(
        &mut self,
        multiscale_normals: bool,
        sidecar_root: Option<std::path::PathBuf>,
    ) {
        if self.multiscale_normals != multiscale_normals || self.sidecar_root != sidecar_root {
            self.normals.clear();
            self.roughness.clear();
            self.heights.clear();
            self.multiscale_normals = multiscale_normals;
            self.sidecar_root = sidecar_root;
        }
        self.sidecar_hits = 0;
    }

    /// Sets whether POM is effectively enabled: only then do POM-eligible materials get
    /// a height map at build time. With POM off, eligible materials are remembered instead and
    /// their height maps are generated lazily if POM is switched on later.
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
    /// pending POM-eligible materials and attaches them, so switching `r_expPom` on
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

    /// Count of cosmetic PBR sidecar textures resolved on the most recently loaded map.
    #[must_use]
    pub const fn sidecar_hits(&self) -> usize {
        self.sidecar_hits
    }

    /// Returns cached `(width, height)` dimensions of a diffuse texture, if known.
    #[must_use]
    pub fn cached_diffuse_dims(
        &self,
        texture_path: &str,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> Option<(u32, u32)> {
        let key = (normalize_shader_name(texture_path), clamped, flags);
        self.diffuse.get(&key).and_then(|c| c.dims)
    }

    /// Active texture quality.
    #[must_use]
    pub fn quality(&self) -> TextureQuality {
        self.quality
    }

    /// Updates the texture quality. A new `r_picmip` drops cached textures so the next map
    /// load decodes them at the new size (latched, like ET); filter / anisotropy changes are
    /// applied to every cached texture immediately.
    ///
    /// Returns `false` when some cached texture already lives only on the GPU and kept its old
    /// sampler: the caller must [`Self::clear`] and reload the textures.
    pub fn set_quality(&mut self, quality: TextureQuality, images: &mut Assets<Image>) -> bool {
        if quality == self.quality {
            return true;
        }
        let picmip_changed = quality.picmip != self.quality.picmip;
        self.quality = quality;
        if picmip_changed {
            self.clear();
            return true;
        }
        let handles: Vec<Handle<Image>> = self
            .diffuse
            .values()
            .map(|c| c.handle.clone())
            .chain(self.normals.values().map(|c| c.handle.clone()))
            .chain(self.roughness.values().map(|c| c.handle.clone()))
            .chain(self.heights.values().map(|c| c.handle.clone()))
            .collect();
        let mut all_retuned = true;
        for handle in handles {
            if Some(&handle) == self.missing_fallback.as_ref() {
                continue;
            }
            // Inspect first: `get_mut` on a GPU-only image would queue a failing re-extraction.
            if images
                .get(&handle)
                .is_some_and(|image| image.data.is_none())
            {
                all_retuned = false;
                continue;
            }
            if let Some(mut image) = images.get_mut(&handle) {
                quality.retune_image_sampler(&mut image);
            }
        }
        all_retuned
    }

    /// Builds a GPU-only image (with mip chain unless `flags.mipmaps` is off) and sampler.
    fn make_image(
        &self,
        rgba: &RgbaImage,
        format: TextureFormat,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> Image {
        let mut image = build_texture_image(rgba, format, flags.mipmaps);
        let has_mips = image.texture_descriptor.mip_level_count > 1;
        image.sampler =
            ImageSampler::Descriptor(self.quality.sampler_descriptor(clamped, has_mips));
        image.asset_usage = RenderAssetUsages::RENDER_WORLD;
        image
    }

    /// Builds a GPU-only image from owned RGBA8 bytes without cloning level 0.
    fn make_image_from_raw(
        &self,
        width: u32,
        height: u32,
        raw: Vec<u8>,
        format: TextureFormat,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> Image {
        let mut image = build_texture_image_from_raw(width, height, raw, format, flags.mipmaps);
        let has_mips = image.texture_descriptor.mip_level_count > 1;
        image.sampler =
            ImageSampler::Descriptor(self.quality.sampler_descriptor(clamped, has_mips));
        image.asset_usage = RenderAssetUsages::RENDER_WORLD;
        image
    }

    /// Decodes `path` from the VFS, remembering absent paths.
    fn decode_vfs(&mut self, vfs: &Vfs, path: &str) -> Option<RgbaImage> {
        let key = path.trim().replace('\\', "/").to_ascii_lowercase();
        if self.missing_paths.contains(&key) {
            return None;
        }
        let decoded = decode_rgba_from_vfs(vfs, path);
        if decoded.is_none() {
            self.missing_paths.insert(key);
        }
        decoded
    }

    /// Decodes the picmipped source image procedural PBR maps of `texture_path` derive from
    /// (decoded once and shared by the normal, roughness and height maps).
    pub fn decode_pbr_source(&mut self, vfs: &Vfs, texture_path: &str) -> Option<RgbaImage> {
        let raw = self.decode_vfs(vfs, texture_path)?;
        Some(apply_picmip(
            raw,
            TextureLoadFlags::default().picmip_levels(&self.quality),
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
        want_height: bool,
    ) -> bool {
        self.pbr_maps_missing_for_class(
            texture_path,
            base_roughness,
            metallic,
            MaterialClass::Generic,
            want_height,
        )
    }

    /// Class-aware [`Self::pbr_maps_missing`] used by [`load_shader_textures`].
    #[must_use]
    pub fn pbr_maps_missing_for_class(
        &self,
        texture_path: &str,
        base_roughness: f32,
        metallic: f32,
        material_class: MaterialClass,
        want_height: bool,
    ) -> bool {
        let base_key = normalize_shader_name(texture_path);
        !self.normals.contains_key(&base_key)
            || !self.roughness.contains_key(&roughness_key(
                base_key.clone(),
                base_roughness,
                metallic,
                material_class,
            ))
            || (want_height && !self.heights.contains_key(&base_key))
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
        self.load_diffuse_with(
            vfs,
            images,
            texture_path,
            clamped,
            TextureLoadFlags::default(),
        )
    }

    /// Load and cache a diffuse texture from `Vfs`, returning `(Handle<Image>, has_alpha)` where
    /// `has_alpha` is `true` iff any decoded pixel has `alpha < 255` (`false` for fallback).
    pub fn load_diffuse_with_alpha<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        clamped: bool,
    ) -> (Handle<Image>, bool) {
        let flags = TextureLoadFlags::default();
        let key = (normalize_shader_name(texture_path), clamped, flags);
        let (handle, _) = self.load_diffuse_with(vfs, images, texture_path, clamped, flags);
        let has_alpha = self.diffuse.get(&key).is_some_and(|c| c.has_alpha);
        (handle, has_alpha)
    }

    /// [`Self::load_diffuse`] honouring a shader's `nopicmip` / `nomipmaps` flags.
    pub fn load_diffuse_with<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        clamped: bool,
        flags: TextureLoadFlags,
    ) -> (Handle<Image>, Option<Arc<RgbaImage>>) {
        let key = (normalize_shader_name(texture_path), clamped, flags);
        let generation = self.generation;
        if let Some(cached) = self.diffuse.get_mut(&key) {
            cached.generation = generation;
            return (cached.handle.clone(), None);
        }

        let (entry, transient_rgba) = match self.decode_vfs(vfs, texture_path) {
            Some(rgba) => {
                let dims = Some(rgba.dimensions());
                let has_alpha = rgba_has_alpha(&rgba);
                let rgba = apply_picmip(rgba, flags.picmip_levels(&self.quality));
                let image = self.make_image(&rgba, TextureFormat::Rgba8UnormSrgb, clamped, flags);
                (
                    CachedDiffuse {
                        handle: images.add_image(image),
                        found: true,
                        has_alpha,
                        dims,
                        generation,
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
                        dims: None,
                        generation,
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
                    dims: Some((w, h)),
                    generation,
                }
            }
            None => CachedDiffuse {
                handle: self.missing_fallback(images),
                found: false,
                has_alpha: false,
                dims: None,
                generation,
            },
        };
        let found_handle = entry.found.then(|| entry.handle.clone());
        self.diffuse.insert(key, entry);
        found_handle
    }

    /// Picmips a `_h` height sidecar and uploads it as a 1-channel `R8Unorm` mip-mapped image.
    fn upload_sidecar_height<S: ImageSink + ?Sized>(
        &self,
        images: &mut S,
        sidecar_h: RgbaImage,
    ) -> Handle<Image> {
        let rgba = apply_picmip(
            sidecar_h,
            TextureLoadFlags::default().picmip_levels(&self.quality),
        );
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
    /// and cache a procedural multi-scale normal map from `diffuse_rgba`.
    ///
    /// When `want_height` is `false` (POM off or non-POM surface), skips generating, uploading,
    /// and caching the procedural height map.
    pub fn load_or_generate_normal<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
        want_height: bool,
    ) -> Option<Handle<Image>> {
        self.load_or_generate_normal_for_class(
            vfs,
            images,
            texture_path,
            diffuse_rgba,
            MaterialClass::Generic,
            want_height,
        )
    }

    /// Class-aware [`Self::load_or_generate_normal`] scaling multi-scale procedural normal relief
    /// by [`MaterialClass::normal_strength`].
    pub fn load_or_generate_normal_for_class<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
        material_class: MaterialClass,
        want_height: bool,
    ) -> Option<Handle<Image>> {
        self.load_or_generate_normal_with_pyramid(
            vfs,
            images,
            texture_path,
            diffuse_rgba,
            material_class,
            want_height,
            &mut None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn load_or_generate_normal_with_pyramid<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
        material_class: MaterialClass,
        want_height: bool,
        pyramid: &mut Option<MultiscaleLuma>,
    ) -> Option<Handle<Image>> {
        let base_key = normalize_shader_name(texture_path);
        let generation = self.generation;
        if let Some(cached) = self.normals.get_mut(&base_key) {
            cached.generation = generation;
            return Some(cached.handle.clone());
        }

        // Prefer local Visual Lab cosmetic PBR sidecar (`<homepath>/etgold_pbr/<path>_n.*`),
        // then VFS drop-in override `<path>_n.<ext>`, then class-tuned multi-scale procedural.
        let override_base = format!("{base_key}_n");
        let sidecar_n = self
            .sidecar_root
            .as_deref()
            .and_then(|root| resolve_cosmetic_sidecar_image(root, &base_key, "_n"));
        if sidecar_n.is_some() {
            self.sidecar_hits += 1;
        }
        let override_rgba = match sidecar_n {
            Some(img) => Some(img),
            None => self.decode_vfs(vfs, &override_base),
        };
        let handle = if let Some(override_rgba) = override_rgba {
            let rgba = apply_picmip(
                override_rgba,
                TextureLoadFlags::default().picmip_levels(&self.quality),
            );
            let (w, h) = rgba.dimensions();
            images.add_image(self.make_image_from_raw(
                w,
                h,
                rgba.into_raw(),
                TextureFormat::Rgba8Unorm,
                false,
                TextureLoadFlags::default(),
            ))
        } else {
            let decoded_fallback;
            let rgba = match diffuse_rgba {
                Some(r) => r,
                None => {
                    decoded_fallback = self.decode_pbr_source(vfs, texture_path)?;
                    &decoded_fallback
                }
            };
            let luma = pyramid.get_or_insert_with(|| MultiscaleLuma::from_diffuse(rgba));
            if self.multiscale_normals && want_height && !self.heights.contains_key(&base_key) {
                let sidecar_h = self
                    .sidecar_root
                    .as_deref()
                    .and_then(|root| resolve_cosmetic_sidecar_image(root, &base_key, "_h"));
                let h_handle = if let Some(sidecar_h) = sidecar_h {
                    self.sidecar_hits += 1;
                    self.upload_sidecar_height(images, sidecar_h)
                } else {
                    let height_img = luma.height_map();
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
            let (w, h, raw) = luma.normal_rgba(material_class.normal_strength());
            images.add_image(self.make_image_from_raw(
                w,
                h,
                raw,
                TextureFormat::Rgba8Unorm,
                false,
                TextureLoadFlags::default(),
            ))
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

    /// Loads an optional cosmetic height map (`_h` sidecar `#202`, or multi-scale height `#193`)
    /// as a 1-channel `R8Unorm` texture.
    pub fn load_or_generate_height<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
    ) -> Option<Handle<Image>> {
        self.load_or_generate_height_with_pyramid(
            vfs,
            images,
            texture_path,
            diffuse_rgba,
            &mut None,
        )
    }

    pub(crate) fn load_or_generate_height_with_pyramid<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
        pyramid: &mut Option<MultiscaleLuma>,
    ) -> Option<Handle<Image>> {
        let base_key = normalize_shader_name(texture_path);
        let generation = self.generation;
        if let Some(cached) = self.heights.get_mut(&base_key) {
            cached.generation = generation;
            return Some(cached.handle.clone());
        }
        if let Some(sidecar_h) = self
            .sidecar_root
            .as_deref()
            .and_then(|root| resolve_cosmetic_sidecar_image(root, &base_key, "_h"))
        {
            self.sidecar_hits += 1;
            let handle = self.upload_sidecar_height(images, sidecar_h);
            self.heights.insert(
                base_key,
                CachedImage {
                    handle: handle.clone(),
                    generation,
                },
            );
            return Some(handle);
        }
        let decoded_fallback;
        let rgba = match diffuse_rgba {
            Some(r) => r,
            None => {
                decoded_fallback = self.decode_pbr_source(vfs, texture_path)?;
                &decoded_fallback
            }
        };
        let luma = pyramid.get_or_insert_with(|| MultiscaleLuma::from_diffuse(rgba));
        let height_img = luma.height_map();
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

    /// Load a drop-in roughness map (`<base>_r.<ext>`) from VFS or generate and cache a procedural
    /// metallic-roughness texture from `diffuse_rgba` and PBR hints.
    pub fn load_or_generate_roughness<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
        base_roughness: f32,
        metallic: f32,
    ) -> Option<Handle<Image>> {
        self.load_or_generate_roughness_for_class(
            vfs,
            images,
            texture_path,
            diffuse_rgba,
            base_roughness,
            metallic,
            MaterialClass::Generic,
        )
    }

    /// Class-aware [`Self::load_or_generate_roughness`] using [`MaterialClass::roughness_range`]
    /// and local contrast/edge variance.
    #[allow(clippy::too_many_arguments)]
    pub fn load_or_generate_roughness_for_class<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
        base_roughness: f32,
        metallic: f32,
        material_class: MaterialClass,
    ) -> Option<Handle<Image>> {
        self.load_or_generate_roughness_with_pyramid(
            vfs,
            images,
            texture_path,
            diffuse_rgba,
            base_roughness,
            metallic,
            material_class,
            &mut None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn load_or_generate_roughness_with_pyramid<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        diffuse_rgba: Option<&RgbaImage>,
        base_roughness: f32,
        metallic: f32,
        material_class: MaterialClass,
        pyramid: &mut Option<MultiscaleLuma>,
    ) -> Option<Handle<Image>> {
        let base_key = normalize_shader_name(texture_path);
        let cache_key = roughness_key(base_key.clone(), base_roughness, metallic, material_class);
        let generation = self.generation;
        if let Some(cached) = self.roughness.get_mut(&cache_key) {
            cached.generation = generation;
            return Some(cached.handle.clone());
        }

        let override_base = format!("{base_key}_r");
        let sidecar_r = self
            .sidecar_root
            .as_deref()
            .and_then(|root| resolve_cosmetic_sidecar_image(root, &base_key, "_r"));
        let sidecar_m = self
            .sidecar_root
            .as_deref()
            .and_then(|root| resolve_cosmetic_sidecar_image(root, &base_key, "_m"));
        if sidecar_r.is_some() {
            self.sidecar_hits += 1;
        }
        if sidecar_m.is_some() {
            self.sidecar_hits += 1;
        }
        let override_rgba = match sidecar_r {
            Some(img) => Some(img),
            None => self.decode_vfs(vfs, &override_base),
        };
        let handle = if let Some(mut override_rgba) = override_rgba {
            // Combine optional cosmetic `_m` metallic sidecar into glTF/Bevy B channel.
            if let Some(m_img) = sidecar_m {
                let (rw, rh) = override_rgba.dimensions();
                let m_resized = if m_img.dimensions() == (rw, rh) {
                    m_img
                } else {
                    image::imageops::resize(&m_img, rw, rh, image::imageops::FilterType::Triangle)
                };
                for (r_px, m_px) in override_rgba.pixels_mut().zip(m_resized.pixels()) {
                    r_px[2] = m_px[0];
                }
            }
            let rgba = apply_picmip(
                override_rgba,
                TextureLoadFlags::default().picmip_levels(&self.quality),
            );
            let (w, h) = rgba.dimensions();
            images.add_image(self.make_image_from_raw(
                w,
                h,
                rgba.into_raw(),
                TextureFormat::Rgba8Unorm,
                false,
                TextureLoadFlags::default(),
            ))
        } else {
            let decoded_fallback;
            let rgba = match diffuse_rgba {
                Some(r) => r,
                None => {
                    decoded_fallback = self.decode_pbr_source(vfs, texture_path)?;
                    &decoded_fallback
                }
            };
            let luma = pyramid.get_or_insert_with(|| MultiscaleLuma::from_diffuse(rgba));
            let (w, h, raw) = luma.roughness_orm_rgba(base_roughness, metallic, material_class);
            images.add_image(self.make_image_from_raw(
                w,
                h,
                raw,
                TextureFormat::Rgba8Unorm,
                false,
                TextureLoadFlags::default(),
            ))
        };

        self.roughness.insert(
            cache_key,
            CachedImage {
                handle: handle.clone(),
                generation,
            },
        );
        Some(handle)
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

/// Procedurally generate a 64×64 high-contrast magenta / charcoal checkerboard fallback [`Image`].
#[must_use]
pub fn create_missing_texture_image() -> Image {
    const SIZE: u32 = 64;
    const CELL: u32 = 8;
    const MAGENTA: [u8; 4] = [255, 0, 220, 255];
    const CHARCOAL: [u8; 4] = [30, 30, 36, 255];

    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let even = ((x / CELL) + (y / CELL)).is_multiple_of(2);
            data.extend_from_slice(if even { &MAGENTA } else { &CHARCOAL });
        }
    }

    let mut image = Image::new(
        Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    image.sampler = repeating_linear_sampler("etgold_missing_checkerboard");
    image
}

/// Attempt to read and decode an image (`.tga`, `.jpg`, `.jpeg`, `.png`, `.dds`) from `Vfs`.
///
/// Resolves across VFS layers in precedence order first so higher-priority paks (such as HD
/// texture packs or mods shipping `.jpg` overrides for stock `.tga` textures) always win over
/// lower-priority paks, while ties within the same layer prefer the requested extension and then
/// [`TEXTURE_EXTENSIONS`].
pub(crate) fn decode_rgba_from_vfs(vfs: &Vfs, path: &str) -> Option<RgbaImage> {
    let trimmed = path.trim().replace('\\', "/");
    if trimmed.is_empty() || trimmed.starts_with('$') {
        return None;
    }

    let stem = normalize_shader_name(&trimmed);
    let mut candidates = Vec::with_capacity(TEXTURE_EXTENSIONS.len() + 1);
    if trimmed.contains('.') {
        candidates.push(trimmed.clone());
    }
    for ext in TEXTURE_EXTENSIONS {
        let candidate = format!("{stem}.{ext}");
        if !candidates
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&candidate))
        {
            candidates.push(candidate);
        }
    }

    // Prefer highest-precedence VFS layer across all candidate extensions.
    let failed_candidate: Option<String> = match vfs.read_first_by_layer_precedence(&candidates) {
        Ok((resolved, bytes)) => {
            if let Some(rgba) = decode_image_with_limits(&bytes, resolved, MAX_TEXTURE_DIM) {
                return Some(rgba);
            }
            Some(resolved.to_owned())
        }
        Err(etgold_vfs::VfsError::NotFound(_) | etgold_vfs::VfsError::PureViolation(_)) => {
            return None;
        }
        Err(_) => None,
    };

    // Fallback: only if a winning override existed in VFS but failed to read or decode, try the
    // remaining candidates so a malformed override degrades gracefully to another extension
    // without re-probing missing textures across all 5 extensions.
    for candidate in &candidates {
        if failed_candidate
            .as_deref()
            .is_some_and(|failed| failed.eq_ignore_ascii_case(candidate))
        {
            continue;
        }
        if vfs.exists(candidate)
            && let Ok(bytes) = vfs.read_bytes(candidate)
            && let Some(rgba) = decode_image_with_limits(&bytes, candidate, MAX_TEXTURE_DIM)
        {
            return Some(rgba);
        }
    }

    None
}

/// eviction sweep after a map switch or unload.
pub fn evict_stale_map_textures_system(
    mut texture_cache: ResMut<TextureCache>,
    mut animations: ResMut<Q3MaterialAnimations>,
    materials: Res<Assets<Q3EnhancedMaterial>>,
) {
    if !texture_cache.eviction_pending() {
        return;
    }
    // Registered animations hold their `animMap` frame handles: drop those of dead materials
    // first so their textures become evictable.
    if animations
        .entries
        .keys()
        .any(|id| materials.get(*id).is_none())
    {
        animations
            .entries
            .retain(|id, _| materials.get(*id).is_some());
    }
    if let Some(evicted) = texture_cache.tick_eviction()
        && evicted > 0
    {
        tracing::debug!(
            evicted,
            remaining = texture_cache.len(),
            "evicted textures unused by the current map"
        );
    }
}
