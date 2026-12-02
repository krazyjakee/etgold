//! ETGold World (`.egw`) large-map renderer: streamed CDLOD / geoclipmap terrain mesh generation,
//! instanced glTF prop LOD & HLOD cluster batching, and GPU-occlusion / CPU portal+frustum
//! visibility culling (issue #52, plan §5 & §6.2).
//!
//! Converts native id Tech 3 **Z-up `f32`** coordinates into Bevy **Y-up** strictly at the render
//! boundary via [`crate::render::coords`].

use std::collections::{BTreeMap, HashMap, HashSet};

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use etgold_bsp::{EgwHeightfieldTile, EgwHeightfieldTileData, EgwInstance, EgwManifest};

use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};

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
            indices.extend_from_slice(&[i00, i01, i10, i10, i01, i11]);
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
    /// Active per-tier render budget.
    pub budget: EgwRenderBudget,
    /// Whether GPU occlusion culling is supported and active on the current adapter (falls back to
    /// CPU portal + frustum culling when `false`).
    pub gpu_occlusion_enabled: bool,
    /// Resident terrain tile index -> currently built CDLOD level.
    pub resident_tiles: HashMap<usize, u32>,
}

impl EgwWorldRenderState {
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
                let dist = (camera_et.distance(Vec3::new(cx, cy, cz)) - tile.tile_size * 0.5)
                    .max(0.0);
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

#[cfg(test)]
mod tests {
    use etgold_bsp::EgwLodEntry;

    use super::*;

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
        let batches = cull_and_batch_instances(
            &instances,
            Vec3::ZERO,
            None,
            Some(&visible_areas),
            &budget,
        );
        assert_eq!(batches.culled_count, 2);
        assert!(batches.mesh_batches.contains_key("models/hedge_wall.glb"));
        assert!(batches.hlod_clusters.contains(&7));
    }
}
