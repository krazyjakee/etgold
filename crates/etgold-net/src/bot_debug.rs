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

/// Quarter-Quake-unit coordinate quantization scale (`0.25u` resolution).
const COORD_SCALE: f32 = 4.0;
/// Maximum finite coordinate magnitude clamped before quantization (`±1,000,000u`).
const MAX_ABS_COORD: f32 = 1_000_000.0;
/// Unit direction quantization scale into `i16` (`[-10000, 10000]`).
const DIR_SCALE: f32 = 10_000.0;
/// Scalar quantization scale for positive radii/weights/priorities (`0.01` resolution).
const CENTI_SCALE: f32 = 100.0;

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

/// Interactive goal/route authoring command sent by an authorized ETGold admin client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BotGoalAuthorAction {
    /// Create a new MapGoal at the admin's camera position and aim direction.
    AddGoal {
        /// Goal archetype token (`camp`, `defend`, `attack`, `snipe`, `mobilemg42`, `airstrike`,
        /// `plantmine`, `smokebomb`).
        kind: String,
        /// Goal identifier (sanitized ASCII token, no whitespace).
        name: String,
        /// Occupation/interaction radius in Quake units.
        radius: f32,
    },
    /// Enable or disable an existing MapGoal by name.
    ToggleGoal { name: String, enable: bool },
    /// Update the base priority (`0.0..=2.0`) of an existing MapGoal by name.
    SetPriority { name: String, priority: f32 },
    /// Place a new `ROUTE` flanking waypoint node at the admin's camera position.
    AddRouteNode { name: String },
    /// Link a goal pattern or parent route node to a target route node with `weight`.
    LinkRoute {
        from: String,
        to: String,
        weight: f32,
    },
}

/// Client-to-server bot debug subscription or interactive authoring request (`botdebug ...`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BotDebugClientRequest {
    /// Subscribe or update active debug layers, selected bot, and inspect radius.
    SetSubscription {
        layers: BotDebugLayers,
        selected_bot: Option<u16>,
        radius: f32,
    },
    /// Apply an interactive goal/route authoring action on the server.
    AuthorGoal(BotGoalAuthorAction),
}

impl BotDebugClientRequest {
    /// Format this request as a single reliable client command (`botdebug ...`).
    #[must_use]
    pub fn format_client_command(&self) -> String {
        match self {
            Self::SetSubscription {
                layers,
                selected_bot,
                radius,
            } => {
                let bot_str = selected_bot.map_or_else(|| "none".to_owned(), |s| s.to_string());
                let clamped_r = sanitize_radius(*radius).round() as i32;
                format!(
                    "{BOT_DEBUG_CLIENT_CMD} sub {:x} {bot_str} {clamped_r}",
                    layers.bits()
                )
            }
            Self::AuthorGoal(action) => match action {
                BotGoalAuthorAction::AddGoal { kind, name, radius } => {
                    let k = sanitize_token(kind, "camp");
                    let n = sanitize_token(name, "GOAL_custom");
                    let r = clamp_positive_f32(*radius, 8.0, 512.0, 64.0).round() as i32;
                    format!("{BOT_DEBUG_CLIENT_CMD} author addgoal {k} {n} {r}")
                }
                BotGoalAuthorAction::ToggleGoal { name, enable } => {
                    let n = sanitize_token(name, "goal");
                    let flag = u8::from(*enable);
                    format!("{BOT_DEBUG_CLIENT_CMD} author toggle {n} {flag}")
                }
                BotGoalAuthorAction::SetPriority { name, priority } => {
                    let n = sanitize_token(name, "goal");
                    let p = clamp_positive_f32(*priority, 0.0, 2.0, 0.5);
                    format!("{BOT_DEBUG_CLIENT_CMD} author priority {n} {p:.2}")
                }
                BotGoalAuthorAction::AddRouteNode { name } => {
                    let n = sanitize_token(name, "ROUTE_node");
                    format!("{BOT_DEBUG_CLIENT_CMD} author addroute {n}")
                }
                BotGoalAuthorAction::LinkRoute { from, to, weight } => {
                    let f = sanitize_token(from, "goal");
                    let t = sanitize_token(to, "ROUTE_node");
                    let w = clamp_positive_f32(*weight, 0.05, 100.0, 1.0);
                    format!("{BOT_DEBUG_CLIENT_CMD} author linkroute {f} {t} {w:.2}")
                }
            },
        }
    }

    /// Parse a reliable client command starting with `botdebug ...`.
    pub fn parse_client_command(raw: &str) -> Result<Self, BotDebugWireError> {
        let tokens: Vec<&str> = raw.split_whitespace().collect();
        if tokens.len() < 2 || !tokens[0].eq_ignore_ascii_case(BOT_DEBUG_CLIENT_CMD) {
            return Err(BotDebugWireError::InvalidCommand(
                "expected 'botdebug <sub|author> ...'".to_owned(),
            ));
        }
        match tokens[1].to_ascii_lowercase().as_str() {
            "sub" => {
                if tokens.len() < 3 {
                    return Err(BotDebugWireError::InvalidCommand(
                        "botdebug sub requires <hex_mask> [bot|none] [radius]".to_owned(),
                    ));
                }
                let mask_raw = u16::from_str_radix(
                    tokens[2]
                        .strip_prefix("0x")
                        .or_else(|| tokens[2].strip_prefix("0X"))
                        .unwrap_or(tokens[2]),
                    16,
                )
                .map_err(|_| {
                    BotDebugWireError::InvalidCommand(format!("invalid layer mask: {}", tokens[2]))
                })?;
                let selected_bot = match tokens.get(3).copied() {
                    None | Some("none" | "off" | "-") => None,
                    Some(slot_str) => {
                        let slot = slot_str.parse::<u16>().map_err(|_| {
                            BotDebugWireError::InvalidCommand(format!(
                                "invalid bot slot: {slot_str}"
                            ))
                        })?;
                        Some(slot)
                    }
                };
                let radius = match tokens.get(4).copied() {
                    None => DEFAULT_DEBUG_INSPECT_RADIUS,
                    Some(r_str) => {
                        let parsed = r_str.parse::<f32>().map_err(|_| {
                            BotDebugWireError::InvalidCommand(format!("invalid radius: {r_str}"))
                        })?;
                        sanitize_radius(parsed)
                    }
                };
                Ok(Self::SetSubscription {
                    layers: BotDebugLayers::from_bits_truncate(mask_raw),
                    selected_bot,
                    radius,
                })
            }
            "author" => {
                if tokens.len() < 4 {
                    return Err(BotDebugWireError::InvalidCommand(
                        "botdebug author requires <addgoal|toggle|priority|addroute|linkroute>"
                            .to_owned(),
                    ));
                }
                match tokens[2].to_ascii_lowercase().as_str() {
                    "addgoal" => {
                        if tokens.len() < 5 {
                            return Err(BotDebugWireError::InvalidCommand(
                                "addgoal requires <kind> <name> [radius]".to_owned(),
                            ));
                        }
                        let kind = truncate_utf8(tokens[3], MAX_DEBUG_TEXT_LEN).to_owned();
                        let name = truncate_utf8(tokens[4], MAX_DEBUG_TEXT_LEN).to_owned();
                        let radius = tokens
                            .get(5)
                            .and_then(|s| s.parse::<f32>().ok())
                            .map_or(64.0, |v| clamp_positive_f32(v, 8.0, 512.0, 64.0));
                        Ok(Self::AuthorGoal(BotGoalAuthorAction::AddGoal {
                            kind,
                            name,
                            radius,
                        }))
                    }
                    "toggle" => {
                        if tokens.len() < 5 {
                            return Err(BotDebugWireError::InvalidCommand(
                                "toggle requires <name> <0|1>".to_owned(),
                            ));
                        }
                        let name = truncate_utf8(tokens[3], MAX_DEBUG_TEXT_LEN).to_owned();
                        let enable = matches!(
                            tokens[4].to_ascii_lowercase().as_str(),
                            "1" | "on" | "true" | "yes"
                        );
                        Ok(Self::AuthorGoal(BotGoalAuthorAction::ToggleGoal {
                            name,
                            enable,
                        }))
                    }
                    "priority" => {
                        if tokens.len() < 5 {
                            return Err(BotDebugWireError::InvalidCommand(
                                "priority requires <name> <0.0..=2.0>".to_owned(),
                            ));
                        }
                        let name = truncate_utf8(tokens[3], MAX_DEBUG_TEXT_LEN).to_owned();
                        let parsed = tokens[4].parse::<f32>().map_err(|_| {
                            BotDebugWireError::InvalidCommand(format!(
                                "invalid priority: {}",
                                tokens[4]
                            ))
                        })?;
                        let priority = clamp_positive_f32(parsed, 0.0, 2.0, 0.5);
                        Ok(Self::AuthorGoal(BotGoalAuthorAction::SetPriority {
                            name,
                            priority,
                        }))
                    }
                    "addroute" => {
                        let name = truncate_utf8(tokens[3], MAX_DEBUG_TEXT_LEN).to_owned();
                        Ok(Self::AuthorGoal(BotGoalAuthorAction::AddRouteNode { name }))
                    }
                    "linkroute" => {
                        if tokens.len() < 5 {
                            return Err(BotDebugWireError::InvalidCommand(
                                "linkroute requires <from> <to> [weight]".to_owned(),
                            ));
                        }
                        let from = truncate_utf8(tokens[3], MAX_DEBUG_TEXT_LEN).to_owned();
                        let to = truncate_utf8(tokens[4], MAX_DEBUG_TEXT_LEN).to_owned();
                        let weight = tokens
                            .get(5)
                            .and_then(|s| s.parse::<f32>().ok())
                            .map_or(1.0, |v| clamp_positive_f32(v, 0.05, 100.0, 1.0));
                        Ok(Self::AuthorGoal(BotGoalAuthorAction::LinkRoute {
                            from,
                            to,
                            weight,
                        }))
                    }
                    other => Err(BotDebugWireError::InvalidCommand(format!(
                        "unknown botdebug author action: {other}"
                    ))),
                }
            }
            other => Err(BotDebugWireError::InvalidCommand(format!(
                "unknown botdebug subcommand: {other}"
            ))),
        }
    }
}

