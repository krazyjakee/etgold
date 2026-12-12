//! Bounded, Bevy-free native ETGold wire protocol extension for bot debug & authoring overlays
//! (#226).
//!
//! All spatial primitives stay strictly in native **id Tech 3 right-handed Z-up** (`glam::Vec3`)
//! Quake units. Snapshots are serialized into a compact, hard-capped binary representation and
//! framed as chunked `bdbg` reliable server commands (`svc_serverCommand`) that are ONLY ever
//! transmitted to authorized ETGold clients that explicitly opt in, leaving Classic / non-ETGold
//! clients and snapshot entity slots 100% untouched.

use std::fmt;
use std::ops::{BitAnd, BitAndAssign, BitOr, BitOrAssign};

use glam::Vec3;
use serde::{Deserialize, Serialize};
use thiserror::Error;

mod chunks;
mod codec;
mod commands;

pub use chunks::{BotDebugChunkAssembler, encode_server_commands};
pub use codec::{decode_bot_debug_snapshot, encode_bot_debug_snapshot};
pub use commands::{
    BotDebugClientRequest, BotDebugDrawToggle, BotGoalAuthorAction, parse_bot_draw_command,
    sanitize_radius,
};

/// Binary magic header for encoded [`BotDebugSnapshot`] payloads.
pub const BOT_DEBUG_MAGIC: [u8; 4] = *b"BDBG";
/// Supported binary wire version for [`BotDebugSnapshot`].
pub const BOT_DEBUG_VERSION: u8 = 1;
/// Reliable server command prefix carrying chunked bot debug snapshots (`svc_serverCommand`).
pub const BOT_DEBUG_SERVER_CMD: &str = "bdbg";
/// Reliable client command prefix sent by ETGold clients to subscribe or author goals.
pub const BOT_DEBUG_CLIENT_CMD: &str = "botdebug";

/// Hard upper bound on a decoded binary [`BotDebugSnapshot`] payload in bytes (32 KiB).
pub const MAX_BOT_DEBUG_PAYLOAD_BYTES: usize = 32_768;
/// Maximum number of base64url server-command chunks accepted for a single snapshot.
pub const MAX_BOT_DEBUG_CHUNKS: usize = 48;
/// Maximum base64url payload characters carried per `bdbg` server command (`< MAX_STRING_CHARS`).
pub const MAX_BOT_DEBUG_CHUNK_CHARS: usize = 840;

/// Hard cap on navmesh polygons carried in a single [`BotDebugSnapshot`].
pub const MAX_DEBUG_POLYS: usize = 192;
/// Hard cap on vertices per convex navmesh polygon (`MAX_NAV_VERTS_PER_POLY`).
pub const MAX_DEBUG_POLY_VERTS: usize = 8;
/// Hard cap on dynamic gate volumes carried in a single [`BotDebugSnapshot`].
pub const MAX_DEBUG_GATES: usize = 64;
/// Hard cap on off-mesh traversal links carried in a single [`BotDebugSnapshot`].
pub const MAX_DEBUG_OFFMESH_LINKS: usize = 64;
/// Hard cap on weighted `ROUTE` edges carried in a single [`BotDebugSnapshot`].
pub const MAX_DEBUG_ROUTE_EDGES: usize = 64;
/// Hard cap on active MapGoals carried in a single [`BotDebugSnapshot`].
pub const MAX_DEBUG_GOALS: usize = 64;
/// Hard cap on A* path waypoints for the selected bot.
pub const MAX_DEBUG_PATH_WAYPOINTS: usize = 64;
/// Hard cap on perception LOS rays for the selected bot.
pub const MAX_DEBUG_LOS_RAYS: usize = 32;
/// Hard cap on per-bot brain telemetry summaries in a single snapshot.
pub const MAX_DEBUG_BOT_SUMMARIES: usize = 64;
/// Hard cap in bytes on any label/name/job string carried in a debug primitive.
pub const MAX_DEBUG_TEXT_LEN: usize = 64;

/// Default inspection radius around the admin camera in Quake units.
pub const DEFAULT_DEBUG_INSPECT_RADIUS: f32 = 1_600.0;
/// Minimum allowed inspection radius in Quake units.
pub const MIN_DEBUG_INSPECT_RADIUS: f32 = 128.0;
/// Maximum allowed inspection radius in Quake units.
pub const MAX_DEBUG_INSPECT_RADIUS: f32 = 6_144.0;

/// Bitmask of selectable bot debug overlay layers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BotDebugLayers(u16);

