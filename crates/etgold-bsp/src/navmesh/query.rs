use std::cell::RefCell;

use glam::Vec3;

use super::types::{EgwNavMesh, MAX_NAV_VERTS_PER_POLY, NavLink, NavPoly, NavPolyRef, NavTile};

/// Minimum polygon count in a [`NavTile`] before building a flat CSR 2D sub-grid.
const TILE_SUBGRID_THRESHOLD: usize = 32;

/// Maximum sub-grid cells per axis (`32 × 32 = 1024` cells max).
const TILE_SUBGRID_MAX_DIM: usize = 32;

/// Polygons overlapping more than this many sub-cells are stored in `unbounded`.
const TILE_SUBGRID_MAX_CELLS_PER_POLY: usize = 64;

/// Power-of-2 direct-mapped thread-local sub-grid cache capacity (covers `MAX_NAV_TILES = 256`).
const TILE_SUBGRID_CACHE_SLOTS: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
struct TileSubGridKey {
    polys_ptr: usize,
    polys_len: usize,
    verts_ptr: usize,
    verts_len: usize,
    tx: u16,
    ty: u16,
    min_x_bits: u32,
    min_y_bits: u32,
    max_x_bits: u32,
    max_y_bits: u32,
    poly_fp: u64,
}

#[inline]
fn mix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

#[inline]
fn tile_subgrid_key(tile: &NavTile) -> (TileSubGridKey, usize) {
    let n = tile.polys.len();
    let mut fp = n as u64;
    if n > 0 {
        for idx in [0, n / 4, n / 2, (n * 3) / 4, n - 1] {
            let p = &tile.polys[idx];
            let lo = (u64::from(p.mins.x.to_bits()) << 32) | u64::from(p.mins.y.to_bits());
            let hi = (u64::from(p.maxs.x.to_bits()) << 32) | u64::from(p.maxs.y.to_bits());
            fp = mix64(fp ^ lo ^ hi.rotate_left(17));
        }
    }
    let key = TileSubGridKey {
        polys_ptr: tile.polys.as_ptr() as usize,
        polys_len: n,
        verts_ptr: tile.verts.as_ptr() as usize,
        verts_len: tile.verts.len(),
        tx: tile.tx,
        ty: tile.ty,
        min_x_bits: tile.mins.x.to_bits(),
        min_y_bits: tile.mins.y.to_bits(),
        max_x_bits: tile.maxs.x.to_bits(),
        max_y_bits: tile.maxs.y.to_bits(),
        poly_fp: fp,
    };
    let slot = ((key.polys_ptr >> 6) ^ usize::from(key.tx) ^ (usize::from(key.ty) << 4))
        & (TILE_SUBGRID_CACHE_SLOTS - 1);
    (key, slot)
}

/// Flat CSR 2D XY spatial sub-grid over a single [`NavTile`]'s polygons.
struct TileSubGrid {
    origin_x: f32,
    origin_y: f32,
    cell_dx: f32,
    cell_dy: f32,
    inv_cell_dx: f32,
    inv_cell_dy: f32,
    cols: usize,
    rows: usize,
    offsets: Vec<u32>,
    entries: Vec<u16>,
    unbounded: Vec<u16>,
}

