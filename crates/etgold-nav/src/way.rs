//! Bounded pure-Rust Omni-Bot `.way` waypoint graph parser (format versions 7–9, Omni-Bot
//! 0.7x–0.9x), `ENAV1` navmesh off-mesh/gate enrichment, and optional waypoint-graph A* fallback.
//!
//! Strictly Bevy-free and preserves native id Tech 3 **right-handed Z-up `f32`** Quake units
//! (`glam::Vec3`). All counts, string lengths, and coordinates are validated before allocation so
//! truncated or malicious community `.way` files never panic or OOM.

mod astar;
mod codec;
mod enrich;
mod et_file;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use glam::Vec3;

pub use astar::{
    WayPath, WayPathFilter, WayPathNode, WaySearchScratch, find_way_path,
    find_way_path_with_scratch,
};
pub use enrich::{
    WayDynamicGate, WayEnrichConfig, WayEnrichReport, WayGateKind, enrich_navmesh_with_way,
};

/// Hard upper bound on an Omni-Bot `.way` payload in bytes (16 MiB).
pub const MAX_WAY_BYTES: usize = 16 * 1024 * 1024;
/// Maximum number of waypoints accepted in a single [`WayGraph`].
pub const MAX_WAYPOINTS: usize = 32_768;
/// Maximum number of outgoing connections accepted per waypoint.
pub const MAX_CONNECTIONS_PER_WAYPOINT: usize = 64;
/// Maximum number of key-value properties accepted per waypoint.
pub const MAX_PROPERTIES_PER_WAYPOINT: usize = 64;
/// Maximum number of flag-dictionary entries accepted in a V9 header.
pub const MAX_WAY_FLAG_ENTRIES: usize = 128;
/// Maximum byte length of a waypoint name or property key/value string (`u8::MAX`).
pub const MAX_WAY_STRING_LEN: usize = 255;
/// Default A* expansion cap for [`find_way_path`].
pub const DEFAULT_WAY_ASTAR_EXPANSIONS: usize = 8_192;
/// Minimum supported Omni-Bot `.way` serializer version (Omni-Bot 0.7x).
pub const MIN_WAY_VERSION: u8 = 7;
/// Maximum supported Omni-Bot `.way` serializer version (Omni-Bot 0.8x–0.9x).
pub const MAX_WAY_VERSION: u8 = 9;

/// Canonical Omni-Bot waypoint and connection navigation flag bitmasks (`F_NAV_*` / `F_ET_NAV_*`).
pub mod way_flags {
    /// Team 1 restriction (Axis in W:ET).
    pub const TEAM1: u64 = 1 << 0;
    /// Team 2 restriction (Allies in W:ET).
    pub const TEAM2: u64 = 1 << 1;
    /// Team 3 restriction (4-team mods).
    pub const TEAM3: u64 = 1 << 2;
    /// Team 4 restriction (4-team mods).
    pub const TEAM4: u64 = 1 << 3;
    /// Combined team-restriction mask (`TEAM1 | TEAM2 | TEAM3 | TEAM4`).
    pub const TEAM_ONLY: u64 = TEAM1 | TEAM2 | TEAM3 | TEAM4;
    /// Must crouch through waypoint/edge (`F_NAV_CROUCH`).
    pub const CROUCH: u64 = 1 << 4;
    /// Must go prone through waypoint/edge (`F_NAV_PRONE`).
    pub const PRONE: u64 = 1 << 5;
    /// Standard jump connection (`F_NAV_JUMP`).
    pub const JUMP: u64 = 1 << 6;
    /// Double-jump / trick-jump connection (`F_NAV_JUMPGAP` / `DOUBLEJUMP`).
    pub const DOUBLEJUMP: u64 = 1 << 7;
    /// Sprint across connection (`F_NAV_SPRINT`).
    pub const SPRINT: u64 = 1 << 8;
    /// Climbable ladder traversal (`F_NAV_CLIMB`).
    pub const CLIMB: u64 = 1 << 9;
    /// Teleporter traversal (`F_NAV_TELEPORT`).
    pub const TELEPORT: u64 = 1 << 10;
    /// Dynamic blockable path (constructible bridge / explosive wall: `F_NAV_BLOCKABLE`).
    pub const BLOCKABLE: u64 = 1 << 11;
    /// Currently closed path (`F_NAV_CLOSED`).
    pub const CLOSED: u64 = 1 << 12;
    /// Disguised Covert Ops may bypass enemy team door restriction (`F_NAV_INFILTRATOR`).
    pub const INFILTRATOR: u64 = 1 << 13;
    /// Paththrough traversal (lift, tram, button, breakable: `F_NAV_PATHTHROUGH`).
    pub const PATHTHROUGH: u64 = 1 << 14;
    /// Door / doorway interaction (`F_NAV_DOOR`).
    pub const DOOR: u64 = 1 << 15;
    /// Water / swim waypoint (`F_NAV_INWATER` / `F_NAV_UNDERWATER`).
    pub const WATER: u64 = 1 << 16;
    /// Sneak / quiet walk (`F_NAV_SNEAK`).
    pub const SNEAK: u64 = 1 << 17;
    /// Low jump / ledge drop (`F_NAV_JUMPLOW`).
    pub const JUMP_LOW: u64 = 1 << 18;

