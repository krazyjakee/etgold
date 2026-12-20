//! Seamless `.egw` terrain vertex normals across tile borders (#85).
//!
//! [`EgwHeightfieldTileData::sample_normal_at_uv`] only sees its own tile, so on a tile's border
//! row it falls back to a one-sided difference while the neighbouring tile does the same from the
//! other side: the two tiles' shared vertices get different normals and the lighting shows a hard
//! line along every tile boundary at grazing angles. [`world_terrain_normal`] takes the central
//! difference through the neighbouring tile's samples instead (falling back to the one-sided
//! difference only at the world's outer edge or next to a missing tile), so both tiles compute the
//! same normal for the same world point. All maths stays in id Tech 3 Z-up.

use std::sync::Arc;

use bevy::prelude::*;
use etgold_bsp::{EgwHeightfieldTile, EgwHeightfieldTileData};

/// Slack (Quake units) when deciding whether a world point lies on a neighbouring tile, so points
/// exactly on a shared border always find a tile despite `f32` rounding.
const TILE_EDGE_SLACK: f32 = 0.5;

/// Maximum cells per axis for [`WorldTileGrid`]; degenerate manifests exceeding this fall back to
/// linear tile scanning rather than allocating huge index arrays.
const MAX_TILE_GRID_SIDE: usize = 256;

#[inline]
fn sample_tile_height_checked(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    x: f32,
    y: f32,
) -> Option<f32> {
    let size = tile.tile_size;
    if !size.is_finite() || size <= 0.0 {
        return None;
    }
    let u = (x - tile.origin_xy[0]) / size;
    let v = (y - tile.origin_xy[1]) / size;
    let slack = TILE_EDGE_SLACK / size;
    let inside = (-slack..=1.0 + slack).contains(&u) && (-slack..=1.0 + slack).contains(&v);
    inside.then(|| data.sample_height_at_uv(u, v))
}

/// Lightweight 2D spatial lookup grid over a world's decoded heightfield tiles so
/// [`Self::sample_height`] resolves in O(1) instead of scanning every tile linearly.
#[derive(Debug, Clone, Default)]
pub struct WorldTileGrid {
    origin_x: f32,
    origin_y: f32,
    cell_size: f32,
    cols: usize,
    rows: usize,
    /// Compressed sparse row `(start, end)` slice bounds into [`Self::cell_tiles`] per cell.
    cell_ranges: Vec<(u32, u32)>,
    /// Tile indices sorted ascending within each cell (matching linear scan precedence).
    cell_tiles: Vec<usize>,
}