/// Parsed console draw-layer toggle command (`bot draw_nav`, `bot draw_goals`, `debugbot`, etc.).
#[derive(Debug, Clone, PartialEq)]
pub enum BotDebugDrawToggle {
    /// Toggle or explicitly set a specific layer bitmask (`Some(bool)` = explicit, `None` = flip).
    Layer {
        layers: BotDebugLayers,
        enable: Option<bool>,
    },
    /// Enable all layers (`bot draw_all`).
    EnableAll,
    /// Disable all layers (`bot draw_off`).
    DisableAll,
    /// Select a bot slot for detailed inspection (`debugbot <slot>` or `None` for off/nearest).
    SelectBot {
        slot: Option<u16>,
        enable_overlay: bool,
    },
    /// Update inspection radius (`bot draw_radius <units>`).
    SetRadius(f32),
}

/// Parse high-level `bot draw_*` or `debugbot` console command arguments (without the leading
/// command name for `bot`, or with `"debugbot"` as `args[0]`).
#[must_use]
pub fn parse_bot_draw_command(args: &[&str]) -> Option<BotDebugDrawToggle> {
    let first = args.first()?.trim().to_ascii_lowercase();
    if first == "debugbot" {
        let arg = args.get(1).map(|s| s.trim().to_ascii_lowercase());
        return match arg.as_deref() {
            None | Some("nearest" | "auto") => Some(BotDebugDrawToggle::SelectBot {
                slot: None,
                enable_overlay: true,
            }),
            Some("off" | "none" | "-1") => Some(BotDebugDrawToggle::SelectBot {
                slot: None,
                enable_overlay: false,
            }),
            Some(num) => num
                .parse::<u16>()
                .ok()
                .map(|slot| BotDebugDrawToggle::SelectBot {
                    slot: Some(slot),
                    enable_overlay: true,
                }),
        };
    }

    let parse_opt_bool = |tok: Option<&&str>| -> Option<bool> {
        let s = tok?.trim().to_ascii_lowercase();
        match s.as_str() {
            "1" | "on" | "true" | "enable" => Some(true),
            "0" | "off" | "false" | "disable" => Some(false),
            _ => None,
        }
    };

    match first.as_str() {
        "draw_nav" => Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::NAV | BotDebugLayers::OFFMESH,
            enable: parse_opt_bool(args.get(1)),
        }),
        "draw_gates" => Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::GATES,
            enable: parse_opt_bool(args.get(1)),
        }),
        "draw_offmesh" | "draw_links" => Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::OFFMESH,
            enable: parse_opt_bool(args.get(1)),
        }),
        "draw_routes" => Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::ROUTES,
            enable: parse_opt_bool(args.get(1)),
        }),
        "draw_goals" => Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::GOALS,
            enable: parse_opt_bool(args.get(1)),
        }),
        "draw_paths" => Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::PATHS | BotDebugLayers::LOS,
            enable: parse_opt_bool(args.get(1)),
        }),
        "draw_los" => Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::LOS,
            enable: parse_opt_bool(args.get(1)),
        }),
        "draw_brain" | "draw_hud" => Some(BotDebugDrawToggle::Layer {
            layers: BotDebugLayers::BRAIN,
            enable: parse_opt_bool(args.get(1)),
        }),
        "draw_all" => Some(BotDebugDrawToggle::EnableAll),
        "draw_off" | "draw_none" => Some(BotDebugDrawToggle::DisableAll),
        "draw_radius" => args
            .get(1)
            .and_then(|s| s.parse::<f32>().ok())
            .map(|r| BotDebugDrawToggle::SetRadius(sanitize_radius(r))),
        _ => None,
    }
}

/// Clamp and sanitize an inspection radius into `[MIN_DEBUG_INSPECT_RADIUS, MAX_DEBUG_INSPECT_RADIUS]`.
#[inline]
#[must_use]
pub fn sanitize_radius(radius: f32) -> f32 {
    if radius.is_finite() {
        radius.clamp(MIN_DEBUG_INSPECT_RADIUS, MAX_DEBUG_INSPECT_RADIUS)
    } else {
        DEFAULT_DEBUG_INSPECT_RADIUS
    }
}

fn clamp_positive_f32(val: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if val.is_finite() {
        val.clamp(min, max)
    } else {
        fallback
    }
}

fn sanitize_token(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .take(MAX_DEBUG_TEXT_LEN)
        .collect();
    if cleaned.is_empty() {
        fallback.to_owned()
    } else {
        cleaned
    }
}

/// Truncate a UTF-8 string to at most `max_bytes` bytes without splitting a multi-byte char.
#[must_use]
pub fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

// ---------------------------------------------------------------------------
// Compact binary encoder / decoder
// ---------------------------------------------------------------------------

struct BinWriter {
    buf: Vec<u8>,
}

