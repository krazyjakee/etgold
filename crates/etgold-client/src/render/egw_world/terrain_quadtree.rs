//! GPU-displaced sub-tile CDLOD terrain quadtree for ETGold World (`.egw`) maps (#139).
//!
//! Instead of rebuilding monolithic `12,288`-unit tile meshes on the CPU when the camera moves,
//! each GPU terrain tile uploads one compact `Rgba32Float` data texture containing exact `f32`
//! height, seamless cross-tile normals, and precomputed sun horizon self-shadowing, then renders
//! through a static depth-3 quadtree (`1 + 4 + 16 + 64 = 85` nodes max per tile, leaf patches
//! `1,536` units wide on Iron Valley).
//!
//! Every patch in the world shares ONE static `33 × 33` unit grid [`Mesh`], and every patch in a
//! tile shares ONE [`super::terrain_material::EgwTerrainMaterial`], so Bevy's GPU indirect drawing
//! batches all visible patches of a tile into a single instanced draw call while frustum and Hi-Z
//! occlusion culling operate at `1,536`-unit granularity using each patch's tight height bounds.
//! Vertex geomorphing in `egw_terrain.wgsl` eliminates both cracks and LOD popping without fog:
//! [`geomorph_band`] is the single definition of where a patch morphs, and it is derived from the
//! same split distance [`TerrainTileQuadtree::select_visible`] uses, so a patch is always fully
//! morphed onto its parent's grid before it merges and unmorphed wherever it meets finer patches.

use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::camera::primitives::Aabb;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_bsp::{
    EgwHeightfieldCutoutMask, EgwHeightfieldTile, EgwHeightfieldTileData, EgwSunLight,
};

use super::EgwRenderBudget;
use super::terrain_normals::{WorldTileGrid, world_terrain_normal_at_grid};
use crate::render::coords::et_to_bevy_pos;

/// Grid quads per axis of the shared CDLOD unit patch mesh (`33 × 33` vertices, `2,048` tris).
/// Must be even so odd vertices morph cleanly onto their parent even vertices.
pub const PATCH_GRID_QUADS: u32 = 32;

/// Maximum quadtree subdivision depth inside a single terrain tile (`2^3 = 8` leaves per axis:
/// `12,288 / 8 = 1,536`-unit patches on Iron Valley).
pub const QUADTREE_MAX_DEPTH: u32 = 3;

/// Ratio of split distance to patch side length: a patch of side `S` is replaced by its four
/// children while the camera is horizontally within `S * QUADTREE_SPLIT_RATIO * split_scale` of
/// its footprint (`egw_terrain.wgsl` hardcodes the same ratio, see [`geomorph_band`]).
pub const QUADTREE_SPLIT_RATIO: f32 = 1.85;

/// Smallest per-tier split scale. Below `~0.8` a patch's far corner is further away than its
/// parent's merge distance, so no geomorph band can keep neighbouring patches crack-free; `1.0`
/// leaves a band `~0.36` patch sides wide. Low tiers save triangles through
/// [`EgwRenderBudget::min_cdlod_level`] (the depth cap) instead.
pub const QUADTREE_MIN_SPLIT_SCALE: f32 = 1.0;

/// Largest per-tier split scale.
pub const QUADTREE_MAX_SPLIT_SCALE: f32 = 2.0;

/// Slack (Quake units) at both ends of the geomorph band, covering the camera travel between two
/// CPU quadtree evaluations ([`QUADTREE_REFRESH_DISTANCE`]). Capped at 4% of the patch side.
pub const GEOMORPH_MARGIN: f32 = 64.0;

/// Camera travel (Quake units) after which patch splits are re-evaluated on the CPU. Must stay
/// well below [`GEOMORPH_MARGIN`]: the shader morphs against the live camera every frame.
pub const QUADTREE_REFRESH_DISTANCE: f32 = 16.0;

/// Per-tier quadtree split scale for `budget` (`cdlod_base_distance / 2048`, clamped). The value
/// baked into a world's terrain materials at spawn must also drive its CPU patch selection.
#[must_use]
pub fn quadtree_split_scale(budget: &EgwRenderBudget) -> f32 {
    let scale = budget.cdlod_base_distance / 2048.0;
    if scale.is_finite() {
        scale.clamp(QUADTREE_MIN_SPLIT_SCALE, QUADTREE_MAX_SPLIT_SCALE)
    } else {
        QUADTREE_MIN_SPLIT_SCALE
    }
}

