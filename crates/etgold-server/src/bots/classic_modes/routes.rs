use std::collections::{HashMap, HashSet};

use glam::Vec3;

use super::events::BotTriggerEvent;
use super::mutations::goal_name_matches_pattern;
use super::roles::BotRoleMask;
use super::types::GoalTeamMask;
use crate::bots::path::BotTeam;

/// Hard cap on stored [`RouteNode`] entries so untrusted map tables cannot OOM the server.
pub const MAX_ROUTE_NODES: usize = 512;
/// Hard cap on outgoing branches per goal or route node.
pub const MAX_ROUTE_BRANCHES_PER_NODE: usize = 32;
/// Maximum hierarchical route depth traversed during one route query (loop/depth safety bound).
pub const MAX_ROUTE_DEPTH: usize = 8;
/// Maximum intermediate waypoints returned for a single routed path.
pub const MAX_ROUTE_WAYPOINTS: usize = 16;

/// Single weighted outgoing edge from a goal or parent [`RouteNode`] to a child route node (or
/// direct leaf when `target_node` is empty).
#[derive(Debug, Clone, PartialEq)]
pub struct RouteBranch {
    /// Target [`RouteNode`] name (case-insensitive), or empty for a direct-to-goal leaf branch.
    pub target_node: String,
    /// Relative selection weight (`> 0.0`). Zero or non-finite weights are skipped.
    pub weight: f32,
    /// Dynamic runtime toggle (can be flipped by map scripts or [`RouteTriggerRule`]s).
    pub enabled: bool,
    /// Team filter restricting which team may take this branch.
    pub team_mask: GoalTeamMask,
    /// Optional role filter (`BotRoleMask::NONE` permits all roles).
    pub role_mask: BotRoleMask,
}

impl RouteBranch {
    /// Create an enabled weighted branch pointing to `target_node` (empty = direct to goal).
    #[must_use]
    pub fn new(target_node: impl Into<String>, weight: f32) -> Self {
        Self {
            target_node: target_node.into(),
            weight,
            enabled: true,
            team_mask: GoalTeamMask::Both,
            role_mask: BotRoleMask::NONE,
        }
    }

    /// Create an enabled direct-to-goal branch (no intermediate flanking waypoint).
    #[must_use]
    pub fn direct(weight: f32) -> Self {
        Self::new("", weight)
    }

    /// Restrict this branch to `team_mask`.
    #[must_use]
    pub const fn with_team_mask(mut self, team_mask: GoalTeamMask) -> Self {
        self.team_mask = team_mask;
        self
    }

    /// Restrict this branch to bots matching `role_mask`.
    #[must_use]
    pub const fn with_role_mask(mut self, role_mask: BotRoleMask) -> Self {
        self.role_mask = role_mask;
        self
    }

    /// Configure the initial enabled state of this branch.
    #[must_use]
    pub const fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
}

/// Named intermediate flanking waypoint (`ROUTE_*`) with optional nested sub-route branches.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteNode {
    /// Human-readable route node name (e.g., `"ROUTE_west_flank"`, `"ROUTE_old_city_wall"`).
    pub name: String,
    /// World waypoint position in native id Tech 3 right-handed Z-up Quake units.
    pub pos: Vec3,
    /// Arrival radius around `pos` in Quake units.
    pub radius: f32,
    /// `true` when this route waypoint is currently open/passable.
    pub enabled: bool,
    /// Optional nested sub-routes continuing from this waypoint toward the goal.
    pub branches: Vec<RouteBranch>,
}

impl RouteNode {
    /// Create an enabled [`RouteNode`] at `pos` with default `64.0` Quake-unit radius.
    #[must_use]
    pub fn new(name: impl Into<String>, pos: Vec3) -> Self {
        Self {
            name: name.into(),
            pos,
            radius: 64.0,
            enabled: true,
            branches: Vec::new(),
        }
    }

