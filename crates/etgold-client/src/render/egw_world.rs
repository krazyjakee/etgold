//! ETGold World (`.egw`) large-map renderer: streamed CDLOD / geoclipmap terrain mesh generation,
//! instanced glTF prop LOD & HLOD cluster batching, and GPU-occlusion / CPU portal+frustum
//! visibility culling.
//!
//! Converts native id Tech 3 **Z-up `f32`** coordinates into Bevy **Y-up** strictly at the render
//! boundary via [`crate::render::coords`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use bevy::prelude::*;
use etgold_bsp::{
    BspMap, EgwHeightfieldCutoutMask, EgwHeightfieldTile, EgwHeightfieldTileData, EgwInstance,
    EgwManifest, EgwSkybox3d, EgwSurfaceTable,
};
use etgold_net::systeminfo::ServerViewLimits;

use crate::hardware_profile::HardwareTier;
use crate::render::presets::{RenderSettings, VisualPreset};

pub mod async_terrain;
pub mod atmosphere;
pub mod gpu_culling;
pub mod grass;
pub mod impostor;
pub mod lod;
mod materials;
mod prefabs;
pub mod probes;
pub mod props;
mod spawn;
pub mod stock;
mod streaming;
pub mod terrain_material;
mod terrain_mesh;
pub mod terrain_normals;
pub mod terrain_quadtree;
#[cfg(test)]
mod tests;
pub mod water;

pub use async_terrain::{AsyncTerrainRebuildQueue, MAX_TERRAIN_COMMITS_PER_FRAME};
pub use gpu_culling::{EgwScatterChunkEntity, EgwScatterStats};
pub use lod::{
    CameraStreamingGate, EgwInstanceLodFrame, EgwInstanceLodStats, EgwInstanceLodTable,
    InstanceLodChoice, select_cdlod_level_with_hysteresis, select_initial_resident_tiles,
    select_instance_lod_choice,
};
pub use prefabs::{glb_scene_parts, read_glb_scene};
pub use probes::{EgwProbeGridState, EgwProbeLit};
pub use spawn::{
    EgwSpawnAssets, EgwSpawnCompanionState, should_run_spawn_egw_world, spawn_egw_world_system,
};
pub use streaming::{
    update_egw_sky_ceiling_system, update_egw_world_instance_lod_system,
    update_egw_world_streaming_system,
};
pub use terrain_mesh::{
    build_impostor_quad_mesh, build_terrain_tile_mesh, build_terrain_tile_mesh_in_world,
    build_terrain_tile_mesh_with_cutout,
};
pub use water::{EgwWaterState, EgwWaterSurface, EgwWaterVolume};

pub(in crate::render) use materials::load_egw_rgba_image;
use materials::{PreparedTerrainMaterial, prepare_egw_materials_off_thread};
use prefabs::{
    PreparedVistaGlb, parse_unique_bsp_prefabs_off_thread, prepare_bsp_prefab_textures_off_thread,
    prepare_vista_glb_off_thread,
};
use streaming::EgwServerViewLimitsCache;
use terrain_mesh::TerrainTileStyle;

/// Maximum CDLOD subdivision steps (stride `1 << level`: `1, 2, 4, 8, 16`).
pub const MAX_CDLOD_LEVEL: u32 = 4;
/// Default terrain edge skirt drop (Quake units) added along tile borders to hide T-junction
/// cracks between adjacent tiles at different CDLOD levels.
pub const DEFAULT_TERRAIN_SKIRT_DEPTH: f32 = 32.0;
/// Smallest accepted `r_lodDistanceScale`.
pub const MIN_LOD_DISTANCE_SCALE: f32 = 0.25;
/// Largest accepted `r_lodDistanceScale`.
pub const MAX_LOD_DISTANCE_SCALE: f32 = 4.0;

/// `r_lodDistanceScale` clamped to [`MIN_LOD_DISTANCE_SCALE`]`..=`[`MAX_LOD_DISTANCE_SCALE`]
/// (`1.0` when non-finite or not positive).
#[must_use]
pub fn sanitize_lod_distance_scale(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value.clamp(MIN_LOD_DISTANCE_SCALE, MAX_LOD_DISTANCE_SCALE)
    } else {
        1.0
    }
}

/// Per-tier CDLOD and instance LOD configuration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EgwRenderBudget {
    /// Maximum resident terrain tiles kept streamed in GPU memory (sized for 1 GB VRAM on `Low`).
    pub max_resident_tiles: usize,
    /// Minimum CDLOD level (`0` = full resolution, `1` = half resolution on `Low`).
    pub min_cdlod_level: u32,
    /// Base CDLOD switch distance in Quake units (doubles per LOD level).
    pub cdlod_base_distance: f32,
    /// Distance beyond which HLOD cluster meshes replace individual prop instances.
    pub hlod_switch_distance: f32,
    /// Distance beyond which far props collapse to impostor billboards.
    pub impostor_switch_distance: f32,
    /// Maximum draw distance for cosmetic (non-occluder) props.
    pub cosmetic_cull_distance: f32,
    /// Server-enforced minimum view distance for `gameplay_occluder` geometry (fairness rule:
    /// low settings never reveal more than high settings).
    pub min_occluder_distance: f32,
    /// Draw distance for props with a cheap far representation (`lod_models` or an HLOD
    /// cluster): their coarsest LOD stays drawn out to here (`0` = `cosmetic_cull_distance`), so
    /// big worlds don't pop props inside the visible aerial haze.
    pub lod_prop_cull_distance: f32,
    /// Cosmetic props whose bounding radius subtends less than this (radius / distance) cull as
    /// sub-pixel clutter (`0` disables).
    pub min_prop_view_angle: f32,
    /// Partial, never-opaque aerial-perspective haze showing the whole world (`false`: a dense
    /// linear haze turning opaque where cosmetic props cull, for `Low` / `Software` and whenever
    /// the server enforces `sv_fogDist`).
    pub aerial_haze: bool,
    /// Use baked GPU hemi-octahedral impostors (and spatially chunked impostor batches) beyond
    /// `impostor_switch_distance` even for props that have `lod_models`.
    pub octahedral_impostors: bool,
    /// Multiplier already folded into the switch distances above and applied to each prop's own
    /// `.egw` `lod_models` hand-over distances (`r_lodDistanceScale`, see
    /// [`Self::with_lod_distance_scale`]).
    pub lod_distance_scale: f32,
}

impl Default for EgwRenderBudget {
    fn default() -> Self {
        Self {
            max_resident_tiles: 32,
            min_cdlod_level: 0,
            cdlod_base_distance: 2048.0,
            hlod_switch_distance: 8192.0,
            impostor_switch_distance: 14_000.0,
            cosmetic_cull_distance: 24_000.0,
            min_occluder_distance: 16_000.0,
            lod_prop_cull_distance: 0.0,
            min_prop_view_angle: 0.0,
            aerial_haze: false,
            octahedral_impostors: true,
            lod_distance_scale: 1.0,
        }
    }
}

