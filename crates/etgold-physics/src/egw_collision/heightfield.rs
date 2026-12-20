//! Z-up heightfield tile collider, `max_z` mip-pyramid acceleration, and triangle-prism traces.

#[cfg(test)]
mod tests;
mod triangle;

use etgold_bsp::egw::EgwHeightfieldCutoutMask;
use etgold_bsp::{EgwHeightfieldTile, EgwHeightfieldTileData};
use glam::Vec3;

use triangle::{position_test_heightfield_triangle, trace_through_heightfield_triangle};

use super::brush::EgwTraceWork;
use super::splat::EgwTileSplatLayers;
use crate::clipmap::{ClipPlane, TraceResult};
use crate::collision_world::dda_traverse_2d;
use crate::contents::{CONTENTS_SOLID, SURFACE_CLIP_EPSILON};

/// Solid crust thickness below each heightfield triangle's lowest vertex (`tri_min_z`).
/// Thick enough to stop fast footsteps and traces cleanly while leaving subterranean tunnels and
/// caverns excavated beneath mountain overburden open air.
const TERRAIN_THICKNESS: f32 = 48.0;

/// Reduction factor per axis for each level of the heightfield coarse `max_z` mip-pyramid (`4×4`).
const HF_MIP_FACTOR: usize = 4;

/// Maximum number of coarse `max_z` mip levels built per heightfield tile (`4^4 = 256` quads/block).
const HF_MAX_MIP_LEVELS: usize = 4;

/// Paired heightfield tile metadata and decoded `EHF1` height samples for
/// [`super::EgwCollisionWorld`].
#[derive(Debug, Clone, PartialEq)]
pub struct EgwHeightfieldData {
    /// Tile placement, world size, elevation bounds, and surface flags from [`etgold_bsp::EgwManifest`].
    pub tile: EgwHeightfieldTile,
    /// Decoded 16-bit height sample grid (`EHF1`).
    pub data: EgwHeightfieldTileData,
    /// Optional compact per-cell dominant splat-layer grid for per-layer `SURF_*` queries.
    pub splat_layers: Option<EgwTileSplatLayers>,
    /// Optional bit-packed per-cell cutout mask (`ECM1`) punching bunker/tunnel holes.
    pub cutout_mask: Option<EgwHeightfieldCutoutMask>,
}

impl EgwHeightfieldData {
    /// Construct a paired heightfield collision entry from tile metadata and decoded samples.
    #[must_use]
    pub fn new(tile: EgwHeightfieldTile, data: EgwHeightfieldTileData) -> Self {
        Self {
            tile,
            data,
            splat_layers: None,
            cutout_mask: None,
        }
    }

    /// Extract and attach dominant splat layers from a linear `Rgba8` splat image buffer.
    ///
    /// Invalid or empty buffers are ignored cleanly so collision falls back to
    /// [`EgwHeightfieldTile::surface_flags`].
    #[must_use]
    pub fn with_rgba_splat(
        mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
        active_layers: usize,
    ) -> Self {
        self.splat_layers = EgwTileSplatLayers::from_rgba(width, height, rgba, active_layers);
        self
    }

    /// Attach a bit-packed per-cell heightfield cutout mask (`ECM1`) so traces and
    /// `point_contents` cleanly skip punched bunker/tunnel entrance cells.
    #[must_use]
    pub fn with_cutout_mask(mut self, cutout_mask: EgwHeightfieldCutoutMask) -> Self {
        self.cutout_mask = (!cutout_mask.is_empty()).then_some(cutout_mask);
        self
    }

    /// Decode and attach a binary `ECM1` cutout mask payload.
    ///
    /// Invalid, truncated, or all-solid payloads degrade cleanly to `None` without panicking.
    #[must_use]
    pub fn with_ecm1_cutout(mut self, bytes: &[u8]) -> Self {
        self.cutout_mask = EgwHeightfieldCutoutMask::decode_ecm1(bytes)
            .ok()
            .filter(|m| !m.is_empty());
        self
    }
}

/// Single level of a coarse `max_z` mip-pyramid over a heightfield's quad grid.
#[derive(Debug, Clone)]
pub(super) struct MaxZMipLevel {
    /// Fine quads covered per block along each axis (`4`, `16`, `64`, ...).
    block_quads: usize,
    /// Number of coarse blocks along X.
    cols: usize,
    /// Number of coarse blocks along Y.
    rows: usize,
    /// Row-major maximum elevation (`max_z`) across every vertex in each coarse block.
    max_z: Vec<f32>,
}

/// Check whether quad `(cx, cy)` of a `(quad_w × quad_h)` tile is punched out in `mask`.
#[inline]
fn cell_is_cutout_in_mask(
    mask: &EgwHeightfieldCutoutMask,
    quad_w: usize,
    quad_h: usize,
    cx: usize,
    cy: usize,
) -> bool {
    let mx_dim = mask.cells_x() as usize;
    let my_dim = mask.cells_y() as usize;
    if mx_dim == quad_w && my_dim == quad_h {
        mask.is_cell_cutout(cx as u32, cy as u32)
    } else if quad_w == 0 || quad_h == 0 {
        false
    } else {
        let mx = ((cx as u64 * mx_dim as u64) / quad_w as u64) as u32;
        let my = ((cy as u64 * my_dim as u64) / quad_h as u64) as u32;
        mask.is_cell_cutout(mx, my)
    }
}

