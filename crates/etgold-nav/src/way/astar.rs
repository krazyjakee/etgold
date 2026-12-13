//! Bounded A* waypoint-graph pathfinding with reusable generation-stamped scratch buffers.

use std::cmp::Ordering;
use std::collections::{BTreeSet, BinaryHeap};

use glam::Vec3;

use super::{DEFAULT_WAY_ASTAR_EXPANSIONS, WayGraph, way_flags};

/// Traversal filter for optional waypoint-graph fallback pathfinding ([`find_way_path`]).
#[derive(Debug, Clone, PartialEq)]
pub struct WayPathFilter {
    /// Agent team bit (`way_flags::TEAM1` for Axis, `way_flags::TEAM2` for Allies, `0` = neutral).
    pub team_flag: u64,
    /// `true` when the bot is a disguised Covert Ops allowed through `INFILTRATOR` team doors.
    pub is_infiltrator: bool,
    /// `true` to permit traversing `CLOSED` waypoints/edges.
    pub allow_closed: bool,
    /// Dynamic runtime set of blocked waypoint UIDs (e.g. unbuilt bridge / intact barricade).
    pub blocked_uids: BTreeSet<u32>,
    /// Maximum A* expansions before returning a partial path.
    pub max_expansions: usize,
    /// Maximum distance when snapping `start` and `goal` onto [`WayGraph`].
    pub max_snap_distance: f32,
}

impl Default for WayPathFilter {
    fn default() -> Self {
        Self {
            team_flag: 0,
            is_infiltrator: false,
            allow_closed: false,
            blocked_uids: BTreeSet::new(),
            max_expansions: DEFAULT_WAY_ASTAR_EXPANSIONS,
            max_snap_distance: 512.0,
        }
    }
}

impl WayPathFilter {
    fn allows_flags(&self, flags: u64, uid: u32) -> bool {
        if self.blocked_uids.contains(&uid) {
            return false;
        }
        if !self.allow_closed && (flags & way_flags::CLOSED) != 0 {
            return false;
        }
        let team_bits = flags & way_flags::TEAM_ONLY;
        !(team_bits != 0
            && self.team_flag != 0
            && (team_bits & self.team_flag) == 0
            && !(self.is_infiltrator && (flags & way_flags::INFILTRATOR) != 0))
    }
}

/// Single step along a waypoint-graph fallback path returned by [`find_way_path`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WayPathNode {
    pub waypoint_index: usize,
    pub uid: u32,
    pub pos: Vec3,
    pub radius: f32,
    pub flags: u64,
    pub edge_flags: u64,
}

/// Complete or partial waypoint-graph fallback path returned by [`find_way_path`].
#[derive(Debug, Clone, PartialEq)]
pub struct WayPath {
    pub nodes: Vec<WayPathNode>,
    pub total_cost: f32,
    pub partial: bool,
    pub expansions: usize,
}

#[derive(Debug, Clone, Copy)]
struct WayOpenEntry {
    index: usize,
    f_score: f32,
    g_score: f32,
}

impl PartialEq for WayOpenEntry {
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index && self.f_score.to_bits() == other.f_score.to_bits()
    }
}
impl Eq for WayOpenEntry {}

impl Ord for WayOpenEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .f_score
            .total_cmp(&self.f_score)
            .then_with(|| other.g_score.total_cmp(&self.g_score))
            .then_with(|| other.index.cmp(&self.index))
    }
}

impl PartialOrd for WayOpenEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct WayNodeState {
    seen_stamp: u32,
    closed_stamp: u32,
    g_score: f32,
    parent: Option<(usize, u64)>,
}

/// Reusable generation-stamped scratch buffers for [`find_way_path_with_scratch`].
///
/// Reusing one [`WaySearchScratch`] across repeated `.way` A* queries eliminates per-query `O(V)`
/// allocations for `g_score`, `parent`, `closed`, and the open priority queue.
#[derive(Debug, Clone, Default)]
pub struct WaySearchScratch {
    nodes: Vec<WayNodeState>,
    open: BinaryHeap<WayOpenEntry>,
    stamp: u32,
}

