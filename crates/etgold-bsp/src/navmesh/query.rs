use glam::Vec3;

use super::types::{EgwNavMesh, NavLink, NavPoly, NavPolyRef, NavTile};

impl EgwNavMesh {
    /// Total number of walkable polygons across all tiles.
    #[must_use]
    pub fn total_polys(&self) -> usize {
        self.tiles.iter().map(|t| t.polys.len()).sum()
    }

    /// Total number of directed neighbour portal links across all tiles.
    #[must_use]
    pub fn total_links(&self) -> usize {
        self.tiles.iter().map(|t| t.links.len()).sum()
    }

    /// Look up a tile and polygon by [`NavPolyRef`].
    #[inline]
    #[must_use]
    pub fn get_poly(&self, poly_ref: NavPolyRef) -> Option<(&NavTile, &NavPoly)> {
        let tile = self.tiles.get(usize::from(poly_ref.tile_idx))?;
        let poly = tile.polys.get(usize::from(poly_ref.poly_idx))?;
        Some((tile, poly))
    }

    /// Return all outgoing neighbour portal links for `poly_ref` (empty if invalid).
    #[inline]
    #[must_use]
    pub fn poly_links(&self, poly_ref: NavPolyRef) -> &[NavLink] {
        self.tiles
            .get(usize::from(poly_ref.tile_idx))
            .map_or(&[], |tile| tile.poly_links(usize::from(poly_ref.poly_idx)))
    }

    /// Look up the tile covering world-space XY coordinate `(x, y)`.
    #[must_use]
    pub fn tile_at_xy(&self, x: f32, y: f32) -> Option<(usize, &NavTile)> {
        if !x.is_finite()
            || !y.is_finite()
            || !self.tile_size.is_finite()
            || self.tile_size <= 0.0
            || self.grid_dims[0] == 0
            || self.grid_dims[1] == 0
        {
            return None;
        }
        let fx = ((x - self.origin_xy[0]) / self.tile_size).floor();
        let fy = ((y - self.origin_xy[1]) / self.tile_size).floor();
        if !fx.is_finite() || !fy.is_finite() || fx < 0.0 || fy < 0.0 {
            return None;
        }
        let cols = usize::from(self.grid_dims[0]);
        let rows = usize::from(self.grid_dims[1]);
        let tx = fx as usize;
        let ty = fy as usize;
        if tx >= cols || ty >= rows {
            return None;
        }
        let tx_u16 = tx as u16;
        let ty_u16 = ty as u16;

        // O(1) fast path when tiles are stored densely in row-major `(ty, tx)` order.
        if let Some(direct_idx) = ty.checked_mul(cols).and_then(|r| r.checked_add(tx))
            && let Some(tile) = self.tiles.get(direct_idx)
            && tile.tx == tx_u16
            && tile.ty == ty_u16
        {
            return Some((direct_idx, tile));
        }

        self.tiles
            .iter()
            .enumerate()
            .find(|(_, tile)| tile.tx == tx_u16 && tile.ty == ty_u16)
    }

    /// Find the nearest walkable polygon within Euclidean distance `max_dist` of `pos`.
    ///
    /// Returns `Some((poly_ref, closest_point_on_poly, distance))`.
    #[must_use]
    pub fn find_nearest_poly(&self, pos: Vec3, max_dist: f32) -> Option<(NavPolyRef, Vec3, f32)> {
        self.find_nearest_poly_filtered(pos, max_dist, 0, 0.0)
    }

