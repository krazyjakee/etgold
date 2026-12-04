//! Distance / PVS driven texture residency planning and VRAM budget enforcement.

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use bevy::tasks::Task;

use super::material_index::ImageMaterialIndex;
use super::mip_tail::{
    PendingStreamRegistration, StreamReloadSource, StreamSurfaceBound, StreamedMipTail,
};
use crate::render::image_quality::{
    MipFilterMode, STREAMING_COLD_TAIL_BUDGET_BYTES, STREAMING_COOLDOWN_SECS,
    STREAMING_MAX_DEMOTIONS_PER_FRAME, STREAMING_MAX_IN_FLIGHT_DECODES,
    STREAMING_MAX_PROMOTIONS_PER_FRAME, STREAMING_PLAN_INTERVAL_SECS, STREAMING_REPLAN_MOVE_DIST,
    TextureLoadFlags, estimate_texture_vram_bytes, streaming_base_mip_skip,
};

/// Live streaming residency record for one HD texture (`max(w, h) > base_dim`).
#[derive(Debug, Clone)]
pub struct TextureStreamEntry {
    /// Handle to the live Bevy [`Image`] asset.
    pub handle: Handle<Image>,
    /// Original VFS texture path for async promotion decodes.
    pub vfs_path: String,
    /// Full (post-`r_picmip`) width at mip 0.
    pub full_width: u32,
    /// Full (post-`r_picmip`) height at mip 0.
    pub full_height: u32,
    /// GPU texture format.
    pub format: TextureFormat,
    /// Address mode (`ClampToEdge` vs `Repeat`).
    pub clamped: bool,
    /// Per-shader mip policy (`allow_picmip && mipmaps` for all streamed textures).
    pub flags: TextureLoadFlags,
    /// Mipmap filter used during on-demand promotion.
    pub mip_filter: MipFilterMode,
    /// Whether the source texture is a GPU block-compressed `.dds`.
    pub compressed_dds: bool,
    /// Currently resident GPU mip skip (`0` = full resolution, `>= 1` = reduced base mip).
    pub current_mip_skip: u32,
    /// Distant base mip skip under the active VRAM budget tier.
    pub base_mip_skip: u32,
    /// World-space surface bounding spheres and PVS clusters referencing this texture.
    pub bounds: Vec<StreamSurfaceBound>,
    /// Last evaluated distance from the active camera to the nearest visible surface bound.
    pub last_distance: f32,
    /// Whether any surface referencing this texture was in the active camera PVS last frame.
    pub last_in_pvs: bool,
    /// Remaining anti-thrash cooldown seconds before an opposite transition may fire.
    pub cooldown_remaining: f32,
    /// Optional reduced base-mip backup for instant demotion.
    pub demoted_tail: Option<StreamedMipTail>,
    /// Target mip skip of an in-flight async decode task, if any.
    pub in_flight_target_skip: Option<u32>,
}

impl TextureStreamEntry {
    /// Estimated GPU VRAM bytes occupied at mip skip `skip`.
    #[must_use]
    pub fn vram_bytes_at_skip(&self, skip: u32) -> u64 {
        estimate_texture_vram_bytes(
            self.full_width,
            self.full_height,
            self.format,
            self.flags.mipmaps,
            skip,
        )
    }

    /// Estimated GPU VRAM bytes currently resident on the GPU.
    #[must_use]
    pub fn resident_vram_bytes(&self) -> u64 {
        self.vram_bytes_at_skip(self.current_mip_skip)
    }

