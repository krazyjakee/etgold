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

/// Optional bounded A* pathfinder operating directly over an Omni-Bot [`WayGraph`] for niche
/// custom maps (trick-jump courses, complex multi-lift maps) where `.way` links govern traversal.
#[must_use]
pub fn find_way_path(
    way: &WayGraph,
    start: Vec3,
    goal: Vec3,
    filter: &WayPathFilter,
) -> Option<WayPath> {
    if way.waypoints.is_empty() || !start.is_finite() || !goal.is_finite() {
        return None;
    }
    let nearest = |pos| {
        way.nearest_matching(pos, filter.max_snap_distance, |wp| {
            filter.allows_flags(wp.flags, wp.uid)
        })
    };
    let (start_idx, _) = nearest(start)?;
    let (goal_idx, _) = nearest(goal)?;
    let goal_pos = way.waypoints[goal_idx].position;

    let n = way.waypoints.len();
    let mut g_score = vec![f32::INFINITY; n];
    let mut parent: Vec<Option<(usize, u64)>> = vec![None; n];
    let mut closed = vec![false; n];
    let mut open = BinaryHeap::new();

    g_score[start_idx] = 0.0;
    open.push(WayOpenEntry {
        index: start_idx,
        f_score: way.waypoints[start_idx].position.distance(goal_pos) * 0.5,
        g_score: 0.0,
    });

    let max_exp = filter.max_expansions.max(1);
    let mut expansions = 0usize;
    let mut best_idx = start_idx;
    let mut best_goal_dist = way.waypoints[start_idx].position.distance(goal_pos);
    let mut reached_goal = start_idx == goal_idx;

    while let Some(cur) = open.pop() {
        if cur.index == goal_idx {
            reached_goal = true;
            best_idx = cur.index;
            break;
        }
        if closed[cur.index] {
            continue;
        }
        closed[cur.index] = true;
        expansions += 1;

        let cur_wp = &way.waypoints[cur.index];
        let d_goal = cur_wp.position.distance(goal_pos);
        if d_goal < best_goal_dist {
            best_goal_dist = d_goal;
            best_idx = cur.index;
        }
        if expansions >= max_exp {
            break;
        }

        for conn in &cur_wp.connections {
            let nb_idx = conn.target_index as usize;
            if nb_idx >= n || closed[nb_idx] {
                continue;
            }
            let nb = &way.waypoints[nb_idx];
            let edge_flags = u64::from(conn.flags);
            if !filter.allows_flags(nb.flags | edge_flags, nb.uid) {
                continue;
            }
            let dist = cur_wp.position.distance(nb.position).max(1.0);
            let step_cost = dist * way_edge_cost_multiplier(nb.flags | edge_flags);
            let cand_g = g_score[cur.index] + step_cost;
            if cand_g < g_score[nb_idx] {
                g_score[nb_idx] = cand_g;
                parent[nb_idx] = Some((cur.index, edge_flags));
                let h = nb.position.distance(goal_pos) * 0.5;
                open.push(WayOpenEntry {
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
        let (prev, edge_flags) = match parent[cursor] {
            Some((p, ef)) => (Some(p), ef),
            None => (None, 0),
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

    Some(WayPath {
        nodes: rev_nodes,
        total_cost: g_score[end_idx],
        partial: !reached_goal,
        expansions,
    })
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