    /// Find the nearest polygon within Euclidean distance `max_dist` of `pos` matching
    /// `required_area_mask` (all set bits must be present on `poly.area_flags`) and
    /// `poly.clearance_radius >= min_clearance`.
    ///
    /// Returns `Some((poly_ref, closest_point_on_poly, distance))`.
    #[must_use]
    pub fn find_nearest_poly_filtered(
        &self,
        pos: Vec3,
        max_dist: f32,
        required_area_mask: u32,
        min_clearance: f32,
    ) -> Option<(NavPolyRef, Vec3, f32)> {
        if !pos.is_finite() || !max_dist.is_finite() || max_dist < 0.0 || !min_clearance.is_finite()
        {
            return None;
        }

        let mut best_dist_sq = max_dist * max_dist;
        let mut best: Option<(NavPolyRef, Vec3)> = None;

        match self.tile_window_for_xy(
            pos.x - max_dist,
            pos.x + max_dist,
            pos.y - max_dist,
            pos.y + max_dist,
        ) {
            NavTileWindow::Empty => return None,
            NavTileWindow::Grid {
                cols,
                tx_lo,
                tx_hi,
                ty_lo,
                ty_hi,
            } => {
                let mut dense_ok = true;
                'grid: for ty in ty_lo..=ty_hi {
                    for tx in tx_lo..=tx_hi {
                        let direct_idx = ty * cols + tx;
                        let Some(tile) = self.tiles.get(direct_idx) else {
                            dense_ok = false;
                            break 'grid;
                        };
                        if usize::from(tile.tx) != tx || usize::from(tile.ty) != ty {
                            dense_ok = false;
                            break 'grid;
                        }
                        scan_nearest_in_tile(
                            direct_idx,
                            tile,
                            pos,
                            required_area_mask,
                            min_clearance,
                            &mut best_dist_sq,
                            &mut best,
                        );
                    }
                }
                if dense_ok {
                    return best
                        .map(|(poly_ref, closest)| (poly_ref, closest, best_dist_sq.sqrt()));
                }
                best = None;
                best_dist_sq = max_dist * max_dist;
            }
            NavTileWindow::Linear => {}
        }

        for (tile_idx, tile) in self.tiles.iter().enumerate() {
            scan_nearest_in_tile(
                tile_idx,
                tile,
                pos,
                required_area_mask,
                min_clearance,
                &mut best_dist_sq,
                &mut best,
            );
        }

        best.map(|(poly_ref, closest)| (poly_ref, closest, best_dist_sq.sqrt()))
    }

    /// Clears `out` and fills it with every polygon whose AABB overlaps `[bmins, bmaxs]`
    /// (normalizing inverted min/max corners).
    ///
    /// Return the candidate tile-grid window covering the XY rectangle `[min_x..=max_x] ×
    /// [min_y..=max_y]`, or [`NavTileWindow::Linear`] when tiles are sparse/non-grid-aligned.
    #[must_use]
    pub fn tile_window_for_xy(
        &self,
        min_x: f32,
        max_x: f32,
        min_y: f32,
        max_y: f32,
    ) -> NavTileWindow {
        let cols = usize::from(self.grid_dims[0]);
        let rows = usize::from(self.grid_dims[1]);
        if cols > 0
            && rows > 0
            && cols.checked_mul(rows) == Some(self.tiles.len())
            && self.tile_size.is_finite()
            && self.tile_size > 0.0
            && self.origin_xy[0].is_finite()
            && self.origin_xy[1].is_finite()
        {
            match (
                grid_tile_span_1d(min_x, max_x, self.origin_xy[0], self.tile_size, cols),
                grid_tile_span_1d(min_y, max_y, self.origin_xy[1], self.tile_size, rows),
            ) {
                (TileSpan::Empty, _) | (_, TileSpan::Empty) => return NavTileWindow::Empty,
                (TileSpan::Range(tx_lo, tx_hi), TileSpan::Range(ty_lo, ty_hi)) => {
                    return NavTileWindow::Grid {
                        cols,
                        tx_lo,
                        tx_hi,
                        ty_lo,
                        ty_hi,
                    };
                }
                (TileSpan::Fallback, _) | (_, TileSpan::Fallback) => {}
            }
        }
        NavTileWindow::Linear
    }

    /// Collect every polygon whose AABB overlaps `[bmins, bmaxs]` (normalizing inverted min/max
    /// corners) into `out` (cleared first).
    ///
    /// Uses the tile grid (`origin_xy`, `tile_size`, `grid_dims`) for `O(overlapping_tiles)`
    /// lookup when tiles are stored densely in row-major `(ty, tx)` order, falling back to a
    /// linear scan over [`Self::tiles`] for sparse or non-row-major tile layouts.
    pub fn query_polys_in_aabb_into(&self, bmins: Vec3, bmaxs: Vec3, out: &mut Vec<NavPolyRef>) {
        out.clear();
        if !bmins.is_finite() || !bmaxs.is_finite() || self.tiles.is_empty() {
            return;
        }
        let mins = bmins.min(bmaxs);
        let maxs = bmins.max(bmaxs);

        match self.tile_window_for_xy(mins.x, maxs.x, mins.y, maxs.y) {
            NavTileWindow::Empty => return,
            NavTileWindow::Grid {
                cols,
                tx_lo,
                tx_hi,
                ty_lo,
                ty_hi,
            } => {
                let mut dense_ok = true;
                'grid: for ty in ty_lo..=ty_hi {
                    for tx in tx_lo..=tx_hi {
                        let direct_idx = ty * cols + tx;
                        let Some(tile) = self.tiles.get(direct_idx) else {
                            dense_ok = false;
                            break 'grid;
                        };
                        if usize::from(tile.tx) != tx || usize::from(tile.ty) != ty {
                            dense_ok = false;
                            break 'grid;
                        }
                        push_overlapping_tile_polys(direct_idx, tile, mins, maxs, out);
                    }
                }
                if dense_ok {
                    return;
                }
                out.clear();
            }
            NavTileWindow::Linear => {}
        }

        for (tile_idx, tile) in self.tiles.iter().enumerate() {
            push_overlapping_tile_polys(tile_idx, tile, mins, maxs, out);
        }
    }

    /// Return every polygon whose AABB overlaps `[bmins, bmaxs]` (normalizing inverted min/max
    /// corners).
    ///
    /// See [`Self::query_polys_in_aabb_into`] for the buffer-reusing variant and tile-grid lookup
    /// details.
    #[must_use]
    pub fn query_polys_in_aabb(&self, bmins: Vec3, bmaxs: Vec3) -> Vec<NavPolyRef> {
        let mut out = Vec::new();
        self.query_polys_in_aabb_into(bmins, bmaxs, &mut out);
        out
    }

    /// Collect every polygon reference tagged with dynamic inline brush model gate ID `model_idx`
    /// (`*N`, `model_idx >= 1`).
    #[must_use]
    pub fn polys_for_dynamic_gate(&self, model_idx: u16) -> Vec<NavPolyRef> {
        if model_idx == 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (tile_idx, tile) in self.tiles.iter().enumerate() {
            let Ok(tile_u16) = u16::try_from(tile_idx) else {
                break;
            };
            for (poly_idx, poly) in tile.polys.iter().enumerate() {
                if poly.dynamic_gate_id() == Some(model_idx)
                    && let Ok(poly_u16) = u16::try_from(poly_idx)
                {
                    out.push(NavPolyRef::new(tile_u16, poly_u16));
                }
            }
        }
        out
    }
}

