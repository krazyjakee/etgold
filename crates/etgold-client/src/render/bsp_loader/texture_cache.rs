//! Map-scoped [`TextureCache`] of decoded diffuse textures (picmip, mip chains, BCn `.dds`
//! pass-through, and HD mip streaming).

use std::sync::Arc;

use bevy::platform::collections::{HashMap, HashSet};
use bevy::prelude::*;
use etgold_shader::MaterialClass;
use etgold_vfs::Vfs;

use crate::render::image_quality::{
    MipFilterMode, NormalMipLengths, PendingStreamRegistration, TextureLoadFlags, TextureQuality,
    estimate_texture_vram_bytes, schedule_texture_cache_prune, texture_disk_cache_dir,
};
use crate::render::material::Q3EnhancedMaterial;
use crate::render::visual_lab::assets::CosmeticSidecarPacks;

mod diffuse;
mod disk_cache;
mod pbr;

#[cfg(test)]
mod tests;

use diffuse::CachedDiffuse;

/// Frames between a map switch / unload and the [`TextureCache`] sweep: long enough for the
/// despawned map's materials to be dropped and release their image handles.
pub(super) const TEXTURE_EVICTION_DELAY_FRAMES: u8 = 3;

/// Stable content signature for a mounted [`Vfs`] based on its paths, `fs_game`, `fs_basegame`,
/// `sv_pure` mode, and ordered active layers ([`Vfs::active_layer_signature`]).
///
/// Using this alongside the `Arc::as_ptr` fast path lets [`TextureCache`], `CharacterCache`, and
/// `WeaponAssetCache` survive [`Vfs::rescoped`] map changes whose active layer stack is
/// unchanged, while still invalidating immediately whenever a mod, `sv_pure` manifest, or custom
/// map `.pk3` changes.
#[must_use]
pub(crate) fn vfs_content_signature(vfs: &Vfs) -> u64 {
    vfs.active_layer_signature()
}

