//! ETGold World (`.egw`) large-map renderer: streamed CDLOD / geoclipmap terrain mesh generation,
//! instanced glTF prop LOD & HLOD cluster batching, and GPU-occlusion / CPU portal+frustum
//! visibility culling (issue #52, plan §5 & §6.2).
//!
//! Converts native id Tech 3 **Z-up `f32`** coordinates into Bevy **Y-up** strictly at the render
//! boundary via [`crate::render::coords`].

use std::collections::{BTreeMap, HashMap, HashSet};

use bevy::asset::RenderAssetUsages;
use bevy::camera::primitives::Frustum;
use bevy::image::{ImageAddressMode, ImageSampler, ImageSamplerDescriptor};
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_bsp::{
    BspMap, DEFAULT_PATCH_SUBDIVISIONS, EgwHeightfieldTile, EgwHeightfieldTileData, EgwInstance,
    EgwManifest, EgwMaterialRef, EgwSunLight, FaceType, tessellate_patch,
};
use etgold_net::ConnectionState;
use etgold_net::systeminfo::{ServerViewLimits, parse_systeminfo_view_limits};

use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::bsp_loader::{decode_rgba, decode_rgba_from_vfs};
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_normal, et_to_bevy_pos};
use crate::render::image_quality::build_texture_image_from_raw;
use crate::render::lighting::{
    MapEntity, MapSunLight, sun_render_layers, sun_transform_from_zup_dir,
};
use crate::render::models::ensure_valid_mesh_tangents;
use crate::render::presets::{RenderSettings, VisualPreset};

/// Maximum CDLOD subdivision steps (stride `1 << level`: `1, 2, 4, 8, 16`).
pub const MAX_CDLOD_LEVEL: u32 = 4;
/// Default terrain edge skirt drop (Quake units) added along tile borders to hide T-junction
/// cracks between adjacent tiles at different CDLOD levels.
pub const DEFAULT_TERRAIN_SKIRT_DEPTH: f32 = 32.0;

/// Per-tier CDLOD and instance LOD configuration (plan §6.2).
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
    /// Server-enforced minimum view distance for `gameplay_occluder` geometry (fairness rule §6.2:
    /// low settings never reveal more than high settings).
    pub min_occluder_distance: f32,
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
        }
    }
}

impl EgwRenderBudget {
    /// Per-tier ETGold World render budget calibrated for 2012 `Low` through modern `High`
    /// hardware (plan §6.1–§6.2, #54).
    ///
    /// Fairness rule §6.2: `min_occluder_distance` is identical across every tier so low settings
    /// never reveal more than high settings.
    #[must_use]
    pub const fn for_tier(tier: HardwareTier) -> Self {
        match tier {
            HardwareTier::High => Self {
                max_resident_tiles: 64,
                min_cdlod_level: 0,
                cdlod_base_distance: 2560.0,
                hlod_switch_distance: 10_240.0,
                impostor_switch_distance: 18_000.0,
                cosmetic_cull_distance: 28_000.0,
                min_occluder_distance: 16_000.0,
            },
            HardwareTier::Mid => Self {
                max_resident_tiles: 32,
                min_cdlod_level: 0,
                cdlod_base_distance: 2048.0,
                hlod_switch_distance: 8192.0,
                impostor_switch_distance: 14_000.0,
                cosmetic_cull_distance: 20_000.0,
                min_occluder_distance: 16_000.0,
            },
            HardwareTier::Low => Self {
                // 2012 reference class (GTX 650 / HD 7750 1 GB VRAM, Core i3-3220, 4 GB RAM).
                max_resident_tiles: 16,
                min_cdlod_level: 1,
                cdlod_base_distance: 1024.0,
                hlod_switch_distance: 4096.0,
                impostor_switch_distance: 6144.0,
                cosmetic_cull_distance: 10_000.0,
                min_occluder_distance: 16_000.0,
            },
            HardwareTier::Software => Self {
                max_resident_tiles: 9,
                min_cdlod_level: 2,
                cdlod_base_distance: 768.0,
                hlod_switch_distance: 2560.0,
                impostor_switch_distance: 4096.0,
                cosmetic_cull_distance: 8000.0,
                min_occluder_distance: 16_000.0,
            },
        }
    }

    /// Enforce server-mandated view distance and fog bounds from `CS_SYSTEMINFO`
    /// (`sv_minViewDist`, `sv_fogDist`; fairness rule §6.2, #54).
    ///
    /// - `sv_minViewDist` raises `min_occluder_distance` so no tier can hide gameplay occluders
    ///   closer than the server's fair view floor.
    /// - `sv_fogDist` caps cosmetic draw distance to the server's opaque fog horizon.
    #[must_use]
    pub fn with_server_view_limits(mut self, limits: ServerViewLimits) -> Self {
        if let Some(min_view) = limits.min_view_dist.filter(|d| d.is_finite() && *d > 0.0) {
            self.min_occluder_distance = self.min_occluder_distance.max(min_view);
        }
        if let Some(fog_dist) = limits.fog_dist.filter(|d| d.is_finite() && *d > 0.0) {
            self.cosmetic_cull_distance = self.cosmetic_cull_distance.min(fog_dist);
        }
        self
    }

    /// Conservative worst-case GPU VRAM estimate (MiB) for `max_resident_tiles` terrain tiles at
    /// `min_cdlod_level` (vertex/index buffers + splat/detail overhead), sized to fit inside each
    /// tier's terrain streaming budget and the `<= 1 GB` `Low` VRAM cap (#54).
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

/// Build a Bevy Y-up triangle [`Mesh`] for an `EHF1` terrain tile at `cdlod_level` (`0..=4`),
/// including downward border skirts (`skirt_depth`) to prevent cracks across LOD seams.
#[must_use]
pub fn build_terrain_tile_mesh(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    cdlod_level: u32,
    skirt_depth: f32,
) -> Mesh {
    let stride = (1u32 << cdlod_level.min(MAX_CDLOD_LEVEL)).max(1);
    let w = data.width.max(2);
    let h = data.height.max(2);

    let cols = grid_indices(w, stride);
    let rows = grid_indices(h, stride);
    let nx = cols.len();
    let ny = rows.len();

    let mut positions: Vec<[f32; 3]> = Vec::with_capacity(nx * ny + 2 * (nx + ny));
    let mut normals: Vec<[f32; 3]> = Vec::with_capacity(nx * ny + 2 * (nx + ny));
    let mut uvs: Vec<[f32; 2]> = Vec::with_capacity(nx * ny + 2 * (nx + ny));
    let mut indices: Vec<u32> = Vec::with_capacity((nx - 1) * (ny - 1) * 6 + 2 * (nx + ny) * 6);

    for &iy in &rows {
        let v = iy as f32 / (h - 1) as f32;
        let wy = tile.origin_xy[1] + v * tile.tile_size;
        for &ix in &cols {
            let u = ix as f32 / (w - 1) as f32;
            let wx = tile.origin_xy[0] + u * tile.tile_size;
            let wz = data.sample_height_at_uv(u, v);
            let et_pos = Vec3::new(wx, wy, wz);
            let et_norm = data.sample_normal_at_uv(u, v, tile.tile_size);
            positions.push(et_to_bevy_pos(et_pos).to_array());
            normals.push(et_to_bevy_normal(et_norm).to_array());
            uvs.push([u, v]);
        }
    }

    for r in 0..(ny - 1) {
        for c in 0..(nx - 1) {
            let i00 = (r * nx + c) as u32;
            let i10 = i00 + 1;
            let i01 = ((r + 1) * nx + c) as u32;
            let i11 = i01 + 1;
            // Counter-clockwise seen from above (+Y in Bevy), so the ground faces up.
            indices.extend_from_slice(&[i00, i10, i01, i10, i11, i01]);
        }
    }

    // Add border skirt strips so adjacent tiles with coarser/finer CDLOD levels never show cracks.
    if skirt_depth > 0.0 {
        let drop = Vec3::new(0.0, -skirt_depth, 0.0);
        let add_skirt = |edge: &[u32],
                         positions: &mut Vec<[f32; 3]>,
                         normals: &mut Vec<[f32; 3]>,
                         uvs: &mut Vec<[f32; 2]>,
                         indices: &mut Vec<u32>| {
            let base = positions.len() as u32;
            for &src in edge {
                let s = src as usize;
                let p = Vec3::from_array(positions[s]) + drop;
                positions.push(p.to_array());
                normals.push(normals[s]);
                uvs.push(uvs[s]);
            }
            for k in 0..(edge.len() - 1) {
                let top0 = edge[k];
                let top1 = edge[k + 1];
                let bot0 = base + k as u32;
                let bot1 = base + (k + 1) as u32;
                indices.extend_from_slice(&[top0, bot0, top1, top1, bot0, bot1]);
            }
        };

        let bottom: Vec<u32> = (0..nx).map(|c| c as u32).collect();
        let top: Vec<u32> = (0..nx).map(|c| ((ny - 1) * nx + c) as u32).collect();
        let left: Vec<u32> = (0..ny).map(|r| (r * nx) as u32).collect();
        let right: Vec<u32> = (0..ny).map(|r| (r * nx + (nx - 1)) as u32).collect();
        for edge in [&bottom, &top, &left, &right] {
            add_skirt(edge, &mut positions, &mut normals, &mut uvs, &mut indices);
        }
    }

    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_indices(Indices::U32(indices));
    mesh
}

fn grid_indices(dim: u32, stride: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let mut i = 0u32;
    while i < dim - 1 {
        out.push(i);
        i = i.saturating_add(stride);
    }
    out.push(dim - 1);
    out
}

/// Selected representation for a static glTF prop [`EgwInstance`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstanceRepresentation {
    /// Render full or LOD mesh asset path (batched by GPU instancing).
    Mesh(String),
    /// Promote into shared HLOD cluster mesh `cluster_id`.
    HlodCluster(u32),
    /// Render as a far impostor billboard.
    Impostor(String),
    /// Culled beyond view distance.
    Culled,
}

/// Select the representation for `instance` at `distance` Quake units from the camera, honoring the
/// §6.2 fairness rule (occluder-tagged instances never cull closer than
/// `budget.min_occluder_distance`).
#[must_use]
pub fn select_instance_representation(
    instance: &EgwInstance,
    distance: f32,
    budget: &EgwRenderBudget,
) -> InstanceRepresentation {
    let max_dist = if instance.gameplay_occluder {
        budget
            .cosmetic_cull_distance
            .max(budget.min_occluder_distance)
    } else {
        budget.cosmetic_cull_distance
    };
    if !distance.is_finite() || distance > max_dist {
        return InstanceRepresentation::Culled;
    }
    if let Some(cluster) = instance.hlod_cluster
        && distance >= budget.hlod_switch_distance
    {
        return InstanceRepresentation::HlodCluster(cluster);
    }
    if !instance.gameplay_occluder && distance >= budget.impostor_switch_distance {
        return InstanceRepresentation::Impostor(instance.model_path.clone());
    }
    for lod in &instance.lod_models {
        if distance <= lod.max_distance {
            return InstanceRepresentation::Mesh(lod.model_path.clone());
        }
    }
    InstanceRepresentation::Mesh(instance.model_path.clone())
}

/// Six frustum half-space planes `(normal, dist)` (`normal.dot(p) + dist >= 0` is inside) in Z-up
/// world space for CPU portal/frustum culling fallback when GPU occlusion culling is unavailable.
#[derive(Debug, Clone, Copy)]
pub struct EgwFrustumPlanes {
    pub planes: [(Vec3, f32); 6],
}

impl EgwFrustumPlanes {
    /// Convert a Bevy Y-up camera [`Frustum`] into normalized id Tech 3 Z-up half-space planes.
    ///
    /// Returns `None` if any half-space is degenerate or non-finite (e.g. an uninitialized
    /// frustum before camera update systems have populated it).
    #[must_use]
    pub fn from_bevy_frustum(frustum: &Frustum) -> Option<Self> {
        let mut planes = [(Vec3::ZERO, 0.0); 6];
        for (slot, half_space) in planes.iter_mut().zip(frustum.half_spaces.iter()) {
            let nd = half_space.normal_d();
            let n_bevy = Vec3::new(nd.x, nd.y, nd.z);
            let len = n_bevy.length();
            if !len.is_finite() || len <= 1e-6 || !nd.w.is_finite() {
                return None;
            }
            // Orthogonal basis change `bevy_to_et_pos` preserves unit length and inner products.
            let n_et = bevy_to_et_pos(n_bevy / len);
            *slot = (n_et, nd.w / len);
        }
        Some(Self { planes })
    }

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
#[must_use]
pub fn cull_and_batch_instances(
    instances: &[EgwInstance],
    camera_et: Vec3,
    frustum: Option<&EgwFrustumPlanes>,
    visible_portal_areas: Option<&HashSet<i32>>,
    budget: &EgwRenderBudget,
) -> EgwVisibleBatches {
    let mut out = EgwVisibleBatches::default();

    for (idx, inst) in instances.iter().enumerate() {
        if let Some(areas) = visible_portal_areas
            && inst.portal_area >= 0
            && !areas.contains(&inst.portal_area)
        {
            out.culled_count += 1;
            continue;
        }
        let origin = Vec3::from_array(inst.origin);
        let bound_radius = 128.0 * inst.scale.max(0.1);
        if let Some(f) = frustum
            && !f.intersects_sphere(origin, bound_radius)
        {
            out.culled_count += 1;
            continue;
        }

        let distance = camera_et.distance(origin);
        match select_instance_representation(inst, distance, budget) {
            InstanceRepresentation::Mesh(path) => {
                out.mesh_batches.entry(path).or_default().push(idx);
            }
            InstanceRepresentation::HlodCluster(cluster_id) => {
                out.hlod_clusters.insert(cluster_id);
            }
            InstanceRepresentation::Impostor(path) => {
                out.impostor_batches.entry(path).or_default().push(idx);
            }
            InstanceRepresentation::Culled => {
                out.culled_count += 1;
            }
        }
    }

    out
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
    /// Last computed per-frame visibility, LOD, HLOD cluster, and impostor batches (#52).
    pub last_batches: EgwVisibleBatches,
    /// Server-enforced visibility and fog distance bounds from `CS_SYSTEMINFO` (#54).
    pub server_view_limits: ServerViewLimits,
    /// Base per-tier budget before applying `server_view_limits`.
    base_budget: EgwRenderBudget,
    /// Last hardware tier synced into `base_budget` (`None` preserves manual test budgets).
    synced_tier: Option<HardwareTier>,
    /// Last visual preset synced into `base_budget` via [`RenderSettings::native_tier_settings`].
    synced_preset: Option<VisualPreset>,
    /// Shared empty placeholder mesh handle assigned to evicted terrain tiles so VRAM frees
    /// cleanly.
    evicted_tile_mesh: Option<Handle<Mesh>>,
    /// Per-tile UV repeat factor preserved across CDLOD mesh rebuilds (`1.0` for full-tile splat
    /// textures, tiled repeat for repeating material/detail textures).
    tile_uv_repeats: HashMap<usize, f32>,
    /// Tile indices whose bound material carries a normal map and therefore requires tangents.
    tile_has_normals: HashSet<usize>,
}

impl EgwWorldRenderState {
    /// Synchronize [`Self::budget`] from the detected [`HardwareTier`] (when present) and active
    /// server-enforced [`ServerViewLimits`] (`sv_minViewDist`, `sv_fogDist`, #54).
    pub fn sync_budget_for_tier_and_limits(
        &mut self,
        tier: Option<HardwareTier>,
        limits: ServerViewLimits,
    ) {
        self.sync_budget_for_settings_tier_and_limits(None, tier, limits);
    }