    /// Map an Omni-Bot V9 flag dictionary name (case-insensitive) to its canonical bitmask.
    #[must_use]
    pub fn from_name(name: &str) -> u64 {
        match name.trim().to_ascii_lowercase().as_str() {
            "team1" | "axis" => TEAM1,
            "team2" | "allies" | "allied" => TEAM2,
            "team3" => TEAM3,
            "team4" => TEAM4,
            "teamonly" | "team_only" => TEAM_ONLY,
            "crouch" => CROUCH,
            "prone" => PRONE,
            "jump" => JUMP,
            "doublejump" | "jumpgap" | "trickjump" => DOUBLEJUMP,
            "sprint" => SPRINT,
            "climb" | "ladder" => CLIMB,
            "teleport" => TELEPORT,
            "blockable" => BLOCKABLE,
            "closed" => CLOSED,
            "infiltrator" | "disguise" => INFILTRATOR,
            "paththrough" | "usepath" | "lift" => PATHTHROUGH,
            "door" => DOOR,
            "inwater" | "underwater" | "water" | "swim" => WATER,
            "sneak" => SNEAK,
            "jumplow" | "drop" => JUMP_LOW,
            _ => 0,
        }
    }

    /// Return human-readable flag tokens for all canonical bits set in `flags`.
    #[must_use]
    pub fn to_names(flags: u64) -> Vec<&'static str> {
        const TABLE: &[(u64, &str)] = &[
            (TEAM1, "team1"),
            (TEAM2, "team2"),
            (TEAM3, "team3"),
            (TEAM4, "team4"),
            (CROUCH, "crouch"),
            (PRONE, "prone"),
            (JUMP, "jump"),
            (DOUBLEJUMP, "doublejump"),
            (SPRINT, "sprint"),
            (CLIMB, "climb"),
            (TELEPORT, "teleport"),
            (BLOCKABLE, "blockable"),
            (CLOSED, "closed"),
            (INFILTRATOR, "infiltrator"),
            (PATHTHROUGH, "paththrough"),
            (DOOR, "door"),
            (WATER, "water"),
            (SNEAK, "sneak"),
            (JUMP_LOW, "jumplow"),
        ];
        TABLE
            .iter()
            .filter_map(|&(bit, name)| ((flags & bit) != 0).then_some(name))
            .collect()
    }
}