impl WaySearchScratch {
    /// Create an empty scratch buffer with no initial heap allocation.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn begin(&mut self, len: usize) -> u32 {
        self.open.clear();
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            for node in &mut self.nodes {
                node.seen_stamp = 0;
                node.closed_stamp = 0;
            }
            self.stamp = 1;
        }
        if self.nodes.len() < len {
            self.nodes.resize(len, WayNodeState::default());
        }
        self.stamp
    }
}

/// Optional bounded A* pathfinder operating directly over an Omni-Bot [`WayGraph`] for niche
/// custom maps (trick-jump courses, complex multi-lift maps) where `.way` links govern traversal.
///
/// For repeated queries against the same graph, prefer [`find_way_path_with_scratch`] to avoid
/// per-query `O(V)` scratch allocations.
#[must_use]
pub fn find_way_path(
    way: &WayGraph,
    start: Vec3,
    goal: Vec3,
    filter: &WayPathFilter,
) -> Option<WayPath> {
    let mut scratch = WaySearchScratch::new();
    find_way_path_with_scratch(way, start, goal, filter, &mut scratch)
}

/// Bounded A* pathfinder over [`WayGraph`] reusing caller-owned generation-stamped `scratch`
/// buffers so repeated queries allocate zero per-query `O(V)` working arrays.
#[must_use]
pub fn find_way_path_with_scratch(
    way: &WayGraph,
    start: Vec3,
    goal: Vec3,
    filter: &WayPathFilter,
    scratch: &mut WaySearchScratch,
) -> Option<WayPath> {
    if way.waypoints.is_empty() || !start.is_finite() || !goal.is_finite() {
        return None;
    }
    let start_idx = find_nearest_passable_waypoint(way, start, filter)?;
    let goal_idx = find_nearest_passable_waypoint(way, goal, filter)?;
    let goal_pos = way.waypoints[goal_idx].position;

    let n = way.waypoints.len();
    let stamp = scratch.begin(n);

    scratch.nodes[start_idx] = WayNodeState {
        seen_stamp: stamp,
        closed_stamp: 0,
        g_score: 0.0,
        parent: None,
    };
    scratch.open.push(WayOpenEntry {
        index: start_idx,
        f_score: way.waypoints[start_idx].position.distance(goal_pos) * 0.5,
        g_score: 0.0,
    });

    let max_exp = filter.max_expansions.max(1);
    let mut expansions = 0usize;
    let mut best_idx = start_idx;
    let mut best_goal_dist_sq = way.waypoints[start_idx].position.distance_squared(goal_pos);
    let mut reached_goal = start_idx == goal_idx;

    while let Some(cur) = scratch.open.pop() {
        if cur.index == goal_idx {
            reached_goal = true;
            best_idx = cur.index;
            break;
        }
        if scratch.nodes[cur.index].closed_stamp == stamp {
            continue;
        }
        scratch.nodes[cur.index].closed_stamp = stamp;
        let cur_g = scratch.nodes[cur.index].g_score;
        expansions += 1;

        let cur_wp = &way.waypoints[cur.index];
        let d_goal_sq = cur_wp.position.distance_squared(goal_pos);
        if d_goal_sq < best_goal_dist_sq {
            best_goal_dist_sq = d_goal_sq;
            best_idx = cur.index;
        }
        if expansions >= max_exp {
            break;
        }

        for conn in &cur_wp.connections {
            let nb_idx = conn.target_index as usize;
            if nb_idx >= n || scratch.nodes[nb_idx].closed_stamp == stamp {
                continue;
            }
            let nb = &way.waypoints[nb_idx];
            let edge_flags = u64::from(conn.flags);
            if !filter.allows_flags(nb.flags | edge_flags, nb.uid) {
                continue;
            }
            let dist = cur_wp.position.distance(nb.position).max(1.0);
            let step_cost = dist * way_edge_cost_multiplier(nb.flags | edge_flags);
            let cand_g = cur_g + step_cost;
            let nb_state = &scratch.nodes[nb_idx];
            let prev_g = if nb_state.seen_stamp == stamp {
                nb_state.g_score
            } else {
                f32::INFINITY
            };
            if cand_g < prev_g {
                scratch.nodes[nb_idx] = WayNodeState {
                    seen_stamp: stamp,
                    closed_stamp: 0,
                    g_score: cand_g,
                    parent: Some((cur.index, edge_flags)),
                };
                let h = nb.position.distance(goal_pos) * 0.5;
                scratch.open.push(WayOpenEntry {
                    index: nb_idx,
                    f_score: cand_g + h,
                    g_score: cand_g,
                });
            }
        }
    }

    let end_idx = if reached_goal { goal_idx } else { best_idx };
    let mut rev_nodes = Vec::new();
    let mut cursor = end_idx;
    let mut guard = 0usize;
    loop {
        let wp = &way.waypoints[cursor];
        let state = scratch.nodes[cursor];
        let (prev, edge_flags) = if state.seen_stamp == stamp {
            match state.parent {
                Some((p, ef)) => (Some(p), ef),
                None => (None, 0),
            }
        } else {
            (None, 0)
        };
        rev_nodes.push(WayPathNode {
            waypoint_index: cursor,
            uid: wp.uid,
            pos: wp.position,
            radius: wp.radius,
            flags: wp.flags,
            edge_flags,
        });
        guard += 1;
        if cursor == start_idx || guard > n {
            break;
        }
        let Some(p) = prev else {
            break;
        };
        cursor = p;
    }
    rev_nodes.reverse();

    let total_cost = if scratch.nodes[end_idx].seen_stamp == stamp {
        scratch.nodes[end_idx].g_score
    } else {
        f32::INFINITY
    };

    Some(WayPath {
        nodes: rev_nodes,
        total_cost,
        partial: !reached_goal,
        expansions,
    })
}