impl EgwRenderBudget {
    /// Per-tier ETGold World render budget calibrated for 2012 `Low` through modern `High`
    /// hardware. `High` / `Mid` keep full meshes out to 14 000 / 10 000 units before impostors
    /// (#183); every switch is softened by the `lod` hysteresis deadbands and the GPU
    /// `VisibilityRange` LOD / impostor dither.
    ///
    /// Fairness rule: `min_occluder_distance` is identical across every tier so low settings
    /// never reveal more than high settings.
    #[must_use]
    pub const fn for_tier(tier: HardwareTier) -> Self {
        match tier {
            HardwareTier::High => Self {
                max_resident_tiles: 64,
                min_cdlod_level: 0,
                cdlod_base_distance: 3072.0,
                hlod_switch_distance: 14_336.0,
                impostor_switch_distance: 14_000.0,
                cosmetic_cull_distance: 28_000.0,
                min_occluder_distance: 16_000.0,
                lod_prop_cull_distance: 96_000.0,
                min_prop_view_angle: 0.0012,
                aerial_haze: true,
                octahedral_impostors: true,
                lod_distance_scale: 1.0,
            },
            HardwareTier::Mid => Self {
                max_resident_tiles: 32,
                min_cdlod_level: 0,
                cdlod_base_distance: 2560.0,
                hlod_switch_distance: 10_240.0,
                impostor_switch_distance: 10_000.0,
                cosmetic_cull_distance: 20_000.0,
                min_occluder_distance: 16_000.0,
                lod_prop_cull_distance: 72_000.0,
                min_prop_view_angle: 0.002,
                aerial_haze: true,
                octahedral_impostors: true,
                lod_distance_scale: 1.0,
            },
            HardwareTier::Low => Self {
                // 2012 reference class (GTX 650 / HD 7750 1 GB VRAM, Core i3-3220, 4 GB RAM).
                max_resident_tiles: 16,
                min_cdlod_level: 1,
                cdlod_base_distance: 1024.0,
                hlod_switch_distance: 4096.0,
                impostor_switch_distance: 5_120.0,
                cosmetic_cull_distance: 10_000.0,
                min_occluder_distance: 16_000.0,
                // `Low` has no aerial haze: its linear haze is opaque at
                // `cosmetic_cull_distance` of view-forward depth, so prop LODs, HLOD proxies and
                // impostors farther than twice that (screen corners out to 60 degrees off-axis)
                // would be drawn only to be overwritten with flat haze colour.
                lod_prop_cull_distance: 20_000.0,
                min_prop_view_angle: 0.003,
                aerial_haze: false,
                octahedral_impostors: true,
                lod_distance_scale: 1.0,
            },
            HardwareTier::Software => Self {
                max_resident_tiles: 9,
                min_cdlod_level: 2,
                cdlod_base_distance: 768.0,
                hlod_switch_distance: 2560.0,
                impostor_switch_distance: 4096.0,
                cosmetic_cull_distance: 8000.0,
                min_occluder_distance: 16_000.0,
                lod_prop_cull_distance: 0.0,
                min_prop_view_angle: 0.004,
                aerial_haze: false,
                octahedral_impostors: false,
                lod_distance_scale: 1.0,
            },
        }
    }

    /// Scale the CDLOD, HLOD and impostor switch distances (and, through
    /// [`Self::lod_distance_scale`], every prop's own LOD hand-overs) by `scale`
    /// (`r_lodDistanceScale`, sanitized by [`sanitize_lod_distance_scale`]).
    ///
    /// Draw / cull distances and the fairness-bound `min_occluder_distance` are untouched, so a
    /// low scale never hides more gameplay geometry than another client's.
    #[must_use]
    pub fn with_lod_distance_scale(mut self, scale: f32) -> Self {
        let scale = sanitize_lod_distance_scale(scale);
        self.cdlod_base_distance *= scale;
        self.hlod_switch_distance *= scale;
        self.impostor_switch_distance *= scale;
        self.lod_distance_scale = sanitize_lod_distance_scale(self.lod_distance_scale * scale);
        self
    }

    /// [`Self::lod_distance_scale`], sanitized (`1.0` when corrupt).
    #[must_use]
    pub fn effective_lod_distance_scale(&self) -> f32 {
        sanitize_lod_distance_scale(self.lod_distance_scale)
    }

    /// Camera `distance` mapped into the unscaled space of a prop's `.egw` `lod_models`
    /// hand-over distances (`distance / lod_distance_scale`).
    #[must_use]
    pub fn prop_lod_distance(&self, distance: f32) -> f32 {
        distance / self.effective_lod_distance_scale()
    }

    /// Enforce server-mandated view distance and fog bounds from `CS_SYSTEMINFO`
    /// (`sv_minViewDist`, `sv_fogDist`).
    ///
    /// - `sv_minViewDist` raises `min_occluder_distance` so no tier can hide gameplay occluders
    ///   closer than the server's fair view floor.
    /// - `sv_fogDist` caps every cosmetic draw distance to the server's opaque fog horizon and
    ///   swaps the aerial haze for the opaque linear one ending there.
    #[must_use]
    pub fn with_server_view_limits(mut self, limits: ServerViewLimits) -> Self {
        if let Some(min_view) = limits.min_view_dist.filter(|d| d.is_finite() && *d > 0.0) {
            self.min_occluder_distance = self.min_occluder_distance.max(min_view);
        }
        if let Some(fog_dist) = limits.fog_dist.filter(|d| d.is_finite() && *d > 0.0) {
            self.cosmetic_cull_distance = self.cosmetic_cull_distance.min(fog_dist);
            self.lod_prop_cull_distance = self.lod_prop_cull_distance.min(fog_dist);
            self.aerial_haze = false;
        }
        self
    }

    /// Conservative worst-case GPU VRAM estimate (MiB) for `max_resident_tiles` terrain tiles at
    /// `min_cdlod_level` (vertex/index buffers + splat/detail overhead), sized to fit inside each
    /// tier's terrain streaming budget and the `<= 1 GB` `Low` VRAM cap.
    #[must_use]
    pub const fn estimated_terrain_vram_mb(&self) -> u32 {
        let shift = if self.min_cdlod_level > MAX_CDLOD_LEVEL {
            MAX_CDLOD_LEVEL
        } else {
            self.min_cdlod_level
        };
        let capped = if shift > 2 { 2 } else { shift };
        let geom_mb = 4u32 >> capped;
        let geom_mb = if geom_mb < 1 { 1 } else { geom_mb };
        let per_tile_mb = geom_mb + 1;
        (self.max_resident_tiles as u32).saturating_mul(per_tile_mb)
    }
}

/// Select the CDLOD level (`0..=MAX_CDLOD_LEVEL`) for a terrain tile at `distance` Quake units
/// from the camera.
#[must_use]
pub fn select_cdlod_level(distance: f32, budget: &EgwRenderBudget) -> u32 {
    let min_lvl = budget.min_cdlod_level.min(MAX_CDLOD_LEVEL);
    if !distance.is_finite() || distance <= budget.cdlod_base_distance {
        return min_lvl;
    }
    let ratio = (distance / budget.cdlod_base_distance.max(1.0)).max(1.0);
    let level = ratio.log2().floor() as u32;
    level.clamp(min_lvl, MAX_CDLOD_LEVEL)
}

/// Model path drawn for mesh `level` of `instance` (`0` = primary, `k` = `lod_models[k - 1]`).
#[must_use]
pub fn instance_level_model_path(instance: &EgwInstance, level: u16) -> &str {
    usize::from(level)
        .checked_sub(1)
        .and_then(|k| instance.lod_models.get(k))
        .map_or(instance.model_path.as_str(), |lod| lod.model_path.as_str())
}

/// Six frustum half-space planes `(normal, dist)` (`normal.dot(p) + dist >= 0` is inside) in Z-up
/// world space for CPU portal/frustum culling fallback when GPU occlusion culling is unavailable.
#[derive(Debug, Clone, Copy)]
pub struct EgwFrustumPlanes {
    pub planes: [(Vec3, f32); 6],
}

