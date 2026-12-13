use std::collections::HashMap;

use etgold_bsp::{
    NAV_AREA_CROUCH, NAV_AREA_DOORWAY, NAV_AREA_DROP, NAV_AREA_KNOWN_MASK, NAV_AREA_LADDER,
    NAV_AREA_ROAD_VEHICLE, NAV_AREA_STAIR, NAV_AREA_WALKABLE, NAV_AREA_WATER, NavOffMeshLink,
    NavPoly, NavPolyRef,
};
use etgold_physics::bg_classes::{TEAM_ALLIES, TEAM_AXIS};
use glam::Vec3;

use crate::interest::EntityTeam;

/// Default maximum A* polygon expansions per path query so huge/adversarial navmeshes never stall
/// a 20 Hz server tick.
pub const DEFAULT_MAX_PATH_EXPANSIONS: usize = 16_384;

/// Default maximum snap distance (Quake units) when locating start/goal polygons on the navmesh.
pub const DEFAULT_NAV_SNAP_DISTANCE: f32 = 512.0;

/// Standard W:ET infantry horizontal hull clearance radius (Quake units).
pub const DEFAULT_INFANTRY_CLEARANCE: f32 = 18.0;

/// Conservative horizontal clearance radius for wheeled/tracked vehicles (Quake units).
pub const DEFAULT_VEHICLE_CLEARANCE: f32 = 64.0;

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

    /// Dense two-team array index (`Axis -> 0`, `Allies -> 1`, `Spectator -> None`).
    #[inline]
    #[must_use]
    pub const fn team_index(self) -> Option<usize> {
        match self {
            Self::Axis => Some(0),
            Self::Allies => Some(1),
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

/// Runtime dynamic gate attached to a navmesh polygon.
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
    generation: u64,
}

impl DynamicNavState {
    /// Create an empty dynamic navmesh state (all baked polygons passable).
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

    /// Clear all dynamic gates (e.g. on map change).
    pub fn clear(&mut self) {
        if !self.poly_gates.is_empty() {
            self.poly_gates.clear();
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
            road_vehicle: 0.85,
            stair: 1.15,
            doorway: 1.1,
            crouch: 1.5,
            water: 12.0,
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
    pub(super) fn min_admissible_scale(&self) -> f32 {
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
    /// Minimum required polygon surface normal Z (`0.0` = no extra slope limit beyond navmesh
    /// walkability; vehicles set this from `max_climb_deg` so trucks don't route over steep hills).
    pub min_normal_z: f32,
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
            min_normal_z: 0.0,
            team,
            disguised_covert,
            costs: AreaCostWeights::default(),
            max_expansions: DEFAULT_MAX_PATH_EXPANSIONS,
            max_snap_distance: DEFAULT_NAV_SNAP_DISTANCE,
        }
    }

    /// Ground vehicle filter (wide clearance, excludes ladders/crouch/drops/water).
    #[must_use]
    pub fn vehicle(team: BotTeam, clearance_radius: f32) -> Self {
        Self {
            include_areas: NAV_AREA_ROAD_VEHICLE | NAV_AREA_WALKABLE,
            exclude_areas: NAV_AREA_CROUCH
                | NAV_AREA_LADDER
                | NAV_AREA_DROP
                | NAV_AREA_DOORWAY
                | NAV_AREA_WATER,
            min_clearance: clearance_radius.max(DEFAULT_VEHICLE_CLEARANCE),
            min_normal_z: 0.80,
            team,
            disguised_covert: false,
            costs: AreaCostWeights {
                road_vehicle: 1.0,
                walkable: 1.65,
                ..AreaCostWeights::default()
            },
            max_expansions: DEFAULT_MAX_PATH_EXPANSIONS,
            max_snap_distance: DEFAULT_NAV_SNAP_DISTANCE,
        }
    }

    /// Pure watercraft filter (buoyant vessels restricted to `NAV_AREA_WATER` with wide goal snap
    /// so inland objectives resolve to the nearest navigable shoreline landing point).
    #[must_use]
    pub fn watercraft(team: BotTeam, clearance_radius: f32) -> Self {
        Self {
            include_areas: NAV_AREA_WATER,
            exclude_areas: NAV_AREA_CROUCH | NAV_AREA_LADDER | NAV_AREA_DROP | NAV_AREA_DOORWAY,
            min_clearance: clearance_radius.clamp(DEFAULT_INFANTRY_CLEARANCE, 64.0),
            min_normal_z: 0.0,
            team,
            disguised_covert: false,
            costs: AreaCostWeights {
                water: 1.0,
                ..AreaCostWeights::default()
            },
            max_expansions: DEFAULT_MAX_PATH_EXPANSIONS,
            max_snap_distance: 4_096.0,
        }
    }

    /// Amphibious vehicle filter (traverses roads, open terrain, and navigable water).
    #[must_use]
    pub fn amphibious(team: BotTeam, clearance_radius: f32) -> Self {
        Self {
            include_areas: NAV_AREA_ROAD_VEHICLE | NAV_AREA_WALKABLE | NAV_AREA_WATER,
            exclude_areas: NAV_AREA_CROUCH | NAV_AREA_LADDER | NAV_AREA_DROP | NAV_AREA_DOORWAY,
            min_clearance: clearance_radius.max(DEFAULT_VEHICLE_CLEARANCE),
            min_normal_z: 0.80,
            team,
            disguised_covert: false,
            costs: AreaCostWeights {
                road_vehicle: 1.0,
                walkable: 2.2,
                water: 1.35,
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
        // Buoyant hulls float on the water plane rather than climbing the submerged seabed slope.
        if (poly.area_flags & NAV_AREA_WATER) == 0
            && self.min_normal_z > 0.0
            && poly.normal.z.is_finite()
            && poly.normal.length_squared() > 0.01
            && poly.normal.z < self.min_normal_z
        {
            return false;
        }
        dynamic.is_poly_passable(poly_ref, self.team, self.disguised_covert)
    }

    /// Returns `true` if off-mesh `link` passes area and finite-endpoint checks.
    #[inline]
    #[must_use]
    pub fn allows_offmesh(
        &self,
        link: &NavOffMeshLink,
        _link_idx: usize,
        _dynamic: &DynamicNavState,
    ) -> bool {
        if (link.area_flags & self.exclude_areas) != 0 {
            return false;
        }
        if self.include_areas != 0 && (link.area_flags & self.include_areas) == 0 {
            return false;
        }
        link.start.is_finite() && link.end.is_finite()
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
    /// Index into [`etgold_bsp::EgwNavMesh::offmesh_links`] when entering or exiting an off-mesh
    /// transition.
    pub offmesh_link: Option<usize>,
    /// `true` when this waypoint marks the destination endpoint of [`Self::offmesh_link`].
    pub is_offmesh_exit: bool,
}

/// Complete or partial smoothed navigation path returned by [`super::find_path`].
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
