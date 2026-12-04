//! Tiled A* polygon pathfinding and Simple Stupid Funnel Algorithm (SSFA) string-pulling over
//! [`EgwNavMesh`] in native id Tech 3 right-handed Z-up coordinates (#156).
//!
//! Supports:
//! - Intra-tile and cross-tile [`NavLink`] portals plus [`NavOffMeshLink`] transitions (ladders,
//!   drops, doors, stairs),
//! - Configurable [`PathFilter`] area masks, minimum clearance radius (infantry vs vehicles), and
//!   area traversal cost weights,
//! - Runtime [`DynamicNavState`] gates (`func_constructible` bridges, `func_explosive` barricades,
//!   team doors with Axis/Allies/disguised-Covert-Ops permission checks),
//! - Hard A* node-expansion caps and NaN/empty-mesh guards so untrusted navmeshes never stall or
//!   panic a server tick.

use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, HashMap};

use etgold_bsp::{
    EgwNavMesh, NAV_AREA_CROUCH, NAV_AREA_DOORWAY, NAV_AREA_DROP, NAV_AREA_KNOWN_MASK,
    NAV_AREA_LADDER, NAV_AREA_ROAD_VEHICLE, NAV_AREA_STAIR, NAV_AREA_WALKABLE, NAV_AREA_WATER,
    NavOffMeshLink, NavPoly, NavPolyRef, NavTile,
};
use etgold_physics::TEAM_SPECTATOR;
use etgold_physics::bg_classes::{TEAM_ALLIES, TEAM_AXIS};
use glam::{Vec2, Vec3};

use crate::interest::EntityTeam;

/// Default maximum A* polygon expansions per path query so huge/adversarial navmeshes never stall
/// a 20 Hz server tick.
pub const DEFAULT_MAX_PATH_EXPANSIONS: usize = 4_096;

/// Default maximum snap distance (Quake units) when locating start/goal polygons on the navmesh.
pub const DEFAULT_NAV_SNAP_DISTANCE: f32 = 512.0;

/// Standard W:ET infantry horizontal hull clearance radius (Quake units).
pub const DEFAULT_INFANTRY_CLEARANCE: f32 = 18.0;

/// Conservative horizontal clearance radius for wheeled/tracked vehicles (Quake units).
pub const DEFAULT_VEHICLE_CLEARANCE: f32 = 64.0;

/// Area flags that trigger explicit traversal behaviour in locomotion (crouch, swim, climb, door)
/// and therefore receive portal crossing markers during funnel smoothing.
const SPECIAL_TRAVERSAL_AREAS: u32 =
    NAV_AREA_CROUCH | NAV_AREA_WATER | NAV_AREA_LADDER | NAV_AREA_DOORWAY;

/// Team affiliation used for bot slot balancing and dynamic navmesh gate checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BotTeam {
    Axis,
    Allies,
    Spectator,
}

impl BotTeam {
    /// Convert from W:ET `PERS_TEAM` integer (`TEAM_AXIS = 1`, `TEAM_ALLIES = 2`).
    #[inline]
    #[must_use]
    pub const fn from_et_team(team: i32) -> Self {
        match team {
            TEAM_AXIS => Self::Axis,
            TEAM_ALLIES => Self::Allies,
            _ => Self::Spectator,
        }
    }

    /// Convert to W:ET `PERS_TEAM` integer (`TEAM_AXIS`, `TEAM_ALLIES`, or `TEAM_SPECTATOR`).
    #[inline]
    #[must_use]
    pub const fn to_et_team(self) -> i32 {
        match self {
            Self::Axis => TEAM_AXIS,
            Self::Allies => TEAM_ALLIES,
            Self::Spectator => TEAM_SPECTATOR,
        }
    }

    /// Convert from server interest-engine [`EntityTeam`].
    #[inline]
    #[must_use]
    pub const fn from_entity_team(team: EntityTeam) -> Self {
        match team {
            EntityTeam::Axis => Self::Axis,
            EntityTeam::Allies => Self::Allies,
            EntityTeam::Neutral => Self::Spectator,
        }
    }

    /// Convert to server interest-engine [`EntityTeam`].
    #[inline]
    #[must_use]
    pub const fn to_entity_team(self) -> EntityTeam {
        match self {
            Self::Axis => EntityTeam::Axis,
            Self::Allies => EntityTeam::Allies,
            Self::Spectator => EntityTeam::Neutral,
        }
    }