fn find_nearest_passable_waypoint(
    way: &WayGraph,
    pos: Vec3,
    filter: &WayPathFilter,
) -> Option<usize> {
    let max_d = filter.max_snap_distance;
    if !max_d.is_finite() || max_d < 0.0 {
        return None;
    }
    let mut best: Option<usize> = None;
    let mut best_sq = max_d * max_d;
    for (idx, wp) in way.waypoints.iter().enumerate() {
        let d_sq = pos.distance_squared(wp.position);
        if !(d_sq <= best_sq && (best.is_none() || d_sq < best_sq)) {
            continue;
        }
        if !filter.allows_flags(wp.flags, wp.uid) {
            continue;
        }
        best_sq = d_sq;
        best = Some(idx);
    }
    best
}

fn way_edge_cost_multiplier(flags: u64) -> f32 {
    if (flags & way_flags::TELEPORT) != 0 {
        return 0.5;
    }
    let mut cost: f32 = if (flags & way_flags::SPRINT) != 0 {
        0.95
    } else {
        1.0
    };
    if (flags & way_flags::JUMP) != 0 {
        cost = cost.max(1.3);
    }
    if (flags & way_flags::CROUCH) != 0 {
        cost = cost.max(1.4);
    }
    if (flags & way_flags::PATHTHROUGH) != 0 {
        cost = cost.max(1.5);
    }
    if (flags & way_flags::DOUBLEJUMP) != 0 {
        cost = cost.max(1.6);
    }
    if (flags & way_flags::CLIMB) != 0 {
        cost = cost.max(2.0);
    }
    if (flags & way_flags::PRONE) != 0 {
        cost = cost.max(2.2);
    }
    if (flags & way_flags::WATER) != 0 {
        cost = cost.max(3.0);
    }
    cost
}
