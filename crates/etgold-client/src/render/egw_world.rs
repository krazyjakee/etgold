//! ETGold World (`.egw`) large-map renderer: streamed CDLOD / geoclipmap terrain mesh generation,
//! instanced glTF prop LOD & HLOD cluster batching, and GPU-occlusion / CPU portal+frustum
//! visibility culling (issue #52, plan §5 & §6.2).
//!
//! Converts native id Tech 3 **Z-up `f32`** coordinates into Bevy **Y-up** strictly at the render
//! boundary via [`crate::render::coords`].

use std::collections::{BTreeMap, HashMap, HashSet};

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageSampler, ImageSamplerDescriptor};
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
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
    let world = etgold_physics::EgwCollisionWorld::from_manifest(&manifest, colliders);
    tracing::info!(
        map = %map_name,
        tiles = tiles.len(),
        brushes = manifest.collision_brushes.len(),
        instances = manifest.instances.len(),
        "loaded ETGold World"
    );
    Some((EgwWorldAssets { manifest, tiles }, world))
}

/// Marker on entities spawned for the loaded ETGold World (terrain, brushes, props).
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwWorldEntity;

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

/// Spawn the ETGold World scene (terrain tiles, convex cover brushes, static glTF props) when a
/// new `.egw` map becomes current. The entities carry `MapEntity` so the next map load
/// despawns them with the rest of the map.
#[allow(clippy::too_many_arguments)]
pub fn spawn_egw_world_system(
    mut commands: Commands,
    loaded: Res<crate::render::LoadedMapAssets>,
    vfs_res: Option<Res<crate::render::MapVfsResource>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut images: ResMut<Assets<Image>>,
    mut state: ResMut<EgwWorldRenderState>,
    mut clear_color: ResMut<ClearColor>,
    mut last: Local<Option<usize>>,
    mut saved_clear: Local<Option<Color>>,
) {
    if !loaded.is_changed() {
        return;
    }
    let Some(egw) = loaded.egw.as_ref() else {
        state.manifest = None;
        state.resident_tiles.clear();
        *last = None;
        if let Some(previous) = saved_clear.take() {
            clear_color.0 = previous;
        }
        return;
    };
    // ETGold Worlds have no sky shader surfaces: clear to an open-air haze instead.
    if saved_clear.is_none() {
        *saved_clear = Some(clear_color.0);
    }
    clear_color.0 = Color::srgb(0.58, 0.68, 0.80);
    let key = std::sync::Arc::as_ptr(egw) as usize;
    if *last == Some(key) {
        return;
    }
    *last = Some(key);
    state.manifest = Some(egw.manifest.clone());
    state.resident_tiles.clear();

    let terrain_detail = images.add(build_egw_detail_texture(128, false));
    let terrain_mat = materials.add(StandardMaterial {
        base_color: Color::WHITE,
        base_color_texture: Some(terrain_detail),
        perceptual_roughness: 0.93,
        reflectance: 0.18,
        // Border skirts hang below the tile edges and are seen from either side.
        double_sided: true,
        cull_mode: None,
        ..default()
    });
    for (idx, (tile, data)) in egw.tiles.iter().enumerate() {
        let mut mesh = build_terrain_tile_mesh(tile, data, 0, DEFAULT_TERRAIN_SKIRT_DEPTH);
        let tile_repeat = (tile.tile_size / 384.0).clamp(4.0, 128.0);
        if let Some(bevy::mesh::VertexAttributeValues::Float32x2(uvs)) =
            mesh.attribute_mut(Mesh::ATTRIBUTE_UV_0)
        {
            for uv in uvs.iter_mut() {
                uv[0] *= tile_repeat;
                uv[1] *= tile_repeat;
            }
        }
        let colors = terrain_vertex_colors(&mesh);
        if !colors.is_empty() {
            mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
        }
        state.resident_tiles.insert(idx, 0);
        commands.spawn((
            Mesh3d(meshes.add(mesh)),
            MeshMaterial3d(terrain_mat.clone()),
            Transform::IDENTITY,
            crate::render::lighting::MapEntity,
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

    let mut props = 0usize;
    if let Some(vfs) = vfs_res.as_deref() {
        let mut cache: HashMap<String, Vec<(Handle<Mesh>, Handle<StandardMaterial>)>> =
            HashMap::new();
        for inst in &egw.manifest.instances {
            let parts = cache.entry(inst.model_path.clone()).or_insert_with(|| {
                load_glb_parts(&vfs.vfs, &inst.model_path, &mut meshes, &mut materials)
            });
            if parts.is_empty() {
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
            props += 1;
            commands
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
                    for (mesh, mat) in parts.iter() {
                        parent.spawn((Mesh3d(mesh.clone()), MeshMaterial3d(mat.clone())));
                    }
                });
        }
    }
    tracing::info!(
        tiles = egw.tiles.len(),
        brushes,
        props,
        "spawned ETGold World scene"
    );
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
}
