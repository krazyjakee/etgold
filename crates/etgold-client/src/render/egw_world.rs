//! ETGold World (`.egw`) large-map renderer: streamed CDLOD / geoclipmap terrain mesh generation,
//! instanced glTF prop LOD & HLOD cluster batching, and GPU-occlusion / CPU portal+frustum
//! visibility culling (issue #52, plan §5 & §6.2).
//!
//! Converts native id Tech 3 **Z-up `f32`** coordinates into Bevy **Y-up** strictly at the render
//! boundary via [`crate::render::coords`].

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use bevy::asset::RenderAssetUsages;
use bevy::camera::primitives::Frustum;
use bevy::image::{ImageAddressMode, ImageSampler, ImageSamplerDescriptor};
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::tasks::ComputeTaskPool;
use etgold_bsp::{
    BspMap, DEFAULT_PATCH_SUBDIVISIONS, EgwHeightfieldCutoutMask, EgwHeightfieldTile,
    EgwHeightfieldTileData, EgwInstance, EgwManifest, EgwMaterialRef, EgwSkybox3d, EgwSunLight,
    EgwSurfaceTable, FaceType, tessellate_patch,
};
use etgold_cvar::InfoString;
use etgold_net::ConnectionState;
use etgold_net::systeminfo::{ServerViewLimits, parse_systeminfo_view_limits};

use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::bsp_loader::{decode_rgba, decode_rgba_from_vfs};
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_normal, et_to_bevy_pos};
use crate::render::freecam::{
    DEFAULT_CAMERA_FAR, FreeCamController, perspective_far, set_perspective_far,
};
use crate::render::image_quality::build_texture_image_from_raw;
use crate::render::lighting::{
    MapEntity, MapSunLight, sun_render_layers, sun_transform_from_zup_dir,
};
use crate::render::presets::{RenderSettings, VisualPreset};

pub mod async_terrain;
pub mod atmosphere;
pub mod gpu_culling;
pub mod grass;
pub mod impostor;
pub mod lod;
pub mod probes;
pub mod props;
pub mod stock;
pub mod terrain_material;
pub mod terrain_normals;
pub mod terrain_quadtree;
pub mod water;

pub use async_terrain::{AsyncTerrainRebuildQueue, MAX_TERRAIN_COMMITS_PER_FRAME};
pub use gpu_culling::{EgwScatterChunkEntity, EgwScatterStats};
pub use lod::{
    CameraStreamingGate, EgwInstanceLodFrame, EgwInstanceLodStats, EgwInstanceLodTable,
    InstanceLodChoice, select_cdlod_level_with_hysteresis, select_initial_resident_tiles,
    select_instance_lod_choice,
};
pub use probes::{EgwProbeGridState, EgwProbeLit};
pub use water::{EgwWaterState, EgwWaterSurface};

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
    /// Draw distance for props with a cheap far representation (`lod_models` or an HLOD
    /// cluster): their coarsest LOD stays drawn out to here (`0` = `cosmetic_cull_distance`), so
    /// big worlds don't pop props inside the visible aerial haze (#85).
    pub lod_prop_cull_distance: f32,
    /// Cosmetic props whose bounding radius subtends less than this (radius / distance) cull as
    /// sub-pixel clutter (`0` disables).
    pub min_prop_view_angle: f32,
    /// Partial, never-opaque aerial-perspective haze showing the whole world (`false`: a dense
    /// linear haze turning opaque where cosmetic props cull, for `Low` / `Software` and whenever
    /// the server enforces `sv_fogDist`).
    pub aerial_haze: bool,
    /// Use baked GPU hemi-octahedral impostors (and spatially chunked impostor batches) beyond
    /// `impostor_switch_distance` even for props that have `lod_models` (#139).
    pub octahedral_impostors: bool,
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
        }
    }
}

impl EgwRenderBudget {
    /// Per-tier ETGold World render budget calibrated for 2012 `Low` through modern `High`
    /// hardware (plan §6.1–§6.2, #54, #139).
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
                impostor_switch_distance: 10_000.0,
                cosmetic_cull_distance: 28_000.0,
                min_occluder_distance: 16_000.0,
                lod_prop_cull_distance: 96_000.0,
                min_prop_view_angle: 0.0012,
                aerial_haze: true,
                octahedral_impostors: true,
            },
            HardwareTier::Mid => Self {
                max_resident_tiles: 32,
                min_cdlod_level: 0,
                cdlod_base_distance: 2048.0,
                hlod_switch_distance: 8192.0,
                impostor_switch_distance: 8_000.0,
                cosmetic_cull_distance: 20_000.0,
                min_occluder_distance: 16_000.0,
                lod_prop_cull_distance: 72_000.0,
                min_prop_view_angle: 0.002,
                aerial_haze: true,
                octahedral_impostors: true,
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
                lod_prop_cull_distance: 48_000.0,
                min_prop_view_angle: 0.003,
                aerial_haze: false,
                octahedral_impostors: true,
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
            },
        }
    }

    /// Enforce server-mandated view distance and fog bounds from `CS_SYSTEMINFO`
    /// (`sv_minViewDist`, `sv_fogDist`; fairness rule §6.2, #54).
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
    build_terrain_tile_mesh_in_world(tile, data, cdlod_level, skirt_depth, &[])
}

/// [`build_terrain_tile_mesh`] with border normals taken through the neighbouring tiles of
/// `world_tiles` ([`terrain_normals::world_terrain_normal`]), so adjacent tiles share identical
/// normals along their common edge and no lighting seam shows at tile boundaries (#85).
#[must_use]
pub fn build_terrain_tile_mesh_in_world(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    cdlod_level: u32,
    skirt_depth: f32,
    world_tiles: &[(EgwHeightfieldTile, EgwHeightfieldTileData)],
) -> Mesh {
    build_terrain_tile_mesh_with_cutout(tile, data, cdlod_level, skirt_depth, world_tiles, None)
}

/// [`build_terrain_tile_mesh_in_world`] with an optional `ECM1` heightfield cutout mask so
/// punched underground bunker and tunnel entrance cells emit zero terrain triangles or skirt
/// curtains (#154).
#[must_use]
pub fn build_terrain_tile_mesh_with_cutout(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    cdlod_level: u32,
    skirt_depth: f32,
    world_tiles: &[(EgwHeightfieldTile, EgwHeightfieldTileData)],
    cutout_mask: Option<&EgwHeightfieldCutoutMask>,
) -> Mesh {
    build_terrain_tile_mesh_core(
        tile,
        data,
        cdlod_level,
        skirt_depth,
        TerrainTileStyle {
            uv_repeat: 1.0,
            tangents: false,
            biome_tint: false,
        },
        world_tiles,
        cutout_mask,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_terrain_tile_mesh_core(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    cdlod_level: u32,
    skirt_depth: f32,
    style: TerrainTileStyle,
    world_tiles: &[(EgwHeightfieldTile, EgwHeightfieldTileData)],
    cutout_mask: Option<&EgwHeightfieldCutoutMask>,
) -> Mesh {
    let stride = (1u32 << cdlod_level.min(MAX_CDLOD_LEVEL)).max(1);
    let w = data.width.max(2);
    let h = data.height.max(2);

    let cols = grid_indices(w, stride);
    let rows = grid_indices(h, stride);
    let nx = cols.len();
    let ny = rows.len();
    let uv_repeat = if style.uv_repeat.is_finite() && style.uv_repeat > 0.0 {
        style.uv_repeat
    } else {
        1.0
    };

    let grid_verts = nx * ny;
    let skirt_verts = if skirt_depth > 0.0 { 2 * (nx + ny) } else { 0 };
    let total_verts = grid_verts + skirt_verts;
    let mut heights: Vec<f32> = if style.tangents {
        Vec::with_capacity(grid_verts)
    } else {
        Vec::new()
    };
    let mut positions: Vec<[f32; 3]> = Vec::with_capacity(total_verts);
    let mut normals: Vec<[f32; 3]> = Vec::with_capacity(total_verts);
    let mut uvs: Vec<[f32; 2]> = Vec::with_capacity(total_verts);
    let mut indices: Vec<u32> = Vec::with_capacity((nx - 1) * (ny - 1) * 6 + skirt_verts * 6);

    for &iy in &rows {
        let v = iy as f32 / (h - 1) as f32;
        let wy = tile.origin_xy[1] + v * tile.tile_size;
        for &ix in &cols {
            let u = ix as f32 / (w - 1) as f32;
            let wx = tile.origin_xy[0] + u * tile.tile_size;
            let wz = data.sample_height_at_uv(u, v);
            if style.tangents {
                heights.push(wz);
            }
            let et_pos = Vec3::new(wx, wy, wz);
            let et_norm = terrain_normals::world_terrain_normal(tile, data, u, v, world_tiles);
            positions.push(et_to_bevy_pos(et_pos).to_array());
            normals.push(et_to_bevy_normal(et_norm).to_array());
            uvs.push([u * uv_repeat, v * uv_repeat]);
        }
    }

    let mut tangents = style.tangents.then(|| {
        let step_x = tile.tile_size / ((nx - 1).max(1) as f32);
        let step_y = tile.tile_size / ((ny - 1).max(1) as f32);
        async_terrain::compute_analytic_heightfield_tangents(&heights, nx, ny, step_x, step_y)
    });
    let mut colors = style
        .biome_tint
        .then(|| async_terrain::compute_terrain_vertex_colors_slice(&positions, &normals));

    let quad_cutout = |r: usize, c: usize| -> bool {
        cutout_mask
            .is_some_and(|m| is_terrain_quad_cutout(m, cols[c], cols[c + 1], rows[r], rows[r + 1]))
    };

    for r in 0..(ny - 1) {
        for c in 0..(nx - 1) {
            if quad_cutout(r, c) {
                continue;
            }
            let i00 = (r * nx + c) as u32;
            let i10 = i00 + 1;
            let i01 = ((r + 1) * nx + c) as u32;
            let i11 = i01 + 1;
            // Counter-clockwise seen from above (+Y in Bevy), so the ground faces up.
            indices.extend_from_slice(&[i00, i10, i01, i10, i11, i01]);
        }
    }

    // Add outward-wound border skirt strips so adjacent tiles with different CDLOD levels never
    // crack while keeping hardware backface culling enabled (#119, #154).
    if skirt_depth > 0.0 {
        if cutout_mask.is_some() {
            let south_skip: Vec<bool> = (0..(nx - 1)).map(|c| quad_cutout(0, c)).collect();
            let north_skip: Vec<bool> = (0..(nx - 1))
                .rev()
                .map(|c| quad_cutout(ny - 2, c))
                .collect();
            let west_skip: Vec<bool> = (0..(ny - 1)).rev().map(|r| quad_cutout(r, 0)).collect();
            let east_skip: Vec<bool> = (0..(ny - 1)).map(|r| quad_cutout(r, nx - 2)).collect();
            async_terrain::append_outward_terrain_skirts_masked(
                nx,
                ny,
                skirt_depth,
                Some([&south_skip, &north_skip, &west_skip, &east_skip]),
                &mut positions,
                &mut normals,
                &mut uvs,
                tangents.as_mut(),
                colors.as_mut(),
                &mut indices,
            );
        } else {
            async_terrain::append_outward_terrain_skirts(
                nx,
                ny,
                skirt_depth,
                &mut positions,
                &mut normals,
                &mut uvs,
                tangents.as_mut(),
                colors.as_mut(),
                &mut indices,
            );
        }
    }

    let vertex_count = positions.len();
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    if let Some(tangents) = tangents {
        mesh.insert_attribute(Mesh::ATTRIBUTE_TANGENT, tangents);
    }
    if let Some(colors) = colors {
        mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    }
    mesh.insert_indices(props::compact_indices(vertex_count, indices));
    mesh
}

fn is_terrain_quad_cutout(
    mask: &EgwHeightfieldCutoutMask,
    cx0: u32,
    cx1: u32,
    cy0: u32,
    cy1: u32,
) -> bool {
    let x_end = cx1.max(cx0 + 1).min(mask.cells_x());
    let y_end = cy1.max(cy0 + 1).min(mask.cells_y());
    for cy in cy0..y_end {
        for cx in cx0..x_end {
            if mask.is_cell_cutout(cx, cy) {
                return true;
            }
        }
    }
    false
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

/// Model path drawn for mesh `level` of `instance` (`0` = primary, `k` = `lod_models[k - 1]`).
#[must_use]
pub fn instance_level_model_path(instance: &EgwInstance, level: u16) -> &str {
    usize::from(level)
        .checked_sub(1)
        .and_then(|k| instance.lod_models.get(k))
        .map_or(instance.model_path.as_str(), |lod| lod.model_path.as_str())
}

/// Select the representation for `instance` at `distance` Quake units from the camera, honoring the
/// §6.2 fairness rule (occluder-tagged instances never cull closer than
/// `budget.min_occluder_distance`). String-keyed convenience over
/// [`select_instance_lod_choice`] (the per-frame pass never allocates paths).
#[must_use]
pub fn select_instance_representation(
    instance: &EgwInstance,
    distance: f32,
    budget: &EgwRenderBudget,
) -> InstanceRepresentation {
    match select_instance_lod_choice(instance, distance, budget) {
        InstanceLodChoice::Culled => InstanceRepresentation::Culled,
        InstanceLodChoice::HlodCluster(cluster) => InstanceRepresentation::HlodCluster(cluster),
        InstanceLodChoice::Impostor => {
            InstanceRepresentation::Impostor(instance.model_path.clone())
        }
        InstanceLodChoice::Mesh(level) => {
            InstanceRepresentation::Mesh(instance_level_model_path(instance, level).to_owned())
        }
    }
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

/// Cached parsed [`ServerViewLimits`] keyed on the raw `CS_SYSTEMINFO` string so `.egw`
/// streaming never calls `InfoString::parse` every render frame (#104).
#[derive(Debug, Default)]
struct EgwServerViewLimitsCache {
    last_raw: Option<String>,
    limits: ServerViewLimits,
    #[cfg(test)]
    parse_count: usize,
}

impl EgwServerViewLimitsCache {
    fn resolve(&mut self, raw_systeminfo: &str) -> ServerViewLimits {
        if self.last_raw.as_deref() == Some(raw_systeminfo) {
            return self.limits;
        }
        let info = InfoString::parse(raw_systeminfo);
        let limits = parse_systeminfo_view_limits(&info);
        match &mut self.last_raw {
            Some(buf) => raw_systeminfo.clone_into(buf),
            None => self.last_raw = Some(raw_systeminfo.to_owned()),
        }
        self.limits = limits;
        #[cfg(test)]
        {
            self.parse_count += 1;
        }
        limits
    }

    fn clear(&mut self) -> bool {
        let was_synced = self.last_raw.take().is_some();
        self.limits = ServerViewLimits::default();
        was_synced
    }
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
    /// Last per-frame instance LOD / HLOD / impostor / visibility choices (#52).
    pub instance_frame: EgwInstanceLodFrame,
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
    /// Per-tile mesh styling (UV repeat, tangents, biome tint) preserved across CDLOD rebuilds.
    tile_styles: HashMap<usize, TerrainTileStyle>,
    /// Shared per-tile heightfield data handles avoiding clones during off-thread CDLOD rebuilds
    /// (#119).
    tile_data_arcs: Vec<Arc<EgwHeightfieldTileData>>,
    /// Per-tile `ECM1` heightfield cutout masks preserved across CDLOD rebuilds (#154).
    tile_cutouts: HashMap<usize, Arc<EgwHeightfieldCutoutMask>>,
    /// Off-thread CDLOD terrain rebuild queue capped at [`MAX_TERRAIN_COMMITS_PER_FRAME`] (#118).
    terrain_rebuild_queue: async_terrain::AsyncTerrainRebuildQueue,
    /// Camera-movement gate preventing redundant terrain streaming scans when stationary (#118).
    streaming_gate: lod::CameraStreamingGate,
    /// Camera-movement gate preventing redundant prop LOD rescans when stationary (#119).
    instance_lod_gate: lod::CameraStreamingGate,
    /// Reusable tile-streaming score scratch buffer (zero per-frame allocations, #118).
    tile_scores_scratch: Vec<(usize, f32, u32)>,
    /// Reusable tile-streaming residency scratch set (zero per-frame allocations, #118).
    tile_keep_scratch: HashSet<usize>,
    /// Reusable tile-streaming delta scratch list (zero per-frame allocations, #118).
    tile_changed_scratch: Vec<(usize, u32)>,
    /// Cached world camera far plane keyed on the active [`EgwRenderBudget`] (#118).
    cached_world_far: Option<(EgwRenderBudget, f32)>,
    /// Static scatter chunk batching diagnostics for the active world (#139).
    pub scatter_stats: gpu_culling::EgwScatterStats,
    /// Revision-gated `CS_SYSTEMINFO` parse cache used when `GlobalFogState` is absent (#104).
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
    /// Static sub-tile CDLOD quadtrees for GPU-displaced terrain tiles (#139).
    terrain_quadtrees: HashMap<usize, terrain_quadtree::TerrainTileQuadtree>,
    /// Reusable per-tile active patch visibility flags (avoids per-frame allocation).
    quadtree_active: HashMap<usize, Vec<bool>>,
    /// Camera position (id Tech 3 Z-up) at which terrain quadtree splits were last evaluated.
    quadtree_camera: Option<Vec3>,
    /// [`terrain_quadtree::quadtree_split_scale`] baked into this world's terrain materials at
    /// spawn. Patch selection must keep using it (not the live budget) so CPU splits stay inside
    /// the shader's geomorph band when the quality tier changes mid-map.
    quadtree_split_scale: f32,
}

/// How a terrain tile mesh is built for its bound material, kept across CDLOD rebuilds.
#[derive(Debug, Clone, Copy, PartialEq)]
struct TerrainTileStyle {
    /// UV scale (`1.0` = tile-space UVs for full-tile splat textures, larger = tiled texture).
    uv_repeat: f32,
    /// Whether the material samples a normal map (the mesh needs tangents).
    tangents: bool,
    /// Whether slope/biome vertex tints colour the procedural default material (textured
    /// materials carry their own colour and would only be darkened by the tint).
    biome_tint: bool,
}

impl TerrainTileStyle {
    fn procedural(tile: &EgwHeightfieldTile) -> Self {
        Self {
            uv_repeat: default_tile_uv_repeat(tile),
            tangents: false,
            biome_tint: true,
        }
    }
}

/// Repeat count of a world-tiled terrain texture across `tile` (one repeat per ~384 units).
fn default_tile_uv_repeat(tile: &EgwHeightfieldTile) -> f32 {
    let repeat = tile.tile_size / 384.0;
    if repeat.is_finite() {
        repeat.clamp(4.0, 128.0)
    } else {
        4.0
    }
}

impl EgwWorldRenderState {
    /// Instance LOD counters of the last evaluated frame.
    #[must_use]
    pub const fn lod_stats(&self) -> EgwInstanceLodStats {
        self.instance_frame.stats
    }

    /// Forget all per-world derived state (new world loaded or world unloaded).
    fn reset_world_state(&mut self) {
        self.resident_tiles.clear();
        self.tile_styles.clear();
        self.tile_data_arcs.clear();
        self.tile_cutouts.clear();
        self.terrain_rebuild_queue.clear();
        self.streaming_gate.invalidate();
        self.instance_lod_gate.invalidate();
        self.tile_scores_scratch.clear();
        self.tile_keep_scratch.clear();
        self.tile_changed_scratch.clear();
        self.cached_world_far = None;
        self.scatter_stats = gpu_culling::EgwScatterStats::default();
        self.instance_table = None;
        self.instance_frame = EgwInstanceLodFrame::default();
        self.impostor_camera = None;
        self.terrain_quadtrees.clear();
        self.quadtree_active.clear();
        self.quadtree_camera = None;
    }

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
        let prev_budget = self.budget;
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
        if self.budget != prev_budget {
            self.streaming_gate.invalidate();
            self.instance_lod_gate.invalidate();
            self.cached_world_far = None;
        }
    }

    /// Select which terrain tiles should be resident and at what CDLOD level (with hysteresis) for
    /// `camera_et`, writing changes into reusable scratch buffers with zero per-frame allocations
    /// (#118).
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
            let lod = lod::select_cdlod_level_with_hysteresis(dist, prev_lod, &self.budget);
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

    /// Select which terrain tiles should be resident and at what CDLOD level for `camera_et`,
    /// evicting farthest tiles to stay within `budget.max_resident_tiles`.
    pub fn update_tile_streaming(&mut self, camera_et: Vec3) -> Vec<(usize, u32)> {
        self.update_tile_streaming_in_place(camera_et);
        self.tile_changed_scratch.clone()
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

/// Load and validate the optional per-tile `ECM1` cutout mask sidecar for `tile` (#154).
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

/// Off-thread decoded material textures for one [`EgwMaterialRef`] (#118).
struct DecodedEgwMaterialRgba {
    diffuse_rgba: Option<image::RgbaImage>,
    normal_rgba: Option<image::RgbaImage>,
    orm_rgba: Option<image::RgbaImage>,
}

/// Heavy `.egw` render inputs prepared off the main thread inside [`load_egw_world`] (which runs
/// on `AsyncComputeTaskPool` via `bsp_loader::prepare::prepare_map`) and consumed once by
/// [`spawn_egw_world_system`] so map entry does not stall the main thread (#118, #119).
struct PreparedEgwAssets {
    tile_cutouts: HashMap<usize, Arc<EgwHeightfieldCutoutMask>>,
    tile_splats: HashMap<usize, image::RgbaImage>,
    decoded_materials: HashMap<String, DecodedEgwMaterialRgba>,
    prefab_bsps: HashMap<String, Arc<BspMap>>,
    surface_table: Option<EgwSurfaceTable>,
    skybox_3d: Option<EgwSkybox3d>,
    probe_grid: Option<etgold_bsp::EgwProbeGrid>,
    cover_brush_chunks: Option<Vec<props::ChunkedCoverBrushMesh>>,
    cover_brush_skipped: HashSet<usize>,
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

/// Drop any off-thread prepared `.egw` render assets cached by [`load_egw_world`] (called on
/// cancelled map loads, #118).
pub fn clear_prepared_egw_cache() {
    if let Ok(mut guard) = prepared_egw_cache().lock() {
        guard.clear();
    }
}

fn decode_egw_material_rgba_off_thread(
    vfs: &etgold_vfs::Vfs,
    mat_ref: &EgwMaterialRef,
) -> Option<(String, DecodedEgwMaterialRgba)> {
    let diffuse_rgba = load_egw_rgba_image(vfs, &mat_ref.fallback_path);
    let sidecar_bases = [mat_ref.fallback_path.as_str()];
    let normal_rgba = mat_ref
        .normal_fallback_path
        .as_deref()
        .and_then(|p| load_egw_rgba_image(vfs, p))
        .or_else(|| load_egw_sidecar_rgba(vfs, &sidecar_bases, "_n"));
    let (explicit_orm, explicit_rough) = match mat_ref.orm_fallback_path.as_deref() {
        Some(path) => match load_egw_rgba_image(vfs, path) {
            Some(img) if is_standalone_roughness_path(path) => (None, Some(img)),
            Some(img) => (Some(img), None),
            None => (None, None),
        },
        None => (None, None),
    };
    let orm_src = explicit_orm.or_else(|| load_egw_sidecar_rgba(vfs, &sidecar_bases, "_orm"));
    let rough_src = explicit_rough.or_else(|| load_egw_sidecar_rgba(vfs, &sidecar_bases, "_r"));
    let orm_rgba = terrain_material::compose_terrain_orm_rgba(
        orm_src.as_ref(),
        rough_src.as_ref(),
        terrain_material::EGW_TERRAIN_DEFAULT_ROUGHNESS,
    );
    if diffuse_rgba.is_none() && normal_rgba.is_none() && orm_rgba.is_none() {
        return None;
    }
    Some((
        mat_ref.name.clone(),
        DecodedEgwMaterialRgba {
            diffuse_rgba,
            normal_rgba,
            orm_rgba,
        },
    ))
}

fn prepare_egw_materials_off_thread(
    vfs: &etgold_vfs::Vfs,
    refs: &[EgwMaterialRef],
) -> HashMap<String, DecodedEgwMaterialRgba> {
    if refs.is_empty() {
        return HashMap::new();
    }
    if refs.len() > 1
        && let Some(pool) = ComputeTaskPool::try_get().filter(|p| p.thread_num() > 1)
    {
        let decoded: Vec<Option<(String, DecodedEgwMaterialRgba)>> = pool.scope(|scope| {
            for mat_ref in refs {
                scope.spawn(async move { decode_egw_material_rgba_off_thread(vfs, mat_ref) });
            }
        });
        return decoded.into_iter().flatten().collect();
    }
    refs.iter()
        .filter_map(|mat_ref| decode_egw_material_rgba_off_thread(vfs, mat_ref))
        .collect()
}

fn parse_single_bsp_prefab(
    vfs: &etgold_vfs::Vfs,
    map_name: &str,
    path: &str,
) -> Option<(String, Arc<BspMap>)> {
    match vfs.read_bytes(path) {
        Ok(bytes) => match BspMap::parse(&bytes) {
            Ok(bsp) => Some((path.to_owned(), Arc::new(bsp))),
            Err(err) => {
                tracing::warn!(
                    map = %map_name,
                    %path,
                    %err,
                    "failed to parse egw bsp prefab"
                );
                None
            }
        },
        Err(err) => {
            tracing::debug!(
                map = %map_name,
                %path,
                %err,
                "skipping missing egw bsp prefab"
            );
            None
        }
    }
}

fn parse_unique_bsp_prefabs_off_thread(
    vfs: &etgold_vfs::Vfs,
    map_name: &str,
    prefabs: &[etgold_bsp::EgwBspPrefab],
) -> HashMap<String, Arc<BspMap>> {
    let mut unique_paths: Vec<&str> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for prefab in prefabs {
        if seen.insert(prefab.bsp_path.as_str()) {
            unique_paths.push(prefab.bsp_path.as_str());
        }
    }
    if unique_paths.is_empty() {
        return HashMap::new();
    }
    if unique_paths.len() > 1
        && let Some(pool) = ComputeTaskPool::try_get().filter(|p| p.thread_num() > 1)
    {
        let parsed: Vec<Option<(String, Arc<BspMap>)>> = pool.scope(|scope| {
            for path in unique_paths {
                scope.spawn(async move { parse_single_bsp_prefab(vfs, map_name, path) });
            }
        });
        return parsed.into_iter().flatten().collect();
    }
    unique_paths
        .into_iter()
        .filter_map(|path| parse_single_bsp_prefab(vfs, map_name, path))
        .collect()
}

/// Load `maps/<map_name>.egw` and its heightfield tiles from `vfs`, returning the render inputs
/// and the [`etgold_physics::EgwCollisionWorld`] the Native server steps on the same data.
///
/// Heavy image decoding, `.bsp` prefab parsing, companion loading, and cover-brush chunking run
/// here off the main thread and are staged for [`spawn_egw_world_system`] (#118).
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
    let mut tile_cutouts: HashMap<usize, Arc<EgwHeightfieldCutoutMask>> = HashMap::new();
    let mut tile_splats: HashMap<usize, image::RgbaImage> = HashMap::new();
    for tile in &manifest.tiles {
        let decoded = vfs
            .read_bytes(&tile.height_path)
            .map_err(|err| err.to_string())
            .and_then(|bytes| {
                EgwHeightfieldTileData::decode_ehf(&bytes).map_err(|e| e.to_string())
            });
        match decoded {
            Ok(data) => {
                let tile_idx = tiles.len();
                let mut entry = etgold_physics::EgwHeightfieldData::new(tile.clone(), data.clone());
                if let Some(cutout_mask) = load_tile_cutout_mask(vfs, map_name, tile, &data) {
                    entry = entry.with_cutout_mask(cutout_mask.clone());
                    tile_cutouts.insert(tile_idx, Arc::new(cutout_mask));
                }
                let layer_flags = manifest.resolve_tile_layer_surface_flags(tile);
                if let Some(splat_path) = tile.splat_path.as_deref()
                    && let Some(splat) = load_egw_rgba_image(vfs, splat_path)
                {
                    if !layer_flags.is_empty() {
                        let active_layers = if tile.material_layers.is_empty() {
                            manifest.materials.len().max(layer_flags.len()).clamp(1, 4)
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
                    tile_splats.insert(tile_idx, splat);
                }
                colliders.push(entry);
                tiles.push((tile.clone(), data));
            }
            Err(err) => {
                tracing::warn!(map = %map_name, tile = %tile.height_path, %err, "skipping heightfield tile");
            }
        }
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

    let decoded_materials = prepare_egw_materials_off_thread(vfs, &manifest.materials);
    let surface_table = EgwSurfaceTable::load_from_vfs(vfs, map_name).and_then(Result::ok);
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
    let probe_grid = probes::load_egw_probe_grid(vfs, &manifest, map_name);
    let mut cover_brush_skipped: HashSet<usize> = HashSet::new();
    if let Some(table) = surface_table.as_ref() {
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
            decoded_materials,
            prefab_bsps,
            surface_table,
            skybox_3d,
            probe_grid,
            cover_brush_chunks,
            cover_brush_skipped,
        },
    );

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
    /// groups inherited while in [`InstanceLodChoice::Mesh`] instead of hard-swapping them (#139).
    /// Set for every spawned prop that has at least one loadable LOD model.
    pub dithered_lods: bool,
    /// When `true`, this instance's far impostor is rendered by a shared spatially chunked
    /// [`EgwImpostorChunkEntity`] rather than a per-instance child quad (#139).
    pub chunked_impostor: bool,
    /// When `true`, single-LOD single-part mesh geometry is attached directly on this root entity
    /// with zero [`EgwLodMeshPart`] child entities (#119).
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

/// Marker on a spatially chunked `.egw` hemi-octahedral impostor batch entity (#139).
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwImpostorChunkEntity;

/// Build a UV-tiled (and, for the procedural material, slope-tinted) Bevy Y-up terrain tile
/// [`Mesh`] at `cdlod_level` (`0..=4`), omitting cells marked in `cutout_mask` (#154).
#[must_use]
fn build_styled_terrain_tile_mesh(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    cdlod_level: u32,
    style: TerrainTileStyle,
    world_tiles: &[(EgwHeightfieldTile, EgwHeightfieldTileData)],
    cutout_mask: Option<&EgwHeightfieldCutoutMask>,
) -> Mesh {
    build_terrain_tile_mesh_core(
        tile,
        data,
        cdlod_level,
        DEFAULT_TERRAIN_SKIRT_DEPTH,
        style,
        world_tiles,
        cutout_mask,
    )
}

/// Build a minimal placeholder mesh assigned to evicted terrain tiles so their GPU vertex/index
/// buffers are freed immediately (#52, #54): one degenerate (zero-area, never rasterised)
/// triangle, because the render mesh allocator warns about meshes without vertices (#85).
#[must_use]
fn empty_placeholder_mesh() -> Mesh {
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0_f32; 3]; 3]);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0_f32, 1.0, 0.0]; 3]);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.0_f32; 2]; 3]);
    mesh.insert_indices(Indices::U16(vec![0, 1, 2]));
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
        RenderAssetUsages::RENDER_WORLD,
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
    mesh.insert_indices(Indices::U16(vec![0, 1, 2, 0, 2, 3]));
    mesh
}