/// Errors returned while decoding or encoding an Omni-Bot `.way` file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WayError {
    /// Input or encoded payload exceeds [`MAX_WAY_BYTES`].
    #[error("Omni-Bot .way payload size {actual} exceeds maximum of {max} bytes")]
    TooLarge {
        /// Actual byte length.
        actual: usize,
        /// Maximum allowed byte length.
        max: usize,
    },
    /// Payload ended before the declared header, waypoint, or connection bytes could be read.
    #[error("truncated Omni-Bot .way {context}: needed {expected} bytes, got {actual}")]
    Truncated {
        /// Section being decoded.
        context: &'static str,
        /// Required byte count.
        expected: usize,
        /// Available remaining bytes.
        actual: usize,
    },
    /// Serializer version byte was outside supported Omni-Bot 0.7x–0.9x versions (`7..=9`).
    #[error(
        "unsupported Omni-Bot .way version {found} \
         (supported {MIN_WAY_VERSION}..={MAX_WAY_VERSION})"
    )]
    UnsupportedVersion {
        /// Version byte found in header.
        found: u8,
    },
    /// A declared waypoint, connection, property, or dictionary count exceeded its safety cap.
    #[error("Omni-Bot .way limit exceeded: {0}")]
    LimitExceeded(String),
    /// A coordinate, facing vector, or radius was non-finite or out of bounds.
    #[error("Omni-Bot .way value out of bounds: {0}")]
    OutOfBounds(String),
    /// A connection index or structural field was invalid.
    #[error("invalid Omni-Bot .way data: {0}")]
    InvalidData(String),
}

/// Directed edge from one [`WayWaypoint`] to another waypoint index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WayConnection {
    /// Zero-based index into [`WayGraph::waypoints`].
    pub target_index: u32,
    /// Connection-specific navigation flags (canonical `way_flags::*` lower 32 bits).
    pub flags: u32,
}

/// Single parsed Omni-Bot waypoint node in native id Tech 3 Z-up Quake units.
#[derive(Debug, Clone, PartialEq)]
pub struct WayWaypoint {
    /// Stable Omni-Bot waypoint UID.
    pub uid: u32,
    /// World position in native id Tech 3 right-handed Z-up Quake units.
    pub position: Vec3,
    /// Waypoint arrival radius in Quake units (`> 0.0`).
    pub radius: f32,
    /// Preferred facing direction vector in Z-up space (may be `Vec3::ZERO`).
    pub facing: Vec3,
    /// Canonical `way_flags::*` bitmask.
    pub flags: u64,
    /// Optional waypoint name (e.g., `"axis_door"`, `"bridge_south"`).
    pub name: String,
    /// Optional named properties (e.g., `"paththrough" => "Navigation_PT:lift"`).
    pub properties: BTreeMap<String, String>,
    /// Outgoing directed connections to neighboring waypoints.
    pub connections: Vec<WayConnection>,
}

/// Complete decoded Omni-Bot `.way` waypoint graph.
#[derive(Debug, Clone, PartialEq)]
pub struct WayGraph {
    /// Source serializer version (`7`, `8`, or `9`).
    pub version: u8,
    /// Header comment / author metadata string (up to 32 ASCII bytes).
    pub comments: String,
    /// Waypoint nodes in file order.
    pub waypoints: Vec<WayWaypoint>,
}

impl WayGraph {
    /// Find the nearest waypoint index within Euclidean distance `max_dist` of `pos`.
    #[must_use]
    pub fn find_nearest_waypoint(&self, pos: Vec3, max_dist: f32) -> Option<(usize, f32)> {
        if !pos.is_finite() || !max_dist.is_finite() || max_dist < 0.0 {
            return None;
        }
        let mut best_idx: Option<usize> = None;
        let mut best_sq = max_dist * max_dist;
        for (idx, wp) in self.waypoints.iter().enumerate() {
            let d_sq = pos.distance_squared(wp.position);
            if d_sq <= best_sq && (best_idx.is_none() || d_sq < best_sq) {
                best_sq = d_sq;
                best_idx = Some(idx);
            }
        }
        best_idx.map(|idx| (idx, best_sq.sqrt()))
    }
}