impl BotDebugLayers {
    /// No layers enabled (`0`).
    pub const NONE: Self = Self(0);
    /// Nearby `ENAV1` navmesh polygons colored by `NAV_AREA_*` flags (`bot draw_nav`).
    pub const NAV: Self = Self(1 << 0);
    /// Dynamic navmesh gate open/closed/team-door volumes (`bot draw_gates`).
    pub const GATES: Self = Self(1 << 1);
    /// Off-mesh traversal links (ladders, drops, doorways, jump pads, teleporters).
    pub const OFFMESH: Self = Self(1 << 2);
    /// Weighted `ROUTE` flanking graph edges (`bot draw_routes`).
    pub const ROUTES: Self = Self(1 << 3);
    /// Active MapGoal bounds, aim arrows, and reservation slot counts (`bot draw_goals`).
    pub const GOALS: Self = Self(1 << 4);
    /// Selected bot's active A* path and steering target (`bot draw_paths`).
    pub const PATHS: Self = Self(1 << 5);
    /// Selected bot's perception LOS rays (clear vs occluded/smoke).
    pub const LOS: Self = Self(1 << 6);
    /// Live `debugbot` brain-state telemetry table.
    pub const BRAIN: Self = Self(1 << 7);

    /// All currently defined bot debug overlay layers.
    pub const ALL: Self = Self(
        Self::NAV.0
            | Self::GATES.0
            | Self::OFFMESH.0
            | Self::ROUTES.0
            | Self::GOALS.0
            | Self::PATHS.0
            | Self::LOS.0
            | Self::BRAIN.0,
    );

    /// Construct an empty layer mask.
    #[inline]
    #[must_use]
    pub const fn empty() -> Self {
        Self::NONE
    }

    /// Construct a mask with all known layers enabled.
    #[inline]
    #[must_use]
    pub const fn all() -> Self {
        Self::ALL
    }

    /// Raw bitmask value.
    #[inline]
    #[must_use]
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// Wrap `bits`, masking out unknown higher bits.
    #[inline]
    #[must_use]
    pub const fn from_bits_truncate(bits: u16) -> Self {
        Self(bits & Self::ALL.0)
    }

    /// Returns `true` when zero layers are enabled.
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` when every layer in `other` is set in `self`.
    #[inline]
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` when `self` and `other` share at least one enabled layer.
    #[inline]
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Set or clear `layer` according to `enabled`.
    #[inline]
    pub fn set(&mut self, layer: Self, enabled: bool) {
        if enabled {
            self.0 |= layer.0 & Self::ALL.0;
        } else {
            self.0 &= !layer.0;
        }
    }

    /// Flip `layer` and return whether `layer` is now enabled.
    #[inline]
    pub fn toggle(&mut self, layer: Self) -> bool {
        self.0 ^= layer.0 & Self::ALL.0;
        self.contains(layer)
    }

    /// Parse a layer specification such as `"off"`, `"all"`, `"nav|goals|paths"`, `"1"`, or a
    /// decimal / `0x` hexadecimal bitmask.
    pub fn parse_spec(spec: &str) -> Result<Self, BotDebugWireError> {
        let trimmed = spec.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("off") || trimmed == "0" {
            return Ok(Self::NONE);
        }
        if trimmed.eq_ignore_ascii_case("all") {
            return Ok(Self::ALL);
        }
        if let Some(hex) = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
        {
            let bits = u16::from_str_radix(hex, 16)
                .map_err(|_| BotDebugWireError::InvalidCommand(format!("bad hex mask: {spec}")))?;
            return Ok(Self::from_bits_truncate(bits));
        }
        if let Ok(bits) = trimmed.parse::<u16>() {
            return Ok(Self::from_bits_truncate(bits));
        }
        let mut mask = Self::NONE;
        for token in trimmed.split(['|', ',', '+', ' ']) {
            let tok = token.trim();
            if tok.is_empty() {
                continue;
            }
            let bit = match tok.to_ascii_lowercase().as_str() {
                "nav" | "navmesh" | "mesh" => Self::NAV,
                "gate" | "gates" | "dynamic" => Self::GATES,
                "offmesh" | "links" | "link" => Self::OFFMESH,
                "route" | "routes" => Self::ROUTES,
                "goal" | "goals" | "mapgoals" => Self::GOALS,
                "path" | "paths" | "astar" => Self::PATHS,
                "los" | "rays" | "perception" => Self::LOS,
                "brain" | "hud" | "telemetry" | "debugbot" => Self::BRAIN,
                "all" => Self::ALL,
                "none" | "off" => Self::NONE,
                _ => {
                    return Err(BotDebugWireError::InvalidCommand(format!(
                        "unknown bot debug layer: {tok}"
                    )));
                }
            };
            mask |= bit;
        }
        Ok(mask)
    }