impl TileSubGrid {
    fn build(tile: &NavTile) -> Option<Self> {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for poly in &tile.polys {
            if poly.mins.x.is_finite()
                && poly.mins.y.is_finite()
                && poly.maxs.x.is_finite()
                && poly.maxs.y.is_finite()
                && poly.mins.x <= poly.maxs.x
                && poly.mins.y <= poly.maxs.y
            {
                min_x = min_x.min(poly.mins.x);
                min_y = min_y.min(poly.mins.y);
                max_x = max_x.max(poly.maxs.x);
                max_y = max_y.max(poly.maxs.y);
            }
        }
        if !(min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite()) {
            return None;
        }
        let span_x = (max_x - min_x).max(1.0);
        let span_y = (max_y - min_y).max(1.0);
        let dim = ((tile.polys.len() as f32 * 0.5).sqrt().ceil() as usize)
            .clamp(4, TILE_SUBGRID_MAX_DIM);
        let cell_dx = span_x / dim as f32;
        let cell_dy = span_y / dim as f32;
        if !cell_dx.is_finite() || cell_dx <= 0.0 || !cell_dy.is_finite() || cell_dy <= 0.0 {
            return None;
        }
        let inv_cell_dx = 1.0 / cell_dx;
        let inv_cell_dy = 1.0 / cell_dy;
        let cols = dim;
        let rows = dim;
        let cell_count = cols * rows;
        let max_c = (cols - 1) as isize;
        let max_r = (rows - 1) as isize;

        let mut offsets = vec![0_u32; cell_count + 1];
        let mut unbounded = Vec::new();

        for (poly_idx, poly) in tile.polys.iter().enumerate() {
            let Ok(poly_u16) = u16::try_from(poly_idx) else {
                break;
            };
            if !(poly.mins.x.is_finite()
                && poly.mins.y.is_finite()
                && poly.maxs.x.is_finite()
                && poly.maxs.y.is_finite()
                && poly.mins.x <= poly.maxs.x
                && poly.mins.y <= poly.maxs.y)
            {
                unbounded.push(poly_u16);
                continue;
            }
            let c0 = (((poly.mins.x - min_x) * inv_cell_dx).floor() as isize).clamp(0, max_c)
                as usize;
            let c1 = (((poly.maxs.x - min_x) * inv_cell_dx).floor() as isize).clamp(0, max_c)
                as usize;
            let r0 = (((poly.mins.y - min_y) * inv_cell_dy).floor() as isize).clamp(0, max_r)
                as usize;
            let r1 = (((poly.maxs.y - min_y) * inv_cell_dy).floor() as isize).clamp(0, max_r)
                as usize;
            if (c1 - c0 + 1) * (r1 - r0 + 1) > TILE_SUBGRID_MAX_CELLS_PER_POLY {
                unbounded.push(poly_u16);
                continue;
            }
            for r in r0..=r1 {
                let row_base = r * cols;
                for c in c0..=c1 {
                    offsets[row_base + c + 1] += 1;
                }
            }
        }

        let mut running = 0_u32;
        for slot in &mut offsets {
            running += *slot;
            *slot = running;
        }
        let mut entries = vec![0_u16; running as usize];
        let mut cursors = offsets[..cell_count].to_vec();

        for (poly_idx, poly) in tile.polys.iter().enumerate() {
            let Ok(poly_u16) = u16::try_from(poly_idx) else {
                break;
            };
            if !(poly.mins.x.is_finite()
                && poly.mins.y.is_finite()
                && poly.maxs.x.is_finite()
                && poly.maxs.y.is_finite()
                && poly.mins.x <= poly.maxs.x
                && poly.mins.y <= poly.maxs.y)
            {
                continue;
            }
            let c0 = (((poly.mins.x - min_x) * inv_cell_dx).floor() as isize).clamp(0, max_c)
                as usize;
            let c1 = (((poly.maxs.x - min_x) * inv_cell_dx).floor() as isize).clamp(0, max_c)
                as usize;
            let r0 = (((poly.mins.y - min_y) * inv_cell_dy).floor() as isize).clamp(0, max_r)
                as usize;
            let r1 = (((poly.maxs.y - min_y) * inv_cell_dy).floor() as isize).clamp(0, max_r)
                as usize;
            if (c1 - c0 + 1) * (r1 - r0 + 1) > TILE_SUBGRID_MAX_CELLS_PER_POLY {
                continue;
            }
            for r in r0..=r1 {
                let row_base = r * cols;
                for c in c0..=c1 {
                    let cell = row_base + c;
                    let pos = cursors[cell] as usize;
                    entries[pos] = poly_u16;
                    cursors[cell] = (pos + 1) as u32;
                }
            }
        }

        Some(Self {
            origin_x: min_x,
            origin_y: min_y,
            cell_dx,
            cell_dy,
            inv_cell_dx,
            inv_cell_dy,
            cols,
            rows,
            offsets,
            entries,
            unbounded,
        })
    }

    #[inline]
    fn cell_slice(&self, c: usize, r: usize) -> &[u16] {
        let cell = r * self.cols + c;
        let lo = self.offsets[cell] as usize;
        let hi = self.offsets[cell + 1] as usize;
        &self.entries[lo..hi]
    }
}

struct TileSubGridCache {
    slots: Vec<Option<(TileSubGridKey, TileSubGrid)>>,
    marks: Vec<u32>,
    stamp: u32,
}

impl TileSubGridCache {
    const fn new() -> Self {
        Self {
            slots: Vec::new(),
            marks: Vec::new(),
            stamp: 0,
        }
    }