/// Estimates GPU VRAM bytes occupied by a finalized [`Image`].
pub(in crate::render::bsp_loader::texture_cache) fn image_vram_bytes(image: &Image) -> u64 {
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
pub(super) struct CachedImage {
    pub(super) handle: Handle<Image>,
    /// [`TextureCache::generation`] of the last lookup.
    pub(super) generation: u32,
    /// Estimated non-streamed GPU VRAM bytes (`0` when tracked by `TextureStreamingState`).
    pub(super) vram_bytes: u64,
    /// Streaming metadata retained so map switches re-register HD PBR sidecars.
    pub(super) stream_reg: Option<PendingStreamRegistration>,
}

#[derive(Clone)]
pub(super) struct CachedRoughness {
    pub(super) handle: Handle<Image>,
    /// `true` when an authored `_m` or `_orm` sidecar supplied the metallic channel.
    pub(super) has_authored_metallic: bool,
    /// [`TextureCache::generation`] of the last lookup.
    pub(super) generation: u32,
    /// Estimated non-streamed GPU VRAM bytes (`0` when tracked by `TextureStreamingState`).
    pub(super) vram_bytes: u64,
    /// Streaming metadata retained so map switches re-register HD PBR sidecars.
    pub(super) stream_reg: Option<PendingStreamRegistration>,
}

#[derive(Clone)]
pub(in crate::render::bsp_loader::texture_cache) struct CachedOptionalImage {
    pub(in crate::render::bsp_loader::texture_cache) handle: Option<Handle<Image>>,
    /// [`TextureCache::generation`] of the last lookup.
    pub(in crate::render::bsp_loader::texture_cache) generation: u32,
    /// Estimated non-streamed GPU VRAM bytes (`0` when absent, streamed, or shared with ORM).
    pub(in crate::render::bsp_loader::texture_cache) vram_bytes: u64,
    /// Streaming metadata retained so map switches re-register HD PBR sidecars.
    pub(in crate::render::bsp_loader::texture_cache) stream_reg: Option<PendingStreamRegistration>,
}

/// Cache of decoded VFS diffuse textures, drop-in/procedural normal maps, roughness maps,
/// height maps, indirect AO maps, local cosmetic PBR sidecars, and the procedural missing-texture
/// checkerboard fallback.
///
/// Textures get CPU mip chains and `r_picmip` downscaling according to [`TextureCache::quality`]
/// and the per-shader [`TextureLoadFlags`]. Their pixels live only on the GPU after upload
/// (`RenderAssetUsages::RENDER_WORLD`).
///
/// Map-scoped lifetime: every lookup stamps the entry with the current map
/// [`Self::begin_map_generation`]; a few frames after a map switch or unload
/// ([`Self::schedule_eviction`]) entries that the new map never touched and that nothing but the
/// cache references any more are dropped, releasing their VRAM.
#[derive(Resource, Default, Clone)]
pub struct TextureCache {
    /// Identical embedded images recur across prop and vehicle LODs. Weak handles let unused
    /// textures drop even when a model is unloaded before the end of the map.
    pub(crate) embedded:
        HashMap<crate::render::models::EmbeddedKey, std::sync::Weak<bevy::asset::StrongHandle>>,
    /// Keep worker handles alive until the stock materials adopt them. The average uses
    /// the original pixels, before compression or picmip.
    pub(crate) staged_embedded:
        HashMap<crate::render::models::EmbeddedKey, (Handle<Image>, Option<Vec3>)>,
    pub(in crate::render::bsp_loader::texture_cache) diffuse:
        HashMap<(String, bool, TextureLoadFlags), CachedDiffuse>,
    pub(super) normals: HashMap<String, CachedImage>,
    pub(super) roughness: HashMap<(String, u8, u8, MaterialClass), CachedRoughness>,
    pub(super) heights: HashMap<String, CachedImage>,
    pub(in crate::render::bsp_loader::texture_cache) occlusions:
        HashMap<String, CachedOptionalImage>,
    /// Negative cache: VFS image paths known to be absent (missing textures and `_n` / `_r`
    /// override probes), so they are not probed again with every extension.
    pub(super) missing_paths: HashSet<String>,
    pub(super) missing_fallback: Option<Handle<Image>>,
    /// Active picmip / filtering / anisotropy used for new loads.
    pub(in crate::render::bsp_loader::texture_cache) quality: TextureQuality,
    /// Mipmap filter mode (`ClassicBox` for `VisualPreset::Classic`, `LinearHighQuality` for
    /// `ET Gold`).
    pub(in crate::render::bsp_loader::texture_cache) mip_filter: MipFilterMode,
    /// Whether HD world diffuse textures (`max(w, h) > streaming_base_dim`) start at reduced base
    /// mips and register with `TextureStreamingState`.
    pub(in crate::render::bsp_loader::texture_cache) streaming_enabled: bool,
    /// Scoped opt-in allowing static map-prop / brush model loads (`.egw` stock models & textured
    /// brushes) to stream HD diffuse textures at reduced distant base mips instead of pinning
    /// full resolution for every prop across a large world.
    pub(in crate::render::bsp_loader::texture_cache) static_model_streaming: bool,
    /// Distant base-mip dimension cap (`256` or `512`) used when [`Self::streaming_enabled`] is
    /// set.
    pub(in crate::render::bsp_loader::texture_cache) streaming_base_dim: u32,
    /// Optional explicit procedural PBR max dimension (`256`, `512`, or `1024`; `0` derives from
    /// `streaming_base_dim`).
    pub(in crate::render::bsp_loader::texture_cache) procedural_pbr_max_dim_override: u32,
    /// Whether the active GPU supports BCn block-compressed textures (`TEXTURE_COMPRESSION_BC`),
    /// enabling direct `.dds` BC7/BC3/BC1/BC5 pass-through without RGBA8 expansion.
    pub(in crate::render::bsp_loader::texture_cache) supports_bc_compression: bool,
    /// Newly loaded HD textures queued for registration into `TextureStreamingState`.
    pub(in crate::render::bsp_loader::texture_cache) pending_stream_entries:
        Vec<PendingStreamRegistration>,
    /// Whether multi-scale Gaussian normal + height synthesis is enabled.
    pub(in crate::render::bsp_loader::texture_cache) multiscale_normals: bool,
    /// Optional local cosmetic PBR sidecar root (`<homepath>/etgold_pbr`).
    pub(in crate::render::bsp_loader::texture_cache) sidecar_root: Option<std::path::PathBuf>,
    /// Optional cosmetic PBR `.pk3` sidecar packs mounted outside `etgold_vfs::Vfs`.
    pub(in crate::render::bsp_loader::texture_cache) sidecar_packs:
        Option<Arc<CosmeticSidecarPacks>>,
    /// Last discovered `(path, byte_len)` signature for `sidecar_packs` so `.pk3`s without PBR
    /// sidecars (e.g. diffuse-only HD packs) are not re-indexed or cache-invalidated on reload.
    pub(in crate::render::bsp_loader::texture_cache) sidecar_packs_sig:
        Vec<(std::path::PathBuf, u64)>,
    /// Count of cosmetic sidecar textures resolved on the current map.
    pub(super) sidecar_hits: usize,
    /// Cached sum of non-streamed PBR VRAM bytes (`normals`, `roughness`, `heights`, `occlusions`)
    /// synced into `TextureStreamingState` against `r_textureVramBudgetMb`.
    pub(in crate::render::bsp_loader::texture_cache) fixed_pbr_vram_bytes: u64,
    /// Transient single-entry handoff of [`NormalMipLengths`] from `load_or_generate_normal` into
    /// the immediately following `load_or_generate_roughness` call for Toksvig AA.
    pub(in crate::render::bsp_loader::texture_cache) last_normal_lengths:
        Option<(String, NormalMipLengths)>,
    /// Whether POM is effectively enabled, i.e. whether POM-eligible materials get a height map at
    /// build time (never with Visual Lab / POM off).
    pub(in crate::render::bsp_loader::texture_cache) pom_heights: bool,
    /// POM-eligible materials built without a height map (POM was off) and their diffuse texture
    /// path, generated lazily once POM is switched on ([`Self::generate_pending_pom_heights`]).
    pub(in crate::render::bsp_loader::texture_cache) pom_height_sources:
        Vec<(AssetId<Q3EnhancedMaterial>, String)>,
    /// Map generation stamped on every lookup.
    pub(in crate::render::bsp_loader::texture_cache) generation: u32,
    /// Pointer identity of the [`Vfs`] whose textures are currently cached (0 until first sync).
    vfs_id: usize,
    /// Active-pak content signature of the synced [`Vfs`] (`0` until first sync).
    pub(in crate::render::bsp_loader::texture_cache) vfs_sig: u64,
    /// Bumped by [`Self::clear`] so holders of cached handles can rebuild.
    epoch: u32,
    /// Frames left until the scheduled eviction sweep.
    evict_in: Option<u8>,
    /// Optional persistent on-disk processed-texture cache directory
    /// (`<fs_homepath>/cache/textures`). Populated automatically from `vfs.config().home_path` in
    /// [`Self::sync_vfs`] unless explicitly overridden via [`Self::set_disk_cache_dir`].
    pub(in crate::render::bsp_loader::texture_cache) disk_cache_dir: Option<std::path::PathBuf>,
    /// `true` when [`Self::set_disk_cache_dir`] explicitly configured or disabled the disk cache.
    pub(in crate::render::bsp_loader::texture_cache) disk_cache_override: bool,
    /// Cumulative in-memory cold-tail bytes allocated for streamed textures (bounded by
    /// `STREAMING_COLD_TAIL_BUDGET_BYTES` so workers never allocate throwaway clones).
    pub(in crate::render::bsp_loader::texture_cache) cold_tail_bytes: usize,
    /// Alpha-weighted linear RGB averages of freshly decoded Q3 diffuse textures (keyed by
    /// normalized shader path), captured during `.egw` off-thread texture staging when
    /// [`Self::record_diffuse_averages`] is set so `bake_q3_texture_base_color_averages` never
    /// re-reads PK3s on the main thread.
    pub(crate) diffuse_averages: HashMap<String, Vec3>,
    /// Opt-in flag enabling [`Self::diffuse_averages`] capture during `.egw` off-thread Q3
    /// texture pre-decoding.
    pub(in crate::render::bsp_loader::texture_cache) record_diffuse_averages: bool,
    /// Optional read-only parent snapshot shared by parallel texture-decode worker shards so
    /// workers look up existing entries without cloning the full [`TextureCache`] maps.
    pub(in crate::render::bsp_loader::texture_cache) parent: Option<Arc<TextureCache>>,
    /// Counts actual VFS texture reads/probes in unit tests so single-read and negative-cache
    /// guarantees can be verified directly.
    #[cfg(test)]
    pub(in crate::render::bsp_loader::texture_cache) vfs_texture_reads: usize,
}

impl TextureCache {
    /// Clear cached handles (picmip change, `vid_restart`, mod directory switch).
    pub fn clear(&mut self) {
        self.embedded.clear();
        self.staged_embedded.clear();
        self.diffuse.clear();
        self.normals.clear();
        self.roughness.clear();
        self.heights.clear();
        self.occlusions.clear();
        self.missing_paths.clear();
        self.pending_stream_entries.clear();
        self.diffuse_averages.clear();
        self.fixed_pbr_vram_bytes = 0;
        self.last_normal_lengths = None;
        self.cold_tail_bytes = 0;
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// Total estimated GPU VRAM bytes occupied by non-streamed PBR maps (procedural normal, ORM,
    /// height, and sub-threshold sidecars) currently cached.
    #[must_use]
    pub const fn fixed_pbr_vram_bytes(&self) -> u64 {
        self.fixed_pbr_vram_bytes
    }

    fn recompute_fixed_pbr_vram_bytes(&mut self) {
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
            let next_dir = texture_disk_cache_dir(&vfs.config().home_path);
            if next_dir != self.disk_cache_dir {
                if let Some(ref cache_dir) = next_dir {
                    schedule_texture_cache_prune(cache_dir.clone());
                }
                self.disk_cache_dir = next_dir;
            }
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
        self.embedded.clear();
        self.staged_embedded.clear();
        self.diffuse_averages.clear();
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
    /// references; returns how many entries were evicted.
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

    /// Copy used by a background map-load worker to decode the textures of a new map.
    /// Existing entries are shared (their handles are cloned), so textures common to both maps
    /// are never decoded twice.
    #[must_use]
    pub fn staging_copy(&self) -> Self {
        let mut copy = self.clone();
        copy.parent = None;
        copy.evict_in = None;
        copy.staged_embedded.clear();
        copy.diffuse_averages.clear();
        copy.record_diffuse_averages = false;
        // Workers decode textures only; materials (and their lazy POM sources) are main-thread.
        copy.pom_height_sources = Vec::new();
        copy.pending_stream_entries = Vec::new();
        copy.last_normal_lengths = None;
        copy.static_model_streaming = false;
        copy
    }

    /// Creates an empty delta [`TextureCache`] backed by a shared read-only `parent` snapshot:
    /// lookups check local entries first and fall back to `parent`, while new decodes insert only
    /// into the local delta maps without cloning the parent's `HashMap`s across parallel workers.
    #[must_use]
    pub(in crate::render::bsp_loader) fn delta_child(parent: Arc<Self>) -> Self {
        Self {
            embedded: HashMap::new(),
            staged_embedded: HashMap::new(),
            diffuse: HashMap::new(),
            normals: HashMap::new(),
            roughness: HashMap::new(),
            heights: HashMap::new(),
            occlusions: HashMap::new(),
            missing_paths: HashSet::new(),
            missing_fallback: parent.missing_fallback.clone(),
            quality: parent.quality,
            mip_filter: parent.mip_filter,
            streaming_enabled: parent.streaming_enabled,
            static_model_streaming: parent.static_model_streaming,
            streaming_base_dim: parent.streaming_base_dim,
            procedural_pbr_max_dim_override: parent.procedural_pbr_max_dim_override,
            supports_bc_compression: parent.supports_bc_compression,
            pending_stream_entries: Vec::new(),
            multiscale_normals: parent.multiscale_normals,
            sidecar_root: parent.sidecar_root.clone(),
            sidecar_packs: parent.sidecar_packs.clone(),
            sidecar_packs_sig: parent.sidecar_packs_sig.clone(),
            sidecar_hits: 0,
            fixed_pbr_vram_bytes: 0,
            last_normal_lengths: None,
            pom_heights: parent.pom_heights,
            pom_height_sources: Vec::new(),
            generation: parent.generation,
            vfs_id: parent.vfs_id,
            vfs_sig: parent.vfs_sig,
            epoch: parent.epoch,
            evict_in: None,
            disk_cache_dir: parent.disk_cache_dir.clone(),
            disk_cache_override: parent.disk_cache_override,
            cold_tail_bytes: parent.cold_tail_bytes,
            diffuse_averages: HashMap::new(),
            record_diffuse_averages: parent.record_diffuse_averages,
            parent: Some(parent),
            #[cfg(test)]
            vfs_texture_reads: 0,
        }
    }

    /// Releases the shared read-only parent reference before `Arc::try_unwrap` and batch merge.
    pub(in crate::render::bsp_loader) fn detach_parent(&mut self) {
        self.parent = None;
    }

    /// Enables or disables recording alpha-weighted linear RGB averages of freshly decoded
    /// diffuse textures in [`Self::diffuse_averages`].
    pub(in crate::render::bsp_loader) fn set_record_diffuse_averages(&mut self, enabled: bool) {
        self.record_diffuse_averages = enabled;
    }

    pub(in crate::render::bsp_loader) fn pending_stream_entries_len(&self) -> usize {
        self.pending_stream_entries.len()
    }

    pub(in crate::render::bsp_loader) fn truncate_pending_stream_entries(&mut self, len: usize) {
        self.pending_stream_entries.truncate(len);
    }

    /// Adopts the entries a map-load worker decoded into its [`Self::staging_copy`] (their
    /// images must have been committed to `Assets<Image>` by `StagedImages::commit`).
    pub fn absorb_staged(&mut self, staged: Self) {
        self.absorb_staged_batch(std::iter::once(staged));
    }

    /// Adopts a batch of worker delta caches in one pass, deduplicating `pending_stream_entries`
    /// in O(1) via a [`HashSet`] and recomputing [`Self::fixed_pbr_vram_bytes`] once at the end.
    pub(in crate::render::bsp_loader) fn absorb_staged_batch(
        &mut self,
        shards: impl IntoIterator<Item = Self>,
    ) {
        let mut seen_stream_ids: HashSet<AssetId<Image>> = self
            .pending_stream_entries
            .iter()
            .map(|reg| reg.handle.id())
            .collect();
        let mut any_absorbed = false;
        for staged in shards {
            if self.absorb_staged_inner(staged, &mut seen_stream_ids) {
                any_absorbed = true;
            }
        }
        if any_absorbed {
            self.recompute_fixed_pbr_vram_bytes();
        }
    }

    fn absorb_staged_inner(
        &mut self,
        staged: Self,
        seen_stream_ids: &mut HashSet<AssetId<Image>>,
    ) -> bool {
        if staged.vfs_id != self.vfs_id && (self.vfs_sig == 0 || staged.vfs_sig != self.vfs_sig) {
            return false;
        }
        if self.quality == staged.quality && !staged.staged_embedded.is_empty() {
            for (key, value) in staged.staged_embedded {
                if let Handle::Strong(strong) = &value.0 {
                    self.embedded.insert(key, Arc::downgrade(strong));
                }
                self.staged_embedded.entry(key).or_insert(value);
            }
        }
        fn merge<K: std::hash::Hash + Eq, V>(
            dst: &mut HashMap<K, V>,
            src: HashMap<K, V>,
            generation: impl Fn(&V) -> u32,
            touch: impl Fn(&mut V, u32),
        ) {
            for (key, value) in src {
                match dst.entry(key) {
                    bevy::platform::collections::hash_map::Entry::Occupied(mut slot) => {
                        let newest = generation(slot.get()).max(generation(&value));
                        touch(slot.get_mut(), newest);
                    }
                    bevy::platform::collections::hash_map::Entry::Vacant(slot) => {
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
            diffuse_averages,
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
        for (key, avg) in diffuse_averages {
            self.diffuse_averages.entry(key).or_insert(avg);
        }
        if self.missing_fallback.is_none() {
            self.missing_fallback = missing_fallback;
        }
        self.sidecar_hits = self.sidecar_hits.max(sidecar_hits);
        self.cold_tail_bytes = self.cold_tail_bytes.max(cold_tail_bytes);
        for reg in pending_stream_entries {
            if seen_stream_ids.insert(reg.handle.id()) {
                self.pending_stream_entries.push(reg);
            }
        }
        true
    }

    /// Configures mipmap filter mode (`ClassicBox` vs `LinearHighQuality`), HD texture mip
    /// streaming, and GPU BCn compression pass-through for the next map load.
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

    /// Sets the explicit maximum dimension (`256..=1024`) for procedurally synthesized PBR maps
    /// (`_n`, `_orm`, `_h`) from the active VRAM budget tier, clearing cached PBR maps if it
    /// changes.
    pub fn set_procedural_pbr_max_dim(&mut self, max_dim: u32) {
        let clamped = max_dim.clamp(256, 1024);
        if self.procedural_pbr_max_dim() != clamped {
            self.normals.clear();
            self.roughness.clear();
            self.heights.clear();
            self.occlusions.clear();
            self.fixed_pbr_vram_bytes = 0;
            self.last_normal_lengths = None;
        }
        self.procedural_pbr_max_dim_override = clamped;
    }

    /// Temporarily enables or disables HD mip streaming for model-pipeline loads (used during
    /// `.egw` static prop & textured brush preparation so distant world props stream instead of
    /// pinning full-res textures across the whole map).
    pub fn set_static_model_streaming(&mut self, enabled: bool) {
        self.static_model_streaming = enabled;
    }

    /// `true` when model-pipeline diffuse loads may start at reduced base mips for spatial
    /// distance streaming.
    #[must_use]
    pub const fn static_model_streaming(&self) -> bool {
        self.static_model_streaming
    }

    /// Drains pending HD texture streaming registrations collected during map load.
    pub fn has_pending_stream_entries(&self) -> bool {
        !self.pending_stream_entries.is_empty()
    }

    pub fn take_pending_stream_entries(&mut self) -> Vec<PendingStreamRegistration> {
        std::mem::take(&mut self.pending_stream_entries)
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
            .chain(
                self.embedded
                    .values()
                    .filter_map(|h| h.upgrade().map(Handle::Strong)),
            )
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
}
