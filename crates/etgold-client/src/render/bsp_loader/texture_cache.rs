//! Map-scoped [`TextureCache`] of decoded diffuse textures (picmip, mip chains, BCn `.dds`
//! pass-through and HD mip streaming, #18, #64, #204).

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::image::ImageSampler;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_shader::{MaterialClass, normalize_shader_name};
use etgold_vfs::Vfs;
use image::RgbaImage;

use super::{
    ImageSink, create_missing_texture_image, decode_rgba_from_vfs, read_vfs_texture_bytes,
};
use crate::render::image_quality::{
    MAX_TEXTURE_DIM, MipFilterMode, PendingStreamRegistration, StreamedMipTail, TextureLoadFlags,
    TextureQuality, apply_picmip, build_normal_texture_image_from_raw,
    build_orm_texture_image_from_raw, build_texture_image_with_filter,
    build_texture_image_with_options, parse_compressed_dds, slice_uncompressed_mip_chain,
    streaming_base_mip_skip,
};
use crate::render::material::Q3EnhancedMaterial;
use crate::render::visual_lab::assets::CosmeticSidecarPacks;

mod pbr;

/// Frames between a map switch / unload and the [`TextureCache`] sweep (#204): long enough for
/// the despawned map's materials to be dropped and release their image handles.
pub(super) const TEXTURE_EVICTION_DELAY_FRAMES: u8 = 3;

/// Stable content signature for a mounted [`Vfs`] based on its paths, `fs_game`, `sv_pure` mode,
/// and active `.pk3` list `(path, checksum)`.
///
/// Using this alongside the `Arc::as_ptr` fast path lets [`TextureCache`], [`CharacterCache`], and
/// [`WeaponAssetCache`] survive VFS rebuilds whose active pak set is unchanged (e.g. reconnects,
/// server map changes with identical paks, or returning to stock maps), while still invalidating
/// immediately whenever a mod, `sv_pure` manifest, or custom map `.pk3` changes.
#[must_use]
pub(crate) fn vfs_content_signature(vfs: &Vfs) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let cfg = vfs.config();
    cfg.base_path.hash(&mut hasher);
    cfg.home_path.hash(&mut hasher);
    cfg.fs_game.hash(&mut hasher);
    vfs.is_pure().hash(&mut hasher);
    for (pak, active) in vfs.pak_statuses() {
        if active {
            pak.path.hash(&mut hasher);
            pak.checksum.hash(&mut hasher);
        }
    }
    hasher.finish() | 1
}

/// `true` when the cache's own clone is the last strong reference to `handle`.
pub(super) fn only_cache_holds(handle: &Handle<Image>) -> bool {
    if let Handle::Strong(strong) = handle {
        Arc::strong_count(strong) <= 1
    } else {
        false
    }
}

