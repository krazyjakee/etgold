use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap};

use etgold_bsp::{
    EgwNavMesh, NAV_AREA_LADDER, NAV_AREA_STAIR, NAV_AREA_WALKABLE, NAV_AREA_WATER, NavPoly,
    NavPolyRef, NavTile, aabb_distance_squared,
};
use glam::Vec3;

use super::filter::{DynamicNavState, NavPath, NavWaypoint, PathFilter};
use super::funnel::{
    CorridorStep, StepTransition, orient_portal_for_travel, smooth_corridor_with_funnel,
};

#[derive(Debug, Clone, Copy)]
struct OffMeshEdge {
    target: NavPolyRef,
    link_idx: usize,
    entry: Vec3,
    exit: Vec3,
    area_flags: u32,
}

/// Pre-indexed outgoing off-mesh link adjacency built once per navmesh load so A* queries never
/// allocate or rebuild the index on every path request.
#[derive(Debug, Clone, Default)]
pub struct OffMeshAdjacencyIndex {
    adj: HashMap<NavPolyRef, Vec<OffMeshEdge>>,
}

impl OffMeshAdjacencyIndex {
    /// Build an outgoing off-mesh adjacency index for all linked endpoints in `nav`.
    #[must_use]
    pub fn build(nav: &EgwNavMesh) -> Self {
        if nav.offmesh_links.is_empty() {
            return Self::default();
        }
        let mut adj: HashMap<NavPolyRef, Vec<OffMeshEdge>> = HashMap::new();
        for (link_idx, link) in nav.offmesh_links.iter().enumerate() {
            if let (Some(sp), Some(ep)) = (link.start_poly, link.end_poly) {
                adj.entry(sp).or_default().push(OffMeshEdge {
                    target: ep,
                    link_idx,
                    entry: link.start,
                    exit: link.end,
                    area_flags: link.area_flags,
                });
                if link.bidirectional {
                    adj.entry(ep).or_default().push(OffMeshEdge {
                        target: sp,
                        link_idx,
                        entry: link.end,
                        exit: link.start,
                        area_flags: link.area_flags,
                    });
                }
            }
        }
        Self { adj }
    }

    #[inline]
    fn edges_from(&self, poly: NavPolyRef) -> Option<&[OffMeshEdge]> {
        self.adj.get(&poly).map(Vec::as_slice)
    }
}

/// Coarse terrain cells can hide a cliff between two individually walkable surfaces.
/// Use the baked centres, since snapped endpoints can be arbitrarily close to a portal.
/// Leave authored traversal links, stairs and changes of medium to their own rules.
fn terrain_cost(from: &NavPoly, to: &NavPoly, step: f32) -> Option<f32> {
    if (from.area_flags | to.area_flags) & (NAV_AREA_WATER | NAV_AREA_LADDER | NAV_AREA_STAIR) != 0
    {
        return Some(1.0);
    }
    let delta = to.center - from.center;
    let rise = (delta.z.abs() - step - 0.5).max(0.0);
    let run = delta.truncate().length();
    // The bake uses a minimum vertical normal of 0.7 (a rise/run of about 1.02).
    if rise > run * 1.02
        || (to.normal.length_squared() > 0.01 && to.normal.z < etgold_nav::DEFAULT_MIN_WALK_NORMAL)
    {
        return None;
    }
    // Prefer a longer contour route to sustained climbs above about 25 degrees. Also
    // account for cross-slopes where the centre-to-centre height change can be small.
    let grade = rise / run.max(1.0);
    let slope = if to.normal.z > 0.0 {
        (0.91 - to.normal.z).max(0.0) * 3.0
    } else {
        0.0
    };
    Some(1.0 + (grade - 0.45).max(slope) * 5.0)
}

/// Find a complete, funnel-smoothed path from `start` to `goal` over `nav`.
///
/// Returns `None` if `start`/`goal` are non-finite, `nav` is empty, no valid start/goal polygons
/// exist within `filter.max_snap_distance`, or the goal is unreachable (or blocked by dynamic
/// gates / budget limits).
#[must_use]
pub fn find_path(
    nav: &EgwNavMesh,
    start: Vec3,
    goal: Vec3,
    filter: &PathFilter,
    dynamic: &DynamicNavState,
) -> Option<NavPath> {
    find_path_with_options(nav, None, start, goal, filter, dynamic, false)
}