/// Test helper building a single cover brush hull via [`props::build_chunked_cover_brush_meshes`].
#[cfg(test)]
fn brush_mesh(brush: &etgold_bsp::EgwCollisionBrush) -> Option<Mesh> {
    props::build_chunked_cover_brush_meshes(
        std::slice::from_ref(brush),
        props::DEFAULT_COVER_BRUSH_CHUNK_SIZE,
    )
    .into_iter()
    .next()
    .map(|chunk| chunk.mesh)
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
        RenderAssetUsages::RENDER_WORLD,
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
    orm_tex: Option<Handle<Image>>,
    /// World units per texture repeat on terrain ([`EgwMaterialRef::uv_world_size`]); `None`
    /// uses [`default_tile_uv_repeat`].
    uv_world_size: Option<f32>,
}

/// Sanitised [`EgwMaterialRef::uv_world_size`]: out-of-range values (only possible when a
/// manifest skipped validation) are clamped with a warning, non-finite ones are dropped.
fn material_uv_world_size(mat_ref: &EgwMaterialRef) -> Option<f32> {
    use etgold_bsp::egw::{MAX_EGW_MATERIAL_UV_WORLD_SIZE, MIN_EGW_MATERIAL_UV_WORLD_SIZE};
    let size = mat_ref.uv_world_size?;
    if !size.is_finite() {
        tracing::warn!(
            material = %mat_ref.name,
            "ignoring non-finite .egw material uv_world_size"
        );
        return None;
    }
    let clamped = size.clamp(
        MIN_EGW_MATERIAL_UV_WORLD_SIZE,
        MAX_EGW_MATERIAL_UV_WORLD_SIZE,
    );
    if clamped != size {
        tracing::warn!(
            material = %mat_ref.name,
            size,
            clamped,
            "clamping out-of-range .egw material uv_world_size"
        );
    }
    Some(clamped)
}

fn load_egw_sidecar_rgba(
    vfs: &etgold_vfs::Vfs,
    base_paths: &[&str],
    suffix: &str,
) -> Option<image::RgbaImage> {
    for &base in base_paths {
        for candidate in terrain_material::derive_sidecar_candidates(base, suffix) {
            if let Some(rgba) = load_egw_rgba_image(vfs, &candidate) {
                return Some(rgba);
            }
        }
    }
    None
}

