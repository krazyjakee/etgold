use etgold_bsp::{EgwNavMesh, NavPoly, NavPolyRef, NavTile, NavTileWindow, aabb_distance_squared};
use glam::Vec3;

use super::super::filter::{DynamicNavState, PathFilter};

#[allow(clippy::too_many_arguments)]
fn scan_passable_tile(
    tile_idx: usize,
    tile: &NavTile,
    pos: Vec3,
    max_dist_sq: f32,
    filter: &PathFilter,
    dynamic: &DynamicNavState,
    best_score: &mut f32,
    best: &mut Option<(NavPolyRef, Vec3, f32)>,
) {
    if tile.polys.is_empty() {
        return;
    }
    let tile_dist_sq = aabb_distance_squared(pos, tile.mins, tile.maxs);
    if tile_dist_sq > max_dist_sq || tile_dist_sq > *best_score {
        return;
    }
    let Ok(tile_u16) = u16::try_from(tile_idx) else {
        return;
    };
    for (poly_idx, poly) in tile.polys.iter().enumerate() {
        let Ok(poly_u16) = u16::try_from(poly_idx) else {
            break;
        };
        let poly_ref = NavPolyRef::new(tile_u16, poly_u16);
        if !filter.allows_poly(poly, poly_ref, dynamic) {
            continue;
        }
        let poly_dist_sq = aabb_distance_squared(pos, poly.mins, poly.maxs);
        if poly_dist_sq > max_dist_sq || poly_dist_sq > *best_score {
            continue;
        }
        let closest = closest_point_on_poly(tile, poly, pos);
        if !closest.is_finite() {
            continue;
        }
        let d = closest - pos;
        let dist_sq = d.length_squared();
        if dist_sq > max_dist_sq {
            continue;
        }
        // Prefer same-floor polygons over overhead roofs/hillsides in tunnels and multi-story
        // interiors while keeping the hard radius check in true Euclidean distance.
        let weighted_score = d.x * d.x + d.y * d.y + (d.z * 2.5) * (d.z * 2.5);
        if best.is_none() || weighted_score < *best_score {
            *best_score = weighted_score;
            *best = Some((poly_ref, closest, dist_sq.sqrt()));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_goal_tile(
    tile_idx: usize,
    tile: &NavTile,
    pos: Vec3,
    max_dist_sq: f32,
    tie_eps_sq: f32,
    filter: &PathFilter,
    dynamic: &DynamicNavState,
    best_score: &mut f32,
    best: &mut Option<(NavPolyRef, Vec3, f32, bool)>,
) {
    if tile.polys.is_empty() {
        return;
    }
    let tile_dist_sq = aabb_distance_squared(pos, tile.mins, tile.maxs);
    if tile_dist_sq > max_dist_sq || tile_dist_sq > *best_score + tie_eps_sq {
        return;
    }
    let Ok(tile_u16) = u16::try_from(tile_idx) else {
        return;
    };
    for (poly_idx, poly) in tile.polys.iter().enumerate() {
        let Ok(poly_u16) = u16::try_from(poly_idx) else {
            break;
        };
        let poly_dist_sq = aabb_distance_squared(pos, poly.mins, poly.maxs);
        if poly_dist_sq > max_dist_sq || poly_dist_sq > *best_score + tie_eps_sq {
            continue;
        }
        let closest = closest_point_on_poly(tile, poly, pos);
        if !closest.is_finite() {
            continue;
        }
        let d = closest - pos;
        let dist_sq = d.length_squared();
        if dist_sq > max_dist_sq {
            continue;
        }
        let weighted_score = d.x * d.x + d.y * d.y + (d.z * 2.5) * (d.z * 2.5);
        let poly_ref = NavPolyRef::new(tile_u16, poly_u16);
        let passable = filter.allows_poly(poly, poly_ref, dynamic);
        let closer = weighted_score + tie_eps_sq < *best_score;
        let tied = (weighted_score - *best_score).abs() <= tie_eps_sq;
        let better = best.is_none_or(|(_, _, _, bp)| closer || (tied && passable && !bp));
        if better {
            *best_score = weighted_score;
            *best = Some((poly_ref, closest, dist_sq.sqrt(), passable));
        }
    }
}

/// Locate the closest polygon on `nav` satisfying `filter` and `dynamic` within `max_dist`.
#[must_use]
pub fn find_nearest_passable_poly(
    nav: &EgwNavMesh,
    pos: Vec3,
    max_dist: f32,
    filter: &PathFilter,
    dynamic: &DynamicNavState,
) -> Option<(NavPolyRef, Vec3, f32)> {
    if !pos.is_finite()
        || !max_dist.is_finite()
        || max_dist < 0.0
        || !filter.min_clearance.is_finite()
    {
        return None;
    }

    let max_dist_sq = max_dist * max_dist;
    let mut best_score = f32::INFINITY;
    let mut best: Option<(NavPolyRef, Vec3, f32)> = None;

    match nav.tile_window_for_xy(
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
                    let Some(tile) = nav.tiles.get(direct_idx) else {
                        dense_ok = false;
                        break 'grid;
                    };
                    if usize::from(tile.tx) != tx || usize::from(tile.ty) != ty {
                        dense_ok = false;
                        break 'grid;
                    }
                    scan_passable_tile(
                        direct_idx,
                        tile,
                        pos,
                        max_dist_sq,
                        filter,
                        dynamic,
                        &mut best_score,
                        &mut best,
                    );
                }
            }
            if dense_ok {
                return best;
            }
            best_score = f32::INFINITY;
            best = None;
        }
        NavTileWindow::Linear => {}
    }

    for (tile_idx, tile) in nav.tiles.iter().enumerate() {
        if u16::try_from(tile_idx).is_err() {
            break;
        }
        scan_passable_tile(
            tile_idx,
            tile,
            pos,
            max_dist_sq,
            filter,
            dynamic,
            &mut best_score,
            &mut best,
        );
    }

    best
}