impl WorldTileGrid {
    /// Builds a 2D spatial index over `world_tiles` (falling back gracefully to linear scan for
    /// empty or degenerate non-finite tile layouts).
    #[must_use]
    pub fn build(world_tiles: &[(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)]) -> Self {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut min_size = f32::INFINITY;
        let mut valid_count = 0usize;

        for (tile, _) in world_tiles {
            let size = tile.tile_size;
            let [ox, oy] = tile.origin_xy;
            if !size.is_finite() || size <= 0.0 || !ox.is_finite() || !oy.is_finite() {
                continue;
            }
            min_x = min_x.min(ox - TILE_EDGE_SLACK);
            min_y = min_y.min(oy - TILE_EDGE_SLACK);
            max_x = max_x.max(ox + size + TILE_EDGE_SLACK);
            max_y = max_y.max(oy + size + TILE_EDGE_SLACK);
            min_size = min_size.min(size);
            valid_count += 1;
        }
        if valid_count == 0 || !min_size.is_finite() || min_size <= 0.0 {
            return Self::default();
        }

        let cell_size = min_size;
        let cols_f = ((max_x - min_x) / cell_size).ceil();
        let rows_f = ((max_y - min_y) / cell_size).ceil();
        if !cols_f.is_finite()
            || !rows_f.is_finite()
            || cols_f < 1.0
            || rows_f < 1.0
            || cols_f > MAX_TILE_GRID_SIDE as f32
            || rows_f > MAX_TILE_GRID_SIDE as f32
        {
            return Self::default();
        }
        let cols = cols_f as usize;
        let rows = rows_f as usize;
        let total_cells = cols * rows;
        let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); total_cells];

        for (idx, (tile, _)) in world_tiles.iter().enumerate() {
            let size = tile.tile_size;
            let [ox, oy] = tile.origin_xy;
            if !size.is_finite() || size <= 0.0 || !ox.is_finite() || !oy.is_finite() {
                continue;
            }
            let cx0 = (((ox - TILE_EDGE_SLACK - min_x) / cell_size).floor() as isize)
                .clamp(0, (cols - 1) as isize) as usize;
            let cx1 = (((ox + size + TILE_EDGE_SLACK - min_x) / cell_size).floor() as isize)
                .clamp(0, (cols - 1) as isize) as usize;
            let cy0 = (((oy - TILE_EDGE_SLACK - min_y) / cell_size).floor() as isize)
                .clamp(0, (rows - 1) as isize) as usize;
            let cy1 = (((oy + size + TILE_EDGE_SLACK - min_y) / cell_size).floor() as isize)
                .clamp(0, (rows - 1) as isize) as usize;
            for cy in cy0..=cy1 {
                let row = cy * cols;
                for cx in cx0..=cx1 {
                    buckets[row + cx].push(idx);
                }
            }
        }

        let total_entries: usize = buckets.iter().map(Vec::len).sum();
        let mut cell_ranges = Vec::with_capacity(total_cells);
        let mut cell_tiles = Vec::with_capacity(total_entries);
        for bucket in buckets {
            let start = cell_tiles.len() as u32;
            cell_tiles.extend(bucket);
            let end = cell_tiles.len() as u32;
            cell_ranges.push((start, end));
        }

        Self {
            origin_x: min_x,
            origin_y: min_y,
            cell_size,
            cols,
            rows,
            cell_ranges,
            cell_tiles,
        }
    }

    /// Returns the tile indices stored for the cell containing `(x, y)`, or `None` if the grid is
    /// empty/fallback (`Some(&[])` when `(x, y)` is outside the indexed world bounds).
    #[inline]
    fn cell_candidates(&self, x: f32, y: f32) -> Option<&[usize]> {
        if self.cols == 0 || self.rows == 0 {
            return None;
        }
        let cx = ((x - self.origin_x) / self.cell_size).floor() as isize;
        let cy = ((y - self.origin_y) / self.cell_size).floor() as isize;
        if cx < 0 || cy < 0 || (cx as usize) >= self.cols || (cy as usize) >= self.rows {
            return Some(&[]);
        }
        let (start, end) = self.cell_ranges[(cy as usize) * self.cols + (cx as usize)];
        Some(&self.cell_tiles[start as usize..end as usize])
    }

    /// Samples the world height at `(x, y)` testing `hint_tile` first, then performing an O(1)
    /// cell lookup instead of scanning all tiles linearly.
    #[must_use]
    pub fn sample_height(
        &self,
        world_tiles: &[(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)],
        x: f32,
        y: f32,
        hint_tile: Option<usize>,
    ) -> Option<f32> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        if let Some(hint) = hint_tile
            && let Some((tile, data)) = world_tiles.get(hint)
            && let Some(h) = sample_tile_height_checked(tile, data, x, y)
        {
            return Some(h);
        }
        if let Some(candidates) = self.cell_candidates(x, y) {
            for &idx in candidates {
                if Some(idx) == hint_tile {
                    continue;
                }
                if let Some((tile, data)) = world_tiles.get(idx)
                    && let Some(h) = sample_tile_height_checked(tile, data, x, y)
                {
                    return Some(h);
                }
            }
            return None;
        }
        sample_world_height(world_tiles, x, y)
    }

    /// Returns the tile index and height at `(x, y)` testing `hint_tile` first, then O(1) lookup.
    #[must_use]
    pub fn sample_height_with_tile(
        &self,
        world_tiles: &[(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)],
        x: f32,
        y: f32,
        hint_tile: Option<usize>,
    ) -> Option<(usize, f32)> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        if let Some(hint) = hint_tile
            && let Some((tile, data)) = world_tiles.get(hint)
            && let Some(h) = sample_tile_height_checked(tile, data, x, y)
        {
            return Some((hint, h));
        }
        if let Some(candidates) = self.cell_candidates(x, y) {
            for &idx in candidates {
                if Some(idx) == hint_tile {
                    continue;
                }
                if let Some((tile, data)) = world_tiles.get(idx)
                    && let Some(h) = sample_tile_height_checked(tile, data, x, y)
                {
                    return Some((idx, h));
                }
            }
            return None;
        }
        for (idx, (tile, data)) in world_tiles.iter().enumerate() {
            if let Some(h) = sample_tile_height_checked(tile, data, x, y) {
                return Some((idx, h));
            }
        }
        None
    }

    /// Returns the first tile index whose strict `[0, 1]^2` UV footprint contains `(x, y)`.
    #[must_use]
    pub fn find_tile_at(
        &self,
        world_tiles: &[(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)],
        x: f32,
        y: f32,
        hint_tile: Option<usize>,
    ) -> Option<usize> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let contains = |(tile, _): &(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)| {
            let size = tile.tile_size;
            if !size.is_finite() || size <= 0.0 {
                return false;
            }
            let u = (x - tile.origin_xy[0]) / size;
            let v = (y - tile.origin_xy[1]) / size;
            (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v)
        };
        if let Some(hint) = hint_tile
            && world_tiles.get(hint).is_some_and(contains)
        {
            return Some(hint);
        }
        if let Some(candidates) = self.cell_candidates(x, y) {
            for &idx in candidates {
                if Some(idx) == hint_tile {
                    continue;
                }
                if world_tiles.get(idx).is_some_and(contains) {
                    return Some(idx);
                }
            }
            return None;
        }
        world_tiles.iter().position(contains)
    }
}

