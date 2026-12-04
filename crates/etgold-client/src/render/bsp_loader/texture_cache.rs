//! Map-scoped [`TextureCache`] of decoded diffuse textures (picmip, mip chains, BCn `.dds`
//! pass-through and HD mip streaming, #18, #64, #204).

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::image::ImageSampler;
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use etgold_shader::{MaterialClass, normalize_shader_name};
use etgold_vfs::Vfs;
use image::RgbaImage;

use super::{
    ImageSink, create_missing_texture_image, decode_rgba, decode_rgba_from_vfs,
    read_vfs_texture_bytes,
};
use crate::render::image_quality::{
    CACHED_TEX_FLAG_COMPRESSED_DDS, CACHED_TEX_FLAG_HAS_ALPHA, CachedTextureKind, MAX_TEXTURE_DIM,
    MipFilterMode, NormalMipLengths, PendingStreamRegistration, STREAMING_COLD_TAIL_BUDGET_BYTES,
    StreamedMipTail, TextureDiskCacheKey, TextureLoadFlags, TextureQuality, apply_picmip,
    build_downsampled_rgba_mip_image, build_normal_texture_image_from_raw,
    build_orm_texture_image_from_raw, build_texture_image_with_filter,
    build_texture_image_with_options, estimate_texture_vram_bytes, load_cached_texture,
    max_dim_cap_skips, parse_compressed_dds, save_cached_texture_slice, streaming_base_mip_skip,
    texture_disk_cache_dir, texture_disk_cache_path,
};
use crate::render::material::Q3EnhancedMaterial;
use crate::render::visual_lab::assets::CosmeticSidecarPacks;

mod pbr;

/// Frames between a map switch / unload and the [`TextureCache`] sweep (#204): long enough for
/// the despawned map's materials to be dropped and release their image handles.
pub(super) const TEXTURE_EVICTION_DELAY_FRAMES: u8 = 3;

/// Stable content signature for a mounted [`Vfs`] based on its paths, `fs_game`, `fs_basegame`,
/// `sv_pure` mode, and ordered active layers ([`Vfs::active_layer_signature`], #108).
///
/// Using this alongside the `Arc::as_ptr` fast path lets [`TextureCache`], [`CharacterCache`], and
/// [`WeaponAssetCache`] survive [`Vfs::rescoped`] map changes whose active layer stack is
/// unchanged, while still invalidating immediately whenever a mod, `sv_pure` manifest, or custom
/// map `.pk3` changes.
#[must_use]
pub(crate) fn vfs_content_signature(vfs: &Vfs) -> u64 {
    vfs.active_layer_signature()
}

/// Estimates GPU VRAM bytes occupied by a finalized [`Image`] (`#120`).
pub(super) fn image_vram_bytes(image: &Image) -> u64 {
    estimate_texture_vram_bytes(
        image.texture_descriptor.size.width,
        image.texture_descriptor.size.height,
        image.texture_descriptor.format,
        image.texture_descriptor.mip_level_count > 1,
        0,
    )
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
    pub(super) handle: Handle<Image>,
    /// [`TextureCache::generation`] of the last lookup.
    pub(super) generation: u32,
    /// Estimated non-streamed GPU VRAM bytes (`0` when tracked by `TextureStreamingState`, #120).
    pub(super) vram_bytes: u64,
    /// Streaming metadata retained so map switches re-register HD PBR sidecars (#120).
    pub(super) stream_reg: Option<PendingStreamRegistration>,
}

#[derive(Clone)]
pub(super) struct CachedRoughness {
    pub(super) handle: Handle<Image>,
    /// `true` when an authored `_m` or `_orm` sidecar supplied the metallic channel (`#14`).
    pub(super) has_authored_metallic: bool,
    /// [`TextureCache::generation`] of the last lookup.
    pub(super) generation: u32,
    /// Estimated non-streamed GPU VRAM bytes (`0` when tracked by `TextureStreamingState`, #120).
    pub(super) vram_bytes: u64,
    /// Streaming metadata retained so map switches re-register HD PBR sidecars (#120).
    pub(super) stream_reg: Option<PendingStreamRegistration>,
}