impl EgwFrustumPlanes {
    /// Test whether a Z-up sphere `(center, radius)` intersects or lies inside the frustum.
    #[must_use]
    pub fn intersects_sphere(&self, center: Vec3, radius: f32) -> bool {
        for &(normal, dist) in &self.planes {
            if normal.dot(center) + dist < -radius {
                return false;
            }
        }
        true
    }
}

/// GPU-instanced draw batches and HLOD clusters emitted by [`cull_and_batch_instances`].
#[derive(Debug, Clone, Default)]
pub struct EgwVisibleBatches {
    /// Instanced mesh batches keyed by asset path -> list of instance indices.
    pub mesh_batches: BTreeMap<String, Vec<usize>>,
    /// Active HLOD cluster IDs.
    pub hlod_clusters: HashSet<u32>,
    /// Impostor billboard batches keyed by asset path -> list of instance indices.
    pub impostor_batches: BTreeMap<String, Vec<usize>>,
    /// Total culled instances (for diagnostics).
    pub culled_count: usize,
}

/// Cull `.egw` instances using optional frustum planes + visible portal area set (CPU fallback for
/// adapters without GPU occlusion culling) and group visible instances into GPU-instancing batches
/// and HLOD clusters.
///
/// Diagnostics / tooling helper built on [`EgwInstanceLodTable::evaluate`] (which the per-frame
/// system uses directly without allocating); unknown model bounds use
/// [`lod::DEFAULT_PROP_BOUND_RADIUS`].
#[must_use]
pub fn cull_and_batch_instances(
    instances: &[EgwInstance],
    camera_et: Vec3,
    frustum: Option<&EgwFrustumPlanes>,
    visible_portal_areas: Option<&HashSet<i32>>,
    budget: &EgwRenderBudget,
) -> EgwVisibleBatches {
    let table = EgwInstanceLodTable::build(instances, |_| None);
    let mut frame = EgwInstanceLodFrame::default();
    table.evaluate(
        instances,
        camera_et,
        frustum,
        visible_portal_areas,
        budget,
        &mut frame,
    );
    let mut out = EgwVisibleBatches::default();
    for (idx, (inst, choice)) in instances.iter().zip(&frame.choices).enumerate() {
        match *choice {
            InstanceLodChoice::Mesh(level) => {
                out.mesh_batches
                    .entry(instance_level_model_path(inst, level).to_owned())
                    .or_default()
                    .push(idx);
            }
            InstanceLodChoice::HlodCluster(cluster_id) => {
                out.hlod_clusters.insert(cluster_id);
            }
            InstanceLodChoice::Impostor => {
                out.impostor_batches
                    .entry(inst.model_path.clone())
                    .or_default()
                    .push(idx);
            }
            InstanceLodChoice::Culled => out.culled_count += 1,
        }
    }
    out
}

/// Patch entities and their last selected visibility, indexed like `tree.nodes`.
#[derive(Debug)]
struct SpawnedTerrainTile {
    tree: terrain_quadtree::TerrainTileQuadtree,
    patches: Vec<(Entity, bool)>,
}

/// Bevy [`Resource`] managing the active ETGold World (`.egw`) streaming state, CDLOD tile cache,
/// and GPU-occlusion / CPU portal-frustum culling mode.
#[derive(Resource, Debug, Default)]
pub struct EgwWorldRenderState {
    /// Loaded `.egw` manifest, if an ETGold World map is active.
    pub manifest: Option<EgwManifest>,
    /// Active per-tier render budget (including any server-enforced view/fog bounds).
    pub budget: EgwRenderBudget,
    /// Whether GPU occlusion culling is supported and active on the current adapter (falls back to
    /// CPU portal + frustum culling when `false`).
    pub gpu_occlusion_enabled: bool,
    /// Resident terrain tile index -> currently built CDLOD level.
    pub resident_tiles: HashMap<usize, u32>,
    /// Static per-instance culling inputs of the loaded world (built on spawn with real model
    /// bounds, or lazily from the manifest alone).
    pub instance_table: Option<EgwInstanceLodTable>,
    /// Last per-frame instance LOD / HLOD / impostor / visibility choices.
    pub instance_frame: EgwInstanceLodFrame,
    /// Server-enforced visibility and fog distance bounds from `CS_SYSTEMINFO`.
    pub server_view_limits: ServerViewLimits,
    /// Base per-tier budget before applying `server_view_limits`.
    base_budget: EgwRenderBudget,
    /// Last hardware tier synced into `base_budget` (`None` preserves manual test budgets).
    synced_tier: Option<HardwareTier>,
    /// Last visual preset synced into `base_budget` via [`RenderSettings::native_tier_settings`].
    synced_preset: Option<VisualPreset>,
    /// Last `r_lodDistanceScale` synced into `base_budget`.
    synced_lod_scale: Option<f32>,
    /// Shared empty placeholder mesh handle assigned to evicted terrain tiles so VRAM frees
    /// cleanly.
    evicted_tile_mesh: Option<Handle<Mesh>>,
    /// Per-tile mesh styling (UV repeat, tangents, biome tint) preserved across CDLOD rebuilds.
    tile_styles: HashMap<usize, TerrainTileStyle>,
    /// Shared per-tile heightfield data handles avoiding clones during off-thread CDLOD rebuilds.
    tile_data_arcs: Vec<Arc<EgwHeightfieldTileData>>,
    /// Per-tile `ECM1` heightfield cutout masks preserved across CDLOD rebuilds.
    tile_cutouts: HashMap<usize, Arc<EgwHeightfieldCutoutMask>>,
    /// `Arc::as_ptr(&egw) as usize` of the world whose shared terrain splats, cutouts, grass mask,
    /// and spatial tile grid are populated on this resource.
    pub(super) shared_world_key: Option<usize>,
    /// Shared decoded per-tile splat maps reused by [`grass::update_egw_grass_system`] without
    /// re-reading or re-decoding splat images synchronously on the main thread.
    pub(super) tile_splats: HashMap<usize, Arc<image::RgbaImage>>,
    /// Shared decoded world grass mask (`manifest.grass_mask_path`), if present.
    pub(super) grass_mask: Option<Arc<image::RgbaImage>>,
    /// Whether [`Self::grass_mask`] was already resolved for [`Self::shared_world_key`].
    pub(super) grass_mask_loaded: bool,
    /// Lightweight O(1) 2D spatial lookup grid over the active world's heightfield tiles.
    pub(super) world_tile_grid: Option<Arc<terrain_normals::WorldTileGrid>>,
    /// Off-thread CDLOD terrain rebuild queue capped at [`MAX_TERRAIN_COMMITS_PER_FRAME`].
    terrain_rebuild_queue: AsyncTerrainRebuildQueue,
    /// Camera-movement gate preventing redundant terrain streaming scans when stationary.
    streaming_gate: lod::CameraStreamingGate,
    /// Camera-movement gate preventing redundant prop LOD rescans when stationary.
    instance_lod_gate: lod::CameraStreamingGate,
    /// Reusable tile-streaming score scratch buffer (zero per-frame allocations).
    tile_scores_scratch: Vec<(usize, f32, u32)>,
    /// Reusable tile-streaming residency scratch set (zero per-frame allocations).
    tile_keep_scratch: HashSet<usize>,
    /// Reusable tile-streaming delta scratch list (zero per-frame allocations).
    tile_changed_scratch: Vec<(usize, u32)>,
    /// Camera far plane and ground-level haze for the active [`EgwRenderBudget`].
    cached_atmosphere: Option<(EgwRenderBudget, atmosphere::WorldAtmosphere)>,
    /// Static scatter chunk batching diagnostics for the active world.
    pub scatter_stats: EgwScatterStats,
    /// Revision-gated `CS_SYSTEMINFO` parse cache used when `GlobalFogState` is absent.
    systeminfo_limits_cache: EgwServerViewLimitsCache,
    /// Reused visible portal-area set (CPU portal-culling fallback) so the per-frame pass never
    /// allocates.
    portal_scratch: HashSet<i32>,
    /// Camera position impostor billboards were last turned toward (Bevy Y-up).
    impostor_camera: Option<Vec3>,
    /// Whether the world camera's far plane currently holds an `.egw`-derived value.
    camera_far_applied: bool,
    /// `.egw` haze last written into [`crate::render::fog::GlobalFogState::map`].
    applied_haze: Option<crate::render::fog::FogSpec>,
    /// Static sub-tile CDLOD quadtrees for GPU-displaced terrain tiles.
    terrain_quadtrees: Vec<SpawnedTerrainTile>,
    /// Selection scratch shared across all tiles.
    quadtree_active: Vec<bool>,
    /// Camera position (id Tech 3 Z-up) at which terrain quadtree splits were last evaluated.
    quadtree_camera: Option<Vec3>,
    /// [`terrain_quadtree::quadtree_split_scale`] baked into this world's terrain materials at
    /// spawn. Patch selection must keep using it (not the live budget) so CPU splits stay inside
    /// the shader's geomorph band when the quality tier changes mid-map.
    quadtree_split_scale: f32,
}