fn is_standalone_roughness_path(path: &str) -> bool {
    let normalized = path.trim().replace('\\', "/");
    let file = normalized.rsplit('/').next().unwrap_or(&normalized);
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    let bytes = stem.as_bytes();
    bytes.len() >= 2 && bytes[bytes.len() - 2..].eq_ignore_ascii_case(b"_r")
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
    img.asset_usage = RenderAssetUsages::RENDER_WORLD;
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
    vfs_res: &crate::render::MapVfsResource,
    refs: &[EgwMaterialRef],
    mut prepared_materials: Option<&mut HashMap<String, DecodedEgwMaterialRgba>>,
    images: &mut Assets<Image>,
) -> HashMap<String, LoadedEgwMaterial> {
    let vfs = vfs_res.vfs.as_ref();
    let mut out = HashMap::with_capacity(refs.len());
    for mat_ref in refs {
        let mut pre = prepared_materials
            .as_deref_mut()
            .and_then(|map| map.remove(&mat_ref.name));
        // Image path, extension-less stock texture, or Q3 shader name (#138).
        let shader_img = stock::shader_image_path(&vfs_res.shaders, &mat_ref.fallback_path);
        let diffuse_rgba = pre
            .as_mut()
            .and_then(|p| p.diffuse_rgba.take())
            .or_else(|| load_egw_rgba_image(vfs, &mat_ref.fallback_path))
            .or_else(|| {
                let path = shader_img.as_deref()?;
                load_egw_rgba_image(vfs, path)
            });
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

        let mut sidecar_bases = Vec::with_capacity(2);
        sidecar_bases.push(mat_ref.fallback_path.as_str());
        if let Some(shader_path) = shader_img.as_deref() {
            sidecar_bases.push(shader_path);
        }

        let normal_tex = pre
            .as_mut()
            .and_then(|p| p.normal_rgba.take())
            .or_else(|| {
                mat_ref
                    .normal_fallback_path
                    .as_deref()
                    .and_then(|p| load_egw_rgba_image(vfs, p))
                    .or_else(|| load_egw_sidecar_rgba(vfs, &sidecar_bases, "_n"))
            })
            .map(|rgba| images.add(build_egw_image(rgba, TextureFormat::Rgba8Unorm, true)));

        let orm_tex = pre
            .as_mut()
            .and_then(|p| p.orm_rgba.take())
            .or_else(|| {
                let (explicit_orm, explicit_rough) = match mat_ref.orm_fallback_path.as_deref() {
                    Some(path) => match load_egw_rgba_image(vfs, path) {
                        Some(img) if is_standalone_roughness_path(path) => (None, Some(img)),
                        Some(img) => (Some(img), None),
                        None => (None, None),
                    },
                    None => (None, None),
                };
                let orm_rgba =
                    explicit_orm.or_else(|| load_egw_sidecar_rgba(vfs, &sidecar_bases, "_orm"));
                let rough_rgba =
                    explicit_rough.or_else(|| load_egw_sidecar_rgba(vfs, &sidecar_bases, "_r"));
                terrain_material::compose_terrain_orm_rgba(
                    orm_rgba.as_ref(),
                    rough_rgba.as_ref(),
                    terrain_material::EGW_TERRAIN_DEFAULT_ROUGHNESS,
                )
            })
            .map(|rgba| images.add(build_egw_image(rgba, TextureFormat::Rgba8Unorm, true)));

        if diffuse_rgba.is_none() && normal_tex.is_none() && orm_tex.is_none() {
            // Keep entry only if any image decoded; otherwise callers fall back cleanly.
            continue;
        }
        out.insert(
            mat_ref.name.clone(),
            LoadedEgwMaterial {
                diffuse_rgba,
                diffuse_tex,
                normal_tex,
                orm_tex,
                uv_world_size: material_uv_world_size(mat_ref),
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

/// Biome tints (sRGB: dirt, grass, rock, sand) standing in for splat channels without a layer
/// texture.
const EGW_BIOME_TINTS: [[f32; 3]; 4] = [
    [0.52, 0.43, 0.31],
    [0.36, 0.48, 0.25],
    [0.46, 0.45, 0.43],
    [0.62, 0.56, 0.42],
];

/// Bilinearly filtered splat weights at tile UV `(u, v)` (`0..=1`, row 0 = tile minimum Y).
fn sample_splat_bilinear(splat: &image::RgbaImage, u: f32, v: f32) -> [f32; 4] {
    let sw = splat.width().max(1);
    let sh = splat.height().max(1);
    let fx = (u * sw as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
    let fy = (v * sh as f32 - 0.5).clamp(0.0, (sh - 1) as f32);
    let (x0, y0) = (fx.floor() as u32, fy.floor() as u32);
    let (x1, y1) = ((x0 + 1).min(sw - 1), (y0 + 1).min(sh - 1));
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let px = |x: u32, y: u32| splat.get_pixel(x, y).0;
    let (p00, p10, p01, p11) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
    std::array::from_fn(|c| {
        let top = f32::from(p00[c]) * (1.0 - tx) + f32::from(p10[c]) * tx;
        let bottom = f32::from(p01[c]) * (1.0 - tx) + f32::from(p11[c]) * tx;
        (top * (1.0 - ty) + bottom * ty) / 255.0
    })
}

/// CPU fallback: bake one albedo per tile (up to `max_dim`²) blending the splat channels' layer
/// textures (`None` channels use [`EGW_BIOME_TINTS`]), channel `i` tiled `layer_repeats[i]` times
/// across the tile.
fn composite_splat_albedo(
    splat: &image::RgbaImage,
    layers: &[Option<&image::RgbaImage>],
    layer_repeats: [f32; 4],
    max_dim: u32,
) -> image::RgbaImage {
    let max_dim = max_dim.max(64);
    let out_w = splat.width().clamp(64, max_dim);
    let out_h = splat.height().clamp(64, max_dim);
    let mut out = image::RgbaImage::new(out_w, out_h);
    let layer_count = layers.len().clamp(1, 4);
    let channel_rgb = |i: usize, u: f32, v: f32| -> [f32; 3] {
        match layers.get(i).copied().flatten() {
            Some(layer) => {
                let repeat = layer_repeats[i.min(3)];
                sample_rgba_tiled(layer, u * repeat, v * repeat)
            }
            None => EGW_BIOME_TINTS[i.min(3)],
        }
    };

    for oy in 0..out_h {
        let v = (oy as f32 + 0.5) / out_h as f32;
        for ox in 0..out_w {
            let u = (ox as f32 + 0.5) / out_w as f32;
            let raw_weights = sample_splat_bilinear(splat, u, v);
            let sum: f32 = raw_weights[..layer_count].iter().sum();
            let mut rgb = [0.0_f32; 3];
            if sum > 1e-4 {
                for (i, &w) in raw_weights[..layer_count].iter().enumerate() {
                    if w <= 0.0 {
                        continue;
                    }
                    let weight = w / sum;
                    let sample = channel_rgb(i, u, v);
                    rgb[0] += sample[0] * weight;
                    rgb[1] += sample[1] * weight;
                    rgb[2] += sample[2] * weight;
                }
            } else {
                rgb = channel_rgb(0, u, v);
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
    const BIOME_TINTS: [[f32; 3]; 4] = EGW_BIOME_TINTS;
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

/// Material bound to an `.egw` terrain tile.
enum TileMaterial {
    /// Plain PBR: procedural detail, a tiled layer texture, or the CPU-baked splat albedo.
    Standard(Handle<StandardMaterial>),
    /// GPU splat-blended layer textures ([`terrain_material::EgwTerrainMaterial`]).
    Splat(Handle<terrain_material::EgwTerrainMaterial>),
}

/// GPU splat material inputs, present when [`terrain_material::EgwTerrainMaterialPlugin`] is
/// installed and [`terrain_material::gpu_terrain_enabled`] allows it.
struct TerrainGpuContext<'a> {
    materials: &'a mut Assets<terrain_material::EgwTerrainMaterial>,
    /// 1×1 white repeating texture bound for splat channels without a layer texture.
    white: Handle<Image>,
    /// 1×1 repeating flat normal fallback for layers without a `_n` normal map (#153).
    flat_normal: Handle<Image>,
    /// 1×1 repeating default ORM fallback for layers without `_r` / `_orm` sidecars (#153).
    default_orm: Handle<Image>,
    /// Whether per-layer normal and ORM maps are active on the current hardware tier (#153).
    pbr_maps: bool,
}

/// Resolve the material of `tile`: the GPU splat material when available (splat map + at least
/// one layer texture), else a CPU-baked splat albedo (up to `bake_max_dim`²), else the first
/// layer texture tiled, else the procedural default. Splat channel `i` maps to
/// `tile.material_layers[i]` (or `manifest.materials[i]` when the tile lists none), keeping its
/// channel even when another layer failed to load.
#[allow(clippy::too_many_arguments)]
fn resolve_tile_material(
    tile: &EgwHeightfieldTile,
    tile_data: &EgwHeightfieldTileData,
    world_tiles: &[(EgwHeightfieldTile, EgwHeightfieldTileData)],
    manifest: &EgwManifest,
    vfs: Option<&etgold_vfs::Vfs>,
    preloaded_splat: Option<image::RgbaImage>,
    loaded_materials: &HashMap<String, LoadedEgwMaterial>,
    default_mat: &Handle<StandardMaterial>,
    terrain_detail: &Handle<Image>,
    materials: &mut Assets<StandardMaterial>,
    images: &mut Assets<Image>,
    gpu: Option<&mut TerrainGpuContext<'_>>,
    bake_max_dim: u32,
    quadtree_split_scale: f32,
    has_cutout: bool,
) -> (TileMaterial, TerrainTileStyle) {
    let default_repeat = default_tile_uv_repeat(tile);

    let channel_layers: Vec<Option<&LoadedEgwMaterial>> = if tile.material_layers.is_empty() {
        manifest
            .materials
            .iter()
            .map(|m| loaded_materials.get(&m.name))
            .collect()
    } else {
        tile.material_layers
            .iter()
            .map(|name| loaded_materials.get(name))
            .collect()
    };
    // World units per texture repeat of each splat channel: the material's own
    // `uv_world_size`, else the tile default.
    let default_units = tile.tile_size / default_repeat;
    let default_units = if default_units.is_finite() && default_units > 1.0 {
        default_units
    } else {
        384.0
    };
    let layer_units: [f32; 4] = std::array::from_fn(|i| {
        channel_layers
            .get(i)
            .copied()
            .flatten()
            .and_then(|m| m.uv_world_size)
            .unwrap_or(default_units)
    });
    let layer_repeats: [f32; 4] = std::array::from_fn(|i| {
        let repeat = tile.tile_size / layer_units[i];
        if repeat.is_finite() && repeat > 0.0 {
            repeat
        } else {
            default_repeat
        }
    });

    let splat_rgba = preloaded_splat.or_else(|| {
        vfs.and_then(|v| {
            tile.splat_path
                .as_deref()
                .and_then(|p| load_egw_rgba_image(v, p))
        })
    });

    if let Some(splat) = splat_rgba {
        let channels = &channel_layers[..channel_layers.len().min(4)];
        let normal_handle = channels.iter().flatten().find_map(|m| m.normal_tex.clone());
        let has_normal = normal_handle.is_some();
        let style = TerrainTileStyle {
            uv_repeat: 1.0,
            tangents: has_normal,
            biome_tint: false,
        };
        let has_layer_texture = channels.iter().flatten().any(|m| m.diffuse_tex.is_some());
        if has_layer_texture && let Some(gpu) = gpu {
            let splat_tex = images.add(build_egw_image(splat, TextureFormat::Rgba8Unorm, false));
            let mut tints = [Vec4::ONE; 4];
            let layers: [Option<Handle<Image>>; 4] = std::array::from_fn(|i| {
                Some(
                    match channels
                        .get(i)
                        .copied()
                        .flatten()
                        .and_then(|m| m.diffuse_tex.clone())
                    {
                        Some(tex) => tex,
                        None => {
                            let t = EGW_BIOME_TINTS[i];
                            let lin = Color::srgb(t[0], t[1], t[2]).to_linear();
                            tints[i] = Vec4::new(lin.red, lin.green, lin.blue, 1.0);
                            gpu.white.clone()
                        }
                    },
                )
            });
            let mut has_layer_normal = [false; 4];
            let normals: [Option<Handle<Image>>; 4] = std::array::from_fn(|i| {
                let tex = if gpu.pbr_maps {
                    channels
                        .get(i)
                        .copied()
                        .flatten()
                        .and_then(|m| m.normal_tex.clone())
                } else {
                    None
                };
                has_layer_normal[i] = tex.is_some();
                Some(tex.unwrap_or_else(|| gpu.flat_normal.clone()))
            });
            let mut has_layer_orm = [false; 4];
            let orms: [Option<Handle<Image>>; 4] = std::array::from_fn(|i| {
                let tex = if gpu.pbr_maps {
                    channels
                        .get(i)
                        .copied()
                        .flatten()
                        .and_then(|m| m.orm_tex.clone())
                } else {
                    None
                };
                has_layer_orm[i] = tex.is_some();
                Some(tex.unwrap_or_else(|| gpu.default_orm.clone()))
            });
            let pbr_flags = terrain_material::pack_terrain_pbr_flags(
                has_layer_normal,
                has_layer_orm,
                gpu.pbr_maps,
            );
            let [layer0, layer1, layer2, layer3] = layers;
            let [normal0, normal1, normal2, normal3] = normals;
            let [orm0, orm1, orm2, orm3] = orms;
            let height_data = images.add(terrain_quadtree::build_tile_terrain_data_image(
                tile,
                tile_data,
                &manifest.sun,
                world_tiles,
            ));
            // Outward-wound skirts (#119) and CCW upward GPU patches both support hardware
            // backface culling; cutout tiles disable unit-patch displacement (`tile_bounds.z = 0`)
            // while keeping full GPU 4-layer splat + PBR normal/ORM shading (#154).
            let double_sided = false;
            let cull_mode = Some(bevy::render::render_resource::Face::Back);
            let tile_bounds = if has_cutout {
                Vec4::new(tile.origin_xy[0], tile.origin_xy[1], 0.0, 0.0)
            } else {
                Vec4::new(
                    tile.origin_xy[0],
                    tile.origin_xy[1],
                    tile.tile_size,
                    terrain_quadtree::PATCH_GRID_QUADS as f32,
                )
            };
            let mat = gpu.materials.add(terrain_material::EgwTerrainMaterial {
                base: StandardMaterial {
                    base_color: Color::WHITE,
                    // Per-layer normal maps are blended inside `egw_terrain.wgsl` (#153).
                    normal_map_texture: None,
                    perceptual_roughness: terrain_material::EGW_TERRAIN_DEFAULT_ROUGHNESS,
                    reflectance: 0.18,
                    double_sided,
                    cull_mode,
                    ..default()
                },
                extension: terrain_material::EgwTerrainExtension {
                    params: terrain_material::EgwTerrainUniform {
                        layer_scale: Vec4::from_array(layer_units),
                        layer_tint: tints,
                        info: Vec4::new(
                            channels.len().max(1) as f32,
                            terrain_material::EGW_TERRAIN_COARSE_MIX,
                            quadtree_split_scale,
                            pbr_flags,
                        ),
                        tile_bounds,
                        detail_params: Vec4::new(
                            terrain_material::EGW_TERRAIN_DETAIL_FADE_START,
                            terrain_material::EGW_TERRAIN_DETAIL_FADE_END,
                            terrain_material::EGW_TERRAIN_HORIZON_SHADOW_START,
                            terrain_material::EGW_TERRAIN_HORIZON_SHADOW_STRENGTH,
                        ),
                    },
                    splat: Some(splat_tex),
                    layer0,
                    layer1,
                    layer2,
                    layer3,
                    height_data: Some(height_data),
                    normal0,
                    normal1,
                    normal2,
                    normal3,
                    orm0,
                    orm1,
                    orm2,
                    orm3,
                },
            });
            return (TileMaterial::Splat(mat), style);
        }

        let layer_diffuses: Vec<Option<&image::RgbaImage>> = channels
            .iter()
            .map(|m| m.and_then(|m| m.diffuse_rgba.as_ref()))
            .collect();
        let albedo_rgba = if layer_diffuses.iter().all(Option::is_none) {
            composite_splat_detail(&splat)
        } else {
            composite_splat_albedo(&splat, &layer_diffuses, layer_repeats, bake_max_dim)
        };
        let albedo_handle = images.add(build_egw_image(
            albedo_rgba,
            TextureFormat::Rgba8UnormSrgb,
            false,
        ));
        let mat = materials.add(StandardMaterial {
            base_color: Color::WHITE,
            base_color_texture: Some(albedo_handle),
            normal_map_texture: normal_handle,
            perceptual_roughness: 0.93,
            reflectance: 0.18,
            double_sided: false,
            cull_mode: Some(bevy::render::render_resource::Face::Back),
            ..default()
        });
        return (TileMaterial::Standard(mat), style);
    }

    if let Some(primary) = channel_layers.iter().flatten().next()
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
            double_sided: false,
            cull_mode: Some(bevy::render::render_resource::Face::Back),
            ..default()
        });
        let primary_index = channel_layers.iter().position(Option::is_some).unwrap_or(0);
        let style = TerrainTileStyle {
            uv_repeat: layer_repeats
                .get(primary_index)
                .copied()
                .unwrap_or(default_repeat),
            tangents: has_normal,
            biome_tint: primary.diffuse_tex.is_none(),
        };
        return (TileMaterial::Standard(mat), style);
    }

    (
        TileMaterial::Standard(default_mat.clone()),
        TerrainTileStyle::procedural(tile),
    )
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
    existing_suns: &mut Query<
        (&mut DirectionalLight, &mut Transform, &mut MapSunLight),
        Without<crate::render::sky::SkyPortalSunLight>,
    >,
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

    // Tighter shadow biases on `.egw` worlds prevent Peter Panning (detached shadows) on small
    // grounded props like sandbags, crates, fuel drums, and fence posts across far CSM cascades.
    const EGW_SHADOW_DEPTH_BIAS: f32 = 0.15;
    const EGW_SHADOW_NORMAL_BIAS: f32 = 0.65;

    if let Some((mut dl, mut tf, mut meta)) = existing_suns.iter_mut().next() {
        dl.color = sun_color;
        dl.illuminance = illuminance;
        dl.shadow_maps_enabled = profile.directional_shadows;
        dl.shadow_depth_bias = EGW_SHADOW_DEPTH_BIAS;
        dl.shadow_normal_bias = EGW_SHADOW_NORMAL_BIAS;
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
                shadow_depth_bias: EGW_SHADOW_DEPTH_BIAS,
                shadow_normal_bias: EGW_SHADOW_NORMAL_BIAS,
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
    preparsed_bsp: Option<&BspMap>,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    images: &mut Assets<Image>,
    mat_cache: &mut HashMap<String, Handle<StandardMaterial>>,
) -> Vec<(Handle<Mesh>, Handle<StandardMaterial>)> {
    let owned_bsp;
    let bsp = if let Some(parsed) = preparsed_bsp {
        parsed
    } else {
        let bytes = match vfs.read_bytes(path) {
            Ok(bytes) => bytes,
            Err(err) => {
                tracing::debug!(%path, %err, "egw bsp prefab not found");
                return Vec::new();
            }
        };
        owned_bsp = match BspMap::parse(&bytes) {
            Ok(bsp) => bsp,
            Err(err) => {
                tracing::warn!(%path, %err, "failed to parse egw bsp prefab");
                return Vec::new();
            }
        };
        &owned_bsp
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
        let vertex_count = acc.positions.len();
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, acc.positions);
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, acc.normals);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, acc.uvs);
        mesh.insert_indices(props::compact_indices(vertex_count, acc.indices));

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

/// Asset storage bundle for [`spawn_egw_world_system`] (keeps parameter count under Bevy's 16
/// `SystemParam` limit).
#[derive(bevy::ecs::system::SystemParam)]
pub struct EgwSpawnAssets<'w> {
    meshes: ResMut<'w, Assets<Mesh>>,
    materials: ResMut<'w, Assets<StandardMaterial>>,
    images: ResMut<'w, Assets<Image>>,
    terrain_materials: Option<ResMut<'w, Assets<terrain_material::EgwTerrainMaterial>>>,
    impostor_materials: Option<ResMut<'w, Assets<impostor::EgwImpostorMaterial>>>,
    q3_materials: Option<ResMut<'w, Assets<crate::render::material::Q3EnhancedMaterial>>>,
}

/// Optional companion subsystem state wired by [`spawn_egw_world_system`] (scaled 3D skybox
/// vistas #147, translucent water volumes #152, and `EPV1` interior lighting probes #154).
#[derive(bevy::ecs::system::SystemParam)]
pub struct EgwSpawnCompanionState<'w, 's> {
    vista_state: Option<ResMut<'w, crate::render::sky::Skybox3dVistaState>>,
    portal_state: Option<ResMut<'w, crate::render::sky::SkyPortalState>>,
    portal_suns: Query<
        'w,
        's,
        (
            Entity,
            &'static mut DirectionalLight,
            &'static mut Transform,
        ),
        (
            With<crate::render::sky::SkyPortalSunLight>,
            Without<MapSunLight>,
        ),
    >,
    water_state: Option<ResMut<'w, water::EgwWaterState>>,
    fog_state: Option<ResMut<'w, crate::render::fog::GlobalFogState>>,
    probe_state: Option<ResMut<'w, probes::EgwProbeGridState>>,
}

fn glb_embedded_mime_hint(mime_type: &str) -> &'static str {
    let lower = mime_type.trim();
    if lower.eq_ignore_ascii_case("image/png") {
        "embedded.png"
    } else if lower.eq_ignore_ascii_case("image/jpeg") || lower.eq_ignore_ascii_case("image/jpg") {
        "embedded.jpg"
    } else if lower.eq_ignore_ascii_case("image/webp") {
        "embedded.webp"
    } else {
        "embedded"
    }
}

/// Load a `.glb` from `vfs` with embedded PBR textures (`baseColor`, `normal`,
/// `metallicRoughness`, `occlusion`, `emissive`) and `col_*` collision primitives stripped,
/// suitable for visual-only scaled 3D skybox vista meshes (#147).
fn load_glb_textured_parts(
    vfs: &etgold_vfs::Vfs,
    path: &str,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    images: &mut Assets<Image>,
) -> Vec<(Handle<Mesh>, Handle<StandardMaterial>)> {
    let Some(scene) = read_glb_scene(vfs, path) else {
        return Vec::new();
    };
    if scene.primitives.is_empty() {
        return Vec::new();
    }
    let mut decoded: HashMap<(usize, bool), Option<Handle<Image>>> = HashMap::new();
    let mut decode_tex =
        |tex: Option<etgold_models::GlbTextureRef>, srgb: bool| -> Option<Handle<Image>> {
            let idx = tex?.image;
            decoded
                .entry((idx, srgb))
                .or_insert_with(|| {
                    let img = scene.images.get(idx)?;
                    let rgba = decode_rgba(&img.bytes, glb_embedded_mime_hint(&img.mime_type))?;
                    let fmt = if srgb {
                        TextureFormat::Rgba8UnormSrgb
                    } else {
                        TextureFormat::Rgba8Unorm
                    };
                    Some(images.add(build_egw_image(rgba, fmt, true)))
                })
                .clone()
        };

    let mats: Vec<(Handle<StandardMaterial>, bool)> = scene
        .materials
        .iter()
        .map(|m| {
            let base_color_texture = decode_tex(m.base_color_texture, true);
            let metallic_roughness_texture = decode_tex(m.metallic_roughness_texture, false);
            let normal_map_texture = decode_tex(m.normal_texture, false);
            let occlusion_texture = decode_tex(m.occlusion_texture, false);
            let emissive_texture = decode_tex(m.emissive_texture, true);
            let has_normal = normal_map_texture.is_some();
            let [r, g, b, a] = m.base_color_factor;
            let [er, eg, eb] = m.emissive_factor;
            let alpha_mode = match m.alpha_mode {
                etgold_models::GlbAlphaMode::Opaque => AlphaMode::Opaque,
                etgold_models::GlbAlphaMode::Mask => AlphaMode::Mask(m.alpha_cutoff),
                etgold_models::GlbAlphaMode::Blend => AlphaMode::Blend,
            };
            let handle = materials.add(StandardMaterial {
                base_color: Color::linear_rgba(r, g, b, a),
                base_color_texture,
                metallic: m.metallic_factor,
                perceptual_roughness: m.roughness_factor,
                metallic_roughness_texture,
                normal_map_texture,
                occlusion_texture,
                emissive: LinearRgba::rgb(er, eg, eb),
                emissive_texture,
                alpha_mode,
                double_sided: m.double_sided,
                cull_mode: (!m.double_sided).then_some(bevy::render::render_resource::Face::Back),
                ..default()
            });
            (handle, has_normal)
        })
        .collect();
    let default_mat = materials.add(StandardMaterial::default());
    scene
        .primitives
        .iter()
        .map(|prim| {
            let (mat, has_normal) = prim
                .material
                .and_then(|i| mats.get(i))
                .map_or_else(|| (default_mat.clone(), false), |(h, n)| (h.clone(), *n));
            let mut mesh =
                crate::render::models::glb_primitive_to_bevy_mesh_with_tangents(prim, has_normal);
            mesh.asset_usage = RenderAssetUsages::RENDER_WORLD;
            (meshes.add(mesh), mat)
        })
        .collect()
}

/// Resolve diffuse + optional `_n` normal textures for an `.egw` water shader, degrading cleanly
/// to a 1×1 translucent-tinted fallback image when the referenced texture is absent (#152).
fn resolve_water_textures(
    vfs_res: Option<&crate::render::MapVfsResource>,
    shader_name: &str,
    fog_color: Vec3,
    images: &mut Assets<Image>,
) -> (Handle<Image>, Option<Handle<Image>>) {
    let mut normal_tex = None;
    if let Some(vfs_res) = vfs_res {
        let vfs = vfs_res.vfs.as_ref();
        let shader_img = stock::shader_image_path(&vfs_res.shaders, shader_name);
        let diffuse_rgba = shader_img
            .as_deref()
            .and_then(|p| load_egw_rgba_image(vfs, p))
            .or_else(|| load_egw_rgba_image(vfs, shader_name));
        let mut sidecar_bases = Vec::with_capacity(2);
        sidecar_bases.push(shader_name);
        if let Some(p) = shader_img.as_deref() {
            sidecar_bases.push(p);
        }
        normal_tex = load_egw_sidecar_rgba(vfs, &sidecar_bases, "_n")
            .map(|rgba| images.add(build_egw_image(rgba, TextureFormat::Rgba8Unorm, true)));
        if let Some(rgba) = diffuse_rgba {
            let diffuse = images.add(build_egw_image(rgba, TextureFormat::Rgba8UnormSrgb, true));
            return (diffuse, normal_tex);
        }
    }
    let r = (fog_color.x.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (fog_color.y.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (fog_color.z.clamp(0.0, 1.0) * 255.0).round() as u8;
    let fallback = images.add(build_egw_image(
        image::RgbaImage::from_pixel(1, 1, image::Rgba([r, g, b, 210])),
        TextureFormat::Rgba8UnormSrgb,
        true,
    ));
    (fallback, normal_tex)
}

fn egw_initial_spawn_anchor(manifest: &EgwManifest) -> Vec3 {
    let lo = Vec3::from_array(manifest.world_mins);
    let hi = Vec3::from_array(manifest.world_maxs);
    if lo.is_finite() && hi.is_finite() {
        (lo + hi) * 0.5
    } else {
        Vec3::ZERO
    }
}

fn scene_needs_embedded_alpha_images(scene: &etgold_models::GlbScene) -> bool {
    scene.images.is_empty()
        && scene.materials.iter().any(|m| {
            m.base_color_texture.is_some()
                && m.alpha_mode != etgold_models::GlbAlphaMode::Opaque
                && !m.name.as_deref().is_some_and(stock::is_q3_material_name)
        })
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ScatterBatchKey {
    model_path: String,
    chunk: (i32, i32),
    lod_level: u8,
    part_index: usize,
}

struct ScatterBatchAccum {
    builder: props::StaticScatterBatchBuilder,
    material: crate::render::models::ModelMaterial,
    visibility_range: bevy::camera::visibility::VisibilityRange,
    casts_shadows: bool,
}

fn scatter_chunk_visibility_ranges(
    has_lod1: bool,
    lod0_cutoff: f32,
    lod_fade_half: f32,
    far_cutoff: f32,
    far_fade_half: f32,
) -> (
    bevy::camera::visibility::VisibilityRange,
    Option<bevy::camera::visibility::VisibilityRange>,
) {
    if has_lod1 {
        let lod0_end_lo = (lod0_cutoff - lod_fade_half).max(0.0);
        let lod0_end_hi = (lod0_cutoff + lod_fade_half)
            .min(far_cutoff)
            .max(lod0_end_lo);
        let far_lo = (far_cutoff - far_fade_half).max(lod0_end_hi);
        let lod0_range = bevy::camera::visibility::VisibilityRange {
            start_margin: 0.0..0.0,
            end_margin: lod0_end_lo..lod0_end_hi,
            use_aabb: true,
        };
        let lod1_range = bevy::camera::visibility::VisibilityRange {
            start_margin: lod0_end_lo..lod0_end_hi,
            end_margin: far_lo..far_cutoff.max(far_lo),
            use_aabb: true,
        };
        (lod0_range, Some(lod1_range))
    } else {
        let far_lo = (far_cutoff - far_fade_half).max(0.0);
        let lod0_range = bevy::camera::visibility::VisibilityRange {
            start_margin: 0.0..0.0,
            end_margin: far_lo..far_cutoff.max(far_lo),
            use_aabb: true,
        };
        (lod0_range, None)
    }
}

/// Far end (Quake units) of a dithered LOD range that the GPU never closes: the prop stays drawn
/// until [`update_egw_world_instance_lod_system`] hides its root (cull or HLOD hand-over).
const LOD_RANGE_NO_END: f32 = 1.0e9;

/// Dithered [`bevy::camera::visibility::VisibilityRange`] for each distinct model of one prop's
/// LOD chain, finest first (`boundaries.len() + 1` ranges).
///
/// `boundaries[j]` is the camera distance at which model `j` hands over to model `j + 1`; the two
/// cross-dither over `fade_half` either side of it, so a LOD swap is never a single-frame pop.
/// `far_fade` is the `(start, end)` band over which the coarsest model dithers out into the prop's
/// baked impostor (`None`: it has no impostor and is drawn until the CPU pass hides the prop).
/// Out-of-order boundaries are clamped so the ranges always stay ordered and gap-free.
fn dithered_lod_chain_ranges(
    boundaries: &[f32],
    fade_half: f32,
    far_fade: Option<(f32, f32)>,
) -> Vec<bevy::camera::visibility::VisibilityRange> {
    let far_limit = far_fade.map_or(LOD_RANGE_NO_END, |(_, end)| end.max(0.0));
    let mut ranges = Vec::with_capacity(boundaries.len() + 1);
    let mut start = 0.0_f32..0.0_f32;
    let mut previous = 0.0_f32;
    for &boundary in boundaries {
        // `f32::max` / `f32::min` ignore NaN, so a bad distance degrades to the previous one.
        let boundary = boundary.max(previous).min(far_limit);
        let lo = (boundary - fade_half).max(start.end);
        let hi = (boundary + fade_half).min(far_limit).max(lo);
        ranges.push(bevy::camera::visibility::VisibilityRange {
            start_margin: start,
            end_margin: lo..hi,
            use_aabb: false,
        });
        start = lo..hi;
        previous = boundary;
    }
    let end_margin = match far_fade {
        Some((fade_start, fade_end)) => {
            let lo = fade_start.max(start.end);
            lo..(fade_end + 64.0).max(lo)
        }
        None => LOD_RANGE_NO_END..LOD_RANGE_NO_END,
    };
    ranges.push(bevy::camera::visibility::VisibilityRange {
        start_margin: start,
        end_margin,
        use_aabb: false,
    });
    ranges
}

/// Spawn the ETGold World scene (terrain tiles, chunked cover brushes, translucent water volumes,
/// scaled 3D skybox vista, HLOD cluster proxies, GPU-culled static scatter chunks, flat static
/// glTF props + LOD chains + baked hemi-octahedral impostor chunks, directional sun, `EPV1`
/// interior probes, and IBSP prefabs) when a new `.egw` map becomes current. The entities carry
/// `MapEntity` so the next map load despawns them with the rest of the map.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn spawn_egw_world_system(
    mut commands: Commands,
    loaded: Res<crate::render::LoadedMapAssets>,
    vfs_res: Option<Res<crate::render::MapVfsResource>>,
    hw_profile: Option<Res<HardwareProfileState>>,
    render_settings: Option<Res<RenderSettings>>,
    assets: EgwSpawnAssets,
    mut companion: EgwSpawnCompanionState,
    mut state: ResMut<EgwWorldRenderState>,
    mut clear_color: Option<ResMut<ClearColor>>,
    mut ambient: Option<ResMut<GlobalAmbientLight>>,
    mut existing_suns: Query<
        (&mut DirectionalLight, &mut Transform, &mut MapSunLight),
        Without<crate::render::sky::SkyPortalSunLight>,
    >,
    mut stock_assets: Option<ResMut<stock::EgwStockAssets>>,
    mut last: Local<Option<usize>>,
    mut saved_clear: Local<Option<Color>>,
) {
    let EgwSpawnAssets {
        mut meshes,
        mut materials,
        mut images,
        mut terrain_materials,
        mut impostor_materials,
        mut q3_materials,
    } = assets;
    if !loaded.is_changed() {
        return;
    }
    let Some(egw) = loaded.egw.as_ref() else {
        state.manifest = None;
        state.reset_world_state();
        if let Some(vs) = companion.vista_state.as_deref_mut() {
            vs.clear();
        }
        if let Some(ws) = companion.water_state.as_deref_mut() {
            water::reset_egw_water_state(ws, companion.fog_state.as_deref_mut());
        }
        if let Some(ps) = companion.probe_state.as_deref_mut() {
            ps.clear();
        }
        *last = None;
        if let (Some(previous), Some(cc)) = (saved_clear.take(), clear_color.as_deref_mut()) {
            cc.0 = previous;
        }
        return;
    };
    // ETGold Worlds have no sky shader surfaces: clear to the open-air haze the distance fog
    // fades into (`atmosphere::egw_atmosphere_fog`), so the horizon has no seam.
    if let Some(cc) = clear_color.as_deref_mut() {
        if saved_clear.is_none() {
            *saved_clear = Some(cc.0);
        }
        let haze = atmosphere::egw_haze_color(&egw.manifest.sun);
        cc.0 = Color::srgb(haze.x, haze.y, haze.z);
    }
    let key = Arc::as_ptr(egw) as usize;
    if *last == Some(key) {
        return;
    }
    *last = Some(key);
    let tier = hw_profile.as_deref().map(|hp| hp.recommendation.tier);
    let limits = state.server_view_limits;
    state.sync_budget_for_settings_tier_and_limits(render_settings.as_deref(), tier, limits);
    state.manifest = Some(egw.manifest.clone());
    state.reset_world_state();

    let gate_tile_size = egw.manifest.tiles.first().map_or(2048.0, |t| t.tile_size);
    state.streaming_gate = lod::CameraStreamingGate::new(
        lod::DEFAULT_STREAMING_MOVE_THRESHOLD,
        lod::DEFAULT_STREAMING_ROT_COS_THRESHOLD,
        gate_tile_size,
    );
    state.instance_lod_gate = lod::CameraStreamingGate::new(
        lod::DEFAULT_STREAMING_MOVE_THRESHOLD,
        lod::DEFAULT_STREAMING_ROT_COS_THRESHOLD,
        gate_tile_size,
    );

    // Consume off-thread prepared assets staged by `load_egw_world` if available (#118).
    let fingerprint = egw_manifest_fingerprint(&egw.manifest, egw.tiles.len());
    let mut prepared = take_prepared_egw_assets(fingerprint);

    if let Some(vs) = companion.vista_state.as_deref_mut() {
        vs.clear();
    }
    if let Some(ws) = companion.water_state.as_deref_mut() {
        water::reset_egw_water_state(ws, companion.fog_state.as_deref_mut());
    }
    if let Some(ps) = companion.probe_state.as_deref_mut() {
        ps.clear();
    }

    let profile = render_settings
        .as_deref()
        .map(RenderSettings::profile)
        .unwrap_or_else(|| RenderSettings::default().profile());
    let map_name = loaded
        .map_name
        .as_deref()
        .unwrap_or(egw.manifest.name.as_str());

    apply_egw_sun_light(
        &mut commands,
        &egw.manifest.sun,
        render_settings.as_deref(),
        ambient.as_deref_mut(),
        &mut existing_suns,
    );

    // #147: optional `.egwsky` scaled 3D skybox vista companion (visual-only on
    // `SKY_PORTAL_SCENE_LAYER` with mirrored unshadowed sun and camera parallax).
    let mut vista_parts_spawned = 0usize;
    let loaded_skybox = prepared
        .as_mut()
        .and_then(|p| p.skybox_3d.take())
        .or_else(|| {
            vfs_res.as_deref().and_then(|vfs| {
                match EgwSkybox3d::load_from_vfs(&vfs.vfs, map_name)? {
                    Ok(sky) => Some(sky),
                    Err(err) => {
                        tracing::warn!(
                            map = %map_name,
                            %err,
                            "invalid .egwsky scaled 3D skybox companion; skipping"
                        );
                        None
                    }
                }
            })
        });
    if let Some(skybox) = loaded_skybox {
        let vista = crate::render::sky::EgwSkybox3dVista::from_egw_skybox(
            &skybox,
            &egw.manifest.sun,
            profile.sun_illuminance_scale,
            profile.ambient_brightness,
        );
        if !vista.model_path.is_empty()
            && let Some(vfs) = vfs_res.as_deref()
        {
            let parts = load_glb_textured_parts(
                &vfs.vfs,
                &vista.model_path,
                &mut meshes,
                &mut materials,
                &mut images,
            );
            for (mesh, mat) in parts {
                let entity = crate::render::sky::spawn_sky_portal_vista_mesh(
                    &mut commands,
                    mesh,
                    mat,
                    Transform::IDENTITY,
                );
                commands.entity(entity).insert(EgwWorldEntity);
                vista_parts_spawned += 1;
            }
        }
        if let Some(sun_dir) = vista.sun_direction_et {
            crate::render::sky::spawn_or_sync_sky_portal_sun(
                &mut commands,
                &mut companion.portal_suns,
                sun_dir,
                vista.sun_color,
                vista.sun_illuminance,
            );
        }
        if let Some(ps) = companion.portal_state.as_deref_mut() {
            ps.map = Some(vista.as_sky_portal());
        }
        if let Some(vs) = companion.vista_state.as_deref_mut() {
            vs.set(vista);
        }
    }

    // #154: optional `EPV1` interior lighting probe grid (`maps/<map>/probes.epv1`).
    let loaded_probe_grid = prepared
        .as_mut()
        .and_then(|p| p.probe_grid.take())
        .or_else(|| {
            vfs_res
                .as_deref()
                .and_then(|vfs| probes::load_egw_probe_grid(&vfs.vfs, &egw.manifest, map_name))
        });
    if let (Some(grid), Some(ps)) = (
        loaded_probe_grid.as_ref(),
        companion.probe_state.as_deref_mut(),
    ) {
        ps.set(grid.clone(), &egw.manifest.sun, profile.ambient_brightness);
    }

    let initial_lod = state.budget.min_cdlod_level.min(MAX_CDLOD_LEVEL);
    let terrain_detail = images.add(build_egw_detail_texture(128, false));
    let default_terrain_mat = materials.add(StandardMaterial {
        base_color: Color::WHITE,
        base_color_texture: Some(terrain_detail.clone()),
        perceptual_roughness: 0.93,
        reflectance: 0.18,
        // Outward-wound border skirts (#119) allow hardware backface culling on every terrain tile.
        double_sided: false,
        cull_mode: Some(bevy::render::render_resource::Face::Back),
        ..default()
    });
    let loaded_materials = vfs_res
        .as_deref()
        .map(|vfs| {
            load_egw_materials(
                vfs,
                &egw.manifest.materials,
                prepared.as_mut().map(|p| &mut p.decoded_materials),
                &mut images,
            )
        })
        .unwrap_or_default();

    // GPU splat-blended terrain when its material plugin is installed (CPU bake otherwise).
    let gpu_terrain = terrain_material::gpu_terrain_enabled(
        tier,
        std::env::var(terrain_material::EGW_TERRAIN_SHADER_ENV)
            .ok()
            .as_deref(),
    );
    let pbr_maps = terrain_material::terrain_pbr_maps_enabled(tier);
    let mut gpu_ctx = terrain_materials
        .as_deref_mut()
        .filter(|_| gpu_terrain)
        .map(|materials| TerrainGpuContext {
            materials,
            white: images.add(build_egw_image(
                image::RgbaImage::from_pixel(1, 1, image::Rgba([255; 4])),
                TextureFormat::Rgba8UnormSrgb,
                true,
            )),
            flat_normal: images.add(terrain_material::build_flat_normal_image()),
            default_orm: images.add(terrain_material::build_default_orm_image(
                terrain_material::EGW_TERRAIN_DEFAULT_ROUGHNESS,
            )),
            pbr_maps,
        });
    let bake_max_dim = if tier == Some(HardwareTier::Software) {
        512
    } else {
        1024
    };
    let mut splat_tiles = 0usize;
    let mut unit_patch_mesh: Option<Handle<Mesh>> = None;
    let quadtree_split_scale = terrain_quadtree::quadtree_split_scale(&state.budget);
    state.quadtree_split_scale = quadtree_split_scale;

    let state = &mut *state;
    // Share `Arc<EgwHeightfieldTileData>` across the renderer & async CDLOD rebuild queue so
    // streaming never clones heightfield samples (#119).
    state.tile_data_arcs = egw
        .tiles
        .iter()
        .map(|(_, data)| Arc::new(data.clone()))
        .collect();

    // Strictly cap initial resident terrain tile builds to `budget.max_resident_tiles` sorted
    // nearest-first around the world spawn anchor (#118).
    let spawn_anchor_et = egw_initial_spawn_anchor(&egw.manifest);
    let initial_resident: HashSet<usize> = lod::select_initial_resident_tiles(
        &egw.manifest.tiles,
        spawn_anchor_et,
        state.budget.max_resident_tiles.max(1),
    )
    .into_iter()
    .collect();
    let evicted_placeholder = state
        .evicted_tile_mesh
        .get_or_insert_with(|| meshes.add(empty_placeholder_mesh()))
        .clone();

    for (idx, (tile, data)) in egw.tiles.iter().enumerate() {
        let cutout_mask = prepared
            .as_mut()
            .and_then(|p| p.tile_cutouts.remove(&idx))
            .or_else(|| {
                vfs_res
                    .as_deref()
                    .and_then(|vfs| load_tile_cutout_mask(&vfs.vfs, map_name, tile, data))
                    .map(Arc::new)
            });
        let has_cutout = cutout_mask.is_some();
        if let Some(mask) = cutout_mask {
            state.tile_cutouts.insert(idx, mask);
        }
        let preloaded_splat = prepared.as_mut().and_then(|p| p.tile_splats.remove(&idx));
        let (tile_mat, style) = resolve_tile_material(
            tile,
            data,
            &egw.tiles,
            &egw.manifest,
            vfs_res.as_deref().map(|v| v.vfs.as_ref()),
            preloaded_splat,
            &loaded_materials,
            &default_terrain_mat,
            &terrain_detail,
            &mut materials,
            &mut images,
            gpu_ctx.as_mut(),
            bake_max_dim,
            quadtree_split_scale,
            has_cutout,
        );
        state.tile_styles.insert(idx, style);
        let is_initial_resident = initial_resident.contains(&idx);
        if is_initial_resident {
            state.resident_tiles.insert(idx, initial_lod);
        }
        let tile_cutout = state.tile_cutouts.get(&idx).map(Arc::as_ref);
        match tile_mat {
            TileMaterial::Standard(mat) => {
                let (mesh_handle, vis, current_lod) = if is_initial_resident {
                    let mesh = build_styled_terrain_tile_mesh(
                        tile,
                        data,
                        initial_lod,
                        style,
                        &egw.tiles,
                        tile_cutout,
                    );
                    (meshes.add(mesh), Visibility::Inherited, initial_lod)
                } else {
                    (evicted_placeholder.clone(), Visibility::Hidden, u32::MAX)
                };
                commands.spawn((
                    Mesh3d(mesh_handle),
                    MeshMaterial3d(mat),
                    Transform::IDENTITY,
                    vis,
                    EgwTerrainTileEntity {
                        tile_index: idx,
                        current_lod,
                    },
                    MapEntity,
                    EgwWorldEntity,
                    Name::new(format!("egw_terrain_{idx}")),
                ));
            }
            TileMaterial::Splat(mat) => {
                splat_tiles += 1;
                if let Some(cutout) = tile_cutout {
                    let (mesh_handle, vis, current_lod) = if is_initial_resident {
                        let mesh = build_styled_terrain_tile_mesh(
                            tile,
                            data,
                            initial_lod,
                            style,
                            &egw.tiles,
                            Some(cutout),
                        );
                        (meshes.add(mesh), Visibility::Inherited, initial_lod)
                    } else {
                        (evicted_placeholder.clone(), Visibility::Hidden, u32::MAX)
                    };
                    commands.spawn((
                        Mesh3d(mesh_handle),
                        MeshMaterial3d(mat),
                        Transform::IDENTITY,
                        vis,
                        EgwTerrainTileEntity {
                            tile_index: idx,
                            current_lod,
                        },
                        MapEntity,
                        EgwWorldEntity,
                        Name::new(format!("egw_terrain_{idx}")),
                    ));
                } else {
                    let patch_mesh = unit_patch_mesh
                        .get_or_insert_with(|| {
                            meshes.add(terrain_quadtree::build_cdlod_unit_patch_mesh(
                                terrain_quadtree::PATCH_GRID_QUADS,
                            ))
                        })
                        .clone();
                    let qt = terrain_quadtree::TerrainTileQuadtree::build(
                        idx,
                        tile,
                        data,
                        terrain_quadtree::QUADTREE_MAX_DEPTH,
                    );
                    for node in &qt.nodes {
                        commands.spawn((
                            Mesh3d(patch_mesh.clone()),
                            MeshMaterial3d(mat.clone()),
                            node.patch_transform(),
                            node.local_aabb(),
                            bevy::camera::visibility::NoAutoAabb,
                            if is_initial_resident && node.node_index == 0 {
                                Visibility::Inherited
                            } else {
                                Visibility::Hidden
                            },
                            terrain_quadtree::EgwTerrainPatchEntity {
                                tile_index: idx,
                                node_index: node.node_index,
                            },
                            MapEntity,
                            EgwWorldEntity,
                        ));
                    }
                    state.terrain_quadtrees.insert(idx, qt);
                }
            }
        }
    }

    // #152: extract water volumes (both turnkey `[[world.water]]` planes and TrenchBroom
    // `CONTENTS_WATER` brushes) into `EgwWaterState` and spawn translucent `EgwWaterSurface`
    // meshes for every water volume not already spawned by `egw_world::stock`.
    let surface_table = prepared
        .as_mut()
        .and_then(|p| p.surface_table.take())
        .or_else(|| {
            vfs_res
                .as_deref()
                .and_then(|vfs| EgwSurfaceTable::load_from_vfs(&vfs.vfs, map_name))
                .and_then(Result::ok)
        });
    let mut egwsurf_water_shaders: HashMap<usize, String> = HashMap::new();
    if let Some(table) = surface_table.as_ref() {
        let default_shaders = etgold_shader::ShaderLibrary::default();
        let shader_lib = vfs_res
            .as_deref()
            .map_or(&default_shaders, |v| v.shaders.as_ref());
        let (_opaque_faces, water_faces) =
            water::partition_egw_brush_faces(&table.faces, shader_lib);
        for face in water_faces {
            egwsurf_water_shaders
                .entry(face.brush as usize)
                .or_insert_with(|| face.shader.clone());
        }
    }
    let water_volumes = water::collect_egw_water_volumes(&egw.manifest, surface_table.as_ref());
    if let Some(ws) = companion.water_state.as_deref_mut() {
        ws.volumes.clone_from(&water_volumes);
        ws.last_sample = None;
    }
    if !water_volumes.is_empty()
        && let Some(fog) = companion.fog_state.as_deref_mut()
    {
        fog.has_liquid = true;
    }
    let mut water_surfaces = 0usize;
    if let Some(q3_mats) = q3_materials.as_deref_mut() {
        let default_settings = RenderSettings::default();
        let active_settings = render_settings.as_deref().unwrap_or(&default_settings);
        let mut vol_iter = water_volumes.iter();
        for (brush_index, brush) in egw.manifest.collision_brushes.iter().enumerate() {
            if water::EgwWaterVolume::from_collision_brush(
                brush,
                water::DEFAULT_EGW_WATER_SHADER,
                water::DEFAULT_EGW_WATER_FOG_COLOR,
                water::DEFAULT_EGW_WATER_FOG_DENSITY,
            )
            .is_none()
            {
                continue;
            }
            let Some(vol) = vol_iter.next() else {
                break;
            };
            if stock_assets
                .as_deref()
                .is_some_and(|s| s.is_textured_brush(brush_index))
            {
                // `egw_world::stock` already built the `.egwsurf` face geometry; its material
                // is upgraded to `EgwWaterSurface` by `upgrade_egw_water_brush_entities_system`.
                continue;
            }
            let shader_name = egwsurf_water_shaders
                .get(&brush_index)
                .map_or(vol.shader.as_str(), String::as_str);
            let shader_def = vfs_res.as_deref().and_then(|v| v.shaders.get(shader_name));
            let (diffuse_tex, normal_tex) =
                resolve_water_textures(vfs_res.as_deref(), shader_name, vol.fog_color, &mut images);
            let water_mat = water::build_egw_water_material(
                shader_name,
                shader_def,
                diffuse_tex,
                normal_tex,
                active_settings,
                Some(vol.fog_color),
            );
            let water_mesh = water::build_egw_water_mesh(
                [vol.mins.x, vol.mins.y],
                [vol.maxs.x, vol.maxs.y],
                vol.water_z,
                512.0,
                1.0,
            );
            let _ = water::spawn_egw_water_surface(
                &mut commands,
                meshes.add(water_mesh),
                q3_mats.add(water_mat),
                format!("egw_water_{brush_index}"),
            );
            water_surfaces += 1;
        }
    }

    // #119: merge solid non-textured cover brushes into spatially chunked `RENDER_WORLD` meshes
    // (1 draw call per 2048×2048 cell instead of 1 entity per brush).
    let concrete_detail = images.add(build_egw_detail_texture(128, true));
    let brush_mat = materials.add(StandardMaterial {
        base_color: Color::srgb(0.56, 0.54, 0.50),
        base_color_texture: Some(concrete_detail),
        perceptual_roughness: 0.88,
        ..default()
    });
    let cover_chunks = prepared
        .as_mut()
        .and_then(|p| {
            p.take_matching_cover_chunks(
                stock_assets.as_deref(),
                egw.manifest.collision_brushes.len(),
            )
        })
        .unwrap_or_else(|| {
            props::build_chunked_cover_brush_meshes_filtered(
                &egw.manifest.collision_brushes,
                props::DEFAULT_COVER_BRUSH_CHUNK_SIZE,
                |brush_index| {
                    stock_assets
                        .as_deref()
                        .is_some_and(|s| s.is_textured_brush(brush_index))
                },
            )
        });
    let mut brushes = 0usize;
    let cover_brush_chunks = cover_chunks.len();
    for chunk in cover_chunks {
        brushes += chunk.brush_count;
        let (cx, cy) = chunk.chunk;
        commands.spawn((
            Mesh3d(meshes.add(chunk.mesh)),
            MeshMaterial3d(brush_mat.clone()),
            Transform::IDENTITY,
            Visibility::Inherited,
            crate::render::lighting::MapEntity,
            EgwWorldEntity,
            Name::new(format!("egw_cover_chunk_{cx}_{cy}")),
        ));
    }

    // Load every referenced prop model once (collision-only `col_*` nodes stripped), keeping its
    // bounds / averaged colour for culling radii, impostors and merged HLOD proxies.
    let mut models: HashMap<String, props::EgwPropModel> = HashMap::new();
    if let Some(vfs) = vfs_res.as_deref() {
        for inst in &egw.manifest.instances {
            let paths = std::iter::once(&inst.model_path)
                .chain(inst.lod_models.iter().map(|lod| &lod.model_path));
            for path in paths {
                if !models.contains_key(path) {
                    // Stock `.md3` / Q3-shaded models come prepared from `stock` (#138).
                    let model = stock_assets
                        .as_deref_mut()
                        .and_then(|s| s.take_model(path))
                        .unwrap_or_else(|| {
                            props::load_prop_model(&vfs.vfs, path, &mut meshes, &mut materials)
                        });
                    models.insert(path.clone(), model);
                }
            }
        }
    }
    state.instance_table = Some(EgwInstanceLodTable::build(
        &egw.manifest.instances,
        |path| models.get(path).and_then(|m| m.info).map(|i| i.radius()),
    ));

    // One merged, vertex-coloured HLOD proxy per `hlod_cluster` ID built from every member's
    // coarsest LOD (initially hidden; shown by `update_egw_world_instance_lod_system` once the
    // whole cluster is distant).
    let mut cluster_members: BTreeMap<u32, Vec<&EgwInstance>> = BTreeMap::new();
    for inst in &egw.manifest.instances {
        if let Some(cluster_id) = inst.hlod_cluster {
            cluster_members.entry(cluster_id).or_default().push(inst);
        }
    }
    let mut hlod_clusters = 0usize;
    if !cluster_members.is_empty() {
        let hlod_mat = materials.add(StandardMaterial {
            base_color: Color::WHITE,
            perceptual_roughness: 0.94,
            ..default()
        });
        for (cluster_id, members) in cluster_members {
            let mut builder = props::HlodProxyBuilder::default();
            for inst in members {
                let Some(tf) = props::instance_transform(inst) else {
                    continue;
                };
                let coarsest = instance_level_model_path(inst, lod::coarsest_lod_level(inst));
                let scene = [coarsest, inst.model_path.as_str()]
                    .into_iter()
                    .filter_map(|path| models.get(path))
                    .find(|m| !m.parts.is_empty())
                    .and_then(|m| m.scene.clone());
                let merged = scene.is_some_and(|scene| builder.add_scene(&scene, &tf));
                if !merged {
                    match models.get(&inst.model_path).and_then(|m| m.info) {
                        Some(info) => builder.add_box(
                            info.bounds_min,
                            info.bounds_max,
                            &tf,
                            info.average_srgb,
                        ),
                        None => builder.add_fallback_box(&tf),
                    }
                }
            }
            let Some(mesh) = builder.build() else {
                continue;
            };
            hlod_clusters += 1;
            commands.spawn((
                Mesh3d(meshes.add(mesh)),
                MeshMaterial3d(hlod_mat.clone()),
                Transform::IDENTITY,
                Visibility::Hidden,
                // Distant HLOD cluster proxies sit beyond CSM shadow range (#139).
                bevy::light::NotShadowCaster,
                EgwHlodClusterEntity { cluster_id },
                crate::render::lighting::MapEntity,
                EgwWorldEntity,
                Name::new(format!("egw_hlod_{cluster_id}")),
            ));
        }
    }

    // Bake one hemi-octahedral impostor atlas per unique prop archetype when GPU impostors are
    // available, and batch non-occluder scattered props into spatial chunks (1 draw call per
    // archetype per 4096-unit cell, #139).
    let use_octahedral = impostor_materials.is_some()
        && impostor::octahedral_impostors_enabled(
            tier,
            std::env::var(impostor::EGW_OCTAHEDRAL_IMPOSTORS_ENV)
                .ok()
                .as_deref(),
        );
    if !use_octahedral {
        state.budget.octahedral_impostors = false;
        state.base_budget.octahedral_impostors = false;
    }

    struct BakedArchetype {
        sphere_center_bevy: Vec3,
        sphere_radius: f32,
        material: Handle<impostor::EgwImpostorMaterial>,
    }
    let mut baked_impostors: HashMap<String, Option<BakedArchetype>> = HashMap::new();
    let mut impostor_chunks: BTreeMap<(String, (i32, i32)), impostor::ImpostorChunkBuilder> =
        BTreeMap::new();

    let imp_dist = state.budget.impostor_switch_distance;
    // Align impostor fade-in with the lower edge of the `Impostor -> Mesh` hysteresis deadband
    // (`imp_dist * (1 - LOD_HYSTERESIS_FRACTION)`) so an approaching prop is always 100% opaque
    // as an impostor until the exact distance where its 3D mesh root becomes visible again (no
    // invisible gap between fade-in and hysteresis switch).
    let imp_fade_end = imp_dist * (1.0 - lod::LOD_HYSTERESIS_FRACTION);
    let fade_half = impostor::IMPOSTOR_FADE_HALF_WIDTH;
    let imp_fade_start = (imp_fade_end - fade_half).max(0.0);
    let lod_fade_half = 384.0_f32;
    let max_prop_cull = state
        .budget
        .cosmetic_cull_distance
        .max(state.budget.lod_prop_cull_distance);
    let chunk_fade_range = Vec4::new(
        imp_fade_start,
        imp_fade_end,
        (max_prop_cull - fade_half * 1.5).max(imp_dist),
        max_prop_cull,
    );

    // #139: pre-count qualifying outdoor scatter props per `(archetype, 2048-unit chunk)` so
    // dense foliage/rock clusters collapse into GPU-culled, `VisibilityRange`-switched chunk
    // batches instead of thousands of individual ECS entities.
    let mut scatter_chunk_counts: HashMap<(&str, (i32, i32)), usize> = HashMap::new();
    for inst in &egw.manifest.instances {
        if inst.gameplay_occluder
            || inst.hlod_cluster.is_some()
            || inst.portal_area >= 0
            || inst.lod_models.len() > 1
            || stock::is_q3_model_path(&inst.model_path)
            || props::instance_transform(inst).is_none()
        {
            continue;
        }
        let Some(primary) = models.get(&inst.model_path).filter(|m| !m.parts.is_empty()) else {
            continue;
        };
        if !primary.parts.iter().all(|(h, _)| meshes.get(h).is_some()) {
            continue;
        }
        if let Some(lod1) = inst.lod_models.first()
            && let Some(m1) = models.get(&lod1.model_path).filter(|m| !m.parts.is_empty())
            && !m1.parts.iter().all(|(h, _)| meshes.get(h).is_some())
        {
            continue;
        }
        let probe_lit = loaded_probe_grid.as_ref().is_some_and(|grid| {
            probes::is_position_sheltered_or_lit(
                grid,
                Vec3::from_array(inst.origin) + Vec3::new(0.0, 0.0, 32.0),
            )
        });
        if probe_lit {
            continue;
        }
        let chunk_key = props::scatter_chunk_key([inst.origin[0], inst.origin[1]]);
        *scatter_chunk_counts
            .entry((inst.model_path.as_str(), chunk_key))
            .or_insert(0) += 1;
    }

    let mut scatter_batches: BTreeMap<ScatterBatchKey, ScatterBatchAccum> = BTreeMap::new();
    let mut batched_scatter_instances = 0usize;
    let mut props = 0usize;
    let mut impostors: HashMap<String, (Handle<Mesh>, Handle<StandardMaterial>, Vec3)> =
        HashMap::new();
    for (idx, inst) in egw.manifest.instances.iter().enumerate() {
        let Some(primary) = models.get(&inst.model_path).filter(|m| !m.parts.is_empty()) else {
            continue;
        };
        let Some(root_tf) = props::instance_transform(inst) else {
            continue;
        };
        let prop_radius = primary
            .info
            .map_or(lod::DEFAULT_PROP_BOUND_RADIUS, |i| i.radius())
            * root_tf.scale.x;
        // Shadow-caster budget (#119, #139): small cosmetic props and far LODs skip CSM shadows.
        let primary_casts_shadows =
            inst.gameplay_occluder || props::prop_should_cast_shadow(0, false, false, prop_radius);

        // Baked hemi-octahedral chunked impostor for non-occluder, non-HLOD props.
        let stock_md3 = stock::is_q3_model_path(&inst.model_path);
        let mut chunked_impostor = false;
        if use_octahedral && !inst.gameplay_occluder && inst.hlod_cluster.is_none() && !stock_md3 {
            let entry = baked_impostors
                .entry(inst.model_path.clone())
                .or_insert_with(|| {
                    let coarsest_path =
                        instance_level_model_path(inst, lod::coarsest_lod_level(inst));
                    // Prefer LOD0 (`inst.model_path`) when baking the archetype atlas once at load
                    // so distant foliage/tree impostors preserve the full canopy silhouette rather
                    // than baking a sparser LOD1 approximation.
                    let (chosen_path, scene) = [inst.model_path.as_str(), coarsest_path]
                        .into_iter()
                        .filter_map(|p| {
                            models.get(p).and_then(|m| m.scene.as_ref()).map(|s| (p, s))
                        })
                        .next()?;
                    // Re-read embedded glTF images once per masked archetype when stripped (#139).
                    let reloaded_scene = if scene_needs_embedded_alpha_images(scene) {
                        vfs_res
                            .as_deref()
                            .and_then(|v| read_glb_scene(&v.vfs, chosen_path))
                    } else {
                        None
                    };
                    let bake_scene = reloaded_scene.as_ref().unwrap_or(scene.as_ref());
                    let vfs_shaders = vfs_res
                        .as_deref()
                        .map(|v| (v.vfs.as_ref(), v.shaders.as_ref()));
                    let atlas = impostor::bake_hemi_octahedral_atlas_from_vfs(
                        bake_scene,
                        primary.info.as_ref(),
                        impostor::IMPOSTOR_ATLAS_GRID,
                        impostor::IMPOSTOR_CELL_PIXELS,
                        vfs_shaders,
                    )?;
                    let imp_mats = impostor_materials.as_deref_mut()?;
                    let material = impostor::create_impostor_material(
                        &atlas,
                        chunk_fade_range,
                        &mut images,
                        imp_mats,
                    );
                    Some(BakedArchetype {
                        sphere_center_bevy: atlas.sphere_center_bevy,
                        sphere_radius: atlas.sphere_radius,
                        material,
                    })
                });
            if let Some(baked) = entry {
                let center_world = root_tf.transform_point(baked.sphere_center_bevy);
                let world_radius = baked.sphere_radius * root_tf.scale.x;
                let yaw_rad = inst.angles_deg[1].to_radians();
                let chunk_key = impostor::impostor_chunk_key([inst.origin[0], inst.origin[1]]);
                impostor_chunks
                    .entry((inst.model_path.clone(), chunk_key))
                    .or_default()
                    .push(center_world, world_radius, yaw_rad, [1.0, 1.0, 1.0, 1.0]);
                chunked_impostor = true;
            }
        }

        let probe_lit = loaded_probe_grid.as_ref().is_some_and(|grid| {
            probes::is_position_sheltered_or_lit(
                grid,
                Vec3::from_array(inst.origin) + Vec3::new(0.0, 0.0, 32.0),
            )
        });

        // #139: merge dense outdoor scatter clusters into spatially chunked GPU-culled batches.
        let scatter_chunk = props::scatter_chunk_key([inst.origin[0], inst.origin[1]]);
        let qualifies_scatter = !inst.gameplay_occluder
            && inst.hlod_cluster.is_none()
            && inst.portal_area < 0
            && inst.lod_models.len() <= 1
            && !stock_md3
            && !probe_lit
            && scatter_chunk_counts
                .get(&(inst.model_path.as_str(), scatter_chunk))
                .copied()
                .unwrap_or(0)
                >= props::SCATTER_BATCH_MIN_INSTANCES;
        if qualifies_scatter {
            let lod1_model = inst
                .lod_models
                .first()
                .and_then(|l| models.get(&l.model_path))
                .filter(|m| !m.parts.is_empty());
            let far_cutoff = if chunked_impostor {
                imp_fade_end
            } else if lod1_model.is_some() {
                max_prop_cull
            } else {
                state.budget.cosmetic_cull_distance
            };
            let lod0_cutoff = inst
                .lod_models
                .first()
                .map_or(far_cutoff, |l| l.max_distance.min(far_cutoff));
            let (s_lod0_range, s_lod1_range) = scatter_chunk_visibility_ranges(
                lod1_model.is_some(),
                lod0_cutoff,
                lod_fade_half,
                far_cutoff,
                fade_half,
            );
            let mut merged_any = false;
            for (part_index, (mesh_handle, mat)) in primary.parts.iter().enumerate() {
                if let Some(src_mesh) = meshes.get(mesh_handle) {
                    let key = ScatterBatchKey {
                        model_path: inst.model_path.clone(),
                        chunk: scatter_chunk,
                        lod_level: 0,
                        part_index,
                    };
                    let entry = scatter_batches
                        .entry(key)
                        .or_insert_with(|| ScatterBatchAccum {
                            builder: props::StaticScatterBatchBuilder::default(),
                            material: mat.clone(),
                            visibility_range: s_lod0_range.clone(),
                            casts_shadows: primary_casts_shadows,
                        });
                    entry.casts_shadows |= primary_casts_shadows;
                    if entry.builder.push_mesh(src_mesh, &root_tf) {
                        merged_any = true;
                    }
                }
            }
            if let (Some(m1), Some(lod1_range)) = (lod1_model, s_lod1_range) {
                let lod1_shadows = props::prop_should_cast_shadow(1, false, false, prop_radius);
                for (part_index, (mesh_handle, mat)) in m1.parts.iter().enumerate() {
                    if let Some(src_mesh) = meshes.get(mesh_handle) {
                        let key = ScatterBatchKey {
                            model_path: inst.model_path.clone(),
                            chunk: scatter_chunk,
                            lod_level: 1,
                            part_index,
                        };
                        let entry =
                            scatter_batches
                                .entry(key)
                                .or_insert_with(|| ScatterBatchAccum {
                                    builder: props::StaticScatterBatchBuilder::default(),
                                    material: mat.clone(),
                                    visibility_range: lod1_range.clone(),
                                    casts_shadows: lod1_shadows,
                                });
                        entry.casts_shadows |= lod1_shadows;
                        let _ = entry.builder.push_mesh(src_mesh, &root_tf);
                    }
                }
            }
            if merged_any {
                batched_scatter_instances += 1;
                continue;
            }
        }

        // Flat fallback quad impostor when octahedral baking isn't active/available (e.g. Software
        // tier or headless tests without `EgwImpostorMaterialPlugin`).
        let collapsible = !chunked_impostor
            && !inst.gameplay_occluder
            && inst.lod_models.is_empty()
            && !stock_md3;
        let impostor = collapsible.then(|| {
            impostors
                .entry(inst.model_path.clone())
                .or_insert_with(|| {
                    let info = primary.info.as_ref();
                    let (mesh, offset) = props::build_prop_impostor(info);
                    (
                        meshes.add(mesh),
                        materials.add(props::prop_impostor_material(info)),
                        offset,
                    )
                })
                .clone()
        });

        // Native GPU `VisibilityRange` dithered cross-fade along the whole LOD chain
        // (`LOD0 <-> LOD1 <-> ... <-> Impostor`) for every prop that has LOD models, so no mesh
        // swap is a single-frame pop on fog-free worlds (#139). Props without a baked impostor
        // (occluders, HLOD cluster members, tiers without octahedral impostors) keep their
        // coarsest model until the CPU pass hides the root.
        //
        // `lod_chain` holds the prop's distinct drawable models, finest first.
        // `lod_models[j].max_distance` is hand-over `j` under both manifest conventions:
        // `[primary @ near, lod1 @ far]` and the `lod1_model` shorthand `[lod1 @ switch]`.
        let mut lod_chain: Vec<&str> = vec![inst.model_path.as_str()];
        for lod in &inst.lod_models {
            let path = lod.model_path.as_str();
            if !lod_chain.contains(&path) && models.get(path).is_some_and(|m| !m.parts.is_empty()) {
                lod_chain.push(path);
            }
        }
        let dithered_lods = lod_chain.len() > 1;
        let lod_ranges = if dithered_lods {
            let boundaries: Vec<f32> = inst
                .lod_models
                .iter()
                .take(lod_chain.len() - 1)
                .map(|lod| lod.max_distance)
                .collect();
            dithered_lod_chain_ranges(
                &boundaries,
                lod_fade_half,
                chunked_impostor.then_some((imp_fade_start, imp_fade_end)),
            )
        } else {
            Vec::new()
        };
        let lod_range_for = |path: &str| {
            lod_chain
                .iter()
                .position(|p| *p == path)
                .and_then(|level| lod_ranges.get(level))
        };

        props += 1;

        // #119: flatten single-LOD single-part props directly onto their root entity (zero
        // `EgwLodMeshPart` child entities and zero `Transform` hierarchy traversal overhead).
        if inst.lod_models.is_empty()
            && primary.parts.len() == 1
            && impostor.is_none()
            && !dithered_lods
            && let [(mesh, mat)] = primary.parts.as_slice()
        {
            use crate::render::lighting::LightgridTemplate;
            use crate::render::visual_lab::VisualLabFoliageSway;

            let mut ent = EgwInstanceEntity::new(idx, Vec::new(), None);
            ent.chunked_impostor = chunked_impostor;
            ent.flat_root_mesh = true;

            let mut root_cmd = match mat {
                crate::render::models::ModelMaterial::Standard(h) => commands.spawn((
                    Mesh3d(mesh.clone()),
                    MeshMaterial3d(h.clone()),
                    root_tf,
                    Visibility::Inherited,
                    crate::render::lighting::MapEntity,
                    EgwWorldEntity,
                    ent,
                )),
                crate::render::models::ModelMaterial::Enhanced(h) => commands.spawn((
                    Mesh3d(mesh.clone()),
                    MeshMaterial3d(h.clone()),
                    root_tf,
                    Visibility::Inherited,
                    crate::render::lighting::MapEntity,
                    EgwWorldEntity,
                    ent,
                )),
            };
            if !primary_casts_shadows {
                root_cmd.insert(bevy::light::NotShadowCaster);
            }
            if probe_lit {
                root_cmd.insert((probes::EgwProbeLit, LightgridTemplate(mat.clone())));
            }
            if let Some(sway) = meshes.get(mesh).and_then(VisualLabFoliageSway::from_mesh) {
                root_cmd.insert((
                    sway.padded_aabb(),
                    bevy::camera::visibility::NoAutoAabb,
                    sway,
                ));
            }
            continue;
        }

        let mut lod_levels: Vec<Entity> = Vec::with_capacity(1 + inst.lod_models.len());
        let mut impostor_entity = None;
        let root_entity = commands
            .spawn((
                root_tf,
                Visibility::default(),
                crate::render::lighting::MapEntity,
                EgwWorldEntity,
            ))
            .with_children(|parent| {
                let primary_root = spawn_lod_group(
                    parent,
                    &primary.parts,
                    &meshes,
                    Visibility::Inherited,
                    primary_casts_shadows,
                    lod_range_for(inst.model_path.as_str()),
                    probe_lit,
                );
                lod_levels.push(primary_root);
                let mut spawned: Vec<(&str, Entity)> =
                    vec![(inst.model_path.as_str(), primary_root)];
                for (lod_idx, lod) in inst.lod_models.iter().enumerate() {
                    let path = lod.model_path.as_str();
                    let entity = if let Some(&(_, e)) = spawned.iter().find(|(p, _)| *p == path) {
                        e
                    } else if let Some(model) = models.get(path).filter(|m| !m.parts.is_empty()) {
                        let vis = if dithered_lods {
                            Visibility::Inherited
                        } else {
                            Visibility::Hidden
                        };
                        let lod_casts_shadows = inst.gameplay_occluder
                            || props::prop_should_cast_shadow(
                                lod_idx + 1,
                                false,
                                false,
                                prop_radius,
                            );
                        let e = spawn_lod_group(
                            parent,
                            &model.parts,
                            &meshes,
                            vis,
                            lod_casts_shadows,
                            lod_range_for(path),
                            probe_lit,
                        );
                        spawned.push((path, e));
                        e
                    } else {
                        // Missing LOD model: keep drawing the next finer level.
                        lod_levels.last().copied().unwrap_or(primary_root)
                    };
                    lod_levels.push(entity);
                }
                impostor_entity = impostor.map(|(imp_mesh, imp_mat, imp_offset)| {
                    parent
                        .spawn((
                            Mesh3d(imp_mesh),
                            MeshMaterial3d(imp_mat),
                            Transform::from_translation(imp_offset),
                            Visibility::Hidden,
                            // Camera-facing quads would cast view-dependent shadows.
                            bevy::light::NotShadowCaster,
                            EgwImpostorQuad,
                        ))
                        .id()
                });
            })
            .id();
        let mut ent = EgwInstanceEntity::new(idx, lod_levels, impostor_entity);
        ent.dithered_lods = dithered_lods;
        ent.chunked_impostor = chunked_impostor;
        let mut root_cmd = commands.entity(root_entity);
        root_cmd.insert(ent);
        if probe_lit {
            root_cmd.insert(probes::EgwProbeLit);
        }
    }

    // Finalize GPU-culled static scatter chunks (#139).
    let mut scatter_chunk_entities = 0usize;
    for (key, accum) in scatter_batches {
        use crate::render::visual_lab::VisualLabFoliageSway;

        let built_chunks = accum.builder.build();
        for chunk in built_chunks {
            let sway = VisualLabFoliageSway::from_mesh(&chunk.mesh);
            let aabb = sway.map_or(chunk.aabb, |s| s.padded_aabb());
            let mesh_handle = meshes.add(chunk.mesh);
            let (cx, cy) = key.chunk;
            let marker = gpu_culling::EgwScatterChunkEntity {
                chunk: key.chunk,
                lod_level: u16::from(key.lod_level),
                instance_count: chunk.instance_count,
            };
            let mut ec = match &accum.material {
                crate::render::models::ModelMaterial::Standard(h) => commands.spawn((
                    Mesh3d(mesh_handle),
                    MeshMaterial3d(h.clone()),
                    Transform::IDENTITY,
                    Visibility::Inherited,
                    accum.visibility_range.clone(),
                    aabb,
                    bevy::camera::visibility::NoAutoAabb,
                    marker,
                    crate::render::lighting::MapEntity,
                    EgwWorldEntity,
                    Name::new(format!("egw_scatter_{cx}_{cy}_lod{}", key.lod_level)),
                )),
                crate::render::models::ModelMaterial::Enhanced(h) => commands.spawn((
                    Mesh3d(mesh_handle),
                    MeshMaterial3d(h.clone()),
                    Transform::IDENTITY,
                    Visibility::Inherited,
                    accum.visibility_range.clone(),
                    aabb,
                    bevy::camera::visibility::NoAutoAabb,
                    marker,
                    crate::render::lighting::MapEntity,
                    EgwWorldEntity,
                    Name::new(format!("egw_scatter_{cx}_{cy}_lod{}", key.lod_level)),
                )),
            };
            if !accum.casts_shadows {
                ec.insert(bevy::light::NotShadowCaster);
            }
            if let Some(sway) = sway {
                ec.insert(sway);
            }
            scatter_chunk_entities += 1;
        }
    }
    state.scatter_stats = gpu_culling::EgwScatterStats {
        batched_instances: batched_scatter_instances,
        scatter_chunk_entities,
    };

    let mut impostor_chunk_entities = 0usize;
    for ((model_path, (cx, cy)), builder) in impostor_chunks {
        let Some(Some(baked)) = baked_impostors.get(&model_path) else {
            continue;
        };
        let Some((mesh, aabb)) = builder.build() else {
            continue;
        };
        impostor_chunk_entities += 1;
        commands.spawn((
            Mesh3d(meshes.add(mesh)),
            MeshMaterial3d(baked.material.clone()),
            Transform::IDENTITY,
            aabb,
            bevy::camera::visibility::NoAutoAabb,
            Visibility::Inherited,
            bevy::light::NotShadowCaster,
            EgwImpostorChunkEntity,
            crate::render::lighting::MapEntity,
            EgwWorldEntity,
            Name::new(format!("egw_impostor_chunk_{cx}_{cy}")),
        ));
    }
    drop(models);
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
                    let preparsed = prepared
                        .as_ref()
                        .and_then(|p| p.prefab_bsps.get(&prefab.bsp_path))
                        .map(Arc::as_ref);
                    load_bsp_prefab_parts(
                        &vfs.vfs,
                        &prefab.bsp_path,
                        preparsed,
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
        initial_resident = state.resident_tiles.len(),
        splat_tiles,
        cutout_tiles = state.tile_cutouts.len(),
        brushes,
        cover_brush_chunks,
        water_volumes = water_volumes.len(),
        water_surfaces,
        vista_parts = vista_parts_spawned,
        has_probes = loaded_probe_grid.is_some(),
        hlod_clusters,
        scatter_batched = batched_scatter_instances,
        scatter_chunks = scatter_chunk_entities,
        impostor_chunks = impostor_chunk_entities,
        props,
        prefabs,
        "spawned ETGold World scene"
    );
}

/// Resolve server-enforced [`ServerViewLimits`] (`sv_minViewDist`, `sv_fogDist`).
///
/// [`GlobalFogState`] mirrors the live `CS_SYSTEMINFO` every frame (`sync_global_fog_system`, which
/// runs earlier in `PostUpdate`), so it is preferred over parsing the gamestate's info string.
/// When `GlobalFogState` is absent, `cache` gates `InfoString::parse` on raw `CS_SYSTEMINFO`
/// changes so streaming never allocates every frame (#104).
///
/// [`GlobalFogState`]: crate::render::fog::GlobalFogState
fn resolve_server_view_limits(
    fog_state: Option<&crate::render::fog::GlobalFogState>,
    session: Option<&crate::bridge::ClientGameSession>,
    cache: &mut EgwServerViewLimitsCache,
    fallback: ServerViewLimits,
) -> ServerViewLimits {
    if let Some(fog) = fog_state {
        return fog.server_view_limits;
    }
    if let Some(gs) = session
        .and_then(|s| s.net.as_ref())
        .filter(|n| n.state() >= ConnectionState::Primed)
        .and_then(|n| n.gamestate())
    {
        let raw = gs
            .configstrings
            .get(&etgold_net::CS_SYSTEMINFO)
            .map_or("", String::as_str);
        return cache.resolve(raw);
    }
    let _ = cache.clear();
    fallback
}

/// Conservative visible portal-area set for CPU portal-culling fallback (#52), written into the
/// reused `visible` set; returns `false` when no portal culling applies.
///
/// - When `camera_et` sits inside one or more [`EgwPortalArea`] volumes, only those areas and
///   their open `connected_areas` (filtered by [`crate::render::AreaMask`]) are visible.
/// - When `camera_et` is outdoors and `area_mask` has closed bits, all non-closed areas remain
///   visible; otherwise no portal culling applies.
///
/// [`EgwPortalArea`]: etgold_bsp::EgwPortalArea
fn resolve_visible_portal_areas(
    manifest: &EgwManifest,
    camera_et: Vec3,
    area_mask: Option<&crate::render::AreaMask>,
    visible: &mut HashSet<i32>,
) -> bool {
    visible.clear();
    if manifest.portal_areas.is_empty() {
        return false;
    }
    let has_mask = area_mask.is_some_and(|m| !m.0.is_empty());
    let is_open = |id: i32| area_mask.is_none_or(|m| !m.is_closed(id));

    let mut inside_any = false;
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
        return true;
    }
    if has_mask {
        for area in &manifest.portal_areas {
            if is_open(area.area_id) {
                visible.insert(area.area_id);
            }
        }
        return true;
    }
    false
}

/// Per-frame CDLOD terrain tile streaming system (#52, #54): syncs per-tier and server-enforced
/// budgets, sizes the world camera's far plane and atmospheric haze for the `.egw` world
/// ([`atmosphere`]), runs [`EgwWorldRenderState::update_tile_streaming`] against the main camera,
/// rebuilds terrain tile meshes when their CDLOD level changes, and hides + releases GPU buffers
/// for tiles evicted beyond `budget.max_resident_tiles`.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_egw_world_streaming_system(
    loaded: Res<crate::render::LoadedMapAssets>,
    hw_profile: Option<Res<HardwareProfileState>>,
    render_settings: Option<Res<RenderSettings>>,
    session: Option<Res<crate::bridge::ClientGameSession>>,
    mut fog_state: Option<ResMut<crate::render::fog::GlobalFogState>>,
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
    mut projections: Query<
        &mut Projection,
        (
            With<Camera3d>,
            With<FreeCamController>,
            Without<crate::render::sky::SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut tiles: Query<
        (&mut EgwTerrainTileEntity, &mut Mesh3d, &mut Visibility),
        Without<terrain_quadtree::EgwTerrainPatchEntity>,
    >,
    mut patches: Query<
        (&terrain_quadtree::EgwTerrainPatchEntity, &mut Visibility),
        Without<EgwTerrainTileEntity>,
    >,
) {
    let Some(egw) = loaded.egw.as_ref() else {
        // Leaving an `.egw` world: hand the classic far plane back to BSP maps, and drop the
        // haze unless a newly loaded BSP already replaced it with its own map fog.
        if state.camera_far_applied {
            for mut projection in &mut projections {
                if perspective_far(&projection).is_some_and(|f| f != DEFAULT_CAMERA_FAR) {
                    set_perspective_far(&mut projection, DEFAULT_CAMERA_FAR);
                }
            }
            state.camera_far_applied = false;
        }
        if let Some(haze) = state.applied_haze {
            if let Some(fog) = fog_state.as_mut()
                && fog.map == Some(haze)
            {
                fog.map = None;
            }
            state.applied_haze = None;
        }
        return;
    };
    let state = &mut *state;
    let tier = hw_profile.as_deref().map(|hp| hp.recommendation.tier);
    let limits = resolve_server_view_limits(
        fog_state.as_deref(),
        session.as_deref(),
        &mut state.systeminfo_limits_cache,
        state.server_view_limits,
    );
    state.sync_budget_for_settings_tier_and_limits(render_settings.as_deref(), tier, limits);
    if state.manifest.is_none() {
        state.manifest = Some(egw.manifest.clone());
    }

    // View distance (#52 §6.2): cache far plane per active budget so stationary frames don't
    // recompute world diagonal every frame (#118).
    let far = match state.cached_world_far {
        Some((cached_budget, cached_far)) if cached_budget == state.budget => cached_far,
        _ => {
            let computed = atmosphere::egw_camera_far(&egw.manifest, &state.budget);
            state.cached_world_far = Some((state.budget, computed));
            computed
        }
    };
    for mut projection in &mut projections {
        if perspective_far(&projection).is_some_and(|f| f != far) {
            set_perspective_far(&mut projection, far);
        }
    }
    state.camera_far_applied = true;
    let (camera_et, camera_forward_et) = match cameras.iter().next() {
        Some(cam_gt) => (
            Some(bevy_to_et_pos(cam_gt.translation())),
            bevy_to_et_pos(cam_gt.forward().as_vec3()),
        ),
        None => (None, Vec3::X),
    };
    if let Some(fog) = fog_state.as_mut() {
        let haze = atmosphere::egw_atmosphere_fog_for_world(
            &egw.manifest,
            &state.budget,
            limits,
            camera_et,
        );
        match haze {
            Some(spec) => {
                if fog.map != Some(spec) {
                    fog.map = Some(spec);
                }
                state.applied_haze = Some(spec);
            }
            None => {
                if let Some(prev) = state.applied_haze.take()
                    && fog.map == Some(prev)
                {
                    fog.map = None;
                }
            }
        }
    }

    let Some(camera_et) = camera_et else {
        return;
    };

    // Ensure shared `Arc<EgwHeightfieldTileData>` handles exist even when tests construct
    // `EgwWorldRenderState` without running `spawn_egw_world_system` (#119).
    if state.tile_data_arcs.len() != egw.tiles.len() {
        state.tile_data_arcs = egw
            .tiles
            .iter()
            .map(|(_, data)| Arc::new(data.clone()))
            .collect();
    }

    // Gate terrain streaming scans with `CameraStreamingGate` so stationary cameras skip tile
    // scoring and ECS scans (#118).
    if state.resident_tiles.is_empty() && !egw.tiles.is_empty() {
        state.streaming_gate.invalidate();
    }
    let streaming_updated = state
        .streaming_gate
        .should_update(camera_et, camera_forward_et);

    if streaming_updated {
        state.update_tile_streaming_in_place(camera_et);

        let evicted_placeholder = state
            .evicted_tile_mesh
            .get_or_insert_with(|| meshes.add(empty_placeholder_mesh()))
            .clone();

        for (mut tile_ent, mut mesh_3d, mut vis) in &mut tiles {
            if let Some(&target_lod) = state.resident_tiles.get(&tile_ent.tile_index) {
                if tile_ent.current_lod != u32::MAX {
                    vis.set_if_neq(Visibility::Inherited);
                }
                if tile_ent.current_lod != target_lod
                    && !state
                        .terrain_rebuild_queue
                        .has_pending_level(tile_ent.tile_index, target_lod)
                    && let (Some((tile, _)), Some(data_arc)) = (
                        egw.tiles.get(tile_ent.tile_index),
                        state.tile_data_arcs.get(tile_ent.tile_index),
                    )
                {
                    let style = state
                        .tile_styles
                        .get(&tile_ent.tile_index)
                        .copied()
                        .unwrap_or_else(|| TerrainTileStyle::procedural(tile));
                    let cutout_mask = state.tile_cutouts.get(&tile_ent.tile_index).cloned();
                    state
                        .terrain_rebuild_queue
                        .enqueue(async_terrain::TerrainRebuildJob {
                            tile_index: tile_ent.tile_index,
                            cdlod_level: target_lod,
                            tile: tile.clone(),
                            data: Arc::clone(data_arc),
                            skirt_depth: DEFAULT_TERRAIN_SKIRT_DEPTH,
                            include_vertex_colors: style.biome_tint,
                            uv_repeat: style.uv_repeat,
                            cutout_mask,
                        });
                }
            } else {
                vis.set_if_neq(Visibility::Hidden);
                state.terrain_rebuild_queue.cancel_tile(tile_ent.tile_index);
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

    // Always commit at most `MAX_TERRAIN_COMMITS_PER_FRAME` completed off-thread terrain rebuilds
    // per frame (even after the camera stops moving) so frame pacing stays smooth (#118).
    if state.terrain_rebuild_queue.pending_count() > 0 {
        let completed = state
            .terrain_rebuild_queue
            .drain_completed(async_terrain::MAX_TERRAIN_COMMITS_PER_FRAME);
        if !completed.is_empty() {
            let evicted_placeholder = state
                .evicted_tile_mesh
                .get_or_insert_with(|| meshes.add(empty_placeholder_mesh()))
                .clone();
            for done in completed {
                if state.resident_tiles.get(&done.tile_index).copied() != Some(done.cdlod_level) {
                    continue;
                }
                for (mut tile_ent, mut mesh_3d, mut vis) in &mut tiles {
                    if tile_ent.tile_index == done.tile_index {
                        let old_handle = std::mem::replace(&mut mesh_3d.0, meshes.add(done.mesh));
                        if old_handle != evicted_placeholder {
                            let _ = meshes.remove(old_handle.id());
                        }
                        tile_ent.current_lod = done.cdlod_level;
                        vis.set_if_neq(Visibility::Inherited);
                        break;
                    }
                }
            }
        }
    }

    // Update GPU-displaced sub-tile CDLOD quadtree patch splits (#139) gated on movement so
    // stationary cameras skip per-frame quadtree traversal (#118). Splits depend on the camera
    // position only: Bevy frustum-culls each patch per view, so turning never needs a re-select
    // and off-screen patches keep casting sun shadows into the view.
    let refresh_sq =
        terrain_quadtree::QUADTREE_REFRESH_DISTANCE * terrain_quadtree::QUADTREE_REFRESH_DISTANCE;
    if !state.terrain_quadtrees.is_empty()
        && (streaming_updated
            || state
                .quadtree_camera
                .is_none_or(|prev| prev.distance_squared(camera_et) > refresh_sq))
    {
        state.quadtree_camera = Some(camera_et);
        let split_scale = state.quadtree_split_scale;
        let min_cdlod_level = state.budget.min_cdlod_level;
        for (&tile_idx, qt) in &state.terrain_quadtrees {
            let active = state.quadtree_active.entry(tile_idx).or_default();
            if state.resident_tiles.contains_key(&tile_idx) {
                qt.select_visible(camera_et, split_scale, min_cdlod_level, active);
            } else {
                active.clear();
                active.resize(qt.nodes.len(), false);
            }
        }
        for (patch, mut vis) in &mut patches {
            let on = state
                .quadtree_active
                .get(&patch.tile_index)
                .and_then(|v| v.get(patch.node_index))
                .copied()
                .unwrap_or(false);
            vis.set_if_neq(if on {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            });
        }
    }
}

/// Camera travel (Quake units, squared) before visible impostors are re-aimed at the camera.
const IMPOSTOR_REORIENT_DIST_SQ: f32 = 8.0 * 8.0;
/// Yaw change (radians) below which an impostor keeps its current facing.
const IMPOSTOR_YAW_EPSILON: f32 = 0.015;

/// Turn `impostor` (a child of an instance root at `root`) to face `camera_bevy` about the
/// vertical axis; returns the new world yaw when it was rewritten.
fn orient_impostor(
    impostor: Option<Entity>,
    previous_yaw: f32,
    root: &GlobalTransform,
    camera_bevy: Vec3,
    force: bool,
    transforms: &mut Query<&mut Transform, (With<EgwImpostorQuad>, Without<Camera3d>)>,
) -> Option<f32> {
    let impostor = impostor?;
    let to_cam = camera_bevy - root.translation();
    let horiz = Vec2::new(to_cam.x, to_cam.z);
    if !horiz.is_finite() || horiz.length_squared() <= 1e-4 {
        return None;
    }
    let yaw = horiz.x.atan2(horiz.y);
    let delta = (yaw - previous_yaw + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU)
        - std::f32::consts::PI;
    if !force && delta.abs() < IMPOSTOR_YAW_EPSILON {
        return None;
    }
    let mut tf = transforms.get_mut(impostor).ok()?;
    tf.rotation = root.rotation().inverse() * Quat::from_rotation_y(yaw);
    Some(yaw)
}

/// Per-frame `.egw` static prop LOD, HLOD cluster, impostor billboard, and conservative
/// portal/occluder visibility culling system (#52, #54).
///
/// Representation choices depend on camera *position* only. Frustum culling is left to Bevy,
/// which tests every prop per view: culling against the main camera here hid the sun-shadow
/// casters standing beside or behind the player, and (because this pass is gated on a few degrees
/// of turn) left props missing at the screen edge until the next re-evaluation.
///
/// Choices come from [`EgwInstanceLodTable::evaluate`] (one flat float pass over reused buffers,
/// no strings or allocations); ECS writes only happen for instances whose choice changed, plus
/// re-aiming visible impostors once the camera has moved. The tier / server budget is synced by
/// [`update_egw_world_streaming_system`], which runs first.
#[allow(clippy::type_complexity)]
pub fn update_egw_world_instance_lod_system(
    area_mask: Option<Res<crate::render::AreaMask>>,
    mut state: ResMut<EgwWorldRenderState>,
    cameras: Query<
        &GlobalTransform,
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
    if state.manifest.is_none() {
        if !state.instance_frame.choices.is_empty() {
            state.instance_frame = EgwInstanceLodFrame::default();
        }
        return;
    }
    let Some(cam_gt) = cameras.iter().next() else {
        return;
    };
    let camera_bevy = cam_gt.translation();
    let camera_et = bevy_to_et_pos(camera_bevy);
    let camera_forward_et = bevy_to_et_pos(cam_gt.forward().as_vec3());

    let state = &mut *state;
    let Some(manifest) = state.manifest.as_ref() else {
        return;
    };
    if area_mask.as_ref().is_some_and(|m| m.is_changed())
        || state.instance_frame.choices.len() != manifest.instances.len()
    {
        state.instance_lod_gate.invalidate();
    }
    if !state
        .instance_lod_gate
        .should_update(camera_et, camera_forward_et)
    {
        return;
    }
    let use_portals = resolve_visible_portal_areas(
        manifest,
        camera_et,
        area_mask.as_deref(),
        &mut state.portal_scratch,
    );
    if state
        .instance_table
        .as_ref()
        .is_none_or(|t| t.len() != manifest.instances.len())
    {
        state.instance_table = Some(EgwInstanceLodTable::build(&manifest.instances, |_| None));
    }
    let Some(table) = state.instance_table.as_ref() else {
        return;
    };
    table.evaluate(
        &manifest.instances,
        camera_et,
        None,
        use_portals.then_some(&state.portal_scratch),
        &state.budget,
        &mut state.instance_frame,
    );
    let frame = &state.instance_frame;

    let reorient = state
        .impostor_camera
        .is_none_or(|p| p.distance_squared(camera_bevy) > IMPOSTOR_REORIENT_DIST_SQ);
    if reorient {
        state.impostor_camera = Some(camera_bevy);
    }

    for (mut inst, mut root_vis, inst_gt) in &mut instances {
        let choice = frame
            .choices
            .get(inst.instance_index)
            .copied()
            .unwrap_or_default();
        if inst.active == Some(choice) {
            if choice == InstanceLodChoice::Impostor
                && reorient
                && let Some(yaw) = orient_impostor(
                    inst.impostor_entity,
                    inst.impostor_yaw,
                    inst_gt,
                    camera_bevy,
                    false,
                    &mut impostor_transforms,
                )
            {
                inst.impostor_yaw = yaw;
            }
            continue;
        }
        match choice {
            InstanceLodChoice::Mesh(level) => {
                root_vis.set_if_neq(Visibility::Inherited);
                if !inst.flat_root_mesh {
                    if inst.dithered_lods {
                        // Bevy's native `VisibilityRange` cross-fades `lod_levels` on the GPU.
                        for &child in &inst.lod_levels {
                            if let Ok(mut vis) = child_vis.get_mut(child) {
                                vis.set_if_neq(Visibility::Inherited);
                            }
                        }
                    } else {
                        let target = inst.level_entity(level);
                        for &child in &inst.lod_levels {
                            if let Ok(mut vis) = child_vis.get_mut(child) {
                                vis.set_if_neq(if Some(child) == target {
                                    Visibility::Inherited
                                } else {
                                    Visibility::Hidden
                                });
                            }
                        }
                    }
                }
                if let Some(imp) = inst.impostor_entity
                    && let Ok(mut vis) = child_vis.get_mut(imp)
                {
                    vis.set_if_neq(Visibility::Hidden);
                }
            }
            InstanceLodChoice::Impostor => {
                if inst.chunked_impostor {
                    // Rendered by the shared spatially chunked `EgwImpostorChunkEntity` (#139).
                    root_vis.set_if_neq(Visibility::Hidden);
                } else if let Some(imp) = inst.impostor_entity {
                    root_vis.set_if_neq(Visibility::Inherited);
                    for &child in &inst.lod_levels {
                        if let Ok(mut vis) = child_vis.get_mut(child) {
                            vis.set_if_neq(Visibility::Hidden);
                        }
                    }
                    if let Ok(mut vis) = child_vis.get_mut(imp) {
                        vis.set_if_neq(Visibility::Inherited);
                    }
                    if let Some(yaw) = orient_impostor(
                        Some(imp),
                        inst.impostor_yaw,
                        inst_gt,
                        camera_bevy,
                        true,
                        &mut impostor_transforms,
                    ) {
                        inst.impostor_yaw = yaw;
                    }
                } else {
                    // No impostor was spawned (e.g. octahedral bake skipped on a masked prop):
                    // keep the coarsest 3D LOD visible instead of making the prop vanish.
                    root_vis.set_if_neq(Visibility::Inherited);
                    let fallback = inst.lod_levels.last().copied();
                    for &child in &inst.lod_levels {
                        if let Ok(mut vis) = child_vis.get_mut(child) {
                            vis.set_if_neq(if Some(child) == fallback {
                                Visibility::Inherited
                            } else {
                                Visibility::Hidden
                            });
                        }
                    }
                }
            }
            InstanceLodChoice::HlodCluster(_) | InstanceLodChoice::Culled => {
                root_vis.set_if_neq(Visibility::Hidden);
            }
        }
        inst.active = Some(choice);
    }

    for (hlod, mut vis) in &mut hlod_clusters {
        vis.set_if_neq(if table.is_cluster_active(frame, hlod.cluster_id) {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }
}

/// Spawn one hidden-or-shown LOD group (a [`EgwLodMeshPart`]) under an `.egw` instance root.
/// Single-part LODs spawn directly as the `EgwLodMeshPart` entity without an extra wrapper node
/// (#139).
fn spawn_lod_group(
    parent: &mut ChildSpawnerCommands,
    parts: &[(Handle<Mesh>, crate::render::models::ModelMaterial)],
    meshes: &Assets<Mesh>,
    visibility: Visibility,
    cast_shadows: bool,
    visibility_range: Option<&bevy::camera::visibility::VisibilityRange>,
    probe_lit: bool,
) -> Entity {
    use crate::render::lighting::LightgridTemplate;
    use crate::render::visual_lab::VisualLabFoliageSway;

    if let [(mesh, mat)] = parts {
        let mut ec = match mat {
            crate::render::models::ModelMaterial::Standard(h) => parent.spawn((
                Mesh3d(mesh.clone()),
                MeshMaterial3d(h.clone()),
                Transform::IDENTITY,
                visibility,
                EgwLodMeshPart,
            )),
            crate::render::models::ModelMaterial::Enhanced(h) => parent.spawn((
                Mesh3d(mesh.clone()),
                MeshMaterial3d(h.clone()),
                Transform::IDENTITY,
                visibility,
                EgwLodMeshPart,
            )),
        };
        if !cast_shadows {
            ec.insert(bevy::light::NotShadowCaster);
        }
        if let Some(range) = visibility_range {
            ec.insert(range.clone());
        }
        if probe_lit {
            ec.insert(LightgridTemplate(mat.clone()));
        }
        if let Some(sway) = meshes.get(mesh).and_then(VisualLabFoliageSway::from_mesh) {
            ec.insert((
                sway.padded_aabb(),
                bevy::camera::visibility::NoAutoAabb,
                sway,
            ));
        }
        return ec.id();
    }
    parent
        .spawn((Transform::IDENTITY, visibility, EgwLodMeshPart))
        .with_children(|group| {
            for (mesh, mat) in parts {
                let sway = meshes.get(mesh).and_then(VisualLabFoliageSway::from_mesh);
                if probe_lit {
                    let mut ec = match mat {
                        crate::render::models::ModelMaterial::Standard(h) => {
                            group.spawn((Mesh3d(mesh.clone()), MeshMaterial3d(h.clone())))
                        }
                        crate::render::models::ModelMaterial::Enhanced(h) => {
                            group.spawn((Mesh3d(mesh.clone()), MeshMaterial3d(h.clone())))
                        }
                    };
                    ec.insert(LightgridTemplate(mat.clone()));
                    if !cast_shadows {
                        ec.insert(bevy::light::NotShadowCaster);
                    }
                    if let Some(range) = visibility_range {
                        ec.insert(range.clone());
                    }
                    if let Some(sway) = sway {
                        ec.insert((
                            sway.padded_aabb(),
                            bevy::camera::visibility::NoAutoAabb,
                            sway,
                        ));
                    }
                } else {
                    stock::spawn_part_with_options(
                        group,
                        mesh,
                        mat,
                        cast_shadows,
                        visibility_range,
                        sway,
                    );
                }
            }
        })
        .id()
}

/// Read a static `.glb` from the VFS into Bevy meshes + PBR materials (empty on any error);
/// collision-only `col_*` nodes are never drawn.
pub fn load_glb_parts(
    vfs: &etgold_vfs::Vfs,
    path: &str,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
) -> Vec<(Handle<Mesh>, Handle<StandardMaterial>)> {
    let Some(scene) = read_glb_scene(vfs, path) else {
        return Vec::new();
    };
    glb_scene_parts(&scene, meshes, materials)
}

/// Bevy meshes + PBR materials for every primitive of an id Tech 3-axis `scene`.
pub fn glb_scene_parts(
    scene: &etgold_models::GlbScene,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
) -> Vec<(Handle<Mesh>, Handle<StandardMaterial>)> {
    if scene.primitives.is_empty() {
        return Vec::new();
    }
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
            let mut mesh = crate::render::models::glb_primitive_to_bevy_mesh(prim);
            mesh.asset_usage = RenderAssetUsages::RENDER_WORLD;
            let mat = prim
                .material
                .and_then(|i| mats.get(i).cloned())
                .unwrap_or_else(|| default_mat.clone());
            (meshes.add(mesh), mat)
        })
        .collect()
}

/// Parse a `.glb` from the VFS and convert it to id Tech 3 axes (`None`, logged, on error).
///
/// Primitives of collision-only `col_*` nodes (compiled into collision brushes at build time)
/// are stripped, so nothing rendered from the scene ever draws them.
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
            let stripped = props::strip_collision_only_primitives(&mut scene);
            if stripped > 0 {
                tracing::trace!(%path, stripped, "skipped collision-only glb nodes");
            }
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
        match mesh.indices() {
            Some(Indices::U32(idx)) => idx
                .as_chunks::<3>()
                .0
                .iter()
                .map(|t| [t[0], t[1], t[2]].map(|i| Vec3::from_array(pos[i as usize])))
                .collect(),
            Some(Indices::U16(idx)) => idx
                .as_chunks::<3>()
                .0
                .iter()
                .map(|t| [t[0], t[1], t[2]].map(|i| Vec3::from_array(pos[usize::from(i)])))
                .collect(),
            None => panic!("mesh indices"),
        }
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
            layer_surface_flags: Vec::new(),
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

        // Brushes far from the world origin (Iron Valley bastions / blast walls, Tank Arena
        // walls) must keep every face (#83): closed, outward, and spanning their whole bounds.
        let assert_closed_hull = |brush: &etgold_bsp::EgwCollisionBrush, faces: usize| {
            let mesh = brush_mesh(brush).expect("off-origin hull");
            let tris = triangles(&mesh);
            let lo = Vec3::from_array(brush.mins);
            let hi = Vec3::from_array(brush.maxs);
            let center = et_to_bevy_pos((lo + hi) * 0.5);
            let mut area_sum = Vec3::ZERO;
            let mut total_area = 0.0;
            let mut face_normals: Vec<Vec3> = Vec::new();
            for [a, b, c] in &tris {
                let normal = (*b - *a).cross(*c - *a);
                let face_center = (*a + *b + *c) / 3.0;
                assert!(normal.dot(face_center - center) > 0.0, "face points inward");
                area_sum += normal;
                total_area += normal.length();
                let unit = normal.normalize();
                if !face_normals.iter().any(|n| n.dot(unit) > 0.999) {
                    face_normals.push(unit);
                }
            }
            assert_eq!(
                face_normals.len(),
                faces,
                "every brush plane keeps its face"
            );
            assert!(area_sum.length() < total_area * 1e-4, "hull is not closed");
            let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
                mesh.attribute(Mesh::ATTRIBUTE_POSITION)
            else {
                panic!("positions");
            };
            let (mut mesh_lo, mut mesh_hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
            for p in pos {
                let et = bevy_to_et_pos(Vec3::from_array(*p));
                mesh_lo = mesh_lo.min(et);
                mesh_hi = mesh_hi.max(et);
            }
            assert!(
                (mesh_lo - lo).abs().max_element() < 0.5,
                "{mesh_lo} vs {lo}"
            );
            assert!(
                (mesh_hi - hi).abs().max_element() < 0.5,
                "{mesh_hi} vs {hi}"
            );
        };
        for (x, y) in [(1400.0, 2600.0), (-5050.0, -1650.0), (9600.0, 2800.0)] {
            assert_closed_hull(
                &etgold_bsp::EgwCollisionBrush {
                    mins: [x - 96.0, y - 24.0, 0.0],
                    maxs: [x + 96.0, y + 24.0, 160.0],
                    contents: 1,
                    planes: Vec::new(),
                },
                6,
            );
        }
        // Explicit planes (with a 45-degree chamfer along the top +X edge) far off-origin.
        let (x0, y0) = (-9600.0_f32, 2800.0_f32);
        let lo = Vec3::new(x0 - 128.0, y0 - 64.0, 0.0);
        let hi = Vec3::new(x0 + 128.0, y0 + 64.0, 96.0);
        let chamfer_n = Vec3::new(1.0, 0.0, 1.0).normalize();
        let chamfer_p = Vec3::new(hi.x, y0, hi.z - 32.0);
        let plane = |n: Vec3, d: f32| etgold_bsp::EgwBrushPlane {
            normal: n.to_array(),
            dist: d,
            surface_flags: 0,
        };
        let chamfered = etgold_bsp::EgwCollisionBrush {
            mins: lo.to_array(),
            maxs: hi.to_array(),
            contents: 1,
            planes: vec![
                plane(Vec3::X, hi.x),
                plane(Vec3::NEG_X, -lo.x),
                plane(Vec3::Y, hi.y),
                plane(Vec3::NEG_Y, -lo.y),
                plane(Vec3::Z, hi.z),
                plane(Vec3::NEG_Z, -lo.z),
                plane(chamfer_n, chamfer_n.dot(chamfer_p)),
            ],
        };
        assert_closed_hull(&chamfered, 7);

        // A yaw-rotated cover wall with the world compiler's axial bevel planes (they only touch
        // the hull along its vertical corner edges): bevels add no stray faces.
        let yaw = 11.8_f32.to_radians();
        let (fwd, side) = (
            Vec3::new(yaw.cos(), -yaw.sin(), 0.0),
            Vec3::new(yaw.sin(), yaw.cos(), 0.0),
        );
        let (half_len, half_thick, z0, z1) = (700.0, 200.0, 65.0, 105.0);
        let c = Vec3::new(4800.0, -9000.0, 0.0);
        let corners: Vec<Vec3> = [(1.0, 1.0), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)]
            .iter()
            .map(|&(a, b)| c + fwd * (half_len * a) + side * (half_thick * b))
            .collect();
        let (mut blo, mut bhi) = (
            Vec3::new(f32::MAX, f32::MAX, z0),
            Vec3::new(f32::MIN, f32::MIN, z1),
        );
        for p in &corners {
            blo = blo.min(p.with_z(z0));
            bhi = bhi.max(p.with_z(z1));
        }
        let mut wall_planes = vec![
            plane(fwd, fwd.dot(c) + half_len),
            plane(-fwd, -fwd.dot(c) + half_len),
            plane(side, side.dot(c) + half_thick),
            plane(-side, -side.dot(c) + half_thick),
            plane(Vec3::Z, z1),
            plane(Vec3::NEG_Z, -z0),
        ];
        wall_planes.extend([
            plane(Vec3::X, bhi.x),
            plane(Vec3::NEG_X, -blo.x),
            plane(Vec3::Y, bhi.y),
            plane(Vec3::NEG_Y, -blo.y),
        ]);
        let wall = etgold_bsp::EgwCollisionBrush {
            mins: blo.to_array(),
            maxs: bhi.to_array(),
            contents: 1,
            planes: wall_planes,
        };
        assert_closed_hull(&wall, 6);
        // Duplicate coplanar planes draw once.
        let mut doubled = chamfered.clone();
        doubled.planes.push(plane(Vec3::Z, hi.z));
        assert_closed_hull(&doubled, 7);
        assert_eq!(
            triangles(&brush_mesh(&doubled).expect("hull")).len(),
            triangles(&brush_mesh(&chamfered).expect("hull")).len()
        );
    }

    #[test]
    fn nodraw_brush_faces_are_not_drawn() {
        let nodraw = etgold_physics::SURF_NODRAW;
        let lo = Vec3::new(9000.0, 9000.0, 0.0);
        let hi = Vec3::new(9064.0, 9064.0, 64.0);
        let axial = |flags: [u32; 6]| etgold_bsp::EgwCollisionBrush {
            mins: lo.to_array(),
            maxs: hi.to_array(),
            contents: etgold_physics::CONTENTS_SOLID,
            planes: [
                (Vec3::X, hi.x),
                (Vec3::NEG_X, -lo.x),
                (Vec3::Y, hi.y),
                (Vec3::NEG_Y, -lo.y),
                (Vec3::Z, hi.z),
                (Vec3::NEG_Z, -lo.z),
            ]
            .iter()
            .zip(flags)
            .map(|(&(n, dist), surface_flags)| etgold_bsp::EgwBrushPlane {
                normal: n.to_array(),
                dist,
                surface_flags,
            })
            .collect(),
        };
        // Prop `col_*` collision: every face SURF_NODRAW -> nothing to draw.
        assert!(brush_mesh(&axial([nodraw; 6])).is_none());
        // Mixed: the NODRAW top still clips the sides but is not drawn.
        let mesh = brush_mesh(&axial([0, 0, 0, 0, nodraw, 0])).expect("sides");
        let tris = triangles(&mesh);
        assert_eq!(tris.len(), 10);
        for [a, b, c] in tris {
            let normal = (b - a).cross(c - a).normalize();
            assert!(normal.y < 0.99, "no top face");
            for p in [a, b, c] {
                assert!(
                    bevy_to_et_pos(p).z <= hi.z + 0.01,
                    "sides end at the NODRAW top"
                );
            }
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
            layer_surface_flags: Vec::new(),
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
            grass_mask_path: None,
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
            grass_layers: Vec::new(),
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
                layer_surface_flags: Vec::new(),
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
        drain_streaming_rebuilds(&mut app);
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
        drain_streaming_rebuilds(&mut app);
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
                EgwInstanceEntity::new(0, vec![crate_lod0, crate_lod1], Some(crate_imp)),
            ))
            .id();

        let barn_root = app
            .world_mut()
            .spawn((
                Visibility::Inherited,
                GlobalTransform::from(Transform::from_translation(et_to_bevy_pos(Vec3::new(
                    5000.0, 0.0, 0.0,
                )))),
                EgwInstanceEntity::new(1, Vec::new(), None),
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
                EgwInstanceEntity::new(2, vec![pine_lod0], Some(pine_imp)),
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
                EgwInstanceEntity::new(3, vec![hedge_lod0], None),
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
            .init_resource::<Assets<impostor::EgwImpostorMaterial>>()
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
            layer_surface_flags: Vec::new(),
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
            layer_surface_flags: Vec::new(),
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
            orm_ktx2_path: None,
            orm_fallback_path: None,
            surface_flags: 0,
            uv_world_size: None,
        }];
        let egw_assets = std::sync::Arc::new(EgwWorldAssets {
            manifest,
            tiles: vec![(tile0, data.clone()), (tile1, data)],
        });

        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Image>>()
            .init_resource::<Assets<impostor::EgwImpostorMaterial>>()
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
            .init_resource::<Assets<impostor::EgwImpostorMaterial>>()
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

    #[test]
    fn egw_world_wires_per_layer_surface_flags_and_terrain_pbr_maps() {
        use etgold_physics::{CollisionWorld, MASK_SOLID, SURF_GRASS, SURF_GRAVEL, SURF_SNOW};

        let root = temp_vfs_dir("terrain_pbr_surf");
        let etmain = root.join("etmain");
        std::fs::create_dir_all(etmain.join("maps/pbr_map")).expect("create map dir");

        let mut splat = image::RgbaImage::new(4, 4);
        for y in 0..4 {
            for x in 0..4 {
                let px = if x < 2 {
                    image::Rgba([255, 0, 0, 0])
                } else {
                    image::Rgba([0, 255, 0, 0])
                };
                splat.put_pixel(x, y, px);
            }
        }
        write_png_file(&etmain.join("maps/pbr_map/tile_0_splat.png"), &splat);
        write_png_file(
            &etmain.join("textures/pbr/grass.png"),
            &image::RgbaImage::from_pixel(4, 4, image::Rgba([80, 140, 60, 255])),
        );
        write_png_file(
            &etmain.join("textures/pbr/grass_n.png"),
            &image::RgbaImage::from_pixel(4, 4, image::Rgba([140, 128, 250, 255])),
        );
        write_png_file(
            &etmain.join("textures/pbr/grass_orm.png"),
            &image::RgbaImage::from_pixel(4, 4, image::Rgba([210, 190, 0, 255])),
        );
        write_png_file(
            &etmain.join("textures/pbr/snow.png"),
            &image::RgbaImage::from_pixel(4, 4, image::Rgba([235, 240, 248, 255])),
        );
        write_png_file(
            &etmain.join("textures/pbr/snow_r.png"),
            &image::RgbaImage::from_pixel(4, 4, image::Rgba([120, 120, 120, 255])),
        );

        let tile = EgwHeightfieldTile {
            origin_xy: [0.0, 0.0],
            tile_size: 1024.0,
            resolution: 9,
            min_z: 0.0,
            max_z: 128.0,
            height_path: "maps/pbr_map/tile_0.ehf".to_owned(),
            splat_path: Some("maps/pbr_map/tile_0_splat.png".to_owned()),
            surface_flags: SURF_GRAVEL,
            material_layers: vec!["grass".to_owned(), "snow".to_owned()],
            layer_surface_flags: Vec::new(),
        };
        let data = EgwHeightfieldTileData {
            width: 9,
            height: 9,
            min_z: 0.0,
            max_z: 128.0,
            samples: vec![0; 81],
        };
        std::fs::write(etmain.join(&tile.height_path), data.encode_ehf()).expect("write ehf");

        let mut manifest = test_manifest(vec![tile], Vec::new());
        manifest.materials = vec![
            EgwMaterialRef {
                name: "grass".to_owned(),
                ktx2_path: None,
                fallback_path: "textures/pbr/grass.png".to_owned(),
                normal_ktx2_path: None,
                normal_fallback_path: None,
                orm_ktx2_path: None,
                orm_fallback_path: None,
                surface_flags: SURF_GRASS,
                uv_world_size: None,
            },
            EgwMaterialRef {
                name: "snow".to_owned(),
                ktx2_path: None,
                fallback_path: "textures/pbr/snow.png".to_owned(),
                normal_ktx2_path: None,
                normal_fallback_path: None,
                orm_ktx2_path: None,
                orm_fallback_path: None,
                surface_flags: SURF_SNOW,
                uv_world_size: None,
            },
        ];
        std::fs::write(
            etmain.join("maps/pbr_map.egw"),
            manifest.to_manifest_string().expect("serialize egw"),
        )
        .expect("write egw");

        let vfs = std::sync::Arc::new(
            etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, &root, "etmain"))
                .expect("mount vfs"),
        );

        // 1. `load_egw_world` wires splat weights into `EgwCollisionWorld` for per-layer SURF_*.
        let (egw_assets, world) = load_egw_world(&vfs, "pbr_map").expect("load_egw_world");
        let grass_hit = world.box_trace(
            Vec3::new(256.0, 512.0, 64.0),
            Vec3::new(256.0, 512.0, -32.0),
            Vec3::ZERO,
            Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        let snow_hit = world.box_trace(
            Vec3::new(768.0, 512.0, 64.0),
            Vec3::new(768.0, 512.0, -32.0),
            Vec3::ZERO,
            Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        assert_eq!(grass_hit.surface_flags, SURF_GRASS);
        assert_eq!(snow_hit.surface_flags, SURF_SNOW);

        // 2. On High tier, GPU splat material discovers `_n`, `_orm`, and `_r` sidecars and sets
        //    per-layer PBR bits (layer 0 normal + layer 0/1 ORM => 0b0011_0001).
        let egw_assets = std::sync::Arc::new(egw_assets);
        let spawn_for_tier = |tier: HardwareTier| -> terrain_material::EgwTerrainMaterial {
            let default_hp = HardwareProfileState::default();
            let hp = HardwareProfileState {
                recommendation: crate::hardware_profile::HardwareRecommendation {
                    tier,
                    ..default_hp.recommendation
                },
                ..default_hp
            };
            let mut app = App::new();
            app.init_resource::<Assets<Mesh>>()
                .init_resource::<Assets<StandardMaterial>>()
                .init_resource::<Assets<Image>>()
                .init_resource::<Assets<terrain_material::EgwTerrainMaterial>>()
                .init_resource::<Assets<impostor::EgwImpostorMaterial>>()
                .init_resource::<EgwWorldRenderState>()
                .init_resource::<ClearColor>()
                .insert_resource(hp)
                .insert_resource(crate::render::MapVfsResource {
                    vfs: std::sync::Arc::clone(&vfs),
                    shaders: std::sync::Arc::new(etgold_shader::ShaderLibrary::default()),
                })
                .insert_resource(crate::render::LoadedMapAssets {
                    egw: Some(std::sync::Arc::clone(&egw_assets)),
                    ..Default::default()
                })
                .add_systems(Update, spawn_egw_world_system);
            app.update();
            let mats = app
                .world()
                .resource::<Assets<terrain_material::EgwTerrainMaterial>>();
            let (_, mat) = mats.iter().next().expect("terrain splat material");
            mat.clone()
        };

        let high_mat = spawn_for_tier(HardwareTier::High);
        assert!(high_mat.base.normal_map_texture.is_none());
        assert_eq!(high_mat.extension.params.info.w as u32, 0b0011_0001);

        // 3. On Low tier, per-layer PBR sampling stays disabled (`info.w == 0`).
        let low_mat = spawn_for_tier(HardwareTier::Low);
        assert!(low_mat.base.normal_map_texture.is_none());
        assert_eq!(low_mat.extension.params.info.w, 0.0);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn egw_systeminfo_view_limits_cache_reuses_parsed_limits_until_changed() {
        let mut cache = EgwServerViewLimitsCache::default();
        let sys_a = r"\sv_pure\1\sv_minViewDist\6000\sv_fogDist\10000";
        let sys_b = r"\sv_pure\1\sv_minViewDist\6000\sv_fogDist\14000";

        let first = cache.resolve(sys_a);
        assert_eq!(first.min_view_dist, Some(6_000.0));
        assert_eq!(first.fog_dist, Some(10_000.0));
        assert_eq!(cache.parse_count, 1);

        // Unchanged raw CS_SYSTEMINFO hits cache without invoking InfoString::parse.
        assert_eq!(cache.resolve(sys_a), first);
        assert_eq!(cache.parse_count, 1);

        // Updated CS_SYSTEMINFO invalidates cache and parses once.
        let second = cache.resolve(sys_b);
        assert_eq!(second.fog_dist, Some(14_000.0));
        assert_eq!(cache.parse_count, 2);

        // Disconnect clears cached limits; reconnect parses cleanly.
        assert!(cache.clear());
        assert!(!cache.clear());
        assert_eq!(cache.resolve(sys_b), second);
        assert_eq!(cache.parse_count, 3);
    }

    #[test]
    fn egw_world_loads_ecm1_cutout_for_collision_and_omits_cutout_mesh_triangles() {
        use etgold_physics::{CollisionWorld, MASK_SOLID};

        let root = temp_vfs_dir("ecm1_cutout");
        let etmain = root.join("etmain");
        std::fs::create_dir_all(etmain.join("maps/bunker_map")).expect("create map dir");

        let tile = EgwHeightfieldTile {
            origin_xy: [0.0, 0.0],
            tile_size: 1024.0,
            resolution: 9,
            min_z: 0.0,
            max_z: 128.0,
            height_path: "maps/bunker_map/tile_0.ehf".to_owned(),
            splat_path: None,
            surface_flags: 0,
            material_layers: Vec::new(),
            layer_surface_flags: Vec::new(),
        };
        let data = EgwHeightfieldTileData {
            width: 9,
            height: 9,
            min_z: 0.0,
            max_z: 128.0,
            samples: vec![u16::MAX / 2; 81],
        };
        std::fs::write(etmain.join(&tile.height_path), data.encode_ehf()).expect("write ehf");

        // Punch a 2x2 bunker entrance at cells (3..=4, 3..=4) -> XY in [384..640, 384..640].
        let mut mask = EgwHeightfieldCutoutMask::new(8, 8).expect("8x8 cutout");
        for cy in 3..=4 {
            for cx in 3..=4 {
                mask.set_cell_cutout(cx, cy, true);
            }
        }
        let cutout_path = EgwHeightfieldCutoutMask::vfs_path_for_tile(&tile.height_path);
        std::fs::write(etmain.join(&cutout_path), mask.encode_ecm1()).expect("write ecm1");

        let manifest = test_manifest(vec![tile.clone()], Vec::new());
        std::fs::write(
            etmain.join("maps/bunker_map.egw"),
            manifest.to_manifest_string().expect("serialize egw"),
        )
        .expect("write egw");
        let vfs = std::sync::Arc::new(
            etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, &root, "etmain"))
                .expect("mount vfs"),
        );

        // 1. Client `load_egw_world` attaches ECM1 cutout so collision passes through the hole.
        let (egw_assets, world) = load_egw_world(&vfs, "bunker_map").expect("load_egw_world");
        let hole_trace = world.box_trace(
            Vec3::new(512.0, 512.0, 128.0),
            Vec3::new(512.0, 512.0, -64.0),
            Vec3::ZERO,
            Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        assert!(
            (hole_trace.fraction - 1.0).abs() < 1e-5,
            "trace through ECM1 cutout hole must not hit terrain: fraction={}",
            hole_trace.fraction
        );
        let solid_trace = world.box_trace(
            Vec3::new(128.0, 128.0, 128.0),
            Vec3::new(128.0, 128.0, -64.0),
            Vec3::ZERO,
            Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        assert!(solid_trace.fraction < 1.0, "solid cell must hit terrain");

        // 2. Terrain meshing omits the 4 punched cells (64 -> 60 quads = 120 triangles).
        let mesh = build_terrain_tile_mesh_with_cutout(&tile, &data, 0, 0.0, &[], Some(&mask));
        let tris = triangles(&mesh);
        assert_eq!(tris.len(), (8 * 8 - 4) * 2);
        for [a, b, c] in tris {
            let centroid = bevy_to_et_pos((a + b + c) / 3.0);
            let in_hole = centroid.x > 384.5
                && centroid.x < 639.5
                && centroid.y > 384.5
                && centroid.y < 639.5;
            assert!(!in_hole, "triangle centroid leaked into cutout: {centroid}");
        }

        // 3. `spawn_egw_world_system` caches cutout masks on `EgwWorldRenderState`.
        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Image>>()
            .init_resource::<Assets<impostor::EgwImpostorMaterial>>()
            .init_resource::<EgwWorldRenderState>()
            .init_resource::<ClearColor>()
            .insert_resource(crate::render::MapVfsResource {
                vfs,
                shaders: std::sync::Arc::new(etgold_shader::ShaderLibrary::default()),
            })
            .insert_resource(crate::render::LoadedMapAssets {
                egw: Some(std::sync::Arc::new(egw_assets)),
                map_name: Some("bunker_map".to_owned()),
                ..Default::default()
            })
            .add_systems(Update, spawn_egw_world_system);
        app.update();
        assert!(
            app.world()
                .resource::<EgwWorldRenderState>()
                .tile_cutouts
                .contains_key(&0)
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn spawn_egw_world_wires_skybox_3d_water_and_epv1_probes_with_unload_cleanup() {
        let root = temp_vfs_dir("companions");
        let etmain = root.join("etmain");
        std::fs::create_dir_all(etmain.join("maps/fjord")).expect("create map dir");

        // Write `.egwsky` companion (brush/camera-only vista with parallax & fog).
        let skybox = EgwSkybox3d {
            version: etgold_bsp::EGW_SKYBOX_3D_FORMAT_VERSION,
            model: String::new(),
            scale: 0.0625,
            world_origin: [0.0, 0.0, 0.0],
            portal_origin: [32.0, -16.0, 8.0],
            rotation_deg: [0.0, 15.0, 0.0],
            clip_near: Some(0.5),
            clip_far: Some(8_192.0),
            fog: Some(etgold_bsp::EgwSkybox3dFog {
                color: [0.5, 0.6, 0.72],
                near: 64.0,
                far: 2_048.0,
            }),
        };
        std::fs::write(
            etmain.join(EgwSkybox3d::vfs_path("fjord")),
            skybox.to_toml_string().expect("serialize egwsky"),
        )
        .expect("write egwsky");

        // Write `EPV1` probe grid.
        let probe_grid = etgold_bsp::EgwProbeGrid {
            mins: [-128.0, -128.0, 0.0],
            maxs: [128.0, 128.0, 128.0],
            cell_size: [128.0, 128.0, 128.0],
            dims: [2, 2, 1],
            cells: vec![
                etgold_bsp::EgwProbeCell {
                    sky_visibility: 0.1,
                    irradiance: [0.4, 0.25, 0.1],
                };
                4
            ],
        };
        let probe_path = etgold_bsp::EgwProbeGrid::vfs_path("fjord");
        std::fs::write(
            etmain.join(&probe_path),
            probe_grid.encode_epv1().expect("encode epv1"),
        )
        .expect("write epv1");

        // Build manifest with one CONTENTS_WATER volume and probe_volume reference.
        let mut manifest = test_manifest(Vec::new(), Vec::new());
        manifest.name = "fjord".to_owned();
        manifest.probe_volume = Some(etgold_bsp::EgwProbeVolume {
            mins: probe_grid.mins,
            maxs: probe_grid.maxs,
            cell_size: probe_grid.cell_size,
            probe_data_path: Some(probe_path),
        });
        manifest
            .collision_brushes
            .push(etgold_bsp::EgwCollisionBrush {
                mins: [-512.0, -512.0, -128.0],
                maxs: [512.0, 512.0, 48.0],
                contents: etgold_physics::CONTENTS_WATER,
                planes: Vec::new(),
            });

        let vfs = std::sync::Arc::new(
            etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, &root, "etmain"))
                .expect("mount vfs"),
        );

        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Image>>()
            .init_resource::<Assets<impostor::EgwImpostorMaterial>>()
            .init_resource::<Assets<crate::render::material::Q3EnhancedMaterial>>()
            .init_resource::<EgwWorldRenderState>()
            .init_resource::<crate::render::sky::Skybox3dVistaState>()
            .init_resource::<crate::render::sky::SkyPortalState>()
            .init_resource::<EgwWaterState>()
            .init_resource::<crate::render::fog::GlobalFogState>()
            .init_resource::<EgwProbeGridState>()
            .init_resource::<ClearColor>()
            .insert_resource(crate::render::MapVfsResource {
                vfs,
                shaders: std::sync::Arc::new(etgold_shader::ShaderLibrary::default()),
            })
            .insert_resource(crate::render::LoadedMapAssets {
                egw: Some(std::sync::Arc::new(EgwWorldAssets {
                    manifest,
                    tiles: Vec::new(),
                })),
                map_name: Some("fjord".to_owned()),
                ..Default::default()
            })
            .add_systems(Update, spawn_egw_world_system);

        app.update();

        // 1. `.egwsky` populated `Skybox3dVistaState`, `SkyPortalState::map`, and portal sun.
        let vista = app
            .world()
            .resource::<crate::render::sky::Skybox3dVistaState>()
            .active
            .as_ref()
            .expect("3D skybox vista loaded");
        assert_eq!(vista.scale, 0.0625);
        assert_eq!(vista.portal_origin, Vec3::new(32.0, -16.0, 8.0));
        assert!(
            app.world()
                .resource::<crate::render::sky::SkyPortalState>()
                .map
                .is_some()
        );
        let mut portal_sun_q = app
            .world_mut()
            .query_filtered::<Entity, With<crate::render::sky::SkyPortalSunLight>>();
        assert_eq!(portal_sun_q.iter(app.world()).count(), 1);

        // 2. Water volume populated `EgwWaterState` and spawned an `EgwWaterSurface`.
        assert_eq!(app.world().resource::<EgwWaterState>().volumes.len(), 1);
        assert!(
            app.world()
                .resource::<crate::render::fog::GlobalFogState>()
                .has_liquid
        );
        let mut water_q = app
            .world_mut()
            .query_filtered::<Entity, With<EgwWaterSurface>>();
        assert_eq!(water_q.iter(app.world()).count(), 1);

        // 3. `EPV1` probe grid loaded into `EgwProbeGridState`.
        let probes = app.world().resource::<EgwProbeGridState>();
        let sample = probes
            .sample_et(Vec3::new(0.0, 0.0, 64.0))
            .expect("loaded probe grid");
        assert!((sample.sky_visibility - 0.1).abs() < 1e-4);

        // 4. Unloading the `.egw` map clears all three companion states cleanly.
        app.world_mut()
            .resource_mut::<crate::render::LoadedMapAssets>()
            .egw = None;
        app.update();
        assert!(
            app.world()
                .resource::<crate::render::sky::Skybox3dVistaState>()
                .active
                .is_none()
        );
        assert!(app.world().resource::<EgwWaterState>().volumes.is_empty());
        assert!(app.world().resource::<EgwProbeGridState>().grid.is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    fn drain_streaming_rebuilds(app: &mut App) {
        for _ in 0..400 {
            if app
                .world()
                .resource::<EgwWorldRenderState>()
                .terrain_rebuild_queue
                .pending_count()
                == 0
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
            app.update();
        }
    }

    fn minimal_triangle_glb_bytes() -> Vec<u8> {
        let mut bin = Vec::with_capacity(44);
        for v in [0.0_f32, 0.0, 0.0, 64.0, 0.0, 0.0, 0.0, 64.0, 0.0] {
            bin.extend_from_slice(&v.to_le_bytes());
        }
        for idx in [0u16, 1, 2] {
            bin.extend_from_slice(&idx.to_le_bytes());
        }
        bin.extend_from_slice(&[0u8; 2]);

        let json_str = concat!(
            r#"{"asset":{"version":"2.0"},"scene":0,"scenes":[{"nodes":[0]}],"#,
            r#""nodes":[{"mesh":0}],"#,
            r#""meshes":[{"primitives":[{"attributes":{"POSITION":0},"indices":1}]}],"#,
            r#""buffers":[{"byteLength":44}],"#,
            r#""bufferViews":[{"buffer":0,"byteOffset":0,"byteLength":36,"target":34962},"#,
            r#"{"buffer":0,"byteOffset":36,"byteLength":6,"target":34963}],"#,
            r#""accessors":[{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","#,
            r#""min":[0,0,0],"max":[64,64,0]},{"bufferView":1,"componentType":5123,"count":3,"#,
            r#""type":"SCALAR"}]}"#,
        );
        let mut json = json_str.as_bytes().to_vec();
        while !json.len().is_multiple_of(4) {
            json.push(b' ');
        }
        let total_len = (12 + 8 + json.len() + 8 + bin.len()) as u32;
        let mut out = Vec::with_capacity(total_len as usize);
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&total_len.to_le_bytes());
        out.extend_from_slice(&(json.len() as u32).to_le_bytes());
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&json);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&bin);
        out
    }

    #[test]
    fn spawn_egw_world_caps_initial_tiles_chunks_cover_brushes_and_uses_render_world() {
        let make_tile = |ox: f32, idx: usize| {
            let tile = EgwHeightfieldTile {
                origin_xy: [ox, 0.0],
                tile_size: 1024.0,
                resolution: 5,
                min_z: 0.0,
                max_z: 128.0,
                height_path: format!("maps/cap/tile_{idx}.ehf"),
                splat_path: None,
                surface_flags: 0,
                material_layers: Vec::new(),
                layer_surface_flags: Vec::new(),
            };
            let data = EgwHeightfieldTileData {
                width: 5,
                height: 5,
                min_z: 0.0,
                max_z: 128.0,
                samples: vec![0; 25],
            };
            (tile, data)
        };

        let tiles_with_data = vec![
            make_tile(0.0, 0),
            make_tile(1024.0, 1),
            make_tile(2048.0, 2),
            make_tile(3072.0, 3),
            make_tile(4096.0, 4),
            make_tile(5120.0, 5),
        ];
        let mut manifest = test_manifest(
            tiles_with_data.iter().map(|(t, _)| t.clone()).collect(),
            Vec::new(),
        );
        manifest.world_mins = [0.0, 0.0, 0.0];
        manifest.world_maxs = [1024.0, 1024.0, 128.0];
        // Four solid cover brushes inside the same 2048×2048 chunk must merge into 1 chunk entity.
        for i in 0..4 {
            let x0 = 100.0 + (i as f32) * 160.0;
            manifest
                .collision_brushes
                .push(etgold_bsp::EgwCollisionBrush {
                    mins: [x0, 100.0, 0.0],
                    maxs: [x0 + 64.0, 164.0, 96.0],
                    contents: etgold_physics::CONTENTS_SOLID,
                    planes: Vec::new(),
                });
        }

        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Image>>()
            .init_resource::<Assets<impostor::EgwImpostorMaterial>>()
            .init_resource::<ClearColor>()
            .insert_resource(EgwWorldRenderState {
                budget: EgwRenderBudget {
                    max_resident_tiles: 2,
                    min_cdlod_level: 0,
                    ..Default::default()
                },
                ..Default::default()
            })
            .insert_resource(crate::render::LoadedMapAssets {
                egw: Some(Arc::new(EgwWorldAssets {
                    manifest,
                    tiles: tiles_with_data,
                })),
                ..Default::default()
            })
            .add_systems(Update, spawn_egw_world_system);
        app.update();

        // 1. Initial resident tiles strictly capped at `max_resident_tiles = 2` (4 hidden/evicted).
        let mut tile_q = app.world_mut().query::<(
            &EgwTerrainTileEntity,
            &Visibility,
            &Mesh3d,
            &MeshMaterial3d<StandardMaterial>,
        )>();
        let meshes = app.world().resource::<Assets<Mesh>>();
        let mats = app.world().resource::<Assets<StandardMaterial>>();
        let mut built_count = 0usize;
        let mut deferred_count = 0usize;
        for (te, vis, m3d, mm) in tile_q.iter(app.world()) {
            let mesh = meshes.get(&m3d.0).expect("tile mesh");
            assert_eq!(mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
            let mat = mats.get(&mm.0).expect("terrain material");
            assert!(!mat.double_sided);
            assert_eq!(
                mat.cull_mode,
                Some(bevy::render::render_resource::Face::Back)
            );
            if te.current_lod == u32::MAX {
                assert_eq!(*vis, Visibility::Hidden);
                deferred_count += 1;
            } else {
                assert_eq!(*vis, Visibility::Inherited);
                built_count += 1;
            }
        }
        assert_eq!(built_count, 2);
        assert_eq!(deferred_count, 4);

        // 2. All 4 cover brushes in chunk (0, 0) merged into 1 `RENDER_WORLD` cover chunk entity.
        let mut cover_q = app.world_mut().query::<(&Name, &Mesh3d)>();
        let cover_mesh_handles: Vec<Handle<Mesh>> = cover_q
            .iter(app.world())
            .filter(|(n, _)| n.as_str().starts_with("egw_cover_chunk_"))
            .map(|(_, m)| m.0.clone())
            .collect();
        assert_eq!(cover_mesh_handles.len(), 1);
        let cover_mesh = app
            .world()
            .resource::<Assets<Mesh>>()
            .get(&cover_mesh_handles[0])
            .expect("cover chunk mesh");
        assert_eq!(cover_mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
        assert_eq!(triangles(cover_mesh).len(), 4 * 12);
    }

    #[test]
    fn streaming_system_uses_async_queue_hysteresis_and_stationary_gate() {
        let make_tile = |ox: f32, idx: usize| {
            let tile = EgwHeightfieldTile {
                origin_xy: [ox, 0.0],
                tile_size: 1024.0,
                resolution: 9,
                min_z: 0.0,
                max_z: 128.0,
                height_path: format!("maps/stream/tile_{idx}.ehf"),
                splat_path: None,
                surface_flags: 0,
                material_layers: Vec::new(),
                layer_surface_flags: Vec::new(),
            };
            let data = EgwHeightfieldTileData {
                width: 9,
                height: 9,
                min_z: 0.0,
                max_z: 128.0,
                samples: vec![u16::MAX / 2; 81],
            };
            (tile, data)
        };

        let tiles_with_data = vec![
            make_tile(0.0, 0),
            make_tile(1024.0, 1),
            make_tile(2048.0, 2),
        ];
        let manifest = test_manifest(
            tiles_with_data.iter().map(|(t, _)| t.clone()).collect(),
            Vec::new(),
        );
        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .insert_resource(crate::render::LoadedMapAssets {
                egw: Some(Arc::new(EgwWorldAssets {
                    manifest: manifest.clone(),
                    tiles: tiles_with_data,
                })),
                ..Default::default()
            })
            .insert_resource(EgwWorldRenderState {
                manifest: Some(manifest),
                budget: EgwRenderBudget {
                    max_resident_tiles: 3,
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
            let ph = app
                .world_mut()
                .resource_mut::<Assets<Mesh>>()
                .add(empty_placeholder_mesh());
            let ent = app
                .world_mut()
                .spawn((
                    Mesh3d(ph),
                    Visibility::Hidden,
                    EgwTerrainTileEntity {
                        tile_index: idx,
                        current_lod: u32::MAX,
                    },
                ))
                .id();
            tile_entities.push(ent);
        }

        // Frame 1+: enqueues all 3 tiles and commits at most `MAX_TERRAIN_COMMITS_PER_FRAME` (2)
        // per tick even while the camera stays stationary (`CameraStreamingGate` skips rescans
        // while still draining queued async commits cleanly).
        let count_committed = |app: &App| -> usize {
            tile_entities
                .iter()
                .filter(|&&e| {
                    app.world()
                        .get::<EgwTerrainTileEntity>(e)
                        .unwrap()
                        .current_lod
                        != u32::MAX
                })
                .count()
        };
        let mut prev_committed = 0usize;
        for _ in 0..400 {
            app.update();
            let now = count_committed(&app);
            assert!(
                now - prev_committed <= MAX_TERRAIN_COMMITS_PER_FRAME,
                "per-frame commits exceeded cap: {prev_committed} -> {now}"
            );
            prev_committed = now;
            if now == 3
                && app
                    .world()
                    .resource::<EgwWorldRenderState>()
                    .terrain_rebuild_queue
                    .pending_count()
                    == 0
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(count_committed(&app), 3);
        assert_eq!(
            app.world()
                .resource::<EgwWorldRenderState>()
                .terrain_rebuild_queue
                .pending_count(),
            0
        );

        // Small jitter below `DEFAULT_STREAMING_MOVE_THRESHOLD` stays gated (no redundant rebuild).
        *app.world_mut().get_mut::<GlobalTransform>(cam).unwrap() = GlobalTransform::from(
            Transform::from_translation(et_to_bevy_pos(Vec3::new(520.0, 512.0, 128.0))),
        );
        app.update();
        assert_eq!(
            app.world()
                .resource::<EgwWorldRenderState>()
                .terrain_rebuild_queue
                .pending_count(),
            0
        );
    }

    #[test]
    fn spawn_egw_world_batches_dense_static_scatter_and_flattens_single_props() {
        let root = temp_vfs_dir("scatter_and_flat");
        let etmain = root.join("etmain");
        std::fs::create_dir_all(etmain.join("models/props")).expect("create models dir");
        let glb = minimal_triangle_glb_bytes();
        std::fs::write(etmain.join("models/props/pine.glb"), &glb).expect("write pine glb");
        std::fs::write(etmain.join("models/props/bunker_wall.glb"), &glb).expect("write wall glb");

        let vfs = Arc::new(
            etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, &root, "etmain"))
                .expect("mount vfs"),
        );

        // 5 outdoor scatter pines in chunk (0, 0) -> collapse into 1 `EgwScatterChunkEntity`
        // (zero per-prop `EgwInstanceEntity`s), plus 1 isolated gameplay occluder wall -> spawns
        // flattened directly on its root entity (`flat_root_mesh == true`, zero `EgwLodMeshPart`).
        let mut instances = Vec::new();
        for i in 0..5 {
            instances.push(EgwInstance {
                model_path: "models/props/pine.glb".to_owned(),
                origin: [128.0 + (i as f32) * 192.0, 256.0, 0.0],
                angles_deg: [0.0, (i as f32) * 30.0, 0.0],
                scale: 1.0,
                hlod_cluster: None,
                gameplay_occluder: false,
                portal_area: -1,
                lod_models: Vec::new(),
            });
        }
        instances.push(EgwInstance {
            model_path: "models/props/bunker_wall.glb".to_owned(),
            origin: [640.0, 640.0, 0.0],
            angles_deg: [0.0; 3],
            scale: 1.0,
            hlod_cluster: None,
            gameplay_occluder: true,
            portal_area: -1,
            lod_models: Vec::new(),
        });

        let manifest = test_manifest(Vec::new(), instances);
        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Image>>()
            .init_resource::<Assets<impostor::EgwImpostorMaterial>>()
            .init_resource::<EgwWorldRenderState>()
            .init_resource::<ClearColor>()
            .insert_resource(crate::render::MapVfsResource {
                vfs,
                shaders: Arc::new(etgold_shader::ShaderLibrary::default()),
            })
            .insert_resource(crate::render::LoadedMapAssets {
                egw: Some(Arc::new(EgwWorldAssets {
                    manifest,
                    tiles: Vec::new(),
                })),
                ..Default::default()
            })
            .add_systems(Update, spawn_egw_world_system);
        app.update();

        // 1. All 5 scattered pines merged into 1 GPU-culled scatter chunk (`RENDER_WORLD` + U16).
        let stats = app.world().resource::<EgwWorldRenderState>().scatter_stats;
        assert_eq!(stats.batched_instances, 5);
        assert_eq!(stats.scatter_chunk_entities, 1);

        let mut scatter_q = app.world_mut().query::<(
            &EgwScatterChunkEntity,
            &Mesh3d,
            &bevy::camera::visibility::VisibilityRange,
        )>();
        let scatter_chunks: Vec<_> = scatter_q.iter(app.world()).collect();
        assert_eq!(scatter_chunks.len(), 1);
        assert_eq!(scatter_chunks[0].0.instance_count, 5);
        assert_eq!(scatter_chunks[0].0.lod_level, 0);
        assert!(scatter_chunks[0].2.use_aabb);
        let meshes = app.world().resource::<Assets<Mesh>>();
        let scatter_mesh = meshes.get(&scatter_chunks[0].1.0).expect("scatter mesh");
        assert_eq!(scatter_mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
        assert_eq!(triangles(scatter_mesh).len(), 5);

        // 2. Only the isolated gameplay occluder spawned as an `EgwInstanceEntity`, flattened
        //    directly onto its root entity with zero `EgwLodMeshPart` child entities.
        let mut inst_q = app
            .world_mut()
            .query::<(&EgwInstanceEntity, Option<&Mesh3d>)>();
        let insts: Vec<_> = inst_q.iter(app.world()).collect();
        assert_eq!(insts.len(), 1);
        assert!(insts[0].0.flat_root_mesh);
        assert!(insts[0].0.lod_levels.is_empty());
        assert!(insts[0].1.is_some());

        let mut child_part_q = app
            .world_mut()
            .query_filtered::<Entity, With<EgwLodMeshPart>>();
        assert_eq!(child_part_q.iter(app.world()).count(), 0);

        let _ = std::fs::remove_dir_all(&root);
    }
}
