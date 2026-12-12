//! Off-thread CDLOD terrain tile mesh builder, O(V) analytic heightfield tangents, zero-clone
//! vertex colors, and outward-wound border skirts (#118, #113, #119).
//!
//! Eliminates main-thread CDLOD rebuild stalls and `double_sided: true` workarounds by:
//! - Computing analytic tangents `normalize((1, dh/dx, 0))` in O(V) instead of CPU MikkTSpace,
//! - Computing terrain vertex colors directly from `&[[f32; 3]]` slices without cloning,
//! - Winding all four border skirt strips strictly outward (CCW front-facing) so terrain
//!   materials can use `double_sided: false, cull_mode: Some(Face::Back)`,
//! - Emitting `RenderAssetUsages::RENDER_WORLD` meshes with compact `Indices::U16` when
//!   `< 65_535` vertices,
//! - Dispatching CDLOD rebuilds on [`AsyncComputeTaskPool`] and committing at most
//!   [`MAX_TERRAIN_COMMITS_PER_FRAME`] completed meshes per frame on the main thread.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::mesh::PrimitiveTopology;
use bevy::prelude::*;
use bevy::tasks::{AsyncComputeTaskPool, Task};
use etgold_bsp::{EgwHeightfieldCutoutMask, EgwHeightfieldTile, EgwHeightfieldTileData};

use super::MAX_CDLOD_LEVEL;
use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::models::build_compact_indices;

/// Maximum completed off-thread terrain tile meshes committed to `Assets<Mesh>` per frame (#118).
pub const MAX_TERRAIN_COMMITS_PER_FRAME: usize = 2;

/// Compute O(V) analytic heightfield tangents `[tx, ty, tz, +1.0]` in Bevy Y-up directly from
/// central/one-sided height differences along `+X` (`normalize((1, dh/dx, 0))`, #118).
///
/// `heights` is a row-major `width * height` grid of world-space Z-up elevations (which map to
/// Bevy `+Y`), with horizontal sample spacing `step_x` along X and `step_y` along Y. Handedness
/// is `+1.0` because `cross(+Y, +X) = -Z`, matching `+v` (`+Y_et -> -Z_bevy`).
#[must_use]
pub fn compute_analytic_heightfield_tangents(
    heights: &[f32],
    width: usize,
    height: usize,
    step_x: f32,
    _step_y: f32,
) -> Vec<[f32; 4]> {
    let total = width.saturating_mul(height);
    if total == 0 || heights.len() < total {
        return Vec::new();
    }
    let dx = if step_x.is_finite() && step_x > 1e-4 {
        step_x
    } else {
        1.0
    };
    let mut tangents = Vec::with_capacity(total);
    for r in 0..height {
        let row = r * width;
        for c in 0..width {
            let dh_dx = if width < 2 {
                0.0
            } else if c == 0 {
                (heights[row + 1] - heights[row]) / dx
            } else if c + 1 == width {
                (heights[row + c] - heights[row + c - 1]) / dx
            } else {
                (heights[row + c + 1] - heights[row + c - 1]) / (2.0 * dx)
            };
            let t = if dh_dx.is_finite() {
                Vec3::new(1.0, dh_dx, 0.0).normalize_or(Vec3::X)
            } else {
                Vec3::X
            };
            tangents.push([t.x, t.y, t.z, 1.0]);
        }
    }
    tangents
}

/// Compute slope-blended terrain vertex colors directly from borrowed `positions` and `normals`
/// slices in Bevy Y-up without cloning mesh attribute vectors (#118).
#[must_use]
pub fn compute_terrain_vertex_colors_slice(
    positions: &[[f32; 3]],
    normals: &[[f32; 3]],
) -> Vec<[f32; 4]> {
    let grass = Vec3::new(0.30, 0.38, 0.17);
    let earth = Vec3::new(0.42, 0.34, 0.22);
    let rock = Vec3::new(0.40, 0.39, 0.36);

    let mut colors = Vec::with_capacity(positions.len());
    for (i, p) in positions.iter().enumerate() {
        let up = normals.get(i).map_or(1.0, |n| n[1]).clamp(0.0, 1.0);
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
        colors.push([c.x, c.y, c.z, 1.0]);
    }
    colors
}