impl BinWriter {
    fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    fn write_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_i16(&mut self, v: i16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_vec3(&mut self, v: Vec3) {
        self.write_i32(quantize_coord(v.x));
        self.write_i32(quantize_coord(v.y));
        self.write_i32(quantize_coord(v.z));
    }

    fn write_opt_vec3(&mut self, v: Option<Vec3>) {
        match v {
            Some(p) => {
                self.write_u8(1);
                self.write_vec3(p);
            }
            None => self.write_u8(0),
        }
    }

    fn write_opt_unit_dir(&mut self, dir: Option<Vec3>) {
        match dir.filter(|d| d.is_finite() && d.length_squared() > 1e-6) {
            Some(d) => {
                let n = d.normalize();
                self.write_u8(1);
                self.write_i16((n.x * DIR_SCALE).round().clamp(-DIR_SCALE, DIR_SCALE) as i16);
                self.write_i16((n.y * DIR_SCALE).round().clamp(-DIR_SCALE, DIR_SCALE) as i16);
                self.write_i16((n.z * DIR_SCALE).round().clamp(-DIR_SCALE, DIR_SCALE) as i16);
            }
            None => self.write_u8(0),
        }
    }

    fn write_centi_u16(&mut self, val: f32) {
        let clamped = if val.is_finite() {
            (val * CENTI_SCALE).round().clamp(0.0, f32::from(u16::MAX)) as u16
        } else {
            0
        };
        self.write_u16(clamped);
    }

    fn write_str(&mut self, s: &str) {
        let clipped = truncate_utf8(s, MAX_DEBUG_TEXT_LEN);
        self.write_u8(clipped.len() as u8);
        self.buf.extend_from_slice(clipped.as_bytes());
    }
}

struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn take(&mut self, n: usize, context: &'static str) -> Result<&'a [u8], BotDebugWireError> {
        let rem = self.remaining();
        if rem < n {
            return Err(BotDebugWireError::Truncated {
                context,
                expected: n,
                actual: rem,
            });
        }
        let slice = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(slice)
    }

    fn read_u8(&mut self, context: &'static str) -> Result<u8, BotDebugWireError> {
        Ok(self.take(1, context)?[0])
    }

    fn read_u16(&mut self, context: &'static str) -> Result<u16, BotDebugWireError> {
        let b = self.take(2, context)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_i16(&mut self, context: &'static str) -> Result<i16, BotDebugWireError> {
        let b = self.take(2, context)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self, context: &'static str) -> Result<u32, BotDebugWireError> {
        let b = self.take(4, context)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i32(&mut self, context: &'static str) -> Result<i32, BotDebugWireError> {
        let b = self.take(4, context)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self, context: &'static str) -> Result<u64, BotDebugWireError> {
        let b = self.take(8, context)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_vec3(&mut self, context: &'static str) -> Result<Vec3, BotDebugWireError> {
        let x = dequantize_coord(self.read_i32(context)?);
        let y = dequantize_coord(self.read_i32(context)?);
        let z = dequantize_coord(self.read_i32(context)?);
        Ok(Vec3::new(x, y, z))
    }

    fn read_opt_vec3(&mut self, context: &'static str) -> Result<Option<Vec3>, BotDebugWireError> {
        match self.read_u8(context)? {
            0 => Ok(None),
            1 => Ok(Some(self.read_vec3(context)?)),
            v => Err(BotDebugWireError::InvalidEnum { context, value: v }),
        }
    }

    fn read_opt_unit_dir(
        &mut self,
        context: &'static str,
    ) -> Result<Option<Vec3>, BotDebugWireError> {
        match self.read_u8(context)? {
            0 => Ok(None),
            1 => {
                let x = f32::from(self.read_i16(context)?) / DIR_SCALE;
                let y = f32::from(self.read_i16(context)?) / DIR_SCALE;
                let z = f32::from(self.read_i16(context)?) / DIR_SCALE;
                let v = Vec3::new(x, y, z);
                Ok((v.length_squared() > 1e-6).then(|| v.normalize()))
            }
            v => Err(BotDebugWireError::InvalidEnum { context, value: v }),
        }
    }

    fn read_centi_u16(&mut self, context: &'static str) -> Result<f32, BotDebugWireError> {
        Ok(f32::from(self.read_u16(context)?) / CENTI_SCALE)
    }

    fn read_str(&mut self, context: &'static str) -> Result<String, BotDebugWireError> {
        let len = usize::from(self.read_u8(context)?);
        if len > MAX_DEBUG_TEXT_LEN {
            return Err(BotDebugWireError::LimitExceeded(format!(
                "{context} string length {len} exceeds {MAX_DEBUG_TEXT_LEN}"
            )));
        }
        let bytes = self.take(len, context)?;
        let text = std::str::from_utf8(bytes).map_err(|_| BotDebugWireError::InvalidUtf8)?;
        Ok(text.to_owned())
    }

    fn check_count(
        &self,
        count: usize,
        max: usize,
        min_item_bytes: usize,
        context: &'static str,
    ) -> Result<(), BotDebugWireError> {
        if count > max {
            return Err(BotDebugWireError::LimitExceeded(format!(
                "{context} count {count} exceeds maximum {max}"
            )));
        }
        let min_total = count.saturating_mul(min_item_bytes);
        if self.remaining() < min_total {
            return Err(BotDebugWireError::Truncated {
                context,
                expected: min_total,
                actual: self.remaining(),
            });
        }
        Ok(())
    }
}

#[inline]
fn quantize_coord(v: f32) -> i32 {
    if v.is_finite() {
        (v.clamp(-MAX_ABS_COORD, MAX_ABS_COORD) * COORD_SCALE).round() as i32
    } else {
        0
    }
}

#[inline]
fn dequantize_coord(q: i32) -> f32 {
    (q as f32) / COORD_SCALE
}

/// Encode a [`BotDebugSnapshot`] into its bounded binary wire representation.
///
/// Any section exceeding its hard cap is rejected cleanly (never panics or OOMs).
pub fn encode_bot_debug_snapshot(
    snapshot: &BotDebugSnapshot,
) -> Result<Vec<u8>, BotDebugWireError> {
    if snapshot.nav_polys.len() > MAX_DEBUG_POLYS {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "nav_polys count {} exceeds {MAX_DEBUG_POLYS}",
            snapshot.nav_polys.len()
        )));
    }
    if snapshot.gates.len() > MAX_DEBUG_GATES {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "gates count {} exceeds {MAX_DEBUG_GATES}",
            snapshot.gates.len()
        )));
    }
    if snapshot.offmesh_links.len() > MAX_DEBUG_OFFMESH_LINKS {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "offmesh_links count {} exceeds {MAX_DEBUG_OFFMESH_LINKS}",
            snapshot.offmesh_links.len()
        )));
    }
    if snapshot.route_edges.len() > MAX_DEBUG_ROUTE_EDGES {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "route_edges count {} exceeds {MAX_DEBUG_ROUTE_EDGES}",
            snapshot.route_edges.len()
        )));
    }
    if snapshot.goals.len() > MAX_DEBUG_GOALS {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "goals count {} exceeds {MAX_DEBUG_GOALS}",
            snapshot.goals.len()
        )));
    }
    if snapshot.selected_path.len() > MAX_DEBUG_PATH_WAYPOINTS {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "selected_path count {} exceeds {MAX_DEBUG_PATH_WAYPOINTS}",
            snapshot.selected_path.len()
        )));
    }
    if snapshot.los_rays.len() > MAX_DEBUG_LOS_RAYS {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "los_rays count {} exceeds {MAX_DEBUG_LOS_RAYS}",
            snapshot.los_rays.len()
        )));
    }
    if snapshot.bots.len() > MAX_DEBUG_BOT_SUMMARIES {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "bots count {} exceeds {MAX_DEBUG_BOT_SUMMARIES}",
            snapshot.bots.len()
        )));
    }

    let mut w = BinWriter::with_capacity(512);
    w.buf.extend_from_slice(&BOT_DEBUG_MAGIC);
    w.write_u8(BOT_DEBUG_VERSION);
    w.write_u8(u8::from(snapshot.truncated));
    w.write_u16(snapshot.active_layers.bits());
    w.write_u32(snapshot.seq);
    w.write_i32(snapshot.server_time_ms);
    w.write_vec3(snapshot.camera_origin);
    w.write_u16(sanitize_radius(snapshot.inspect_radius).round() as u16);
    match snapshot.selected_bot {
        Some(slot) => {
            w.write_u8(1);
            w.write_u16(slot);
        }
        None => {
            w.write_u8(0);
            w.write_u16(0);
        }
    }
    w.write_u64(snapshot.nav_generation);

    // 1. Navmesh polygons.
    w.write_u16(snapshot.nav_polys.len() as u16);
    for poly in &snapshot.nav_polys {
        if !(3..=MAX_DEBUG_POLY_VERTS).contains(&poly.verts.len()) {
            return Err(BotDebugWireError::LimitExceeded(format!(
                "nav poly vertex count {} must be in 3..={MAX_DEBUG_POLY_VERTS}",
                poly.verts.len()
            )));
        }
        w.write_u8(poly.verts.len() as u8);
        w.write_u32(poly.area_flags);
        w.write_centi_u16(poly.clearance_radius);
        w.write_u16(poly.tile_idx);
        w.write_u16(poly.poly_idx);
        for &v in &poly.verts {
            w.write_vec3(v);
        }
    }

    // 2. Dynamic gates.
    w.write_u16(snapshot.gates.len() as u16);
    for gate in &snapshot.gates {
        w.write_vec3(gate.mins);
        w.write_vec3(gate.maxs);
        w.write_u16(gate.gate_id);
        w.write_u8(gate.state as u8);
        w.write_u32(gate.area_flags);
    }

    // 3. Off-mesh links.
    w.write_u16(snapshot.offmesh_links.len() as u16);
    for link in &snapshot.offmesh_links {
        w.write_vec3(link.start);
        w.write_vec3(link.end);
        w.write_centi_u16(link.radius);
        w.write_u32(link.area_flags);
        w.write_u8(u8::from(link.bidirectional));
    }

    // 4. Weighted route edges.
    w.write_u16(snapshot.route_edges.len() as u16);
    for edge in &snapshot.route_edges {
        w.write_vec3(edge.from);
        w.write_vec3(edge.to);
        w.write_centi_u16(edge.weight);
        w.write_u8(u8::from(edge.enabled));
        w.write_u8(edge.team as u8);
        w.write_str(&edge.label);
    }

    // 5. Active MapGoals.
    w.write_u16(snapshot.goals.len() as u16);
    for goal in &snapshot.goals {
        w.write_u64(goal.id);
        w.write_str(&goal.name);
        w.write_str(&goal.kind_tag);
        w.write_vec3(goal.pos);
        w.write_centi_u16(goal.radius);
        w.write_opt_unit_dir(goal.aim_dir);
        w.write_u8(u8::from(goal.active));
        w.write_u8(goal.team as u8);
        w.write_centi_u16(goal.priority);
        w.write_u8(goal.users_in_progress);
        w.write_u8(goal.max_in_progress);
        w.write_u8(goal.users_in_use);
        w.write_u8(goal.max_in_use);
    }

    // 6. Selected bot A* path + steering target.
    w.write_u16(snapshot.selected_path.len() as u16);
    for wp in &snapshot.selected_path {
        w.write_vec3(wp.pos);
        w.write_u32(wp.area_flags);
        w.write_u8(u8::from(wp.is_offmesh));
    }
    w.write_opt_vec3(snapshot.selected_steer_target);

    // 7. Selected bot perception LOS rays.
    w.write_u16(snapshot.los_rays.len() as u16);
    for ray in &snapshot.los_rays {
        w.write_vec3(ray.start);
        w.write_vec3(ray.end);
        w.write_u8(u8::from(ray.clear));
        w.write_i16(ray.target_slot);
    }

    // 8. Per-bot brain telemetry summaries.
    w.write_u16(snapshot.bots.len() as u16);
    for bot in &snapshot.bots {
        w.write_u16(bot.slot);
        w.write_str(&bot.name);
        w.write_u8(bot.team);
        w.write_u8(bot.class);
        w.write_vec3(bot.origin);
        w.write_i16(bot.health);
        w.write_u8(bot.vital as u8);
        w.write_u32(bot.stalled_ms);
        w.write_str(&bot.job);
        w.write_opt_vec3(bot.goal_pos);
        w.write_opt_vec3(bot.steer_target);
        w.write_u16(bot.path_waypoints);
        w.write_u8(u8::from(bot.path_partial));
        w.write_u8(bot.perceived_targets);
    }

    if w.buf.len() > MAX_BOT_DEBUG_PAYLOAD_BYTES {
        return Err(BotDebugWireError::TooLarge {
            actual: w.buf.len(),
            max: MAX_BOT_DEBUG_PAYLOAD_BYTES,
        });
    }
    Ok(w.buf)
}