    /// Override the waypoint arrival radius (clamped `8.0..=512.0`).
    #[must_use]
    pub fn with_radius(mut self, radius: f32) -> Self {
        if radius.is_finite() {
            self.radius = radius.clamp(8.0, 512.0);
        }
        self
    }

    /// Configure whether this route node starts enabled.
    #[must_use]
    pub const fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Append a nested sub-route branch (up to [`MAX_ROUTE_BRANCHES_PER_NODE`]).
    #[must_use]
    pub fn with_branch(mut self, branch: RouteBranch) -> Self {
        if self.branches.len() < MAX_ROUTE_BRANCHES_PER_NODE {
            self.branches.push(branch);
        }
        self
    }
}

/// Dynamic trigger rule opening or closing a [`RouteNode`] when a matching [`BotTriggerEvent`]
/// fires (e.g. opening `ROUTE_old_city_wall` when the Old City Wall is destroyed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteTriggerRule {
    /// Case-insensitive substring or glob/`.*` pattern matched against trigger target text.
    pub target_pattern: String,
    /// [`RouteNode`] name toggled when this rule matches.
    pub route_node: String,
    /// Target enabled state (`true` = open flank route, `false` = close route).
    pub enable: bool,
}

impl RouteTriggerRule {
    /// Create a rule that opens `route_node` when a trigger matching `target_pattern` fires.
    #[must_use]
    pub fn open_on(target_pattern: impl Into<String>, route_node: impl Into<String>) -> Self {
        Self {
            target_pattern: target_pattern.into(),
            route_node: route_node.into(),
            enable: true,
        }
    }

    /// Create a rule that closes `route_node` when a trigger matching `target_pattern` fires.
    #[must_use]
    pub fn close_on(target_pattern: impl Into<String>, route_node: impl Into<String>) -> Self {
        Self {
            target_pattern: target_pattern.into(),
            route_node: route_node.into(),
            enable: false,
        }
    }
}

/// Omni-Bot-style hierarchical weighted `ROUTE` flanking graph (`MapRoutes`).
///
/// Maps goal names/patterns to weighted intermediate [`RouteNode`] waypoints and nested sub-routes,
/// guaranteeing loop-free bounded traversal and immediate trigger-driven adaptation.
#[derive(Debug, Clone, Default)]
pub struct RouteTable {
    nodes: HashMap<String, RouteNode>,
    goal_routes: HashMap<String, Vec<RouteBranch>>,
    trigger_rules: Vec<RouteTriggerRule>,
}