    /// Evaluates `(nearest_distance, in_pvs)` relative to `cam_pos` and a PVS visibility predicate.
    #[must_use]
    pub fn evaluate_visibility(
        &self,
        cam_pos: Vec3,
        pvs_visible: &impl Fn(&[i32]) -> bool,
    ) -> (f32, bool) {
        if self.bounds.is_empty() {
            // Dynamic/unbounded textures (e.g. props/models) stay eligible near the camera.
            return (256.0, true);
        }
        let mut best_vis_dist = f32::INFINITY;
        let mut any_in_pvs = false;
        let mut best_any_dist = f32::INFINITY;
        for b in &self.bounds {
            let d = (cam_pos.distance(b.center) - b.radius).max(0.0);
            if d < best_any_dist {
                best_any_dist = d;
            }
            if b.clusters.is_empty() || pvs_visible(&b.clusters) {
                any_in_pvs = true;
                if d < best_vis_dist {
                    best_vis_dist = d;
                }
            }
        }
        if any_in_pvs {
            (best_vis_dist, true)
        } else {
            (best_any_dist, false)
        }
    }

    /// Computes desired mip skip for `(distance, in_pvs)` with a wide distance hysteresis band so
    /// camera motion across a threshold never causes promotion/demotion thrashing.
    #[must_use]
    pub fn desired_mip_skip(distance: f32, in_pvs: bool, current_skip: u32, base_skip: u32) -> u32 {
        if base_skip == 0 {
            return 0;
        }
        if !in_pvs {
            return base_skip;
        }
        if base_skip == 1 {
            // 1K -> 512px (or 512px -> 256px): 320-unit hysteresis band [1024, 1344].
            const PROMOTE_0: f32 = 1024.0;
            const DEMOTE_0: f32 = 1344.0;
            return if current_skip == 0 {
                if distance >= DEMOTE_0 { 1 } else { 0 }
            } else if distance <= PROMOTE_0 {
                0
            } else {
                1
            };
        }

        // Multi-step streaming (e.g. 2K -> 1K -> 512px/256px) with per-tier hysteresis bands:
        // mip 0: promote <= 640u,  demote >= 896u  (256u hysteresis)
        // mip 1: promote <= 1408u, demote >= 1792u (384u hysteresis)
        // mip 2: promote <= 2304u, demote >= 2816u (512u hysteresis)
        const PROMOTE: [f32; 3] = [640.0, 1408.0, 2304.0];
        const DEMOTE: [f32; 3] = [896.0, 1792.0, 2816.0];

        let mut target = current_skip.min(base_skip);
        while target > 0 {
            let next = target - 1;
            let thresh = PROMOTE.get(next as usize).copied().unwrap_or(2304.0);
            if distance <= thresh {
                target = next;
            } else {
                break;
            }
        }
        if target == current_skip.min(base_skip) {
            while target < base_skip {
                let thresh = DEMOTE.get(target as usize).copied().unwrap_or(2816.0);
                if distance >= thresh {
                    target += 1;
                } else {
                    break;
                }
            }
        }
        target
    }
}

/// Planned per-frame streaming action produced by [`TextureStreamingState::plan_frame_actions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamAction {
    /// Promote `asset_id` to a finer mip skip (`target_skip < current_mip_skip`).
    Promote {
        asset_id: AssetId<Image>,
        target_skip: u32,
    },
    /// Demote `asset_id` to a coarser mip skip (`target_skip > current_mip_skip`).
    Demote {
        asset_id: AssetId<Image>,
        target_skip: u32,
    },
}

/// Runtime telemetry snapshot for [`TextureStreamingState`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextureStreamingStats {
    /// Total estimated GPU VRAM bytes currently occupied by tracked HD textures.
    pub resident_vram_bytes: u64,
    /// Active VRAM budget in bytes.
    pub budget_bytes: u64,
    /// Number of tracked HD textures.
    pub tracked_textures: usize,
    /// Number of HD textures currently promoted above their distant base mip.
    pub promoted_textures: usize,
    /// Cumulative promotions applied.
    pub promotions_total: u64,
    /// Cumulative demotions applied.
    pub demotions_total: u64,
}

pub(super) struct StreamDecodeResult {
    pub(super) asset_id: AssetId<Image>,
    pub(super) target_skip: u32,
    pub(super) image: Option<Image>,
}