/// Decode a bounded binary [`BotDebugSnapshot`] payload safely from untrusted bytes.
pub fn decode_bot_debug_snapshot(bytes: &[u8]) -> Result<BotDebugSnapshot, BotDebugWireError> {
    if bytes.len() > MAX_BOT_DEBUG_PAYLOAD_BYTES {
        return Err(BotDebugWireError::TooLarge {
            actual: bytes.len(),
            max: MAX_BOT_DEBUG_PAYLOAD_BYTES,
        });
    }
    let mut r = BinReader::new(bytes);
    let magic_slice = r.take(4, "header.magic")?;
    let magic = [
        magic_slice[0],
        magic_slice[1],
        magic_slice[2],
        magic_slice[3],
    ];
    if magic != BOT_DEBUG_MAGIC {
        return Err(BotDebugWireError::InvalidMagic(magic));
    }
    let version = r.read_u8("header.version")?;
    if version != BOT_DEBUG_VERSION {
        return Err(BotDebugWireError::UnsupportedVersion {
            found: version,
            expected: BOT_DEBUG_VERSION,
        });
    }
    let truncated = match r.read_u8("header.truncated")? {
        0 => false,
        1 => true,
        v => {
            return Err(BotDebugWireError::InvalidEnum {
                context: "header.truncated",
                value: v,
            });
        }
    };
    let active_layers = BotDebugLayers::from_bits_truncate(r.read_u16("header.layers")?);
    let seq = r.read_u32("header.seq")?;
    let server_time_ms = r.read_i32("header.server_time_ms")?;
    let camera_origin = r.read_vec3("header.camera_origin")?;
    let inspect_radius = sanitize_radius(f32::from(r.read_u16("header.inspect_radius")?));
    let has_selected = r.read_u8("header.has_selected")?;
    let selected_slot = r.read_u16("header.selected_bot")?;
    let selected_bot = match has_selected {
        0 => None,
        1 => Some(selected_slot),
        v => {
            return Err(BotDebugWireError::InvalidEnum {
                context: "header.has_selected",
                value: v,
            });
        }
    };
    let nav_generation = r.read_u64("header.nav_generation")?;

    // 1. Navmesh polygons (min 11 + 3*12 = 47 bytes each).
    let poly_count = usize::from(r.read_u16("nav_polys.count")?);
    r.check_count(poly_count, MAX_DEBUG_POLYS, 47, "nav_polys")?;
    let mut nav_polys = Vec::with_capacity(poly_count);
    for _ in 0..poly_count {
        let vert_count = usize::from(r.read_u8("nav_poly.verts")?);
        if !(3..=MAX_DEBUG_POLY_VERTS).contains(&vert_count) {
            return Err(BotDebugWireError::LimitExceeded(format!(
                "nav_poly vertex count {vert_count} outside 3..={MAX_DEBUG_POLY_VERTS}"
            )));
        }
        let area_flags = r.read_u32("nav_poly.area_flags")?;
        let clearance_radius = r.read_centi_u16("nav_poly.clearance")?;
        let tile_idx = r.read_u16("nav_poly.tile_idx")?;
        let poly_idx = r.read_u16("nav_poly.poly_idx")?;
        let mut verts = Vec::with_capacity(vert_count);
        for _ in 0..vert_count {
            verts.push(r.read_vec3("nav_poly.vert")?);
        }
        nav_polys.push(DebugNavPoly {
            verts,
            area_flags,
            clearance_radius,
            tile_idx,
            poly_idx,
        });
    }

    // 2. Dynamic gates (31 bytes each).
    let gate_count = usize::from(r.read_u16("gates.count")?);
    r.check_count(gate_count, MAX_DEBUG_GATES, 31, "gates")?;
    let mut gates = Vec::with_capacity(gate_count);
    for _ in 0..gate_count {
        let mins = r.read_vec3("gate.mins")?;
        let maxs = r.read_vec3("gate.maxs")?;
        let gate_id = r.read_u16("gate.id")?;
        let state = DebugGateState::from_u8(r.read_u8("gate.state")?)?;
        let area_flags = r.read_u32("gate.area_flags")?;
        gates.push(DebugDynamicGate {
            mins,
            maxs,
            gate_id,
            state,
            area_flags,
        });
    }

    // 3. Off-mesh links (31 bytes each).
    let link_count = usize::from(r.read_u16("offmesh.count")?);
    r.check_count(link_count, MAX_DEBUG_OFFMESH_LINKS, 31, "offmesh_links")?;
    let mut offmesh_links = Vec::with_capacity(link_count);
    for _ in 0..link_count {
        let start = r.read_vec3("offmesh.start")?;
        let end = r.read_vec3("offmesh.end")?;
        let radius = r.read_centi_u16("offmesh.radius")?;
        let area_flags = r.read_u32("offmesh.area_flags")?;
        let bidirectional = read_bool(&mut r, "offmesh.bidirectional")?;
        offmesh_links.push(DebugOffMeshLink {
            start,
            end,
            radius,
            area_flags,
            bidirectional,
        });
    }

    // 4. Weighted route edges (min 29 bytes each).
    let route_count = usize::from(r.read_u16("routes.count")?);
    r.check_count(route_count, MAX_DEBUG_ROUTE_EDGES, 29, "route_edges")?;
    let mut route_edges = Vec::with_capacity(route_count);
    for _ in 0..route_count {
        let from = r.read_vec3("route.from")?;
        let to = r.read_vec3("route.to")?;
        let weight = r.read_centi_u16("route.weight")?;
        let enabled = read_bool(&mut r, "route.enabled")?;
        let team = DebugGoalTeam::from_u8(r.read_u8("route.team")?)?;
        let label = r.read_str("route.label")?;
        route_edges.push(DebugRouteEdge {
            from,
            to,
            weight,
            enabled,
            team,
            label,
        });
    }

    // 5. MapGoals (min 33 bytes each).
    let goal_count = usize::from(r.read_u16("goals.count")?);
    r.check_count(goal_count, MAX_DEBUG_GOALS, 33, "goals")?;
    let mut goals = Vec::with_capacity(goal_count);
    for _ in 0..goal_count {
        let id = r.read_u64("goal.id")?;
        let name = r.read_str("goal.name")?;
        let kind_tag = r.read_str("goal.kind_tag")?;
        let pos = r.read_vec3("goal.pos")?;
        let radius = r.read_centi_u16("goal.radius")?;
        let aim_dir = r.read_opt_unit_dir("goal.aim_dir")?;
        let active = read_bool(&mut r, "goal.active")?;
        let team = DebugGoalTeam::from_u8(r.read_u8("goal.team")?)?;
        let priority = r.read_centi_u16("goal.priority")?;
        let users_in_progress = r.read_u8("goal.users_in_progress")?;
        let max_in_progress = r.read_u8("goal.max_in_progress")?;
        let users_in_use = r.read_u8("goal.users_in_use")?;
        let max_in_use = r.read_u8("goal.max_in_use")?;
        goals.push(DebugMapGoal {
            id,
            name,
            kind_tag,
            pos,
            radius,
            aim_dir,
            active,
            team,
            priority,
            users_in_progress,
            max_in_progress,
            users_in_use,
            max_in_use,
        });
    }

    // 6. Selected bot path (17 bytes each) + steering target.
    let wp_count = usize::from(r.read_u16("selected_path.count")?);
    r.check_count(wp_count, MAX_DEBUG_PATH_WAYPOINTS, 17, "selected_path")?;
    let mut selected_path = Vec::with_capacity(wp_count);
    for _ in 0..wp_count {
        let pos = r.read_vec3("waypoint.pos")?;
        let area_flags = r.read_u32("waypoint.area_flags")?;
        let is_offmesh = read_bool(&mut r, "waypoint.is_offmesh")?;
        selected_path.push(DebugPathWaypoint {
            pos,
            area_flags,
            is_offmesh,
        });
    }
    let selected_steer_target = r.read_opt_vec3("selected_steer_target")?;

    // 7. Perception LOS rays (27 bytes each).
    let ray_count = usize::from(r.read_u16("los_rays.count")?);
    r.check_count(ray_count, MAX_DEBUG_LOS_RAYS, 27, "los_rays")?;
    let mut los_rays = Vec::with_capacity(ray_count);
    for _ in 0..ray_count {
        let start = r.read_vec3("los.start")?;
        let end = r.read_vec3("los.end")?;
        let clear = read_bool(&mut r, "los.clear")?;
        let target_slot = r.read_i16("los.target_slot")?;
        los_rays.push(DebugLosRay {
            start,
            end,
            clear,
            target_slot,
        });
    }

    // 8. Per-bot brain telemetry summaries (min 31 bytes each).
    let bot_count = usize::from(r.read_u16("bots.count")?);
    r.check_count(bot_count, MAX_DEBUG_BOT_SUMMARIES, 31, "bots")?;
    let mut bots = Vec::with_capacity(bot_count);
    for _ in 0..bot_count {
        let slot = r.read_u16("bot.slot")?;
        let name = r.read_str("bot.name")?;
        let team = r.read_u8("bot.team")?;
        let class = r.read_u8("bot.class")?;
        let origin = r.read_vec3("bot.origin")?;
        let health = r.read_i16("bot.health")?;
        let vital = DebugBotVital::from_u8(r.read_u8("bot.vital")?)?;
        let stalled_ms = r.read_u32("bot.stalled_ms")?;
        let job = r.read_str("bot.job")?;
        let goal_pos = r.read_opt_vec3("bot.goal_pos")?;
        let steer_target = r.read_opt_vec3("bot.steer_target")?;
        let path_waypoints = r.read_u16("bot.path_waypoints")?;
        let path_partial = read_bool(&mut r, "bot.path_partial")?;
        let perceived_targets = r.read_u8("bot.perceived_targets")?;
        bots.push(DebugBotSummary {
            slot,
            name,
            team,
            class,
            origin,
            health,
            vital,
            stalled_ms,
            job,
            goal_pos,
            steer_target,
            path_waypoints,
            path_partial,
            perceived_targets,
        });
    }

    if r.remaining() != 0 {
        return Err(BotDebugWireError::TrailingBytes(r.remaining()));
    }

    Ok(BotDebugSnapshot {
        seq,
        server_time_ms,
        active_layers,
        camera_origin,
        inspect_radius,
        selected_bot,
        nav_generation,
        nav_polys,
        gates,
        offmesh_links,
        route_edges,
        goals,
        selected_path,
        selected_steer_target,
        los_rays,
        bots,
        truncated,
    })
}