/// Horizontal camera distances `(start, end)` between which a patch of side `patch_size` slides
/// its odd vertices onto its parent's grid, or `None` for whole-tile root patches (they have no
/// parent to merge into). **`egw_terrain.wgsl` mirrors this formula; change both together.**
///
/// With `R = patch_size * QUADTREE_SPLIT_RATIO * split_scale` (this patch's own split distance):
/// - `end = 2R - margin`: the parent merges back once the camera is `2R` from the parent's
///   footprint, and every vertex of this patch is at least that far away by then, so the patch
///   already matches the parent's unmorphed grid when it is swapped out.
/// - `start = R + sqrt(2) * patch_size + margin`: while this patch (or a same-sized neighbour) is
///   split, none of its vertices can be further away than that, so the patch is unmorphed along
///   every edge shared with finer patches and at the instant its own children replace it.
#[must_use]
pub fn geomorph_band(patch_size: f32, tile_size: f32, split_scale: f32) -> Option<(f32, f32)> {
    if patch_size >= tile_size * 0.999 {
        return None;
    }
    let split_dist = patch_size * QUADTREE_SPLIT_RATIO * split_scale.max(QUADTREE_MIN_SPLIT_SCALE);
    let margin = GEOMORPH_MARGIN.min(patch_size * 0.04);
    let end = 2.0 * split_dist - margin;
    let start = (split_dist + patch_size * 1.4143 + margin).min(end - 1.0);
    Some((start, end))
}

/// Number of raymarch steps used when precomputing each texel's sun horizon self-shadow factor.
const HORIZON_TRACE_STEPS: usize = 12;

/// Maximum horizontal distance (Quake units) marched for far terrain ridge self-shadowing.
const HORIZON_TRACE_DISTANCE: f32 = 12_288.0;

/// Single node in a tile's static CDLOD quadtree (id Tech 3 Z-up bounds).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerrainQuadNode {
    /// Index of this node inside its tile's flat node array.
    pub node_index: usize,
    /// Subdivision depth (`0` = full tile, up to [`QUADTREE_MAX_DEPTH`]).
    pub depth: u32,
    /// World-space Z-up XY minimum corner of this patch.
    pub origin_xy: [f32; 2],
    /// Side length of this square patch in Quake units.
    pub size: f32,
    /// Minimum Z elevation across all heightfield samples inside this patch.
    pub min_z: f32,
    /// Maximum Z elevation across all heightfield samples inside this patch.
    pub max_z: f32,
    /// Indices of the 4 child nodes (`None` on leaf nodes).
    pub children: Option<[usize; 4]>,
    /// `true` when every heightfield cell inside this node is punched out by an `ECM1` cutout
    /// mask (`select_visible` skips this node completely, #154).
    pub fully_cutout: bool,
}

impl TerrainQuadNode {
    /// Bevy Y-up [`Transform`] placing the shared unit grid patch over this node's footprint.
    ///
    /// The unit grid spans local `x in [0, 1]`, `z in [-1, 0]` (`y = 0`), so scaling by
    /// `(size, 1, size)` at `(origin_x, 0, -origin_y)` maps `(u, v)` directly to world
    /// `(origin_x + u * size, height, -(origin_y + v * size))`.
    #[must_use]
    pub fn patch_transform(&self) -> Transform {
        let origin_et = glam::Vec3::new(self.origin_xy[0], self.origin_xy[1], 0.0);
        Transform {
            translation: et_to_bevy_pos(origin_et),
            rotation: Quat::IDENTITY,
            scale: Vec3::new(self.size, 1.0, self.size),
        }
    }

    /// Local-space [`Aabb`] for this patch entity (transformed by [`Self::patch_transform`] into
    /// exact world-space bounds for Bevy frustum culling and GPU Hi-Z occlusion culling).
    #[must_use]
    pub fn local_aabb(&self) -> Aabb {
        // Small vertical pad covers bilinear interpolation / geomorphing slack.
        let lo = Vec3::new(0.0, self.min_z - 16.0, -1.0);
        let hi = Vec3::new(1.0, self.max_z + 16.0, 0.0);
        Aabb::from_min_max(lo, hi)
    }

    /// Horizontal (id Tech 3 XY) distance from Z-up `point` to this node's square footprint.
    ///
    /// Deliberately ignores height: `egw_terrain.wgsl` morphs on the horizontal camera distance of
    /// each vertex, and split selection has to use the same metric to stay inside
    /// [`geomorph_band`].
    #[must_use]
    pub fn horizontal_distance_to(&self, point: Vec3) -> f32 {
        let lo = Vec2::new(self.origin_xy[0], self.origin_xy[1]);
        let hi = lo + Vec2::splat(self.size);
        let p = Vec2::new(point.x, point.y);
        let d = p.distance(p.clamp(lo, hi));
        if d.is_finite() { d } else { f32::MAX }
    }
}