/// Find a funnel-smoothed path from `start` to `goal`, falling back to a partial path (`partial =
/// true`) toward the closest reachable polygon when the goal is unreachable or `max_expansions`
/// is reached.
#[must_use]
pub fn find_path_allowing_partial(
    nav: &EgwNavMesh,
    start: Vec3,
    goal: Vec3,
    filter: &PathFilter,
    dynamic: &DynamicNavState,
) -> Option<NavPath> {
    find_path_with_options(nav, None, start, goal, filter, dynamic, true)
}

/// Maximum intermediate `ROUTE` waypoints chained in one multi-segment [`find_routed_path`] query.
const MAX_ROUTED_WAYPOINTS: usize = 16;

/// Same as [`find_path_allowing_partial`], reusing a pre-built [`OffMeshAdjacencyIndex`] to
/// eliminate per-query `HashMap` allocations.
#[must_use]
pub fn find_path_allowing_partial_with_index(
    nav: &EgwNavMesh,
    offmesh_index: &OffMeshAdjacencyIndex,
    start: Vec3,
    goal: Vec3,
    filter: &PathFilter,
    dynamic: &DynamicNavState,
) -> Option<NavPath> {
    find_path_with_options(nav, Some(offmesh_index), start, goal, filter, dynamic, true)
}

/// Find a multi-segment funnel-smoothed `ENAV1` A* path from `start` through intermediate
/// flanking `route_waypoints` to `goal` (Omni-Bot `ROUTE` integration).
///
/// Unreachable intermediate waypoints (e.g. blocked by a closed dynamic gate) are skipped, and if
/// stitching fails or `route_waypoints` is empty this falls back cleanly to direct `start -> goal`
/// pathfinding without exceeding `filter.max_expansions`.
#[must_use]
pub fn find_routed_path(
    nav: &EgwNavMesh,
    start: Vec3,
    route_waypoints: &[Vec3],
    goal: Vec3,
    filter: &PathFilter,
    dynamic: &DynamicNavState,
    allow_partial: bool,
) -> Option<NavPath> {
    find_routed_path_with_index(
        nav,
        None,
        start,
        route_waypoints,
        goal,
        filter,
        dynamic,
        allow_partial,
    )
}

/// Same as [`find_routed_path`], reusing an optional pre-built [`OffMeshAdjacencyIndex`].
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn find_routed_path_with_index(
    nav: &EgwNavMesh,
    offmesh_index: Option<&OffMeshAdjacencyIndex>,
    start: Vec3,
    route_waypoints: &[Vec3],
    goal: Vec3,
    filter: &PathFilter,
    dynamic: &DynamicNavState,
    allow_partial: bool,
) -> Option<NavPath> {
    if route_waypoints.is_empty() {
        return find_path_with_options(
            nav,
            offmesh_index,
            start,
            goal,
            filter,
            dynamic,
            allow_partial,
        );
    }

    let owned_offmesh = if offmesh_index.is_none() && !nav.offmesh_links.is_empty() {
        Some(OffMeshAdjacencyIndex::build(nav))
    } else {
        None
    };
    let resolved_offmesh = offmesh_index.or(owned_offmesh.as_ref());

    let mut remaining_expansions = filter.max_expansions;
    let mut cur_start = start;
    let mut waypoints: Vec<NavWaypoint> = Vec::new();
    let mut corridor: Vec<NavPolyRef> = Vec::new();
    let mut total_cost = 0.0f32;
    let mut total_expansions = 0usize;
    let mut any_intermediate = false;

    for &wp in route_waypoints.iter().take(MAX_ROUTED_WAYPOINTS) {
        if !wp.is_finite() || cur_start.distance_squared(wp) <= 16.0 * 16.0 {
            continue;
        }
        if remaining_expansions == 0 {
            break;
        }
        let mut leg_filter = *filter;
        leg_filter.max_expansions = remaining_expansions;
        if let Some(leg) = find_path_with_options(
            nav,
            resolved_offmesh,
            cur_start,
            wp,
            &leg_filter,
            dynamic,
            false,
        ) {
            remaining_expansions = remaining_expansions.saturating_sub(leg.expansions);
            total_expansions += leg.expansions;
            total_cost += leg.total_cost;
            cur_start = leg.waypoints.last().map_or(wp, |w| w.pos);
            stitch_nav_leg(&mut waypoints, &mut corridor, leg);
            any_intermediate = true;
        }
    }

    if !any_intermediate {
        return find_path_with_options(
            nav,
            resolved_offmesh,
            start,
            goal,
            filter,
            dynamic,
            allow_partial,
        );
    }

    if remaining_expansions > 0 {
        let mut final_filter = *filter;
        final_filter.max_expansions = remaining_expansions;
        if let Some(final_leg) = find_path_with_options(
            nav,
            resolved_offmesh,
            cur_start,
            goal,
            &final_filter,
            dynamic,
            allow_partial,
        ) {
            let partial = final_leg.partial;
            total_expansions += final_leg.expansions;
            total_cost += final_leg.total_cost;
            stitch_nav_leg(&mut waypoints, &mut corridor, final_leg);
            return Some(NavPath {
                waypoints,
                corridor,
                total_cost,
                partial,
                expansions: total_expansions,
                nav_generation: dynamic.generation(),
            });
        }
    }

    // Fallback to direct start -> goal if the final leg from the flank waypoint failed.
    find_path_with_options(
        nav,
        resolved_offmesh,
        start,
        goal,
        filter,
        dynamic,
        allow_partial,
    )
}