fn read_bool(r: &mut BinReader<'_>, context: &'static str) -> Result<bool, BotDebugWireError> {
    match r.read_u8(context)? {
        0 => Ok(false),
        1 => Ok(true),
        value => Err(BotDebugWireError::InvalidEnum { context, value }),
    }
}

// ---------------------------------------------------------------------------
// Chunked `bdbg` server-command framing (base64url, zero external deps)
// ---------------------------------------------------------------------------

const B64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn encode_base64url(input: &[u8]) -> String {
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64URL_ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
        out.push(B64URL_ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64URL_ALPHABET[((triple >> 6) & 0x3F) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(B64URL_ALPHABET[(triple & 0x3F) as usize] as char);
        }
    }
    out
}

fn decode_base64url_byte(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

fn decode_base64url(input: &str) -> Result<Vec<u8>, BotDebugWireError> {
    let bytes = input.as_bytes();
    if bytes.len() % 4 == 1 {
        return Err(BotDebugWireError::InvalidBase64);
    }
    let decoded_len = (bytes.len() / 4) * 3
        + match bytes.len() % 4 {
            2 => 1,
            3 => 2,
            _ => 0,
        };
    if decoded_len > MAX_BOT_DEBUG_PAYLOAD_BYTES {
        return Err(BotDebugWireError::TooLarge {
            actual: decoded_len,
            max: MAX_BOT_DEBUG_PAYLOAD_BYTES,
        });
    }
    let mut out = Vec::with_capacity(decoded_len);
    for chunk in bytes.chunks(4) {
        let v0 = decode_base64url_byte(chunk[0]).ok_or(BotDebugWireError::InvalidBase64)?;
        let v1 = decode_base64url_byte(chunk[1]).ok_or(BotDebugWireError::InvalidBase64)?;
        out.push((v0 << 2) | (v1 >> 4));
        if chunk.len() >= 3 {
            let v2 = decode_base64url_byte(chunk[2]).ok_or(BotDebugWireError::InvalidBase64)?;
            out.push((v1 << 4) | (v2 >> 2));
            if chunk.len() == 4 {
                let v3 = decode_base64url_byte(chunk[3]).ok_or(BotDebugWireError::InvalidBase64)?;
                out.push((v2 << 6) | v3);
            }
        }
    }
    Ok(out)
}

/// Encode a [`BotDebugSnapshot`] into one or more bounded `bdbg <seq> <idx>/<total> <b64url>`
/// reliable server command strings (each strictly below `MAX_STRING_CHARS = 1024`).
pub fn encode_server_commands(
    snapshot: &BotDebugSnapshot,
) -> Result<Vec<String>, BotDebugWireError> {
    let raw = encode_bot_debug_snapshot(snapshot)?;
    let b64 = encode_base64url(&raw);
    let total = b64.len().div_ceil(MAX_BOT_DEBUG_CHUNK_CHARS).max(1);
    if total > MAX_BOT_DEBUG_CHUNKS {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "encoded snapshot requires {total} chunks (max {MAX_BOT_DEBUG_CHUNKS})"
        )));
    }
    let mut cmds = Vec::with_capacity(total);
    for idx in 0..total {
        let start = idx * MAX_BOT_DEBUG_CHUNK_CHARS;
        let end = (start + MAX_BOT_DEBUG_CHUNK_CHARS).min(b64.len());
        let slice = &b64[start..end];
        cmds.push(format!(
            "{BOT_DEBUG_SERVER_CMD} {} {}/{total} {slice}",
            snapshot.seq,
            idx + 1
        ));
    }
    Ok(cmds)
}