/// World-space terrain height at `(x, y)` from the first tile in `world_tiles` whose footprint
/// contains the point (within [`TILE_EDGE_SLACK`]); `None` outside every tile.
#[must_use]
pub fn sample_world_height(
    world_tiles: &[(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)],
    x: f32,
    y: f32,
) -> Option<f32> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    world_tiles
        .iter()
        .find_map(|(tile, data)| sample_tile_height_checked(tile, data, x, y))
}

/// Upward unit Z-up surface normal of `tile` at tile UV `(u, v)` from central height differences
/// one sample apart, reading across tile borders through `world_tiles` (every decoded tile of the
/// world, `tile` included or not). Without `world_tiles` (or at the world's outer edge) it matches
/// [`EgwHeightfieldTileData::sample_normal_at_uv`].
#[must_use]
pub fn world_terrain_normal(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    u: f32,
    v: f32,
    world_tiles: &[(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)],
) -> Vec3 {
    let size = tile.tile_size;
    if data.width < 2 || data.height < 2 || !size.is_finite() || size <= 0.0 {
        return Vec3::Z;
    }
    let u = if u.is_finite() {
        u.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let v = if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let du = 1.0 / (data.width - 1) as f32;
    let dv = 1.0 / (data.height - 1) as f32;

    // Height one sample step away along tile UV: inside the tile from its own samples, past the
    // border from the neighbouring tile, else clamped to the border (one-sided difference).
    // Returns `(height, signed offset actually covered in UV)`.
    let sample = |su: f32, sv: f32, offset: f32| -> (f32, f32) {
        if (0.0..=1.0).contains(&su) && (0.0..=1.0).contains(&sv) {
            return (data.sample_height_at_uv(su, sv), offset);
        }
        let wx = tile.origin_xy[0] + su * size;
        let wy = tile.origin_xy[1] + sv * size;
        match sample_world_height(world_tiles, wx, wy) {
            Some(h) if h.is_finite() => (h, offset),
            _ => (
                data.sample_height_at_uv(su.clamp(0.0, 1.0), sv.clamp(0.0, 1.0)),
                0.0,
            ),
        }
    };

    let (h_xl, o_xl) = sample(u - du, v, -du);
    let (h_xh, o_xh) = sample(u + du, v, du);
    let (h_yl, o_yl) = sample(u, v - dv, -dv);
    let (h_yh, o_yh) = sample(u, v + dv, dv);
    let h_c = data.sample_height_at_uv(u, v);
    // A clamped side contributes the centre height at zero offset.
    let (h_xl, h_xh) = (
        if o_xl == 0.0 { h_c } else { h_xl },
        if o_xh == 0.0 { h_c } else { h_xh },
    );
    let (h_yl, h_yh) = (
        if o_yl == 0.0 { h_c } else { h_yl },
        if o_yh == 0.0 { h_c } else { h_yh },
    );
    let span_x = (o_xh - o_xl) * size;
    let span_y = (o_yh - o_yl) * size;
    let dh_dx = if span_x > 0.0 {
        (h_xh - h_xl) / span_x
    } else {
        0.0
    };
    let dh_dy = if span_y > 0.0 {
        (h_yh - h_yl) / span_y
    } else {
        0.0
    };
    let n = Vec3::new(-dh_dx, -dh_dy, 1.0).normalize_or_zero();
    if n == Vec3::ZERO || !n.is_finite() {
        Vec3::Z
    } else {
        n
    }
}

/// Fast grid-texel variant of [`world_terrain_normal`] for [`super::terrain_quadtree`]: uses
/// direct `data.grid_height(ix ± 1, iy ± 1)` lookups on all interior texels (`1..w-1, 1..h-1`)
/// and O(1) [`WorldTileGrid::sample_height`] across neighbour tiles on border texels.
#[must_use]
pub fn world_terrain_normal_at_grid(
    tile: &EgwHeightfieldTile,
    data: &EgwHeightfieldTileData,
    ix: usize,
    iy: usize,
    grid: &WorldTileGrid,
    world_tiles: &[(EgwHeightfieldTile, Arc<EgwHeightfieldTileData>)],
) -> Vec3 {
    let w = data.width as usize;
    let h = data.height as usize;
    let size = tile.tile_size;
    if w < 2 || h < 2 || !size.is_finite() || size <= 0.0 || ix >= w || iy >= h {
        return Vec3::Z;
    }
    let du = 1.0 / (w - 1) as f32;
    let dv = 1.0 / (h - 1) as f32;

    if ix > 0 && ix + 1 < w && iy > 0 && iy + 1 < h {
        let h_xl = data.grid_height(ix - 1, iy);
        let h_xh = data.grid_height(ix + 1, iy);
        let h_yl = data.grid_height(ix, iy - 1);
        let h_yh = data.grid_height(ix, iy + 1);
        let dh_dx = (h_xh - h_xl) / (2.0 * du * size);
        let dh_dy = (h_yh - h_yl) / (2.0 * dv * size);
        let n = Vec3::new(-dh_dx, -dh_dy, 1.0).normalize_or_zero();
        return if n == Vec3::ZERO || !n.is_finite() {
            Vec3::Z
        } else {
            n
        };
    }

    let u = ix as f32 * du;
    let v = iy as f32 * dv;
    let h_c = data.grid_height(ix, iy);
    let sample_border = |su: f32, sv: f32, offset: f32| -> (f32, f32) {
        let wx = tile.origin_xy[0] + su * size;
        let wy = tile.origin_xy[1] + sv * size;
        match grid.sample_height(world_tiles, wx, wy, None) {
            Some(z) if z.is_finite() => (z, offset),
            _ => (h_c, 0.0),
        }
    };

    let (h_xl, o_xl) = if ix > 0 {
        (data.grid_height(ix - 1, iy), -du)
    } else {
        sample_border(u - du, v, -du)
    };
    let (h_xh, o_xh) = if ix + 1 < w {
        (data.grid_height(ix + 1, iy), du)
    } else {
        sample_border(u + du, v, du)
    };
    let (h_yl, o_yl) = if iy > 0 {
        (data.grid_height(ix, iy - 1), -dv)
    } else {
        sample_border(u, v - dv, -dv)
    };
    let (h_yh, o_yh) = if iy + 1 < h {
        (data.grid_height(ix, iy + 1), dv)
    } else {
        sample_border(u, v + dv, dv)
    };

    let span_x = (o_xh - o_xl) * size;
    let span_y = (o_yh - o_yl) * size;
    let dh_dx = if span_x > 0.0 {
        (h_xh - h_xl) / span_x
    } else {
        0.0
    };
    let dh_dy = if span_y > 0.0 {
        (h_yh - h_yl) / span_y
    } else {
        0.0
    };
    let n = Vec3::new(-dh_dx, -dh_dy, 1.0).normalize_or_zero();
    if n == Vec3::ZERO || !n.is_finite() {
        Vec3::Z
    } else {
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile_with(
        origin: [f32; 2],
        size: f32,
        res: u32,
        f: impl Fn(f32, f32) -> f32,
    ) -> (EgwHeightfieldTile, Arc<EgwHeightfieldTileData>) {
        let (min_z, max_z) = (-512.0, 4096.0);
        let samples = (0..res * res)
            .map(|i| {
                let x = origin[0] + (i % res) as f32 / (res - 1) as f32 * size;
                let y = origin[1] + (i / res) as f32 / (res - 1) as f32 * size;
                let z = f(x, y).clamp(min_z, max_z);
                ((z - min_z) / (max_z - min_z) * f32::from(u16::MAX)).round() as u16
            })
            .collect();
        (
            EgwHeightfieldTile {
                origin_xy: origin,
                tile_size: size,
                resolution: res,
                min_z,
                max_z,
                height_path: String::new(),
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
    fn border_normals_match_across_neighbouring_tiles() {
        let hill = |x: f32, y: f32| 800.0 + 600.0 * (x / 900.0).sin() * (y / 1300.0).cos();
        let world = vec![
            tile_with([0.0, 0.0], 4096.0, 65, hill),
            tile_with([4096.0, 0.0], 4096.0, 65, hill),
            tile_with([0.0, 4096.0], 4096.0, 65, hill),
        ];
        for k in 0..=64 {
            let t = k as f32 / 64.0;
            // Shared X border: right edge of tile 0 == left edge of tile 1.
            let a = world_terrain_normal(&world[0].0, &world[0].1, 1.0, t, &world);
            let b = world_terrain_normal(&world[1].0, &world[1].1, 0.0, t, &world);
            assert!(a.distance(b) < 1e-3, "x border {t}: {a} vs {b}");
            // Shared Y border: top edge of tile 0 == bottom edge of tile 2.
            let a = world_terrain_normal(&world[0].0, &world[0].1, t, 1.0, &world);
            let c = world_terrain_normal(&world[2].0, &world[2].1, t, 0.0, &world);
            assert!(a.distance(c) < 1e-3, "y border {t}: {a} vs {c}");
        }
        // Interior and outer-edge normals match the single-tile sampler.
        let (tile, data) = &world[0];
        for (u, v) in [(0.5, 0.5), (0.0, 0.3), (0.25, 0.0)] {
            let own = data.sample_normal_at_uv(u, v, tile.tile_size);
            let wide = world_terrain_normal(tile, data, u, v, &world);
            assert!(own.distance(wide) < 1e-4, "({u},{v}): {own} vs {wide}");
            assert!(world_terrain_normal(tile, data, u, v, &[]).distance(own) < 1e-4);
        }
        // Garbage never panics or yields non-finite normals.
        let n = world_terrain_normal(tile, data, f32::NAN, f32::INFINITY, &world);
        assert!(n.is_finite() && n.z > 0.0);
        assert_eq!(sample_world_height(&world, f32::NAN, 0.0), None);
        assert_eq!(sample_world_height(&world, -9000.0, 0.0), None);
    }
}