impl EgwWorldRenderState {
    /// Forget all per-world derived state (new world loaded or world unloaded).
    fn reset_world_state(&mut self) {
        self.resident_tiles.clear();
        self.tile_styles.clear();
        self.tile_data_arcs.clear();
        self.tile_cutouts.clear();
        self.shared_world_key = None;
        self.tile_splats.clear();
        self.grass_mask = None;
        self.grass_mask_loaded = false;
        self.world_tile_grid = None;
        self.terrain_rebuild_queue.clear();
        self.streaming_gate.invalidate();
        self.instance_lod_gate.invalidate();
        self.tile_scores_scratch.clear();
        self.tile_keep_scratch.clear();
        self.tile_changed_scratch.clear();
        self.cached_atmosphere = None;
        self.scatter_stats = EgwScatterStats::default();
        self.instance_table = None;
        self.instance_frame = EgwInstanceLodFrame::default();
        self.impostor_camera = None;
        self.terrain_quadtrees.clear();
        self.quadtree_active.clear();
        self.quadtree_camera = None;
    }

    /// Returns `true` when [`Self::sync_budget_for_settings_tier_and_limits`] would mutate budget
    /// or sync fields (used to avoid triggering `ResMut<EgwWorldRenderState>` on steady frames).
    #[must_use]
    pub(super) fn budget_needs_sync(
        &self,
        render_settings: Option<&RenderSettings>,
        tier: Option<HardwareTier>,
        limits: ServerViewLimits,
    ) -> bool {
        if let Some(tier) = tier {
            let preset = render_settings.map(|s| s.preset);
            let lod_scale = render_settings.map(|s| s.lod_distance_scale);
            self.synced_tier != Some(tier)
                || self.synced_preset != preset
                || self.synced_lod_scale != lod_scale
                || self.server_view_limits != limits
        } else {
            self.server_view_limits != limits
        }
    }

    /// Synchronize [`Self::budget`] from [`RenderSettings::native_tier_settings`] (when `tier` is
    /// present) and active server-enforced [`ServerViewLimits`] (`sv_minViewDist`, `sv_fogDist`).
    pub fn sync_budget_for_settings_tier_and_limits(
        &mut self,
        render_settings: Option<&RenderSettings>,
        tier: Option<HardwareTier>,
        limits: ServerViewLimits,
    ) {
        let preset = render_settings.map(|s| s.preset);
        let lod_scale = render_settings.map(|s| s.lod_distance_scale);
        let prev_budget = self.budget;
        if let Some(tier) = tier {
            let same_tier = self.synced_tier == Some(tier);
            if !same_tier
                || self.synced_preset != preset
                || self.synced_lod_scale != lod_scale
                || self.server_view_limits != limits
            {
                self.synced_tier = Some(tier);
                self.synced_preset = preset;
                self.synced_lod_scale = lod_scale;
                // Spawn may have disabled octahedral impostors for this adapter / tier (none
                // were baked); a preset or LOD-scale re-sync on the same tier must not re-enable
                // them.
                let keep_octahedral = !same_tier || self.base_budget.octahedral_impostors;
                self.base_budget = render_settings.map_or_else(
                    || EgwRenderBudget::for_tier(tier),
                    |settings| settings.native_tier_settings(tier).egw,
                );
                self.base_budget.octahedral_impostors &= keep_octahedral;
                self.server_view_limits = limits;
                self.budget = self.base_budget.with_server_view_limits(limits);
            }
        } else if self.server_view_limits != limits {
            self.server_view_limits = limits;
            if !limits.is_empty() {
                self.budget = self.budget.with_server_view_limits(limits);
            }
        }
        if self.budget != prev_budget {
            self.streaming_gate.invalidate();
            self.instance_lod_gate.invalidate();
        }
    }

    /// Select which terrain tiles should be resident and at what CDLOD level (with hysteresis) for
    /// `camera_et`, writing changes into reusable scratch buffers with zero per-frame allocations.
    fn update_tile_streaming_in_place(&mut self, camera_et: Vec3) {
        self.tile_scores_scratch.clear();
        self.tile_keep_scratch.clear();
        self.tile_changed_scratch.clear();
        let Some(ref manifest) = self.manifest else {
            self.resident_tiles.clear();
            return;
        };

        for (idx, tile) in manifest.tiles.iter().enumerate() {
            // Distance to the tile's bounding box, so residency (nearest first) and the
            // guaranteed hole-free radius the `.egw` haze relies on are exact on a grid.
            let lo = Vec3::new(tile.origin_xy[0], tile.origin_xy[1], tile.min_z);
            let hi = Vec3::new(
                tile.origin_xy[0] + tile.tile_size,
                tile.origin_xy[1] + tile.tile_size,
                tile.max_z,
            );
            let dist = distance_to_aabb(camera_et, lo, hi);
            let prev_lod = self.resident_tiles.get(&idx).copied();
            let lod = select_cdlod_level_with_hysteresis(dist, prev_lod, &self.budget);
            self.tile_scores_scratch.push((idx, dist, lod));
        }

        self.tile_scores_scratch
            .sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        self.tile_scores_scratch
            .truncate(self.budget.max_resident_tiles.max(1));

        for &(idx, _, _) in &self.tile_scores_scratch {
            self.tile_keep_scratch.insert(idx);
        }
        let keep = &self.tile_keep_scratch;
        self.resident_tiles.retain(|idx, _| keep.contains(idx));

        for &(idx, _, lod) in &self.tile_scores_scratch {
            if self.resident_tiles.get(&idx).copied() != Some(lod) {
                self.resident_tiles.insert(idx, lod);
                self.tile_changed_scratch.push((idx, lod));
            }
        }
    }
}