    /// Synchronize [`Self::budget`] from [`RenderSettings::native_tier_settings`] (when `tier` is
    /// present) and active server-enforced [`ServerViewLimits`] (`sv_minViewDist`, `sv_fogDist`,
    /// #54).
    pub fn sync_budget_for_settings_tier_and_limits(
        &mut self,
        render_settings: Option<&RenderSettings>,
        tier: Option<HardwareTier>,
        limits: ServerViewLimits,
    ) {
        let preset = render_settings.map(|s| s.preset);
        if let Some(tier) = tier {
            if self.synced_tier != Some(tier)
                || self.synced_preset != preset
                || self.server_view_limits != limits
            {
                self.synced_tier = Some(tier);
                self.synced_preset = preset;
                self.base_budget = render_settings.map_or_else(
                    || EgwRenderBudget::for_tier(tier),
                    |settings| settings.native_tier_settings(tier).egw,
                );
                self.server_view_limits = limits;
                self.budget = self.base_budget.with_server_view_limits(limits);
            }
        } else if self.server_view_limits != limits {
            self.server_view_limits = limits;
            if !limits.is_empty() {
                self.budget = self.budget.with_server_view_limits(limits);
            }
        }
    }

    /// Select which terrain tiles should be resident and at what CDLOD level for `camera_et`,
    /// evicting farthest tiles to stay within `budget.max_resident_tiles`.
    pub fn update_tile_streaming(&mut self, camera_et: Vec3) -> Vec<(usize, u32)> {
        let Some(ref manifest) = self.manifest else {
            self.resident_tiles.clear();
            return Vec::new();
        };

        let mut scored: Vec<(usize, f32, u32)> = manifest
            .tiles
            .iter()
            .enumerate()
            .map(|(idx, tile)| {
                let cx = tile.origin_xy[0] + tile.tile_size * 0.5;
                let cy = tile.origin_xy[1] + tile.tile_size * 0.5;
                let cz = (tile.min_z + tile.max_z) * 0.5;
                let dist =
                    (camera_et.distance(Vec3::new(cx, cy, cz)) - tile.tile_size * 0.5).max(0.0);
                let lod = select_cdlod_level(dist, &self.budget);
                (idx, dist, lod)
            })
            .collect();

        scored.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        scored.truncate(self.budget.max_resident_tiles.max(1));

        let mut changed = Vec::new();
        let keep: HashSet<usize> = scored.iter().map(|&(idx, _, _)| idx).collect();
        self.resident_tiles.retain(|idx, _| keep.contains(idx));

        for (idx, _, lod) in scored {
            if self.resident_tiles.get(&idx).copied() != Some(lod) {
                self.resident_tiles.insert(idx, lod);
                changed.push((idx, lod));
            }
        }
        changed
    }
}

/// Decoded ETGold World render inputs kept with the loaded map (#58): the manifest and every
/// heightfield tile the collision world was built from.
#[derive(Debug)]
pub struct EgwWorldAssets {
    /// Parsed `.egw` manifest.
    pub manifest: EgwManifest,
    /// Heightfield tiles with their decoded `EHF1` samples (tiles that failed to decode are
    /// skipped and logged).
    pub tiles: Vec<(EgwHeightfieldTile, EgwHeightfieldTileData)>,
}

/// Load `maps/<map_name>.egw` and its heightfield tiles from `vfs`, returning the render inputs
/// and the [`etgold_physics::EgwCollisionWorld`] the Native server steps on the same data.
///
/// `None` when the map is not an ETGold World or the manifest is invalid; missing / corrupt
/// tiles degrade to flat-less terrain rather than failing the load.
#[must_use]
pub fn load_egw_world(
    vfs: &etgold_vfs::Vfs,
    map_name: &str,
) -> Option<(EgwWorldAssets, etgold_physics::EgwCollisionWorld)> {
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
    let mut tiles = Vec::with_capacity(manifest.tiles.len());
    let mut colliders = Vec::with_capacity(manifest.tiles.len());
    for tile in &manifest.tiles {
        let decoded = vfs
            .read_bytes(&tile.height_path)
            .map_err(|err| err.to_string())
            .and_then(|bytes| {
                EgwHeightfieldTileData::decode_ehf(&bytes).map_err(|e| e.to_string())
            });
        match decoded {
            Ok(data) => {
                colliders.push(etgold_physics::EgwHeightfieldData::new(
                    tile.clone(),
                    data.clone(),
                ));
                tiles.push((tile.clone(), data));
            }
            Err(err) => {
                tracing::warn!(map = %map_name, tile = %tile.height_path, %err, "skipping heightfield tile");
            }
        }
    }
    let mut world = etgold_physics::EgwCollisionWorld::from_manifest(&manifest, colliders);
    for prefab in &manifest.bsp_prefabs {
        match vfs.read_bytes(&prefab.bsp_path) {
            Ok(bytes) => match BspMap::parse(&bytes) {
                Ok(bsp) => {
                    let ibsp = etgold_physics::IbspCollisionWorld::from_bsp(&bsp, "");
                    world.add_bsp_prefab(
                        etgold_physics::egw_collision::EgwBspPrefabCollider::from_prefab(
                            prefab, ibsp,
                        ),
                    );
                }
                Err(err) => {
                    tracing::warn!(
                        map = %map_name,
                        path = %prefab.bsp_path,
                        %err,
                        "failed to parse egw bsp prefab collision"
                    );
                }
            },
            Err(err) => {
                tracing::debug!(
                    map = %map_name,
                    path = %prefab.bsp_path,
                    %err,
                    "skipping missing egw bsp prefab collision"
                );
            }
        }
    }
    tracing::info!(
        map = %map_name,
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

/// Marker on a spawned embedded IBSP interior prefab root inside an `.egw` world (#52).
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwBspPrefabEntity {
    /// Index into [`EgwManifest::bsp_prefabs`].
    pub prefab_index: usize,
    /// Portal area ID assigned to this interior (`-1` if unassigned).
    pub portal_area: i32,
}

/// Identifies a spawned `.egw` terrain tile entity so [`update_egw_world_streaming_system`] can
/// dynamically rebuild its CDLOD mesh and evict/restore residency as the camera moves (#52).
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwTerrainTileEntity {
    /// Index into [`EgwManifest::tiles`] / [`EgwWorldAssets::tiles`].
    pub tile_index: usize,
    /// CDLOD level currently uploaded (`u32::MAX` when evicted from GPU memory).
    pub current_lod: u32,
}

/// Identifies a spawned `.egw` static prop root so [`update_egw_world_instance_lod_system`] can
/// swap LOD mesh parts, promote to HLOD clusters, toggle impostor billboards, and cull per frame
/// (#52).
#[derive(Component, Debug, Clone)]
pub struct EgwInstanceEntity {
    /// Index into [`EgwManifest::instances`].
    pub instance_index: usize,
    /// Currently active representation (`None` before first evaluation).
    pub active_repr: Option<InstanceRepresentation>,
    /// Child group entities keyed by model path for zero-allocation LOD switching.
    pub lod_roots: HashMap<String, Entity>,
    /// Child billboard quad entity shown when switched to [`InstanceRepresentation::Impostor`].
    pub impostor_entity: Option<Entity>,
}

/// Marker on an `.egw` prop LOD child group entity controlled by
/// [`update_egw_world_instance_lod_system`] (#52).
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwLodMeshPart;

/// Identifies a spawned `.egw` HLOD cluster proxy entity covering all instances tagged with
/// `cluster_id`, toggled visible by [`update_egw_world_instance_lod_system`] (#52).
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwHlodClusterEntity {
    /// HLOD cluster identifier matching [`EgwInstance::hlod_cluster`].
    pub cluster_id: u32,
}

/// Marker on an `.egw` impostor billboard quad child entity (#52).
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwImpostorQuad;

/// Build a UV-tiled, slope-tinted Bevy Y-up terrain tile [`Mesh`] at `cdlod_level` (`0..=4`).
#[must_use]
fn build_styled_terrain_tile_mesh(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    cdlod_level: u32,
    uv_repeat: f32,
    generate_tangents: bool,
) -> Mesh {
    let mut mesh = build_terrain_tile_mesh(tile, data, cdlod_level, DEFAULT_TERRAIN_SKIRT_DEPTH);
    if (uv_repeat - 1.0).abs() > 1e-4
        && let Some(bevy::mesh::VertexAttributeValues::Float32x2(uvs)) =
            mesh.attribute_mut(Mesh::ATTRIBUTE_UV_0)
    {
        for uv in uvs.iter_mut() {
            uv[0] *= uv_repeat;
            uv[1] *= uv_repeat;
        }
    }
    let colors = terrain_vertex_colors(&mesh);
    if !colors.is_empty() {
        mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    }
    if generate_tangents {
        ensure_valid_mesh_tangents(&mut mesh);
    }
    mesh
}

/// Build a minimal empty triangle mesh assigned to evicted terrain tiles so GPU vertex/index
/// buffers are freed immediately (#52, #54).
#[must_use]
fn empty_placeholder_mesh() -> Mesh {
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, Vec::<[f32; 3]>::new());
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, Vec::<[f32; 3]>::new());
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, Vec::<[f32; 2]>::new());
    mesh.insert_indices(Indices::U32(Vec::new()));
    mesh
}

/// Build an upright billboard impostor quad (`width × height` Quake units, bottom-anchored at
/// `y = 0`, facing `+Z` in Bevy Y-up space) for distant props (#52, #54).
#[must_use]
pub fn build_impostor_quad_mesh(width: f32, height: f32) -> Mesh {
    let hw = width.max(1.0) * 0.5;
    let h = height.max(1.0);
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_POSITION,
        vec![[-hw, 0.0, 0.0], [hw, 0.0, 0.0], [hw, h, 0.0], [-hw, h, 0.0]],
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 0.0, 1.0]; 4]);
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_UV_0,
        vec![[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]],
    );
    mesh.insert_indices(Indices::U32(vec![0, 1, 2, 0, 2, 3]));
    mesh
}

/// Height / slope tinted terrain colours (grass on flats, earth on slopes, rock on steep faces)
/// with a small per-vertex hash so the ground reads as moving under a vehicle.
fn terrain_vertex_colors(mesh: &Mesh) -> Vec<[f32; 4]> {
    let positions = match mesh.attribute(Mesh::ATTRIBUTE_POSITION) {
        Some(bevy::mesh::VertexAttributeValues::Float32x3(p)) => p.clone(),
        _ => return Vec::new(),
    };
    let normals = match mesh.attribute(Mesh::ATTRIBUTE_NORMAL) {
        Some(bevy::mesh::VertexAttributeValues::Float32x3(n)) => n.clone(),
        _ => vec![[0.0, 1.0, 0.0]; positions.len()],
    };
    let grass = Vec3::new(0.30, 0.38, 0.17);
    let earth = Vec3::new(0.42, 0.34, 0.22);
    let rock = Vec3::new(0.40, 0.39, 0.36);
    positions
        .iter()
        .zip(normals.iter())
        .map(|(p, n)| {
            let up = n[1].clamp(0.0, 1.0);
            let slope = 1.0 - up;
            let base = if slope < 0.08 {
                grass.lerp(earth, slope / 0.08 * 0.5)
            } else if slope < 0.3 {
                grass.lerp(earth, 0.5 + (slope - 0.08) / 0.22 * 0.5)
            } else {
                earth.lerp(rock, ((slope - 0.3) / 0.3).clamp(0.0, 1.0))
            };
            let h = ((p[0] * 0.013).sin() * 43_758.547 + (p[2] * 0.017).cos() * 12_543.13).fract();
            let shade = 0.88 + 0.24 * h.abs();
            let c = base * shade;
            [c.x, c.y, c.z, 1.0]
        })
        .collect()
}