/// Evaluates `(nearest_distance, in_pvs)` from pre-cached per-bound PVS visibility flags.
fn evaluate_visibility_cached(
    bounds: &[StreamSurfaceBound],
    vis_flags: &[bool],
    cam_pos: Vec3,
) -> (f32, bool) {
    let mut best_vis_dist = f32::INFINITY;
    let mut any_in_pvs = false;
    let mut best_any_dist = f32::INFINITY;
    for (b, in_pvs) in bounds.iter().zip(vis_flags.iter().copied()) {
        let d = (cam_pos.distance(b.center) - b.radius).max(0.0);
        if d < best_any_dist {
            best_any_dist = d;
        }
        if in_pvs {
            any_in_pvs = true;
            if d < best_vis_dist {
                best_vis_dist = d;
            }
        }
    }
    if any_in_pvs {
        (best_vis_dist, true)
    } else {
        (best_any_dist, false)
    }
}

/// Reusable scratch buffers for [`TextureStreamingState::plan_frame_actions_inner`] so planning
/// never allocates fresh candidate or deduplication buffers.
#[derive(Default)]
struct PlannerScratch {
    restore: Vec<(AssetId<Image>, f32)>,
    evict: Vec<(AssetId<Image>, bool, f32, u64, u32)>,
    demote: Vec<(AssetId<Image>, bool, f32, u32)>,
    promote: Vec<(AssetId<Image>, f32, bool, u32)>,
    planned_ids: HashSet<AssetId<Image>>,
}

impl PlannerScratch {
    fn clear_all(&mut self) {
        self.restore.clear();
        self.evict.clear();
        self.demote.clear();
        self.promote.clear();
        self.planned_ids.clear();
    }
}

/// Per-frame distance-based HD texture LOD / mip streaming & VRAM residency manager.
#[derive(Resource, Default)]
pub struct TextureStreamingState {
    pub(super) entries: HashMap<AssetId<Image>, TextureStreamEntry>,
    /// Optional non-diffuse reload source for streamed PBR sidecar entries.
    pub(super) reload_sources: HashMap<AssetId<Image>, StreamReloadSource>,
    pub(super) in_flight: Vec<Task<StreamDecodeResult>>,
    /// Image IDs mutated on the previous frame whose referencing materials must be re-marked
    /// modified on this frame so Bevy 0.20 rebuilds material bind groups strictly *after*
    /// `prepare_assets::<GpuImage>` has installed the new GPU texture view and sampler.
    pub(super) pending_rebind_images: HashSet<AssetId<Image>>,
    /// O(1) reverse index mapping `AssetId<Image>` -> referencing materials.
    pub(super) material_index: ImageMaterialIndex,
    /// Per-entry cached PVS visibility flags aligned with `entry.bounds`, keyed by
    /// `cached_pvs_cluster`.
    pub(super) cell_pvs_cache: HashMap<AssetId<Image>, Vec<bool>>,
    /// BSP PVS cluster that `cell_pvs_cache` was populated for (`None` = invalidated).
    cached_pvs_cluster: Option<i32>,
    /// Reusable candidate & deduplication scratch buffers for planning.
    scratch: PlannerScratch,
    /// Last `base_dim` synced across tracked entries, plus dirty flag for new registrations.
    last_synced_base_dim: Option<u32>,
    base_dim_dirty: bool,
    /// Planner throttle bookkeeping.
    last_plan_cam_pos: Option<Vec3>,
    last_plan_cluster: Option<i32>,
    last_plan_budget_bytes: Option<u64>,
    last_plan_enabled: Option<bool>,
    planner_dt_accum: f32,
    pub(super) plan_dirty: bool,
    any_cooldown_active: bool,
    last_plan_had_actions: bool,
    /// Non-streamed PBR VRAM bytes (procedural normal/ORM/height & small sidecars) counted against
    /// `r_textureVramBudgetMb`.
    fixed_pbr_vram_bytes: u64,
    pub(super) cold_tail_bytes: usize,
    pub(super) stats: TextureStreamingStats,
}