/// Static CDLOD quadtree covering one `.egw` terrain tile.
#[derive(Debug, Clone)]
pub struct TerrainTileQuadtree {
    pub tile_index: usize,
    pub max_depth: u32,
    pub nodes: Vec<TerrainQuadNode>,
}

impl TerrainTileQuadtree {
    /// Build a static quadtree over `tile` / `data` up to `max_depth` (`0..=QUADTREE_MAX_DEPTH`),
    /// computing exact per-node `[min_z, max_z]` elevation bounds from the height samples.
    #[must_use]
    pub fn build(
        tile_index: usize,
        tile: &EgwHeightfieldTile,
        data: &EgwHeightfieldTileData,
        max_depth: u32,
    ) -> Self {
        Self::build_with_cutout(tile_index, tile, data, max_depth, None)
    }

    /// [`Self::build`] with an optional `ECM1` heightfield cutout mask so nodes whose cells are
    /// completely punched out are marked [`TerrainQuadNode::fully_cutout`] and never drawn (#154).
    #[must_use]
    pub fn build_with_cutout(
        tile_index: usize,
        tile: &EgwHeightfieldTile,
        data: &EgwHeightfieldTileData,
        max_depth: u32,
        cutout_mask: Option<&EgwHeightfieldCutoutMask>,
    ) -> Self {
        let max_depth = max_depth.min(QUADTREE_MAX_DEPTH);
        let mut nodes = Vec::with_capacity(85);
        build_node(
            &mut nodes,
            tile,
            data,
            cutout_mask,
            0,
            max_depth,
            tile.origin_xy,
            tile.tile_size,
            0.0,
            0.0,
            1.0,
            1.0,
        );
        Self {
            tile_index,
            max_depth,
            nodes,
        }
    }

    /// Select the patch nodes drawn for `camera_et` and write `true`/`false` into `active`
    /// (resized to `self.nodes.len()`).
    ///
    /// `split_scale` must be the [`quadtree_split_scale`] baked into this world's terrain
    /// materials. `min_cdlod_level` lets `Low` / `Minimal` tiers cap the subdivision depth.
    ///
    /// Selection is purely distance based: Bevy frustum-culls every patch per view from its
    /// [`Aabb`], so patches outside the main camera still cast sun shadows into it and nothing has
    /// to be re-selected (or can be missing at the screen edge) when the camera only turns.
    pub fn select_visible(
        &self,
        camera_et: Vec3,
        split_scale: f32,
        min_cdlod_level: u32,
        active: &mut Vec<bool>,
    ) {
        active.clear();
        active.resize(self.nodes.len(), false);
        if self.nodes.is_empty() {
            return;
        }
        let max_depth = self
            .max_depth
            .saturating_sub(min_cdlod_level.min(self.max_depth));
        let dist_scale = if split_scale.is_finite() {
            split_scale.clamp(QUADTREE_MIN_SPLIT_SCALE, QUADTREE_MAX_SPLIT_SCALE)
        } else {
            QUADTREE_MIN_SPLIT_SCALE
        };
        select_recursive(&self.nodes, 0, camera_et, max_depth, dist_scale, active);
    }
}