/// Distance from `p` to the axial box spanned by `a` / `b` (`0` inside; `f32::MAX` when
/// non-finite, so corrupt bounds sort last instead of panicking).
fn distance_to_aabb(p: Vec3, a: Vec3, b: Vec3) -> f32 {
    let lo = a.min(b);
    let hi = a.max(b);
    let nearest = Vec3::new(
        p.x.max(lo.x).min(hi.x),
        p.y.max(lo.y).min(hi.y),
        p.z.max(lo.z).min(hi.z),
    );
    let d = p.distance(nearest);
    if d.is_finite() { d } else { f32::MAX }
}

/// Decoded ETGold World render inputs kept with the loaded map: the manifest and every
/// heightfield tile the collision world was built from.
#[derive(Debug)]
pub struct EgwWorldAssets {
    /// Parsed `.egw` manifest.
    pub manifest: EgwManifest,
    /// Heightfield tiles with their shared decoded `EHF1` samples (tiles that failed to decode are
    /// skipped and logged).
    pub tiles: Vec<(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)>,
}

/// Load and validate the optional per-tile `ECM1` cutout mask sidecar for `tile`.
fn load_tile_cutout_mask(
    vfs: &etgold_vfs::Vfs,
    map_name: &str,
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
) -> Option<EgwHeightfieldCutoutMask> {
    match EgwHeightfieldCutoutMask::load_for_tile_from_vfs(vfs, tile)? {
        Ok(mask) => {
            let expected_x = data.width.saturating_sub(1);
            let expected_y = data.height.saturating_sub(1);
            if mask.cells_x() != expected_x || mask.cells_y() != expected_y {
                tracing::warn!(
                    map = %map_name,
                    tile = %tile.height_path,
                    mask_dims = ?(mask.cells_x(), mask.cells_y()),
                    expected = ?(expected_x, expected_y),
                    "ignoring ECM1 cutout mask with mismatched cell dimensions"
                );
                return None;
            }
            (!mask.is_empty()).then_some(mask)
        }
        Err(err) => {
            tracing::warn!(
                map = %map_name,
                tile = %tile.height_path,
                %err,
                "ignoring invalid ECM1 cutout mask"
            );
            None
        }
    }
}

/// Heavy `.egw` render inputs prepared off the main thread inside [`load_egw_world`] (which runs
/// on `AsyncComputeTaskPool` via `bsp_loader::prepare::prepare_map`) and consumed once by
/// [`stock::prepare_egw_stock_assets_system`] and [`spawn_egw_world_system`] so map entry does
/// not stall the main thread.
struct PreparedEgwAssets {
    tile_cutouts: HashMap<usize, Arc<EgwHeightfieldCutoutMask>>,
    tile_splats: HashMap<usize, Arc<image::RgbaImage>>,
    tile_height_data_images: HashMap<usize, Image>,
    world_tile_grid: Arc<terrain_normals::WorldTileGrid>,
    grass_mask: Option<Arc<image::RgbaImage>>,
    decoded_materials: HashMap<String, PreparedTerrainMaterial>,
    prefab_bsps: HashMap<String, Arc<BspMap>>,
    prefab_textures: HashMap<String, Image>,
    surface_table: Option<Arc<EgwSurfaceTable>>,
    skybox_3d: Option<EgwSkybox3d>,
    vista_glb: Option<PreparedVistaGlb>,
    probe_grid: Option<etgold_bsp::EgwProbeGrid>,
    cover_brush_chunks: Option<Vec<props::ChunkedCoverBrushMesh>>,
    cover_brush_skipped: HashSet<usize>,
    baked_impostors: HashMap<String, Option<impostor::BakedImpostorAtlas>>,
    parsed_glb_scenes: HashMap<String, Arc<etgold_models::GlbScene>>,
    prepared_glb_meshes: HashMap<String, Vec<Option<(Mesh, bool)>>>,
    prefetched_q3_models: HashMap<String, Arc<etgold_models::Md3LodSet>>,
    q3_texture_averages: stock::Q3TextureAverageCache,
}

/// Off-thread parsed stock-model & surface inputs handed to
/// [`stock::prepare_egw_stock_assets_system`] right before [`spawn_egw_world_system`].
pub(super) struct PreparedEgwStockPayload {
    pub(super) surface_table: Option<Arc<EgwSurfaceTable>>,
    pub(super) parsed_glb_scenes: HashMap<String, Arc<etgold_models::GlbScene>>,
    pub(super) prepared_glb_meshes: HashMap<String, Vec<Option<(Mesh, bool)>>>,
    pub(super) prefetched_q3_models: HashMap<String, Arc<etgold_models::Md3LodSet>>,
    pub(super) q3_texture_averages: stock::Q3TextureAverageCache,
}

impl PreparedEgwAssets {
    fn take_matching_cover_chunks(
        &mut self,
        stock_assets: Option<&stock::EgwStockAssets>,
        brush_count: usize,
    ) -> Option<Vec<props::ChunkedCoverBrushMesh>> {
        let chunks = self.cover_brush_chunks.take()?;
        let matches = (0..brush_count).all(|idx| {
            let skipped = self.cover_brush_skipped.contains(&idx);
            let stock_textured = stock_assets.is_some_and(|s| s.is_textured_brush(idx));
            skipped == stock_textured
        });
        matches.then_some(chunks)
    }
}

const MAX_PREPARED_EGW_CACHE_ENTRIES: usize = 4;

fn prepared_egw_cache() -> &'static Mutex<HashMap<u64, PreparedEgwAssets>> {
    static CACHE: OnceLock<Mutex<HashMap<u64, PreparedEgwAssets>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn fnv1a_update(hash: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *hash ^= u64::from(b);
        *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

fn egw_manifest_fingerprint(manifest: &EgwManifest, tile_count: usize) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    fnv1a_update(&mut h, manifest.name.as_bytes());
    fnv1a_update(&mut h, &(tile_count as u64).to_le_bytes());
    fnv1a_update(
        &mut h,
        &(manifest.collision_brushes.len() as u64).to_le_bytes(),
    );
    fnv1a_update(&mut h, &(manifest.instances.len() as u64).to_le_bytes());
    for tile in &manifest.tiles {
        fnv1a_update(&mut h, tile.height_path.as_bytes());
        if let Some(splat) = tile.splat_path.as_deref() {
            fnv1a_update(&mut h, splat.as_bytes());
        }
    }
    for mat in &manifest.materials {
        fnv1a_update(&mut h, mat.name.as_bytes());
        fnv1a_update(&mut h, mat.fallback_path.as_bytes());
    }
    for prefab in &manifest.bsp_prefabs {
        fnv1a_update(&mut h, prefab.bsp_path.as_bytes());
    }
    h
}

fn store_prepared_egw_assets(fingerprint: u64, prepared: PreparedEgwAssets) {
    if let Ok(mut guard) = prepared_egw_cache().lock() {
        if guard.len() >= MAX_PREPARED_EGW_CACHE_ENTRIES && !guard.contains_key(&fingerprint) {
            guard.clear();
        }
        guard.insert(fingerprint, prepared);
    }
}

fn take_prepared_egw_assets(fingerprint: u64) -> Option<PreparedEgwAssets> {
    prepared_egw_cache()
        .lock()
        .ok()
        .and_then(|mut guard| guard.remove(&fingerprint))
}

/// Fingerprint identifying a loaded [`EgwWorldAssets`] in the off-thread prepared cache.
pub(in crate::render) fn egw_world_fingerprint(assets: &EgwWorldAssets) -> u64 {
    egw_manifest_fingerprint(&assets.manifest, assets.tiles.len())
}