fn stitch_nav_leg(
    out_waypoints: &mut Vec<NavWaypoint>,
    out_corridor: &mut Vec<NavPolyRef>,
    leg: NavPath,
) {
    for wp in leg.waypoints {
        let dup = out_waypoints
            .last()
            .is_some_and(|prev| prev.pos.distance_squared(wp.pos) <= 1.0);
        if !dup {
            out_waypoints.push(wp);
        }
    }
    for poly in leg.corridor {
        if out_corridor.last() != Some(&poly) {
            out_corridor.push(poly);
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

    for (tile_idx, tile) in nav.tiles.iter().enumerate() {
        if tile.polys.is_empty() {
            continue;
        }
        let tile_dist_sq = aabb_distance_squared(pos, tile.mins, tile.maxs);
        if tile_dist_sq > max_dist_sq || tile_dist_sq > best_score {
            continue;
        }
        let Ok(tile_u16) = u16::try_from(tile_idx) else {
            break;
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
            if poly_dist_sq > max_dist_sq || poly_dist_sq > best_score {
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
            if best.is_none() || weighted_score < best_score {
                best_score = weighted_score;
                best = Some((poly_ref, closest, dist_sq.sqrt()));
            }
        }
    }

    best
}

/// Snap a path goal to the nearest polygon on `nav` within `max_dist`, returning `None` if the
/// closest polygon is impassable under `filter` (so goals inside narrow alleys, roofs, or closed
/// gates never silently snap backward onto an adjacent passable polygon).
fn find_nearest_goal_poly(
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

    for (tile_idx, tile) in nav.tiles.iter().enumerate() {
        if tile.polys.is_empty() {
            continue;
        }
        let tile_dist_sq = aabb_distance_squared(pos, tile.mins, tile.maxs);
        if tile_dist_sq > max_dist_sq || tile_dist_sq > best_score + TIE_EPS_SQ {
            continue;
        }
        let Ok(tile_u16) = u16::try_from(tile_idx) else {
            break;
        };
        for (poly_idx, poly) in tile.polys.iter().enumerate() {
            let Ok(poly_u16) = u16::try_from(poly_idx) else {
                break;
            };
            let poly_dist_sq = aabb_distance_squared(pos, poly.mins, poly.maxs);
            if poly_dist_sq > max_dist_sq || poly_dist_sq > best_score + TIE_EPS_SQ {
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
            let closer = weighted_score + TIE_EPS_SQ < best_score;
            let tied = (weighted_score - best_score).abs() <= TIE_EPS_SQ;
            let better = best.is_none_or(|(_, _, _, bp)| closer || (tied && passable && !bp));
            if better {
                best_score = weighted_score;
                best = Some((poly_ref, closest, dist_sq.sqrt(), passable));
            }
        }
    }

    best.and_then(|(poly_ref, closest, dist, passable)| {
        passable.then_some((poly_ref, closest, dist))
    })
}

#[derive(Debug, Clone, Copy)]
struct OpenNode {
    f_score: f32,
    poly: NavPolyRef,
}

impl PartialEq for OpenNode {
    fn eq(&self, other: &Self) -> bool {
        self.f_score.to_bits() == other.f_score.to_bits() && self.poly == other.poly
    }
}

impl Eq for OpenNode {}

impl PartialOrd for OpenNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OpenNode {
    fn cmp(&self, other: &Self) -> Ordering {
        self.f_score
            .total_cmp(&other.f_score)
            .then_with(|| self.poly.cmp(&other.poly))
    }
}

#[derive(Debug, Clone, Copy)]
struct ParentEntry {
    parent: NavPolyRef,
    via: StepTransition,
}

fn find_path_with_options(
    nav: &EgwNavMesh,
    preindexed_offmesh: Option<&OffMeshAdjacencyIndex>,
    start: Vec3,
    goal: Vec3,
    filter: &PathFilter,
    dynamic: &DynamicNavState,
    allow_partial: bool,
) -> Option<NavPath> {
    if !start.is_finite()
        || !goal.is_finite()
        || !filter.min_clearance.is_finite()
        || !filter.max_snap_distance.is_finite()
        || filter.max_snap_distance < 0.0
        || filter.max_expansions == 0
        || nav.tiles.is_empty()
    {
        return None;
    }

    let (start_ref, start_pos, _) =
        find_nearest_passable_poly(nav, start, filter.max_snap_distance, filter, dynamic)?;
    // Pure watercraft (`include_areas == NAV_AREA_WATER`) intentionally snap inland objectives
    // onto the nearest navigable shoreline water polygon so boats sail to the closest landing
    // beach instead of failing on the land polygon under the objective.
    let goal_hit = if filter.include_areas == NAV_AREA_WATER {
        find_nearest_passable_poly(nav, goal, filter.max_snap_distance, filter, dynamic)
    } else {
        find_nearest_goal_poly(nav, goal, filter.max_snap_distance, filter, dynamic)
    };
    let (goal_ref, goal_pos) = match goal_hit {
        Some((gref, gpos, _)) => (Some(gref), gpos),
        None if allow_partial => (None, goal),
        None => return None,
    };

    let (_, start_poly) = nav.get_poly(start_ref)?;
    if goal_ref == Some(start_ref) {
        let mut waypoints = Vec::with_capacity(2);
        waypoints.push(NavWaypoint {
            pos: start_pos,
            area_flags: start_poly.area_flags,
            poly: Some(start_ref),
            offmesh_link: None,
            is_offmesh_exit: false,
        });
        if start_pos.distance_squared(goal_pos) > 1.0 {
            waypoints.push(NavWaypoint {
                pos: goal_pos,
                area_flags: start_poly.area_flags,
                poly: Some(start_ref),
                offmesh_link: None,
                is_offmesh_exit: false,
            });
        }
        return Some(NavPath {
            waypoints,
            corridor: vec![start_ref],
            total_cost: start_pos.distance(goal_pos)
                * filter.costs.multiplier(start_poly.area_flags),
            partial: false,
            expansions: 1,
            nav_generation: dynamic.generation(),
        });
    }

    let owned_offmesh = if preindexed_offmesh.is_none() && !nav.offmesh_links.is_empty() {
        Some(OffMeshAdjacencyIndex::build(nav))
    } else {
        None
    };
    let offmesh_index = preindexed_offmesh.or(owned_offmesh.as_ref());

    let h_scale = filter.costs.min_admissible_scale();
    let mut open: BinaryHeap<Reverse<OpenNode>> = BinaryHeap::new();
    let mut g_scores: HashMap<NavPolyRef, f32> = HashMap::new();
    let mut came_from: HashMap<NavPolyRef, ParentEntry> = HashMap::new();

    let start_h = start_pos.distance(goal_pos) * h_scale;
    g_scores.insert(start_ref, 0.0);
    open.push(Reverse(OpenNode {
        f_score: start_h,
        poly: start_ref,
    }));

    let mut best_partial = start_ref;
    let mut best_partial_h = start_h;
    let mut expansions = 0usize;
    let mut reached_goal = false;

    while let Some(Reverse(current)) = open.pop() {
        let cur_g = match g_scores.get(&current.poly) {
            Some(&g) => g,
            None => continue,
        };
        if current.f_score > cur_g + start_h + 1e7 {
            continue;
        }

        if goal_ref == Some(current.poly) {
            reached_goal = true;
            break;
        }

        if expansions >= filter.max_expansions {
            break;
        }
        expansions += 1;

        let Some((_, cur_poly)) = nav.get_poly(current.poly) else {
            continue;
        };
        let cur_pos = if current.poly == start_ref {
            start_pos
        } else {
            cur_poly.center
        };

        // Expand intra-tile and cross-tile portal links.
        for link in nav.poly_links(current.poly) {
            let Some((_, next_poly)) = nav.get_poly(link.target) else {
                continue;
            };
            if !filter.allows_poly(next_poly, link.target, dynamic) {
                continue;
            }
            if !link.portal_left.is_finite() || !link.portal_right.is_finite() {
                continue;
            }
            let next_pos = if goal_ref == Some(link.target) {
                goal_pos
            } else {
                next_poly.center
            };
            let Some(terrain) = terrain_cost(cur_poly, next_poly, nav.max_step_height) else {
                continue;
            };
            let step_dist = cur_pos.distance(next_pos);
            let step_cost = step_dist * filter.costs.multiplier(next_poly.area_flags) * terrain;
            let tentative_g = cur_g + step_cost;

            if g_scores
                .get(&link.target)
                .is_none_or(|&prev_g| tentative_g + 1e-4 < prev_g)
            {
                let h = next_pos.distance(goal_pos) * h_scale;
                if h < best_partial_h {
                    best_partial_h = h;
                    best_partial = link.target;
                }
                g_scores.insert(link.target, tentative_g);
                let (portal_left, portal_right) = orient_portal_for_travel(
                    cur_poly.center,
                    next_poly.center,
                    link.portal_left,
                    link.portal_right,
                );
                came_from.insert(
                    link.target,
                    ParentEntry {
                        parent: current.poly,
                        via: StepTransition::Portal {
                            left: portal_left,
                            right: portal_right,
                        },
                    },
                );
                open.push(Reverse(OpenNode {
                    f_score: tentative_g + h,
                    poly: link.target,
                }));
            }
        }

        // Expand off-mesh traversal links (ladders, drops, jump pads, doors).
        if let Some(edges) = offmesh_index.and_then(|idx| idx.edges_from(current.poly)) {
            for &edge in edges {
                let Some(link) = nav.offmesh_links.get(edge.link_idx) else {
                    continue;
                };
                if !filter.allows_offmesh(link, edge.link_idx, dynamic) {
                    continue;
                }
                let Some((_, next_poly)) = nav.get_poly(edge.target) else {
                    continue;
                };
                if !filter.allows_poly(next_poly, edge.target, dynamic) {
                    continue;
                }
                let next_pos = if goal_ref == Some(edge.target) {
                    goal_pos
                } else {
                    next_poly.center
                };
                let entry_dist = cur_pos.distance(edge.entry);
                let link_dist = edge.entry.distance(edge.exit);
                let exit_dist = edge.exit.distance(next_pos);
                let step_cost = entry_dist * filter.costs.multiplier(cur_poly.area_flags)
                    + link_dist * filter.costs.multiplier(edge.area_flags)
                    + exit_dist * filter.costs.multiplier(next_poly.area_flags);
                let tentative_g = cur_g + step_cost;

                if g_scores
                    .get(&edge.target)
                    .is_none_or(|&prev_g| tentative_g + 1e-4 < prev_g)
                {
                    let h = next_pos.distance(goal_pos) * h_scale;
                    if h < best_partial_h {
                        best_partial_h = h;
                        best_partial = edge.target;
                    }
                    g_scores.insert(edge.target, tentative_g);
                    came_from.insert(
                        edge.target,
                        ParentEntry {
                            parent: current.poly,
                            via: StepTransition::OffMesh {
                                link_idx: edge.link_idx,
                                entry: edge.entry,
                                exit: edge.exit,
                                area_flags: edge.area_flags,
                            },
                        },
                    );
                    open.push(Reverse(OpenNode {
                        f_score: tentative_g + h,
                        poly: edge.target,
                    }));
                }
            }
        }
    }

    if !reached_goal && !allow_partial {
        return None;
    }

    let end_ref = if reached_goal {
        goal_ref?
    } else {
        best_partial
    };
    let end_pos = if reached_goal {
        goal_pos
    } else {
        nav.get_poly(end_ref)?.1.center
    };
    let total_cost = g_scores.get(&end_ref).copied().unwrap_or(0.0);

    // Reconstruct corridor steps in start -> end order.
    let mut steps_rev: Vec<CorridorStep> = Vec::new();
    let mut cur = end_ref;
    let mut guard = 0usize;
    let max_steps = g_scores.len().saturating_add(1);
    loop {
        let area_flags = nav
            .get_poly(cur)
            .map_or(NAV_AREA_WALKABLE, |(_, p)| p.area_flags);
        if let Some(&entry) = came_from.get(&cur) {
            steps_rev.push(CorridorStep {
                poly: cur,
                area_flags,
                via: entry.via,
            });
            cur = entry.parent;
        } else {
            steps_rev.push(CorridorStep {
                poly: cur,
                area_flags,
                via: StepTransition::Start,
            });
            break;
        }
        guard += 1;
        if guard > max_steps {
            return None;
        }
    }
    steps_rev.reverse();

    let corridor: Vec<NavPolyRef> = steps_rev.iter().map(|s| s.poly).collect();
    let waypoints = smooth_corridor_with_funnel(&steps_rev, start_pos, end_pos);

    Some(NavPath {
        waypoints,
        corridor,
        total_cost,
        partial: !reached_goal,
        expansions,
        nav_generation: dynamic.generation(),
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

#[cfg(test)]
mod routed_tests {
    use etgold_bsp::{ENAV_FORMAT_VERSION, NavLink};

    use super::*;
    use crate::bots::path::{BotTeam, DynamicGateKind};

    /// Build a 2x2 grid of 128x128 walkable quads (`(0,0)`, `(1,0)`, `(0,1)`, `(1,1)`):
    /// - Poly 0: `[0..128, 0..128]` (start)
    /// - Poly 1: `[128..256, 0..128]` (south direct lane)
    /// - Poly 2: `[0..128, 128..256]` (north flank lane)
    /// - Poly 3: `[128..256, 128..256]` (north-east goal)
    fn build_two_lane_navmesh() -> EgwNavMesh {
        let verts = vec![
            Vec3::new(0.0, 0.0, 0.0),     // 0
            Vec3::new(128.0, 0.0, 0.0),   // 1
            Vec3::new(256.0, 0.0, 0.0),   // 2
            Vec3::new(0.0, 128.0, 0.0),   // 3
            Vec3::new(128.0, 128.0, 0.0), // 4
            Vec3::new(256.0, 128.0, 0.0), // 5
            Vec3::new(0.0, 256.0, 0.0),   // 6
            Vec3::new(128.0, 256.0, 0.0), // 7
            Vec3::new(256.0, 256.0, 0.0), // 8
        ];
        let p0 = NavPolyRef::new(0, 0);
        let p1 = NavPolyRef::new(0, 1);
        let p2 = NavPolyRef::new(0, 2);
        let p3 = NavPolyRef::new(0, 3);
        let links = vec![
            // poly 0 -> 1, 2
            NavLink {
                target: p1,
                edge: 1,
                portal_left: verts[4],
                portal_right: verts[1],
            },
            NavLink {
                target: p2,
                edge: 2,
                portal_left: verts[3],
                portal_right: verts[4],
            },
            // poly 1 -> 0, 3
            NavLink {
                target: p0,
                edge: 3,
                portal_left: verts[1],
                portal_right: verts[4],
            },
            NavLink {
                target: p3,
                edge: 2,
                portal_left: verts[4],
                portal_right: verts[5],
            },
            // poly 2 -> 0, 3
            NavLink {
                target: p0,
                edge: 0,
                portal_left: verts[4],
                portal_right: verts[3],
            },
            NavLink {
                target: p3,
                edge: 1,
                portal_left: verts[7],
                portal_right: verts[4],
            },
            // poly 3 -> 1, 2
            NavLink {
                target: p1,
                edge: 0,
                portal_left: verts[5],
                portal_right: verts[4],
            },
            NavLink {
                target: p2,
                edge: 3,
                portal_left: verts[4],
                portal_right: verts[7],
            },
        ];
        let make_poly = |vs: [u16; 4], mins: Vec3, maxs: Vec3, first_link: u32| NavPoly {
            verts: vs.to_vec(),
            mins,
            maxs,
            center: (mins + maxs) * 0.5,
            normal: Vec3::Z,
            area_flags: NAV_AREA_WALKABLE,
            clearance_radius: 48.0,
            first_link,
            link_count: 2,
        };
        let polys = vec![
            make_poly([0, 1, 4, 3], Vec3::ZERO, Vec3::new(128.0, 128.0, 0.0), 0),
            make_poly(
                [1, 2, 5, 4],
                Vec3::new(128.0, 0.0, 0.0),
                Vec3::new(256.0, 128.0, 0.0),
                2,
            ),
            make_poly(
                [3, 4, 7, 6],
                Vec3::new(0.0, 128.0, 0.0),
                Vec3::new(128.0, 256.0, 0.0),
                4,
            ),
            make_poly(
                [4, 5, 8, 7],
                Vec3::new(128.0, 128.0, 0.0),
                Vec3::new(256.0, 256.0, 0.0),
                6,
            ),
        ];
        EgwNavMesh {
            version: ENAV_FORMAT_VERSION,
            origin_xy: [0.0, 0.0],
            tile_size: 256.0,
            grid_dims: [1, 1],
            agent_radius: 18.0,
            agent_height: 72.0,
            agent_crouch_height: 48.0,
            max_step_height: 18.0,
            world_mins: Vec3::ZERO,
            world_maxs: Vec3::new(256.0, 256.0, 64.0),
            tiles: vec![NavTile {
                tx: 0,
                ty: 0,
                mins: Vec3::ZERO,
                maxs: Vec3::new(256.0, 256.0, 64.0),
                verts,
                polys,
                links,
            }],
            offmesh_links: Vec::new(),
        }
    }

    #[test]
    fn infantry_prefers_a_longer_flat_route_to_a_steep_hillside() {
        let mut nav = build_two_lane_navmesh();
        nav.tiles[0].polys[1].normal = Vec3::new(-0.6, 0.0, 0.8);
        let path = find_path(
            &nav,
            Vec3::new(96.0, 32.0, 0.0),
            Vec3::new(224.0, 160.0, 0.0),
            &PathFilter::infantry(BotTeam::Allies, false),
            &DynamicNavState::new(),
        )
        .expect("flat detour");
        assert!(path.corridor.contains(&NavPolyRef::new(0, 2)));
        assert!(!path.corridor.contains(&NavPolyRef::new(0, 1)));
    }

    #[test]
    fn routed_astar_follows_flank_waypoints_and_falls_back_when_gate_closes() {
        let nav = build_two_lane_navmesh();
        let filter = PathFilter::infantry(BotTeam::Allies, false);
        let mut dyn_nav = DynamicNavState::new();

        let start = Vec3::new(32.0, 32.0, 0.0);
        let goal = Vec3::new(224.0, 224.0, 0.0);
        let south_flank = Vec3::new(224.0, 32.0, 0.0);
        let north_flank = Vec3::new(32.0, 224.0, 0.0);

        let via_south =
            find_routed_path(&nav, start, &[south_flank], goal, &filter, &dyn_nav, false)
                .expect("south routed path");
        assert!(via_south.corridor.contains(&NavPolyRef::new(0, 1)));
        assert!(!via_south.corridor.contains(&NavPolyRef::new(0, 2)));

        let via_north =
            find_routed_path(&nav, start, &[north_flank], goal, &filter, &dyn_nav, false)
                .expect("north routed path");
        assert!(via_north.corridor.contains(&NavPolyRef::new(0, 2)));
        assert!(!via_north.corridor.contains(&NavPolyRef::new(0, 1)));

        // Close dynamic gate on north flank (poly 2): routed A* falls back cleanly via poly 1.
        dyn_nav.set_poly_gate(
            NavPolyRef::new(0, 2),
            DynamicGateKind::ExplosiveBarricade { destroyed: false },
        );
        let fallback =
            find_routed_path(&nav, start, &[north_flank], goal, &filter, &dyn_nav, false)
                .expect("fallback direct path");
        assert!(!fallback.partial);
        assert!(fallback.corridor.contains(&NavPolyRef::new(0, 1)));
        assert!(!fallback.corridor.contains(&NavPolyRef::new(0, 2)));
    }
}
