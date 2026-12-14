use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap};

use etgold_bsp::{
    EgwNavMesh, NAV_AREA_LADDER, NAV_AREA_STAIR, NAV_AREA_WALKABLE, NAV_AREA_WATER, NavPoly,
    NavPolyRef,
};
use glam::Vec3;

mod nearest;

use nearest::find_nearest_goal_poly;
pub use nearest::find_nearest_passable_poly;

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
    find_routed_path_with_scratch(
        nav,
        offmesh_index,
        start,
        route_waypoints,
        goal,
        filter,
        dynamic,
        allow_partial,
        &mut AStarScratch::default(),
    )
}

/// Run all route legs, including unsuccessful probes, against one expansion allowance.
#[allow(clippy::too_many_arguments)]
pub(crate) fn find_routed_path_with_scratch(
    nav: &EgwNavMesh,
    offmesh_index: Option<&OffMeshAdjacencyIndex>,
    start: Vec3,
    route_waypoints: &[Vec3],
    goal: Vec3,
    filter: &PathFilter,
    dynamic: &DynamicNavState,
    allow_partial: bool,
    scratch: &mut AStarScratch,
) -> Option<NavPath> {
    if route_waypoints.is_empty() {
        return find_path_with_options_scratch(
            nav,
            offmesh_index,
            start,
            goal,
            filter,
            dynamic,
            allow_partial,
            scratch,
        );
    }

    let owned_offmesh = if offmesh_index.is_none() && !nav.offmesh_links.is_empty() {
        Some(OffMeshAdjacencyIndex::build(nav))
    } else {
        None
    };
    let resolved_offmesh = offmesh_index.or(owned_offmesh.as_ref());

    let mut remaining = *filter;
    let mut search = |from, to, partial| {
        if remaining.max_expansions == 0 {
            return None;
        }
        let path = find_path_with_options_scratch(
            nav,
            resolved_offmesh,
            from,
            to,
            &remaining,
            dynamic,
            partial,
            scratch,
        );
        remaining.max_expansions = remaining.max_expansions.saturating_sub(scratch.expansions);
        path
    };

    let mut cur_start = start;
    let mut waypoints = Vec::new();
    let mut corridor = Vec::new();
    let mut total_cost = 0.0;
    for &wp in route_waypoints.iter().take(MAX_ROUTED_WAYPOINTS) {
        if !wp.is_finite() || cur_start.distance_squared(wp) <= 16.0 * 16.0 {
            continue;
        }
        if let Some(leg) = search(cur_start, wp, false) {
            total_cost += leg.total_cost;
            cur_start = leg.waypoints.last().map_or(wp, |w| w.pos);
            stitch_nav_leg(&mut waypoints, &mut corridor, leg);
        }
    }

    let mut result = if corridor.is_empty() {
        search(start, goal, allow_partial)
    } else if let Some(leg) = search(cur_start, goal, allow_partial) {
        let partial = leg.partial;
        total_cost += leg.total_cost;
        stitch_nav_leg(&mut waypoints, &mut corridor, leg);
        Some(NavPath {
            waypoints,
            corridor,
            total_cost,
            partial,
            expansions: 0,
            nav_generation: dynamic.generation(),
        })
    } else {
        // Try the direct route only with the remaining allowance. If exhausted,
        // a caller accepting partial paths can continue from the last checkpoint.
        search(start, goal, allow_partial).or(allow_partial.then_some(NavPath {
            waypoints,
            corridor,
            total_cost,
            partial: true,
            expansions: 0,
            nav_generation: dynamic.generation(),
        }))
    };
    scratch.expansions = filter.max_expansions - remaining.max_expansions;
    if let Some(path) = &mut result {
        path.expansions = scratch.expansions;
    }
    result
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

#[derive(Debug, Clone, Copy)]
struct OpenNode {
    f_score: f32,
    g_score: f32,
    poly: NavPolyRef,
}

impl PartialEq for OpenNode {
    fn eq(&self, other: &Self) -> bool {
        self.f_score.to_bits() == other.f_score.to_bits()
            && self.g_score.to_bits() == other.g_score.to_bits()
            && self.poly == other.poly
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
            .then_with(|| self.g_score.total_cmp(&other.g_score))
    }
}

#[derive(Debug, Clone, Copy)]
struct ParentEntry {
    parent: NavPolyRef,
    via: StepTransition,
}

/// Reusable A* open-set and score buffers hoisted across queries to avoid per-query heap and
/// hash map allocations.
#[derive(Debug, Clone, Default)]
pub struct AStarScratch {
    open: BinaryHeap<Reverse<OpenNode>>,
    g_scores: HashMap<NavPolyRef, f32>,
    came_from: HashMap<NavPolyRef, ParentEntry>,
    // Preserve the cost of an unsuccessful search even when it yields no NavPath.
    expansions: usize,
}

impl AStarScratch {
    /// Create an empty reusable A* scratch buffer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear all search state while retaining allocated backing storage.
    pub fn clear(&mut self) {
        self.open.clear();
        self.g_scores.clear();
        self.came_from.clear();
        self.expansions = 0;
    }

    pub(crate) const fn expansions(&self) -> usize {
        self.expansions
    }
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
    let mut scratch = AStarScratch::default();
    find_path_with_options_scratch(
        nav,
        preindexed_offmesh,
        start,
        goal,
        filter,
        dynamic,
        allow_partial,
        &mut scratch,
    )
}

/// Run tiled A* + SSFA funnel pathfinding reusing caller-owned [`AStarScratch`] buffers.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn find_path_with_options_scratch(
    nav: &EgwNavMesh,
    preindexed_offmesh: Option<&OffMeshAdjacencyIndex>,
    start: Vec3,
    goal: Vec3,
    filter: &PathFilter,
    dynamic: &DynamicNavState,
    allow_partial: bool,
    scratch: &mut AStarScratch,
) -> Option<NavPath> {
    scratch.expansions = 0;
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
        scratch.expansions = 1;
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
    scratch.clear();
    let open = &mut scratch.open;
    let g_scores = &mut scratch.g_scores;
    let came_from = &mut scratch.came_from;

    let start_h = start_pos.distance(goal_pos) * h_scale;
    g_scores.insert(start_ref, 0.0);
    open.push(Reverse(OpenNode {
        f_score: start_h,
        g_score: 0.0,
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
        if current.g_score > cur_g + 1e-4 {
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
                    g_score: tentative_g,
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
                        g_score: tentative_g,
                        poly: edge.target,
                    }));
                }
            }
        }
    }

    scratch.expansions = expansions;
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

#[cfg(test)]
mod tests;