/// Bounded single-in-flight reassembler converting incoming `bdbg` server commands into decoded
/// [`BotDebugSnapshot`]s.
#[derive(Debug, Default)]
pub struct BotDebugChunkAssembler {
    active_seq: Option<u32>,
    total_chunks: usize,
    received_count: usize,
    chunks: Vec<Option<String>>,
}

impl BotDebugChunkAssembler {
    /// Create a fresh chunk assembler.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear any partially assembled snapshot (e.g. on disconnect or map change).
    pub fn reset(&mut self) {
        self.active_seq = None;
        self.total_chunks = 0;
        self.received_count = 0;
        self.chunks.clear();
    }

    /// Ingest a raw `svc_serverCommand` line.
    ///
    /// Returns:
    /// - `Ok(None)` if the command is not a `bdbg` packet or more chunks are still pending.
    /// - `Ok(Some(snapshot))` when the final chunk completes and decodes cleanly.
    /// - `Err(err)` if a `bdbg` command is malformed or exceeds safety caps.
    pub fn ingest_server_command(
        &mut self,
        command: &str,
    ) -> Result<Option<BotDebugSnapshot>, BotDebugWireError> {
        let Some(rest) = command
            .strip_prefix(BOT_DEBUG_SERVER_CMD)
            .and_then(|s| s.strip_prefix(' '))
        else {
            return Ok(None);
        };
        let mut parts = rest.split_whitespace();
        let seq_str = parts.next().ok_or_else(|| {
            BotDebugWireError::InvalidCommand("missing bdbg sequence number".to_owned())
        })?;
        let frac_str = parts.next().ok_or_else(|| {
            BotDebugWireError::InvalidCommand("missing bdbg chunk fraction".to_owned())
        })?;
        let payload = parts.next().ok_or_else(|| {
            BotDebugWireError::InvalidCommand("missing bdbg payload chunk".to_owned())
        })?;
        if parts.next().is_some() {
            return Err(BotDebugWireError::InvalidCommand(
                "unexpected trailing token in bdbg command".to_owned(),
            ));
        }
        if payload.len() > MAX_BOT_DEBUG_CHUNK_CHARS {
            return Err(BotDebugWireError::LimitExceeded(format!(
                "bdbg chunk length {} exceeds {MAX_BOT_DEBUG_CHUNK_CHARS}",
                payload.len()
            )));
        }

        let seq = seq_str.parse::<u32>().map_err(|_| {
            BotDebugWireError::InvalidCommand(format!("invalid bdbg seq: {seq_str}"))
        })?;
        let (idx_str, total_str) = frac_str.split_once('/').ok_or_else(|| {
            BotDebugWireError::InvalidCommand(format!("invalid bdbg fraction: {frac_str}"))
        })?;
        let idx_one_based = idx_str.parse::<usize>().map_err(|_| {
            BotDebugWireError::InvalidCommand(format!("invalid bdbg chunk idx: {idx_str}"))
        })?;
        let total = total_str.parse::<usize>().map_err(|_| {
            BotDebugWireError::InvalidCommand(format!("invalid bdbg chunk total: {total_str}"))
        })?;

        if total == 0 || total > MAX_BOT_DEBUG_CHUNKS {
            return Err(BotDebugWireError::LimitExceeded(format!(
                "bdbg total chunks {total} outside 1..={MAX_BOT_DEBUG_CHUNKS}"
            )));
        }
        if idx_one_based == 0 || idx_one_based > total {
            return Err(BotDebugWireError::LimitExceeded(format!(
                "bdbg chunk index {idx_one_based} outside 1..={total}"
            )));
        }

        // Fast path for single-chunk snapshots (no heap slot vector needed).
        if total == 1 {
            self.reset();
            let raw = decode_base64url(payload)?;
            return decode_bot_debug_snapshot(&raw).map(Some);
        }

        // Start a fresh assembly window when a newer sequence arrives; drop stale sequences.
        match self.active_seq {
            Some(active) if seq == active && self.total_chunks == total => {}
            Some(active) if seq < active => {
                return Ok(None);
            }
            _ => {
                self.active_seq = Some(seq);
                self.total_chunks = total;
                self.received_count = 0;
                self.chunks = vec![None; total];
            }
        }

        let slot = idx_one_based - 1;
        if self.chunks[slot].is_none() {
            self.received_count += 1;
        }
        self.chunks[slot] = Some(payload.to_owned());

        if self.received_count < self.total_chunks {
            return Ok(None);
        }

        let total_chars: usize = self
            .chunks
            .iter()
            .filter_map(|c| c.as_ref().map(String::len))
            .sum();
        let mut combined = String::with_capacity(total_chars);
        for part in self.chunks.drain(..) {
            if let Some(text) = part {
                combined.push_str(&text);
            }
        }
        self.reset();
        let raw = decode_base64url(&combined)?;
        decode_bot_debug_snapshot(&raw).map(Some)
    }
}