/// Build a hierarchical `4×4` `max_z` mip-pyramid over `(width - 1) × (height - 1)` quads.
///
/// Each block's `max_z` includes the exact `SURFACE_CLIP_EPSILON / n_top.z` vertical pullback
/// upper bound for every non-cutout quad it covers so coarse Z-culling in `trace_mip_region`
/// cannot skip a steeper neighbor block after an adjacent hit.
fn build_max_z_pyramid(
    width: usize,
    height: usize,
    inv_cell_sum: f32,
    heights: &[f32],
    cutout_mask: Option<&EgwHeightfieldCutoutMask>,
) -> Vec<MaxZMipLevel> {
    let quad_w = width - 1;
    let quad_h = height - 1;
    if quad_w <= HF_MIP_FACTOR && quad_h <= HF_MIP_FACTOR {
        return Vec::new();
    }

    let mut levels = Vec::new();

    // Level 0: 4×4 quad blocks directly from decoded height samples (skipping cutout holes).
    let cols0 = quad_w.div_ceil(HF_MIP_FACTOR);
    let rows0 = quad_h.div_ceil(HF_MIP_FACTOR);
    let mut max_z0 = Vec::with_capacity(cols0 * rows0);
    for br in 0..rows0 {
        let gy0 = br * HF_MIP_FACTOR;
        let gy1 = (gy0 + HF_MIP_FACTOR).min(quad_h);
        for bc in 0..cols0 {
            let gx0 = bc * HF_MIP_FACTOR;
            let gx1 = (gx0 + HF_MIP_FACTOR).min(quad_w);
            let mut m = f32::NEG_INFINITY;
            for gy in gy0..gy1 {
                let row0 = gy * width;
                let row1 = row0 + width;
                for gx in gx0..gx1 {
                    if let Some(mask) = cutout_mask
                        && cell_is_cutout_in_mask(mask, quad_w, quad_h, gx, gy)
                    {
                        continue;
                    }
                    let z00 = heights[row0 + gx];
                    let z10 = heights[row0 + gx + 1];
                    let z01 = heights[row1 + gx];
                    let z11 = heights[row1 + gx + 1];
                    let q_max = z00.max(z10).max(z01).max(z11);
                    let q_min = z00.min(z10).min(z01).min(z11);
                    let clip_z_pad = SURFACE_CLIP_EPSILON * (1.0 + (q_max - q_min) * inv_cell_sum);
                    m = m.max(q_max + clip_z_pad);
                }
            }
            max_z0.push(m);
        }
    }
    levels.push(MaxZMipLevel {
        block_quads: HF_MIP_FACTOR,
        cols: cols0,
        rows: rows0,
        max_z: max_z0,
    });

    // Higher mip levels reduce the previous level by 4×4 blocks.
    while levels.len() < HF_MAX_MIP_LEVELS {
        let Some(prev) = levels.last() else {
            break;
        };
        if prev.cols <= HF_MIP_FACTOR && prev.rows <= HF_MIP_FACTOR {
            break;
        }
        let cols = prev.cols.div_ceil(HF_MIP_FACTOR);
        let rows = prev.rows.div_ceil(HF_MIP_FACTOR);
        let block_quads = prev.block_quads.saturating_mul(HF_MIP_FACTOR);
        let mut max_z = Vec::with_capacity(cols * rows);
        for br in 0..rows {
            let pr0 = br * HF_MIP_FACTOR;
            let pr1 = (pr0 + HF_MIP_FACTOR).min(prev.rows);
            for bc in 0..cols {
                let pc0 = bc * HF_MIP_FACTOR;
                let pc1 = (pc0 + HF_MIP_FACTOR).min(prev.cols);
                let mut m = f32::NEG_INFINITY;
                for pr in pr0..pr1 {
                    let row_base = pr * prev.cols;
                    for pc in pc0..pc1 {
                        m = m.max(prev.max_z[row_base + pc]);
                    }
                }
                max_z.push(m);
            }
        }
        levels.push(MaxZMipLevel {
            block_quads,
            cols,
            rows,
            max_z,
        });
    }

    levels
}

/// Minimum Z reached by the swept box bottom while its XY footprint overlaps
/// `[min_x, max_x] × [min_y, max_y]` within `t in [0.0, max_frac]`, or `None` if disjoint.
#[inline]
fn ray_min_z_in_xy_box(
    tw: &EgwTraceWork,
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    max_frac: f32,
) -> Option<f32> {
    let mut t0 = 0.0_f32;
    let mut t1 = max_frac.clamp(0.0, 1.0);

    let dx = tw.delta.x;
    let ex_min_x = min_x - tw.half_ext.x;
    let ex_max_x = max_x + tw.half_ext.x;
    if dx.abs() <= 1e-12 {
        if !(ex_min_x..=ex_max_x).contains(&tw.start.x) {
            return None;
        }
    } else {
        let inv = tw.inv_delta_x;
        let a = (ex_min_x - tw.start.x) * inv;
        let b = (ex_max_x - tw.start.x) * inv;
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        t0 = t0.max(lo);
        t1 = t1.min(hi);
        if t0 > t1 + 1e-6 {
            return None;
        }
    }

    let dy = tw.delta.y;
    let ex_min_y = min_y - tw.half_ext.y;
    let ex_max_y = max_y + tw.half_ext.y;
    if dy.abs() <= 1e-12 {
        if !(ex_min_y..=ex_max_y).contains(&tw.start.y) {
            return None;
        }
    } else {
        let inv = tw.inv_delta_y;
        let a = (ex_min_y - tw.start.y) * inv;
        let b = (ex_max_y - tw.start.y) * inv;
        let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
        t0 = t0.max(lo);
        t1 = t1.min(hi);
        if t0 > t1 + 1e-6 {
            return None;
        }
    }

    let dz = tw.delta.z;
    let z_a = tw.start.z + t0.min(t1) * dz;
    let z_b = tw.start.z + t1.max(t0) * dz;
    Some(z_a.min(z_b) - tw.half_ext.z)
}