/// Shares the off-thread parsed `.glb` prop scenes, `.egwsurf` surface table, and `.md3`/`.mdc`
/// models with `bsp_loader::prepare::scenery` without consuming or cloning scene payloads.
#[allow(clippy::type_complexity)]
pub(in crate::render) fn peek_prepared_egw_scenery_inputs(
    fingerprint: u64,
) -> Option<(
    HashMap<String, Arc<etgold_models::GlbScene>>,
    Option<Arc<EgwSurfaceTable>>,
    HashMap<String, Arc<etgold_models::Md3LodSet>>,
)> {
    prepared_egw_cache().lock().ok().and_then(|guard| {
        guard.get(&fingerprint).map(|p| {
            (
                p.parsed_glb_scenes.clone(),
                p.surface_table.as_ref().map(Arc::clone),
                p.prefetched_q3_models.clone(),
            )
        })
    })
}

/// Records off-thread computed Q3 diffuse linear RGB averages onto the staged
/// [`PreparedEgwAssets`] entry so `prepare_egw_stock_assets_system` never re-reads VFS textures.
pub(in crate::render) fn store_prepared_q3_texture_averages(
    fingerprint: u64,
    averages: stock::Q3TextureAverageCache,
) {
    if let Ok(mut guard) = prepared_egw_cache().lock()
        && let Some(prepared) = guard.get_mut(&fingerprint)
    {
        prepared.q3_texture_averages = averages;
    }
}

/// Takes the off-thread parsed stock-model & mesh payload for
/// [`stock::prepare_egw_stock_assets_system`] while retaining the rest of [`PreparedEgwAssets`]
/// (including `surface_table`) for [`spawn_egw_world_system`].
pub(super) fn take_prepared_stock_payload(fingerprint: u64) -> Option<PreparedEgwStockPayload> {
    prepared_egw_cache().lock().ok().and_then(|mut guard| {
        guard
            .get_mut(&fingerprint)
            .map(|p| PreparedEgwStockPayload {
                surface_table: p.surface_table.as_ref().map(Arc::clone),
                parsed_glb_scenes: std::mem::take(&mut p.parsed_glb_scenes),
                prepared_glb_meshes: std::mem::take(&mut p.prepared_glb_meshes),
                prefetched_q3_models: std::mem::take(&mut p.prefetched_q3_models),
                q3_texture_averages: std::mem::take(&mut p.q3_texture_averages),
            })
    })
}

/// Drop any off-thread prepared `.egw` render assets cached by [`load_egw_world`] (called on
/// cancelled map loads).
pub fn clear_prepared_egw_cache() {
    if let Ok(mut guard) = prepared_egw_cache().lock() {
        guard.clear();
    }
}

/// Load `maps/<map_name>.egw` and its heightfield tiles from `vfs`, returning the render inputs
/// and the [`etgold_physics::EgwCollisionWorld`] the Native server steps on the same data.
///
/// Heavy image decoding, `.bsp` prefab parsing, companion loading, and cover-brush chunking run
/// here off the main thread and are staged for [`spawn_egw_world_system`].
///
/// `None` when the map is not an ETGold World or the manifest is invalid; missing / corrupt
/// tiles degrade to flat-less terrain rather than failing the load.
#[must_use]
pub fn load_egw_world(
    vfs: &etgold_vfs::Vfs,
    map_name: &str,
) -> Option<(EgwWorldAssets, etgold_physics::EgwCollisionWorld)> {
    load_egw_world_for_render(
        vfs,
        map_name,
        None,
        Default::default(),
        true,
        &Default::default(),
    )
}