impl RouteTable {
    /// Create an empty [`RouteTable`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` if no goal routes have been registered.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.goal_routes.is_empty()
    }

    /// Number of registered [`RouteNode`] waypoints.
    #[inline]
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Look up a [`RouteNode`] by name (case-insensitive).
    #[must_use]
    pub fn node(&self, name: &str) -> Option<&RouteNode> {
        self.nodes.get(&name.trim().to_ascii_lowercase())
    }

    /// Register or replace a [`RouteNode`]. Returns `false` if `pos` is non-finite, `name` is
    /// empty, or [`MAX_ROUTE_NODES`] has been reached for a new entry.
    pub fn add_node(&mut self, mut node: RouteNode) -> bool {
        let key = node.name.trim().to_ascii_lowercase();
        if key.is_empty() || !node.pos.is_finite() {
            return false;
        }
        if !self.nodes.contains_key(&key) && self.nodes.len() >= MAX_ROUTE_NODES {
            return false;
        }
        if node.branches.len() > MAX_ROUTE_BRANCHES_PER_NODE {
            node.branches.truncate(MAX_ROUTE_BRANCHES_PER_NODE);
        }
        self.nodes.insert(key, node);
        true
    }

    /// Register top-level weighted route branches for `goal_pattern` (exact goal name or glob/`.*`
    /// pattern such as `"PLANT_.*"`).
    pub fn add_goal_route(
        &mut self,
        goal_pattern: impl Into<String>,
        mut branches: Vec<RouteBranch>,
    ) {
        let key = goal_pattern.into().trim().to_ascii_lowercase();
        if key.is_empty() {
            return;
        }
        if branches.len() > MAX_ROUTE_BRANCHES_PER_NODE {
            branches.truncate(MAX_ROUTE_BRANCHES_PER_NODE);
        }
        self.goal_routes.insert(key, branches);
    }

    /// Append a single top-level branch to `goal_pattern`.
    pub fn add_goal_branch(&mut self, goal_pattern: impl Into<String>, branch: RouteBranch) {
        let key = goal_pattern.into().trim().to_ascii_lowercase();
        if key.is_empty() {
            return;
        }
        let entry = self.goal_routes.entry(key).or_default();
        if entry.len() < MAX_ROUTE_BRANCHES_PER_NODE {
            entry.push(branch);
        }
    }

    /// Append a nested sub-route branch to an existing `parent_node`.
    pub fn add_sub_route(&mut self, parent_node: &str, branch: RouteBranch) -> bool {
        let key = parent_node.trim().to_ascii_lowercase();
        let Some(node) = self.nodes.get_mut(&key) else {
            return false;
        };
        if node.branches.len() >= MAX_ROUTE_BRANCHES_PER_NODE {
            return false;
        }
        node.branches.push(branch);
        true
    }

    /// Dynamically enable or disable a [`RouteNode`] (e.g. when a wall blows or gate closes).
    pub fn set_node_enabled(&mut self, node_name: &str, enabled: bool) -> bool {
        let key = node_name.trim().to_ascii_lowercase();
        if let Some(node) = self.nodes.get_mut(&key) {
            node.enabled = enabled;
            true
        } else {
            false
        }
    }

    /// Enable or disable a specific top-level branch under `goal_pattern`.
    pub fn set_goal_branch_enabled(
        &mut self,
        goal_pattern: &str,
        target_node: &str,
        enabled: bool,
    ) -> bool {
        let gkey = goal_pattern.trim().to_ascii_lowercase();
        let tkey = target_node.trim().to_ascii_lowercase();
        let Some(branches) = self.goal_routes.get_mut(&gkey) else {
            return false;
        };
        let mut changed = false;
        for b in branches {
            if b.target_node.trim().to_ascii_lowercase() == tkey {
                b.enabled = enabled;
                changed = true;
            }
        }
        changed
    }

    /// Enable or disable a nested sub-route branch under `parent_node`.
    pub fn set_sub_branch_enabled(
        &mut self,
        parent_node: &str,
        target_node: &str,
        enabled: bool,
    ) -> bool {
        let pkey = parent_node.trim().to_ascii_lowercase();
        let tkey = target_node.trim().to_ascii_lowercase();
        let Some(node) = self.nodes.get_mut(&pkey) else {
            return false;
        };
        let mut changed = false;
        for b in &mut node.branches {
            if b.target_node.trim().to_ascii_lowercase() == tkey {
                b.enabled = enabled;
                changed = true;
            }
        }
        changed
    }

    /// Adjust the weight of a top-level branch under `goal_pattern`.
    pub fn set_goal_branch_weight(
        &mut self,
        goal_pattern: &str,
        target_node: &str,
        weight: f32,
    ) -> bool {
        if !weight.is_finite() || weight < 0.0 {
            return false;
        }
        let gkey = goal_pattern.trim().to_ascii_lowercase();
        let tkey = target_node.trim().to_ascii_lowercase();
        let Some(branches) = self.goal_routes.get_mut(&gkey) else {
            return false;
        };
        let mut changed = false;
        for b in branches {
            if b.target_node.trim().to_ascii_lowercase() == tkey {
                b.weight = weight;
                changed = true;
            }
        }
        changed
    }

    /// Register a [`RouteTriggerRule`] executed automatically by [`Self::apply_trigger_event`].
    pub fn add_trigger_rule(&mut self, rule: RouteTriggerRule) {
        if self.trigger_rules.len() < MAX_ROUTE_NODES {
            self.trigger_rules.push(rule);
        }
    }

    /// Apply a live [`BotTriggerEvent`] to registered [`RouteTriggerRule`] entries, returning how
    /// many route nodes changed enabled state.
    pub fn apply_trigger_event(&mut self, event: &BotTriggerEvent) -> usize {
        let text = match event {
            BotTriggerEvent::ObjectiveDestroyed { target_text, .. }
            | BotTriggerEvent::ConstructibleBuilt { target_text, .. }
            | BotTriggerEvent::ConstructibleDestroyed { target_text, .. }
            | BotTriggerEvent::CheckpointCaptured { target_text, .. } => target_text.as_str(),
            BotTriggerEvent::ObjectiveAnnouncement { clean_text, .. } => clean_text.as_str(),
            _ => return 0,
        };
        let lower_text = text.to_ascii_lowercase();
        let mut toggled = 0usize;
        let rules: Vec<(String, bool)> = self
            .trigger_rules
            .iter()
            .filter(|rule| {
                let pat = rule.target_pattern.trim().to_ascii_lowercase();
                !pat.is_empty()
                    && (lower_text.contains(&pat) || goal_name_matches_pattern(&lower_text, &pat))
            })
            .map(|rule| (rule.route_node.clone(), rule.enable))
            .collect();

        for (node_name, enable) in rules {
            let key = node_name.trim().to_ascii_lowercase();
            if let Some(node) = self.nodes.get_mut(&key)
                && node.enabled != enable
            {
                node.enabled = enable;
                toggled += 1;
            }
        }
        toggled
    }

    /// Select a loop-free, bounded sequence of `(node_name, waypoint_pos)` flanking steps for
    /// `goal_name` using deterministic weighted selection from `seed`.
    #[must_use]
    pub fn select_route(
        &self,
        goal_name: &str,
        team: BotTeam,
        role: BotRoleMask,
        seed: u64,
    ) -> Vec<(String, Vec3)> {
        let Some(top_branches) = self.find_goal_branches(goal_name) else {
            return Vec::new();
        };

        let mut out: Vec<(String, Vec3)> = Vec::new();
        let mut visited: HashSet<String> = HashSet::new();
        let mut rng_state = seed ^ 0x9E37_79B9_7F4A_7C15;

        let mut current_branches: &[RouteBranch] = top_branches;
        for _depth in 0..MAX_ROUTE_DEPTH {
            if out.len() >= MAX_ROUTE_WAYPOINTS || current_branches.is_empty() {
                break;
            }
            let Some(chosen) =
                self.pick_weighted_branch(current_branches, team, role, &visited, &mut rng_state)
            else {
                break;
            };
            let next_key = chosen.target_node.trim().to_ascii_lowercase();
            if next_key.is_empty() {
                // Direct-to-goal leaf branch selected.
                break;
            }
            let Some(node) = self.nodes.get(&next_key) else {
                break;
            };
            if !visited.insert(next_key) {
                break;
            }
            out.push((node.name.clone(), node.pos));
            current_branches = &node.branches;
        }

        out
    }

    /// Convenience wrapper returning only the world-space intermediate waypoint coordinates for
    /// `ENAV1` A* multi-waypoint path planning.
    #[must_use]
    pub fn select_waypoints(
        &self,
        goal_name: &str,
        team: BotTeam,
        role: BotRoleMask,
        seed: u64,
    ) -> Vec<Vec3> {
        self.select_route(goal_name, team, role, seed)
            .into_iter()
            .map(|(_, pos)| pos)
            .collect()
    }

    fn find_goal_branches(&self, goal_name: &str) -> Option<&[RouteBranch]> {
        let lower = goal_name.trim().to_ascii_lowercase();
        if let Some(exact) = self.goal_routes.get(&lower) {
            return Some(exact.as_slice());
        }
        // Fallback to wildcard/pattern goal route keys in deterministic sorted order.
        let mut best_key: Option<&str> = None;
        for key in self.goal_routes.keys() {
            if goal_name_matches_pattern(&lower, key)
                && best_key.is_none_or(|prev| key.as_str() < prev)
            {
                best_key = Some(key.as_str());
            }
        }
        best_key.and_then(|k| self.goal_routes.get(k).map(Vec::as_slice))
    }

    fn pick_weighted_branch<'a>(
        &self,
        branches: &'a [RouteBranch],
        team: BotTeam,
        role: BotRoleMask,
        visited: &HashSet<String>,
        rng_state: &mut u64,
    ) -> Option<&'a RouteBranch> {
        let mut eligible: Vec<(&'a RouteBranch, f32)> = Vec::with_capacity(branches.len());
        let mut total_weight = 0.0f32;

        for branch in branches {
            if !branch.enabled || !branch.weight.is_finite() || branch.weight <= 0.0 {
                continue;
            }
            if !branch.team_mask.includes(team) {
                continue;
            }
            if !branch.role_mask.is_empty() && !role.intersects(branch.role_mask) {
                continue;
            }
            let target_key = branch.target_node.trim().to_ascii_lowercase();
            if !target_key.is_empty() {
                if visited.contains(&target_key) {
                    continue;
                }
                let Some(node) = self.nodes.get(&target_key) else {
                    continue;
                };
                if !node.enabled {
                    continue;
                }
            }
            total_weight += branch.weight;
            eligible.push((branch, branch.weight));
        }

        if eligible.is_empty() || total_weight <= 0.0 {
            return None;
        }

        let unit = splitmix64_unit(rng_state);
        let mut pick = unit * total_weight;
        for &(branch, weight) in &eligible {
            if pick < weight {
                return Some(branch);
            }
            pick -= weight;
        }
        eligible.last().map(|&(b, _)| b)
    }
}