#[derive(Clone)]
struct CachedDiffuse {
    handle: Handle<Image>,
    found: bool,
    has_alpha: bool,
    dims: Option<(u32, u32)>,
    /// [`TextureCache::generation`] of the last lookup.
    generation: u32,
    /// Streaming metadata retained so map switches sharing an HD texture re-register it with the
    /// new map's spatial surface bounds (`#18`).
    stream_reg: Option<PendingStreamRegistration>,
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

#[derive(Clone)]
pub(super) struct CachedRoughness {
    handle: Handle<Image>,
    /// `true` when an authored `_m` or `_orm` sidecar supplied the metallic channel (`#14`).
    has_authored_metallic: bool,
    /// [`TextureCache::generation`] of the last lookup.
    generation: u32,
}

#[derive(Clone)]
struct CachedOptionalImage {
    handle: Option<Handle<Image>>,
    /// [`TextureCache::generation`] of the last lookup.
    generation: u32,
}

/// Cache of decoded VFS diffuse textures, drop-in/procedural normal maps, roughness maps,
/// height maps (`#193`), indirect AO maps (`#14`), local cosmetic PBR sidecars (`#202`, `#14`),
/// and the procedural missing-texture checkerboard fallback.
///
/// Textures get CPU mip chains and `r_picmip` downscaling (#64) according to
/// [`TextureCache::quality`] and the per-shader [`TextureLoadFlags`]. Their pixels live only on
/// the GPU after upload (`RenderAssetUsages::RENDER_WORLD`, #204).
///
/// Map-scoped lifetime (#204): every lookup stamps the entry with the current map
/// [`Self::begin_map_generation`]; a few frames after a map switch or unload
/// ([`Self::schedule_eviction`]) entries that the new map never touched and that nothing but the
/// cache references any more are dropped, releasing their VRAM.
#[derive(Resource, Default, Clone)]
pub struct TextureCache {
    diffuse: HashMap<(String, bool, TextureLoadFlags), CachedDiffuse>,
    pub(super) normals: HashMap<String, CachedImage>,
    pub(super) roughness: HashMap<(String, u8, u8, MaterialClass), CachedRoughness>,
    pub(super) heights: HashMap<String, CachedImage>,
    occlusions: HashMap<String, CachedOptionalImage>,
    /// Negative cache (#211): VFS image paths known to be absent (missing textures and `_n` /
    /// `_r` override probes), so they are not probed again with every extension.
    pub(super) missing_paths: HashSet<String>,
    pub(super) missing_fallback: Option<Handle<Image>>,
    /// Active picmip / filtering / anisotropy used for new loads.
    quality: TextureQuality,
    /// Mipmap filter mode (`ClassicBox` for `VisualPreset::Classic`, `LinearHighQuality` for
    /// `ET Gold`, `#18`).
    mip_filter: MipFilterMode,
    /// Whether HD world diffuse textures (`max(w, h) > streaming_base_dim`) start at reduced base
    /// mips and register with [`TextureStreamingState`] (`#18`).
    streaming_enabled: bool,
    /// Distant base-mip dimension cap (`256` or `512`) used when [`Self::streaming_enabled`] is
    /// set (`#18`).
    streaming_base_dim: u32,
    /// Whether the active GPU supports BCn block-compressed textures (`TEXTURE_COMPRESSION_BC`),
    /// enabling direct `.dds` BC7/BC3/BC1/BC5 pass-through without RGBA8 expansion (`#18`).
    supports_bc_compression: bool,
    /// Newly loaded HD textures queued for registration into [`TextureStreamingState`] (`#18`).
    pending_stream_entries: Vec<PendingStreamRegistration>,
    /// Visual Lab (`#193`): whether multi-scale Gaussian normal + height synthesis is enabled.
    multiscale_normals: bool,
    /// Visual Lab (`#202`): optional local cosmetic PBR sidecar root (`<homepath>/etgold_pbr`).
    sidecar_root: Option<std::path::PathBuf>,
    /// Optional cosmetic PBR `.pk3` sidecar packs mounted outside `etgold_vfs::Vfs` (`#14`).
    sidecar_packs: Option<Arc<CosmeticSidecarPacks>>,
    /// Last discovered `(path, byte_len)` signature for `sidecar_packs` so `.pk3`s without PBR
    /// sidecars (e.g. diffuse-only HD packs) are not re-indexed or cache-invalidated on reload.
    sidecar_packs_sig: Vec<(std::path::PathBuf, u64)>,
    /// Visual Lab (`#202`): count of cosmetic sidecar textures resolved on the current map.
    pub(super) sidecar_hits: usize,
    /// Visual Lab (`#193`): whether POM is effectively enabled, i.e. whether POM-eligible
    /// materials get a height map at build time (never with Visual Lab / POM off).
    pom_heights: bool,
    /// Visual Lab (`#193`): POM-eligible materials built without a height map (POM was off) and
    /// their diffuse texture path, generated lazily once POM is switched on
    /// ([`Self::generate_pending_pom_heights`]).
    pom_height_sources: Vec<(AssetId<Q3EnhancedMaterial>, String)>,
    /// Map generation stamped on every lookup (#204).
    generation: u32,
    /// Pointer identity of the [`Vfs`] whose textures are currently cached (0 until first sync).
    vfs_id: usize,
    /// Active-pak content signature of the synced [`Vfs`] (`0` until first sync).
    vfs_sig: u64,
    /// Bumped by [`Self::clear`] so holders of cached handles can rebuild.
    epoch: u32,
    /// Frames left until the scheduled eviction sweep.
    evict_in: Option<u8>,
}

impl TextureCache {
    /// Clear cached handles (picmip change, `vid_restart`, mod directory switch).
    pub fn clear(&mut self) {
        self.diffuse.clear();
        self.normals.clear();
        self.roughness.clear();
        self.heights.clear();
        self.occlusions.clear();
        self.missing_paths.clear();
        self.pending_stream_entries.clear();
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// Clears cached handles whenever the mounted [`Vfs`]'s active pak set changes (mod switch,
    /// `sv_pure` manifest change, or a custom map `.pk3` activating/deactivating), while preserving
    /// decoded textures across VFS rebuilds with identical active paks.
    pub fn sync_vfs(&mut self, vfs: &Arc<Vfs>) {
        let id = Arc::as_ptr(vfs) as usize;
        if self.vfs_id == id {
            return;
        }
        let sig = vfs_content_signature(vfs);
        if self.vfs_sig != 0 && self.vfs_sig != sig {
            self.clear();
        }
        self.vfs_id = id;
        self.vfs_sig = sig;
    }

    /// Number of cached diffuse / normal / roughness / height / occlusion entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.diffuse.len()
            + self.normals.len()
            + self.roughness.len()
            + self.heights.len()
            + self
                .occlusions
                .values()
                .filter(|c| c.handle.is_some())
                .count()
    }