pub(super) fn load_egw_world_for_render(
    vfs: &etgold_vfs::Vfs,
    map_name: &str,
    shaders: Option<&etgold_shader::ShaderLibrary>,
    quality: crate::render::image_quality::TextureQuality,
    want_tangents: bool,
    progress: &super::bsp_loader::MapLoadProgress,
) -> Option<(EgwWorldAssets, etgold_physics::EgwCollisionWorld)> {
    use crate::render::bsp_loader::{load_worker_threads, parallel_map_chunks};

    if !vfs.exists(&format!("maps/{map_name}.egw")) {
        return None;
    }
    let manifest = match EgwManifest::load_from_vfs(vfs, map_name) {
        Ok(manifest) => manifest,
        Err(err) => {
            tracing::warn!(map = %map_name, %err, "invalid ETGold World manifest");
            return None;
        }
    };
    let workers = load_worker_threads();
    progress.set(super::bsp_loader::MapLoadStep::Terrain);

    struct DecodedTile {
        tile: EgwHeightfieldTile,
        data: Arc<EgwHeightfieldTileData>,
        collider: etgold_physics::EgwHeightfieldData,
        cutout_mask: Option<Arc<EgwHeightfieldCutoutMask>>,
        splat: Option<Arc<image::RgbaImage>>,
    }

    let manifest_ref = &manifest;
    let decoded_tiles: Vec<DecodedTile> = parallel_map_chunks(
        manifest.tiles.clone(),
        workers,
        |chunk| {
            let mut local = Vec::with_capacity(chunk.len());
            for tile in chunk {
                let decoded = vfs
                    .read_bytes(&tile.height_path)
                    .map_err(|err| err.to_string())
                    .and_then(|bytes| {
                        EgwHeightfieldTileData::decode_ehf(&bytes).map_err(|e| e.to_string())
                    });
                match decoded {
                    Ok(data) => {
                        let mut entry =
                            etgold_physics::EgwHeightfieldData::new(tile.clone(), data.clone());
                        let cutout_mask =
                            load_tile_cutout_mask(vfs, map_name, &tile, &data).map(|mask| {
                                entry = entry.with_cutout_mask(mask.clone());
                                Arc::new(mask)
                            });
                        let layer_flags = manifest_ref.resolve_tile_layer_surface_flags(&tile);
                        let splat = tile
                            .splat_path
                            .as_deref()
                            .and_then(|splat_path| load_egw_rgba_image(vfs, splat_path))
                            .map(|splat| {
                                if !layer_flags.is_empty() {
                                    let active_layers = if tile.material_layers.is_empty() {
                                        manifest_ref
                                            .materials
                                            .len()
                                            .max(layer_flags.len())
                                            .clamp(1, 4)
                                    } else {
                                        tile.material_layers.len().clamp(1, 4)
                                    };
                                    entry = entry.with_rgba_splat(
                                        splat.width(),
                                        splat.height(),
                                        splat.as_raw(),
                                        active_layers,
                                    );
                                }
                                Arc::new(splat)
                            });
                        local.push(DecodedTile {
                            tile,
                            data: Arc::new(data),
                            collider: entry,
                            cutout_mask,
                            splat,
                        });
                    }
                    Err(err) => {
                        tracing::warn!(map = %map_name, tile = %tile.height_path, %err, "skipping heightfield tile");
                    }
                }
            }
            local
        },
    );

    let mut tiles = Vec::with_capacity(decoded_tiles.len());
    let mut colliders = Vec::with_capacity(decoded_tiles.len());
    let mut tile_cutouts: HashMap<usize, Arc<EgwHeightfieldCutoutMask>> = HashMap::new();
    let mut tile_splats: HashMap<usize, Arc<image::RgbaImage>> = HashMap::new();
    for decoded in decoded_tiles {
        let tile_idx = tiles.len();
        if let Some(mask) = decoded.cutout_mask {
            tile_cutouts.insert(tile_idx, mask);
        }
        if let Some(splat) = decoded.splat {
            tile_splats.insert(tile_idx, splat);
        }
        colliders.push(decoded.collider);
        tiles.push((decoded.tile, decoded.data));
    }
    let mut world = etgold_physics::EgwCollisionWorld::from_manifest(&manifest, colliders);
    let prefab_bsps = parse_unique_bsp_prefabs_off_thread(vfs, map_name, &manifest.bsp_prefabs);
    for prefab in &manifest.bsp_prefabs {
        if let Some(bsp) = prefab_bsps.get(&prefab.bsp_path) {
            let ibsp = etgold_physics::IbspCollisionWorld::from_bsp(bsp, "");
            world.add_bsp_prefab(
                etgold_physics::egw_collision::EgwBspPrefabCollider::from_prefab(prefab, ibsp),
            );
        }
    }
    let prefab_textures = prepare_bsp_prefab_textures_off_thread(vfs, &prefab_bsps);

    progress.set(super::bsp_loader::MapLoadStep::Materials);
    let gpu_terrain_env = std::env::var(terrain_material::EGW_TERRAIN_SHADER_ENV).ok();
    let gpu_terrain = terrain_material::gpu_terrain_enabled(None, gpu_terrain_env.as_deref());
    let materials_started = std::time::Instant::now();
    let decoded_materials = prepare_egw_materials_off_thread(
        vfs,
        shaders,
        &manifest.materials,
        quality,
        gpu_terrain,
    );
    let materials_ms = materials_started.elapsed().as_millis();
    let surface_table = EgwSurfaceTable::load_from_vfs(vfs, map_name)
        .and_then(Result::ok)
        .map(Arc::new);
    let grass_mask = manifest
        .grass_mask_path
        .as_deref()
        .and_then(|p| load_egw_rgba_image(vfs, p))
        .map(Arc::new);
    let world_tile_grid = Arc::new(terrain_normals::WorldTileGrid::build(&tiles));
    let tile_height_data_images = if gpu_terrain {
        let splat_indices: Vec<usize> = (0..tiles.len())
            .filter(|idx| tile_splats.contains_key(idx))
            .collect();
        if splat_indices.len() <= 1 {
            let mut out = HashMap::with_capacity(splat_indices.len());
            for idx in splat_indices {
                let (tile, data) = &tiles[idx];
                out.insert(
                    idx,
                    terrain_quadtree::build_tile_terrain_data_image_indexed(
                        tile,
                        data,
                        &manifest.sun,
                        &tiles,
                        &world_tile_grid,
                        Some(idx),
                    ),
                );
            }
            out
        } else {
            let sun = &manifest.sun;
            let tiles_ref = &tiles;
            let grid_ref = world_tile_grid.as_ref();
            parallel_map_chunks(splat_indices, workers, |chunk| {
                let mut local = Vec::with_capacity(chunk.len());
                for idx in chunk {
                    let (tile, data) = &tiles_ref[idx];
                    let img = terrain_quadtree::build_tile_terrain_data_image_indexed(
                        tile,
                        data,
                        sun,
                        tiles_ref,
                        grid_ref,
                        Some(idx),
                    );
                    local.push((idx, img));
                }
                local
            })
            .into_iter()
            .collect()
        }
    } else {
        HashMap::new()
    };

    // Parse every unique `.glb` prop (primary + LODs) and `.md3`/`.mdc` prop ONCE off-thread and
    // prebuild `.glb` primitive meshes + MikkTSpace tangents in parallel so impostor baking,
    // scenery texture staging, and `prepare_egw_stock_assets_system` never re-read PK3s or run
    // MikkTSpace on the main thread.
    let mut seen_glb: HashSet<&str> = HashSet::new();
    let mut seen_q3_models: HashSet<&str> = HashSet::new();
    let mut glb_paths: Vec<&str> = Vec::new();
    let mut q3_model_paths: Vec<&str> = Vec::new();
    for inst in &manifest.instances {
        let paths = std::iter::once(inst.model_path.as_str())
            .chain(inst.lod_models.iter().map(|lod| lod.model_path.as_str()));
        for path in paths {
            if stock::is_q3_model_path(path) {
                if seen_q3_models.insert(path) {
                    q3_model_paths.push(path);
                }
            } else if seen_glb.insert(path) {
                glb_paths.push(path);
            }
        }
    }

    let parsed_glb_scenes: HashMap<String, Arc<etgold_models::GlbScene>> =
        parallel_map_chunks(glb_paths, workers, |chunk| {
            chunk
                .into_iter()
                .filter_map(|path| Some((path.to_owned(), Arc::new(read_glb_scene(vfs, path)?))))
                .collect()
        })
        .into_iter()
        .collect();

    let prefetched_q3_models: HashMap<String, Arc<etgold_models::Md3LodSet>> =
        parallel_map_chunks(q3_model_paths, workers, |chunk| {
            chunk
                .into_iter()
                .filter_map(|path| {
                    let set = etgold_models::Md3LodSet::load_from_vfs(vfs, path).ok()?;
                    Some((path.to_owned(), Arc::new(set)))
                })
                .collect()
        })
        .into_iter()
        .collect();

    let glb_mesh_inputs: Vec<(String, Arc<etgold_models::GlbScene>)> = parsed_glb_scenes
        .iter()
        .map(|(path, scene)| (path.clone(), Arc::clone(scene)))
        .collect();
    let prepared_glb_meshes: HashMap<String, Vec<Option<(Mesh, bool)>>> =
        parallel_map_chunks(glb_mesh_inputs, workers, |chunk| {
            chunk
                .into_iter()
                .map(|(path, scene)| {
                    let prim_meshes: Vec<Option<(Mesh, bool)>> = scene
                        .primitives
                        .iter()
                        .map(|prim| {
                            let mat = prim.material.and_then(|i| scene.materials.get(i));
                            let q3_name = mat
                                .and_then(|m| m.name.as_deref())
                                .filter(|n| stock::is_q3_material_name(n));
                            if let Some(name) = q3_name
                                && shaders
                                    .and_then(|lib| lib.get(name.trim()))
                                    .is_some_and(etgold_shader::ShaderDef::is_nodraw)
                            {
                                return None;
                            }
                            let with_tangents = if q3_name.is_some() {
                                want_tangents
                            } else {
                                mat.and_then(|m| m.normal_texture)
                                    .and_then(|t| scene.images.get(t.image))
                                    .is_some()
                            };
                            let mesh =
                                crate::render::models::glb_primitive_to_bevy_mesh_with_tangents(
                                    prim,
                                    with_tangents,
                                );
                            Some((mesh, with_tangents))
                        })
                        .collect();
                    (path, prim_meshes)
                })
                .collect()
        })
        .into_iter()
        .collect();

    let impostors_started = std::time::Instant::now();
    let impostor_env = std::env::var(impostor::EGW_OCTAHEDRAL_IMPOSTORS_ENV).ok();
    let baked_impostors = if impostor::octahedral_impostors_enabled(None, impostor_env.as_deref()) {
        let mut seen_imp: HashSet<&str> = HashSet::new();
        let imp_paths: Vec<&str> = manifest
            .instances
            .iter()
            .filter(|inst| {
                !inst.gameplay_occluder
                    && inst.hlod_cluster.is_none()
                    && !stock::is_q3_model_path(&inst.model_path)
            })
            .map(|inst| inst.model_path.as_str())
            .filter(|p| seen_imp.insert(*p))
            .collect();
        if imp_paths.is_empty() {
            HashMap::new()
        } else {
            let parsed_ref = &parsed_glb_scenes;
            parallel_map_chunks(imp_paths, workers, |chunk| {
                let mut local: Vec<(String, Option<impostor::BakedImpostorAtlas>)> = Vec::new();
                for path in chunk {
                    let Some(scene) = parsed_ref.get(path) else {
                        continue;
                    };
                    let has_q3_mat = scene
                        .materials
                        .iter()
                        .any(|m| m.name.as_deref().is_some_and(stock::is_q3_material_name));
                    if has_q3_mat && shaders.is_none() {
                        // Callers without shaders defer Q3 cutouts to world spawn.
                        continue;
                    }
                    let info = props::EgwPropModelInfo::from_scene(scene);
                    let atlas = impostor::bake_hemi_octahedral_atlas_from_vfs(
                        scene,
                        info.as_ref(),
                        impostor::IMPOSTOR_ATLAS_GRID,
                        impostor::IMPOSTOR_CELL_PIXELS,
                        shaders.map(|lib| (vfs, lib)),
                    );
                    local.push((path.to_owned(), atlas));
                }
                local
            })
            .into_iter()
            .collect()
        }
    } else {
        HashMap::new()
    };
    let impostors_ms = impostors_started.elapsed().as_millis();
    let skybox_3d = match EgwSkybox3d::load_from_vfs(vfs, map_name) {
        Some(Ok(sky)) => Some(sky),
        Some(Err(err)) => {
            tracing::warn!(
                map = %map_name,
                %err,
                "invalid .egwsky scaled 3D skybox companion; skipping"
            );
            None
        }
        None => None,
    };
    let vista_glb = skybox_3d
        .as_ref()
        .map(|sky| sky.model_path.trim())
        .filter(|path| !path.is_empty())
        .and_then(|path| prepare_vista_glb_off_thread(vfs, path));
    let probe_grid = probes::load_egw_probe_grid(vfs, &manifest, map_name);
    let mut cover_brush_skipped: HashSet<usize> = HashSet::new();
    if let Some(table) = surface_table.as_deref() {
        for face in table.faces_for(&manifest) {
            let idx = face.brush as usize;
            if idx < manifest.collision_brushes.len() {
                cover_brush_skipped.insert(idx);
            }
        }
    }
    let cover_brush_chunks = Some(props::build_chunked_cover_brush_meshes_filtered(
        &manifest.collision_brushes,
        props::DEFAULT_COVER_BRUSH_CHUNK_SIZE,
        |idx| cover_brush_skipped.contains(&idx),
    ));

    let fingerprint = egw_manifest_fingerprint(&manifest, tiles.len());
    store_prepared_egw_assets(
        fingerprint,
        PreparedEgwAssets {
            tile_cutouts,
            tile_splats,
            tile_height_data_images,
            world_tile_grid,
            grass_mask,
            decoded_materials,
            prefab_bsps,
            prefab_textures,
            surface_table,
            skybox_3d,
            vista_glb,
            probe_grid,
            cover_brush_chunks,
            cover_brush_skipped,
            baked_impostors,
            parsed_glb_scenes,
            prepared_glb_meshes,
            prefetched_q3_models,
            q3_texture_averages: HashMap::new(),
        },
    );

    tracing::info!(
        map = %map_name,
        materials_ms,
        impostors_ms,
        tiles = tiles.len(),
        brushes = manifest.collision_brushes.len(),
        prefabs = world.bsp_prefab_count(),
        instances = manifest.instances.len(),
        "loaded ETGold World"
    );
    Some((EgwWorldAssets { manifest, tiles }, world))
}