/// Deterministic `splitmix64` step returning a uniform float in `[0.0, 1.0)`.
fn splitmix64_unit(state: &mut u64) -> f32 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    // Use top 24 bits for exact IEEE-754 f32 mantissa precision in [0, 1).
    let mantissa = (z >> 40) as u32;
    (mantissa as f32) / ((1u32 << 24) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weighted_route_selection_distributes_bots_across_flanks_proportionally() {
        let mut table = RouteTable::new();
        table.add_node(RouteNode::new("ROUTE_west", Vec3::new(-400.0, 200.0, 0.0)));
        table.add_node(RouteNode::new("ROUTE_center", Vec3::new(0.0, 200.0, 0.0)));
        table.add_node(RouteNode::new("ROUTE_east", Vec3::new(400.0, 200.0, 0.0)));
        table.add_goal_route(
            "PLANT_Old_City_Wall",
            vec![
                RouteBranch::new("ROUTE_west", 5.0),
                RouteBranch::new("ROUTE_center", 3.0),
                RouteBranch::new("ROUTE_east", 2.0),
            ],
        );

        let mut counts = [0usize; 3];
        for seed in 0..1_000u64 {
            let route = table.select_route(
                "PLANT_Old_City_Wall",
                BotTeam::Allies,
                BotRoleMask::NONE,
                seed,
            );
            assert_eq!(route.len(), 1);
            match route[0].0.as_str() {
                "ROUTE_west" => counts[0] += 1,
                "ROUTE_center" => counts[1] += 1,
                "ROUTE_east" => counts[2] += 1,
                other => panic!("unexpected route node {other}"),
            }
        }
        // Expected ~500 / ~300 / ~200 out of 1000 samples.
        assert!((440..=560).contains(&counts[0]), "west count={}", counts[0]);
        assert!(
            (240..=360).contains(&counts[1]),
            "center count={}",
            counts[1]
        );
        assert!((150..=250).contains(&counts[2]), "east count={}", counts[2]);
    }

    #[test]
    fn hierarchical_routes_are_loop_free_and_depth_bounded() {
        let mut table = RouteTable::new();
        // Deliberate 2-cycle: A -> B -> A.
        table.add_node(
            RouteNode::new("ROUTE_a", Vec3::new(100.0, 0.0, 0.0))
                .with_branch(RouteBranch::new("ROUTE_b", 1.0)),
        );
        table.add_node(
            RouteNode::new("ROUTE_b", Vec3::new(200.0, 0.0, 0.0))
                .with_branch(RouteBranch::new("ROUTE_a", 1.0)),
        );
        table.add_goal_route("ATTACK_cycle", vec![RouteBranch::new("ROUTE_a", 1.0)]);

        let cyclic = table.select_route("ATTACK_cycle", BotTeam::Axis, BotRoleMask::NONE, 42);
        assert_eq!(cyclic.len(), 2);
        assert_eq!(cyclic[0].0, "ROUTE_a");
        assert_eq!(cyclic[1].0, "ROUTE_b");

        // Long chain exceeding MAX_ROUTE_DEPTH must terminate at MAX_ROUTE_DEPTH.
        let mut deep = RouteTable::new();
        for i in 0..20usize {
            let mut node = RouteNode::new(
                format!("ROUTE_n{i}"),
                Vec3::new((i as f32) * 64.0, 0.0, 0.0),
            );
            if i + 1 < 20 {
                node = node.with_branch(RouteBranch::new(format!("ROUTE_n{}", i + 1), 1.0));
            }
            deep.add_node(node);
        }
        deep.add_goal_route("ATTACK_deep", vec![RouteBranch::new("ROUTE_n0", 1.0)]);
        let chain = deep.select_route("ATTACK_deep", BotTeam::Allies, BotRoleMask::NONE, 7);
        assert_eq!(chain.len(), MAX_ROUTE_DEPTH);
    }

    #[test]
    fn trigger_events_dynamically_open_and_close_flank_routes() {
        let mut table = RouteTable::new();
        table.add_node(
            RouteNode::new("ROUTE_old_city_wall", Vec3::new(300.0, -250.0, 0.0))
                .with_enabled(false),
        );
        table.add_node(RouteNode::new(
            "ROUTE_tunnel",
            Vec3::new(-300.0, -250.0, 0.0),
        ));
        table.add_goal_route(
            "PLANT_South_Pak",
            vec![
                RouteBranch::new("ROUTE_old_city_wall", 4.0),
                RouteBranch::new("ROUTE_tunnel", 1.0),
            ],
        );
        table.add_trigger_rule(RouteTriggerRule::open_on(
            "old city wall",
            "ROUTE_old_city_wall",
        ));

        // Before wall blows, every bot uses the tunnel flank.
        for seed in 0..32u64 {
            let r = table.select_route("PLANT_South_Pak", BotTeam::Allies, BotRoleMask::NONE, seed);
            assert_eq!(r.len(), 1);
            assert_eq!(r[0].0, "ROUTE_tunnel");
        }

        // Wall destruction trigger immediately opens ROUTE_old_city_wall.
        let toggled = table.apply_trigger_event(&BotTriggerEvent::ObjectiveDestroyed {
            target_text: "Old City Wall".to_owned(),
            team: Some(BotTeam::Allies),
            level_time_ms: 12_000,
        });
        assert_eq!(toggled, 1);

        let wall_picks = (0..100u64)
            .filter(|&seed| {
                table
                    .select_route("PLANT_South_Pak", BotTeam::Allies, BotRoleMask::NONE, seed)
                    .first()
                    .is_some_and(|(name, _)| name == "ROUTE_old_city_wall")
            })
            .count();
        assert!(
            wall_picks > 60,
            "expected majority of bots to use opened wall breach, got {wall_picks}/100"
        );
    }
}