/// Append downward border skirts along all four edges of an `nx × ny` Bevy Y-up terrain tile mesh
/// with verified CCW **outward** winding so backface culling (`Face::Back`) can stay enabled
/// (#119).
///
/// Grid layout:
/// - `r = 0..ny` steps along `+Y_et` (`-Z_bevy`),
/// - `c = 0..nx` steps along `+X_et` (`+X_bevy`).
///
/// Walking each border so `cross(-Y_bevy, edge_dir)` points outward from the tile:
/// - South (`r = 0`, outward `+Z_bevy`): `c = 0..nx` (`edge_dir = +X`),
/// - North (`r = ny - 1`, outward `-Z_bevy`): `c = (nx - 1)..=0` (`edge_dir = -X`),
/// - West (`c = 0`, outward `-X_bevy`): `r = (ny - 1)..=0` (`edge_dir = +Z`),
/// - East (`c = nx - 1`, outward `+X_bevy`): `r = 0..ny` (`edge_dir = -Z`).
#[allow(clippy::too_many_arguments)]
pub fn append_outward_terrain_skirts(
    nx: usize,
    ny: usize,
    skirt_depth: f32,
    positions: &mut Vec<[f32; 3]>,
    normals: &mut Vec<[f32; 3]>,
    uvs: &mut Vec<[f32; 2]>,
    tangents: Option<&mut Vec<[f32; 4]>>,
    colors: Option<&mut Vec<[f32; 4]>>,
    indices: &mut Vec<u32>,
) {
    append_outward_terrain_skirts_masked(
        nx,
        ny,
        skirt_depth,
        None,
        positions,
        normals,
        uvs,
        tangents,
        colors,
        indices,
    );
}

/// Like [`append_outward_terrain_skirts`], skipping any border skirt segment whose corresponding
/// flag in `skip_edges` (`[south, north, west, east]` in edge-walk order) is `true` so `ECM1`
/// cutout holes along tile edges leave no floating skirt curtains (#119, #154).
#[allow(clippy::too_many_arguments)]
pub fn append_outward_terrain_skirts_masked(
    nx: usize,
    ny: usize,
    skirt_depth: f32,
    skip_edges: Option<[&[bool]; 4]>,
    positions: &mut Vec<[f32; 3]>,
    normals: &mut Vec<[f32; 3]>,
    uvs: &mut Vec<[f32; 2]>,
    tangents: Option<&mut Vec<[f32; 4]>>,
    colors: Option<&mut Vec<[f32; 4]>>,
    indices: &mut Vec<u32>,
) {
    if nx < 2 || ny < 2 || !skirt_depth.is_finite() || skirt_depth <= 0.0 {
        return;
    }

    let drop = Vec3::new(0.0, -skirt_depth, 0.0);
    let south: Vec<u32> = (0..nx).map(|c| c as u32).collect();
    let north: Vec<u32> = (0..nx).rev().map(|c| ((ny - 1) * nx + c) as u32).collect();
    let west: Vec<u32> = (0..ny).rev().map(|r| (r * nx) as u32).collect();
    let east: Vec<u32> = (0..ny).map(|r| (r * nx + (nx - 1)) as u32).collect();

    let mut tangents = tangents;
    let mut colors = colors;
    for (edge_idx, edge) in [&south, &north, &west, &east].into_iter().enumerate() {
        let skip = skip_edges.map(|s| s[edge_idx]);
        let base = positions.len() as u32;
        for &src in edge {
            let s = src as usize;
            let p = Vec3::from_array(positions[s]) + drop;
            positions.push(p.to_array());
            normals.push(normals[s]);
            uvs.push(uvs[s]);
            if let Some(t) = tangents.as_deref_mut() {
                t.push(t[s]);
            }
            if let Some(c) = colors.as_deref_mut() {
                c.push(c[s]);
            }
        }
        for k in 0..(edge.len() - 1) {
            if skip.is_some_and(|flags| flags.get(k).copied().unwrap_or(false)) {
                continue;
            }
            let top0 = edge[k];
            let top1 = edge[k + 1];
            let bot0 = base + k as u32;
            let bot1 = base + (k + 1) as u32;
            indices.extend_from_slice(&[top0, bot0, top1, top1, bot0, bot1]);
        }
    }
}

/// Build a complete `RenderAssetUsages::RENDER_WORLD` terrain tile [`Mesh`] at `cdlod_level`
/// using analytic O(V) tangents, outward-wound skirts, compact `Indices::U16` when `< 65_535`
/// vertices, and optional zero-clone vertex colors (#118, #119).
#[must_use]
pub fn build_async_terrain_tile_mesh(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    cdlod_level: u32,
    skirt_depth: f32,
    include_vertex_colors: bool,
) -> Mesh {
    build_async_terrain_tile_mesh_styled(
        tile,
        data,
        cdlod_level,
        skirt_depth,
        include_vertex_colors,
        1.0,
        None,
    )
}