/// Snap a path goal to the nearest polygon on `nav` within `max_dist`, returning `None` if the
/// closest polygon is impassable under `filter` (so goals inside narrow alleys, roofs, or closed
/// gates never silently snap backward onto an adjacent passable polygon).
pub(super) fn find_nearest_goal_poly(
    nav: &EgwNavMesh,
    pos: Vec3,
    max_dist: f32,
    filter: &PathFilter,
    dynamic: &DynamicNavState,
) -> Option<(NavPolyRef, Vec3, f32)> {
    if !pos.is_finite()
        || !max_dist.is_finite()
        || max_dist < 0.0
        || !filter.min_clearance.is_finite()
    {
        return None;
    }

    const TIE_EPS_SQ: f32 = 1e-4;
    let max_dist_sq = max_dist * max_dist;
    let mut best_score = f32::INFINITY;
    let mut best: Option<(NavPolyRef, Vec3, f32, bool)> = None;

    match nav.tile_window_for_xy(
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
                    let Some(tile) = nav.tiles.get(direct_idx) else {
                        dense_ok = false;
                        break 'grid;
                    };
                    if usize::from(tile.tx) != tx || usize::from(tile.ty) != ty {
                        dense_ok = false;
                        break 'grid;
                    }
                    scan_goal_tile(
                        direct_idx,
                        tile,
                        pos,
                        max_dist_sq,
                        TIE_EPS_SQ,
                        filter,
                        dynamic,
                        &mut best_score,
                        &mut best,
                    );
                }
            }
            if dense_ok {
                return best.and_then(|(poly_ref, closest, dist, passable)| {
                    passable.then_some((poly_ref, closest, dist))
                });
            }
            best_score = f32::INFINITY;
            best = None;
        }
        NavTileWindow::Linear => {}
    }

    for (tile_idx, tile) in nav.tiles.iter().enumerate() {
        if u16::try_from(tile_idx).is_err() {
            break;
        }
        scan_goal_tile(
            tile_idx,
            tile,
            pos,
            max_dist_sq,
            TIE_EPS_SQ,
            filter,
            dynamic,
            &mut best_score,
            &mut best,
        );
    }

    best.and_then(|(poly_ref, closest, dist, passable)| {
        passable.then_some((poly_ref, closest, dist))
    })
}

fn closest_point_on_poly(tile: &NavTile, poly: &NavPoly, point: Vec3) -> Vec3 {
    if poly.verts.len() < 3 {
        return poly.center;
    }

    let mut inside_xy = true;
    for i in 0..poly.verts.len() {
        let Some(&ia) = poly.verts.get(i) else {
            return poly.center;
        };
        let Some(&ib) = poly.verts.get((i + 1) % poly.verts.len()) else {
            return poly.center;
        };
        let (Some(&a), Some(&b)) = (
            tile.verts.get(usize::from(ia)),
            tile.verts.get(usize::from(ib)),
        ) else {
            return poly.center;
        };
        let edge_x = b.x - a.x;
        let edge_y = b.y - a.y;
        let rel_x = point.x - a.x;
        let rel_y = point.y - a.y;
        if edge_x * rel_y - edge_y * rel_x < -1e-4 {
            inside_xy = false;
            break;
        }
    }

    if inside_xy && poly.normal.z.abs() > 1e-4 {
        let dz = (poly.normal.x * (poly.center.x - point.x)
            + poly.normal.y * (poly.center.y - point.y))
            / poly.normal.z;
        let z = (poly.center.z + dz).clamp(poly.mins.z, poly.maxs.z);
        return Vec3::new(point.x, point.y, z);
    }

    let mut best = poly.center;
    let mut best_d2 = f32::INFINITY;
    for i in 0..poly.verts.len() {
        let Some(&ia) = poly.verts.get(i) else {
            continue;
        };
        let Some(&ib) = poly.verts.get((i + 1) % poly.verts.len()) else {
            continue;
        };
        let (Some(&a), Some(&b)) = (
            tile.verts.get(usize::from(ia)),
            tile.verts.get(usize::from(ib)),
        ) else {
            continue;
        };
        let ab = b - a;
        let ab_len_sq = ab.length_squared();
        let t = if ab_len_sq > 1e-6 {
            (point - a).dot(ab) / ab_len_sq
        } else {
            0.0
        };
        let candidate = a + ab * t.clamp(0.0, 1.0);
        let d2 = point.distance_squared(candidate);
        if d2 < best_d2 {
            best_d2 = d2;
            best = candidate;
        }
    }
    best
}
