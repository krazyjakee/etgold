//! Domain snapshot primitives carried by [`BotDebugSnapshot`] in id Tech 3 Z-up space.

use glam::Vec3;
use serde::{Deserialize, Serialize};

use super::{BotDebugLayers, BotDebugWireError};

/// Single convex `ENAV1` navmesh polygon exported for overlay visualization (id Tech 3 Z-up).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DebugNavPoly {
    /// World-space Z-up convex vertices (`3..=MAX_DEBUG_POLY_VERTS`).
    pub verts: Vec<Vec3>,
    /// Raw `NAV_AREA_*` bitmask (including any packed dynamic gate ID in the upper 16 bits).
    pub area_flags: u32,
    /// Conservative horizontal clearance radius in Quake units.
    pub clearance_radius: f32,
    /// Source `NavTile` index.
    pub tile_idx: u16,
    /// Source polygon index within the tile.
    pub poly_idx: u16,
}

/// Passability state of a dynamic navmesh gate volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum DebugGateState {
    /// Open / passable for both teams (e.g. built bridge or blown barricade).
    Open = 0,
    /// Closed / impassable for both teams (e.g. unbuilt bridge or intact barricade).
    Closed = 1,
    /// Team-restricted door passable only by Axis.
    TeamAxis = 2,
    /// Team-restricted door passable only by Allies.
    TeamAllies = 3,
    /// Axis team door also passable by disguised Allied Covert Ops.
    TeamAxisCovertOk = 4,
    /// Allied team door also passable by disguised Axis Covert Ops.
    TeamAlliesCovertOk = 5,
}

impl DebugGateState {
    pub(super) fn from_u8(v: u8) -> Result<Self, BotDebugWireError> {
        match v {
            0 => Ok(Self::Open),
            1 => Ok(Self::Closed),
            2 => Ok(Self::TeamAxis),
            3 => Ok(Self::TeamAllies),
            4 => Ok(Self::TeamAxisCovertOk),
            5 => Ok(Self::TeamAlliesCovertOk),
            _ => Err(BotDebugWireError::InvalidEnum {
                context: "DebugGateState",
                value: v,
            }),
        }
    }

    /// Short human-readable label for inspector UI.
    #[inline]
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Open => "OPEN",
            Self::Closed => "CLOSED",
            Self::TeamAxis => "AXIS DOOR",
            Self::TeamAllies => "ALLIES DOOR",
            Self::TeamAxisCovertOk => "AXIS DOOR (CVOPS)",
            Self::TeamAlliesCovertOk => "ALLIES DOOR (CVOPS)",
        }
    }
}

/// Dynamic navmesh gate bounding volume in id Tech 3 Z-up world coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DebugDynamicGate {
    /// Axial AABB minimum in Z-up Quake units.
    pub mins: Vec3,
    /// Axial AABB maximum in Z-up Quake units.
    pub maxs: Vec3,
    /// Optional inline brush model gate ID (`*N`, `0` if untagged).
    pub gate_id: u16,
    /// Current runtime passability state.
    pub state: DebugGateState,
    /// Associated `NAV_AREA_*` flags.
    pub area_flags: u32,
}

/// Off-mesh traversal link (ladder, drop, jump pad, teleporter, doorway) in Z-up coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DebugOffMeshLink {
    /// Start point in Z-up Quake units.
    pub start: Vec3,
    /// End point in Z-up Quake units.
    pub end: Vec3,
    /// Capture radius around endpoints in Quake units.
    pub radius: f32,
    /// Associated `NAV_AREA_*` flags.
    pub area_flags: u32,
    /// Whether bots can traverse both `start -> end` and `end -> start`.
    pub bidirectional: bool,
}

/// Team scope for a MapGoal or route branch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum DebugGoalTeam {
    #[default]
    Both = 0,
    Axis = 1,
    Allies = 2,
}

impl DebugGoalTeam {
    pub(super) fn from_u8(v: u8) -> Result<Self, BotDebugWireError> {
        match v {
            0 => Ok(Self::Both),
            1 => Ok(Self::Axis),
            2 => Ok(Self::Allies),
            _ => Err(BotDebugWireError::InvalidEnum {
                context: "DebugGoalTeam",
                value: v,
            }),
        }
    }
}

/// Directed weighted `ROUTE` edge between a goal or parent route node and a flanking waypoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DebugRouteEdge {
    /// Edge origin in Z-up Quake units.
    pub from: Vec3,
    /// Edge destination in Z-up Quake units.
    pub to: Vec3,
    /// Relative selection weight (`> 0.0`).
    pub weight: f32,
    /// Whether this route branch & target node are currently enabled.
    pub enabled: bool,
    /// Permitted team mask.
    pub team: DebugGoalTeam,
    /// Compact label (e.g. target route node name).
    pub label: String,
}

/// Active MapGoal debug primitive with volume, aim arrow, and live reservation counts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DebugMapGoal {
    /// Deterministic blackboard goal ID.
    pub id: u64,
    /// Human-readable MapGoal name.
    pub name: String,
    /// Concise archetype tag (e.g. `"BUILD"`, `"PLANT"`, `"CAMP"`, `"DEFEND"`, `"MG42"`).
    pub kind_tag: String,
    /// Goal position in Z-up Quake units.
    pub pos: Vec3,
    /// Occupation / interaction radius in Quake units.
    pub radius: f32,
    /// Optional preferred facing/aim direction unit vector in Z-up space.
    pub aim_dir: Option<Vec3>,
    /// Whether this goal is currently active/enabled.
    pub active: bool,
    /// Team scope for coloring.
    pub team: DebugGoalTeam,
    /// Base or effective tactical priority (`0.0..=2.0`).
    pub priority: f32,
    /// Current `InProgress` user count on the blackboard.
    pub users_in_progress: u8,
    /// Configured `MaxUsers_InProgress` cap.
    pub max_in_progress: u8,
    /// Current `InUse` user count on the blackboard.
    pub users_in_use: u8,
    /// Configured `MaxUsers_InUse` cap.
    pub max_in_use: u8,
}

