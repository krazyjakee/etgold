//! Distance / PVS driven HD texture mip streaming within the VRAM budget (#18).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageSampler, ImageSamplerDescriptor};
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::tasks::{AsyncComputeTaskPool, Task};

use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::bsp_loader::{
    LoadedMapAssets, MapVfsResource, TextureCache, decode_rgba_from_vfs, read_vfs_texture_bytes,
};
use crate::render::coords::bevy_to_et_pos;
use crate::render::material::Q3EnhancedMaterial;
use crate::render::multiview::MultiviewCamera;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::sky::SkyPortalCamera;

use super::*;

mod system;

pub use system::update_texture_streaming_system;

/// World-space bounding sphere and BSP PVS clusters of a surface group referencing a streamed HD
/// texture (#18).
#[derive(Debug, Clone)]
pub struct StreamSurfaceBound {
    /// Bounding sphere center in Bevy world space.
    pub center: Vec3,
    /// Bounding sphere radius in Bevy/Quake units.
    pub radius: f32,
    /// Sorted unique BSP PVS clusters touching this surface group (empty = always visible).
    pub clusters: Vec<i32>,
}

/// Compact pre-sliced reduced base-mip buffer retained (within [`STREAMING_COLD_TAIL_BUDGET_BYTES`])
/// so demoting a texture back down to its distant base mip is instant and requires zero VFS I/O.
#[derive(Debug, Clone)]
pub struct StreamedMipTail {
    /// Width of the reduced base mip level.
    pub width: u32,
    /// Height of the reduced base mip level.
    pub height: u32,
    /// Number of mip levels in [`Self::data`].
    pub mip_level_count: u32,
    /// GPU texture format.
    pub format: TextureFormat,
    /// Top mip levels skipped relative to full resolution.
    pub mip_skip: u32,
    /// Contiguous GPU mip chain bytes from `mip_skip` down to `1×1`.
    pub data: Arc<Vec<u8>>,
}

impl StreamedMipTail {
    /// Builds a GPU-only Bevy [`Image`] from this reduced mip tail.
    #[must_use]
    pub fn to_bevy_image(&self, sampler: ImageSamplerDescriptor) -> Image {
        let mut image = Image::new_uninit(
            Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            self.format,
            RenderAssetUsages::RENDER_WORLD,
        );
        image.texture_descriptor.mip_level_count = self.mip_level_count;
        image.sampler = ImageSampler::Descriptor(sampler);
        image.data = Some((*self.data).clone());
        image
    }
}

/// Deferred registration emitted during off-thread map texture decoding and adopted into
/// [`TextureStreamingState`] when the map commits on the main thread (#18).
#[derive(Debug, Clone)]
pub struct PendingStreamRegistration {
    /// Image asset handle shared with world/model materials.
    pub handle: Handle<Image>,
    /// Original VFS texture path for on-demand mip-0 promotion.
    pub vfs_path: String,
    /// Normalized shader/texture stem used to bind spatial world surface bounds.
    pub normalized_key: String,
    /// Full (post-`r_picmip`) width at mip 0.
    pub full_width: u32,
    /// Full (post-`r_picmip`) height at mip 0.
    pub full_height: u32,
    /// GPU texture format (`Rgba8UnormSrgb`, `Bc7RgbaUnormSrgb`, ...).
    pub format: TextureFormat,
    /// Address mode (`ClampToEdge` vs `Repeat`).
    pub clamped: bool,
    /// Per-shader `nopicmip` / `nomipmaps` flags.
    pub flags: TextureLoadFlags,
    /// Mipmap filter used when decoding mip 0 on demand.
    pub mip_filter: MipFilterMode,
    /// `true` when the VFS source is a GPU block-compressed `.dds`.
    pub compressed_dds: bool,
    /// Initial mip skip currently uploaded on the GPU.
    pub current_mip_skip: u32,
    /// Target distant base mip skip.
    pub base_mip_skip: u32,
    /// Optional reduced base-mip backup for instant demotion.
    pub demoted_tail: Option<StreamedMipTail>,
}

/// Live streaming residency record for one HD texture (`max(w, h) > base_dim`, `#18`).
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
    /// camera motion across a threshold never causes promotion/demotion thrashing (#18).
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
        // Check promotions toward finer mips.
        while target > 0 {
            let next = target - 1;
            let thresh = PROMOTE.get(next as usize).copied().unwrap_or(2304.0);
            if distance <= thresh {
                target = next;
            } else {
                break;
            }
        }
        // Check demotions toward coarser mips (only if we didn't just promote).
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