#[derive(Clone)]
pub(super) struct CachedOptionalImage {
    pub(super) handle: Option<Handle<Image>>,
    /// [`TextureCache::generation`] of the last lookup.
    pub(super) generation: u32,
    /// Estimated non-streamed GPU VRAM bytes (`0` when absent, streamed, or shared with ORM, #120).
    pub(super) vram_bytes: u64,
    /// Streaming metadata retained so map switches re-register HD PBR sidecars (#120).
    pub(super) stream_reg: Option<PendingStreamRegistration>,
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
    /// Cached sum of non-streamed PBR VRAM bytes (`normals`, `roughness`, `heights`, `occlusions`)
    /// synced into [`TextureStreamingState`] against `r_textureVramBudgetMb` (#120).
    pub(super) fixed_pbr_vram_bytes: u64,
    /// Transient single-entry handoff of [`NormalMipLengths`] from `load_or_generate_normal` into
    /// the immediately following `load_or_generate_roughness` call for Toksvig AA (#18, #120).
    pub(super) last_normal_lengths: Option<(String, NormalMipLengths)>,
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
    /// Optional persistent on-disk processed-texture cache directory (`<fs_homepath>/cache/textures`
    /// #112). Populated automatically from `vfs.config().home_path` in [`Self::sync_vfs`] unless
    /// explicitly overridden via [`Self::set_disk_cache_dir`].
    pub(super) disk_cache_dir: Option<std::path::PathBuf>,
    /// `true` when [`Self::set_disk_cache_dir`] explicitly configured or disabled the disk cache.
    disk_cache_override: bool,
    /// Cumulative in-memory cold-tail bytes allocated for streamed textures (bounded by
    /// [`STREAMING_COLD_TAIL_BUDGET_BYTES`] so workers never allocate throwaway clones, #112).
    pub(super) cold_tail_bytes: usize,
    /// Counts actual VFS texture reads/probes in unit tests so single-read and negative-cache
    /// guarantees can be verified directly (#110).
    #[cfg(test)]
    pub(super) vfs_texture_reads: usize,
}

impl TextureCache {
    /// Explicitly configures (or disables with `None`) the persistent on-disk processed-texture
    /// cache directory (`<fs_homepath>/cache/textures`, #112).
    pub fn set_disk_cache_dir(&mut self, dir: Option<std::path::PathBuf>) {
        self.disk_cache_dir = dir;
        self.disk_cache_override = true;
    }

    /// Active persistent on-disk processed-texture cache directory, if configured (#112).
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
    /// [`STREAMING_COLD_TAIL_BUDGET_BYTES`] (#112).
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