    /// `true` when nothing is cached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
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
    /// references (#204); returns how many entries were evicted.
    pub fn evict_unreferenced(&mut self) -> usize {
        let generation = self.generation;
        let before = self.len();
        self.diffuse
            .retain(|_, c| c.generation == generation || (c.found && !only_cache_holds(&c.handle)));
        let keep = |c: &CachedImage| c.generation == generation || !only_cache_holds(&c.handle);
        self.normals.retain(|_, c| keep(c));
        self.roughness
            .retain(|_, c| c.generation == generation || !only_cache_holds(&c.handle));
        self.heights.retain(|_, c| keep(c));
        self.occlusions.retain(|_, c| {
            c.generation == generation || c.handle.as_ref().is_some_and(|h| !only_cache_holds(h))
        });
        before - self.len()
    }

    /// Copy used by a background map-load worker to decode the textures of a new map (#211).
    /// Existing entries are shared (their handles are cloned), so textures common to both maps
    /// are never decoded twice.
    #[must_use]
    pub fn staging_copy(&self) -> Self {
        let mut copy = self.clone();
        copy.evict_in = None;
        // Workers decode textures only; materials (and their lazy POM sources) are main-thread.
        copy.pom_height_sources = Vec::new();
        copy.pending_stream_entries = Vec::new();
        copy
    }