#[allow(clippy::too_many_arguments)]
fn build_node(
    nodes: &mut Vec<TerrainQuadNode>,
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    cutout_mask: Option<&EgwHeightfieldCutoutMask>,
    depth: u32,
    max_depth: u32,
    origin_xy: [f32; 2],
    size: f32,
    u0: f32,
    v0: f32,
    u1: f32,
    v1: f32,
) -> usize {
    let idx = nodes.len();
    let (min_z, max_z) = sample_region_z_bounds(data, tile, u0, v0, u1, v1);
    let leaf_cutout = cutout_mask.is_some_and(|m| region_is_fully_cutout(m, u0, v0, u1, v1));
    nodes.push(TerrainQuadNode {
        node_index: idx,
        depth,
        origin_xy,
        size,
        min_z,
        max_z,
        children: None,
        fully_cutout: leaf_cutout,
    });

    if depth < max_depth {
        let half = size * 0.5;
        let um = (u0 + u1) * 0.5;
        let vm = (v0 + v1) * 0.5;
        let c00 = build_node(
            nodes,
            tile,
            data,
            cutout_mask,
            depth + 1,
            max_depth,
            [origin_xy[0], origin_xy[1]],
            half,
            u0,
            v0,
            um,
            vm,
        );
        let c10 = build_node(
            nodes,
            tile,
            data,
            cutout_mask,
            depth + 1,
            max_depth,
            [origin_xy[0] + half, origin_xy[1]],
            half,
            um,
            v0,
            u1,
            vm,
        );
        let c01 = build_node(
            nodes,
            tile,
            data,
            cutout_mask,
            depth + 1,
            max_depth,
            [origin_xy[0], origin_xy[1] + half],
            half,
            u0,
            vm,
            um,
            v1,
        );
        let c11 = build_node(
            nodes,
            tile,
            data,
            cutout_mask,
            depth + 1,
            max_depth,
            [origin_xy[0] + half, origin_xy[1] + half],
            half,
            um,
            vm,
            u1,
            v1,
        );
        nodes[idx].children = Some([c00, c10, c01, c11]);
        let child_min = nodes[c00]
            .min_z
            .min(nodes[c10].min_z)
            .min(nodes[c01].min_z)
            .min(nodes[c11].min_z);
        let child_max = nodes[c00]
            .max_z
            .max(nodes[c10].max_z)
            .max(nodes[c01].max_z)
            .max(nodes[c11].max_z);
        nodes[idx].min_z = child_min;
        nodes[idx].max_z = child_max;
        nodes[idx].fully_cutout = nodes[c00].fully_cutout
            && nodes[c10].fully_cutout
            && nodes[c01].fully_cutout
            && nodes[c11].fully_cutout;
    }

    idx
}

fn region_is_fully_cutout(
    mask: &EgwHeightfieldCutoutMask,
    u0: f32,
    v0: f32,
    u1: f32,
    v1: f32,
) -> bool {
    let cells_x = mask.cells_x();
    let cells_y = mask.cells_y();
    if cells_x == 0 || cells_y == 0 {
        return false;
    }
    let cx0 = ((u0 * cells_x as f32).floor() as u32).min(cells_x - 1);
    let cx1 = ((u1 * cells_x as f32).ceil() as u32).clamp(cx0 + 1, cells_x);
    let cy0 = ((v0 * cells_y as f32).floor() as u32).min(cells_y - 1);
    let cy1 = ((v1 * cells_y as f32).ceil() as u32).clamp(cy0 + 1, cells_y);
    for cy in cy0..cy1 {
        for cx in cx0..cx1 {
            if !mask.is_cell_cutout(cx, cy) {
                return false;
            }
        }
    }
    true
}

fn sample_region_z_bounds(
    data: &EgwHeightfieldTileData,
    tile: &EgwHeightfieldTile,
    u0: f32,
    v0: f32,
    u1: f32,
    v1: f32,
) -> (f32, f32) {
    let w = data.width as usize;
    let h = data.height as usize;
    if w < 2 || h < 2 || data.samples.is_empty() {
        return (tile.min_z, tile.max_z);
    }
    let ix0 = ((u0 * (w - 1) as f32).floor() as usize).min(w - 1);
    let ix1 = ((u1 * (w - 1) as f32).ceil() as usize).min(w - 1);
    let iy0 = ((v0 * (h - 1) as f32).floor() as usize).min(h - 1);
    let iy1 = ((v1 * (h - 1) as f32).ceil() as usize).min(h - 1);
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    for iy in iy0..=iy1 {
        for ix in ix0..=ix1 {
            let z = data.grid_height(ix, iy);
            lo = lo.min(z);
            hi = hi.max(z);
        }
    }
    if lo.is_finite() && hi.is_finite() {
        (lo, hi)
    } else {
        (tile.min_z, tile.max_z)
    }
}

fn select_recursive(
    nodes: &[TerrainQuadNode],
    idx: usize,
    camera_et: Vec3,
    max_depth: u32,
    dist_scale: f32,
    active: &mut [bool],
) {
    let node = nodes[idx];
    if node.fully_cutout {
        return;
    }
    let split_dist = node.size * QUADTREE_SPLIT_RATIO * dist_scale;
    if node.depth < max_depth
        && let Some(children) = node.children
        && node.horizontal_distance_to(camera_et) < split_dist
    {
        for child in children {
            select_recursive(nodes, child, camera_et, max_depth, dist_scale, active);
        }
    } else {
        active[idx] = true;
    }
}

/// Marker component on a spawned GPU-displaced CDLOD quadtree terrain patch entity (#139).
#[derive(Component, Debug, Clone, Copy)]
pub struct EgwTerrainPatchEntity {
    /// Index into [`etgold_bsp::EgwManifest::tiles`].
    pub tile_index: usize,
    /// Index into that tile's [`TerrainTileQuadtree::nodes`].
    pub node_index: usize,
}