/// [`build_async_terrain_tile_mesh`] with UV repeat scaling and an optional `ECM1` cutout mask.
#[must_use]
pub fn build_async_terrain_tile_mesh_styled(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    cdlod_level: u32,
    skirt_depth: f32,
    include_vertex_colors: bool,
    uv_repeat: f32,
    cutout_mask: Option<&EgwHeightfieldCutoutMask>,
) -> Mesh {
    build_terrain_tile_mesh_shared(
        tile,
        data,
        cdlod_level,
        skirt_depth,
        true,
        include_vertex_colors,
        uv_repeat,
        cutout_mask,
        |u, v| data.sample_normal_at_uv(u, v, tile.tile_size),
    )
}

/// Shared heightfield tile mesh builder used by both off-thread CDLOD rebuilds (self-contained
/// tile normals) and synchronous world-aware builds (cross-tile border normals).
#[allow(clippy::too_many_arguments)]
pub(super) fn build_terrain_tile_mesh_shared(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    cdlod_level: u32,
    skirt_depth: f32,
    include_tangents: bool,
    include_vertex_colors: bool,
    uv_repeat: f32,
    cutout_mask: Option<&EgwHeightfieldCutoutMask>,
    sample_normal: impl Fn(f32, f32) -> Vec3,
) -> Mesh {
    let stride = (1u32 << cdlod_level.min(MAX_CDLOD_LEVEL)).max(1);
    let w = data.width.max(2);
    let h = data.height.max(2);

    let mut cols = grid_sample_indices(w, stride);
    let mut rows = grid_sample_indices(h, stride);
    if stride > 1
        && let Some(mask) = cutout_mask
    {
        retain_cutout_grid(mask, w, h, &mut cols, &mut rows);
    }
    let nx = cols.len();
    let ny = rows.len();

    let grid_verts = nx * ny;
    let skirt_verts = if skirt_depth > 0.0 { 2 * (nx + ny) } else { 0 };
    let total_verts = grid_verts + skirt_verts;
    let safe_uv = if uv_repeat.is_finite() && uv_repeat > 0.0 {
        uv_repeat
    } else {
        1.0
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
            let wz = data.grid_height(ix as usize, iy as usize);
            let et_pos = Vec3::new(wx, wy, wz);
            let et_norm = sample_normal(u, v);
            positions.push(et_to_bevy_pos(et_pos).to_array());
            normals.push(et_to_bevy_normal(et_norm).to_array());
            uvs.push([u * safe_uv, v * safe_uv]);
        }
    }

    // Grid spacing varies around portals. Derive the +U tangent from the sampled normal
    // so it remains orthogonal to the surface even across a change in spacing.
    let mut tangents = include_tangents.then(|| {
        normals
            .iter()
            .map(|n| {
                Vec3::new(n[1], -n[0], 0.0)
                    .normalize_or(Vec3::X)
                    .extend(1.0)
                    .to_array()
            })
            .collect::<Vec<_>>()
    });
    let mut colors =
        include_vertex_colors.then(|| compute_terrain_vertex_colors_slice(&positions, &normals));

    let quad_cutout = |r: usize, c: usize| -> bool {
        cutout_mask.is_some_and(|m| m.is_cell_cutout(cols[c], rows[r]))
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
            // CCW seen from above (+Y in Bevy), matching `EgwHeightfieldCollider`'s `v00 -> v11`
            // quad diagonal split.
            indices.extend_from_slice(&[i00, i10, i11, i00, i11, i01]);
        }
    }

    // Add outward-wound border skirt strips so adjacent tiles with different CDLOD levels never
    // crack while keeping hardware backface culling enabled.
    if skirt_depth > 0.0 {
        if cutout_mask.is_some() {
            let south_skip: Vec<bool> = (0..(nx - 1)).map(|c| quad_cutout(0, c)).collect();
            let north_skip: Vec<bool> = (0..(nx - 1))
                .rev()
                .map(|c| quad_cutout(ny - 2, c))
                .collect();
            let west_skip: Vec<bool> = (0..(ny - 1)).rev().map(|r| quad_cutout(r, 0)).collect();
            let east_skip: Vec<bool> = (0..(ny - 1)).map(|r| quad_cutout(r, nx - 2)).collect();
            append_outward_terrain_skirts_masked(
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
            append_outward_terrain_skirts(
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
    mesh.insert_indices(build_compact_indices(indices, vertex_count));
    mesh
}

/// Preserve both edges of every punched cell and its immediate neighbours at all LODs.
/// Insert whole grid lines to keep the mesh conforming, including the border skirts.
/// A coarse quad can then never straddle a hole and discard solid terrain with it.
fn retain_cutout_grid(
    mask: &EgwHeightfieldCutoutMask,
    width: u32,
    height: u32,
    cols: &mut Vec<u32>,
    rows: &mut Vec<u32>,
) {
    let mut keep_x = vec![false; width as usize];
    let mut keep_y = vec![false; height as usize];
    for cy in 0..mask.cells_y().min(height - 1) {
        for cx in 0..mask.cells_x().min(width - 1) {
            if mask.is_cell_cutout(cx, cy) {
                keep_x[cx.saturating_sub(1) as usize..(cx + 3).min(width) as usize].fill(true);
                keep_y[cy.saturating_sub(1) as usize..(cy + 3).min(height) as usize].fill(true);
            }
        }
    }
    for (indices, keep) in [(cols, keep_x), (rows, keep_y)] {
        indices.extend(
            keep.iter()
                .enumerate()
                .filter_map(|(i, &k)| k.then_some(i as u32)),
        );
        indices.sort_unstable();
        indices.dedup();
    }
}

fn grid_sample_indices(dim: u32, stride: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let mut i = 0u32;
    while i < dim - 1 {
        out.push(i);
        i = i.saturating_add(stride);
    }
    out.push(dim - 1);
    out
}

/// Request to rebuild one terrain tile's CDLOD mesh off the main thread (#118).
#[derive(Debug, Clone)]
pub struct TerrainRebuildJob {
    pub tile_index: usize,
    pub cdlod_level: u32,
    pub tile: EgwHeightfieldTile,
    pub data: Arc<EgwHeightfieldTileData>,
    pub skirt_depth: f32,
    pub include_vertex_colors: bool,
    pub uv_repeat: f32,
    pub cutout_mask: Option<Arc<EgwHeightfieldCutoutMask>>,
}

/// Completed terrain tile mesh ready to commit to `Assets<Mesh>` on the main thread.
#[derive(Debug)]
pub struct CompletedTerrainRebuild {
    pub tile_index: usize,
    pub cdlod_level: u32,
    pub mesh: Mesh,
}

/// Bounded off-thread CDLOD terrain rebuild queue backed by [`AsyncComputeTaskPool`] (#118).
///
/// Supersedes stale per-tile LOD requests automatically and caps main-thread mesh commits to
/// [`MAX_TERRAIN_COMMITS_PER_FRAME`] per frame so terrain streaming never causes frame spikes.
#[derive(Resource, Default)]
pub struct AsyncTerrainRebuildQueue {
    in_flight: HashMap<usize, (u32, Task<CompletedTerrainRebuild>)>,
    ready: VecDeque<CompletedTerrainRebuild>,
}

impl std::fmt::Debug for AsyncTerrainRebuildQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AsyncTerrainRebuildQueue")
            .field("in_flight", &self.in_flight.len())
            .field("ready", &self.ready.len())
            .finish()
    }
}

impl AsyncTerrainRebuildQueue {
    /// Number of tasks currently executing off-thread plus completed meshes waiting to commit.
    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.in_flight.len() + self.ready.len()
    }

    /// Returns `true` if `tile_index` already has an in-flight or ready rebuild at `cdlod_level`.
    #[must_use]
    pub fn has_pending_level(&self, tile_index: usize, cdlod_level: u32) -> bool {
        self.in_flight
            .get(&tile_index)
            .is_some_and(|(lvl, _)| *lvl == cdlod_level)
            || self
                .ready
                .iter()
                .any(|c| c.tile_index == tile_index && c.cdlod_level == cdlod_level)
    }

    /// Enqueue a terrain tile CDLOD rebuild off-thread (or synchronously into the commit queue
    /// when no [`AsyncComputeTaskPool`] is initialized, e.g. in headless tests).
    pub fn enqueue(&mut self, job: TerrainRebuildJob) {
        if self.has_pending_level(job.tile_index, job.cdlod_level) {
            return;
        }
        // Drop any superseded ready/in-flight rebuild for this tile at an older LOD level.
        self.cancel_tile(job.tile_index);

        let tile_index = job.tile_index;
        let cdlod_level = job.cdlod_level;
        if let Some(pool) = AsyncComputeTaskPool::try_get() {
            let task = pool.spawn(async move {
                let mesh = build_async_terrain_tile_mesh_styled(
                    &job.tile,
                    &job.data,
                    job.cdlod_level,
                    job.skirt_depth,
                    job.include_vertex_colors,
                    job.uv_repeat,
                    job.cutout_mask.as_deref(),
                );
                CompletedTerrainRebuild {
                    tile_index: job.tile_index,
                    cdlod_level: job.cdlod_level,
                    mesh,
                }
            });
            self.in_flight.insert(tile_index, (cdlod_level, task));
        } else {
            let mesh = build_async_terrain_tile_mesh_styled(
                &job.tile,
                &job.data,
                job.cdlod_level,
                job.skirt_depth,
                job.include_vertex_colors,
                job.uv_repeat,
                job.cutout_mask.as_deref(),
            );
            self.ready.push_back(CompletedTerrainRebuild {
                tile_index,
                cdlod_level,
                mesh,
            });
        }
    }

    /// Poll finished background tasks and return at most `max_commits` completed tile meshes for
    /// main-thread upload (pass [`MAX_TERRAIN_COMMITS_PER_FRAME`] for steady frame pacing).
    pub fn drain_completed(&mut self, max_commits: usize) -> Vec<CompletedTerrainRebuild> {
        let mut finished_keys = Vec::new();
        for (&tile_index, (_, task)) in &mut self.in_flight {
            if let Some(completed) = bevy::tasks::futures::check_ready(task) {
                finished_keys.push(tile_index);
                self.ready.push_back(completed);
            }
        }
        for key in finished_keys {
            self.in_flight.remove(&key);
        }

        let take = max_commits.min(self.ready.len());
        let mut out = Vec::with_capacity(take);
        for _ in 0..take {
            if let Some(item) = self.ready.pop_front() {
                out.push(item);
            }
        }
        out
    }

    /// Cancel any queued or in-flight rebuild for `tile_index` (e.g. on tile eviction).
    pub fn cancel_tile(&mut self, tile_index: usize) {
        self.in_flight.remove(&tile_index);
        self.ready.retain(|c| c.tile_index != tile_index);
    }

    /// Clear all in-flight and ready rebuilds (e.g. on map unload).
    pub fn clear(&mut self) {
        self.in_flight.clear();
        self.ready.clear();
    }
}