impl TextureStreamingState {
    /// Clears all tracked streaming entries and cancels any pending async decodes (map unload /
    /// `vid_restart`).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.reload_sources.clear();
        self.in_flight.clear();
        self.pending_rebind_images.clear();
        self.cell_pvs_cache.clear();
        self.cached_pvs_cluster = None;
        self.scratch.clear_all();
        self.last_synced_base_dim = None;
        self.base_dim_dirty = false;
        self.last_plan_cam_pos = None;
        self.last_plan_cluster = None;
        self.last_plan_budget_bytes = None;
        self.last_plan_enabled = None;
        self.planner_dt_accum = 0.0;
        self.plan_dirty = true;
        self.any_cooldown_active = false;
        self.last_plan_had_actions = false;
        self.fixed_pbr_vram_bytes = 0;
        self.cold_tail_bytes = 0;
        self.stats = TextureStreamingStats::default();
    }

    /// Number of tracked HD streaming entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no HD textures are tracked for streaming.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Latest residency & budget telemetry snapshot.
    #[must_use]
    pub const fn stats(&self) -> TextureStreamingStats {
        self.stats
    }

    /// Non-streamed PBR VRAM bytes currently accounted against `r_textureVramBudgetMb`.
    #[must_use]
    pub const fn fixed_pbr_vram_bytes(&self) -> u64 {
        self.fixed_pbr_vram_bytes
    }

    /// Updates the non-streamed PBR VRAM footprint (procedural normal/ORM/height and sub-threshold
    /// sidecars) counted against `r_textureVramBudgetMb`.
    pub fn set_fixed_pbr_vram_bytes(&mut self, bytes: u64) {
        if self.fixed_pbr_vram_bytes == bytes {
            return;
        }
        self.fixed_pbr_vram_bytes = bytes;
        self.plan_dirty = true;
        let budget_bytes = self.stats.budget_bytes;
        self.refresh_stats(budget_bytes);
    }

    /// Looks up a tracked streaming entry by image [`AssetId`].
    #[must_use]
    pub fn entry(&self, id: AssetId<Image>) -> Option<&TextureStreamEntry> {
        self.entries.get(&id)
    }

    pub(super) fn remove_entry(&mut self, id: AssetId<Image>) -> bool {
        let Some(old) = self.entries.remove(&id) else {
            return false;
        };
        if let Some(ref tail) = old.demoted_tail {
            self.cold_tail_bytes = self.cold_tail_bytes.saturating_sub(tail.memory_bytes());
        }
        self.reload_sources.remove(&id);
        self.cell_pvs_cache.remove(&id);
        self.plan_dirty = true;
        true
    }

    /// Registers a streamed HD texture entry (enforcing `STREAMING_COLD_TAIL_BUDGET_BYTES` on
    /// cached demoted tails and never registering `nomipmaps` / `nopicmip` textures).
    pub fn register_entry(&mut self, mut entry: TextureStreamEntry) {
        if !entry.flags.mipmaps || !entry.flags.allow_picmip || entry.base_mip_skip == 0 {
            return;
        }
        if let Some(ref tail) = entry.demoted_tail {
            let tail_len = tail.memory_bytes();
            if self.cold_tail_bytes.saturating_add(tail_len) <= STREAMING_COLD_TAIL_BUDGET_BYTES {
                self.cold_tail_bytes = self.cold_tail_bytes.saturating_add(tail_len);
            } else {
                entry.demoted_tail = None;
            }
        }
        let id = entry.handle.id();
        if let Some(old) = self.entries.insert(id, entry)
            && let Some(old_tail) = old.demoted_tail
        {
            self.cold_tail_bytes = self.cold_tail_bytes.saturating_sub(old_tail.memory_bytes());
        }
        self.cell_pvs_cache.remove(&id);
        self.base_dim_dirty = true;
        self.plan_dirty = true;
        let budget_bytes = self.stats.budget_bytes;
        self.refresh_stats(budget_bytes);
    }

    /// Registers a batch of [`PendingStreamRegistration`] entries and attaches spatial world
    /// surface bounds keyed by normalized texture stem.
    pub fn register_pending(
        &mut self,
        pending: Vec<PendingStreamRegistration>,
        bounds_by_key: &HashMap<String, Vec<StreamSurfaceBound>>,
    ) {
        for reg in pending {
            let id = reg.handle.id();
            let reload_source = reg.reload_source;
            let bounds = bounds_by_key
                .get(&reg.normalized_key)
                .cloned()
                .unwrap_or_default();
            self.register_entry(TextureStreamEntry {
                handle: reg.handle,
                vfs_path: reg.vfs_path,
                full_width: reg.full_width,
                full_height: reg.full_height,
                format: reg.format,
                clamped: reg.clamped,
                flags: reg.flags,
                mip_filter: reg.mip_filter,
                compressed_dds: reg.compressed_dds,
                current_mip_skip: reg.current_mip_skip,
                base_mip_skip: reg.base_mip_skip,
                bounds,
                last_distance: f32::INFINITY,
                last_in_pvs: false,
                cooldown_remaining: 0.0,
                demoted_tail: reg.demoted_tail,
                in_flight_target_skip: None,
            });
            if self.entries.contains_key(&id) {
                if let Some(source) = reload_source {
                    self.reload_sources.insert(id, source);
                } else {
                    self.reload_sources.remove(&id);
                }
            }
        }
    }

    /// Updates `base_mip_skip` for all tracked entries only when `base_dim` changes or new entries
    /// were registered (`O(1)` no-op on steady-state frames).
    pub fn sync_base_dim(&mut self, base_dim: u32) {
        if self.last_synced_base_dim == Some(base_dim) && !self.base_dim_dirty {
            return;
        }
        let mut any_changed = false;
        for entry in self.entries.values_mut() {
            let next = streaming_base_mip_skip(entry.full_width, entry.full_height, base_dim);
            if entry.base_mip_skip != next {
                entry.base_mip_skip = next;
                any_changed = true;
            }
        }
        self.last_synced_base_dim = Some(base_dim);
        self.base_dim_dirty = false;
        if any_changed {
            self.plan_dirty = true;
        }
    }

    /// Total estimated VRAM bytes currently resident across all tracked HD textures plus
    /// non-streamed procedural/sidecar PBR maps.
    #[must_use]
    pub fn resident_vram_bytes(&self) -> u64 {
        self.entries
            .values()
            .map(TextureStreamEntry::resident_vram_bytes)
            .fold(self.fixed_pbr_vram_bytes, u64::saturating_add)
    }

    pub(super) fn refresh_stats(&mut self, budget_bytes: u64) {
        let mut resident = self.fixed_pbr_vram_bytes;
        let mut promoted = 0usize;
        for entry in self.entries.values() {
            resident = resident.saturating_add(entry.resident_vram_bytes());
            if entry.current_mip_skip < entry.base_mip_skip {
                promoted += 1;
            }
        }
        self.stats.resident_vram_bytes = resident;
        self.stats.budget_bytes = budget_bytes;
        self.stats.tracked_textures = self.entries.len();
        self.stats.promoted_textures = promoted;
    }

    /// Applies a completed transition to `asset_id`'s residency bookkeeping (used both by
    /// [`super::update_texture_streaming_system`] and deterministic unit tests).
    pub fn mark_transition_complete(&mut self, asset_id: AssetId<Image>, new_skip: u32) {
        if let Some(entry) = self.entries.get_mut(&asset_id) {
            let old_skip = entry.current_mip_skip;
            entry.current_mip_skip = new_skip;
            entry.in_flight_target_skip = None;
            entry.cooldown_remaining = STREAMING_COOLDOWN_SECS;
            self.any_cooldown_active = true;
            self.last_plan_had_actions = true;
            if new_skip < old_skip {
                self.stats.promotions_total = self.stats.promotions_total.saturating_add(1);
            } else if new_skip > old_skip {
                self.stats.demotions_total = self.stats.demotions_total.saturating_add(1);
            }
        }
        let budget_bytes = self.stats.budget_bytes;
        self.refresh_stats(budget_bytes);
    }

    /// Pure per-frame residency planner: computes distance & PVS priority for every tracked HD
    /// texture, enforces `budget_bytes` (demoting farthest/off-PVS textures first when over
    /// budget), respects hysteresis and anti-thrash cooldowns, and rate-limits promotions &
    /// demotions per frame.
    pub fn plan_frame_actions(
        &mut self,
        cam_pos: Vec3,
        dt: f32,
        budget_bytes: u64,
        enabled: bool,
        pvs_visible: impl Fn(&[i32]) -> bool,
    ) -> Vec<StreamAction> {
        let dt = if dt.is_finite() && dt > 0.0 {
            dt.min(0.25)
        } else {
            0.0
        };
        self.plan_frame_actions_inner(cam_pos, None, dt, budget_bytes, enabled, pvs_visible)
    }

    /// Throttled residency planner with per-cell PVS caching keyed by `cam_cluster`.
    ///
    /// Re-plans immediately on first run, entry/budget/enabled changes, BSP cluster transitions, or
    /// camera movement exceeding `STREAMING_REPLAN_MOVE_DIST` (`64` units). Otherwise accumulates
    /// `dt` and runs on the `STREAMING_PLAN_INTERVAL_SECS` (~10 Hz) cadence only while work is
    /// pending (active cooldowns, prior actions, in-flight decodes, or sub-threshold motion).
    pub fn plan_frame_actions_throttled(
        &mut self,
        cam_pos: Vec3,
        cam_cluster: i32,
        dt: f32,
        budget_bytes: u64,
        enabled: bool,
        pvs_visible: impl Fn(&[i32]) -> bool,
    ) -> Vec<StreamAction> {
        let dt = if dt.is_finite() && dt > 0.0 {
            dt.min(0.25)
        } else {
            0.0
        };
        self.planner_dt_accum = (self.planner_dt_accum + dt).min(1.0);

        let moved_far = self.last_plan_cam_pos.is_none_or(|prev| {
            cam_pos.distance_squared(prev) > STREAMING_REPLAN_MOVE_DIST * STREAMING_REPLAN_MOVE_DIST
        });
        let moved_any = self
            .last_plan_cam_pos
            .is_none_or(|prev| cam_pos.distance_squared(prev) > 1e-4);
        let cluster_changed = self.last_plan_cluster != Some(cam_cluster);
        let budget_changed = self.last_plan_budget_bytes != Some(budget_bytes);
        let enabled_changed = self.last_plan_enabled != Some(enabled);

        let immediate =
            self.plan_dirty || moved_far || cluster_changed || budget_changed || enabled_changed;
        let has_pending_work = self.any_cooldown_active
            || self.last_plan_had_actions
            || !self.in_flight.is_empty()
            || moved_any;
        let cadence_due = has_pending_work && self.planner_dt_accum >= STREAMING_PLAN_INTERVAL_SECS;

        if !immediate && !cadence_due {
            return Vec::new();
        }

        let plan_dt = std::mem::take(&mut self.planner_dt_accum).min(0.25);
        self.last_plan_cam_pos = Some(cam_pos);
        self.last_plan_cluster = Some(cam_cluster);
        self.last_plan_budget_bytes = Some(budget_bytes);
        self.last_plan_enabled = Some(enabled);
        self.plan_dirty = false;

        let actions = self.plan_frame_actions_inner(
            cam_pos,
            Some(cam_cluster),
            plan_dt,
            budget_bytes,
            enabled,
            pvs_visible,
        );
        self.last_plan_had_actions = !actions.is_empty();
        actions
    }

    fn plan_frame_actions_inner(
        &mut self,
        cam_pos: Vec3,
        cam_cluster: Option<i32>,
        dt: f32,
        budget_bytes: u64,
        enabled: bool,
        pvs_visible: impl Fn(&[i32]) -> bool,
    ) -> Vec<StreamAction> {
        let Self {
            entries,
            reload_sources,
            cell_pvs_cache,
            cached_pvs_cluster,
            scratch,
            any_cooldown_active,
            fixed_pbr_vram_bytes,
            stats,
            ..
        } = self;

        if let Some(cluster) = cam_cluster
            && *cached_pvs_cluster != Some(cluster)
        {
            for flags in cell_pvs_cache.values_mut() {
                flags.clear();
            }
            *cached_pvs_cluster = Some(cluster);
        }

        let mut resident_bytes = *fixed_pbr_vram_bytes;
        let mut promoted_textures = 0usize;
        let mut active_in_flight = 0usize;
        let mut cooldown_active = false;

        for (&id, entry) in entries.iter_mut() {
            entry.cooldown_remaining = (entry.cooldown_remaining - dt).max(0.0);
            if entry.cooldown_remaining > 0.0 {
                cooldown_active = true;
            }
            if entry.in_flight_target_skip.is_some() {
                active_in_flight += 1;
            }
            let (dist, in_pvs) = if cam_cluster.is_some() {
                if entry.bounds.is_empty() {
                    (256.0, true)
                } else {
                    let vis_flags = cell_pvs_cache.entry(id).or_default();
                    if vis_flags.len() != entry.bounds.len() {
                        vis_flags.clear();
                        vis_flags.reserve(entry.bounds.len());
                        for b in &entry.bounds {
                            vis_flags.push(b.clusters.is_empty() || pvs_visible(&b.clusters));
                        }
                    }
                    evaluate_visibility_cached(&entry.bounds, vis_flags, cam_pos)
                }
            } else {
                entry.evaluate_visibility(cam_pos, &pvs_visible)
            };
            entry.last_distance = dist;
            entry.last_in_pvs = in_pvs;
            resident_bytes = resident_bytes.saturating_add(entry.resident_vram_bytes());
            if entry.current_mip_skip < entry.base_mip_skip {
                promoted_textures += 1;
            }
        }
        *any_cooldown_active = cooldown_active;
        stats.resident_vram_bytes = resident_bytes;
        stats.budget_bytes = budget_bytes;
        stats.tracked_textures = entries.len();
        stats.promoted_textures = promoted_textures;

        let mut actions = Vec::new();

        if !enabled {
            scratch.restore.clear();
            scratch.restore.extend(
                entries
                    .iter()
                    .filter(|(_, e)| e.current_mip_skip > 0 && e.in_flight_target_skip.is_none())
                    .map(|(&id, e)| (id, e.last_distance)),
            );
            scratch.restore.sort_by(|a, b| a.1.total_cmp(&b.1));
            let cap = STREAMING_MAX_PROMOTIONS_PER_FRAME
                .min(STREAMING_MAX_IN_FLIGHT_DECODES.saturating_sub(active_in_flight));
            for &(id, _) in scratch.restore.iter().take(cap) {
                actions.push(StreamAction::Promote {
                    asset_id: id,
                    target_skip: 0,
                });
            }
            return actions;
        }

        scratch.planned_ids.clear();

        // 1. Over-budget evictions first (ignoring cooldown so the VRAM ceiling is always obeyed).
        let mut demotions = 0usize;
        let mut planned_vram = resident_bytes;
        if planned_vram > budget_bytes {
            scratch.evict.clear();
            scratch.evict.extend(
                entries
                    .iter()
                    .filter(|(_, e)| {
                        e.current_mip_skip < e.base_mip_skip && e.in_flight_target_skip.is_none()
                    })
                    .map(|(&id, e)| {
                        (
                            id,
                            e.last_in_pvs,
                            e.last_distance,
                            e.resident_vram_bytes(),
                            e.base_mip_skip,
                        )
                    }),
            );
            // Evict off-PVS first, then farthest distance, then largest VRAM footprint.
            scratch.evict.sort_by(|a, b| {
                a.1.cmp(&b.1)
                    .then_with(|| b.2.total_cmp(&a.2))
                    .then_with(|| b.3.cmp(&a.3))
            });
            for &(id, _, _, cur_bytes, base_skip) in &scratch.evict {
                if planned_vram <= budget_bytes || demotions >= STREAMING_MAX_DEMOTIONS_PER_FRAME {
                    break;
                }
                let next_bytes = entries[&id].vram_bytes_at_skip(base_skip);
                planned_vram = planned_vram
                    .saturating_sub(cur_bytes)
                    .saturating_add(next_bytes);
                scratch.planned_ids.insert(id);
                actions.push(StreamAction::Demote {
                    asset_id: id,
                    target_skip: base_skip,
                });
                demotions += 1;
            }
        }

        // 2 & 3. Gather normal hysteresis-gated demotions and distance-sorted promotions in a
        // single scan over `entries`, using `scratch.planned_ids` (O(1)) instead of O(N) scans.
        let can_demote = demotions < STREAMING_MAX_DEMOTIONS_PER_FRAME;
        let promo_cap = STREAMING_MAX_PROMOTIONS_PER_FRAME
            .min(STREAMING_MAX_IN_FLIGHT_DECODES.saturating_sub(active_in_flight));
        let can_promote = promo_cap > 0 && resident_bytes <= budget_bytes;

        scratch.demote.clear();
        scratch.promote.clear();
        if can_demote || can_promote {
            for (&id, e) in entries.iter() {
                if e.in_flight_target_skip.is_some()
                    || e.cooldown_remaining > 0.0
                    || scratch.planned_ids.contains(&id)
                {
                    continue;
                }
                let desired = TextureStreamEntry::desired_mip_skip(
                    e.last_distance,
                    e.last_in_pvs,
                    e.current_mip_skip,
                    e.base_mip_skip,
                );
                if can_demote && desired > e.current_mip_skip {
                    scratch
                        .demote
                        .push((id, e.last_in_pvs, e.last_distance, desired));
                } else if can_promote && desired < e.current_mip_skip {
                    let is_sidecar = reload_sources.contains_key(&id);
                    scratch
                        .promote
                        .push((id, e.last_distance, is_sidecar, desired));
                }
            }
        }

        if can_demote && !scratch.demote.is_empty() {
            scratch
                .demote
                .sort_by(|a, b| a.1.cmp(&b.1).then_with(|| b.2.total_cmp(&a.2)));
            for &(id, _, _, target_skip) in &scratch.demote {
                if demotions >= STREAMING_MAX_DEMOTIONS_PER_FRAME {
                    break;
                }
                let entry = &entries[&id];
                let cur_bytes = entry.resident_vram_bytes();
                let next_bytes = entry.vram_bytes_at_skip(target_skip);
                planned_vram = planned_vram
                    .saturating_sub(cur_bytes)
                    .saturating_add(next_bytes);
                actions.push(StreamAction::Demote {
                    asset_id: id,
                    target_skip,
                });
                demotions += 1;
            }
        }

        if can_promote && planned_vram < budget_bytes && !scratch.promote.is_empty() {
            // Closest surfaces first; on distance ties (lockstep diffuse + PBR sidecar), promote
            // diffuse ahead of its sidecar maps.
            scratch
                .promote
                .sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.2.cmp(&b.2)));
            let mut promoted = 0usize;
            for &(id, _, _, desired_skip) in &scratch.promote {
                if promoted >= promo_cap {
                    break;
                }
                let entry = &entries[&id];
                let cur_bytes = entry.resident_vram_bytes();
                // Try desired skip first; if it would exceed budget, try a coarser intermediate
                // step (`desired_skip + 1 .. current_mip_skip`) so close textures still sharpen
                // smoothly within tight budgets.
                let mut chosen: Option<(u32, u64)> = None;
                for cand_skip in desired_skip..entry.current_mip_skip {
                    let cand_bytes = entry.vram_bytes_at_skip(cand_skip);
                    let delta = cand_bytes.saturating_sub(cur_bytes);
                    if planned_vram.saturating_add(delta) <= budget_bytes {
                        chosen = Some((cand_skip, delta));
                        break;
                    }
                }
                if let Some((target_skip, delta)) = chosen {
                    planned_vram = planned_vram.saturating_add(delta);
                    actions.push(StreamAction::Promote {
                        asset_id: id,
                        target_skip,
                    });
                    promoted += 1;
                }
            }
        }

        actions
    }
}
