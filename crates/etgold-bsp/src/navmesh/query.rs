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
        let mut best: Option<(NavPolyRef, Vec3, f32)> = None;

        for (tile_idx, tile) in self.tiles.iter().enumerate() {
            if tile.polys.is_empty() {
                continue;
            }
            if aabb_distance_squared(pos, tile.mins, tile.maxs) > best_dist_sq {
                continue;
            }
            let Ok(tile_u16) = u16::try_from(tile_idx) else {
                break;
            };
            for (poly_idx, poly) in tile.polys.iter().enumerate() {
                if (poly.area_flags & required_area_mask) != required_area_mask {
                    continue;
                }
                if poly.clearance_radius < min_clearance {
                    continue;
                }
                if aabb_distance_squared(pos, poly.mins, poly.maxs) > best_dist_sq {
                    continue;
                }
                let closest = closest_point_on_poly(tile, poly, pos);
                let dist_sq = pos.distance_squared(closest);
                if dist_sq <= best_dist_sq
                    && (best.is_none() || dist_sq < best_dist_sq)
                    && let Ok(poly_u16) = u16::try_from(poly_idx)
                {
                    best_dist_sq = dist_sq;
                    best = Some((NavPolyRef::new(tile_u16, poly_u16), closest, dist_sq.sqrt()));
                }
            }
        }

        best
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