struct StreamDecodeResult {
    asset_id: AssetId<Image>,
    target_skip: u32,
    image: Option<Image>,
}

/// Per-frame distance-based HD texture LOD / mip streaming & VRAM residency manager (#18).
#[derive(Resource, Default)]
pub struct TextureStreamingState {
    entries: HashMap<AssetId<Image>, TextureStreamEntry>,
    in_flight: Vec<Task<StreamDecodeResult>>,
    /// Image IDs mutated last frame whose referencing materials must be re-marked modified on
    /// this frame so Bevy 0.20 rebuilds material bind groups strictly *after*
    /// `prepare_assets::<GpuImage>` has installed the new GPU texture view and sampler (`#18`).
    pending_rebind_images: HashSet<AssetId<Image>>,
    cold_tail_bytes: usize,
    stats: TextureStreamingStats,
}

impl TextureStreamingState {
    /// Clears all tracked streaming entries and cancels any pending async decodes (map unload /
    /// `vid_restart`).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.in_flight.clear();
        self.pending_rebind_images.clear();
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

    /// Looks up a tracked streaming entry by image [`AssetId`].
    #[must_use]
    pub fn entry(&self, id: AssetId<Image>) -> Option<&TextureStreamEntry> {
        self.entries.get(&id)
    }

    /// Registers a streamed HD texture entry (enforcing [`STREAMING_COLD_TAIL_BUDGET_BYTES`] on
    /// cached demoted tails and never registering `nomipmaps` / `nopicmip` textures).
    pub fn register_entry(&mut self, mut entry: TextureStreamEntry) {
        if !entry.flags.mipmaps || !entry.flags.allow_picmip || entry.base_mip_skip == 0 {
            return;
        }
        if let Some(ref tail) = entry.demoted_tail {
            let tail_len = tail.data.len();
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
            self.cold_tail_bytes = self.cold_tail_bytes.saturating_sub(old_tail.data.len());
        }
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
        }
    }

    /// Updates `base_mip_skip` for all tracked entries when the active VRAM budget tier changes.
    pub fn sync_base_dim(&mut self, base_dim: u32) {
        for entry in self.entries.values_mut() {
            entry.base_mip_skip =
                streaming_base_mip_skip(entry.full_width, entry.full_height, base_dim);
        }
    }

    /// Total estimated VRAM bytes currently resident across all tracked HD textures.
    #[must_use]
    pub fn resident_vram_bytes(&self) -> u64 {
        self.entries
            .values()
            .map(TextureStreamEntry::resident_vram_bytes)
            .sum()
    }

    fn refresh_stats(&mut self, budget_bytes: u64) {
        let mut resident = 0u64;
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
    /// [`update_texture_streaming_system`] and deterministic unit tests).
    pub fn mark_transition_complete(&mut self, asset_id: AssetId<Image>, new_skip: u32) {
        if let Some(entry) = self.entries.get_mut(&asset_id) {
            let old_skip = entry.current_mip_skip;
            entry.current_mip_skip = new_skip;
            entry.in_flight_target_skip = None;
            entry.cooldown_remaining = STREAMING_COOLDOWN_SECS;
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
    /// demotions per frame (#18).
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
        let mut resident_bytes = 0u64;
        for entry in self.entries.values_mut() {
            entry.cooldown_remaining = (entry.cooldown_remaining - dt).max(0.0);
            let (dist, in_pvs) = entry.evaluate_visibility(cam_pos, &pvs_visible);
            entry.last_distance = dist;
            entry.last_in_pvs = in_pvs;
            resident_bytes = resident_bytes.saturating_add(entry.resident_vram_bytes());
        }
        self.refresh_stats(budget_bytes);

        let mut actions = Vec::new();
        let active_in_flight = self
            .entries
            .values()
            .filter(|e| e.in_flight_target_skip.is_some())
            .count();

        // When streaming is turned off (e.g. `r_textureStreaming 0` or Classic), restore any
        // currently demoted textures back to full mip 0 cleanly (rate-limited).
        if !enabled {
            let mut restore: Vec<(AssetId<Image>, f32)> = self
                .entries
                .iter()
                .filter(|(_, e)| e.current_mip_skip > 0 && e.in_flight_target_skip.is_none())
                .map(|(&id, e)| (id, e.last_distance))
                .collect();
            restore.sort_by(|a, b| a.1.total_cmp(&b.1));
            let cap = STREAMING_MAX_PROMOTIONS_PER_FRAME
                .min(STREAMING_MAX_IN_FLIGHT_DECODES.saturating_sub(active_in_flight));
            for (id, _) in restore.into_iter().take(cap) {
                actions.push(StreamAction::Promote {
                    asset_id: id,
                    target_skip: 0,
                });
            }
            return actions;
        }

        // 1. Over-budget evictions first (ignoring cooldown so the VRAM ceiling is always obeyed).
        let mut demotions = 0usize;
        let mut planned_vram = resident_bytes;
        if planned_vram > budget_bytes {
            let mut evict_candidates: Vec<(AssetId<Image>, bool, f32, u64, u32)> = self
                .entries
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
                })
                .collect();
            // Evict off-PVS first, then farthest distance, then largest VRAM footprint.
            evict_candidates.sort_by(|a, b| {
                a.1.cmp(&b.1)
                    .then_with(|| b.2.total_cmp(&a.2))
                    .then_with(|| b.3.cmp(&a.3))
            });
            for (id, _, _, cur_bytes, base_skip) in evict_candidates {
                if planned_vram <= budget_bytes || demotions >= STREAMING_MAX_DEMOTIONS_PER_FRAME {
                    break;
                }
                let next_bytes = self.entries[&id].vram_bytes_at_skip(base_skip);
                planned_vram = planned_vram
                    .saturating_sub(cur_bytes)
                    .saturating_add(next_bytes);
                actions.push(StreamAction::Demote {
                    asset_id: id,
                    target_skip: base_skip,
                });
                demotions += 1;
            }
        }

        // 2. Normal hysteresis-gated distance / PVS demotions.
        if demotions < STREAMING_MAX_DEMOTIONS_PER_FRAME {
            let mut demote_candidates: Vec<(AssetId<Image>, bool, f32, u32)> = self
                .entries
                .iter()
                .filter_map(|(&id, e)| {
                    if e.in_flight_target_skip.is_some()
                        || e.cooldown_remaining > 0.0
                        || actions.iter().any(|a| match *a {
                            StreamAction::Demote { asset_id, .. }
                            | StreamAction::Promote { asset_id, .. } => asset_id == id,
                        })
                    {
                        return None;
                    }
                    let desired = TextureStreamEntry::desired_mip_skip(
                        e.last_distance,
                        e.last_in_pvs,
                        e.current_mip_skip,
                        e.base_mip_skip,
                    );
                    (desired > e.current_mip_skip).then_some((
                        id,
                        e.last_in_pvs,
                        e.last_distance,
                        desired,
                    ))
                })
                .collect();
            demote_candidates.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| b.2.total_cmp(&a.2)));
            for (id, _, _, target_skip) in demote_candidates {
                if demotions >= STREAMING_MAX_DEMOTIONS_PER_FRAME {
                    break;
                }
                let entry = &self.entries[&id];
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

        // 3. Distance-sorted promotions strictly within remaining VRAM budget.
        let promo_cap = STREAMING_MAX_PROMOTIONS_PER_FRAME
            .min(STREAMING_MAX_IN_FLIGHT_DECODES.saturating_sub(active_in_flight));
        if promo_cap > 0 && resident_bytes <= budget_bytes && planned_vram < budget_bytes {
            let mut promote_candidates: Vec<(AssetId<Image>, f32, u32)> = self
                .entries
                .iter()
                .filter_map(|(&id, e)| {
                    if e.in_flight_target_skip.is_some()
                        || e.cooldown_remaining > 0.0
                        || actions.iter().any(|a| match *a {
                            StreamAction::Demote { asset_id, .. }
                            | StreamAction::Promote { asset_id, .. } => asset_id == id,
                        })
                    {
                        return None;
                    }
                    let desired = TextureStreamEntry::desired_mip_skip(
                        e.last_distance,
                        e.last_in_pvs,
                        e.current_mip_skip,
                        e.base_mip_skip,
                    );
                    (desired < e.current_mip_skip).then_some((id, e.last_distance, desired))
                })
                .collect();
            promote_candidates.sort_by(|a, b| a.1.total_cmp(&b.1));
            let mut promoted = 0usize;
            for (id, _, desired_skip) in promote_candidates {
                if promoted >= promo_cap {
                    break;
                }
                let entry = &self.entries[&id];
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