/// Single waypoint along the selected bot's active A* / SSFA path (Z-up).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DebugPathWaypoint {
    /// World position in Z-up Quake units.
    pub pos: Vec3,
    /// Polygon/link `NAV_AREA_*` flags at this waypoint.
    pub area_flags: u32,
    /// `true` when this waypoint marks an off-mesh transition.
    pub is_offmesh: bool,
}

/// Single perception line-of-sight probe ray emitted for the selected bot (Z-up).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DebugLosRay {
    /// Observer eye origin in Z-up Quake units.
    pub start: Vec3,
    /// Target sight point (or impact point) in Z-up Quake units.
    pub end: Vec3,
    /// `true` when line-of-sight is unobstructed (not blocked by geometry or smoke).
    pub clear: bool,
    /// Target client/entity slot (`-1` if none).
    pub target_slot: i16,
}

/// Compact vital state code for [`DebugBotSummary`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum DebugBotVital {
    #[default]
    Alive = 0,
    Wounded = 1,
    Limbo = 2,
    PostRevive = 3,
}

impl DebugBotVital {
    pub(super) fn from_u8(v: u8) -> Result<Self, BotDebugWireError> {
        match v {
            0 => Ok(Self::Alive),
            1 => Ok(Self::Wounded),
            2 => Ok(Self::Limbo),
            3 => Ok(Self::PostRevive),
            _ => Err(BotDebugWireError::InvalidEnum {
                context: "DebugBotVital",
                value: v,
            }),
        }
    }

    /// Short status tag for telemetry UI.
    #[inline]
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Alive => "ALIVE",
            Self::Wounded => "WOUNDED",
            Self::Limbo => "LIMBO",
            Self::PostRevive => "REVIVED",
        }
    }
}

/// Per-bot brain-state telemetry entry for the `debugbot` HUD table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DebugBotSummary {
    /// Server client slot index.
    pub slot: u16,
    /// Display name (truncated to [`super::MAX_DEBUG_TEXT_LEN`]).
    pub name: String,
    /// Team (`0` = Spectator, `1` = Axis, `2` = Allies).
    pub team: u8,
    /// W:ET class (`0` = Soldier, `1` = Medic, `2` = Engineer, `3` = FieldOps, `4` = CovertOps).
    pub class: u8,
    /// Current world origin in Z-up Quake units.
    pub origin: Vec3,
    /// Current health points.
    pub health: i16,
    /// W:ET vital/incapacitation state.
    pub vital: DebugBotVital,
    /// Accumulated stuck/stall timer in milliseconds.
    pub stalled_ms: u32,
    /// Concise brain/job state summary (e.g. `"PlantExplosive"`, `"CapturePoint@r4"`).
    pub job: String,
    /// Current high-level navigation goal position in Z-up space, if any.
    pub goal_pos: Option<Vec3>,
    /// Immediate steering target waypoint in Z-up space, if any.
    pub steer_target: Option<Vec3>,
    /// Remaining/total waypoints in the active path.
    pub path_waypoints: u16,
    /// `true` when the active path hit an A* cap or partial fallback.
    pub path_partial: bool,
    /// Number of currently perceived enemy targets.
    pub perceived_targets: u8,
}

/// Bounded debug overlay snapshot exported by `etgold-server` and rendered by `etgold-client`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BotDebugSnapshot {
    /// Monotonically increasing snapshot sequence number per subscriber.
    pub seq: u32,
    /// Server simulation time in milliseconds.
    pub server_time_ms: i32,
    /// Layer bitmask active when this snapshot was collected.
    pub active_layers: BotDebugLayers,
    /// Inspecting admin camera origin in Z-up Quake units.
    pub camera_origin: Vec3,
    /// Inspection radius in Quake units used to cull primitives.
    pub inspect_radius: f32,
    /// Currently selected bot slot for detailed path/LOS/brain inspection, if any.
    pub selected_bot: Option<u16>,
    /// Current `DynamicNavState` revision counter.
    pub nav_generation: u64,
    /// Nearby `ENAV1` navmesh polygons.
    pub nav_polys: Vec<DebugNavPoly>,
    /// Nearby dynamic gate volumes.
    pub gates: Vec<DebugDynamicGate>,
    /// Nearby off-mesh links.
    pub offmesh_links: Vec<DebugOffMeshLink>,
    /// Nearby weighted `ROUTE` edges.
    pub route_edges: Vec<DebugRouteEdge>,
    /// Nearby MapGoals.
    pub goals: Vec<DebugMapGoal>,
    /// Selected bot's active A* path waypoints.
    pub selected_path: Vec<DebugPathWaypoint>,
    /// Selected bot's immediate steering target.
    pub selected_steer_target: Option<Vec3>,
    /// Selected bot's perception LOS rays.
    pub los_rays: Vec<DebugLosRay>,
    /// Per-bot brain-state telemetry summaries.
    pub bots: Vec<DebugBotSummary>,
    /// `true` if any section hit its hard cap during export.
    pub truncated: bool,
}