/// Build the single shared unit grid [`Mesh`] (`PATCH_GRID_QUADS × PATCH_GRID_QUADS`) used by
/// every GPU-displaced CDLOD terrain patch.
///
/// Local positions span `x in [0, 1]`, `z in [-1, 0]` (`y = 0`), UVs span `[0, 1]^2`, and
/// triangles wind counter-clockwise seen from `+Y` so hardware backface culling (`Face::Back`)
/// works cleanly without skirts.
#[must_use]
pub fn build_cdlod_unit_patch_mesh(quads: u32) -> Mesh {
    let n = quads.max(2) as usize;
    let verts_per_side = n + 1;
    let vcount = verts_per_side * verts_per_side;
    let mut positions = Vec::with_capacity(vcount);
    let mut normals = Vec::with_capacity(vcount);
    let mut uvs = Vec::with_capacity(vcount);
    let mut uvs_b = Vec::with_capacity(vcount);
    let mut tangents = Vec::with_capacity(vcount);
    let mut indices = Vec::with_capacity(n * n * 6);

    let inv_n = 1.0 / n as f32;
    for r in 0..verts_per_side {
        let v = r as f32 * inv_n;
        for c in 0..verts_per_side {
            let u = c as f32 * inv_n;
            positions.push([u, 0.0, -v]);
            normals.push([0.0, 1.0, 0.0]);
            uvs.push([u, v]);
            uvs_b.push([1.0, 0.0]);
            tangents.push([1.0, 0.0, 0.0, 1.0]);
        }
    }

    for r in 0..n {
        for c in 0..n {
            let i00 = (r * verts_per_side + c) as u32;
            let i10 = i00 + 1;
            let i01 = ((r + 1) * verts_per_side + c) as u32;
            let i11 = i01 + 1;
            // CCW seen from above (+Y in Bevy), matching `EgwHeightfieldCollider`'s `v00 -> v11`
            // quad diagonal split.
            indices.extend_from_slice(&[i00, i10, i11, i00, i11, i01]);
        }
    }

    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_1, uvs_b);
    mesh.insert_attribute(Mesh::ATTRIBUTE_TANGENT, tangents);
    mesh.insert_indices(Indices::U32(indices));
    mesh
}

/// Build the per-tile `Rgba32Float` GPU terrain data texture (`width × height`):
/// - `R`: exact world Z height (`f32`) matching `EgwCollisionWorld`
/// - `G`: seamless cross-tile Z-up normal X
/// - `B`: seamless cross-tile Z-up normal Y
/// - `A`: precomputed sun horizon self-shadow / topographic relief factor in `[0.42, 1.0]`
#[must_use]
pub fn build_tile_terrain_data_image(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    sun: &EgwSunLight,
    world_tiles: &[(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)],
) -> Image {
    let grid = WorldTileGrid::build(world_tiles);
    let hint_tile = world_tiles.iter().position(|(t, _)| std::ptr::eq(t, tile));
    build_tile_terrain_data_image_indexed(tile, data, sun, world_tiles, &grid, hint_tile)
}