    /// Opposing combat team (`Axis <-> Allies`), or `None` for spectators.
    #[inline]
    #[must_use]
    pub const fn opposite(self) -> Option<Self> {
        match self {
            Self::Axis => Some(Self::Allies),
            Self::Allies => Some(Self::Axis),
            Self::Spectator => None,
        }
    }

    /// Parse a human/console team token (`axis`/`r`/`1`, `allies`/`b`/`2`, `spec`/`s`/`3`).
    #[must_use]
    pub fn parse(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "axis" | "r" | "red" | "1" => Some(Self::Axis),
            "allies" | "allied" | "b" | "blue" | "2" => Some(Self::Allies),
            "spec" | "spectator" | "s" | "3" => Some(Self::Spectator),
            _ => None,
        }
    }

    /// W:ET `team` client command argument (`"r"`, `"b"`, `"s"`).
    #[inline]
    #[must_use]
    pub const fn et_team_cmd_arg(self) -> &'static str {
        match self {
            Self::Axis => "r",
            Self::Allies => "b",
            Self::Spectator => "s",
        }
    }
}

/// Runtime dynamic gate attached to a navmesh polygon or off-mesh link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DynamicGateKind {
    /// `func_constructible` bridge or ramp: passable only while `built == true`.
    ConstructibleBridge { built: bool },
    /// `func_explosive` wall or barricade: passable only once `destroyed == true`.
    ExplosiveBarricade { destroyed: bool },
    /// Team-restricted door (`func_door` / `team_WOLF_checkpoint` door): passable for `owner`,
    /// and optionally for an enemy Covert Ops wearing a stolen disguise.
    TeamDoor {
        owner: BotTeam,
        allow_disguised_covert: bool,
    },
    /// Generic script-controlled gate/barrier.
    Locked { open: bool },
}

impl DynamicGateKind {
    /// Returns `true` if an agent on `team` (with optional stolen-uniform Covert Ops disguise)
    /// may legally route through this dynamic gate.
    #[inline]
    #[must_use]
    pub const fn is_passable(self, team: BotTeam, disguised_covert: bool) -> bool {
        match self {
            Self::ConstructibleBridge { built } => built,
            Self::ExplosiveBarricade { destroyed } => destroyed,
            Self::TeamDoor {
                owner,
                allow_disguised_covert,
            } => {
                matches!(
                    (team, owner),
                    (BotTeam::Axis, BotTeam::Axis) | (BotTeam::Allies, BotTeam::Allies)
                ) || (allow_disguised_covert
                    && disguised_covert
                    && matches!(
                        (team, owner),
                        (BotTeam::Axis, BotTeam::Allies) | (BotTeam::Allies, BotTeam::Axis)
                    ))
            }
            Self::Locked { open } => open,
        }
    }
}

/// Mutable runtime state of map-scripted dynamic navmesh gates (bridges, barriers, team doors).
///
/// Every state change bumps [`Self::generation`], allowing bots to immediately detect stale routes
/// and repath around newly blocked or newly opened map geometry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DynamicNavState {
    poly_gates: HashMap<NavPolyRef, DynamicGateKind>,
    offmesh_gates: HashMap<usize, DynamicGateKind>,
    generation: u64,
}