/// Triangulated convex hull of an `.egw` collision brush (its planes clipped against each
/// other), in Bevy Y-up space; an axial box when the brush carries no planes.
fn brush_mesh(brush: &etgold_bsp::EgwCollisionBrush) -> Option<Mesh> {
    let lo = Vec3::from_array(brush.mins);
    let hi = Vec3::from_array(brush.maxs);
    let planes: Vec<(Vec3, f32)> = if brush.planes.is_empty() {
        vec![
            (Vec3::X, hi.x),
            (Vec3::NEG_X, -lo.x),
            (Vec3::Y, hi.y),
            (Vec3::NEG_Y, -lo.y),
            (Vec3::Z, hi.z),
            (Vec3::NEG_Z, -lo.z),
        ]
    } else {
        brush
            .planes
            .iter()
            .map(|p| (Vec3::from_array(p.normal), p.dist))
            .filter(|(n, d)| n.is_finite() && d.is_finite() && n.length_squared() > 0.5)
            .collect()
    };
    if planes.len() < 4 || planes.len() > 64 {
        return None;
    }
    let extent = (hi - lo).abs().max_element().clamp(1.0, 65_536.0) * 4.0;
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    for (i, &(normal, dist)) in planes.iter().enumerate() {
        // Base winding: a large quad on the plane, wound counter-clockwise seen from outside.
        let n = normal.normalize();
        let up = if n.z.abs() > 0.9 { Vec3::X } else { Vec3::Z };
        let right = up.cross(n).normalize();
        let up = n.cross(right);
        let center = n * dist;
        let mut winding = vec![
            center + (right + up) * extent,
            center + (-right + up) * extent,
            center + (-right - up) * extent,
            center + (right - up) * extent,
        ];
        for (j, &(other_n, other_d)) in planes.iter().enumerate() {
            if i == j || winding.is_empty() {
                continue;
            }
            winding = clip_winding(&winding, other_n, other_d);
        }
        if winding.len() < 3 {
            continue;
        }
        let base = positions.len() as u32;
        for p in &winding {
            positions.push(et_to_bevy_pos(*p).to_array());
            normals.push(et_to_bevy_normal(n).to_array());
        }
        // Keep triangles facing along the plane normal.
        let a = winding[0];
        let flip = (winding[1] - a).cross(winding[2] - a).dot(n) < 0.0;
        for k in 1..(winding.len() as u32 - 1) {
            if flip {
                indices.extend_from_slice(&[base, base + k + 1, base + k]);
            } else {
                indices.extend_from_slice(&[base, base + k, base + k + 1]);
            }
        }
    }
    if indices.is_empty() {
        return None;
    }
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    let uvs: Vec<[f32; 2]> = positions
        .iter()
        .map(|p| [p[0] / 128.0, p[1] / 128.0])
        .collect();
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_indices(Indices::U32(indices));
    Some(mesh)
}

/// Keep the part of `winding` behind the plane `normal · p = dist` (inside the brush).
fn clip_winding(winding: &[Vec3], normal: Vec3, dist: f32) -> Vec<Vec3> {
    const EPS: f32 = 0.01;
    let mut out = Vec::with_capacity(winding.len() + 1);
    for (idx, &p) in winding.iter().enumerate() {
        let q = winding[(idx + 1) % winding.len()];
        let dp = normal.dot(p) - dist;
        let dq = normal.dot(q) - dist;
        if dp <= EPS {
            out.push(p);
        }
        if (dp < -EPS && dq > EPS) || (dp > EPS && dq < -EPS) {
            let t = dp / (dp - dq);
            out.push(p + (q - p) * t);
        }
    }
    out
}

/// Build a repeatable procedural surface-grain [`Image`] so large `.egw` terrain tiles and
/// concrete cover brushes read with crisp ground-speed feedback while driving.
fn build_egw_detail_texture(size: u32, concrete: bool) -> Image {
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 / size as f32;
            let fy = y as f32 / size as f32;
            let hash = ((x.wrapping_mul(374_761_393) ^ y.wrapping_mul(668_265_263))
                .wrapping_mul(1_274_126_177)
                >> 24) as f32
                / 255.0;
            let wave = ((fx * std::f32::consts::TAU * 2.0).sin()
                * (fy * std::f32::consts::TAU * 2.0).cos())
                * 0.5
                + 0.5;
            let shade = if concrete {
                let seam = if x < 2 || y < 2 || (x == size / 2 && y % 4 < 3) {
                    0.82
                } else {
                    1.0
                };
                (0.84 + 0.12 * hash + 0.04 * wave) * seam
            } else {
                0.82 + 0.14 * hash + 0.06 * wave
            };
            let v = (shade.clamp(0.0, 1.0) * 255.0).round() as u8;
            data.extend_from_slice(&[v, v, v, 255]);
        }
    }
    let mut img = Image::new(
        Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        ..ImageSamplerDescriptor::linear()
    });
    img
}

struct LoadedEgwMaterial {
    diffuse_rgba: Option<image::RgbaImage>,
    diffuse_tex: Option<Handle<Image>>,
    normal_tex: Option<Handle<Image>>,
}

fn load_egw_rgba_image(vfs: &etgold_vfs::Vfs, path: &str) -> Option<image::RgbaImage> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(bytes) = vfs.read_bytes(trimmed)
        && let Some(rgba) = decode_rgba(&bytes, trimmed)
    {
        return Some(rgba);
    }
    decode_rgba_from_vfs(vfs, trimmed)
}

fn build_egw_image(rgba: image::RgbaImage, format: TextureFormat, repeat: bool) -> Image {
    let width = rgba.width();
    let height = rgba.height();
    let mut img = build_texture_image_from_raw(width, height, rgba.into_raw(), format, true);
    img.asset_usage = RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD;
    let mode = if repeat {
        ImageAddressMode::Repeat
    } else {
        ImageAddressMode::ClampToEdge
    };
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: mode,
        address_mode_v: mode,
        ..ImageSamplerDescriptor::linear()
    });
    img
}

fn load_egw_materials(
    vfs: &etgold_vfs::Vfs,
    refs: &[EgwMaterialRef],
    images: &mut Assets<Image>,
) -> HashMap<String, LoadedEgwMaterial> {
    let mut out = HashMap::with_capacity(refs.len());
    for mat_ref in refs {
        let diffuse_rgba = load_egw_rgba_image(vfs, &mat_ref.fallback_path);
        if diffuse_rgba.is_none()
            && let Some(ktx2_path) = mat_ref.ktx2_path.as_deref()
            && vfs.exists(ktx2_path)
        {
            tracing::debug!(
                material = %mat_ref.name,
                ktx2 = %ktx2_path,
                fallback = %mat_ref.fallback_path,
                "KTX2 decoder unavailable and fallback image missing; using procedural detail"
            );
        }
        let diffuse_tex = diffuse_rgba
            .clone()
            .map(|rgba| images.add(build_egw_image(rgba, TextureFormat::Rgba8UnormSrgb, true)));

        let normal_tex = mat_ref
            .normal_fallback_path
            .as_deref()
            .and_then(|p| load_egw_rgba_image(vfs, p))
            .map(|rgba| images.add(build_egw_image(rgba, TextureFormat::Rgba8Unorm, true)));

        if diffuse_rgba.is_none() && normal_tex.is_none() {
            // Keep entry only if any image decoded; otherwise callers fall back cleanly.
            continue;
        }
        out.insert(
            mat_ref.name.clone(),
            LoadedEgwMaterial {
                diffuse_rgba,
                diffuse_tex,
                normal_tex,
            },
        );
    }
    out
}

fn sample_rgba_tiled(img: &image::RgbaImage, u: f32, v: f32) -> [f32; 3] {
    let w = img.width().max(1);
    let h = img.height().max(1);
    let tx = (u.rem_euclid(1.0) * w as f32) as u32 % w;
    let ty = (v.rem_euclid(1.0) * h as f32) as u32 % h;
    let px = img.get_pixel(tx, ty).0;
    [
        f32::from(px[0]) / 255.0,
        f32::from(px[1]) / 255.0,
        f32::from(px[2]) / 255.0,
    ]
}