/// Precomputed Z-up heightfield tile collider.
#[derive(Debug, Clone)]
pub(super) struct EgwHeightfieldCollider {
    pub(super) min_x: f32,
    pub(super) min_y: f32,
    pub(super) max_x: f32,
    pub(super) max_y: f32,
    max_z: f32,
    bottom_z: f32,
    cell_dx: f32,
    cell_dy: f32,
    inv_cell_dx: f32,
    inv_cell_dy: f32,
    inv_tile_size: f32,
    /// Unit outward XY diagonal normal for Triangle A `(v00, v10, v11)` (`(-cell_dy, cell_dx, 0)`).
    /// Triangle B `(v00, v11, v01)` uses `-diag_a_normal`.
    diag_a_normal: Vec3,
    /// Precomputed [`ClipPlane::signbits`] for `diag_a_normal`.
    diag_a_signbits: u8,
    /// Precomputed [`ClipPlane::signbits`] for `-diag_a_normal`.
    diag_b_signbits: u8,
    width: usize,
    height: usize,
    surface_flags: u32,
    layer_surface_flags: Vec<u32>,
    /// Bitwise OR of `surface_flags` and all `layer_surface_flags` for `O(1)` LOS opacity checks.
    pub(super) all_surface_flags: u32,
    pub(super) splat_layers: Option<EgwTileSplatLayers>,
    cutout_mask: Option<EgwHeightfieldCutoutMask>,
    pub(super) mip_levels: Vec<MaxZMipLevel>,
    /// Pre-decoded row-major `f32` grid heights (`width * height`), exact match to
    /// `EgwHeightfieldTileData::grid_height`.
    heights: Vec<f32>,
}

impl EgwHeightfieldCollider {
    pub(super) fn from_entry_with_layer_flags(
        entry: EgwHeightfieldData,
        layer_surface_flags: Vec<u32>,
    ) -> Option<Self> {
        let width = entry.data.width as usize;
        let height = entry.data.height as usize;
        let sample_count = width.checked_mul(height)?;
        if width < 2
            || height < 2
            || entry.data.samples.len() < sample_count
            || !entry.tile.tile_size.is_finite()
            || entry.tile.tile_size <= 0.0
            || !entry.tile.origin_xy[0].is_finite()
            || !entry.tile.origin_xy[1].is_finite()
            || !entry.data.min_z.is_finite()
            || !entry.data.max_z.is_finite()
            || entry.data.min_z > entry.data.max_z
        {
            return None;
        }

        let min_x = entry.tile.origin_xy[0];
        let min_y = entry.tile.origin_xy[1];
        let max_x = min_x + entry.tile.tile_size;
        let max_y = min_y + entry.tile.tile_size;
        let min_z = entry.data.min_z.min(entry.tile.min_z);
        let max_z = entry.data.max_z.max(entry.tile.max_z);
        let cell_dx = entry.tile.tile_size / (width - 1) as f32;
        let cell_dy = entry.tile.tile_size / (height - 1) as f32;
        let diag_len = f64::from(cell_dx).hypot(f64::from(cell_dy));
        if !diag_len.is_finite() || diag_len <= 0.0 {
            return None;
        }
        let diag_a_normal = Vec3::new(
            (-f64::from(cell_dy) / diag_len) as f32,
            (f64::from(cell_dx) / diag_len) as f32,
            0.0,
        );
        if !diag_a_normal.is_finite() || diag_a_normal == Vec3::ZERO {
            return None;
        }
        let diag_a_signbits = ClipPlane::new(diag_a_normal, 0.0).signbits;
        let diag_b_signbits = ClipPlane::new(-diag_a_normal, 0.0).signbits;
        let inv_cell_dx = 1.0 / cell_dx;
        let inv_cell_dy = 1.0 / cell_dy;
        let data_min_z = entry.data.min_z;
        let data_z_span = entry.data.max_z - data_min_z;
        let heights: Vec<f32> = entry.data.samples[..sample_count]
            .iter()
            .map(|&raw| data_min_z + (f32::from(raw) / f32::from(u16::MAX)) * data_z_span)
            .collect();
        let cutout_mask = entry.cutout_mask.filter(|m| !m.is_empty());
        let mip_levels = build_max_z_pyramid(
            width,
            height,
            inv_cell_dx + inv_cell_dy,
            &heights,
            cutout_mask.as_ref(),
        );
        let all_surface_flags = layer_surface_flags
            .iter()
            .fold(entry.tile.surface_flags, |acc, &f| acc | f);

        Some(Self {
            min_x,
            min_y,
            max_x,
            max_y,
            max_z,
            bottom_z: min_z - TERRAIN_THICKNESS,
            cell_dx,
            cell_dy,
            inv_cell_dx,
            inv_cell_dy,
            inv_tile_size: 1.0 / entry.tile.tile_size,
            diag_a_normal,
            diag_a_signbits,
            diag_b_signbits,
            width,
            height,
            surface_flags: entry.tile.surface_flags,
            layer_surface_flags,
            all_surface_flags,
            splat_layers: entry.splat_layers,
            cutout_mask,
            mip_levels,
            heights,
        })
    }