#[cfg(test)]
mod tests {
    use bevy::mesh::Indices;

    use super::*;

    fn sloped_tile_and_data() -> (EgwHeightfieldTile, EgwHeightfieldTileData) {
        let res = 17u32;
        let mut samples = Vec::with_capacity((res * res) as usize);
        for y in 0..res {
            for x in 0..res {
                let u = x as f32 / (res - 1) as f32;
                let v = y as f32 / (res - 1) as f32;
                let norm = (0.3 + 0.4 * u + 0.2 * v).clamp(0.0, 1.0);
                samples.push((norm * f32::from(u16::MAX)).round() as u16);
            }
        }
        let tile = EgwHeightfieldTile {
            origin_xy: [0.0, 0.0],
            tile_size: 1024.0,
            resolution: res,
            min_z: 0.0,
            max_z: 512.0,
            height_path: "maps/test/t_0_0.ehf".to_owned(),
            splat_path: None,
            surface_flags: 0,
            material_layers: Vec::new(),
            layer_surface_flags: Vec::new(),
        };
        let data = EgwHeightfieldTileData {
            width: res,
            height: res,
            min_z: 0.0,
            max_z: 512.0,
            samples,
        };
        (tile, data)
    }

    #[test]
    fn analytic_tangents_are_unit_length_and_orthogonal_to_surface_normal() {
        let w = 9usize;
        let h = 9usize;
        let step_x = 64.0_f32;
        let step_y = 64.0_f32;
        let slope_x = 0.35_f32;
        let slope_y = -0.20_f32;
        let mut heights = Vec::with_capacity(w * h);
        for r in 0..h {
            for c in 0..w {
                heights.push((c as f32) * step_x * slope_x + (r as f32) * step_y * slope_y);
            }
        }
        let tangents = compute_analytic_heightfield_tangents(&heights, w, h, step_x, step_y);
        assert_eq!(tangents.len(), w * h);
        // Surface normal in Bevy Y-up for P(x, y) = (x, sx*x + sy*y, -y): normalize((-sx, 1, sy)).
        let expected_n = Vec3::new(-slope_x, 1.0, slope_y).normalize();
        for t in &tangents {
            let tv = Vec3::new(t[0], t[1], t[2]);
            assert!((tv.length() - 1.0).abs() < 1e-5);
            assert!(tv.dot(expected_n).abs() < 1e-5);
            assert_eq!(t[3], 1.0);
        }
    }