    /// Adopts the entries a map-load worker decoded into its [`Self::staging_copy`] (their
    /// images must have been committed to `Assets<Image>` by [`StagedImages::commit`]).
    pub fn absorb_staged(&mut self, staged: Self) {
        if staged.vfs_id != self.vfs_id && (self.vfs_sig == 0 || staged.vfs_sig != self.vfs_sig) {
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
            occlusions,
            missing_paths,
            missing_fallback,
            sidecar_hits,
            pending_stream_entries,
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
        merge(
            &mut self.roughness,
            roughness,
            |c| c.generation,
            |c, g| c.generation = g,
        );
        merge(&mut self.heights, heights, image_gen, image_touch);
        merge(
            &mut self.occlusions,
            occlusions,
            |c| c.generation,
            |c, g| c.generation = g,
        );
        self.missing_paths.extend(missing_paths);
        if self.missing_fallback.is_none() {
            self.missing_fallback = missing_fallback;
        }
        self.sidecar_hits = self.sidecar_hits.max(sidecar_hits);
        for reg in pending_stream_entries {
            if !self
                .pending_stream_entries
                .iter()
                .any(|existing| existing.handle.id() == reg.handle.id())
            {
                self.pending_stream_entries.push(reg);
            }
        }
    }

    /// Configures mipmap filter mode (`ClassicBox` vs `LinearHighQuality`), HD texture mip
    /// streaming, and GPU BCn compression pass-through for the next map load (`#18`).
    pub fn configure_mip_and_streaming(
        &mut self,
        mip_filter: MipFilterMode,
        streaming_enabled: bool,
        streaming_base_dim: u32,
        supports_bc_compression: bool,
    ) {
        if self.mip_filter != mip_filter
            || self.streaming_enabled != streaming_enabled
            || self.supports_bc_compression != supports_bc_compression
        {
            self.clear();
        }
        self.mip_filter = mip_filter;
        self.streaming_enabled = streaming_enabled;
        self.streaming_base_dim = streaming_base_dim.max(256);
        self.supports_bc_compression = supports_bc_compression;
    }

    /// Drains pending HD texture streaming registrations collected during map load (`#18`).
    pub fn take_pending_stream_entries(&mut self) -> Vec<PendingStreamRegistration> {
        std::mem::take(&mut self.pending_stream_entries)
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
    /// sampler: the caller must [`Self::clear`] and reload the textures (#204).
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

    /// Applies the active quality's sampler and marks `image` GPU-only (#204).
    fn finish_image(&self, mut image: Image, clamped: bool) -> Image {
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
    fn make_image_from_raw(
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

    /// Builds a GPU-only linear tangent-space normal map, renormalizing mip vectors in `ET Gold`
    /// (`#18`).
    fn make_normal_image_from_raw(&self, width: u32, height: u32, raw: Vec<u8>) -> Image {
        if self.mip_filter == MipFilterMode::LinearHighQuality {
            let (image, _lengths) = build_normal_texture_image_from_raw(width, height, raw, true);
            self.finish_image(image, false)
        } else {
            let flags = TextureLoadFlags::default();
            self.make_image_from_raw(width, height, raw, TextureFormat::Rgba8Unorm, false, flags)
        }
    }

    /// Builds a GPU-only linear glTF ORM map (`#18`).
    fn make_orm_image_from_raw(&self, width: u32, height: u32, raw: Vec<u8>) -> Image {
        if self.mip_filter == MipFilterMode::LinearHighQuality {
            let image = build_orm_texture_image_from_raw(width, height, raw, true, None);
            self.finish_image(image, false)
        } else {
            let flags = TextureLoadFlags::default();
            self.make_image_from_raw(width, height, raw, TextureFormat::Rgba8Unorm, false, flags)
        }
    }

    /// Applies `r_picmip` to a texture loaded with default [`TextureLoadFlags`].
    fn picmip(&self, rgba: RgbaImage) -> RgbaImage {
        apply_picmip(
            rgba,
            TextureLoadFlags::default().picmip_levels(&self.quality),
        )
    }

    /// Uploads a decoded RGBA8 sRGB image (e.g. embedded `.glb` base colour or emissive texture,
    /// #36) with active `r_picmip`, mip chain, and sampler settings.
    pub(crate) fn upload_srgb_rgba(
        &self,
        images: &mut Assets<Image>,
        rgba: RgbaImage,
    ) -> Handle<Image> {
        let rgba = self.picmip(rgba);
        let image = self.make_image(
            &rgba,
            TextureFormat::Rgba8UnormSrgb,
            false,
            TextureLoadFlags::default(),
        );
        images.add(image)
    }

    /// Uploads a decoded RGBA8 linear tangent-space normal map (e.g. embedded `.glb` normal map,
    /// #36) with active `r_picmip`, renormalized mip chain, and sampler settings.
    pub(crate) fn upload_normal_rgba(
        &self,
        images: &mut Assets<Image>,
        rgba: RgbaImage,
    ) -> Handle<Image> {
        let rgba = self.picmip(rgba);
        let (width, height) = rgba.dimensions();
        let image = self.make_normal_image_from_raw(width, height, rgba.into_raw());
        images.add(image)
    }

    /// Uploads a decoded RGBA8 linear ORM / metallic-roughness / occlusion map (e.g. embedded
    /// `.glb` PBR map, #36) with active `r_picmip`, mip chain, and sampler settings.
    pub(crate) fn upload_linear_orm_rgba(
        &self,
        images: &mut Assets<Image>,
        rgba: RgbaImage,
    ) -> Handle<Image> {
        let rgba = self.picmip(rgba);
        let (width, height) = rgba.dimensions();
        let image = self.make_orm_image_from_raw(width, height, rgba.into_raw());
        images.add(image)
    }

    /// Decodes `path` from the VFS, remembering absent paths (#211).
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
    /// `has_alpha` is `true` iff any decoded pixel has `alpha < 255` (`false` for fallback, #354).
    ///
    /// Used for dynamic/prop `.md3`/`.mdm` models that spawn after world streaming registration,
    /// so it loads at full resolution (`allow_streaming = false`, #18).
    pub fn load_diffuse_with_alpha<S: ImageSink + ?Sized>(
        &mut self,
        vfs: &Vfs,
        images: &mut S,
        texture_path: &str,
        clamped: bool,
    ) -> (Handle<Image>, bool) {
        let flags = TextureLoadFlags::default();
        let key = (normalize_shader_name(texture_path), clamped, flags);
        let (handle, _) =
            self.load_diffuse_with_streaming(vfs, images, texture_path, clamped, flags, false);
        let has_alpha = self.diffuse.get(&key).is_some_and(|c| c.has_alpha);
        (handle, has_alpha)
    }

    /// [`Self::load_diffuse`] honouring a shader's `nopicmip` / `nomipmaps` flags, with explicit
    /// opt-in/out for HD distance mip streaming (`allow_streaming = false` for dynamic
    /// models/weapons that should stay full-res, `#18`).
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

        // Fast GPU block-compressed `.dds` (BC7 / BC3 / BC1 / BC5) pass-through (~4× lower VRAM,
        // #18) when supported by the active device. Falls back transparently to RGBA8 decode.
        if self.supports_bc_compression
            && let Some((resolved, bytes)) = read_vfs_texture_bytes(vfs, texture_path)
            && resolved.to_ascii_lowercase().ends_with(".dds")
            && let Some(dds) = parse_compressed_dds(&bytes, true, MAX_TEXTURE_DIM)
            && (flags.mipmaps || dds.mip_level_count == 1)
        {
            let picmip = flags.picmip_levels(&self.quality);
            if let Some((full_w, full_h, full_mips, _)) = dds.slice_from_mip(picmip) {
                let base_skip = if self.streaming_enabled
                    && allow_streaming
                    && flags.mipmaps
                    && flags.allow_picmip
                    && full_mips > 1
                {
                    streaming_base_mip_skip(full_w, full_h, self.streaming_base_dim.max(256))
                } else {
                    0
                };
                let total_skip = picmip.saturating_add(base_skip);
                let has_mips = dds.mip_level_count.saturating_sub(total_skip) > 1;
                let sampler = self.quality.sampler_descriptor(clamped, has_mips);
                if let Some(image) =
                    dds.to_bevy_image(total_skip, sampler, RenderAssetUsages::RENDER_WORLD)
                {
                    let tail = if base_skip > 0 {
                        image.data.as_ref().map(|d| StreamedMipTail {
                            width: image.texture_descriptor.size.width,
                            height: image.texture_descriptor.size.height,
                            mip_level_count: image.texture_descriptor.mip_level_count,
                            format: image.texture_descriptor.format,
                            mip_skip: base_skip,
                            data: Arc::new(d.clone()),
                        })
                    } else {
                        None
                    };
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
                            dims: Some((dds.width, dds.height)),
                            generation,
                            stream_reg,
                        },
                    );
                    return (handle, None);
                }
            }
        }

        let (entry, transient_rgba) = match self.decode_vfs(vfs, texture_path) {
            Some(rgba) => {
                let dims = Some(rgba.dimensions());
                let has_alpha = rgba_has_alpha(&rgba);
                let rgba = apply_picmip(rgba, flags.picmip_levels(&self.quality));
                let base_skip = if self.streaming_enabled
                    && allow_streaming
                    && flags.mipmaps
                    && flags.allow_picmip
                {
                    streaming_base_mip_skip(
                        rgba.width(),
                        rgba.height(),
                        self.streaming_base_dim.max(256),
                    )
                } else {
                    0
                };
                let (image, stream_reg_tail) = if base_skip > 0 {
                    let full_img = build_texture_image_with_filter(
                        &rgba,
                        TextureFormat::Rgba8UnormSrgb,
                        true,
                        clamped,
                        self.mip_filter,
                    );
                    let full_w = full_img.texture_descriptor.size.width;
                    let full_h = full_img.texture_descriptor.size.height;
                    if let Some(full_data) = full_img.data.as_deref()
                        && let Some((sw, sh, smips, sdata)) =
                            slice_uncompressed_mip_chain(full_w, full_h, 4, full_data, base_skip)
                    {
                        let shared_tail = Arc::new(sdata.clone());
                        let mut sliced_img = Image::new_uninit(
                            Extent3d {
                                width: sw,
                                height: sh,
                                depth_or_array_layers: 1,
                            },
                            TextureDimension::D2,
                            TextureFormat::Rgba8UnormSrgb,
                            RenderAssetUsages::RENDER_WORLD,
                        );
                        sliced_img.texture_descriptor.mip_level_count = smips;
                        sliced_img.sampler = ImageSampler::Descriptor(
                            self.quality.sampler_descriptor(clamped, smips > 1),
                        );
                        sliced_img.data = Some(sdata);
                        let tail = StreamedMipTail {
                            width: sw,
                            height: sh,
                            mip_level_count: smips,
                            format: TextureFormat::Rgba8UnormSrgb,
                            mip_skip: base_skip,
                            data: shared_tail,
                        };
                        (sliced_img, Some((full_w, full_h, tail)))
                    } else {
                        (
                            self.make_image(&rgba, TextureFormat::Rgba8UnormSrgb, clamped, flags),
                            None,
                        )
                    }
                } else {
                    (
                        self.make_image(&rgba, TextureFormat::Rgba8UnormSrgb, clamped, flags),
                        None,
                    )
                };
                let handle = images.add_image(image);
                let stream_reg =
                    stream_reg_tail.map(|(full_w, full_h, tail)| PendingStreamRegistration {
                        handle: handle.clone(),
                        vfs_path: texture_path.to_owned(),
                        normalized_key,
                        full_width: full_w,
                        full_height: full_h,
                        format: TextureFormat::Rgba8UnormSrgb,
                        clamped,
                        flags,
                        mip_filter: self.mip_filter,
                        compressed_dds: false,
                        current_mip_skip: base_skip,
                        base_mip_skip: base_skip,
                        demoted_tail: Some(tail),
                    });
                if let Some(ref reg) = stream_reg {
                    self.pending_stream_entries.push(reg.clone());
                }
                (
                    CachedDiffuse {
                        handle,
                        found: true,
                        has_alpha,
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
                    stream_reg: None,
                }
            }
            None => CachedDiffuse {
                handle: self.missing_fallback(images),
                found: false,
                has_alpha: false,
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
