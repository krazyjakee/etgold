use etgold_bsp::{EgwNavMesh, NavPoly, NavPolyRef, NavTile, NavTileWindow, aabb_distance_squared};
use glam::Vec3;

use super::super::filter::{DynamicNavState, PathFilter};

/// Locate the closest polygon on `nav` satisfying `filter` and `dynamic` within `max_dist`.
#[must_use]
pub fn find_nearest_passable_poly(
    nav: &EgwNavMesh,
    pos: Vec3,
    max_dist: f32,
    filter: &PathFilter,
    dynamic: &DynamicNavState,
) -> Option<(NavPolyRef, Vec3, f32)> {
    nearest_poly(nav, pos, max_dist, filter, dynamic, Snap::Passable)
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
    nearest_poly(nav, pos, max_dist, filter, dynamic, Snap::Goal)
}

enum Snap {
    Passable,
    Goal,
}

struct Candidate {
    score: f32,
    // A blocked goal still competes for nearest, but cannot supply a path endpoint.
    hit: Option<(NavPolyRef, Vec3, f32)>,
}

fn nearest_poly(
    nav: &EgwNavMesh,
    pos: Vec3,
    max_dist: f32,
    filter: &PathFilter,
    dynamic: &DynamicNavState,
    snap: Snap,
) -> Option<(NavPolyRef, Vec3, f32)> {
    if !pos.is_finite()
        || !max_dist.is_finite()
        || max_dist < 0.0
        || !filter.min_clearance.is_finite()
    {
        return None;
    }

    let tie_eps_sq = match snap {
        Snap::Passable => 0.0,
        Snap::Goal => 1e-4,
    };
    let max_dist_sq = max_dist * max_dist;
    let scan_tile = |tile_idx: usize, tile: &NavTile, best: &mut Option<Candidate>| {
        let Ok(tile_id) = u16::try_from(tile_idx) else {
            return;
        };
        let mut best_score = best.as_ref().map_or(f32::INFINITY, |c| c.score);
        let tile_dist_sq = aabb_distance_squared(pos, tile.mins, tile.maxs);
        if tile.polys.is_empty()
            || tile_dist_sq > max_dist_sq
            || tile_dist_sq > best_score + tie_eps_sq
        {
            return;
        }
        for (idx, poly) in tile.polys.iter().enumerate() {
            let Ok(poly_id) = u16::try_from(idx) else {
                break;
            };
            let poly_dist_sq = aabb_distance_squared(pos, poly.mins, poly.maxs);
            if poly_dist_sq > max_dist_sq || poly_dist_sq > best_score + tie_eps_sq {
                continue;
            }
            let poly_ref = NavPolyRef::new(tile_id, poly_id);
            let passable = filter.allows_poly(poly, poly_ref, dynamic);
            if !passable && matches!(snap, Snap::Passable) {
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
            // Prefer the same floor in tunnels and interiors, but use true distance for the radius.
            let score = d.x * d.x + d.y * d.y + (d.z * 2.5) * (d.z * 2.5);
            let closer = score + tie_eps_sq < best_score;
            let tied = (score - best_score).abs() <= tie_eps_sq;
            if best
                .as_ref()
                .is_none_or(|c| closer || (tied && passable && c.hit.is_none()))
            {
                best_score = score;
                *best = Some(Candidate {
                    score,
                    hit: passable.then(|| (poly_ref, closest, dist_sq.sqrt())),
                });
            }
        }
    };

    let mut best = None;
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
            let mut dense = true;
            'grid: for ty in ty_lo..=ty_hi {
                for tx in tx_lo..=tx_hi {
                    let idx = ty * cols + tx;
                    let Some(tile) = nav.tiles.get(idx) else {
                        dense = false;
                        break 'grid;
                    };
                    if usize::from(tile.tx) != tx || usize::from(tile.ty) != ty {
                        dense = false;
                        break 'grid;
                    }
                    scan_tile(idx, tile, &mut best);
                }
            }
            if dense {
                return best.and_then(|candidate| candidate.hit);
            }
            // Restart in storage order to preserve ties on non-row-major meshes.
            best = None;
        }
        NavTileWindow::Linear => {}
    }

    for (idx, tile) in nav.tiles.iter().take(usize::from(u16::MAX) + 1).enumerate() {
        scan_tile(idx, tile, &mut best);
    }
    best.and_then(|candidate| candidate.hit)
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

#[test]
fn blocked_goal_only_yields_to_a_passable_tie() {
    use crate::bots::{
        BotTeam,
        tests::{empty_tile, make_navmesh, push_quad_poly},
    };
    use etgold_bsp::NAV_AREA_WALKABLE as WALK;

    let mut tile = empty_tile(0, 0);
    push_quad_poly(&mut tile, 0, 0., 0., 64., 64., 0., WALK, 0.);
    let open = push_quad_poly(&mut tile, 0, 64., 0., 128., 64., 0., WALK, 64.);
    let filter = PathFilter::infantry(BotTeam::Axis, false);
    let dynamic = DynamicNavState::new();
    let mut nav = make_navmesh(vec![tile], [1, 1], vec![]);
    for dims in [[1, 1], [2, 2]] {
        nav.grid_dims = dims;
        let inside = Vec3::new(60., 32., 0.);
        let edge = Vec3::new(64., 32., 0.);
        assert_eq!(
            find_nearest_passable_poly(&nav, inside, 8., &filter, &dynamic),
            Some((open, edge, 4.))
        );
        assert_eq!(
            find_nearest_goal_poly(&nav, inside, 8., &filter, &dynamic),
            None
        );
        assert_eq!(
            find_nearest_goal_poly(&nav, edge, 8., &filter, &dynamic),
            Some((open, edge, 0.))
        );
    }
}