    #[inline]
    fn grid_height(&self, gx: usize, gy: usize) -> f32 {
        self.heights[gy * self.width + gx]
    }

    #[inline]
    fn is_cell_cutout(&self, cx: usize, cy: usize) -> bool {
        self.cutout_mask.as_ref().is_some_and(|mask| {
            cell_is_cutout_in_mask(mask, self.width - 1, self.height - 1, cx, cy)
        })
    }

    #[inline]
    pub(super) fn is_xy_cutout(&self, px: f32, py: f32) -> bool {
        if self.cutout_mask.is_none() {
            return false;
        }
        let max_cx = self.width - 2;
        let max_cy = self.height - 2;
        let gx_f = ((px - self.min_x) * self.inv_cell_dx).clamp(0.0, (self.width - 1) as f32);
        let gy_f = ((py - self.min_y) * self.inv_cell_dy).clamp(0.0, (self.height - 1) as f32);
        let cx = (gx_f.floor() as usize).min(max_cx);
        let cy = (gy_f.floor() as usize).min(max_cy);
        self.is_cell_cutout(cx, cy)
    }

    #[inline]
    fn has_per_layer_surface_flags(&self) -> bool {
        self.splat_layers.is_some() && !self.layer_surface_flags.is_empty()
    }

    /// O(1) lookup of the terrain `SURF_*` flags at world XY `(px, py)`.
    #[inline]
    pub(super) fn surface_flags_at_xy(&self, px: f32, py: f32) -> u32 {
        if let Some(splat) = &self.splat_layers
            && !self.layer_surface_flags.is_empty()
        {
            let u = (px - self.min_x) * self.inv_tile_size;
            let v = (py - self.min_y) * self.inv_tile_size;
            let layer = usize::from(splat.layer_at_uv(u, v));
            if let Some(&flags) = self.layer_surface_flags.get(layer) {
                return flags;
            }
        }
        self.surface_flags
    }

    /// Build the 5 unique XY domain/bevel planes for Triangle A `(v00, v10, v11)`:
    /// the 4 axial quad bounds (`-X`, `+X`, `-Y`, `+Y`) plus the precomputed diagonal plane.
    #[inline]
    fn quad_xy_planes_a(&self, v00: Vec3, v11: Vec3) -> [ClipPlane; 5] {
        let diag_dist = self.diag_a_normal.x * v00.x + self.diag_a_normal.y * v00.y;
        [
            ClipPlane {
                normal: Vec3::NEG_X,
                dist: -v00.x,
                plane_type: 3,
                signbits: 1,
            },
            ClipPlane {
                normal: Vec3::X,
                dist: v11.x,
                plane_type: 0,
                signbits: 0,
            },
            ClipPlane {
                normal: Vec3::NEG_Y,
                dist: -v00.y,
                plane_type: 3,
                signbits: 2,
            },
            ClipPlane {
                normal: Vec3::Y,
                dist: v11.y,
                plane_type: 1,
                signbits: 0,
            },
            ClipPlane {
                normal: self.diag_a_normal,
                dist: diag_dist,
                plane_type: 3,
                signbits: self.diag_a_signbits,
            },
        ]
    }

    /// Outward XY diagonal plane for Triangle B `(v00, v11, v01)` (negation of Triangle A's).
    #[inline]
    fn diag_b_plane(&self, diag_a_dist: f32) -> ClipPlane {
        ClipPlane {
            normal: -self.diag_a_normal,
            dist: -diag_a_dist,
            plane_type: 3,
            signbits: self.diag_b_signbits,
        }
    }

    #[inline]
    pub(super) fn vertex(&self, gx: usize, gy: usize) -> Vec3 {
        Vec3::new(
            self.min_x + (gx as f32) * self.cell_dx,
            self.min_y + (gy as f32) * self.cell_dy,
            self.grid_height(gx, gy),
        )
    }

