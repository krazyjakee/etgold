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

#[derive(Debug, Clone, Copy)]
enum BlockedUids<'a> {
    Empty,
    Small { buf: [u32; 8], len: usize },
    Set(&'a BTreeSet<u32>),
}

impl<'a> BlockedUids<'a> {
    #[inline]
    fn from_set(set: &'a BTreeSet<u32>) -> Self {
        let len = set.len();
        if len == 0 {
            Self::Empty
        } else if len <= 8 {
            let mut buf = [0_u32; 8];
            for (slot, &uid) in buf.iter_mut().zip(set.iter()) {
                *slot = uid;
            }
            Self::Small { buf, len }
        } else {
            Self::Set(set)
        }
    }

    #[inline]
    fn contains(&self, uid: u32) -> bool {
        match *self {
            Self::Empty => false,
            Self::Small { ref buf, len } => buf[..len].contains(&uid),
            Self::Set(set) => set.contains(&uid),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct FastWayFilter<'a> {
    team_flag: u64,
    is_infiltrator: bool,
    allow_closed: bool,
    blocked: BlockedUids<'a>,
}

impl<'a> FastWayFilter<'a> {
    #[inline]
    fn from_filter(filter: &'a WayPathFilter) -> Self {
        Self {
            team_flag: filter.team_flag,
            is_infiltrator: filter.is_infiltrator,
            allow_closed: filter.allow_closed,
            blocked: BlockedUids::from_set(&filter.blocked_uids),
        }
    }

    #[inline]
    fn allows_flags(&self, flags: u64, uid: u32) -> bool {
        if self.blocked.contains(uid) {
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
    index: u32,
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

const NO_PARENT: u32 = u32::MAX;

#[derive(Debug, Clone, Copy)]
struct WayNodeState {
    seen_stamp: u32,
    closed_stamp: u32,
    g_score: f32,
    parent_idx: u32,
    edge_flags: u32,
}

impl Default for WayNodeState {
    fn default() -> Self {
        Self {
            seen_stamp: 0,
            closed_stamp: 0,
            g_score: 0.0,
            parent_idx: NO_PARENT,
            edge_flags: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WayGraphSig {
    ptr: usize,
    len: usize,
    fp: u64,
}

#[inline]
fn way_graph_sig(way: &WayGraph) -> WayGraphSig {
    let n = way.waypoints.len();
    let mut fp = n as u64;
    if n > 0 {
        for idx in [0, n / 4, n / 2, (n * 3) / 4, n - 1] {
            let wp = &way.waypoints[idx];
            let p_bits =
                (u64::from(wp.position.x.to_bits()) << 32) | u64::from(wp.position.y.to_bits());
            let c_bits = ((u64::from(wp.uid) << 32) | u64::from(wp.position.z.to_bits()))
                ^ (wp.connections.as_ptr() as u64)
                ^ (wp.connections.len() as u64).rotate_left(19);
            let mut h = fp ^ p_bits ^ c_bits.rotate_left(13);
            h ^= h >> 33;
            h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
            h ^= h >> 33;
            fp = h;
        }
    }
    WayGraphSig {
        ptr: way.waypoints.as_ptr() as usize,
        len: n,
        fp,
    }
}

/// Reusable generation-stamped scratch buffers for [`find_way_path_with_scratch`].
///
/// Reusing one [`WaySearchScratch`] across repeated `.way` A* queries eliminates per-query `O(V)`
/// allocations for `g_score`, `parent`, `closed`, and the open priority queue, and caches
/// precomputed static edge lengths for the active [`WayGraph`].
#[derive(Debug, Clone, Default)]
pub struct WaySearchScratch {
    nodes: Vec<WayNodeState>,
    open: BinaryHeap<WayOpenEntry>,
    stamp: u32,
    cached_graph_sig: Option<WayGraphSig>,
    edge_offsets: Vec<u32>,
    edge_dists: Vec<f32>,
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

    fn ensure_edge_cache(&mut self, way: &WayGraph) {
        let sig = way_graph_sig(way);
        if self.cached_graph_sig == Some(sig) && self.edge_offsets.len() == way.waypoints.len() + 1
        {
            return;
        }
        self.edge_offsets.clear();
        self.edge_offsets.reserve(way.waypoints.len() + 1);
        self.edge_dists.clear();
        let mut running = 0_u32;
        self.edge_offsets.push(0);
        for wp in &way.waypoints {
            for conn in &wp.connections {
                let nb_idx = conn.target_index as usize;
                let dist = way
                    .waypoints
                    .get(nb_idx)
                    .map_or(1.0, |nb| wp.position.distance(nb.position).max(1.0));
                self.edge_dists.push(dist);
                running = running.saturating_add(1);
            }
            self.edge_offsets.push(running);
        }
        self.cached_graph_sig = Some(sig);
    }
}

/// Optional bounded A* pathfinder operating directly over an Omni-Bot [`WayGraph`] for niche
/// custom maps (trick-jump courses, complex multi-lift maps) where `.way` links govern traversal.
///
/// For repeated queries against the same graph, prefer [`find_way_path_with_scratch`] to avoid
/// per-query `O(V)` scratch allocations and to reuse precomputed edge lengths.
#[must_use]
pub fn find_way_path(
    way: &WayGraph,
    start: Vec3,
    goal: Vec3,
    filter: &WayPathFilter,
) -> Option<WayPath> {
    let mut scratch = WaySearchScratch::new();
    find_way_path_impl(way, start, goal, filter, &mut scratch, false)
}

/// Bounded A* pathfinder over [`WayGraph`] reusing caller-owned generation-stamped `scratch`
/// buffers so repeated queries allocate zero per-query `O(V)` working arrays and reuse
/// precomputed static edge lengths.
#[must_use]
pub fn find_way_path_with_scratch(
    way: &WayGraph,
    start: Vec3,
    goal: Vec3,
    filter: &WayPathFilter,
    scratch: &mut WaySearchScratch,
) -> Option<WayPath> {
    find_way_path_impl(way, start, goal, filter, scratch, true)
}

fn find_way_path_impl(
    way: &WayGraph,
    start: Vec3,
    goal: Vec3,
    filter: &WayPathFilter,
    scratch: &mut WaySearchScratch,
    cache_edges: bool,
) -> Option<WayPath> {
    if way.waypoints.is_empty() || !start.is_finite() || !goal.is_finite() {
        return None;
    }
    let fast_filter = FastWayFilter::from_filter(filter);
    let start_idx =
        find_nearest_passable_waypoint(way, start, filter.max_snap_distance, &fast_filter)?;
    let goal_idx =
        find_nearest_passable_waypoint(way, goal, filter.max_snap_distance, &fast_filter)?;
    let goal_pos = way.waypoints[goal_idx].position;

    let n = way.waypoints.len();
    let stamp = scratch.begin(n);
    if cache_edges {
        scratch.ensure_edge_cache(way);
    }

    let nodes = &mut scratch.nodes;
    let open = &mut scratch.open;
    let edge_offsets = &scratch.edge_offsets;
    let edge_dists = &scratch.edge_dists;

    nodes[start_idx] = WayNodeState {
        seen_stamp: stamp,
        closed_stamp: 0,
        g_score: 0.0,
        parent_idx: NO_PARENT,
        edge_flags: 0,
    };
    open.push(WayOpenEntry {
        index: start_idx as u32,
        f_score: way.waypoints[start_idx].position.distance(goal_pos) * 0.5,
        g_score: 0.0,
    });

    let max_exp = filter.max_expansions.max(1);
    let mut expansions = 0usize;
    let mut best_idx = start_idx;
    let mut best_goal_dist_sq = way.waypoints[start_idx].position.distance_squared(goal_pos);
    let mut reached_goal = start_idx == goal_idx;

    while let Some(cur) = open.pop() {
        let cur_idx = cur.index as usize;
        if cur_idx == goal_idx {
            reached_goal = true;
            best_idx = cur_idx;
            break;
        }
        if nodes[cur_idx].closed_stamp == stamp {
            continue;
        }
        nodes[cur_idx].closed_stamp = stamp;
        let cur_g = nodes[cur_idx].g_score;
        expansions += 1;

        let cur_wp = &way.waypoints[cur_idx];
        let d_goal_sq = cur_wp.position.distance_squared(goal_pos);
        if d_goal_sq < best_goal_dist_sq {
            best_goal_dist_sq = d_goal_sq;
            best_idx = cur_idx;
        }
        if expansions >= max_exp {
            break;
        }

        let cached_dists = if cache_edges {
            let lo = edge_offsets[cur_idx] as usize;
            let hi = edge_offsets[cur_idx + 1] as usize;
            let slice = &edge_dists[lo..hi];
            (slice.len() == cur_wp.connections.len()).then_some(slice)
        } else {
            None
        };

        for (conn_i, conn) in cur_wp.connections.iter().enumerate() {
            let nb_idx = conn.target_index as usize;
            if nb_idx >= n || nodes[nb_idx].closed_stamp == stamp {
                continue;
            }
            let nb = &way.waypoints[nb_idx];
            let edge_flags = u64::from(conn.flags);
            let combined_flags = nb.flags | edge_flags;
            if !fast_filter.allows_flags(combined_flags, nb.uid) {
                continue;
            }
            let dist = cached_dists.map_or_else(
                || cur_wp.position.distance(nb.position).max(1.0),
                |dists| dists[conn_i],
            );
            let step_cost = dist * way_edge_cost_multiplier(combined_flags);
            let cand_g = cur_g + step_cost;
            let nb_state = &nodes[nb_idx];
            let prev_g = if nb_state.seen_stamp == stamp {
                nb_state.g_score
            } else {
                f32::INFINITY
            };
            if cand_g < prev_g {
                nodes[nb_idx] = WayNodeState {
                    seen_stamp: stamp,
                    closed_stamp: 0,
                    g_score: cand_g,
                    parent_idx: cur.index,
                    edge_flags: conn.flags,
                };
                let h = nb.position.distance(goal_pos) * 0.5;
                open.push(WayOpenEntry {
                    index: nb_idx as u32,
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
        let state = nodes[cursor];
        let (prev, edge_flags) = if state.seen_stamp == stamp && state.parent_idx != NO_PARENT {
            (Some(state.parent_idx as usize), u64::from(state.edge_flags))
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

    let total_cost = if nodes[end_idx].seen_stamp == stamp {
        nodes[end_idx].g_score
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
    max_d: f32,
    filter: &FastWayFilter<'_>,
) -> Option<usize> {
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