impl DynamicNavState {
    /// Create an empty dynamic navmesh state (all baked polygons/links passable).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Monotonically increasing revision bumped whenever any dynamic gate changes.
    #[inline]
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Attach or update a dynamic gate on polygon `poly_ref`.
    pub fn set_poly_gate(&mut self, poly_ref: NavPolyRef, gate: DynamicGateKind) {
        if self.poly_gates.get(&poly_ref) != Some(&gate) {
            self.poly_gates.insert(poly_ref, gate);
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Remove any dynamic gate on polygon `poly_ref`.
    pub fn clear_poly_gate(&mut self, poly_ref: NavPolyRef) {
        if self.poly_gates.remove(&poly_ref).is_some() {
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Attach or update a dynamic gate on off-mesh link `link_idx`.
    pub fn set_offmesh_gate(&mut self, link_idx: usize, gate: DynamicGateKind) {
        if self.offmesh_gates.get(&link_idx) != Some(&gate) {
            self.offmesh_gates.insert(link_idx, gate);
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Remove any dynamic gate on off-mesh link `link_idx`.
    pub fn clear_offmesh_gate(&mut self, link_idx: usize) {
        if self.offmesh_gates.remove(&link_idx).is_some() {
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Convenience helper toggling a `func_constructible` bridge polygon.
    pub fn set_bridge_built(&mut self, poly_ref: NavPolyRef, built: bool) {
        self.set_poly_gate(poly_ref, DynamicGateKind::ConstructibleBridge { built });
    }

    /// Convenience helper toggling a `func_explosive` barricade polygon.
    pub fn set_barricade_destroyed(&mut self, poly_ref: NavPolyRef, destroyed: bool) {
        self.set_poly_gate(poly_ref, DynamicGateKind::ExplosiveBarricade { destroyed });
    }

    /// Convenience helper configuring a team-restricted door polygon.
    pub fn set_team_door(
        &mut self,
        poly_ref: NavPolyRef,
        owner: BotTeam,
        allow_disguised_covert: bool,
    ) {
        self.set_poly_gate(
            poly_ref,
            DynamicGateKind::TeamDoor {
                owner,
                allow_disguised_covert,
            },
        );
    }

    /// Returns `true` if `poly_ref` is passable for an agent on `team`.
    #[inline]
    #[must_use]
    pub fn is_poly_passable(
        &self,
        poly_ref: NavPolyRef,
        team: BotTeam,
        disguised_covert: bool,
    ) -> bool {
        self.poly_gates
            .get(&poly_ref)
            .is_none_or(|gate| gate.is_passable(team, disguised_covert))
    }

    /// Returns `true` if off-mesh link `link_idx` is passable for an agent on `team`.
    #[inline]
    #[must_use]
    pub fn is_offmesh_passable(
        &self,
        link_idx: usize,
        team: BotTeam,
        disguised_covert: bool,
    ) -> bool {
        self.offmesh_gates
            .get(&link_idx)
            .is_none_or(|gate| gate.is_passable(team, disguised_covert))
    }

    /// Clear all dynamic gates (e.g. on map change).
    pub fn clear(&mut self) {
        if !self.poly_gates.is_empty() || !self.offmesh_gates.is_empty() {
            self.poly_gates.clear();
            self.offmesh_gates.clear();
            self.generation = self.generation.wrapping_add(1);
        }
    }
}

/// Per-area traversal cost multipliers applied during A* search (must remain positive).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AreaCostWeights {
    pub walkable: f32,
    pub road_vehicle: f32,
    pub stair: f32,
    pub doorway: f32,
    pub crouch: f32,
    pub water: f32,
    pub ladder: f32,
    pub drop: f32,
}

impl Default for AreaCostWeights {
    fn default() -> Self {
        Self {
            walkable: 1.0,
            road_vehicle: 0.9,
            stair: 1.15,
            doorway: 1.1,
            crouch: 1.5,
            water: 2.0,
            ladder: 2.2,
            drop: 1.4,
        }
    }
}

impl AreaCostWeights {
    /// Positive traversal cost multiplier for a polygon or off-mesh link carrying `area_flags`.
    #[must_use]
    pub fn multiplier(&self, area_flags: u32) -> f32 {
        let mut cost = if (area_flags & NAV_AREA_ROAD_VEHICLE) != 0 {
            self.road_vehicle
        } else if (area_flags & NAV_AREA_WALKABLE) != 0 {
            self.walkable
        } else {
            1.0
        };
        if (area_flags & NAV_AREA_STAIR) != 0 {
            cost = cost.max(self.stair);
        }
        if (area_flags & NAV_AREA_DOORWAY) != 0 {
            cost = cost.max(self.doorway);
        }
        if (area_flags & NAV_AREA_CROUCH) != 0 {
            cost = cost.max(self.crouch);
        }
        if (area_flags & NAV_AREA_WATER) != 0 {
            cost = cost.max(self.water);
        }
        if (area_flags & NAV_AREA_LADDER) != 0 {
            cost = cost.max(self.ladder);
        }
        if (area_flags & NAV_AREA_DROP) != 0 {
            cost = cost.max(self.drop);
        }
        if cost.is_finite() && cost > 0.05 {
            cost
        } else {
            1.0
        }
    }

    /// Smallest positive multiplier in this table so the Euclidean heuristic stays admissible.
    #[inline]
    #[must_use]
    fn min_admissible_scale(&self) -> f32 {
        let min_v = self
            .walkable
            .min(self.road_vehicle)
            .min(self.stair)
            .min(self.doorway)
            .min(self.crouch)
            .min(self.water)
            .min(self.ladder)
            .min(self.drop);
        if min_v.is_finite() && min_v > 0.05 {
            min_v.min(1.0)
        } else {
            0.05
        }
    }
}

/// Filtering, clearance, team/disguise, and iteration-budget parameters for navmesh pathfinding.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathFilter {
    /// At least one bit in `include_areas` must be set on a polygon/link (unless `0`, which
    /// allows any area not excluded).
    pub include_areas: u32,
    /// Polygons/links with any bit in `exclude_areas` set are rejected.
    pub exclude_areas: u32,
    /// Minimum required horizontal [`NavPoly::clearance_radius`] (Quake units).
    pub min_clearance: f32,
    /// Agent team used for team-door dynamic gates.
    pub team: BotTeam,
    /// `true` when the agent is a Covert Ops wearing an enemy disguise (allows enemy team doors).
    pub disguised_covert: bool,
    /// Per-area traversal cost weights.
    pub costs: AreaCostWeights,
    /// Maximum A* polygon expansions before terminating cleanly.
    pub max_expansions: usize,
    /// Maximum distance (Quake units) when snapping start/goal positions onto the navmesh.
    pub max_snap_distance: f32,
}

impl Default for PathFilter {
    fn default() -> Self {
        Self::infantry(BotTeam::Axis, false)
    }
}

impl PathFilter {
    /// Standard infantry filter (`18u` hull clearance, all known areas allowed).
    #[must_use]
    pub fn infantry(team: BotTeam, disguised_covert: bool) -> Self {
        Self {
            include_areas: NAV_AREA_KNOWN_MASK,
            exclude_areas: 0,
            min_clearance: DEFAULT_INFANTRY_CLEARANCE,
            team,
            disguised_covert,
            costs: AreaCostWeights::default(),
            max_expansions: DEFAULT_MAX_PATH_EXPANSIONS,
            max_snap_distance: DEFAULT_NAV_SNAP_DISTANCE,
        }
    }

    /// Ground vehicle filter (wide clearance, excludes ladders/crouch/drops).
    #[must_use]
    pub fn vehicle(team: BotTeam, clearance_radius: f32) -> Self {
        Self {
            include_areas: NAV_AREA_ROAD_VEHICLE | NAV_AREA_WALKABLE,
            exclude_areas: NAV_AREA_CROUCH | NAV_AREA_LADDER | NAV_AREA_DROP | NAV_AREA_DOORWAY,
            min_clearance: clearance_radius.max(DEFAULT_VEHICLE_CLEARANCE),
            team,
            disguised_covert: false,
            costs: AreaCostWeights {
                road_vehicle: 0.75,
                walkable: 1.25,
                ..AreaCostWeights::default()
            },
            max_expansions: DEFAULT_MAX_PATH_EXPANSIONS,
            max_snap_distance: DEFAULT_NAV_SNAP_DISTANCE,
        }
    }

    /// Returns `true` if `poly` passes area, clearance, and dynamic-gate checks.
    #[inline]
    #[must_use]
    pub fn allows_poly(
        &self,
        poly: &NavPoly,
        poly_ref: NavPolyRef,
        dynamic: &DynamicNavState,
    ) -> bool {
        if (poly.area_flags & self.exclude_areas) != 0 {
            return false;
        }
        if self.include_areas != 0 && (poly.area_flags & self.include_areas) == 0 {
            return false;
        }
        if !poly.clearance_radius.is_finite() || poly.clearance_radius < self.min_clearance {
            return false;
        }
        dynamic.is_poly_passable(poly_ref, self.team, self.disguised_covert)
    }

    /// Returns `true` if off-mesh `link` passes area and dynamic-gate checks.
    #[inline]
    #[must_use]
    pub fn allows_offmesh(
        &self,
        link: &NavOffMeshLink,
        link_idx: usize,
        dynamic: &DynamicNavState,
    ) -> bool {
        if (link.area_flags & self.exclude_areas) != 0 {
            return false;
        }
        if self.include_areas != 0 && (link.area_flags & self.include_areas) == 0 {
            return false;
        }
        if !link.start.is_finite() || !link.end.is_finite() {
            return false;
        }
        dynamic.is_offmesh_passable(link_idx, self.team, self.disguised_covert)
    }
}

/// Single smoothed waypoint produced by funnel string-pulling over an A* polygon corridor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NavWaypoint {
    /// Waypoint world position in native id Tech 3 Z-up Quake units.
    pub pos: Vec3,
    /// `NAV_AREA_*` traversal flags active while moving toward / across this waypoint.
    pub area_flags: u32,
    /// Associated navmesh polygon, if any.
    pub poly: Option<NavPolyRef>,
    /// Index into [`EgwNavMesh::offmesh_links`] when entering or exiting an off-mesh transition.
    pub offmesh_link: Option<usize>,
    /// `true` when this waypoint marks the destination endpoint of [`Self::offmesh_link`].
    pub is_offmesh_exit: bool,
}

/// Complete or partial smoothed navigation path returned by [`find_path`].
#[derive(Debug, Clone, PartialEq)]
pub struct NavPath {
    /// Tight, corner-hugging waypoints from start to goal (including off-mesh entry/exit points).
    pub waypoints: Vec<NavWaypoint>,
    /// Sequence of traversed navmesh polygons from start polygon to reached polygon.
    pub corridor: Vec<NavPolyRef>,
    /// Total weighted A* traversal cost.
    pub total_cost: f32,
    /// `true` if the goal was unreachable or expansion budget expired and this path terminates at
    /// the closest reachable polygon.
    pub partial: bool,
    /// Number of A* polygon expansions consumed by this query.
    pub expansions: usize,
    /// [`DynamicNavState::generation`] observed when this path was planned.
    pub nav_generation: u64,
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
    find_path_with_options(nav, start, goal, filter, dynamic, false)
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
    find_path_with_options(nav, start, goal, filter, dynamic, true)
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

    let mut best_dist_sq = max_dist * max_dist;
    let mut best: Option<(NavPolyRef, Vec3, f32)> = None;

    for (tile_idx, tile) in nav.tiles.iter().enumerate() {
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
            let Ok(poly_u16) = u16::try_from(poly_idx) else {
                break;
            };
            let poly_ref = NavPolyRef::new(tile_u16, poly_u16);
            if !filter.allows_poly(poly, poly_ref, dynamic) {
                continue;
            }
            if aabb_distance_squared(pos, poly.mins, poly.maxs) > best_dist_sq {
                continue;
            }
            let closest = closest_point_on_poly(tile, poly, pos);
            if !closest.is_finite() {
                continue;
            }
            let dist_sq = pos.distance_squared(closest);
            if dist_sq <= best_dist_sq && (best.is_none() || dist_sq < best_dist_sq) {
                best_dist_sq = dist_sq;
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
    let mut best_dist_sq = max_dist_sq;
    let mut best: Option<(NavPolyRef, Vec3, bool)> = None;

    for (tile_idx, tile) in nav.tiles.iter().enumerate() {
        if tile.polys.is_empty() {
            continue;
        }
        if aabb_distance_squared(pos, tile.mins, tile.maxs) > best_dist_sq + TIE_EPS_SQ {
            continue;
        }
        let Ok(tile_u16) = u16::try_from(tile_idx) else {
            break;
        };
        for (poly_idx, poly) in tile.polys.iter().enumerate() {
            let Ok(poly_u16) = u16::try_from(poly_idx) else {
                break;
            };
            if aabb_distance_squared(pos, poly.mins, poly.maxs) > best_dist_sq + TIE_EPS_SQ {
                continue;
            }
            let closest = closest_point_on_poly(tile, poly, pos);
            if !closest.is_finite() {
                continue;
            }
            let dist_sq = pos.distance_squared(closest);
            if dist_sq > max_dist_sq {
                continue;
            }
            let poly_ref = NavPolyRef::new(tile_u16, poly_u16);
            let passable = filter.allows_poly(poly, poly_ref, dynamic);
            let closer = dist_sq + TIE_EPS_SQ < best_dist_sq;
            let tied = (dist_sq - best_dist_sq).abs() <= TIE_EPS_SQ;
            let better = best.is_none_or(|(_, _, bp)| closer || (tied && passable && !bp));
            if better {
                best_dist_sq = dist_sq;
                best = Some((poly_ref, closest, passable));
            }
        }
    }

    best.and_then(|(poly_ref, closest, passable)| {
        passable.then_some((poly_ref, closest, best_dist_sq.sqrt()))
    })
}

#[derive(Debug, Clone, Copy)]
struct OffMeshEdge {
    target: NavPolyRef,
    link_idx: usize,
    entry: Vec3,
    exit: Vec3,
    area_flags: u32,
}

#[derive(Debug, Clone, Copy)]
enum StepTransition {
    Start,
    Portal {
        left: Vec3,
        right: Vec3,
    },
    OffMesh {
        link_idx: usize,
        entry: Vec3,
        exit: Vec3,
        area_flags: u32,
    },
}

#[derive(Debug, Clone, Copy)]
struct CorridorStep {
    poly: NavPolyRef,
    area_flags: u32,
    via: StepTransition,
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
    let goal_hit = find_nearest_goal_poly(nav, goal, filter.max_snap_distance, filter, dynamic);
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

    // Build O(1) outgoing off-mesh adjacency index only when off-mesh links exist.
    let mut offmesh_adj: HashMap<NavPolyRef, Vec<OffMeshEdge>> = HashMap::new();
    for (link_idx, link) in nav.offmesh_links.iter().enumerate() {
        if !filter.allows_offmesh(link, link_idx, dynamic) {
            continue;
        }
        if let (Some(sp), Some(ep)) = (link.start_poly, link.end_poly) {
            offmesh_adj.entry(sp).or_default().push(OffMeshEdge {
                target: ep,
                link_idx,
                entry: link.start,
                exit: link.end,
                area_flags: link.area_flags,
            });
            if link.bidirectional {
                offmesh_adj.entry(ep).or_default().push(OffMeshEdge {
                    target: sp,
                    link_idx,
                    entry: link.end,
                    exit: link.start,
                    area_flags: link.area_flags,
                });
            }
        }
    }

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

        // 1. Expand intra-tile and cross-tile portal links.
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
            let step_dist = cur_pos.distance(next_pos);
            let step_cost = step_dist * filter.costs.multiplier(next_poly.area_flags);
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

        // 2. Expand off-mesh traversal links (ladders, drops, jump pads, doors).
        if let Some(edges) = offmesh_adj.get(&current.poly) {
            for &edge in edges {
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

/// Ensures `(left, right)` are oriented consistently relative to `from -> to` in right-handed
/// Z-up XY space (`left` CCW / positive cross product relative to travel direction).
#[inline]
fn orient_portal_for_travel(from: Vec3, to: Vec3, left: Vec3, right: Vec3) -> (Vec3, Vec3) {
    let dir = Vec2::new(to.x - from.x, to.y - from.y);
    let to_left = Vec2::new(left.x - from.x, left.y - from.y);
    let to_right = Vec2::new(right.x - from.x, right.y - from.y);
    let cross_left = dir.x * to_left.y - dir.y * to_left.x;
    let cross_right = dir.x * to_right.y - dir.y * to_right.x;
    if cross_left < cross_right {
        (right, left)
    } else {
        (left, right)
    }
}

/// Double signed triangle area in XY (`> 0` when `c` is CCW / left of `a -> b`).
#[inline]
fn tri_area_2d(a: Vec3, b: Vec3, c: Vec3) -> f32 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

#[inline]
fn xy_near(a: Vec3, b: Vec3) -> bool {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    dx * dx + dy * dy <= 1e-4
}

#[derive(Debug, Clone, Copy)]
struct FunnelPortal {
    left: Vec3,
    right: Vec3,
    area_flags: u32,
    poly: NavPolyRef,
}

/// Runs the Simple Stupid Funnel Algorithm across contiguous portal runs while preserving exact
/// off-mesh link entry/exit waypoints and special-area transitions.
fn smooth_corridor_with_funnel(
    steps: &[CorridorStep],
    start_pos: Vec3,
    end_pos: Vec3,
) -> Vec<NavWaypoint> {
    if steps.is_empty() {
        return Vec::new();
    }

    let mut out: Vec<NavWaypoint> = Vec::new();
    let mut run_start = start_pos;
    let mut run_start_poly = steps[0].poly;
    let mut run_start_area = steps[0].area_flags;
    let mut portals: Vec<FunnelPortal> = Vec::new();

    for step in steps.iter().skip(1) {
        match step.via {
            StepTransition::Start => {}
            StepTransition::Portal { left, right } => {
                portals.push(FunnelPortal {
                    left,
                    right,
                    area_flags: step.area_flags,
                    poly: step.poly,
                });
            }
            StepTransition::OffMesh {
                link_idx,
                entry,
                exit,
                area_flags,
            } => {
                let entry_poly = portals.last().map_or(run_start_poly, |p| p.poly);
                // Smooth the portal run leading up to the off-mesh entry point.
                let segment = funnel_string_pull(
                    run_start,
                    run_start_poly,
                    run_start_area,
                    entry,
                    entry_poly,
                    area_flags,
                    &portals,
                );
                append_waypoints(&mut out, &segment);
                // Tag the off-mesh entry and exit explicitly for locomotion (ladder/drop/door).
                push_waypoint_dedup(
                    &mut out,
                    NavWaypoint {
                        pos: entry,
                        area_flags,
                        poly: Some(entry_poly),
                        offmesh_link: Some(link_idx),
                        is_offmesh_exit: false,
                    },
                );
                push_waypoint_dedup(
                    &mut out,
                    NavWaypoint {
                        pos: exit,
                        area_flags: step.area_flags,
                        poly: Some(step.poly),
                        offmesh_link: Some(link_idx),
                        is_offmesh_exit: true,
                    },
                );
                portals.clear();
                run_start = exit;
                run_start_poly = step.poly;
                run_start_area = step.area_flags;
            }
        }
    }

    let last = steps[steps.len() - 1];
    let tail = funnel_string_pull(
        run_start,
        run_start_poly,
        run_start_area,
        end_pos,
        last.poly,
        last.area_flags,
        &portals,
    );
    append_waypoints(&mut out, &tail);
    out
}

fn push_waypoint_dedup(out: &mut Vec<NavWaypoint>, wp: NavWaypoint) {
    if let Some(prev) = out.last_mut()
        && prev.pos.distance_squared(wp.pos) <= 1.0
    {
        if wp.offmesh_link.is_some() {
            *prev = wp;
        } else {
            prev.area_flags |= wp.area_flags & SPECIAL_TRAVERSAL_AREAS;
        }
        return;
    }
    out.push(wp);
}

fn append_waypoints(out: &mut Vec<NavWaypoint>, slice: &[NavWaypoint]) {
    for &wp in slice {
        push_waypoint_dedup(out, wp);
    }
}

/// Classic Simple Stupid Funnel Algorithm (SSFA) in right-handed Z-up XY space with Z
/// interpolation across special-area portal crossings.
fn funnel_string_pull(
    start: Vec3,
    start_poly: NavPolyRef,
    start_area: u32,
    end: Vec3,
    end_poly: NavPolyRef,
    end_area: u32,
    portals: &[FunnelPortal],
) -> Vec<NavWaypoint> {
    let mut full_portals: Vec<FunnelPortal> = Vec::with_capacity(portals.len() + 2);
    full_portals.push(FunnelPortal {
        left: start,
        right: start,
        area_flags: start_area,
        poly: start_poly,
    });
    full_portals.extend_from_slice(portals);
    full_portals.push(FunnelPortal {
        left: end,
        right: end,
        area_flags: end_area,
        poly: end_poly,
    });

    let mut raw_corners: Vec<(Vec3, usize, u32, NavPolyRef)> = Vec::new();
    raw_corners.push((start, 0, start_area, start_poly));

    let mut portal_apex = start;
    let mut portal_left = start;
    let mut portal_right = start;
    let mut left_index = 0usize;
    let mut right_index = 0usize;

    let mut i = 1usize;
    while i < full_portals.len() {
        let left = full_portals[i].left;
        let right = full_portals[i].right;

        // Right vertex update: in right-handed Z-up XY, `tri_area_2d(apex, portal_right, right) >=
        // 0` means `right` moves CCW (inward toward the funnel).
        if tri_area_2d(portal_apex, portal_right, right) >= 0.0 {
            if xy_near(portal_apex, portal_right)
                || tri_area_2d(portal_apex, portal_left, right) < 0.0
            {
                portal_right = right;
                right_index = i;
            } else {
                // Right crossed over left: emit left corner and restart funnel from left_index.
                let corner_meta = full_portals[left_index];
                raw_corners.push((
                    portal_left,
                    left_index,
                    corner_meta.area_flags,
                    corner_meta.poly,
                ));
                portal_apex = portal_left;
                let apex_index = left_index;
                portal_left = portal_apex;
                portal_right = portal_apex;
                left_index = apex_index;
                right_index = apex_index;
                i = apex_index + 1;
                continue;
            }
        }

        // Left vertex update: `tri_area_2d(apex, portal_left, left) <= 0` means `left` moves CW
        // (inward toward the funnel).
        if tri_area_2d(portal_apex, portal_left, left) <= 0.0 {
            if xy_near(portal_apex, portal_left)
                || tri_area_2d(portal_apex, portal_right, left) > 0.0
            {
                portal_left = left;
                left_index = i;
            } else {
                // Left crossed over right: emit right corner and restart funnel from right_index.
                let corner_meta = full_portals[right_index];
                raw_corners.push((
                    portal_right,
                    right_index,
                    corner_meta.area_flags,
                    corner_meta.poly,
                ));
                portal_apex = portal_right;
                let apex_index = right_index;
                portal_left = portal_apex;
                portal_right = portal_apex;
                left_index = apex_index;
                right_index = apex_index;
                i = apex_index + 1;
                continue;
            }
        }

        i += 1;
    }

    let last_idx = full_portals.len() - 1;
    raw_corners.push((end, last_idx, end_area, end_poly));

    // Inject special-area portal crossings (crouch, water, ladder, doorway) with interpolated Z so
    // locomotion receives exact posture/medium transition points without losing funnel tightness.
    let mut out: Vec<NavWaypoint> = Vec::with_capacity(raw_corners.len());
    for win in raw_corners.windows(2) {
        let (p0, idx0, area0, poly0) = win[0];
        let (p1, idx1, area1, poly1) = win[1];
        push_waypoint_dedup(
            &mut out,
            NavWaypoint {
                pos: p0,
                area_flags: area0,
                poly: Some(poly0),
                offmesh_link: None,
                is_offmesh_exit: false,
            },
        );
        let mut active_special = area0 & SPECIAL_TRAVERSAL_AREAS;
        for portal in full_portals.iter().take(idx1).skip(idx0 + 1) {
            let portal_special = portal.area_flags & SPECIAL_TRAVERSAL_AREAS;
            if portal_special != active_special {
                let crossing = segment_portal_crossing(p0, p1, portal.left, portal.right);
                push_waypoint_dedup(
                    &mut out,
                    NavWaypoint {
                        pos: crossing,
                        area_flags: portal.area_flags,
                        poly: Some(portal.poly),
                        offmesh_link: None,
                        is_offmesh_exit: false,
                    },
                );
                active_special = portal_special;
            }
        }
        push_waypoint_dedup(
            &mut out,
            NavWaypoint {
                pos: p1,
                area_flags: area1,
                poly: Some(poly1),
                offmesh_link: None,
                is_offmesh_exit: false,
            },
        );
    }

    out
}

/// Computes the crossing point in 3D where travel segment `seg_a -> seg_b` intersects portal edge
/// `portal_left -> portal_right` in XY, interpolating Z along the portal segment.
fn segment_portal_crossing(
    seg_a: Vec3,
    seg_b: Vec3,
    portal_left: Vec3,
    portal_right: Vec3,
) -> Vec3 {
    let r = Vec2::new(seg_b.x - seg_a.x, seg_b.y - seg_a.y);
    let s = Vec2::new(
        portal_right.x - portal_left.x,
        portal_right.y - portal_left.y,
    );
    let denom = r.x * s.y - r.y * s.x;
    if denom.abs() > 1e-5 {
        let qp = Vec2::new(portal_left.x - seg_a.x, portal_left.y - seg_a.y);
        let u = (qp.x * r.y - qp.y * r.x) / denom;
        let u_clamped = u.clamp(0.0, 1.0);
        return portal_left.lerp(portal_right, u_clamped);
    }
    portal_left.lerp(portal_right, 0.5)
}

#[inline]
fn aabb_distance_squared(p: Vec3, mins: Vec3, maxs: Vec3) -> f32 {
    let clamped = p.clamp(mins, maxs);
    p.distance_squared(clamped)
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