    /// Visit every non-cutout terrain triangle overlapping `[mins, maxs]` (Z-up world space),
    /// yielding `(vertices, surface_flags)` for decal projection and surface queries.
    pub(super) fn for_each_triangle_in_box(
        &self,
        mins: Vec3,
        maxs: Vec3,
        mut visit: impl FnMut([Vec3; 3], u32),
    ) {
        if maxs.x < self.min_x
            || mins.x > self.max_x
            || maxs.y < self.min_y
            || mins.y > self.max_y
            || maxs.z < self.bottom_z
            || mins.z > self.max_z
        {
            return;
        }
        let max_cx = self.width - 2;
        let max_cy = self.height - 2;
        let cx0 = (((mins.x - self.min_x) * self.inv_cell_dx).floor() as isize)
            .clamp(0, max_cx as isize) as usize;
        let cx1 = (((maxs.x - self.min_x) * self.inv_cell_dx).floor() as isize)
            .clamp(0, max_cx as isize) as usize;
        let cy0 = (((mins.y - self.min_y) * self.inv_cell_dy).floor() as isize)
            .clamp(0, max_cy as isize) as usize;
        let cy1 = (((maxs.y - self.min_y) * self.inv_cell_dy).floor() as isize)
            .clamp(0, max_cy as isize) as usize;
        for cy in cy0..=cy1 {
            for cx in cx0..=cx1 {
                if self.is_cell_cutout(cx, cy) {
                    continue;
                }
                let v00 = self.vertex(cx, cy);
                let v10 = self.vertex(cx + 1, cy);
                let v01 = self.vertex(cx, cy + 1);
                let v11 = self.vertex(cx + 1, cy + 1);
                let tri_min_z = v00.z.min(v10.z).min(v01.z).min(v11.z);
                let tri_max_z = v00.z.max(v10.z).max(v01.z).max(v11.z);
                if tri_max_z < mins.z || tri_min_z > maxs.z {
                    continue;
                }
                let flags = self
                    .surface_flags_at_xy(v00.x + 0.5 * self.cell_dx, v00.y + 0.5 * self.cell_dy);
                // Matches `triangle_height_at` and terrain quadtree `v00 -> v11` split.
                visit([v00, v10, v11], flags);
                visit([v00, v11, v01], flags);
            }
        }
    }

    /// Exact triangulated `(surface_z, tri_min_z)` at world `(px, py)` matching the `v00 -> v11`
    /// quad split, or `None` outside the tile or inside a punched cutout cell.
    fn triangle_height_and_min_at(&self, px: f32, py: f32) -> Option<(f32, f32)> {
        if !(self.min_x..=self.max_x).contains(&px) || !(self.min_y..=self.max_y).contains(&py) {
            return None;
        }
        let max_cx = self.width - 2;
        let max_cy = self.height - 2;
        let gx_f = ((px - self.min_x) * self.inv_cell_dx).clamp(0.0, (self.width - 1) as f32);
        let gy_f = ((py - self.min_y) * self.inv_cell_dy).clamp(0.0, (self.height - 1) as f32);

        let cx = (gx_f.floor() as usize).min(max_cx);
        let cy = (gy_f.floor() as usize).min(max_cy);
        if self.is_cell_cutout(cx, cy) {
            return None;
        }
        let fx = (gx_f - cx as f32).clamp(0.0, 1.0);
        let fy = (gy_f - cy as f32).clamp(0.0, 1.0);

        let row0 = cy * self.width;
        let row1 = row0 + self.width;
        let z00 = self.heights[row0 + cx];
        let z10 = self.heights[row0 + cx + 1];
        let z01 = self.heights[row1 + cx];
        let z11 = self.heights[row1 + cx + 1];

        let (z, tri_min_z) = if fx >= fy {
            // Triangle A: (v00, v10, v11)
            (
                z00 + fx * (z10 - z00) + fy * (z11 - z10),
                z00.min(z10).min(z11),
            )
        } else {
            // Triangle B: (v00, v11, v01)
            (
                z00 + fy * (z01 - z00) + fx * (z11 - z01),
                z00.min(z11).min(z01),
            )
        };
        Some((z, tri_min_z))
    }

    pub(super) fn point_contents(&self, point: Vec3) -> u32 {
        if point.z > self.max_z || point.z < self.bottom_z {
            return 0;
        }
        if let Some((surface_z, tri_min_z)) = self.triangle_height_and_min_at(point.x, point.y)
            && point.z <= surface_z
            && point.z >= tri_min_z - TERRAIN_THICKNESS
        {
            return CONTENTS_SOLID;
        }
        0
    }

    fn overlapping_cell_range(
        &self,
        bounds_mins: Vec3,
        bounds_maxs: Vec3,
    ) -> Option<(usize, usize, usize, usize)> {
        if bounds_maxs.x < self.min_x
            || bounds_mins.x > self.max_x
            || bounds_maxs.y < self.min_y
            || bounds_mins.y > self.max_y
            || bounds_maxs.z < self.bottom_z
            || bounds_mins.z > self.max_z
        {
            return None;
        }
        let max_cx = (self.width - 2) as f32;
        let max_cy = (self.height - 2) as f32;
        let cx0 = ((bounds_mins.x - self.min_x) * self.inv_cell_dx)
            .floor()
            .clamp(0.0, max_cx) as usize;
        let cx1 = ((bounds_maxs.x - self.min_x) * self.inv_cell_dx)
            .floor()
            .clamp(0.0, max_cx) as usize;
        let cy0 = ((bounds_mins.y - self.min_y) * self.inv_cell_dy)
            .floor()
            .clamp(0.0, max_cy) as usize;
        let cy1 = ((bounds_maxs.y - self.min_y) * self.inv_cell_dy)
            .floor()
            .clamp(0.0, max_cy) as usize;
        Some((cx0, cx1, cy0, cy1))
    }

    pub(super) fn trace(&self, tw: &EgwTraceWork, trace: &mut TraceResult) {
        self.trace_internal(tw, trace, 0.0);
    }

    /// Fast LOS terrain trace that aborts DDA traversal immediately once `trace` records
    /// `start_solid`, `all_solid`, or `fraction < early_exit_frac`.
    pub(super) fn trace_early_exit(
        &self,
        tw: &EgwTraceWork,
        trace: &mut TraceResult,
        early_exit_frac: f32,
    ) {
        self.trace_internal(tw, trace, early_exit_frac);
    }