/// [`build_tile_terrain_data_image`] reusing a prebuilt [`WorldTileGrid`] (for parallel off-thread
/// map-load baking across all terrain tiles).
#[must_use]
pub fn build_tile_terrain_data_image_indexed(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    sun: &EgwSunLight,
    world_tiles: &[(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)],
    grid: &WorldTileGrid,
    hint_tile: Option<usize>,
) -> Image {
    let w = data.width.max(2) as usize;
    let h = data.height.max(2) as usize;

    let incoming = Vec3::from_array(sun.direction);
    let toward_sun = if incoming.is_finite() && incoming.length_squared() > 1e-8 {
        -incoming.normalize()
    } else {
        -Vec3::from_array(EgwSunLight::default().direction).normalize()
    };
    let sun_horiz = Vec2::new(toward_sun.x, toward_sun.y);
    let sun_horiz_len = sun_horiz.length();
    let sun_step_dir = if sun_horiz_len > 1e-4 {
        sun_horiz / sun_horiz_len
    } else {
        Vec2::X
    };
    let sun_tan = if sun_horiz_len > 1e-4 {
        (toward_sun.z / sun_horiz_len).max(0.05)
    } else {
        10.0
    };

    let mut bytes = Vec::with_capacity(w * h * 16);
    let inv_w = 1.0 / (w - 1) as f32;
    let inv_h = 1.0 / (h - 1) as f32;
    let base_step = HORIZON_TRACE_DISTANCE / (HORIZON_TRACE_STEPS as f32);
    let horizon_steps: [(f32, f32, f32); HORIZON_TRACE_STEPS] = std::array::from_fn(|i| {
        let frac = (i + 1) as f32 / HORIZON_TRACE_STEPS as f32;
        let dist = (frac * frac) * HORIZON_TRACE_DISTANCE + base_step * 0.15;
        (sun_step_dir.x * dist, sun_step_dir.y * dist, 1.0 / dist)
    });

    for iy in 0..h {
        let v = iy as f32 * inv_h;
        let wy = tile.origin_xy[1] + v * tile.tile_size;
        for ix in 0..w {
            let u = ix as f32 * inv_w;
            let wx = tile.origin_xy[0] + u * tile.tile_size;
            let wz = data.grid_height(ix, iy);
            let n = world_terrain_normal_at_grid(tile, data, ix, iy, grid, world_tiles);

            // Coarse horizon raymarch toward the sun for fog-free distant ridge self-shadowing.
            let horizon = if toward_sun.z <= 0.02 || sun_horiz_len <= 1e-4 {
                1.0_f32
            } else {
                let mut max_slope = 0.0_f32;
                let mut cur_hint = hint_tile;
                for &(dx, dy, inv_dist) in &horizon_steps {
                    let sx = wx + dx;
                    let sy = wy + dy;
                    if let Some((hit_tile, sh)) =
                        grid.sample_height_with_tile(world_tiles, sx, sy, cur_hint)
                    {
                        cur_hint = Some(hit_tile);
                        max_slope = max_slope.max((sh - wz) * inv_dist);
                    }
                }
                let excess = (max_slope - sun_tan).max(0.0);
                // Smooth soft shadow transition across ridge silhouettes.
                let shadow = (excess / (sun_tan * 0.45 + 0.08)).clamp(0.0, 1.0);
                1.0 - shadow * 0.58
            };

            for f in [wz, n.x, n.y, horizon] {
                bytes.extend_from_slice(&f.to_le_bytes());
            }
        }
    }

    let mut img = Image::new(
        Extent3d {
            width: w as u32,
            height: h as u32,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        bytes,
        TextureFormat::Rgba32Float,
        RenderAssetUsages::RENDER_WORLD,
    );
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Nearest,
        min_filter: ImageFilterMode::Nearest,
        mipmap_filter: ImageFilterMode::Nearest,
        ..default()
    });
    img
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_tile(
        origin: [f32; 2],
        size: f32,
        res: u32,
    ) -> (EgwHeightfieldTile, Arc<EgwHeightfieldTileData>) {
        let min_z = 0.0;
        let max_z = 1000.0;
        let mut samples = Vec::with_capacity((res * res) as usize);
        for y in 0..res {
            for x in 0..res {
                let u = x as f32 / (res - 1) as f32;
                let v = y as f32 / (res - 1) as f32;
                // Tall ridge on the east half so west-facing slope is horizon-shadowed.
                let z = (u * std::f32::consts::PI).sin() * 800.0 + v * 100.0;
                samples.push(((z / max_z).clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16);
            }
        }
        (
            EgwHeightfieldTile {
                origin_xy: origin,
                tile_size: size,
                resolution: res,
                min_z,
                max_z,
                height_path: "maps/test/tile_0.ehf".to_owned(),
                splat_path: None,
                surface_flags: 0,
                material_layers: Vec::new(),
                layer_surface_flags: Vec::new(),
            },
            Arc::new(EgwHeightfieldTileData {
                width: res,
                height: res,
                min_z,
                max_z,
                samples,
            }),
        )
    }

    #[test]
    fn unit_patch_mesh_faces_upward_for_backface_culling() {
        let mesh = build_cdlod_unit_patch_mesh(8);
        assert_eq!(mesh.count_vertices(), 9 * 9);
        let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("positions");
        };
        let Some(Indices::U32(idx)) = mesh.indices() else {
            panic!("indices");
        };
        assert_eq!(idx.len(), 8 * 8 * 6);
        for tri in idx.as_chunks::<3>().0 {
            let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| Vec3::from_array(pos[i as usize]));
            assert!((b - a).cross(c - a).y > 0.0, "terrain patch must face +Y");
        }
    }

    #[test]
    fn quadtree_subdivides_near_camera_and_keeps_far_tiles_coarse() {
        let (tile, data) = test_tile([0.0, 0.0], 12_288.0, 33);
        let qt = TerrainTileQuadtree::build(0, &tile, &data, QUADTREE_MAX_DEPTH);
        assert_eq!(qt.nodes.len(), 1 + 4 + 16 + 64);

        let budget = EgwRenderBudget::for_tier(crate::hardware_profile::HardwareTier::High);
        let mut active = Vec::new();

        // Far camera: entire tile collapses to 1 coarse root patch.
        let scale = quadtree_split_scale(&budget);
        qt.select_visible(
            Vec3::new(40_000.0, 40_000.0, 500.0),
            scale,
            budget.min_cdlod_level,
            &mut active,
        );
        let far_count = active.iter().filter(|&&v| v).count();
        assert_eq!(far_count, 1);
        assert!(active[0]);

        // Near camera inside tile corner: subdivides down to fine depth-3 leaves.
        qt.select_visible(
            Vec3::new(500.0, 500.0, 300.0),
            scale,
            budget.min_cdlod_level,
            &mut active,
        );
        let near_count = active.iter().filter(|&&v| v).count();
        assert!(
            near_count > 10,
            "expected subdivided patches, got {near_count}"
        );
        assert!(!active[0]);
        assert!(
            active
                .iter()
                .enumerate()
                .any(|(i, &on)| on && qt.nodes[i].depth == QUADTREE_MAX_DEPTH)
        );
    }

    /// Morph factor `egw_terrain.wgsl` applies to a vertex of a `patch_size` patch at horizontal
    /// camera distance `dist`.
    fn shader_morph(patch_size: f32, tile_size: f32, split_scale: f32, dist: f32) -> f32 {
        geomorph_band(patch_size, tile_size, split_scale).map_or(0.0, |(start, end)| {
            ((dist - start) / (end - start).max(1.0)).clamp(0.0, 1.0)
        })
    }

    #[test]
    fn geomorph_band_is_ordered_and_roots_never_morph() {
        for split_scale in [0.3_f32, 1.0, 1.25, 2.0] {
            assert_eq!(geomorph_band(12_288.0, 12_288.0, split_scale), None);
            for size in [1536.0_f32, 3072.0, 6144.0] {
                let (start, end) = geomorph_band(size, 12_288.0, split_scale).expect("band");
                let split = size * QUADTREE_SPLIT_RATIO * split_scale.max(QUADTREE_MIN_SPLIT_SCALE);
                // Unmorphed across its own split, fully morphed before the parent merges at `2R`.
                assert!(start > split + size * std::f32::consts::SQRT_2);
                assert!(start < end && end < 2.0 * split);
            }
        }
    }

    #[test]
    fn geomorph_band_keeps_patch_edges_crack_free_at_every_split_scale() {
        const TILE: f32 = 12_288.0;
        let tiles: Vec<_> = (0..4)
            .map(|i| test_tile([(i % 2) as f32 * TILE, (i / 2) as f32 * TILE], TILE, 33))
            .collect();
        let trees: Vec<_> = tiles
            .iter()
            .enumerate()
            .map(|(i, (tile, data))| TerrainTileQuadtree::build(i, tile, data, QUADTREE_MAX_DEPTH))
            .collect();
        let mut active = Vec::new();
        let mut mixed_edges = 0usize;
        for split_scale in [1.0_f32, 1.25, 2.0] {
            for step in 0..24 {
                // Deterministic sweep across and around the 2 x 2 tile block.
                let t = step as f32;
                let camera = Vec3::new(
                    -5000.0 + t * 1523.0,
                    9000.0 + (t * 0.7).sin() * 11_000.0,
                    400.0,
                );
                // The shader morphs against the live camera, which may have travelled up to
                // `QUADTREE_REFRESH_DISTANCE` since the CPU last selected patches.
                let gpu_camera = Vec2::new(camera.x + 11.0, camera.y - 11.0);
                let mut patches: Vec<TerrainQuadNode> = Vec::new();
                for qt in &trees {
                    qt.select_visible(camera, split_scale, 0, &mut active);
                    patches.extend(
                        qt.nodes
                            .iter()
                            .zip(&active)
                            .filter(|(_, on)| **on)
                            .map(|(node, _)| *node),
                    );
                }
                for fine in &patches {
                    let f_lo = Vec2::from_array(fine.origin_xy);
                    let f_hi = f_lo + Vec2::splat(fine.size);
                    for coarse in patches.iter().filter(|c| c.size > fine.size) {
                        let c_lo = Vec2::from_array(coarse.origin_xy);
                        let c_hi = c_lo + Vec2::splat(coarse.size);
                        if f_hi.x < c_lo.x || f_lo.x > c_hi.x || f_hi.y < c_lo.y || f_lo.y > c_hi.y
                        {
                            continue;
                        }
                        assert!(
                            coarse.size <= fine.size * 2.0,
                            "touching patches may differ by one level only"
                        );
                        mixed_edges += 1;
                        let quad = fine.size / PATCH_GRID_QUADS as f32;
                        for i in 0..=PATCH_GRID_QUADS {
                            let along = i as f32 * quad;
                            for vertex in [
                                Vec2::new(f_lo.x + along, f_lo.y),
                                Vec2::new(f_lo.x + along, f_hi.y),
                                Vec2::new(f_lo.x, f_lo.y + along),
                                Vec2::new(f_hi.x, f_lo.y + along),
                            ] {
                                if vertex.cmplt(c_lo).any() || vertex.cmpgt(c_hi).any() {
                                    continue;
                                }
                                // A shared vertex: the fine patch must already sit on the coarse
                                // patch's grid, and the coarse patch must not have left its own.
                                let dist = vertex.distance(gpu_camera);
                                assert!(
                                    shader_morph(fine.size, TILE, split_scale, dist) >= 1.0,
                                    "fine patch not fully morphed at a coarser neighbour"
                                );
                                assert!(
                                    shader_morph(coarse.size, TILE, split_scale, dist) <= 0.0,
                                    "coarse patch morphed at a finer neighbour"
                                );
                            }
                        }
                    }
                }
            }
        }
        assert!(mixed_edges > 0, "sweep never produced a LOD boundary");
    }

    #[test]
    fn terrain_data_image_packs_exact_heights_normals_and_horizon_shadows() {
        let world = vec![test_tile([0.0, 0.0], 4096.0, 17)];
        let sun = EgwSunLight {
            // Incoming sun from +X (low eastern sun casts shadow west of the ridge).
            direction: [-0.95, 0.0, -0.31],
            ..EgwSunLight::default()
        };
        let img = build_tile_terrain_data_image(&world[0].0, &world[0].1, &sun, &world);
        assert_eq!(img.texture_descriptor.format, TextureFormat::Rgba32Float);
        assert_eq!(img.width(), 17);
        assert_eq!(img.height(), 17);
        let raw = img.data.as_ref().expect("image bytes");
        assert_eq!(raw.len(), 17 * 17 * 16);

        let pixel = |ix: usize, iy: usize| -> [f32; 4] {
            let base = (iy * 17 + ix) * 16;
            std::array::from_fn(|k| {
                f32::from_le_bytes([
                    raw[base + k * 4],
                    raw[base + k * 4 + 1],
                    raw[base + k * 4 + 2],
                    raw[base + k * 4 + 3],
                ])
            })
        };
        let peak = pixel(8, 8);
        assert!((peak[0] - world[0].1.grid_height(8, 8)).abs() < 1e-4);
        assert!(peak[3] > 0.95, "ridge peak should be sunlit: {}", peak[3]);

        // Foot of the ridge on the west (x = 1) is shadowed by the ridge to its east (+X).
        let west_foot = pixel(1, 8);
        assert!(
            west_foot[3] < 0.85,
            "west foot behind ridge should be horizon-shadowed: {}",
            west_foot[3]
        );
    }

    #[test]
    fn quadtree_skips_fully_cutout_nodes() {
        let (tile, data) = test_tile([0.0, 0.0], 1024.0, 9);
        let mut mask = EgwHeightfieldCutoutMask::new(8, 8).expect("8x8 cutout mask");
        // Punch out the entire lower-left quadrant (cells 0..4, 0..4).
        for cy in 0..4 {
            for cx in 0..4 {
                mask.set_cell_cutout(cx, cy, true);
            }
        }
        let qt = TerrainTileQuadtree::build_with_cutout(0, &tile, &data, 1, Some(&mask));
        assert!(!qt.nodes[0].fully_cutout);
        let children = qt.nodes[0].children.expect("depth-1 children");
        assert!(qt.nodes[children[0]].fully_cutout);
        assert!(!qt.nodes[children[1]].fully_cutout);

        let budget = EgwRenderBudget::for_tier(crate::hardware_profile::HardwareTier::High);
        let mut active = Vec::new();
        qt.select_visible(
            Vec3::new(128.0, 128.0, 64.0),
            quadtree_split_scale(&budget),
            budget.min_cdlod_level,
            &mut active,
        );
        assert!(
            !active[children[0]],
            "fully cutout quadrant must stay hidden"
        );
        assert!(active[children[1]]);
    }
}