fn composite_splat_albedo(
    splat: &image::RgbaImage,
    layers: &[&image::RgbaImage],
    tile_repeat: f32,
) -> image::RgbaImage {
    let sw = splat.width().max(1);
    let sh = splat.height().max(1);
    let out_w = sw.clamp(64, 512);
    let out_h = sh.clamp(64, 512);
    let mut out = image::RgbaImage::new(out_w, out_h);

    for oy in 0..out_h {
        let v = (oy as f32 + 0.5) / out_h as f32;
        let sy = ((v * sh as f32) as u32).min(sh - 1);
        for ox in 0..out_w {
            let u = (ox as f32 + 0.5) / out_w as f32;
            let sx = ((u * sw as f32) as u32).min(sw - 1);
            let mask = splat.get_pixel(sx, sy).0;
            let raw_weights = [
                f32::from(mask[0]) / 255.0,
                f32::from(mask[1]) / 255.0,
                f32::from(mask[2]) / 255.0,
                f32::from(mask[3]) / 255.0,
            ];
            let layer_count = layers.len().min(4);
            let mut sum = 0.0_f32;
            for &w in &raw_weights[..layer_count] {
                sum += w;
            }
            let mut rgb = [0.0_f32; 3];
            if sum > 1e-4 {
                let tu = u * tile_repeat;
                let tv = v * tile_repeat;
                for (i, layer) in layers.iter().take(layer_count).enumerate() {
                    let weight = raw_weights[i] / sum;
                    let sample = sample_rgba_tiled(layer, tu, tv);
                    rgb[0] += sample[0] * weight;
                    rgb[1] += sample[1] * weight;
                    rgb[2] += sample[2] * weight;
                }
            } else {
                rgb = sample_rgba_tiled(layers[0], u * tile_repeat, v * tile_repeat);
            }
            out.put_pixel(
                ox,
                oy,
                image::Rgba([
                    (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                    255,
                ]),
            );
        }
    }
    out
}

fn composite_splat_detail(splat: &image::RgbaImage) -> image::RgbaImage {
    // Biome fallback tints (dirt, grass, rock, sand) when splat exists without layer textures.
    const BIOME_TINTS: [[f32; 3]; 4] = [
        [0.52, 0.43, 0.31],
        [0.36, 0.48, 0.25],
        [0.46, 0.45, 0.43],
        [0.62, 0.56, 0.42],
    ];
    let sw = splat.width().max(1);
    let sh = splat.height().max(1);
    let out_w = sw.clamp(64, 256);
    let out_h = sh.clamp(64, 256);
    let mut out = image::RgbaImage::new(out_w, out_h);

    for oy in 0..out_h {
        let sy = (oy * sh / out_h).min(sh - 1);
        for ox in 0..out_w {
            let sx = (ox * sw / out_w).min(sw - 1);
            let mask = splat.get_pixel(sx, sy).0;
            let weights = [
                f32::from(mask[0]) / 255.0,
                f32::from(mask[1]) / 255.0,
                f32::from(mask[2]) / 255.0,
                f32::from(mask[3]) / 255.0,
            ];
            let sum: f32 = weights.iter().sum();
            let mut rgb = [0.0_f32; 3];
            if sum > 1e-4 {
                for (w, tint) in weights.iter().zip(BIOME_TINTS.iter()) {
                    let nw = *w / sum;
                    rgb[0] += tint[0] * nw;
                    rgb[1] += tint[1] * nw;
                    rgb[2] += tint[2] * nw;
                }
            } else {
                rgb = BIOME_TINTS[0];
            }
            out.put_pixel(
                ox,
                oy,
                image::Rgba([
                    (rgb[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (rgb[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                    (rgb[2].clamp(0.0, 1.0) * 255.0).round() as u8,
                    255,
                ]),
            );
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn resolve_tile_material(
    tile: &EgwHeightfieldTile,
    manifest: &EgwManifest,
    vfs: Option<&etgold_vfs::Vfs>,
    loaded_materials: &HashMap<String, LoadedEgwMaterial>,
    default_mat: &Handle<StandardMaterial>,
    terrain_detail: &Handle<Image>,
    materials: &mut Assets<StandardMaterial>,
    images: &mut Assets<Image>,
) -> (Handle<StandardMaterial>, f32, bool) {
    let default_repeat = (tile.tile_size / 384.0).clamp(4.0, 128.0);

    let mut resolved_layers: Vec<&LoadedEgwMaterial> = tile
        .material_layers
        .iter()
        .filter_map(|name| loaded_materials.get(name))
        .collect();
    if tile.material_layers.is_empty() {
        for mat_ref in &manifest.materials {
            if let Some(m) = loaded_materials.get(&mat_ref.name) {
                resolved_layers.push(m);
            }
        }
    }

    let splat_rgba = vfs.and_then(|v| {
        tile.splat_path
            .as_deref()
            .and_then(|p| load_egw_rgba_image(v, p))
    });

    if let Some(splat) = splat_rgba {
        let layer_diffuses: Vec<&image::RgbaImage> = resolved_layers
            .iter()
            .filter_map(|m| m.diffuse_rgba.as_ref())
            .collect();
        let albedo_rgba = if layer_diffuses.is_empty() {
            composite_splat_detail(&splat)
        } else {
            composite_splat_albedo(&splat, &layer_diffuses, default_repeat)
        };
        let albedo_handle = images.add(build_egw_image(
            albedo_rgba,
            TextureFormat::Rgba8UnormSrgb,
            false,
        ));
        let normal_handle = resolved_layers.iter().find_map(|m| m.normal_tex.clone());
        let has_normal = normal_handle.is_some();
        let mat = materials.add(StandardMaterial {
            base_color: Color::WHITE,
            base_color_texture: Some(albedo_handle),
            normal_map_texture: normal_handle,
            perceptual_roughness: 0.93,
            reflectance: 0.18,
            double_sided: true,
            cull_mode: None,
            ..default()
        });
        return (mat, 1.0, has_normal);
    }

    if let Some(primary) = resolved_layers.first()
        && (primary.diffuse_tex.is_some() || primary.normal_tex.is_some())
    {
        let has_normal = primary.normal_tex.is_some();
        let mat = materials.add(StandardMaterial {
            base_color: Color::WHITE,
            base_color_texture: primary
                .diffuse_tex
                .clone()
                .or_else(|| Some(terrain_detail.clone())),
            normal_map_texture: primary.normal_tex.clone(),
            perceptual_roughness: 0.93,
            reflectance: 0.18,
            double_sided: true,
            cull_mode: None,
            ..default()
        });
        return (mat, default_repeat, has_normal);
    }

    (default_mat.clone(), default_repeat, false)
}

fn sanitize_linear_rgb(raw: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    if !raw.iter().all(|v| v.is_finite()) {
        return fallback;
    }
    let clamped = [raw[0].max(0.0), raw[1].max(0.0), raw[2].max(0.0)];
    let max_c = clamped[0].max(clamped[1]).max(clamped[2]);
    if max_c > 1.0 {
        [clamped[0] / max_c, clamped[1] / max_c, clamped[2] / max_c]
    } else {
        clamped
    }
}

fn apply_egw_sun_light(
    commands: &mut Commands,
    sun: &EgwSunLight,
    render_settings: Option<&RenderSettings>,
    ambient: Option<&mut GlobalAmbientLight>,
    existing_suns: &mut Query<(&mut DirectionalLight, &mut Transform, &mut MapSunLight)>,
) {
    let profile = render_settings
        .map(RenderSettings::profile)
        .unwrap_or_else(|| RenderSettings::default().profile());

    let incoming_raw = glam::Vec3::from_array(sun.direction);
    let toward_sun_et = if incoming_raw.is_finite() && incoming_raw.length_squared() > 1e-12 {
        -incoming_raw.normalize()
    } else {
        -glam::Vec3::from_array(EgwSunLight::default().direction).normalize()
    };
    let sun_transform = sun_transform_from_zup_dir(toward_sun_et);

    let c = sanitize_linear_rgb(sun.color, EgwSunLight::default().color);
    let sun_color = Color::linear_rgb(c[0], c[1], c[2]);
    let intensity = if sun.intensity.is_finite() && sun.intensity >= 0.0 {
        sun.intensity
    } else {
        EgwSunLight::default().intensity
    };
    let base_illuminance = intensity * 1_600.0;
    let illuminance = base_illuminance * profile.sun_illuminance_scale;

    if let Some(amb) = ambient {
        let ac = sanitize_linear_rgb(sun.ambient, EgwSunLight::default().ambient);
        amb.color = Color::linear_rgb(ac[0], ac[1], ac[2]);
        amb.brightness = profile.ambient_brightness;
        amb.affects_lightmapped_meshes = false;
    }

    if let Some((mut dl, mut tf, mut meta)) = existing_suns.iter_mut().next() {
        dl.color = sun_color;
        dl.illuminance = illuminance;
        dl.shadow_maps_enabled = profile.directional_shadows;
        *tf = sun_transform;
        meta.base_illuminance = base_illuminance;
    } else {
        let cascade_config = crate::render::presets::sun_cascade_config(&profile);
        commands.spawn((
            Name::new("MapSunLight"),
            MapEntity,
            EgwWorldEntity,
            MapSunLight { base_illuminance },
            DirectionalLight {
                color: sun_color,
                illuminance,
                shadow_maps_enabled: profile.directional_shadows,
                affects_lightmapped_mesh_diffuse: false,
                shadow_depth_bias: 0.4,
                shadow_normal_bias: 2.5,
                ..default()
            },
            cascade_config,
            sun_transform,
            sun_render_layers(),
        ));
    }
}

#[derive(Default)]
struct PrefabMeshAcc {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
}

fn is_non_drawing_bsp_shader(name: &str, surface_flags: i32) -> bool {
    let flags = surface_flags as u32;
    let skip_flags = etgold_physics::SURF_NODRAW
        | etgold_physics::SURF_SKIP
        | etgold_physics::SURF_HINT
        | etgold_physics::SURF_SKY;
    if (flags & skip_flags) != 0 {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    lower.is_empty()
        || lower == "noshader"
        || lower.contains("caulk")
        || lower.contains("clip")
        || lower.contains("nodraw")
        || lower.contains("trigger")
        || lower.contains("hint")
        || lower.contains("skip")
}

fn load_bsp_prefab_parts(
    vfs: &etgold_vfs::Vfs,
    path: &str,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    images: &mut Assets<Image>,
    mat_cache: &mut HashMap<String, Handle<StandardMaterial>>,
) -> Vec<(Handle<Mesh>, Handle<StandardMaterial>)> {
    let bytes = match vfs.read_bytes(path) {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::debug!(%path, %err, "egw bsp prefab not found");
            return Vec::new();
        }
    };
    let bsp = match BspMap::parse(&bytes) {
        Ok(bsp) => bsp,
        Err(err) => {
            tracing::warn!(%path, %err, "failed to parse egw bsp prefab");
            return Vec::new();
        }
    };

    let faces = bsp.model_faces(0).unwrap_or(&bsp.faces);
    let mut batches: BTreeMap<i32, PrefabMeshAcc> = BTreeMap::new();

    for face in faces {
        if let Ok(sh_idx) = usize::try_from(face.shader_num)
            && let Some(sh) = bsp.shaders.get(sh_idx)
            && is_non_drawing_bsp_shader(&sh.name, sh.surface_flags)
        {
            continue;
        }

        match face.face_type {
            FaceType::Planar | FaceType::Mesh => {
                let (Some(verts), Some(face_indices)) =
                    (bsp.face_vertices(face), bsp.face_indices(face))
                else {
                    continue;
                };
                if verts.is_empty() || face_indices.len() < 3 {
                    continue;
                }
                let acc = batches.entry(face.shader_num).or_default();
                let Ok(base) = u32::try_from(acc.positions.len()) else {
                    continue;
                };
                for v in verts {
                    if !v.position.is_finite() {
                        acc.positions.push([0.0; 3]);
                    } else {
                        acc.positions.push(et_to_bevy_pos(v.position).to_array());
                    }
                    let n = if v.normal.is_finite() && v.normal.length_squared() > 1e-8 {
                        et_to_bevy_normal(v.normal).to_array()
                    } else {
                        [0.0, 1.0, 0.0]
                    };
                    acc.normals.push(n);
                    acc.uvs.push(if v.uv0.is_finite() {
                        v.uv0.to_array()
                    } else {
                        [0.0, 0.0]
                    });
                }
                for tri in face_indices.as_chunks::<3>().0 {
                    let (Ok(i0), Ok(i1), Ok(i2)) = (
                        usize::try_from(tri[0]),
                        usize::try_from(tri[1]),
                        usize::try_from(tri[2]),
                    ) else {
                        continue;
                    };
                    if i0 >= verts.len() || i1 >= verts.len() || i2 >= verts.len() {
                        continue;
                    }
                    let (p0, p1, p2) = (verts[i0].position, verts[i1].position, verts[i2].position);
                    if !p0.is_finite() || !p1.is_finite() || !p2.is_finite() {
                        continue;
                    }
                    let (Some(v0), Some(v1), Some(v2)) = (
                        base.checked_add(i0 as u32),
                        base.checked_add(i1 as u32),
                        base.checked_add(i2 as u32),
                    ) else {
                        continue;
                    };
                    let avg_n = verts[i0].normal + verts[i1].normal + verts[i2].normal;
                    let geom_n = (p1 - p0).cross(p2 - p0);
                    if avg_n.is_finite() && avg_n.length_squared() > 1e-8 && geom_n.dot(avg_n) < 0.0
                    {
                        acc.indices.extend_from_slice(&[v0, v2, v1]);
                    } else {
                        acc.indices.extend_from_slice(&[v0, v1, v2]);
                    }
                }
            }
            FaceType::Patch => {
                let Some(verts) = bsp.face_vertices(face) else {
                    continue;
                };
                let (Ok(w), Ok(h)) = (
                    usize::try_from(face.patch_width),
                    usize::try_from(face.patch_height),
                ) else {
                    continue;
                };
                if let Ok(patch) = tessellate_patch(verts, w, h, DEFAULT_PATCH_SUBDIVISIONS) {
                    let acc = batches.entry(face.shader_num).or_default();
                    let Ok(base) = u32::try_from(acc.positions.len()) else {
                        continue;
                    };
                    for v in &patch.vertices {
                        acc.positions.push(et_to_bevy_pos(v.position).to_array());
                        acc.normals.push(et_to_bevy_normal(v.normal).to_array());
                        acc.uvs.push(v.uv0.to_array());
                    }
                    for &idx in &patch.indices {
                        if let Some(v) = base.checked_add(idx) {
                            acc.indices.push(v);
                        }
                    }
                }
            }
            FaceType::Foliage | FaceType::Flare => {}
        }
    }

    let default_mat = materials.add(StandardMaterial {
        base_color: Color::srgb(0.72, 0.70, 0.66),
        perceptual_roughness: 0.85,
        ..default()
    });
    let mut parts = Vec::with_capacity(batches.len());
    for (shader_num, acc) in batches {
        if acc.positions.is_empty() || acc.indices.is_empty() {
            continue;
        }
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, acc.positions);
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, acc.normals);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, acc.uvs);
        mesh.insert_indices(Indices::U32(acc.indices));

        let mat = if let Ok(idx) = usize::try_from(shader_num)
            && let Some(sh) = bsp.shaders.get(idx)
            && !sh.name.trim().is_empty()
        {
            if let Some(cached) = mat_cache.get(&sh.name) {
                cached.clone()
            } else {
                let handle = if let Some(rgba) = decode_rgba_from_vfs(vfs, &sh.name) {
                    let tex =
                        images.add(build_egw_image(rgba, TextureFormat::Rgba8UnormSrgb, true));
                    materials.add(StandardMaterial {
                        base_color: Color::WHITE,
                        base_color_texture: Some(tex),
                        perceptual_roughness: 0.85,
                        ..default()
                    })
                } else {
                    default_mat.clone()
                };
                mat_cache.insert(sh.name.clone(), handle.clone());
                handle
            }
        } else {
            default_mat.clone()
        };
        parts.push((meshes.add(mesh), mat));
    }
    parts
}

/// Spawn the ETGold World scene (terrain tiles, convex cover brushes, HLOD cluster proxies,
/// static glTF props + LOD chains + impostor billboards, directional sun, and IBSP prefabs) when
/// a new `.egw` map becomes current. The entities carry `MapEntity` so the next map load despawns
/// them with the rest of the map.
#[allow(clippy::too_many_arguments)]
pub fn spawn_egw_world_system(
    mut commands: Commands,
    loaded: Res<crate::render::LoadedMapAssets>,
    vfs_res: Option<Res<crate::render::MapVfsResource>>,
    hw_profile: Option<Res<HardwareProfileState>>,
    render_settings: Option<Res<RenderSettings>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: ResMut<Assets<Image>>,
    mut state: ResMut<EgwWorldRenderState>,
    mut clear_color: Option<ResMut<ClearColor>>,
    mut ambient: Option<ResMut<GlobalAmbientLight>>,
    mut existing_suns: Query<(&mut DirectionalLight, &mut Transform, &mut MapSunLight)>,
    mut last: Local<Option<usize>>,
    mut saved_clear: Local<Option<Color>>,
) {
    if !loaded.is_changed() {
        return;
    }
    let Some(egw) = loaded.egw.as_ref() else {
        state.manifest = None;
        state.resident_tiles.clear();
        state.tile_uv_repeats.clear();
        state.tile_has_normals.clear();
        state.last_batches = EgwVisibleBatches::default();
        *last = None;
        if let (Some(previous), Some(cc)) = (saved_clear.take(), clear_color.as_deref_mut()) {
            cc.0 = previous;
        }
        return;
    };
    // ETGold Worlds have no sky shader surfaces: clear to an open-air haze instead.
    if let Some(cc) = clear_color.as_deref_mut() {
        if saved_clear.is_none() {
            *saved_clear = Some(cc.0);
        }
        cc.0 = Color::srgb(0.58, 0.68, 0.80);
    }
    let key = std::sync::Arc::as_ptr(egw) as usize;
    if *last == Some(key) {
        return;
    }
    *last = Some(key);
    let tier = hw_profile.as_deref().map(|hp| hp.recommendation.tier);
    let limits = state.server_view_limits;
    state.sync_budget_for_settings_tier_and_limits(render_settings.as_deref(), tier, limits);
    state.manifest = Some(egw.manifest.clone());
    state.resident_tiles.clear();
    state.tile_uv_repeats.clear();
    state.tile_has_normals.clear();
    state.last_batches = EgwVisibleBatches::default();

    apply_egw_sun_light(
        &mut commands,
        &egw.manifest.sun,
        render_settings.as_deref(),
        ambient.as_deref_mut(),
        &mut existing_suns,
    );

    let initial_lod = state.budget.min_cdlod_level.min(MAX_CDLOD_LEVEL);
    let terrain_detail = images.add(build_egw_detail_texture(128, false));
    let default_terrain_mat = materials.add(StandardMaterial {
        base_color: Color::WHITE,
        base_color_texture: Some(terrain_detail.clone()),
        perceptual_roughness: 0.93,
        reflectance: 0.18,
        // Border skirts hang below the tile edges and are seen from either side.
        double_sided: true,
        cull_mode: None,
        ..default()
    });
    let loaded_materials = vfs_res
        .as_deref()
        .map(|vfs| load_egw_materials(&vfs.vfs, &egw.manifest.materials, &mut images))
        .unwrap_or_default();

    for (idx, (tile, data)) in egw.tiles.iter().enumerate() {
        let (tile_mat, uv_repeat, has_normal) = resolve_tile_material(
            tile,
            &egw.manifest,
            vfs_res.as_deref().map(|v| v.vfs.as_ref()),
            &loaded_materials,
            &default_terrain_mat,
            &terrain_detail,
            &mut materials,
            &mut images,
        );
        state.tile_uv_repeats.insert(idx, uv_repeat);
        if has_normal {
            state.tile_has_normals.insert(idx);
        }
        let mesh = build_styled_terrain_tile_mesh(tile, data, initial_lod, uv_repeat, has_normal);
        state.resident_tiles.insert(idx, initial_lod);
        commands.spawn((
            Mesh3d(meshes.add(mesh)),
            MeshMaterial3d(tile_mat),
            Transform::IDENTITY,
            Visibility::Inherited,
            EgwTerrainTileEntity {
                tile_index: idx,
                current_lod: initial_lod,
            },
            MapEntity,
            EgwWorldEntity,
            Name::new(format!("egw_terrain_{idx}")),
        ));
    }

    let concrete_detail = images.add(build_egw_detail_texture(128, true));
    let brush_mat = materials.add(StandardMaterial {
        base_color: Color::srgb(0.56, 0.54, 0.50),
        base_color_texture: Some(concrete_detail),
        perceptual_roughness: 0.88,
        ..default()
    });
    let mut brushes = 0usize;
    for brush in &egw.manifest.collision_brushes {
        if brush.contents & etgold_physics::CONTENTS_SOLID == 0 {
            continue;
        }
        let Some(mesh) = brush_mesh(brush) else {
            continue;
        };
        brushes += 1;
        commands.spawn((
            Mesh3d(meshes.add(mesh)),
            MeshMaterial3d(brush_mat.clone()),
            Transform::IDENTITY,
            crate::render::lighting::MapEntity,
            EgwWorldEntity,
        ));
    }

    // Spawn one lightweight HLOD proxy hull per unique `hlod_cluster` ID (initially hidden;
    // toggled visible by `update_egw_world_instance_lod_system` when distant).
    let mut cluster_bounds: BTreeMap<u32, (Vec3, Vec3)> = BTreeMap::new();
    for inst in &egw.manifest.instances {
        let Some(cluster_id) = inst.hlod_cluster else {
            continue;
        };
        let origin = Vec3::from_array(inst.origin);
        if !origin.is_finite() {
            continue;
        }
        let scale = if inst.scale.is_finite() && inst.scale > 0.0 {
            inst.scale
        } else {
            1.0
        };
        let half = Vec3::splat(64.0 * scale);
        let lo = origin - half;
        let hi = origin + half;
        cluster_bounds
            .entry(cluster_id)
            .and_modify(|(c_lo, c_hi)| {
                *c_lo = c_lo.min(lo);
                *c_hi = c_hi.max(hi);
            })
            .or_insert((lo, hi));
    }
    let mut hlod_clusters = 0usize;
    if !cluster_bounds.is_empty() {
        let hlod_mat = materials.add(StandardMaterial {
            base_color: Color::srgb(0.50, 0.49, 0.46),
            perceptual_roughness: 0.94,
            ..default()
        });
        for (cluster_id, (mins, maxs)) in cluster_bounds {
            let proxy = etgold_bsp::EgwCollisionBrush {
                mins: mins.to_array(),
                maxs: maxs.to_array(),
                contents: 1,
                planes: Vec::new(),
            };
            let Some(mesh) = brush_mesh(&proxy) else {
                continue;
            };
            hlod_clusters += 1;
            commands.spawn((
                Mesh3d(meshes.add(mesh)),
                MeshMaterial3d(hlod_mat.clone()),
                Transform::IDENTITY,
                Visibility::Hidden,
                EgwHlodClusterEntity { cluster_id },
                crate::render::lighting::MapEntity,
                EgwWorldEntity,
                Name::new(format!("egw_hlod_{cluster_id}")),
            ));
        }
    }

    let mut props = 0usize;
    if let Some(vfs) = vfs_res.as_deref() {
        let mut cache: HashMap<String, Vec<(Handle<Mesh>, Handle<StandardMaterial>)>> =
            HashMap::new();
        let impostor_mesh = meshes.add(build_impostor_quad_mesh(96.0, 128.0));
        let impostor_mat = materials.add(StandardMaterial {
            base_color: Color::srgb(0.46, 0.50, 0.42),
            perceptual_roughness: 0.95,
            double_sided: true,
            cull_mode: None,
            ..default()
        });
        for (idx, inst) in egw.manifest.instances.iter().enumerate() {
            let primary_parts = cache
                .entry(inst.model_path.clone())
                .or_insert_with(|| {
                    load_glb_parts(&vfs.vfs, &inst.model_path, &mut meshes, &mut materials)
                })
                .clone();
            if primary_parts.is_empty() {
                continue;
            }
            let origin = Vec3::from_array(inst.origin);
            let angles = Vec3::from_array(inst.angles_deg);
            if !origin.is_finite() || !angles.is_finite() {
                continue;
            }
            let scale = if inst.scale.is_finite() && inst.scale > 0.0 {
                inst.scale
            } else {
                1.0
            };

            let mut loaded_lods: Vec<(String, Vec<(Handle<Mesh>, Handle<StandardMaterial>)>)> =
                Vec::new();
            for lod in &inst.lod_models {
                if lod.model_path == inst.model_path
                    || loaded_lods.iter().any(|(p, _)| *p == lod.model_path)
                {
                    continue;
                }
                let lod_parts = cache
                    .entry(lod.model_path.clone())
                    .or_insert_with(|| {
                        load_glb_parts(&vfs.vfs, &lod.model_path, &mut meshes, &mut materials)
                    })
                    .clone();
                if !lod_parts.is_empty() {
                    loaded_lods.push((lod.model_path.clone(), lod_parts));
                }
            }

            props += 1;
            let mut lod_roots = HashMap::with_capacity(1 + loaded_lods.len());
            let mut impostor_entity = None;
            let root_entity = commands
                .spawn((
                    Transform {
                        translation: et_to_bevy_pos(origin),
                        rotation: crate::render::vehicles::et_model_angles_to_bevy_quat(angles),
                        scale: Vec3::splat(scale),
                    },
                    Visibility::default(),
                    crate::render::lighting::MapEntity,
                    EgwWorldEntity,
                ))
                .with_children(|parent| {
                    let primary_root = parent
                        .spawn((Transform::IDENTITY, Visibility::Inherited, EgwLodMeshPart))
                        .with_children(|lod_parent| {
                            for (mesh, mat) in &primary_parts {
                                lod_parent
                                    .spawn((Mesh3d(mesh.clone()), MeshMaterial3d(mat.clone())));
                            }
                        })
                        .id();
                    lod_roots.insert(inst.model_path.clone(), primary_root);

                    for (lod_path, lod_parts) in &loaded_lods {
                        let lod_root = parent
                            .spawn((Transform::IDENTITY, Visibility::Hidden, EgwLodMeshPart))
                            .with_children(|lod_parent| {
                                for (mesh, mat) in lod_parts {
                                    lod_parent
                                        .spawn((Mesh3d(mesh.clone()), MeshMaterial3d(mat.clone())));
                                }
                            })
                            .id();
                        lod_roots.insert(lod_path.clone(), lod_root);
                    }

                    impostor_entity = Some(
                        parent
                            .spawn((
                                Mesh3d(impostor_mesh.clone()),
                                MeshMaterial3d(impostor_mat.clone()),
                                Transform::IDENTITY,
                                Visibility::Hidden,
                                EgwImpostorQuad,
                            ))
                            .id(),
                    );
                })
                .id();
            commands.entity(root_entity).insert(EgwInstanceEntity {
                instance_index: idx,
                active_repr: None,
                lod_roots,
                impostor_entity,
            });
        }
    }
    let mut prefabs = 0usize;
    if let Some(vfs) = vfs_res.as_deref() {
        let mut prefab_cache: HashMap<String, Vec<(Handle<Mesh>, Handle<StandardMaterial>)>> =
            HashMap::new();
        let mut prefab_mat_cache: HashMap<String, Handle<StandardMaterial>> = HashMap::new();
        for (idx, prefab) in egw.manifest.bsp_prefabs.iter().enumerate() {
            let origin = Vec3::from_array(prefab.origin);
            let angles = Vec3::from_array(prefab.angles_deg);
            if !origin.is_finite() || !angles.is_finite() {
                continue;
            }
            let parts = prefab_cache
                .entry(prefab.bsp_path.clone())
                .or_insert_with(|| {
                    load_bsp_prefab_parts(
                        &vfs.vfs,
                        &prefab.bsp_path,
                        &mut meshes,
                        &mut materials,
                        &mut images,
                        &mut prefab_mat_cache,
                    )
                })
                .clone();
            if parts.is_empty() {
                continue;
            }
            prefabs += 1;
            commands
                .spawn((
                    Transform {
                        translation: et_to_bevy_pos(origin),
                        rotation: crate::render::vehicles::et_model_angles_to_bevy_quat(angles),
                        scale: Vec3::ONE,
                    },
                    Visibility::Inherited,
                    EgwBspPrefabEntity {
                        prefab_index: idx,
                        portal_area: prefab.portal_area,
                    },
                    MapEntity,
                    EgwWorldEntity,
                    Name::new(format!("egw_prefab_{idx}")),
                ))
                .with_children(|parent| {
                    for (mesh, mat) in &parts {
                        parent.spawn((Mesh3d(mesh.clone()), MeshMaterial3d(mat.clone())));
                    }
                });
        }
    }
    tracing::info!(
        tiles = egw.tiles.len(),
        brushes,
        hlod_clusters,
        props,
        prefabs,
        "spawned ETGold World scene"
    );
}

/// Resolve server-enforced [`ServerViewLimits`] from a live server gamestate or [`GlobalFogState`].
fn resolve_server_view_limits(
    fog_state: Option<&crate::render::fog::GlobalFogState>,
    session: Option<&crate::bridge::ClientGameSession>,
    fallback: ServerViewLimits,
) -> ServerViewLimits {
    if let Some(gs) = session
        .and_then(|s| s.net.as_ref())
        .filter(|n| n.state() >= ConnectionState::Primed)
        .and_then(|n| n.gamestate())
    {
        return parse_systeminfo_view_limits(&gs.system_info());
    }
    if let Some(fog) = fog_state
        && !fog.server_view_limits.is_empty()
    {
        return fog.server_view_limits;
    }
    fallback
}

/// Conservative visible portal-area set for CPU portal-culling fallback (#52).
///
/// - When `camera_et` sits inside one or more [`EgwPortalArea`] volumes, only those areas and
///   their open `connected_areas` (filtered by [`crate::render::AreaMask`]) are visible.
/// - When `camera_et` is outdoors and `area_mask` has closed bits, all non-closed areas remain
///   visible; otherwise returns `None` (no portal culling).
fn resolve_visible_portal_areas(
    manifest: &EgwManifest,
    camera_et: Vec3,
    area_mask: Option<&crate::render::AreaMask>,
) -> Option<HashSet<i32>> {
    if manifest.portal_areas.is_empty() {
        return None;
    }
    let has_mask = area_mask.is_some_and(|m| !m.0.is_empty());
    let is_open = |id: i32| area_mask.is_none_or(|m| !m.is_closed(id));

    let mut inside_any = false;
    let mut visible = HashSet::new();
    for area in &manifest.portal_areas {
        let lo = Vec3::from_array(area.mins);
        let hi = Vec3::from_array(area.maxs);
        if camera_et.cmpge(lo).all() && camera_et.cmple(hi).all() {
            inside_any = true;
            if is_open(area.area_id) {
                visible.insert(area.area_id);
            }
            for &neighbor in &area.connected_areas {
                if is_open(neighbor) {
                    visible.insert(neighbor);
                }
            }
        }
    }
    if inside_any {
        return Some(visible);
    }
    if has_mask {
        for area in &manifest.portal_areas {
            if is_open(area.area_id) {
                visible.insert(area.area_id);
            }
        }
        return Some(visible);
    }
    None
}

/// Per-frame CDLOD terrain tile streaming system (#52, #54): syncs per-tier and server-enforced
/// budgets, runs [`EgwWorldRenderState::update_tile_streaming`] against the main camera, rebuilds
/// terrain tile meshes when their CDLOD level changes, and hides + releases GPU buffers for tiles
/// evicted beyond `budget.max_resident_tiles`.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_egw_world_streaming_system(
    loaded: Res<crate::render::LoadedMapAssets>,
    hw_profile: Option<Res<HardwareProfileState>>,
    render_settings: Option<Res<RenderSettings>>,
    session: Option<Res<crate::bridge::ClientGameSession>>,
    fog_state: Option<Res<crate::render::fog::GlobalFogState>>,
    mut state: ResMut<EgwWorldRenderState>,
    mut meshes: ResMut<Assets<Mesh>>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<crate::render::sky::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut tiles: Query<(&mut EgwTerrainTileEntity, &mut Mesh3d, &mut Visibility)>,
) {
    let Some(egw) = loaded.egw.as_ref() else {
        return;
    };
    let state = &mut *state;
    let tier = hw_profile.as_deref().map(|hp| hp.recommendation.tier);
    let limits = resolve_server_view_limits(
        fog_state.as_deref(),
        session.as_deref(),
        state.server_view_limits,
    );
    state.sync_budget_for_settings_tier_and_limits(render_settings.as_deref(), tier, limits);
    if state.manifest.is_none() {
        state.manifest = Some(egw.manifest.clone());
    }
    let Some(cam_gt) = cameras.iter().next() else {
        return;
    };
    let camera_et = bevy_to_et_pos(cam_gt.translation());
    let _changed = state.update_tile_streaming(camera_et);

    let evicted_placeholder = state
        .evicted_tile_mesh
        .get_or_insert_with(|| meshes.add(empty_placeholder_mesh()))
        .clone();

    for (mut tile_ent, mut mesh_3d, mut vis) in &mut tiles {
        if let Some(&target_lod) = state.resident_tiles.get(&tile_ent.tile_index) {
            vis.set_if_neq(Visibility::Inherited);
            if tile_ent.current_lod != target_lod
                && let Some((tile, data)) = egw.tiles.get(tile_ent.tile_index)
            {
                let uv_repeat = state
                    .tile_uv_repeats
                    .get(&tile_ent.tile_index)
                    .copied()
                    .unwrap_or_else(|| (tile.tile_size / 384.0).clamp(4.0, 128.0));
                let has_normal = state.tile_has_normals.contains(&tile_ent.tile_index);
                let new_mesh =
                    build_styled_terrain_tile_mesh(tile, data, target_lod, uv_repeat, has_normal);
                let old_handle = std::mem::replace(&mut mesh_3d.0, meshes.add(new_mesh));
                if old_handle != evicted_placeholder {
                    let _ = meshes.remove(old_handle.id());
                }
                tile_ent.current_lod = target_lod;
            }
        } else {
            vis.set_if_neq(Visibility::Hidden);
            if tile_ent.current_lod != u32::MAX {
                let old_handle = std::mem::replace(&mut mesh_3d.0, evicted_placeholder.clone());
                if old_handle != evicted_placeholder {
                    let _ = meshes.remove(old_handle.id());
                }
                tile_ent.current_lod = u32::MAX;
            }
        }
    }
}

enum InstanceBatchSlot<'a> {
    Culled,
    Mesh(&'a str),
    HlodCluster(u32),
    Impostor(&'a str),
}

/// Per-frame `.egw` static prop LOD, HLOD cluster, impostor billboard, and conservative
/// frustum/portal/occluder visibility culling system (#52, #54).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_egw_world_instance_lod_system(
    hw_profile: Option<Res<HardwareProfileState>>,
    render_settings: Option<Res<RenderSettings>>,
    session: Option<Res<crate::bridge::ClientGameSession>>,
    fog_state: Option<Res<crate::render::fog::GlobalFogState>>,
    area_mask: Option<Res<crate::render::AreaMask>>,
    mut state: ResMut<EgwWorldRenderState>,
    cameras: Query<
        (&GlobalTransform, Option<&Frustum>),
        (
            With<Camera3d>,
            Without<crate::render::sky::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut instances: Query<
        (&mut EgwInstanceEntity, &mut Visibility, &GlobalTransform),
        (
            Without<EgwHlodClusterEntity>,
            Without<EgwImpostorQuad>,
            Without<EgwLodMeshPart>,
        ),
    >,
    mut hlod_clusters: Query<
        (&EgwHlodClusterEntity, &mut Visibility),
        (
            Without<EgwInstanceEntity>,
            Without<EgwImpostorQuad>,
            Without<EgwLodMeshPart>,
        ),
    >,
    mut child_vis: Query<
        &mut Visibility,
        (
            Or<(With<EgwLodMeshPart>, With<EgwImpostorQuad>)>,
            Without<EgwInstanceEntity>,
            Without<EgwHlodClusterEntity>,
        ),
    >,
    mut impostor_transforms: Query<&mut Transform, (With<EgwImpostorQuad>, Without<Camera3d>)>,
) {
    let state = &mut *state;
    let tier = hw_profile.as_deref().map(|hp| hp.recommendation.tier);
    let limits = resolve_server_view_limits(
        fog_state.as_deref(),
        session.as_deref(),
        state.server_view_limits,
    );
    state.sync_budget_for_settings_tier_and_limits(render_settings.as_deref(), tier, limits);

    let Some(manifest) = state.manifest.as_ref() else {
        state.last_batches = EgwVisibleBatches::default();
        return;
    };
    let Some((cam_gt, cam_frustum)) = cameras.iter().next() else {
        return;
    };
    let camera_bevy = cam_gt.translation();
    let camera_et = bevy_to_et_pos(camera_bevy);
    let frustum_et = cam_frustum.and_then(EgwFrustumPlanes::from_bevy_frustum);
    let visible_areas = resolve_visible_portal_areas(manifest, camera_et, area_mask.as_deref());

    let batches = cull_and_batch_instances(
        &manifest.instances,
        camera_et,
        frustum_et.as_ref(),
        visible_areas.as_ref(),
        &state.budget,
    );

    {
        let mut slots: Vec<InstanceBatchSlot<'_>> = (0..manifest.instances.len())
            .map(|_| InstanceBatchSlot::Culled)
            .collect();
        for (path, idxs) in &batches.mesh_batches {
            for &idx in idxs {
                if let Some(slot) = slots.get_mut(idx) {
                    *slot = InstanceBatchSlot::Mesh(path.as_str());
                }
            }
        }
        for (path, idxs) in &batches.impostor_batches {
            for &idx in idxs {
                if let Some(slot) = slots.get_mut(idx) {
                    *slot = InstanceBatchSlot::Impostor(path.as_str());
                }
            }
        }
        for (idx, inst) in manifest.instances.iter().enumerate() {
            if matches!(slots.get(idx), Some(InstanceBatchSlot::Culled))
                && let Some(cluster_id) = inst.hlod_cluster
                && batches.hlod_clusters.contains(&cluster_id)
            {
                slots[idx] = InstanceBatchSlot::HlodCluster(cluster_id);
            }
        }

        for (mut inst_comp, mut root_vis, inst_gt) in &mut instances {
            let slot = slots
                .get(inst_comp.instance_index)
                .unwrap_or(&InstanceBatchSlot::Culled);
            match *slot {
                InstanceBatchSlot::Mesh(path) => {
                    root_vis.set_if_neq(Visibility::Inherited);
                    let chosen_key = if inst_comp.lod_roots.contains_key(path) {
                        path
                    } else {
                        manifest
                            .instances
                            .get(inst_comp.instance_index)
                            .map_or(path, |i| i.model_path.as_str())
                    };
                    for (lod_path, &child_ent) in &inst_comp.lod_roots {
                        if let Ok(mut vis) = child_vis.get_mut(child_ent) {
                            vis.set_if_neq(if lod_path.as_str() == chosen_key {
                                Visibility::Inherited
                            } else {
                                Visibility::Hidden
                            });
                        }
                    }
                    if let Some(imp_ent) = inst_comp.impostor_entity
                        && let Ok(mut vis) = child_vis.get_mut(imp_ent)
                    {
                        vis.set_if_neq(Visibility::Hidden);
                    }
                    let changed = !matches!(
                        inst_comp.active_repr.as_ref(),
                        Some(InstanceRepresentation::Mesh(prev)) if prev == path
                    );
                    if changed {
                        inst_comp.active_repr = Some(InstanceRepresentation::Mesh(path.to_owned()));
                    }
                }
                InstanceBatchSlot::Impostor(path) => {
                    root_vis.set_if_neq(Visibility::Inherited);
                    for &child_ent in inst_comp.lod_roots.values() {
                        if let Ok(mut vis) = child_vis.get_mut(child_ent) {
                            vis.set_if_neq(Visibility::Hidden);
                        }
                    }
                    if let Some(imp_ent) = inst_comp.impostor_entity {
                        if let Ok(mut vis) = child_vis.get_mut(imp_ent) {
                            vis.set_if_neq(Visibility::Inherited);
                        }
                        if let Ok(mut imp_tf) = impostor_transforms.get_mut(imp_ent) {
                            let to_cam = camera_bevy - inst_gt.translation();
                            let horiz = Vec2::new(to_cam.x, to_cam.z);
                            if horiz.length_squared() > 1e-4 {
                                let world_rot = Quat::from_rotation_y(horiz.x.atan2(horiz.y));
                                imp_tf.rotation = inst_gt.rotation().inverse() * world_rot;
                            }
                        }
                    }
                    let changed = !matches!(
                        inst_comp.active_repr.as_ref(),
                        Some(InstanceRepresentation::Impostor(prev)) if prev == path
                    );
                    if changed {
                        inst_comp.active_repr =
                            Some(InstanceRepresentation::Impostor(path.to_owned()));
                    }
                }
                InstanceBatchSlot::HlodCluster(cluster_id) => {
                    root_vis.set_if_neq(Visibility::Hidden);
                    let want = Some(InstanceRepresentation::HlodCluster(cluster_id));
                    if inst_comp.active_repr != want {
                        inst_comp.active_repr = want;
                    }
                }
                InstanceBatchSlot::Culled => {
                    root_vis.set_if_neq(Visibility::Hidden);
                    if inst_comp.active_repr != Some(InstanceRepresentation::Culled) {
                        inst_comp.active_repr = Some(InstanceRepresentation::Culled);
                    }
                }
            }
        }

        for (hlod, mut vis) in &mut hlod_clusters {
            let want = if batches.hlod_clusters.contains(&hlod.cluster_id) {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            };
            vis.set_if_neq(want);
        }
    }

    state.last_batches = batches;
}

/// Read a static `.glb` from the VFS into Bevy meshes + PBR materials (empty on any error).
pub fn load_glb_parts(
    vfs: &etgold_vfs::Vfs,
    path: &str,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
) -> Vec<(Handle<Mesh>, Handle<StandardMaterial>)> {
    let Some(scene) = read_glb_scene(vfs, path) else {
        return Vec::new();
    };
    let mats: Vec<Handle<StandardMaterial>> = scene
        .materials
        .iter()
        .map(|m| materials.add(glb_standard_material(m)))
        .collect();
    let default_mat = materials.add(StandardMaterial::default());
    scene
        .primitives
        .iter()
        .map(|prim| {
            let mesh = crate::render::models::glb_primitive_to_bevy_mesh(prim);
            let mat = prim
                .material
                .and_then(|i| mats.get(i).cloned())
                .unwrap_or_else(|| default_mat.clone());
            (meshes.add(mesh), mat)
        })
        .collect()
}

/// Parse a `.glb` from the VFS and convert it to id Tech 3 axes (`None`, logged, on error).
#[must_use]
pub fn read_glb_scene(vfs: &etgold_vfs::Vfs, path: &str) -> Option<etgold_models::GlbScene> {
    let bytes = match vfs.read_bytes(path) {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::debug!(%path, %err, "glb not found");
            return None;
        }
    };
    match etgold_models::GlbScene::from_bytes(&bytes, &etgold_models::GlbLimits::default()) {
        Ok(mut scene) => {
            scene.convert_to_id_tech_axes();
            Some(scene)
        }
        Err(err) => {
            tracing::warn!(%path, %err, "failed to parse glb");
            None
        }
    }
}

/// Untextured PBR material from a glTF material's factors.
#[must_use]
pub fn glb_standard_material(m: &etgold_models::GlbMaterial) -> StandardMaterial {
    let c = m.base_color_factor;
    StandardMaterial {
        base_color: Color::srgba(c[0], c[1], c[2], c[3]),
        metallic: m.metallic_factor,
        perceptual_roughness: m.roughness_factor,
        double_sided: m.double_sided,
        cull_mode: (!m.double_sided).then_some(bevy::render::render_resource::Face::Back),
        ..default()
    }
}

#[cfg(test)]
mod tests {
    use etgold_bsp::EgwLodEntry;

    use super::*;

    fn triangles(mesh: &Mesh) -> Vec<[Vec3; 3]> {
        let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("positions");
        };
        let Some(Indices::U32(idx)) = mesh.indices() else {
            panic!("u32 indices");
        };
        idx.as_chunks::<3>()
            .0
            .iter()
            .map(|t| [t[0], t[1], t[2]].map(|i| Vec3::from_array(pos[i as usize])))
            .collect()
    }

    #[test]
    fn terrain_tiles_face_up_so_the_ground_is_not_back_face_culled() {
        let tile = EgwHeightfieldTile {
            origin_xy: [0.0, 0.0],
            tile_size: 1024.0,
            resolution: 9,
            min_z: 0.0,
            max_z: 256.0,
            height_path: "maps/test/tile_0.ehf".to_owned(),
            splat_path: None,
            surface_flags: 0,
            material_layers: Vec::new(),
        };
        let data = EgwHeightfieldTileData {
            width: 9,
            height: 9,
            min_z: 0.0,
            max_z: 256.0,
            samples: vec![u16::MAX / 2; 81],
        };
        let mesh = build_terrain_tile_mesh(&tile, &data, 0, 0.0);
        let tris = triangles(&mesh);
        assert_eq!(tris.len(), 8 * 8 * 2);
        for [a, b, c] in tris {
            // Counter-clockwise front faces point up (+Y in Bevy).
            assert!((b - a).cross(c - a).y > 0.0);
        }
    }

    #[test]
    fn cover_brush_hulls_are_closed_with_outward_faces() {
        let mins = [-64.0, -32.0, 0.0];
        let maxs = [64.0, 32.0, 48.0];
        let brush = etgold_bsp::EgwCollisionBrush {
            mins,
            maxs,
            contents: 1,
            planes: Vec::new(),
        };
        let mesh = brush_mesh(&brush).expect("box hull");
        let tris = triangles(&mesh);
        assert_eq!(tris.len(), 12);
        let center = et_to_bevy_pos(Vec3::new(0.0, 0.0, 24.0));
        for [a, b, c] in tris {
            let normal = (b - a).cross(c - a);
            let face_center = (a + b + c) / 3.0;
            assert!(normal.dot(face_center - center) > 0.0, "face points inward");
        }
    }

    #[test]
    fn cdlod_level_scales_monotonically_and_builds_skirted_yup_mesh() {
        let budget = EgwRenderBudget::default();
        assert_eq!(select_cdlod_level(500.0, &budget), 0);
        assert_eq!(select_cdlod_level(4096.0, &budget), 1);
        assert_eq!(select_cdlod_level(9000.0, &budget), 2);
        assert_eq!(select_cdlod_level(100_000.0, &budget), MAX_CDLOD_LEVEL);

        let tile = EgwHeightfieldTile {
            origin_xy: [0.0, 0.0],
            tile_size: 1024.0,
            resolution: 9,
            min_z: 0.0,
            max_z: 256.0,
            height_path: "maps/test/tile_0.ehf".to_owned(),
            splat_path: None,
            surface_flags: 0,
            material_layers: Vec::new(),
        };
        let data = EgwHeightfieldTileData {
            width: 9,
            height: 9,
            min_z: 0.0,
            max_z: 256.0,
            samples: vec![u16::MAX / 2; 81],
        };
        let mesh_lod0 = build_terrain_tile_mesh(&tile, &data, 0, DEFAULT_TERRAIN_SKIRT_DEPTH);
        let mesh_lod1 = build_terrain_tile_mesh(&tile, &data, 1, DEFAULT_TERRAIN_SKIRT_DEPTH);
        assert!(mesh_lod0.count_vertices() > mesh_lod1.count_vertices());
        // Verify Z-up height ~128 mapped cleanly to Bevy +Y ~128.
        let pos_attr = mesh_lod0
            .attribute(Mesh::ATTRIBUTE_POSITION)
            .expect("positions");
        let bevy::mesh::VertexAttributeValues::Float32x3(verts) = pos_attr else {
            panic!("expected Float32x3 positions");
        };
        assert!((verts[0][1] - 128.0).abs() < 1.0);
    }

    #[test]
    fn instance_lod_hlod_portal_culling_and_fairness_occluder_rule() {
        let budget = EgwRenderBudget {
            cosmetic_cull_distance: 8000.0,
            min_occluder_distance: 16_000.0,
            hlod_switch_distance: 4000.0,
            impostor_switch_distance: 6000.0,
            ..Default::default()
        };

        let instances = vec![
            // Cosmetic prop far away (10,000 units) -> culled on Low budget.
            EgwInstance {
                model_path: "models/crate.glb".to_owned(),
                origin: [10_000.0, 0.0, 0.0],
                angles_deg: [0.0; 3],
                scale: 1.0,
                hlod_cluster: None,
                gameplay_occluder: false,
                portal_area: -1,
                lod_models: Vec::new(),
            },
            // Gameplay occluder at 10,000 units -> MUST still render due to fairness rule!
            EgwInstance {
                model_path: "models/hedge_wall.glb".to_owned(),
                origin: [10_000.0, 0.0, 0.0],
                angles_deg: [0.0; 3],
                scale: 1.0,
                hlod_cluster: None,
                gameplay_occluder: true,
                portal_area: -1,
                lod_models: Vec::new(),
            },
            // Building at 5,000 units with HLOD cluster 7 -> promotes to HLOD cluster 7.
            EgwInstance {
                model_path: "models/house.glb".to_owned(),
                origin: [5_000.0, 0.0, 0.0],
                angles_deg: [0.0; 3],
                scale: 1.0,
                hlod_cluster: Some(7),
                gameplay_occluder: true,
                portal_area: 1,
                lod_models: vec![EgwLodEntry {
                    max_distance: 2000.0,
                    model_path: "models/house_lod1.glb".to_owned(),
                }],
            },
            // Indoor prop in invisible portal area 2 -> culled by CPU portal fallback.
            EgwInstance {
                model_path: "models/table.glb".to_owned(),
                origin: [200.0, 0.0, 0.0],
                angles_deg: [0.0; 3],
                scale: 1.0,
                hlod_cluster: None,
                gameplay_occluder: false,
                portal_area: 2,
                lod_models: Vec::new(),
            },
        ];

        let visible_areas = HashSet::from([1]);
        let batches =
            cull_and_batch_instances(&instances, Vec3::ZERO, None, Some(&visible_areas), &budget);
        assert_eq!(batches.culled_count, 2);
        assert!(batches.mesh_batches.contains_key("models/hedge_wall.glb"));
        assert!(batches.hlod_clusters.contains(&7));
    }

    fn test_manifest(tiles: Vec<EgwHeightfieldTile>, instances: Vec<EgwInstance>) -> EgwManifest {
        EgwManifest {
            version: etgold_bsp::EGW_FORMAT_VERSION,
            name: "test_world".to_owned(),
            world_mins: [-32_768.0, -32_768.0, -512.0],
            world_maxs: [32_768.0, 32_768.0, 4_096.0],
            navmesh_path: None,
            entity_string: String::new(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: etgold_bsp::EgwSunLight::default(),
            probe_volume: None,
            command_map: None,
            tiles,
            instances,
            collision_brushes: Vec::new(),
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
        }
    }

    #[test]
    fn egw_render_budget_tiers_and_server_view_limits_fairness() {
        let low = EgwRenderBudget::for_tier(HardwareTier::Low);
        let high = EgwRenderBudget::for_tier(HardwareTier::High);
        assert_eq!(low.min_occluder_distance, high.min_occluder_distance);
        assert!(low.max_resident_tiles < high.max_resident_tiles);
        assert!(low.min_cdlod_level > high.min_cdlod_level);
        assert!(low.impostor_switch_distance < high.impostor_switch_distance);

        // Server view floor raises occluder visibility on every tier; sv_fogDist caps cosmetic
        // draw distance.
        let limits = ServerViewLimits {
            min_view_dist: Some(20_000.0),
            fog_dist: Some(12_000.0),
        };
        let low_enforced = low.with_server_view_limits(limits);
        let high_enforced = high.with_server_view_limits(limits);
        assert_eq!(low_enforced.min_occluder_distance, 20_000.0);
        assert_eq!(high_enforced.min_occluder_distance, 20_000.0);
        assert!(low_enforced.cosmetic_cull_distance <= 12_000.0);
        assert!(high_enforced.cosmetic_cull_distance <= 12_000.0);
    }

    #[test]
    fn runtime_tile_streaming_rebuilds_cdlod_and_evicts_beyond_budget() {
        let make_tile = |ox: f32, idx: usize| {
            let tile = EgwHeightfieldTile {
                origin_xy: [ox, 0.0],
                tile_size: 1024.0,
                resolution: 9,
                min_z: 0.0,
                max_z: 256.0,
                height_path: format!("maps/test/tile_{idx}.ehf"),
                splat_path: None,
                surface_flags: 0,
                material_layers: Vec::new(),
            };
            let data = EgwHeightfieldTileData {
                width: 9,
                height: 9,
                min_z: 0.0,
                max_z: 256.0,
                samples: vec![u16::MAX / 2; 81],
            };
            (tile, data)
        };

        let tiles_with_data = vec![
            make_tile(0.0, 0),
            make_tile(5120.0, 1),
            make_tile(12_288.0, 2),
        ];
        let manifest = test_manifest(
            tiles_with_data.iter().map(|(t, _)| t.clone()).collect(),
            Vec::new(),
        );
        let egw_assets = std::sync::Arc::new(EgwWorldAssets {
            manifest: manifest.clone(),
            tiles: tiles_with_data,
        });

        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .insert_resource(crate::render::LoadedMapAssets {
                egw: Some(egw_assets),
                ..Default::default()
            })
            .insert_resource(EgwWorldRenderState {
                manifest: Some(manifest),
                budget: EgwRenderBudget {
                    max_resident_tiles: 2,
                    min_cdlod_level: 0,
                    cdlod_base_distance: 2048.0,
                    ..Default::default()
                },
                ..Default::default()
            })
            .add_systems(Update, update_egw_world_streaming_system);

        let cam = app
            .world_mut()
            .spawn((
                Camera3d::default(),
                GlobalTransform::from(Transform::from_translation(et_to_bevy_pos(Vec3::new(
                    512.0, 512.0, 128.0,
                )))),
            ))
            .id();

        let mut tile_entities = Vec::new();
        for idx in 0..3 {
            let placeholder = app
                .world_mut()
                .resource_mut::<Assets<Mesh>>()
                .add(empty_placeholder_mesh());
            let ent = app
                .world_mut()
                .spawn((
                    Mesh3d(placeholder),
                    Visibility::Inherited,
                    EgwTerrainTileEntity {
                        tile_index: idx,
                        current_lod: u32::MAX,
                    },
                ))
                .id();
            tile_entities.push(ent);
        }

        // Camera near tile 0: tile 0 at LOD 0, tile 1 at coarser LOD 1, tile 2 evicted & hidden.
        app.update();
        let t0 = app
            .world()
            .get::<EgwTerrainTileEntity>(tile_entities[0])
            .unwrap();
        let t1 = app
            .world()
            .get::<EgwTerrainTileEntity>(tile_entities[1])
            .unwrap();
        let t2 = app
            .world()
            .get::<EgwTerrainTileEntity>(tile_entities[2])
            .unwrap();
        assert_eq!(t0.current_lod, 0);
        assert!(t1.current_lod >= 1 && t1.current_lod <= MAX_CDLOD_LEVEL);
        assert_eq!(t2.current_lod, u32::MAX);
        assert_eq!(
            *app.world().get::<Visibility>(tile_entities[0]).unwrap(),
            Visibility::Inherited
        );
        assert_eq!(
            *app.world().get::<Visibility>(tile_entities[2]).unwrap(),
            Visibility::Hidden
        );

        // Move camera over tile 2: tile 2 streams back at LOD 0, tile 0 evicts & hides.
        *app.world_mut().get_mut::<GlobalTransform>(cam).unwrap() = GlobalTransform::from(
            Transform::from_translation(et_to_bevy_pos(Vec3::new(12_800.0, 512.0, 128.0))),
        );
        app.update();
        assert_eq!(
            app.world()
                .get::<EgwTerrainTileEntity>(tile_entities[2])
                .unwrap()
                .current_lod,
            0
        );
        assert_eq!(
            *app.world().get::<Visibility>(tile_entities[2]).unwrap(),
            Visibility::Inherited
        );
        assert_eq!(
            app.world()
                .get::<EgwTerrainTileEntity>(tile_entities[0])
                .unwrap()
                .current_lod,
            u32::MAX
        );
        assert_eq!(
            *app.world().get::<Visibility>(tile_entities[0]).unwrap(),
            Visibility::Hidden
        );
    }

    #[test]
    fn runtime_instance_lod_hlod_impostor_and_frustum_culling_system() {
        let instances = vec![
            // 0: Near prop with LOD1 at <= 1500 -> switches to LOD1 mesh child.
            EgwInstance {
                model_path: "models/crate.glb".to_owned(),
                origin: [1000.0, 0.0, 0.0],
                angles_deg: [0.0; 3],
                scale: 1.0,
                hlod_cluster: None,
                gameplay_occluder: false,
                portal_area: -1,
                lod_models: vec![EgwLodEntry {
                    max_distance: 1500.0,
                    model_path: "models/crate_lod1.glb".to_owned(),
                }],
            },
            // 1: Distant building in HLOD cluster 4 -> hides instance, shows HLOD cluster 4 proxy.
            EgwInstance {
                model_path: "models/barn.glb".to_owned(),
                origin: [5000.0, 0.0, 0.0],
                angles_deg: [0.0; 3],
                scale: 1.0,
                hlod_cluster: Some(4),
                gameplay_occluder: true,
                portal_area: -1,
                lod_models: Vec::new(),
            },
            // 2: Far cosmetic tree beyond impostor_switch_distance -> swaps to impostor billboard.
            EgwInstance {
                model_path: "models/pine.glb".to_owned(),
                origin: [7000.0, 0.0, 0.0],
                angles_deg: [0.0; 3],
                scale: 1.0,
                hlod_cluster: None,
                gameplay_occluder: false,
                portal_area: -1,
                lod_models: Vec::new(),
            },
            // 3: Far gameplay occluder beyond cosmetic_cull_distance -> MUST remain visible!
            EgwInstance {
                model_path: "models/hedge.glb".to_owned(),
                origin: [11_000.0, 0.0, 0.0],
                angles_deg: [0.0; 3],
                scale: 1.0,
                hlod_cluster: None,
                gameplay_occluder: true,
                portal_area: -1,
                lod_models: Vec::new(),
            },
        ];

        let manifest = test_manifest(Vec::new(), instances);
        let mut app = App::new();
        app.insert_resource(EgwWorldRenderState {
            manifest: Some(manifest),
            budget: EgwRenderBudget {
                hlod_switch_distance: 4000.0,
                impostor_switch_distance: 6000.0,
                cosmetic_cull_distance: 9000.0,
                min_occluder_distance: 16_000.0,
                ..Default::default()
            },
            ..Default::default()
        })
        .add_systems(Update, update_egw_world_instance_lod_system);

        app.world_mut().spawn((
            Camera3d::default(),
            GlobalTransform::from(Transform::from_translation(et_to_bevy_pos(Vec3::ZERO))),
        ));

        let hlod_proxy = app
            .world_mut()
            .spawn((Visibility::Hidden, EgwHlodClusterEntity { cluster_id: 4 }))
            .id();

        let crate_lod0 = app
            .world_mut()
            .spawn((Visibility::Inherited, EgwLodMeshPart))
            .id();
        let crate_lod1 = app
            .world_mut()
            .spawn((Visibility::Hidden, EgwLodMeshPart))
            .id();
        let crate_imp = app
            .world_mut()
            .spawn((Visibility::Hidden, Transform::IDENTITY, EgwImpostorQuad))
            .id();
        let crate_root = app
            .world_mut()
            .spawn((
                Visibility::Inherited,
                GlobalTransform::from(Transform::from_translation(et_to_bevy_pos(Vec3::new(
                    1000.0, 0.0, 0.0,
                )))),
                EgwInstanceEntity {
                    instance_index: 0,
                    active_repr: None,
                    lod_roots: HashMap::from([
                        ("models/crate.glb".to_owned(), crate_lod0),
                        ("models/crate_lod1.glb".to_owned(), crate_lod1),
                    ]),
                    impostor_entity: Some(crate_imp),
                },
            ))
            .id();

        let barn_root = app
            .world_mut()
            .spawn((
                Visibility::Inherited,
                GlobalTransform::from(Transform::from_translation(et_to_bevy_pos(Vec3::new(
                    5000.0, 0.0, 0.0,
                )))),
                EgwInstanceEntity {
                    instance_index: 1,
                    active_repr: None,
                    lod_roots: HashMap::new(),
                    impostor_entity: None,
                },
            ))
            .id();

        let pine_lod0 = app
            .world_mut()
            .spawn((Visibility::Inherited, EgwLodMeshPart))
            .id();
        let pine_imp = app
            .world_mut()
            .spawn((Visibility::Hidden, Transform::IDENTITY, EgwImpostorQuad))
            .id();
        let pine_root = app
            .world_mut()
            .spawn((
                Visibility::Inherited,
                GlobalTransform::from(Transform::from_translation(et_to_bevy_pos(Vec3::new(
                    7000.0, 0.0, 0.0,
                )))),
                EgwInstanceEntity {
                    instance_index: 2,
                    active_repr: None,
                    lod_roots: HashMap::from([("models/pine.glb".to_owned(), pine_lod0)]),
                    impostor_entity: Some(pine_imp),
                },
            ))
            .id();

        let hedge_lod0 = app
            .world_mut()
            .spawn((Visibility::Hidden, EgwLodMeshPart))
            .id();
        let hedge_root = app
            .world_mut()
            .spawn((
                Visibility::Hidden,
                GlobalTransform::from(Transform::from_translation(et_to_bevy_pos(Vec3::new(
                    11_000.0, 0.0, 0.0,
                )))),
                EgwInstanceEntity {
                    instance_index: 3,
                    active_repr: None,
                    lod_roots: HashMap::from([("models/hedge.glb".to_owned(), hedge_lod0)]),
                    impostor_entity: None,
                },
            ))
            .id();

        app.update();

        // 0: LOD1 child active, LOD0 + impostor hidden.
        assert_eq!(
            *app.world().get::<Visibility>(crate_root).unwrap(),
            Visibility::Inherited
        );
        assert_eq!(
            *app.world().get::<Visibility>(crate_lod0).unwrap(),
            Visibility::Hidden
        );
        assert_eq!(
            *app.world().get::<Visibility>(crate_lod1).unwrap(),
            Visibility::Inherited
        );
        assert_eq!(
            *app.world().get::<Visibility>(crate_imp).unwrap(),
            Visibility::Hidden
        );

        // 1: Barn promoted to HLOD cluster 4 -> barn hidden, HLOD proxy visible.
        assert_eq!(
            *app.world().get::<Visibility>(barn_root).unwrap(),
            Visibility::Hidden
        );
        assert_eq!(
            *app.world().get::<Visibility>(hlod_proxy).unwrap(),
            Visibility::Inherited
        );

        // 2: Pine swapped to impostor quad -> LOD0 hidden, impostor visible & camera-oriented.
        assert_eq!(
            *app.world().get::<Visibility>(pine_root).unwrap(),
            Visibility::Inherited
        );
        assert_eq!(
            *app.world().get::<Visibility>(pine_lod0).unwrap(),
            Visibility::Hidden
        );
        assert_eq!(
            *app.world().get::<Visibility>(pine_imp).unwrap(),
            Visibility::Inherited
        );
        assert_ne!(
            app.world().get::<Transform>(pine_imp).unwrap().rotation,
            Quat::IDENTITY
        );

        // 3: Gameplay occluder at 11,000 units remains visible despite cosmetic_cull_distance
        // of 9,000.
        assert_eq!(
            *app.world().get::<Visibility>(hedge_root).unwrap(),
            Visibility::Inherited
        );
        assert_eq!(
            *app.world().get::<Visibility>(hedge_lod0).unwrap(),
            Visibility::Inherited
        );
    }

    fn write_png_file(path: &std::path::Path, rgba: &image::RgbaImage) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create parent dirs");
        }
        let mut cursor = std::io::Cursor::new(Vec::new());
        rgba.write_to(&mut cursor, image::ImageFormat::Png)
            .expect("encode png");
        std::fs::write(path, cursor.into_inner()).expect("write png");
    }

    fn build_synthetic_prefab_bsp_bytes() -> Vec<u8> {
        use etgold_bsp::{BSP_MAGIC, BSP_VERSION, LUMP_COUNT, LumpKind};

        let mut lumps: [Vec<u8>; LUMP_COUNT] = std::array::from_fn(|_| Vec::new());

        // Shaders (72 bytes): 1 solid shader.
        let mut sh = vec![0u8; 72];
        let name = b"textures/prefab/wall";
        sh[..name.len()].copy_from_slice(name);
        sh[68..72].copy_from_slice(&(etgold_physics::CONTENTS_SOLID as i32).to_le_bytes());
        lumps[LumpKind::Shaders as usize] = sh;

        // Models (40 bytes): 1 world model covering [-32,-32,0]..[32,32,64], 1 face, 0 brushes.
        let mut mdl = Vec::with_capacity(40);
        for v in [-32.0f32, -32.0, 0.0, 32.0, 32.0, 64.0] {
            mdl.extend_from_slice(&v.to_le_bytes());
        }
        for i in [0i32, 1, 0, 0] {
            mdl.extend_from_slice(&i.to_le_bytes());
        }
        lumps[LumpKind::Models as usize] = mdl;

        // DrawVerts (4 verts * 44 bytes): quad at z = 64 facing +Z.
        let mut verts = Vec::with_capacity(4 * 44);
        let pts = [
            ([-32.0f32, -32.0, 64.0], [0.0f32, 0.0]),
            ([32.0, -32.0, 64.0], [1.0, 0.0]),
            ([32.0, 32.0, 64.0], [1.0, 1.0]),
            ([-32.0, 32.0, 64.0], [0.0, 1.0]),
        ];
        for (p, uv) in pts {
            for f in p {
                verts.extend_from_slice(&f.to_le_bytes());
            }
            for f in uv {
                verts.extend_from_slice(&f.to_le_bytes());
            }
            for f in [0.0f32, 0.0] {
                verts.extend_from_slice(&f.to_le_bytes());
            }
            for f in [0.0f32, 0.0, 1.0] {
                verts.extend_from_slice(&f.to_le_bytes());
            }
            verts.extend_from_slice(&[255u8, 255, 255, 255]);
        }
        lumps[LumpKind::DrawVerts as usize] = verts;

        // DrawIndexes (6 * 4 bytes): 2 triangles.
        let mut idx = Vec::with_capacity(24);
        for i in [0i32, 1, 2, 0, 2, 3] {
            idx.extend_from_slice(&i.to_le_bytes());
        }
        lumps[LumpKind::DrawIndexes as usize] = idx;

        // Faces (104 bytes): Planar face (face_type = 1) using verts 0..4 and idx 0..6.
        let mut face = vec![0u8; 104];
        face[0..4].copy_from_slice(&0i32.to_le_bytes()); // shader_num
        face[4..8].copy_from_slice(&(-1i32).to_le_bytes()); // fog_num
        face[8..12].copy_from_slice(&1i32.to_le_bytes()); // FaceType::Planar
        face[12..16].copy_from_slice(&0i32.to_le_bytes()); // first_vert
        face[16..20].copy_from_slice(&4i32.to_le_bytes()); // num_verts
        face[20..24].copy_from_slice(&0i32.to_le_bytes()); // first_index
        face[24..28].copy_from_slice(&6i32.to_le_bytes()); // num_indexes
        face[28..32].copy_from_slice(&(-1i32).to_le_bytes()); // lightmap_num
        lumps[LumpKind::Faces as usize] = face;

        let mut out = Vec::new();
        out.extend_from_slice(&BSP_MAGIC);
        out.extend_from_slice(&BSP_VERSION.to_le_bytes());
        let dir_start = out.len();
        out.resize(dir_start + LUMP_COUNT * 8, 0);
        for kind in LumpKind::ALL {
            let payload = &lumps[kind as usize];
            let offset = out.len() as i32;
            let length = payload.len() as i32;
            let entry = dir_start + (kind as usize) * 8;
            out[entry..entry + 4].copy_from_slice(&offset.to_le_bytes());
            out[entry + 4..entry + 8].copy_from_slice(&length.to_le_bytes());
            out.extend_from_slice(payload);
        }
        out
    }

    fn temp_vfs_dir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!(
            "etgold_egw_render_{tag}_{}_{}",
            std::process::id(),
            nanos
        ))
    }

    #[test]
    fn spawn_egw_world_applies_manifest_sun_light_and_tier_budget() {
        let mut manifest = test_manifest(Vec::new(), Vec::new());
        manifest.sun = EgwSunLight {
            direction: [0.0, 0.0, -1.0],
            color: [0.8, 0.6, 0.4],
            intensity: 2.5,
            ambient: [0.1, 0.2, 0.3],
        };
        let egw_assets = std::sync::Arc::new(EgwWorldAssets {
            manifest,
            tiles: Vec::new(),
        });

        let settings = RenderSettings::with_preset(VisualPreset::Classic);
        let expected_budget = settings.native_tier_settings(HardwareTier::Low).egw;
        let default_hp = HardwareProfileState::default();
        let low_hp = HardwareProfileState {
            recommendation: crate::hardware_profile::HardwareRecommendation {
                tier: HardwareTier::Low,
                ..default_hp.recommendation
            },
            ..default_hp
        };

        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Image>>()
            .init_resource::<EgwWorldRenderState>()
            .init_resource::<ClearColor>()
            .init_resource::<GlobalAmbientLight>()
            .insert_resource(settings)
            .insert_resource(low_hp)
            .insert_resource(crate::render::LoadedMapAssets {
                egw: Some(egw_assets),
                ..Default::default()
            })
            .add_systems(Update, spawn_egw_world_system);
        app.update();

        let state = app.world().resource::<EgwWorldRenderState>();
        assert_eq!(state.budget, expected_budget);

        let mut sun_q = app
            .world_mut()
            .query::<(&DirectionalLight, &Transform, &MapSunLight)>();
        let (dl, tf, meta) = sun_q
            .iter(app.world())
            .next()
            .expect("directional sun spawned");
        assert!((meta.base_illuminance - 4_000.0).abs() < 1e-3);
        let lin = dl.color.to_linear();
        assert!((lin.red - 0.8).abs() < 1e-4);
        assert!((lin.green - 0.6).abs() < 1e-4);
        assert!((lin.blue - 0.4).abs() < 1e-4);
        // Incoming [0, 0, -1] (straight down in Z-up) points -Y in Bevy Y-up.
        assert!(tf.forward().y < -0.99);
    }

    #[test]
    fn spawn_egw_world_loads_terrain_splat_and_materials_with_fallback() {
        let root = temp_vfs_dir("terrain_splat");
        let etmain = root.join("etmain");
        write_png_file(
            &etmain.join("maps/test/tile_0_splat.png"),
            &image::RgbaImage::from_pixel(16, 16, image::Rgba([255, 0, 0, 255])),
        );
        write_png_file(
            &etmain.join("textures/test/dirt.png"),
            &image::RgbaImage::from_pixel(16, 16, image::Rgba([140, 100, 60, 255])),
        );
        write_png_file(
            &etmain.join("textures/test/dirt_n.png"),
            &image::RgbaImage::from_pixel(16, 16, image::Rgba([128, 128, 255, 255])),
        );
        let vfs = std::sync::Arc::new(
            etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, &root, "etmain"))
                .expect("mount vfs"),
        );

        let tile0 = EgwHeightfieldTile {
            origin_xy: [0.0, 0.0],
            tile_size: 1024.0,
            resolution: 5,
            min_z: 0.0,
            max_z: 128.0,
            height_path: "maps/test/tile_0.ehf".to_owned(),
            splat_path: Some("maps/test/tile_0_splat.png".to_owned()),
            surface_flags: 0,
            material_layers: vec!["terrain/dirt".to_owned()],
        };
        let tile1 = EgwHeightfieldTile {
            origin_xy: [1024.0, 0.0],
            tile_size: 1024.0,
            resolution: 5,
            min_z: 0.0,
            max_z: 128.0,
            height_path: "maps/test/tile_1.ehf".to_owned(),
            splat_path: None,
            surface_flags: 0,
            material_layers: vec!["terrain/missing".to_owned()],
        };
        let data = EgwHeightfieldTileData {
            width: 5,
            height: 5,
            min_z: 0.0,
            max_z: 128.0,
            samples: vec![0; 25],
        };
        let mut manifest = test_manifest(vec![tile0.clone(), tile1.clone()], Vec::new());
        manifest.materials = vec![EgwMaterialRef {
            name: "terrain/dirt".to_owned(),
            ktx2_path: None,
            fallback_path: "textures/test/dirt.png".to_owned(),
            normal_ktx2_path: None,
            normal_fallback_path: Some("textures/test/dirt_n.png".to_owned()),
        }];
        let egw_assets = std::sync::Arc::new(EgwWorldAssets {
            manifest,
            tiles: vec![(tile0, data.clone()), (tile1, data)],
        });

        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Image>>()
            .init_resource::<EgwWorldRenderState>()
            .init_resource::<ClearColor>()
            .insert_resource(crate::render::MapVfsResource {
                vfs,
                shaders: std::sync::Arc::new(etgold_shader::ShaderLibrary::default()),
            })
            .insert_resource(crate::render::LoadedMapAssets {
                egw: Some(egw_assets),
                ..Default::default()
            })
            .add_systems(Update, spawn_egw_world_system);
        app.update();

        let mut tile_q = app.world_mut().query::<(
            &EgwTerrainTileEntity,
            &Mesh3d,
            &MeshMaterial3d<StandardMaterial>,
        )>();
        let mats = app.world().resource::<Assets<StandardMaterial>>();
        let meshes = app.world().resource::<Assets<Mesh>>();
        let mut seen = [false; 2];
        for (te, m3d, mm) in tile_q.iter(app.world()) {
            let mat = mats.get(&mm.0).expect("tile material");
            let mesh = meshes.get(&m3d.0).expect("tile mesh");
            assert!(mat.base_color_texture.is_some());
            if te.tile_index == 0 {
                seen[0] = true;
                assert!(
                    mat.normal_map_texture.is_some(),
                    "tile 0 must bind normal map from manifest.materials"
                );
                assert!(
                    mesh.attribute(Mesh::ATTRIBUTE_TANGENT).is_some(),
                    "tile 0 with normal map must carry tangents"
                );
            } else if te.tile_index == 1 {
                seen[1] = true;
                assert!(
                    mat.normal_map_texture.is_none(),
                    "tile 1 missing material falls back to procedural detail"
                );
            }
        }
        assert_eq!(seen, [true, true]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn spawn_egw_world_attaches_bsp_prefabs_and_skips_missing_gracefully() {
        let root = temp_vfs_dir("bsp_prefabs");
        let etmain = root.join("etmain");
        std::fs::create_dir_all(etmain.join("maps/prefabs")).expect("create prefabs dir");
        std::fs::write(
            etmain.join("maps/prefabs/bunker.bsp"),
            build_synthetic_prefab_bsp_bytes(),
        )
        .expect("write prefab bsp");

        let mut manifest = test_manifest(Vec::new(), Vec::new());
        manifest.bsp_prefabs = vec![
            etgold_bsp::EgwBspPrefab {
                bsp_path: "maps/prefabs/bunker.bsp".to_owned(),
                origin: [1024.0, -512.0, 64.0],
                angles_deg: [0.0, 90.0, 0.0],
                portal_area: 2,
            },
            etgold_bsp::EgwBspPrefab {
                bsp_path: "maps/prefabs/missing.bsp".to_owned(),
                origin: [0.0, 0.0, 0.0],
                angles_deg: [0.0, 0.0, 0.0],
                portal_area: -1,
            },
        ];
        std::fs::write(
            etmain.join("maps/prefab_map.egw"),
            manifest.to_manifest_string().expect("serialize egw"),
        )
        .expect("write egw");
        let vfs = std::sync::Arc::new(
            etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, &root, "etmain"))
                .expect("mount vfs"),
        );

        let (egw_assets, world) = load_egw_world(&vfs, "prefab_map").expect("load_egw_world");
        assert_eq!(world.bsp_prefab_count(), 1);

        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Image>>()
            .init_resource::<EgwWorldRenderState>()
            .init_resource::<ClearColor>()
            .insert_resource(crate::render::MapVfsResource {
                vfs,
                shaders: std::sync::Arc::new(etgold_shader::ShaderLibrary::default()),
            })
            .insert_resource(crate::render::LoadedMapAssets {
                egw: Some(std::sync::Arc::new(egw_assets)),
                ..Default::default()
            })
            .add_systems(Update, spawn_egw_world_system);
        app.update();

        let mut prefab_q = app
            .world_mut()
            .query::<(&EgwBspPrefabEntity, &Transform, &Children)>();
        let spawned: Vec<_> = prefab_q.iter(app.world()).collect();
        assert_eq!(
            spawned.len(),
            1,
            "missing prefab skipped, valid prefab spawned"
        );
        let (prefab_comp, tf, children) = spawned[0];
        assert_eq!(prefab_comp.prefab_index, 0);
        assert_eq!(prefab_comp.portal_area, 2);
        assert!(!children.is_empty());
        assert!((tf.translation - et_to_bevy_pos(Vec3::new(1024.0, -512.0, 64.0))).length() < 1e-3);
        let expected_rot =
            crate::render::vehicles::et_model_angles_to_bevy_quat(Vec3::new(0.0, 90.0, 0.0));
        assert!(tf.rotation.angle_between(expected_rot) < 1e-4);

        let _ = std::fs::remove_dir_all(&root);
    }
}