    #[inline]
    fn begin_marks(&mut self, poly_count: usize) -> u32 {
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.marks.fill(0);
            self.stamp = 1;
        }
        if self.marks.len() < poly_count {
            self.marks.resize(poly_count, 0);
        }
        self.stamp
    }

    fn get_or_build(&mut self, tile: &NavTile) -> Option<(&TileSubGrid, &mut Vec<u32>, u32)> {
        if self.slots.is_empty() {
            self.slots
                .resize_with(TILE_SUBGRID_CACHE_SLOTS, || None);
        }
        let (key, slot_idx) = tile_subgrid_key(tile);
        let hit = self.slots[slot_idx]
            .as_ref()
            .is_some_and(|(k, _)| *k == key);
        if !hit {
            let built = TileSubGrid::build(tile)?;
            self.slots[slot_idx] = Some((key, built));
        }
        let stamp = self.begin_marks(tile.polys.len());
        let (_, grid) = self.slots[slot_idx].as_ref()?;
        Some((grid, &mut self.marks, stamp))
    }
}

thread_local! {
    static TILE_SUBGRID_CACHE: RefCell<TileSubGridCache> =
        const { RefCell::new(TileSubGridCache::new()) };
}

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
                // Visit the tile containing `(pos.x, pos.y)` first to tighten `best_dist_sq`
                // immediately so neighboring tiles cull on their AABBs.
                let home_tx = (((pos.x - self.origin_xy[0]) / self.tile_size).floor() as isize)
                    .clamp(tx_lo as isize, tx_hi as isize) as usize;
                let home_ty = (((pos.y - self.origin_xy[1]) / self.tile_size).floor() as isize)
                    .clamp(ty_lo as isize, ty_hi as isize) as usize;

                let mut dense_ok = true;
                let home_idx = home_ty * cols + home_tx;
                if let Some(tile) = self.tiles.get(home_idx)
                    && usize::from(tile.tx) == home_tx
                    && usize::from(tile.ty) == home_ty
                {
                    scan_nearest_in_tile(
                        home_idx,
                        tile,
                        pos,
                        required_area_mask,
                        min_clearance,
                        &mut best_dist_sq,
                        &mut best,
                    );
                } else {
                    dense_ok = false;
                }

                if dense_ok {
                    'grid: for ty in ty_lo..=ty_hi {
                        for tx in tx_lo..=tx_hi {
                            if tx == home_tx && ty == home_ty {
                                continue;
                            }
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
    if count < 3 || count > MAX_NAV_VERTS_PER_POLY {
        return poly.center;
    }

    // Copy the <= 8 polygon vertices onto the stack once to avoid repeated bounds-checked
    // indirect indexing into `tile.verts` across the interior and edge-projection loops.
    let mut pts = [Vec3::ZERO; MAX_NAV_VERTS_PER_POLY];
    let mut all_valid = true;
    for i in 0..count {
        if let Some(&v) = tile.verts.get(usize::from(poly.verts[i])) {
            pts[i] = v;
        } else {
            if i == 0 {
                return poly.center;
            }
            all_valid = false;
            break;
        }
    }

    let n_len_sq = poly.normal.length_squared();
    let normal = if (n_len_sq - 1.0).abs() <= 1e-4 {
        poly.normal
    } else {
        poly.normal.normalize_or_zero()
    };

    if all_valid {
        let v0 = pts[0];
        if normal != Vec3::ZERO {
            let proj = pos - normal * (pos - v0).dot(normal);
            let mut inside = true;
            for i in 0..count {
                let a = pts[i];
                let b = pts[if i + 1 < count { i + 1 } else { 0 }];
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
            let a = pts[i];
            let b = pts[if i + 1 < count { i + 1 } else { 0 }];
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
        return best_pt;
    }

    // Fallback for malformed tiles with partially out-of-range vertex indices.
    let mut best_pt = pts[0];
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

#[inline]
#[allow(clippy::too_many_arguments)]
fn test_poly_nearest(
    tile_u16: u16,
    poly_u16: u16,
    tile: &NavTile,
    poly: &NavPoly,
    pos: Vec3,
    required_area_mask: u32,
    min_clearance: f32,
    best_dist_sq: &mut f32,
    best: &mut Option<(NavPolyRef, Vec3)>,
) {
    if (poly.area_flags & required_area_mask) != required_area_mask {
        return;
    }
    if poly.clearance_radius < min_clearance {
        return;
    }
    if aabb_distance_squared(pos, poly.mins, poly.maxs) > *best_dist_sq {
        return;
    }
    let closest = closest_point_on_poly(tile, poly, pos);
    let dist_sq = pos.distance_squared(closest);
    let cand_ref = NavPolyRef::new(tile_u16, poly_u16);
    let is_better = match *best {
        None => dist_sq <= *best_dist_sq,
        Some((prev_ref, _)) => {
            dist_sq < *best_dist_sq || (dist_sq == *best_dist_sq && cand_ref < prev_ref)
        }
    };
    if is_better {
        *best_dist_sq = dist_sq;
        *best = Some((cand_ref, closest));
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn visit_subgrid_cell(
    subgrid: &TileSubGrid,
    c: usize,
    row: usize,
    tile_u16: u16,
    tile: &NavTile,
    pos: Vec3,
    required_area_mask: u32,
    min_clearance: f32,
    marks: &mut [u32],
    stamp: u32,
    best_dist_sq: &mut f32,
    best: &mut Option<(NavPolyRef, Vec3)>,
) {
    let cmin_x = subgrid.origin_x + c as f32 * subgrid.cell_dx - 1e-3;
    let cmax_x = cmin_x + subgrid.cell_dx + 2e-3;
    let cmin_y = subgrid.origin_y + row as f32 * subgrid.cell_dy - 1e-3;
    let cmax_y = cmin_y + subgrid.cell_dy + 2e-3;
    let dx = (cmin_x - pos.x).max(0.0).max(pos.x - cmax_x);
    let dy = (cmin_y - pos.y).max(0.0).max(pos.y - cmax_y);
    if dx * dx + dy * dy > *best_dist_sq {
        return;
    }
    for &poly_u16 in subgrid.cell_slice(c, row) {
        let p_idx = usize::from(poly_u16);
        if marks[p_idx] == stamp {
            continue;
        }
        marks[p_idx] = stamp;
        test_poly_nearest(
            tile_u16,
            poly_u16,
            tile,
            &tile.polys[p_idx],
            pos,
            required_area_mask,
            min_clearance,
            best_dist_sq,
            best,
        );
    }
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

    if tile.polys.len() > TILE_SUBGRID_THRESHOLD {
        let handled = TILE_SUBGRID_CACHE.with_borrow_mut(|cache| {
            let Some((subgrid, marks, stamp)) = cache.get_or_build(tile) else {
                return false;
            };

            for &poly_u16 in &subgrid.unbounded {
                let poly = &tile.polys[usize::from(poly_u16)];
                test_poly_nearest(
                    tile_u16,
                    poly_u16,
                    tile,
                    poly,
                    pos,
                    required_area_mask,
                    min_clearance,
                    best_dist_sq,
                    best,
                );
            }

            let cc = (((pos.x - subgrid.origin_x) * subgrid.inv_cell_dx).floor() as isize)
                .clamp(0, (subgrid.cols - 1) as isize) as usize;
            let cr = (((pos.y - subgrid.origin_y) * subgrid.inv_cell_dy).floor() as isize)
                .clamp(0, (subgrid.rows - 1) as isize) as usize;
            let max_ring = cc
                .max(subgrid.cols - 1 - cc)
                .max(cr.max(subgrid.rows - 1 - cr));

            visit_subgrid_cell(
                subgrid,
                cc,
                cr,
                tile_u16,
                tile,
                pos,
                required_area_mask,
                min_clearance,
                marks,
                stamp,
                best_dist_sq,
                best,
            );
            for ring in 1..=max_ring {
                let min_dx = {
                    let right = if cc + ring < subgrid.cols {
                        (subgrid.origin_x + (cc + ring) as f32 * subgrid.cell_dx - 1e-3 - pos.x)
                            .max(0.0)
                    } else {
                        f32::INFINITY
                    };
                    let left = if cc >= ring {
                        (pos.x
                            - (subgrid.origin_x
                                + (cc - ring + 1) as f32 * subgrid.cell_dx
                                + 1e-3))
                            .max(0.0)
                    } else {
                        f32::INFINITY
                    };
                    right.min(left)
                };
                let min_dy = {
                    let top = if cr + ring < subgrid.rows {
                        (subgrid.origin_y + (cr + ring) as f32 * subgrid.cell_dy - 1e-3 - pos.y)
                            .max(0.0)
                    } else {
                        f32::INFINITY
                    };
                    let bot = if cr >= ring {
                        (pos.y
                            - (subgrid.origin_y
                                + (cr - ring + 1) as f32 * subgrid.cell_dy
                                + 1e-3))
                            .max(0.0)
                    } else {
                        f32::INFINITY
                    };
                    top.min(bot)
                };
                let min_ring_d = min_dx.min(min_dy);
                if min_ring_d * min_ring_d > *best_dist_sq {
                    break;
                }

                let c_lo = cc.saturating_sub(ring);
                let c_hi = (cc + ring).min(subgrid.cols - 1);
                if cr + ring < subgrid.rows {
                    let ry = cr + ring;
                    for c in c_lo..=c_hi {
                        visit_subgrid_cell(
                            subgrid,
                            c,
                            ry,
                            tile_u16,
                            tile,
                            pos,
                            required_area_mask,
                            min_clearance,
                            marks,
                            stamp,
                            best_dist_sq,
                            best,
                        );
                    }
                }
                if cr >= ring {
                    let ry = cr - ring;
                    for c in c_lo..=c_hi {
                        visit_subgrid_cell(
                            subgrid,
                            c,
                            ry,
                            tile_u16,
                            tile,
                            pos,
                            required_area_mask,
                            min_clearance,
                            marks,
                            stamp,
                            best_dist_sq,
                            best,
                        );
                    }
                }
                let mid_r_lo = if cr >= ring { cr - ring + 1 } else { 0 };
                let mid_r_hi = if cr + ring < subgrid.rows {
                    cr + ring - 1
                } else {
                    subgrid.rows - 1
                };
                if mid_r_lo <= mid_r_hi {
                    if cc >= ring {
                        let cx = cc - ring;
                        for row in mid_r_lo..=mid_r_hi {
                            visit_subgrid_cell(
                                subgrid,
                                cx,
                                row,
                                tile_u16,
                                tile,
                                pos,
                                required_area_mask,
                                min_clearance,
                                marks,
                                stamp,
                                best_dist_sq,
                                best,
                            );
                        }
                    }
                    if cc + ring < subgrid.cols {
                        let cx = cc + ring;
                        for row in mid_r_lo..=mid_r_hi {
                            visit_subgrid_cell(
                                subgrid,
                                cx,
                                row,
                                tile_u16,
                                tile,
                                pos,
                                required_area_mask,
                                min_clearance,
                                marks,
                                stamp,
                                best_dist_sq,
                                best,
                            );
                        }
                    }
                }
            }
            true
        });
        if handled {
            return;
        }
    }

    for (poly_idx, poly) in tile.polys.iter().enumerate() {
        if let Ok(poly_u16) = u16::try_from(poly_idx) {
            test_poly_nearest(
                tile_u16,
                poly_u16,
                tile,
                poly,
                pos,
                required_area_mask,
                min_clearance,
                best_dist_sq,
                best,
            );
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

    if tile.polys.len() > TILE_SUBGRID_THRESHOLD {
        let start_len = out.len();
        let handled = TILE_SUBGRID_CACHE.with_borrow_mut(|cache| {
            let Some((subgrid, marks, stamp)) = cache.get_or_build(tile) else {
                return false;
            };
            for &poly_u16 in &subgrid.unbounded {
                let poly = &tile.polys[usize::from(poly_u16)];
                if aabb_overlaps(poly.mins, poly.maxs, mins, maxs) {
                    out.push(NavPolyRef::new(tile_u16, poly_u16));
                }
            }
            let max_c = (subgrid.cols - 1) as isize;
            let max_r = (subgrid.rows - 1) as isize;
            let c0 = (((mins.x - subgrid.origin_x) * subgrid.inv_cell_dx).floor() as isize)
                .clamp(0, max_c) as usize;
            let c1 = (((maxs.x - subgrid.origin_x) * subgrid.inv_cell_dx).floor() as isize)
                .clamp(0, max_c) as usize;
            let r0 = (((mins.y - subgrid.origin_y) * subgrid.inv_cell_dy).floor() as isize)
                .clamp(0, max_r) as usize;
            let r1 = (((maxs.y - subgrid.origin_y) * subgrid.inv_cell_dy).floor() as isize)
                .clamp(0, max_r) as usize;
            for r in r0..=r1 {
                for c in c0..=c1 {
                    for &poly_u16 in subgrid.cell_slice(c, r) {
                        let p_idx = usize::from(poly_u16);
                        if marks[p_idx] == stamp {
                            continue;
                        }
                        marks[p_idx] = stamp;
                        let poly = &tile.polys[p_idx];
                        if aabb_overlaps(poly.mins, poly.maxs, mins, maxs) {
                            out.push(NavPolyRef::new(tile_u16, poly_u16));
                        }
                    }
                }
            }
            true
        });
        if handled {
            out[start_len..].sort_unstable_by_key(|r| r.poly_idx);
            return;
        }
    }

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