    /// Clear cached handles (picmip change, `vid_restart`, mod directory switch).
    pub fn clear(&mut self) {
        self.diffuse.clear();
        self.normals.clear();
        self.roughness.clear();
        self.heights.clear();
        self.occlusions.clear();
        self.missing_paths.clear();
        self.pending_stream_entries.clear();
        self.fixed_pbr_vram_bytes = 0;
        self.last_normal_lengths = None;
        self.cold_tail_bytes = 0;
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// Total estimated GPU VRAM bytes occupied by non-streamed PBR maps (procedural normal, ORM,
    /// height, and sub-threshold sidecars) currently cached (#120).
    #[must_use]
    pub const fn fixed_pbr_vram_bytes(&self) -> u64 {
        self.fixed_pbr_vram_bytes
    }

    pub(super) fn recompute_fixed_pbr_vram_bytes(&mut self) {
        let mut total = 0u64;
        for c in self.normals.values() {
            total = total.saturating_add(c.vram_bytes);
        }
        for c in self.roughness.values() {
            total = total.saturating_add(c.vram_bytes);
        }
        for c in self.heights.values() {
            total = total.saturating_add(c.vram_bytes);
        }
        for c in self.occlusions.values() {
            total = total.saturating_add(c.vram_bytes);
        }
        self.fixed_pbr_vram_bytes = total;
    }

    /// Clears cached handles whenever the mounted [`Vfs`]'s active pak set changes (mod switch,
    /// `sv_pure` manifest change, or a custom map `.pk3` activating/deactivating), while preserving
    /// decoded textures across VFS rebuilds with identical active paks.
    pub fn sync_vfs(&mut self, vfs: &Arc<Vfs>) {
        if !self.disk_cache_override {
            self.disk_cache_dir = texture_disk_cache_dir(&vfs.config().home_path);
        }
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
        self.last_normal_lengths = None;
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
        self.recompute_fixed_pbr_vram_bytes();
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
        copy.last_normal_lengths = None;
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
            cold_tail_bytes,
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
        self.cold_tail_bytes = self.cold_tail_bytes.max(cold_tail_bytes);
        self.recompute_fixed_pbr_vram_bytes();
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
    /// streaming, and GPU BCn compression pass-through for the next map load (`#18`, `#120`).
    pub fn configure_mip_and_streaming(
        &mut self,
        mip_filter: MipFilterMode,
        streaming_enabled: bool,
        streaming_base_dim: u32,
        supports_bc_compression: bool,
    ) {
        let next_base_dim = streaming_base_dim.max(256);
        let pbr_dim_changed = self.streaming_base_dim != 0
            && self.streaming_base_dim.clamp(256, 512) != next_base_dim.clamp(256, 512);
        if self.mip_filter != mip_filter
            || self.streaming_enabled != streaming_enabled
            || self.supports_bc_compression != supports_bc_compression
        {
            self.clear();
        } else if pbr_dim_changed {
            self.normals.clear();
            self.roughness.clear();
            self.heights.clear();
            self.occlusions.clear();
            self.fixed_pbr_vram_bytes = 0;
            self.last_normal_lengths = None;
        }
        self.mip_filter = mip_filter;
        self.streaming_enabled = streaming_enabled;
        self.streaming_base_dim = next_base_dim;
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
            .filter(|c| c.found)
            .map(|c| c.has_alpha)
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

    /// Builds a GPU-only linear tangent-space normal map, renormalizing mip vectors and returning
    /// [`NormalMipLengths`] in `ET Gold` for Toksvig roughness folding (`#18`, `#120`).
    pub(super) fn make_normal_image_with_lengths(
        &self,
        width: u32,
        height: u32,
        raw: Vec<u8>,
    ) -> (Image, Option<NormalMipLengths>) {
        if self.mip_filter == MipFilterMode::LinearHighQuality {
            let (image, lengths) = build_normal_texture_image_from_raw(width, height, raw, true);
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
            (image, None)
        }
    }

    /// Builds a GPU-only linear glTF ORM map, optionally folding Toksvig normal variance from
    /// `normal_lengths` into each mip level's roughness channel (`#18`, `#120`).
    pub(super) fn make_orm_image_with_lengths(
        &self,
        width: u32,
        height: u32,
        raw: Vec<u8>,
        normal_lengths: Option<&NormalMipLengths>,
    ) -> Image {
        if self.mip_filter == MipFilterMode::LinearHighQuality {
            let image = build_orm_texture_image_from_raw(width, height, raw, true, normal_lengths);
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
        let (image, _) = self.make_normal_image_with_lengths(width, height, rgba.into_raw());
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
        let image = self.make_orm_image_with_lengths(width, height, rgba.into_raw(), None);
        images.add(image)
    }

    /// Canonical negative-cache key for [`Self::missing_paths`]: strips standard image extensions
    /// (`.tga`, `.jpg`, `.jpeg`, `.png`, `.dds`) because VFS texture lookup always probes all of
    /// them together, so a miss on `foo.tga` proves `foo` and `foo.png` are also absent (#110).
    #[inline]
    pub(super) fn missing_path_key(path: &str) -> String {
        let lower = path.trim().replace('\\', "/").to_ascii_lowercase();
        for ext in [".tga", ".jpg", ".jpeg", ".png", ".dds"] {
            if let Some(stem) = lower.strip_suffix(ext) {
                return stem.to_owned();
            }
        }
        lower
    }

    /// Resolves and reads raw bytes for `path` from `vfs` at most once, checking and updating
    /// [`Self::missing_paths`] before touching the VFS so absent textures are never re-probed
    /// across layers and extensions (#110).
    pub(super) fn read_vfs_bytes_cached(
        &mut self,
        vfs: &Vfs,
        path: &str,
    ) -> Option<(String, Vec<u8>)> {
        let key = Self::missing_path_key(path);
        if self.missing_paths.contains(&key) {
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
    /// winning VFS entry (#110). Only falls back to [`decode_rgba_from_vfs`] if the winning entry
    /// itself was malformed so another extension can recover gracefully.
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

    /// Decodes `path` from the VFS, remembering absent paths (#211).
    fn decode_vfs(&mut self, vfs: &Vfs, path: &str) -> Option<RgbaImage> {
        let key = Self::missing_path_key(path);
        if self.missing_paths.contains(&key) {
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

        let stream_base_dim =
            if self.streaming_enabled && allow_streaming && flags.mipmaps && flags.allow_picmip {
                self.streaming_base_dim.max(256)
            } else {
                0
            };
        let diffuse_cache_key = self.disk_cache_dir.as_ref().map(|_| TextureDiskCacheKey {
            source_checksum: self.effective_vfs_sig(vfs),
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
        // decoding and HQ mip generation completely (#112).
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
                    dims: Some((full_w, full_h)),
                    generation,
                    stream_reg,
                },
            );
            return (handle, None);
        }

        // Single VFS read (#110): check `missing_paths` first, resolve & read bytes once, take the
        // fast GPU BCn `.dds` pass-through (~4x lower VRAM, #18) when applicable, else decode the
        // exact same bytes to RGBA8 without re-reading / re-inflating from `.pk3`.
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
                            dims: Some((dds.width, dds.height)),
                            generation,
                            stream_reg,
                        },
                    );
                    return (handle, None);
                }
            }
        }

        let decoded_rgba = raw_vfs.and_then(|(resolved, bytes)| {
            self.decode_read_vfs_bytes(vfs, texture_path, &resolved, &bytes)
        });
        let (entry, transient_rgba) = match decoded_rgba {
            Some(rgba) => {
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
                    // computing and discarding mips `0..base_skip-1` (#112, #120).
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
                    format: TextureFormat::Rgba8UnormSrgb,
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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use etgold_shader::MaterialClass;
    use etgold_vfs::VfsConfig;
    use image::{ImageFormat, Rgba, RgbaImage};

    use super::*;
    use crate::render::image_quality::{
        SidecarMapKind, StreamReloadSource, procedural_pbr_max_dim_for_budget_mb,
        streaming_base_dim_for_budget_mb,
    };

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "etgold_texcache_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn write_png(path: &std::path::Path, img: &RgbaImage) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent dirs");
        }
        img.save_with_format(path, ImageFormat::Png)
            .expect("save png");
    }

    fn make_bc_dds(width: u32, height: u32, mips: u32, dxgi_format: u32) -> Vec<u8> {
        let mut total_bytes = 0usize;
        let (mut w, mut h) = (width, height);
        for _ in 0..mips {
            total_bytes += (w.max(1).div_ceil(4) as usize) * (h.max(1).div_ceil(4) as usize) * 16;
            w = (w / 2).max(1);
            h = (h / 2).max(1);
        }
        let mut dds = vec![0u8; 148 + total_bytes];
        dds[0..4].copy_from_slice(b"DDS ");
        dds[4..8].copy_from_slice(&124u32.to_le_bytes());
        dds[12..16].copy_from_slice(&height.to_le_bytes());
        dds[16..20].copy_from_slice(&width.to_le_bytes());
        dds[28..32].copy_from_slice(&mips.to_le_bytes());
        dds[80..84].copy_from_slice(&0x4u32.to_le_bytes()); // DDPF_FOURCC
        dds[84..88].copy_from_slice(b"DX10");
        dds[128..132].copy_from_slice(&dxgi_format.to_le_bytes());
        dds[132..136].copy_from_slice(&3u32.to_le_bytes()); // TEXTURE2D
        dds[140..144].copy_from_slice(&1u32.to_le_bytes()); // arraySize = 1
        dds
    }

    fn empty_vfs(dir: &std::path::Path) -> Vfs {
        Vfs::mount(VfsConfig::new(dir, dir, "etmain")).expect("mount vfs")
    }

    #[test]
    fn uncompressed_streamed_diffuse_downsamples_directly_to_base_dim_on_load() {
        let dir = temp_dir("direct_base_dim");
        let tex_path = dir.join("etmain/textures/test/hd_wall.png");
        let hd = RgbaImage::from_fn(1024, 1024, |x, y| {
            if (x + y).is_multiple_of(2) {
                Rgba([255, 255, 255, 255])
            } else {
                Rgba([0, 0, 0, 255])
            }
        });
        write_png(&tex_path, &hd);
        let vfs = empty_vfs(&dir);
        let mut images = Assets::<Image>::default();
        let mut cache = TextureCache::default();
        cache.configure_mip_and_streaming(MipFilterMode::LinearHighQuality, true, 256, false);

        let (handle, transient) =
            cache.load_diffuse(&vfs, &mut images, "textures/test/hd_wall", false);
        assert!(transient.is_some());

        // 1024x1024 with base_dim=256 skips 2 top mips directly -> 256x256 with 9 mip levels.
        let uploaded = images.get(&handle).expect("uploaded diffuse");
        assert_eq!(uploaded.texture_descriptor.size.width, 256);
        assert_eq!(uploaded.texture_descriptor.size.height, 256);
        assert_eq!(uploaded.texture_descriptor.mip_level_count, 9);
        // Linear-light direct downsample preserves 50% physical energy (~188 sRGB).
        let r0 = uploaded.data.as_ref().unwrap()[0];
        assert!((185..=190).contains(&r0), "expected linear ~188, got {r0}");

        let pending = cache.take_pending_stream_entries();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].full_width, 1024);
        assert_eq!(pending[0].full_height, 1024);
        assert_eq!(pending[0].current_mip_skip, 2);
        assert_eq!(pending[0].base_mip_skip, 2);
        assert!(pending[0].demoted_tail.is_some());
        assert!(pending[0].reload_source.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn procedural_pbr_scales_max_dim_on_low_budget_and_tracks_vram_and_toksvig() {
        let dir = temp_dir("pbr_budget");
        let vfs = empty_vfs(&dir);
        let mut images = Assets::<Image>::default();
        let noisy = RgbaImage::from_fn(512, 512, |x, y| {
            let v = if (x + y).is_multiple_of(2) { 240 } else { 20 };
            Rgba([v, v, v, 255])
        });

        // High budget (512 MiB) -> procedural PBR keeps 512px max dim.
        assert_eq!(procedural_pbr_max_dim_for_budget_mb(512), 512);
        assert_eq!(procedural_pbr_max_dim_for_budget_mb(256), 256);

        let mut low_cache = TextureCache::default();
        low_cache.configure_mip_and_streaming(
            MipFilterMode::LinearHighQuality,
            true,
            streaming_base_dim_for_budget_mb(256),
            false,
        );
        assert_eq!(low_cache.procedural_pbr_max_dim(), 256);

        // Even when a caller supplies a 512px MultiscaleLuma, low-budget TextureCache scales
        // procedural PBR maps down to 256px (4x less VRAM) and accounts them in
        // `fixed_pbr_vram_bytes`.
        let big_pyramid = crate::render::material::MultiscaleLuma::from_diffuse(&noisy);
        let n_handle = low_cache
            .load_or_generate_normal(
                &vfs,
                &mut images,
                "textures/test/metal",
                Some(&big_pyramid),
                MaterialClass::BareMetal,
                false,
            )
            .expect("procedural normal");
        let n_img = images.get(&n_handle).expect("normal image");
        assert_eq!(n_img.texture_descriptor.size.width, 256);
        assert_eq!(n_img.texture_descriptor.size.height, 256);
        let after_n = low_cache.fixed_pbr_vram_bytes();
        assert!(after_n > 0);
        // Transient `last_normal_lengths` was populated for the paired roughness call.
        assert!(low_cache.last_normal_lengths.is_some());

        let (r_handle, _) = low_cache
            .load_or_generate_roughness(
                &vfs,
                &mut images,
                "textures/test/metal",
                Some(&big_pyramid),
                0.30,
                0.9,
                MaterialClass::BareMetal,
            )
            .expect("procedural orm");
        let r_img = images.get(&r_handle).expect("orm image");
        assert_eq!(r_img.texture_descriptor.size.width, 256);
        assert_eq!(r_img.texture_descriptor.size.height, 256);
        // Transient `last_normal_lengths` was consumed by `load_or_generate_roughness`.
        assert!(low_cache.last_normal_lengths.is_none());
        assert!(low_cache.fixed_pbr_vram_bytes() > after_n);

        // High budget (512px) produces 512x512 procedural PBR maps (~4x larger VRAM footprint).
        let mut high_cache = TextureCache::default();
        high_cache.configure_mip_and_streaming(
            MipFilterMode::LinearHighQuality,
            true,
            streaming_base_dim_for_budget_mb(1024),
            false,
        );
        let high_n = high_cache
            .load_or_generate_normal(
                &vfs,
                &mut images,
                "textures/test/metal",
                Some(&big_pyramid),
                MaterialClass::BareMetal,
                false,
            )
            .expect("high normal");
        assert_eq!(
            images.get(&high_n).unwrap().texture_descriptor.size.width,
            512
        );
        assert!(high_cache.fixed_pbr_vram_bytes() >= after_n * 3);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bc5_and_bc7_dds_pbr_sidecars_load_compressed_and_register_for_lockstep_streaming() {
        let dir = temp_dir("dds_sidecar");
        let sidecar_root = dir.join("etgold_pbr");
        std::fs::create_dir_all(sidecar_root.join("textures/stone")).expect("mkdir");
        // 1024x1024 BC5 normal sidecar (`DXGI_FORMAT_BC5_UNORM = 83`) + 1024x1024 BC7 ORM sidecar
        // (`DXGI_FORMAT_BC7_UNORM = 98`).
        std::fs::write(
            sidecar_root.join("textures/stone/wall_n.dds"),
            make_bc_dds(1024, 1024, 3, 83),
        )
        .expect("write bc5");
        std::fs::write(
            sidecar_root.join("textures/stone/wall_orm.dds"),
            make_bc_dds(1024, 1024, 3, 98),
        )
        .expect("write bc7");

        let vfs = empty_vfs(&dir);
        let mut images = Assets::<Image>::default();
        let mut cache = TextureCache::default();
        cache.configure_visual_lab(true, Some(sidecar_root));
        cache.configure_mip_and_streaming(MipFilterMode::LinearHighQuality, true, 512, true);

        let n_handle = cache
            .load_or_generate_normal(
                &vfs,
                &mut images,
                "textures/stone/wall",
                None,
                MaterialClass::RoughStone,
                false,
            )
            .expect("bc5 normal");
        let n_img = images.get(&n_handle).expect("n img");
        assert_eq!(n_img.texture_descriptor.format, TextureFormat::Bc5RgUnorm);
        // Streamed from 1024 -> base_dim 512 (`base_skip = 1`).
        assert_eq!(n_img.texture_descriptor.size.width, 512);
        assert_eq!(n_img.texture_descriptor.size.height, 512);

        let (orm_handle, has_m) = cache
            .load_or_generate_roughness(
                &vfs,
                &mut images,
                "textures/stone/wall",
                None,
                0.8,
                0.0,
                MaterialClass::RoughStone,
            )
            .expect("bc7 orm");
        assert!(has_m);
        let orm_img = images.get(&orm_handle).expect("orm img");
        assert_eq!(
            orm_img.texture_descriptor.format,
            TextureFormat::Bc7RgbaUnorm
        );
        assert_eq!(orm_img.texture_descriptor.size.width, 512);

        // Both streamed sidecars are registered under `textures/stone/wall` (lockstep with
        // diffuse) and are NOT double-counted in `fixed_pbr_vram_bytes`.
        assert_eq!(cache.fixed_pbr_vram_bytes(), 0);
        assert_eq!(cache.sidecar_hits(), 2);
        let pending = cache.take_pending_stream_entries();
        assert_eq!(pending.len(), 2);
        assert!(
            pending
                .iter()
                .all(|r| r.normalized_key == "textures/stone/wall")
        );
        assert!(
            pending
                .iter()
                .all(|r| r.compressed_dds && r.base_mip_skip == 1)
        );
        assert!(matches!(
            pending[0].reload_source,
            Some(StreamReloadSource::SidecarFile {
                kind: SidecarMapKind::Normal,
                ..
            })
        ));
        assert!(matches!(
            pending[1].reload_source,
            Some(StreamReloadSource::SidecarFile {
                kind: SidecarMapKind::Orm,
                ..
            })
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_cache_roundtrip_serves_diffuse_and_pbr_byte_identically_without_source_redecode() {
        let dir = temp_dir("disk_cache_e2e");
        let tex_path = dir.join("etmain/textures/test/cached_metal.png");
        let hd = RgbaImage::from_fn(1024, 1024, |x, y| {
            let v = if ((x / 4) + (y / 4)).is_multiple_of(2) {
                220
            } else {
                40
            };
            Rgba([v, v.saturating_sub(20), v.saturating_sub(40), 255])
        });
        write_png(&tex_path, &hd);
        let vfs = Arc::new(empty_vfs(&dir));

        let mut cold_images = Assets::<Image>::default();
        let mut cold = TextureCache::default();
        cold.sync_vfs(&vfs);
        let expected_cache = dir.join("cache/textures");
        assert_eq!(cold.disk_cache_dir(), Some(expected_cache.as_path()));
        cold.configure_visual_lab(true, None);
        cold.configure_mip_and_streaming(MipFilterMode::LinearHighQuality, true, 256, false);

        let (cold_d, transient) =
            cold.load_diffuse(&vfs, &mut cold_images, "textures/test/cached_metal", false);
        let rgba = transient.expect("cold decode returns transient rgba");
        let pyramid = crate::render::material::MultiscaleLuma::from_diffuse_capped(
            &rgba,
            cold.procedural_pbr_max_dim(),
        );
        let cold_n = cold
            .load_or_generate_normal(
                &vfs,
                &mut cold_images,
                "textures/test/cached_metal",
                Some(&pyramid),
                MaterialClass::BareMetal,
                true,
            )
            .expect("cold normal");
        let (cold_r, cold_has_m) = cold
            .load_or_generate_roughness(
                &vfs,
                &mut cold_images,
                "textures/test/cached_metal",
                Some(&pyramid),
                0.30,
                0.9,
                MaterialClass::BareMetal,
            )
            .expect("cold orm");
        let cold_h = cold
            .load_or_generate_height(
                &vfs,
                &mut cold_images,
                "textures/test/cached_metal",
                Some(&pyramid),
            )
            .expect("cold height");

        // Persisted streamed diffuse tail uses zero extra RAM (`DiskCached`) and rebuilds cleanly.
        let cold_pending = cold.take_pending_stream_entries();
        assert_eq!(cold_pending.len(), 1);
        let tail = cold_pending[0].demoted_tail.as_ref().expect("disk tail");
        assert_eq!(tail.memory_bytes(), 0);
        assert!(tail.shared_bytes().is_none());
        let tail_img = tail
            .to_bevy_image(cold.quality().sampler_descriptor(false, true))
            .expect("demoted image from disk cache");
        assert_eq!(tail_img.data, cold_images.get(&cold_d).unwrap().data);

        // Remove the source PNG so any warm-cache miss cannot re-decode from VFS.
        std::fs::remove_file(&tex_path).expect("remove source png");

        let mut warm_images = Assets::<Image>::default();
        let mut warm = TextureCache::default();
        warm.sync_vfs(&vfs);
        warm.configure_visual_lab(true, None);
        warm.configure_mip_and_streaming(MipFilterMode::LinearHighQuality, true, 256, false);
        assert!(!warm.pbr_maps_missing(
            "textures/test/cached_metal",
            0.30,
            0.9,
            MaterialClass::BareMetal,
            true,
        ));

        let (warm_d, warm_transient) =
            warm.load_diffuse(&vfs, &mut warm_images, "textures/test/cached_metal", false);
        assert!(warm_transient.is_none());
        let warm_n = warm
            .load_or_generate_normal(
                &vfs,
                &mut warm_images,
                "textures/test/cached_metal",
                None,
                MaterialClass::BareMetal,
                true,
            )
            .expect("warm normal from disk cache");
        let (warm_r, warm_has_m) = warm
            .load_or_generate_roughness(
                &vfs,
                &mut warm_images,
                "textures/test/cached_metal",
                None,
                0.30,
                0.9,
                MaterialClass::BareMetal,
            )
            .expect("warm orm from disk cache");
        let warm_h = warm
            .load_or_generate_height(&vfs, &mut warm_images, "textures/test/cached_metal", None)
            .expect("warm height from disk cache");
        assert_eq!(warm_has_m, cold_has_m);

        for (cold_handle, warm_handle) in [
            (&cold_d, &warm_d),
            (&cold_n, &warm_n),
            (&cold_r, &warm_r),
            (&cold_h, &warm_h),
        ] {
            let a = cold_images.get(cold_handle).expect("cold image");
            let b = warm_images.get(warm_handle).expect("warm image");
            assert_eq!(a.texture_descriptor.size, b.texture_descriptor.size);
            assert_eq!(
                a.texture_descriptor.mip_level_count,
                b.texture_descriptor.mip_level_count
            );
            assert_eq!(a.texture_descriptor.format, b.texture_descriptor.format);
            assert_eq!(a.data, b.data);
        }

        // Changing mip filter invalidates the disk cache key cleanly.
        warm.configure_mip_and_streaming(MipFilterMode::ClassicBox, true, 256, false);
        assert!(warm.pbr_maps_missing(
            "textures/test/cached_metal",
            0.30,
            0.9,
            MaterialClass::BareMetal,
            true,
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn streamed_tail_shares_single_arc_without_disk_cache() {
        let dir = temp_dir("shared_tail");
        let tex_path = dir.join("etmain/textures/test/hd_shared.png");
        let hd = RgbaImage::from_pixel(1024, 1024, Rgba([180, 120, 60, 255]));
        write_png(&tex_path, &hd);
        let vfs = empty_vfs(&dir);
        let mut images = Assets::<Image>::default();
        let mut cache = TextureCache::default();
        cache.set_disk_cache_dir(None);
        cache.configure_mip_and_streaming(MipFilterMode::LinearHighQuality, true, 256, false);

        let _ = cache.load_diffuse(&vfs, &mut images, "textures/test/hd_shared", false);
        let _ = cache.load_diffuse(&vfs, &mut images, "textures/test/hd_shared", false);

        let pending = cache.take_pending_stream_entries();
        assert_eq!(pending.len(), 2);
        let tail0 = pending[0].demoted_tail.as_ref().expect("tail0");
        let tail1 = pending[1].demoted_tail.as_ref().expect("tail1");
        assert!(tail0.memory_bytes() > 0);
        assert!(Arc::ptr_eq(
            tail0.shared_bytes().expect("shared0"),
            tail1.shared_bytes().expect("shared1"),
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_dds_textures_read_vfs_once_and_missing_paths_short_circuit_before_probing() {
        let dir = temp_dir("single_read_non_dds");
        let brick = RgbaImage::from_pixel(16, 16, Rgba([180, 90, 70, 255]));
        let brick_n = RgbaImage::from_pixel(16, 16, Rgba([128, 128, 255, 255]));
        write_png(&dir.join("etmain/textures/test/brick.png"), &brick);
        write_png(&dir.join("etmain/textures/test/brick_n.png"), &brick_n);
        std::fs::write(
            dir.join("etmain/textures/test/bc_wall.dds"),
            make_bc_dds(64, 64, 3, 99),
        )
        .expect("write bc7 dds");

        let vfs = empty_vfs(&dir);
        let mut images = Assets::<Image>::default();
        let mut cache = TextureCache::default();
        cache.set_disk_cache_dir(None);
        // Enable BC compression so the `.dds` check is active for every load.
        cache.configure_mip_and_streaming(MipFilterMode::LinearHighQuality, false, 256, true);

        // 1. Non-DDS diffuse texture reads VFS exactly once (no probe + re-read).
        let (brick_handle, transient) =
            cache.load_diffuse(&vfs, &mut images, "textures/test/brick", false);
        assert!(transient.is_some());
        let brick_img = images.get(&brick_handle).unwrap();
        assert_eq!(brick_img.texture_descriptor.size.width, 16);
        assert_eq!(cache.vfs_texture_reads, 1);

        // 2. Non-DDS VFS `_n` normal override also reads VFS exactly once.
        let normal_handle = cache.load_or_generate_normal(
            &vfs,
            &mut images,
            "textures/test/brick",
            None,
            MaterialClass::RoughStone,
            false,
        );
        assert!(normal_handle.is_some());
        assert_eq!(cache.vfs_texture_reads, 2);

        // 3. Missing texture probes VFS once and records canonical key in `missing_paths`.
        let (miss1, _) = cache.load_diffuse(&vfs, &mut images, "textures/test/absent.tga", false);
        assert_eq!(Some(&miss1), cache.missing_fallback.as_ref());
        assert!(cache.missing_paths.contains("textures/test/absent"));
        assert_eq!(cache.vfs_texture_reads, 3);

        // 4. Subsequent misses with distinct `(clamped, flags)` keys (so `self.diffuse` misses)
        // and varied extension/casing hit `missing_paths` BEFORE probing VFS (0 extra VFS reads).
        let (miss2, _) = cache.load_diffuse(&vfs, &mut images, "textures/test/absent.tga", true);
        let no_picmip = TextureLoadFlags {
            allow_picmip: false,
            mipmaps: true,
        };
        let (miss3, _) = cache.load_diffuse_with_streaming(
            &vfs,
            &mut images,
            "TEXTURES\\TEST\\ABSENT.PNG",
            true,
            no_picmip,
            true,
        );
        let no_mips = TextureLoadFlags {
            allow_picmip: true,
            mipmaps: false,
        };
        let miss4 = cache.load_diffuse_if_present(
            &vfs,
            &mut images,
            "textures/test/absent",
            false,
            no_mips,
        );
        assert_eq!(Some(&miss2), cache.missing_fallback.as_ref());
        assert_eq!(Some(&miss3), cache.missing_fallback.as_ref());
        assert!(miss4.is_none());
        assert_eq!(cache.vfs_texture_reads, 3);

        // 5. BC7 `.dds` still takes the compressed pass-through in one VFS read.
        let (dds_handle, dds_transient) =
            cache.load_diffuse(&vfs, &mut images, "textures/test/bc_wall", false);
        assert!(dds_transient.is_none());
        assert_eq!(
            images.get(&dds_handle).unwrap().texture_descriptor.format,
            TextureFormat::Bc7RgbaUnormSrgb
        );
        assert_eq!(cache.vfs_texture_reads, 4);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn texture_cache_retains_entries_across_rescoped_vfs_and_clears_on_layer_change() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        use zip::{CompressionMethod, ZipWriter};

        let dir = temp_dir("rescope_retain");
        let etmain = dir.join("etmain");
        std::fs::create_dir_all(&etmain).unwrap();
        let png = {
            let img = RgbaImage::from_pixel(8, 8, Rgba([180, 120, 60, 255]));
            let mut cursor = std::io::Cursor::new(Vec::new());
            img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
            cursor.into_inner()
        };
        let write_pk3 = |name: &str, entries: &[(&str, &[u8])]| {
            let file = std::fs::File::create(etmain.join(name)).unwrap();
            let mut writer = ZipWriter::new(file);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            for &(entry, bytes) in entries {
                writer.start_file(entry, opts).unwrap();
                writer.write_all(bytes).unwrap();
            }
            writer.finish().unwrap();
        };
        write_pk3(
            "pak0.pk3",
            &[
                ("maps/oasis.bsp", b"oasis"),
                ("maps/goldrush.bsp", b"goldrush"),
                ("textures/test/brick.png", &png),
            ],
        );
        write_pk3(
            "custom_map.pk3",
            &[
                ("maps/custom.bsp", b"custom"),
                ("textures/test/custom.png", &png),
            ],
        );

        let base = Vfs::mount(VfsConfig::new(&dir, "", "etmain")).unwrap();
        let mut oasis = base.rescoped();
        oasis.set_local_map_scope(Some("oasis"));
        let vfs_oasis = Arc::new(oasis);

        let mut goldrush = base.rescoped();
        goldrush.set_local_map_scope(Some("goldrush"));
        let vfs_goldrush = Arc::new(goldrush);

        let mut custom = base.rescoped();
        custom.set_local_map_scope(Some("custom"));
        let vfs_custom = Arc::new(custom);

        let mut cache = TextureCache::default();
        cache.set_disk_cache_dir(None);
        let mut images = Assets::<Image>::default();
        cache.sync_vfs(&vfs_oasis);
        let (h1, _) = cache.load_diffuse(&vfs_oasis, &mut images, "textures/test/brick", false);
        assert_eq!(cache.vfs_texture_reads, 1);

        // Rescoped VFS with identical active layers retains cached diffuse handle.
        cache.sync_vfs(&vfs_goldrush);
        assert!(!cache.is_empty());
        let (h2, _) = cache.load_diffuse(&vfs_goldrush, &mut images, "textures/test/brick", false);
        assert_eq!(h1, h2);
        assert_eq!(cache.vfs_texture_reads, 1);

        // Changing active layers (custom_map.pk3 activated) clears cache cleanly.
        cache.sync_vfs(&vfs_custom);
        assert!(cache.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