    /// Human-readable pipe-separated summary of active layers (`"off"` when empty).
    #[must_use]
    pub fn format_names(self) -> String {
        if self.is_empty() {
            return "off".to_owned();
        }
        let mut names = Vec::with_capacity(8);
        if self.contains(Self::NAV) {
            names.push("nav");
        }
        if self.contains(Self::GATES) {
            names.push("gates");
        }
        if self.contains(Self::OFFMESH) {
            names.push("offmesh");
        }
        if self.contains(Self::ROUTES) {
            names.push("routes");
        }
        if self.contains(Self::GOALS) {
            names.push("goals");
        }
        if self.contains(Self::PATHS) {
            names.push("paths");
        }
        if self.contains(Self::LOS) {
            names.push("los");
        }
        if self.contains(Self::BRAIN) {
            names.push("brain");
        }
        names.join("|")
    }
}

impl BitOr for BotDebugLayers {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self::Output {
        Self((self.0 | rhs.0) & Self::ALL.0)
    }
}

impl BitOrAssign for BotDebugLayers {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 = (self.0 | rhs.0) & Self::ALL.0;
    }
}

impl BitAnd for BotDebugLayers {
    type Output = Self;

    #[inline]
    fn bitand(self, rhs: Self) -> Self::Output {
        Self(self.0 & rhs.0)
    }
}

impl BitAndAssign for BotDebugLayers {
    #[inline]
    fn bitand_assign(&mut self, rhs: Self) {
        self.0 &= rhs.0;
    }
}

/// Wire errors returned when encoding, decoding, or reassembling bot debug payloads.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BotDebugWireError {
    /// Payload exceeds [`MAX_BOT_DEBUG_PAYLOAD_BYTES`].
    #[error("bot debug payload size {actual} exceeds maximum of {max} bytes")]
    TooLarge { actual: usize, max: usize },
    /// Input buffer ended before the declared field/section could be read.
    #[error("truncated bot debug payload in {context}: needed {expected} bytes, got {actual}")]
    Truncated {
        context: &'static str,
        expected: usize,
        actual: usize,
    },
    /// Binary header magic did not match [`BOT_DEBUG_MAGIC`].
    #[error("invalid bot debug magic bytes: {0:?}")]
    InvalidMagic([u8; 4]),
    /// Binary format version did not match [`BOT_DEBUG_VERSION`].
    #[error("unsupported bot debug wire version {found} (expected {expected})")]
    UnsupportedVersion { found: u8, expected: u8 },
    /// A declared collection count or chunk index exceeded its hard safety cap.
    #[error("bot debug limit exceeded: {0}")]
    LimitExceeded(String),
    /// A string payload was not valid UTF-8.
    #[error("invalid UTF-8 in bot debug text field")]
    InvalidUtf8,
    /// An enum discriminant byte was outside the valid range.
    #[error("invalid bot debug enum value {value} for {context}")]
    InvalidEnum { context: &'static str, value: u8 },
    /// Base64url chunk payload contained invalid characters or length.
    #[error("invalid base64url in bot debug chunk")]
    InvalidBase64,
    /// Malformed client/server bot debug command text.
    #[error("invalid bot debug command: {0}")]
    InvalidCommand(String),
    /// Unexpected trailing bytes remained after decoding a snapshot.
    #[error("bot debug payload has {0} unexpected trailing bytes")]
    TrailingBytes(usize),
}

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
    fn from_u8(v: u8) -> Result<Self, BotDebugWireError> {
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
    fn from_u8(v: u8) -> Result<Self, BotDebugWireError> {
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
    fn from_u8(v: u8) -> Result<Self, BotDebugWireError> {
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
    /// Display name (truncated to [`MAX_DEBUG_TEXT_LEN`]).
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
    /// Current [`DynamicNavState`] revision counter.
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

/// Truncate a UTF-8 string to at most `max_bytes` bytes without splitting a multi-byte char.
#[must_use]
pub fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    &s[..s.floor_char_boundary(max_bytes)]
}

impl fmt::Display for BotDebugLayers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format_names())
    }
}

#[cfg(test)]
mod tests;
