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

use serde::{Deserialize, Serialize};
use thiserror::Error;

mod codec;
mod commands;
mod framing;
#[cfg(test)]
mod tests;
mod types;

pub use codec::{decode_bot_debug_snapshot, encode_bot_debug_snapshot};
pub use commands::{
    BotDebugClientRequest, BotDebugDrawToggle, BotGoalAuthorAction, parse_bot_draw_command,
    sanitize_radius, truncate_utf8,
};
pub use framing::{BotDebugChunkAssembler, encode_server_commands};
pub use types::{
    BotDebugSnapshot, DebugBotSummary, DebugBotVital, DebugDynamicGate, DebugGateState,
    DebugGoalTeam, DebugLosRay, DebugMapGoal, DebugNavPoly, DebugOffMeshLink, DebugPathWaypoint,
    DebugRouteEdge,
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

impl fmt::Display for BotDebugLayers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format_names())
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