/// Closest point in 3D on convex polygon `poly` to query point `pos`.
#[must_use]
pub fn closest_point_on_poly(tile: &NavTile, poly: &NavPoly, pos: Vec3) -> Vec3 {
    let count = poly.verts.len();
    if count < 3 {
        return poly.center;
    }
    let Some(&v0) = tile.verts.get(usize::from(poly.verts[0])) else {
        return poly.center;
    };
    let normal = poly.normal.normalize_or_zero();
    if normal != Vec3::ZERO {
        let proj = pos - normal * (pos - v0).dot(normal);
        let mut inside = true;
        for i in 0..count {
            let Some(&a) = tile.verts.get(usize::from(poly.verts[i])) else {
                inside = false;
                break;
            };
            let Some(&b) = tile.verts.get(usize::from(poly.verts[(i + 1) % count])) else {
                inside = false;
                break;
            };
            let inward = normal.cross(b - a);
            if (proj - a).dot(inward) < -1e-4 {
                inside = false;
                break;
            }
        }
        if inside {
            return proj;
        }
    }

    let mut best_pt = v0;
    let mut best_dist_sq = f32::INFINITY;
    for i in 0..count {
        let Some(&a) = tile.verts.get(usize::from(poly.verts[i])) else {
            continue;
        };
        let Some(&b) = tile.verts.get(usize::from(poly.verts[(i + 1) % count])) else {
            continue;
        };
        let ab = b - a;
        let len_sq = ab.length_squared();
        let t = if len_sq > 1e-12 {
            ((pos - a).dot(ab) / len_sq).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let cand = a + ab * t;
        let dist_sq = pos.distance_squared(cand);
        if dist_sq < best_dist_sq {
            best_dist_sq = dist_sq;
            best_pt = cand;
        }
    }
    best_pt
}

/// Squared Euclidean distance from `point` to the axis-aligned bounding box `[mins, maxs]`.
#[inline]
#[must_use]
pub fn aabb_distance_squared(point: Vec3, mins: Vec3, maxs: Vec3) -> f32 {
    let clamped = point.clamp(mins, maxs);
    point.distance_squared(clamped)
}

#[inline]
fn aabb_overlaps(a_mins: Vec3, a_maxs: Vec3, b_mins: Vec3, b_maxs: Vec3) -> bool {
    a_maxs.x >= b_mins.x
        && a_mins.x <= b_maxs.x
        && a_maxs.y >= b_mins.y
        && a_mins.y <= b_maxs.y
        && a_maxs.z >= b_mins.z
        && a_mins.z <= b_maxs.z
}

fn scan_nearest_in_tile(
    tile_idx: usize,
    tile: &NavTile,
    pos: Vec3,
    required_area_mask: u32,
    min_clearance: f32,
    best_dist_sq: &mut f32,
    best: &mut Option<(NavPolyRef, Vec3)>,
) {
    if tile.polys.is_empty() || aabb_distance_squared(pos, tile.mins, tile.maxs) > *best_dist_sq {
        return;
    }
    let Ok(tile_u16) = u16::try_from(tile_idx) else {
        return;
    };
    for (poly_idx, poly) in tile.polys.iter().enumerate() {
        if (poly.area_flags & required_area_mask) != required_area_mask {
            continue;
        }
        if poly.clearance_radius < min_clearance {
            continue;
        }
        if aabb_distance_squared(pos, poly.mins, poly.maxs) > *best_dist_sq {
            continue;
        }
        let closest = closest_point_on_poly(tile, poly, pos);
        let dist_sq = pos.distance_squared(closest);
        if dist_sq <= *best_dist_sq
            && (best.is_none() || dist_sq < *best_dist_sq)
            && let Ok(poly_u16) = u16::try_from(poly_idx)
        {
            *best_dist_sq = dist_sq;
            *best = Some((NavPolyRef::new(tile_u16, poly_u16), closest));
        }
    }
}

fn push_overlapping_tile_polys(
    tile_idx: usize,
    tile: &NavTile,
    mins: Vec3,
    maxs: Vec3,
    out: &mut Vec<NavPolyRef>,
) {
    if tile.polys.is_empty() || !aabb_overlaps(tile.mins, tile.maxs, mins, maxs) {
        return;
    }
    let Ok(tile_u16) = u16::try_from(tile_idx) else {
        return;
    };
    for (poly_idx, poly) in tile.polys.iter().enumerate() {
        if aabb_overlaps(poly.mins, poly.maxs, mins, maxs)
            && let Ok(poly_u16) = u16::try_from(poly_idx)
        {
            out.push(NavPolyRef::new(tile_u16, poly_u16));
        }
    }
}

/// Candidate tile-grid lookup plan returned by [`EgwNavMesh::tile_window_for_xy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavTileWindow {
    /// Dense row-major tile range `[tx_lo..=tx_hi] × [ty_lo..=ty_hi]`.
    Grid {
        cols: usize,
        tx_lo: usize,
        tx_hi: usize,
        ty_lo: usize,
        ty_hi: usize,
    },
    /// Query XY bounds lie strictly outside the dense tile grid.
    Empty,
    /// Mesh is sparse or non-finite; callers must scan `nav.tiles` linearly.
    Linear,
}

enum TileSpan {
    Range(usize, usize),
    Empty,
    Fallback,
}

fn grid_tile_span_1d(qmin: f32, qmax: f32, origin: f32, tile_size: f32, dim: usize) -> TileSpan {
    let fmin = ((qmin - origin) / tile_size).floor();
    let fmax = ((qmax - origin) / tile_size).floor();
    if !fmin.is_finite() || !fmax.is_finite() {
        return TileSpan::Fallback;
    }
    let dim_f = dim as f32;
    // Include adjacent tiles when query bounds land on or within float epsilon of a tile edge.
    let mut lo = fmin;
    if origin + lo * tile_size >= qmin - 1e-3 {
        lo -= 1.0;
    }
    let mut hi = fmax;
    if origin + (hi + 1.0) * tile_size <= qmax + 1e-3 {
        hi += 1.0;
    }
    if hi < 0.0 || lo >= dim_f {
        return TileSpan::Empty;
    }
    let lo_idx = (lo.max(0.0) as usize).min(dim - 1);
    let hi_idx = (hi.min(dim_f - 1.0) as usize).min(dim - 1);
    if lo_idx > hi_idx {
        return TileSpan::Empty;
    }
    TileSpan::Range(lo_idx, hi_idx)
}