    #[test]
    fn outward_terrain_skirts_face_strictly_outward_on_all_four_edges() {
        let (tile, data) = sloped_tile_and_data();
        let mesh = build_async_terrain_tile_mesh(&tile, &data, 1, 64.0, true);
        assert_eq!(mesh.asset_usage, RenderAssetUsages::RENDER_WORLD);
        let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("positions");
        };
        let Some(Indices::U16(idx)) = mesh.indices() else {
            panic!("compact U16 indices");
        };

        // At cdlod_level = 1, 17 -> 9x9 grid: 8*8*2 = 128 ground tris, followed by 4 edges * 8*2 =
        // 16 skirt tris each (south +Z, north -Z, west -X, east +X).
        let ground_index_count = 8 * 8 * 6;
        let edge_index_count = 8 * 6;
        let expected_outward = [Vec3::Z, Vec3::NEG_Z, Vec3::NEG_X, Vec3::X];
        for (edge_i, &outward) in expected_outward.iter().enumerate() {
            let start = ground_index_count + edge_i * edge_index_count;
            let slice = &idx[start..start + edge_index_count];
            for tri in slice.as_chunks::<3>().0 {
                let a = Vec3::from_array(pos[tri[0] as usize]);
                let b = Vec3::from_array(pos[tri[1] as usize]);
                let c = Vec3::from_array(pos[tri[2] as usize]);
                let normal = (b - a).cross(c - a);
                assert!(
                    normal.dot(outward) > 0.0,
                    "skirt edge {edge_i} wound inward: normal={normal:?} outward={outward:?}"
                );
            }
        }
    }

    #[test]
    fn async_terrain_rebuild_queue_enforces_per_frame_commit_cap_and_deduplicates() {
        let (tile, data) = sloped_tile_and_data();
        let data = Arc::new(data);
        let mut queue = AsyncTerrainRebuildQueue::default();

        for tile_index in 0..5_usize {
            queue.enqueue(TerrainRebuildJob {
                tile_index,
                cdlod_level: 1,
                tile: tile.clone(),
                data: Arc::clone(&data),
                skirt_depth: 32.0,
                include_vertex_colors: false,
                uv_repeat: 1.0,
                cutout_mask: None,
            });
        }
        // Duplicate request for tile 0 at same LOD is ignored; newer LOD supersedes cleanly.
        queue.enqueue(TerrainRebuildJob {
            tile_index: 0,
            cdlod_level: 1,
            tile: tile.clone(),
            data: Arc::clone(&data),
            skirt_depth: 32.0,
            include_vertex_colors: false,
            uv_repeat: 1.0,
            cutout_mask: None,
        });
        assert_eq!(queue.pending_count(), 5);
        queue.enqueue(TerrainRebuildJob {
            tile_index: 0,
            cdlod_level: 0,
            tile,
            data,
            skirt_depth: 32.0,
            include_vertex_colors: false,
            uv_repeat: 1.0,
            cutout_mask: None,
        });
        assert_eq!(queue.pending_count(), 5);

        // Wait for any background AsyncComputeTaskPool tasks to finish into `ready` without
        // committing them, then verify strict per-frame commit capping (2 + 2 + 1).
        for _ in 0..400 {
            let _ = queue.drain_completed(0);
            if queue.in_flight.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(queue.in_flight.is_empty());

        // Drain capped at MAX_TERRAIN_COMMITS_PER_FRAME = 2 per frame across 3 frames.
        let f1 = queue.drain_completed(MAX_TERRAIN_COMMITS_PER_FRAME);
        let f2 = queue.drain_completed(MAX_TERRAIN_COMMITS_PER_FRAME);
        let f3 = queue.drain_completed(MAX_TERRAIN_COMMITS_PER_FRAME);
        assert_eq!(f1.len(), 2);
        assert_eq!(f2.len(), 2);
        assert_eq!(f3.len(), 1);
        assert_eq!(queue.pending_count(), 0);
        assert!(
            f1.iter()
                .chain(&f2)
                .chain(&f3)
                .any(|c| c.tile_index == 0 && c.cdlod_level == 0)
        );
    }
}