impl fmt::Display for BotDebugLayers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format_names())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot() -> BotDebugSnapshot {
        BotDebugSnapshot {
            seq: 42,
            server_time_ms: 123_450,
            active_layers: BotDebugLayers::ALL,
            camera_origin: Vec3::new(1024.25, -512.5, 192.0),
            inspect_radius: 1_800.0,
            selected_bot: Some(3),
            nav_generation: 7,
            nav_polys: vec![DebugNavPoly {
                verts: vec![
                    Vec3::new(0.0, 0.0, 0.0),
                    Vec3::new(128.0, 0.0, 0.0),
                    Vec3::new(128.0, 128.0, 8.0),
                    Vec3::new(0.0, 128.0, 8.0),
                ],
                area_flags: 1 | (1 << 9),
                clearance_radius: 18.0,
                tile_idx: 2,
                poly_idx: 15,
            }],
            gates: vec![DebugDynamicGate {
                mins: Vec3::new(256.0, -64.0, 0.0),
                maxs: Vec3::new(320.0, 64.0, 96.0),
                gate_id: 14,
                state: DebugGateState::TeamAxisCovertOk,
                area_flags: 1 << 13,
            }],
            offmesh_links: vec![DebugOffMeshLink {
                start: Vec3::new(64.0, 32.0, 0.0),
                end: Vec3::new(64.0, 32.0, 144.0),
                radius: 24.0,
                area_flags: 1 << 4,
                bidirectional: true,
            }],
            route_edges: vec![DebugRouteEdge {
                from: Vec3::new(0.0, 0.0, 16.0),
                to: Vec3::new(512.0, 256.0, 16.0),
                weight: 3.5,
                enabled: true,
                team: DebugGoalTeam::Allies,
                label: "ROUTE_west_flank".to_owned(),
            }],
            goals: vec![DebugMapGoal {
                id: 0xDEAD_BEEF_1234_5678,
                name: "PLANT_Old_City_Wall".to_owned(),
                kind_tag: "PLANT".to_owned(),
                pos: Vec3::new(800.0, -128.0, 24.0),
                radius: 96.0,
                aim_dir: Some(Vec3::new(1.0, 0.0, 0.0)),
                active: true,
                team: DebugGoalTeam::Allies,
                priority: 0.95,
                users_in_progress: 2,
                max_in_progress: 3,
                users_in_use: 1,
                max_in_use: 1,
            }],
            selected_path: vec![
                DebugPathWaypoint {
                    pos: Vec3::new(100.0, 50.0, 0.0),
                    area_flags: 1,
                    is_offmesh: false,
                },
                DebugPathWaypoint {
                    pos: Vec3::new(350.0, 100.0, 24.0),
                    area_flags: 1 << 4,
                    is_offmesh: true,
                },
            ],
            selected_steer_target: Some(Vec3::new(350.0, 100.0, 24.0)),
            los_rays: vec![
                DebugLosRay {
                    start: Vec3::new(100.0, 50.0, 48.0),
                    end: Vec3::new(400.0, 50.0, 48.0),
                    clear: true,
                    target_slot: 5,
                },
                DebugLosRay {
                    start: Vec3::new(100.0, 50.0, 48.0),
                    end: Vec3::new(220.0, -120.0, 48.0),
                    clear: false,
                    target_slot: 8,
                },
            ],
            bots: vec![DebugBotSummary {
                slot: 3,
                name: "[BOT]Hans".to_owned(),
                team: 1,
                class: 2,
                origin: Vec3::new(100.0, 50.0, 0.0),
                health: 120,
                vital: DebugBotVital::Alive,
                stalled_ms: 450,
                job: "PlantExplosive".to_owned(),
                goal_pos: Some(Vec3::new(800.0, -128.0, 24.0)),
                steer_target: Some(Vec3::new(350.0, 100.0, 24.0)),
                path_waypoints: 2,
                path_partial: false,
                perceived_targets: 2,
            }],
            truncated: false,
        }
    }

    #[test]
    fn binary_snapshot_roundtrips_all_primitives_with_exact_quantization() {
        let original = sample_snapshot();
        let encoded = encode_bot_debug_snapshot(&original).expect("encode snapshot");
        assert!(encoded.len() <= MAX_BOT_DEBUG_PAYLOAD_BYTES);

        let decoded = decode_bot_debug_snapshot(&encoded).expect("decode snapshot");
        assert_eq!(decoded.seq, original.seq);
        assert_eq!(decoded.server_time_ms, original.server_time_ms);
        assert_eq!(decoded.active_layers, original.active_layers);
        assert!((decoded.camera_origin - original.camera_origin).length() < 0.01);
        assert_eq!(decoded.selected_bot, original.selected_bot);
        assert_eq!(decoded.nav_generation, original.nav_generation);
        assert_eq!(decoded.nav_polys.len(), 1);
        assert_eq!(decoded.nav_polys[0].verts.len(), 4);
        assert_eq!(decoded.gates, original.gates);
        assert_eq!(decoded.offmesh_links, original.offmesh_links);
        assert_eq!(decoded.route_edges, original.route_edges);
        assert_eq!(decoded.goals.len(), 1);
        assert_eq!(decoded.goals[0].name, "PLANT_Old_City_Wall");
        assert_eq!(decoded.goals[0].users_in_progress, 2);
        assert_eq!(decoded.goals[0].users_in_use, 1);
        assert!(
            (decoded.goals[0].aim_dir.unwrap() - Vec3::X).length() < 1e-3,
            "aim_dir should survive unit quantization"
        );
        assert_eq!(decoded.selected_path, original.selected_path);
        assert_eq!(
            decoded.selected_steer_target,
            original.selected_steer_target
        );
        assert_eq!(decoded.los_rays, original.los_rays);
        assert_eq!(decoded.bots, original.bots);
    }

    #[test]
    fn chunked_server_commands_reassemble_out_of_order_and_drop_stale_sequences() {
        // Build a large snapshot that forces multiple `bdbg` server-command chunks.
        let mut snap = sample_snapshot();
        for i in 0..48u16 {
            let x = f32::from(i) * 32.0;
            snap.nav_polys.push(DebugNavPoly {
                verts: vec![
                    Vec3::new(x, 0.0, 0.0),
                    Vec3::new(x + 24.0, 0.0, 0.0),
                    Vec3::new(x + 24.0, 24.0, 0.0),
                    Vec3::new(x, 24.0, 0.0),
                ],
                area_flags: 1,
                clearance_radius: 18.0,
                tile_idx: 0,
                poly_idx: i,
            });
        }
        let cmds = encode_server_commands(&snap).expect("chunk encode");
        assert!(cmds.len() >= 2, "expected multi-chunk encoding");
        for cmd in &cmds {
            assert!(
                cmd.len() < 1024,
                "command length {} must stay below MAX_STRING_CHARS",
                cmd.len()
            );
        }

        let mut asm = BotDebugChunkAssembler::new();
        // Feed non-bdbg server command -> ignored cleanly.
        assert_eq!(asm.ingest_server_command("print \"hello\"").unwrap(), None);

        // Deliver chunks in reverse order.
        let mut decoded = None;
        for cmd in cmds.iter().rev() {
            if let Some(s) = asm.ingest_server_command(cmd).expect("ingest chunk") {
                decoded = Some(s);
            }
        }
        let decoded = decoded.expect("multi-chunk snapshot should reassemble");
        assert_eq!(decoded.seq, snap.seq);
        assert_eq!(decoded.nav_polys.len(), snap.nav_polys.len());

        // Start seq=50, feed a stale seq=42 chunk -> stale chunk must not clobber seq=50.
        let mut newer = snap.clone();
        newer.seq = 50;
        let newer_cmds = encode_server_commands(&newer).expect("newer chunk encode");
        assert!(asm.ingest_server_command(&newer_cmds[0]).unwrap().is_none());
        assert!(asm.ingest_server_command(&cmds[0]).unwrap().is_none());
        let mut finished = None;
        for cmd in &newer_cmds[1..] {
            if let Some(s) = asm.ingest_server_command(cmd).unwrap() {
                finished = Some(s);
            }
        }
        assert_eq!(finished.expect("seq 50 completes").seq, 50);
    }

    #[test]
    fn decoder_rejects_malformed_truncated_and_oversized_untrusted_inputs() {
        assert!(matches!(
            decode_bot_debug_snapshot(&[]),
            Err(BotDebugWireError::Truncated { .. })
        ));
        assert!(matches!(
            decode_bot_debug_snapshot(b"NOPE\x01\x00\x00\x00"),
            Err(BotDebugWireError::InvalidMagic(_))
        ));
        assert!(matches!(
            decode_bot_debug_snapshot(b"BDBG\x09\x00\x00\x00"),
            Err(BotDebugWireError::UnsupportedVersion { found: 9, .. })
        ));
        assert!(matches!(
            decode_bot_debug_snapshot(&vec![0u8; MAX_BOT_DEBUG_PAYLOAD_BYTES + 1]),
            Err(BotDebugWireError::TooLarge { .. })
        ));

        // Corrupt a valid payload by truncating at every byte offset and appending trailing junk.
        let valid = encode_bot_debug_snapshot(&sample_snapshot()).unwrap();
        for cut in 0..valid.len() {
            assert!(
                decode_bot_debug_snapshot(&valid[..cut]).is_err(),
                "truncated payload at {cut} must fail cleanly"
            );
        }
        let mut with_trailing = valid.clone();
        with_trailing.push(0xAA);
        assert!(matches!(
            decode_bot_debug_snapshot(&with_trailing),
            Err(BotDebugWireError::TrailingBytes(1))
        ));

        // Non-finite floats are sanitized during encode rather than panicking.
        let mut nan_snap = sample_snapshot();
        nan_snap.camera_origin = Vec3::new(f32::NAN, f32::INFINITY, f32::NEG_INFINITY);
        nan_snap.inspect_radius = f32::NAN;
        let bytes = encode_bot_debug_snapshot(&nan_snap).unwrap();
        let decoded = decode_bot_debug_snapshot(&bytes).unwrap();
        assert!(decoded.camera_origin.is_finite());
        assert_eq!(decoded.inspect_radius, DEFAULT_DEBUG_INSPECT_RADIUS);

        // Assembler rejects bad base64 and absurd chunk counts without panicking.
        let mut asm = BotDebugChunkAssembler::new();
        assert!(
            asm.ingest_server_command("bdbg 1 1/1 !!!invalid!!!")
                .is_err()
        );
        assert!(asm.ingest_server_command("bdbg 1 1/999999 AAAA").is_err());
        assert!(asm.ingest_server_command("bdbg 1 0/2 AAAA").is_err());
    }

    #[test]
    fn layer_specs_client_requests_and_draw_commands_parse_cleanly() {
        assert_eq!(
            BotDebugLayers::parse_spec("off").unwrap(),
            BotDebugLayers::NONE
        );
        assert_eq!(
            BotDebugLayers::parse_spec("all").unwrap(),
            BotDebugLayers::ALL
        );
        let combo = BotDebugLayers::parse_spec("nav|goals|routes|paths").unwrap();
        assert!(combo.contains(BotDebugLayers::NAV));
        assert!(combo.contains(BotDebugLayers::GOALS));
        assert!(combo.contains(BotDebugLayers::ROUTES));
        assert!(combo.contains(BotDebugLayers::PATHS));
        assert!(!combo.contains(BotDebugLayers::GATES));
        assert!(BotDebugLayers::parse_spec("bogus_layer").is_err());

        let sub = BotDebugClientRequest::SetSubscription {
            layers: combo,
            selected_bot: Some(12),
            radius: 2_048.0,
        };
        let wire = sub.format_client_command();
        assert_eq!(
            BotDebugClientRequest::parse_client_command(&wire).unwrap(),
            sub
        );

        let author = BotDebugClientRequest::AuthorGoal(BotGoalAuthorAction::AddGoal {
            kind: "defend".to_owned(),
            name: "DEFEND_north_gate".to_owned(),
            radius: 96.0,
        });
        let author_wire = author.format_client_command();
        assert_eq!(
            BotDebugClientRequest::parse_client_command(&author_wire).unwrap(),
            author
        );

        assert_eq!(
            parse_bot_draw_command(&["draw_nav", "1"]),
            Some(BotDebugDrawToggle::Layer {
                layers: BotDebugLayers::NAV | BotDebugLayers::OFFMESH,
                enable: Some(true),
            })
        );
        assert_eq!(
            parse_bot_draw_command(&["draw_goals"]),
            Some(BotDebugDrawToggle::Layer {
                layers: BotDebugLayers::GOALS,
                enable: None,
            })
        );
        assert_eq!(
            parse_bot_draw_command(&["debugbot", "7"]),
            Some(BotDebugDrawToggle::SelectBot {
                slot: Some(7),
                enable_overlay: true,
            })
        );
        assert_eq!(
            parse_bot_draw_command(&["debugbot", "off"]),
            Some(BotDebugDrawToggle::SelectBot {
                slot: None,
                enable_overlay: false,
            })
        );
    }
}