/// Marker on entities spawned for the loaded ETGold World (terrain, brushes, props).
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwWorldEntity;

/// Marker on a spawned embedded IBSP interior prefab root inside an `.egw` world.
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwBspPrefabEntity {
    /// Index into [`EgwManifest::bsp_prefabs`].
    pub prefab_index: usize,
    /// Portal area ID assigned to this interior (`-1` if unassigned).
    pub portal_area: i32,
}

/// Identifies a spawned `.egw` terrain tile entity so [`update_egw_world_streaming_system`] can
/// dynamically rebuild its CDLOD mesh and evict/restore residency as the camera moves.
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwTerrainTileEntity {
    /// Index into [`EgwManifest::tiles`] / [`EgwWorldAssets::tiles`].
    pub tile_index: usize,
    /// CDLOD level currently uploaded (`u32::MAX` when evicted from GPU memory).
    pub current_lod: u32,
}

/// Identifies a spawned `.egw` static prop root so [`update_egw_world_instance_lod_system`] can
/// swap LOD mesh parts, promote to HLOD clusters, toggle impostor billboards, and cull per frame.
#[derive(Component, Debug, Clone)]
pub struct EgwInstanceEntity {
    /// Index into [`EgwManifest::instances`].
    pub instance_index: usize,
    /// Currently applied representation (`None` before first evaluation).
    pub active: Option<InstanceLodChoice>,
    /// Child group entity per mesh level (`0` = primary model, `k` = `lod_models[k - 1]`);
    /// levels whose model failed to load reuse the next finer level's group.
    pub lod_levels: Vec<Entity>,
    /// Child billboard quad entity shown when switched to [`InstanceLodChoice::Impostor`].
    pub impostor_entity: Option<Entity>,
    /// World yaw (radians, Bevy Y-up) the impostor last faced (`NaN` before the first turn).
    pub impostor_yaw: f32,
    /// When `true`, Bevy's native [`bevy::camera::visibility::VisibilityRange`] dithers between
    /// `lod_levels` on the GPU so [`update_egw_world_instance_lod_system`] keeps all mesh LOD
    /// groups inherited while in [`InstanceLodChoice::Mesh`] instead of hard-swapping them.
    /// Set for every spawned prop that has at least one loadable LOD model.
    pub dithered_lods: bool,
    /// When `true`, this instance's far impostor is rendered by a shared spatially chunked
    /// [`EgwImpostorChunkEntity`] rather than a per-instance child quad.
    pub chunked_impostor: bool,
    /// When `true`, single-LOD single-part mesh geometry is attached directly on this root entity
    /// with zero [`EgwLodMeshPart`] child entities.
    pub flat_root_mesh: bool,
}

impl EgwInstanceEntity {
    /// Instance root for manifest instance `instance_index` with its per-level mesh groups.
    #[must_use]
    pub const fn new(
        instance_index: usize,
        lod_levels: Vec<Entity>,
        impostor_entity: Option<Entity>,
    ) -> Self {
        Self {
            instance_index,
            active: None,
            lod_levels,
            impostor_entity,
            impostor_yaw: f32::NAN,
            dithered_lods: false,
            chunked_impostor: false,
            flat_root_mesh: false,
        }
    }

    /// Mesh group shown for `level` (falls back to the primary group).
    #[must_use]
    pub fn level_entity(&self, level: u16) -> Option<Entity> {
        self.lod_levels
            .get(usize::from(level))
            .or_else(|| self.lod_levels.first())
            .copied()
    }
}

/// Marker on an `.egw` prop LOD child group entity controlled by
/// [`update_egw_world_instance_lod_system`].
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwLodMeshPart;

/// Identifies a spawned `.egw` HLOD cluster proxy entity covering all instances tagged with
/// `cluster_id`, toggled visible by [`update_egw_world_instance_lod_system`].
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwHlodClusterEntity {
    /// HLOD cluster identifier matching [`EgwInstance::hlod_cluster`].
    pub cluster_id: u32,
}

/// Marker on an `.egw` impostor billboard quad child entity.
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwImpostorQuad;

/// Marker on a spatially chunked `.egw` hemi-octahedral impostor batch entity.
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwImpostorChunkEntity;