    fn trace_internal(&self, tw: &EgwTraceWork, trace: &mut TraceResult, early_exit_frac: f32) {
        if (CONTENTS_SOLID & tw.brush_mask) == 0 || !tw.start.is_finite() || !tw.end.is_finite() {
            return;
        }
        let Some((cx0, cx1, cy0, cy1)) =
            self.overlapping_cell_range(tw.bounds_mins, tw.bounds_maxs)
        else {
            return;
        };

        let prev_frac = trace.fraction;
        if cx0 == cx1 && cy0 == cy1 {
            self.trace_quad(cx0, cy0, tw, trace, early_exit_frac);
        } else if ((cx1 - cx0) <= 3 && (cy1 - cy0) <= 3)
            || (tw.delta.x == 0.0 && tw.delta.y == 0.0)
            || self.mip_levels.is_empty()
        {
            self.trace_fine_region(cx0, cx1 + 1, cy0, cy1 + 1, tw, trace, early_exit_frac);
        } else {
            let mut chosen_idx = self.mip_levels.len() - 1;
            for (lvl_idx, level) in self.mip_levels.iter().enumerate() {
                let bc0 = cx0 / level.block_quads;
                let bc1 = (cx1 / level.block_quads).min(level.cols - 1);
                let br0 = cy0 / level.block_quads;
                let br1 = (cy1 / level.block_quads).min(level.rows - 1);
                if bc1 - bc0 < 4 && br1 - br0 < 4 {
                    chosen_idx = lvl_idx;
                    break;
                }
            }
            let level = &self.mip_levels[chosen_idx];
            let bc0 = cx0 / level.block_quads;
            let bc1 = (cx1 / level.block_quads).min(level.cols - 1);
            let br0 = cy0 / level.block_quads;
            let br1 = (cy1 / level.block_quads).min(level.rows - 1);
            self.trace_mip_region(
                chosen_idx,
                bc0,
                bc1 + 1,
                br0,
                br1 + 1,
                tw,
                trace,
                early_exit_frac,
            );
        }
        if trace.fraction < prev_frac && self.has_per_layer_surface_flags() {
            let hit_x = tw.start.x + tw.delta.x * trace.fraction;
            let hit_y = tw.start.y + tw.delta.y * trace.fraction;
            trace.surface_flags = self.surface_flags_at_xy(hit_x, hit_y);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn trace_mip_region(
        &self,
        level_idx: usize,
        c0: usize,
        c1: usize,
        r0: usize,
        r1: usize,
        tw: &EgwTraceWork,
        trace: &mut TraceResult,
        early_exit_frac: f32,
    ) {
        let level = &self.mip_levels[level_idx];
        let sub_cols = c1.saturating_sub(c0);
        let sub_rows = r1.saturating_sub(r0);
        if sub_cols == 0 || sub_rows == 0 {
            return;
        }

        let block_quads = level.block_quads;
        let block_quads_f = block_quads as f32;
        let blk_dx = self.cell_dx * block_quads_f;
        let blk_dy = self.cell_dy * block_quads_f;
        let inv_blk_dx = self.inv_cell_dx / block_quads_f;
        let inv_blk_dy = self.inv_cell_dy / block_quads_f;
        let origin_x = self.min_x + (c0 * block_quads) as f32 * self.cell_dx;
        let origin_y = self.min_y + (r0 * block_quads) as f32 * self.cell_dy;

        dda_traverse_2d(
            origin_x,
            origin_y,
            inv_blk_dx,
            inv_blk_dy,
            sub_cols,
            sub_rows,
            tw.start.x,
            tw.start.y,
            tw.end.x,
            tw.end.y,
            tw.half_ext.x,
            tw.half_ext.y,
            trace.fraction,
            |lc, lr| {
                let bc = c0 + lc;
                let br = r0 + lr;
                let block_max_z = level.max_z[br * level.cols + bc];
                if tw.bounds_mins.z > block_max_z {
                    return trace.fraction;
                }
                let bmin_x = self.min_x + (bc * block_quads) as f32 * self.cell_dx;
                let bmax_x = (bmin_x + blk_dx).min(self.max_x);
                let bmin_y = self.min_y + (br * block_quads) as f32 * self.cell_dy;
                let bmax_y = (bmin_y + blk_dy).min(self.max_y);
                let Some(min_z) =
                    ray_min_z_in_xy_box(tw, bmin_x, bmin_y, bmax_x, bmax_y, trace.fraction)
                else {
                    return trace.fraction;
                };
                if min_z > block_max_z {
                    return trace.fraction;
                }

                if level_idx == 0 {
                    let qc0 = bc * block_quads;
                    let qc1 = (qc0 + block_quads).min(self.width - 1);
                    let qr0 = br * block_quads;
                    let qr1 = (qr0 + block_quads).min(self.height - 1);
                    self.trace_fine_region(qc0, qc1, qr0, qr1, tw, trace, early_exit_frac);
                } else {
                    let child = &self.mip_levels[level_idx - 1];
                    let cc0 = bc * HF_MIP_FACTOR;
                    let cc1 = (cc0 + HF_MIP_FACTOR).min(child.cols);
                    let cr0 = br * HF_MIP_FACTOR;
                    let cr1 = (cr0 + HF_MIP_FACTOR).min(child.rows);
                    self.trace_mip_region(
                        level_idx - 1,
                        cc0,
                        cc1,
                        cr0,
                        cr1,
                        tw,
                        trace,
                        early_exit_frac,
                    );
                }

                if trace.fraction == 0.0
                    || (early_exit_frac > 0.0
                        && (trace.all_solid
                            || trace.start_solid
                            || trace.fraction < early_exit_frac))
                {
                    -1.0
                } else {
                    trace.fraction
                }
            },
        );
    }

    /// Test both triangles of fine quad `(cx, cy)` against `tw`, evaluating the 4 shared axial XY
    /// quad planes once per quad and returning `-1.0` on early abort or the updated `trace.fraction`.
    #[inline]
    fn trace_quad(
        &self,
        cx: usize,
        cy: usize,
        tw: &EgwTraceWork,
        trace: &mut TraceResult,
        early_exit_frac: f32,
    ) -> f32 {
        if self.is_cell_cutout(cx, cy) {
            return trace.fraction;
        }
        let row0 = cy * self.width;
        let row1 = row0 + self.width;
        let z00 = self.heights[row0 + cx];
        let z10 = self.heights[row0 + cx + 1];
        let z01 = self.heights[row1 + cx];
        let z11 = self.heights[row1 + cx + 1];

        let quad_max_z = z00.max(z10).max(z01).max(z11);
        let quad_min_z = z00.min(z10).min(z01).min(z11);
        // `SURFACE_CLIP_EPSILON` pulls hits back along the triangle top normal by up to
        // `SURFACE_CLIP_EPSILON / n_top.z`, which can exceed `quad_max_z` on steeper quads
        // sharing a vertex with an already-hit neighbor.
        let clip_z_pad = SURFACE_CLIP_EPSILON
            * (1.0 + (quad_max_z - quad_min_z) * (self.inv_cell_dx + self.inv_cell_dy));
        if tw.bounds_mins.z > quad_max_z + clip_z_pad
            || tw.bounds_maxs.z < quad_min_z - TERRAIN_THICKNESS
        {
            return trace.fraction;
        }

        let x0 = self.min_x + (cx as f32) * self.cell_dx;
        let x1 = self.min_x + ((cx + 1) as f32) * self.cell_dx;
        let y0 = self.min_y + (cy as f32) * self.cell_dy;
        let y1 = self.min_y + ((cy + 1) as f32) * self.cell_dy;

        // For sloped rays, cull fine quads whose max Z lies strictly below the ray segment
        // while passing over `[x0, x1] x [y0, y1]`.
        if tw.delta.z.abs() > 1e-3 {
            let Some(local_min_z) = ray_min_z_in_xy_box(tw, x0, y0, x1, y1, trace.fraction) else {
                return trace.fraction;
            };
            if local_min_z > quad_max_z + clip_z_pad {
                return trace.fraction;
            }
        }

        let v00 = Vec3::new(x0, y0, z00);
        let v11 = Vec3::new(x1, y1, z11);
        let mut xy_planes = self.quad_xy_planes_a(v00, v11);

        // Evaluate the 4 shared axial XY planes once per quad; if any strictly rejects the sweep,
        // neither Triangle A nor Triangle B can intersect.
        let mut xy_dists = [(0.0_f32, 0.0_f32); 5];
        for (slot, edge_plane) in xy_dists[..4].iter_mut().zip(xy_planes[..4].iter()) {
            let (e_dist, e_start, e_end) = tw.clip_plane(edge_plane);
            let d1 = e_start.dot(edge_plane.normal) - e_dist;
            let d2 = e_end.dot(edge_plane.normal) - e_dist;
            if d1 > 0.0 && (d2 > 0.0 || d2 >= d1) {
                return trace.fraction;
            }
            *slot = (d1, d2);
        }

        // Diagonal plane for Triangle A `(v00, v10, v11)`.
        let diag_a = xy_planes[4];
        let (da_dist, da_start, da_end) = tw.clip_plane(&diag_a);
        let d1_da = da_start.dot(diag_a.normal) - da_dist;
        let d2_da = da_end.dot(diag_a.normal) - da_dist;
        if !(d1_da > 0.0 && (d2_da > 0.0 || d2_da >= d1_da)) {
            xy_dists[4] = (d1_da, d2_da);
            let v10 = Vec3::new(x1, y0, z10);
            let tri_a_bottom_z = z00.min(z10).min(z11) - TERRAIN_THICKNESS;
            trace_through_heightfield_triangle(
                v00,
                v10,
                v11,
                tri_a_bottom_z,
                self.surface_flags,
                &xy_planes,
                &xy_dists,
                tw,
                trace,
            );
            if trace.fraction == 0.0
                || (early_exit_frac > 0.0
                    && (trace.all_solid
                        || trace.start_solid
                        || trace.fraction < early_exit_frac))
            {
                return -1.0;
            }
        }

        // Diagonal plane for Triangle B `(v00, v11, v01)`. For point rays, reuse `(-d1_da, -d2_da)`.
        let diag_b = self.diag_b_plane(diag_a.dist);
        let (d1_db, d2_db) = if tw.is_point {
            (-d1_da, -d2_da)
        } else {
            let (db_dist, db_start, db_end) = tw.clip_plane(&diag_b);
            (
                db_start.dot(diag_b.normal) - db_dist,
                db_end.dot(diag_b.normal) - db_dist,
            )
        };
        if !(d1_db > 0.0 && (d2_db > 0.0 || d2_db >= d1_db)) {
            xy_planes[4] = diag_b;
            xy_dists[4] = (d1_db, d2_db);
            let v01 = Vec3::new(x0, y1, z01);
            let tri_b_bottom_z = z00.min(z11).min(z01) - TERRAIN_THICKNESS;
            trace_through_heightfield_triangle(
                v00,
                v11,
                v01,
                tri_b_bottom_z,
                self.surface_flags,
                &xy_planes,
                &xy_dists,
                tw,
                trace,
            );
            if trace.fraction == 0.0
                || (early_exit_frac > 0.0
                    && (trace.all_solid
                        || trace.start_solid
                        || trace.fraction < early_exit_frac))
            {
                return -1.0;
            }
        }

        trace.fraction
    }

    #[allow(clippy::too_many_arguments)]
    fn trace_fine_region(
        &self,
        qc0: usize,
        qc1: usize,
        qr0: usize,
        qr1: usize,
        tw: &EgwTraceWork,
        trace: &mut TraceResult,
        early_exit_frac: f32,
    ) {
        let sub_cols = qc1.saturating_sub(qc0);
        let sub_rows = qr1.saturating_sub(qr0);
        if sub_cols == 0 || sub_rows == 0 {
            return;
        }
        if tw.delta.x.abs() <= 1e-12 && tw.delta.y.abs() <= 1e-12 {
            for cy in qr0..qr1 {
                for cx in qc0..qc1 {
                    if self.trace_quad(cx, cy, tw, trace, early_exit_frac) < 0.0 {
                        return;
                    }
                }
            }
            return;
        }

        let origin_x = self.min_x + (qc0 as f32) * self.cell_dx;
        let origin_y = self.min_y + (qr0 as f32) * self.cell_dy;

        dda_traverse_2d(
            origin_x,
            origin_y,
            self.inv_cell_dx,
            self.inv_cell_dy,
            sub_cols,
            sub_rows,
            tw.start.x,
            tw.start.y,
            tw.end.x,
            tw.end.y,
            tw.half_ext.x,
            tw.half_ext.y,
            trace.fraction,
            |lc, lr| self.trace_quad(qc0 + lc, qr0 + lr, tw, trace, early_exit_frac),
        );
    }

    pub(super) fn position_test(&self, tw: &EgwTraceWork, trace: &mut TraceResult) {
        if (CONTENTS_SOLID & tw.brush_mask) == 0 {
            return;
        }
        let Some((cx0, cx1, cy0, cy1)) =
            self.overlapping_cell_range(tw.bounds_mins, tw.bounds_maxs)
        else {
            return;
        };

        for cy in cy0..=cy1 {
            let row0 = cy * self.width;
            let row1 = row0 + self.width;
            let y0 = self.min_y + (cy as f32) * self.cell_dy;
            let y1 = self.min_y + ((cy + 1) as f32) * self.cell_dy;
            for cx in cx0..=cx1 {
                if self.is_cell_cutout(cx, cy) {
                    continue;
                }
                let z00 = self.heights[row0 + cx];
                let z10 = self.heights[row0 + cx + 1];
                let z01 = self.heights[row1 + cx];
                let z11 = self.heights[row1 + cx + 1];

                let quad_max_z = z00.max(z10).max(z01).max(z11);
                let quad_min_z = z00.min(z10).min(z01).min(z11);
                if tw.bounds_mins.z > quad_max_z
                    || tw.bounds_maxs.z < quad_min_z - TERRAIN_THICKNESS
                {
                    continue;
                }

                let x0 = self.min_x + (cx as f32) * self.cell_dx;
                let x1 = self.min_x + ((cx + 1) as f32) * self.cell_dx;
                let v00 = Vec3::new(x0, y0, z00);
                let v11 = Vec3::new(x1, y1, z11);
                let xy_planes = self.quad_xy_planes_a(v00, v11);
                let mut axial_outside = false;
                for edge_plane in &xy_planes[..4] {
                    let (e_dist, e_start, _) = tw.clip_plane(edge_plane);
                    if e_start.dot(edge_plane.normal) - e_dist > 0.0 {
                        axial_outside = true;
                        break;
                    }
                }
                if axial_outside {
                    continue;
                }

                let v10 = Vec3::new(x1, y0, z10);
                let tri_a_bottom_z = z00.min(z10).min(z11) - TERRAIN_THICKNESS;
                position_test_heightfield_triangle(
                    v00,
                    v10,
                    v11,
                    tri_a_bottom_z,
                    &xy_planes[4],
                    tw,
                    trace,
                );
                if trace.all_solid {
                    return;
                }
                let v01 = Vec3::new(x0, y1, z01);
                let tri_b_bottom_z = z00.min(z11).min(z01) - TERRAIN_THICKNESS;
                let diag_b = self.diag_b_plane(xy_planes[4].dist);
                position_test_heightfield_triangle(
                    v00,
                    v11,
                    v01,
                    tri_b_bottom_z,
                    &diag_b,
                    tw,
                    trace,
                );
                if trace.all_solid {
                    return;
                }
            }
        }
    }
}
