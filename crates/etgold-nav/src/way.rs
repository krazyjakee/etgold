//! Bounded pure-Rust Omni-Bot `.way` waypoint graph parser (format versions 7–9, Omni-Bot
//! 0.7x–0.9x), `ENAV1` navmesh off-mesh/gate enrichment, and optional waypoint-graph A* fallback.
//!
//! Strictly Bevy-free and preserves native id Tech 3 **right-handed Z-up `f32`** Quake units
//! (`glam::Vec3`). All counts, string lengths, and coordinates are validated before allocation so
//! truncated or malicious community `.way` files never panic or OOM.

mod enrich;
mod et_file;
mod path;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

pub use enrich::{
    WayDynamicGate, WayEnrichConfig, WayEnrichReport, WayGateKind, enrich_navmesh_with_way,
};
use etgold_bsp::EGW_HARD_COORD_BOUND;
use glam::Vec3;
pub use path::{WayPath, WayPathFilter, WayPathNode, find_way_path};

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

/// Fixed byte length of the common `.way` header (`version: u8`, `num_waypoints: u32`,
/// `comments: [u8; 32]`).
const WAY_HEADER_BYTES: usize = 1 + 4 + 32;
/// Minimum byte length of one serialized waypoint record (pos 12 + flags 8 + props 1 + radius 4 +
/// facing 12 + uid 4 + name_len 1 = 42 bytes).
const MIN_WAYPOINT_BYTES: usize = 42;
/// Fixed byte length of one serialized directed connection (`target_index: u32` + `flags: u32`).
const CONNECTION_BYTES: usize = 8;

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
    /// Strictly decode an Omni-Bot `.way` binary payload (versions 7–9) with bounded allocations
    /// and zero panics on truncated or malformed inputs.
    pub fn decode(bytes: &[u8]) -> Result<Self, WayError> {
        if bytes.len() > MAX_WAY_BYTES {
            return Err(WayError::TooLarge {
                actual: bytes.len(),
                max: MAX_WAY_BYTES,
            });
        }
        if bytes.len() < WAY_HEADER_BYTES {
            return Err(WayError::Truncated {
                context: "header",
                expected: WAY_HEADER_BYTES,
                actual: bytes.len(),
            });
        }

        let mut reader = WayReader::new(bytes);
        let version = reader.read_u8("version")?;
        if !(MIN_WAY_VERSION..=MAX_WAY_VERSION).contains(&version) {
            return Err(WayError::UnsupportedVersion { found: version });
        }
        let num_waypoints = reader.read_u32("num_waypoints")? as usize;
        if num_waypoints > MAX_WAYPOINTS {
            return Err(WayError::LimitExceeded(format!(
                "waypoint count {num_waypoints} exceeds MAX_WAYPOINTS ({MAX_WAYPOINTS})"
            )));
        }
        let comment_bytes = reader.read_fixed::<32>("comments")?;
        let comment_end = comment_bytes
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(comment_bytes.len());
        let comments = String::from_utf8_lossy(&comment_bytes[..comment_end])
            .trim()
            .to_owned();

        // Released ET files have a 293-byte header. Keep the compact ETGold
        // encoding readable for tools and existing caches as well.
        if bytes.len() >= 293 && bytes[5..37].contains(&0) && bytes[37..269].iter().all(|&b| b == 0)
        {
            return et_file::decode(bytes, version, num_waypoints, comments);
        }

        // V9 includes a flag-name mapping dictionary before the waypoint array so flag bit
        // assignments remain portable across Omni-Bot 0.8x–0.9x builds.
        let mut flag_remap: Vec<(u64, u64)> = Vec::new();
        if version == 9 {
            let num_flags = usize::from(reader.read_u16("v9_flag_count")?);
            if num_flags > MAX_WAY_FLAG_ENTRIES {
                return Err(WayError::LimitExceeded(format!(
                    "V9 flag dictionary count {num_flags} exceeds MAX_WAY_FLAG_ENTRIES \
                     ({MAX_WAY_FLAG_ENTRIES})"
                )));
            }
            let min_dict_bytes = num_flags.saturating_mul(9);
            if reader.remaining() < min_dict_bytes {
                return Err(WayError::Truncated {
                    context: "v9 flag dictionary",
                    expected: min_dict_bytes,
                    actual: reader.remaining(),
                });
            }
            flag_remap.reserve(num_flags);
            for _ in 0..num_flags {
                let raw_bit = reader.read_u64("v9_flag_bit")?;
                let flag_name = reader.read_len8_string("v9_flag_name")?;
                let canonical = way_flags::from_name(&flag_name);
                if raw_bit != 0 && canonical != 0 {
                    flag_remap.push((raw_bit, canonical));
                }
            }
        }

        // Pre-check minimum payload bytes before allocating the waypoint Vec (OOM protection).
        let min_wp_bytes = num_waypoints
            .checked_mul(MIN_WAYPOINT_BYTES + 1)
            .ok_or_else(|| WayError::LimitExceeded("waypoint byte length overflow".to_owned()))?;
        if reader.remaining() < min_wp_bytes {
            return Err(WayError::Truncated {
                context: "waypoints",
                expected: min_wp_bytes,
                actual: reader.remaining(),
            });
        }

        let mut waypoints = Vec::with_capacity(num_waypoints);
        for wp_idx in 0..num_waypoints {
            let position = reader.read_vec3("waypoint.position")?;
            validate_way_vec3("waypoint.position", position)?;
            let raw_flags = reader.read_u64("waypoint.flags")?;
            let flags = remap_flags(raw_flags, &flag_remap);

            let prop_count = usize::from(reader.read_u8("waypoint.prop_count")?);
            if prop_count > MAX_PROPERTIES_PER_WAYPOINT {
                return Err(WayError::LimitExceeded(format!(
                    "waypoint[{wp_idx}] property count {prop_count} exceeds \
                     MAX_PROPERTIES_PER_WAYPOINT ({MAX_PROPERTIES_PER_WAYPOINT})"
                )));
            }
            let mut properties = BTreeMap::new();
            for _ in 0..prop_count {
                let key = reader.read_len8_string("waypoint.prop_key")?;
                let val = reader.read_len8_string("waypoint.prop_val")?;
                if !key.is_empty() {
                    properties.insert(key, val);
                }
            }

            let radius = reader.read_f32("waypoint.radius")?;
            if !radius.is_finite() || radius < 0.0 || radius > EGW_HARD_COORD_BOUND {
                return Err(WayError::OutOfBounds(format!(
                    "waypoint[{wp_idx}].radius {radius} is invalid"
                )));
            }
            let facing = reader.read_vec3("waypoint.facing")?;
            if !facing.is_finite() {
                return Err(WayError::OutOfBounds(format!(
                    "waypoint[{wp_idx}].facing {facing:?} is non-finite"
                )));
            }
            let uid = reader.read_u32("waypoint.uid")?;
            let name = reader.read_len8_string("waypoint.name")?;

            waypoints.push(WayWaypoint {
                uid,
                position,
                radius: if radius <= 0.0 { 35.0 } else { radius },
                facing,
                flags,
                name,
                properties,
                connections: Vec::new(),
            });
        }

        for (wp_idx, wp) in waypoints.iter_mut().enumerate() {
            let conn_count = usize::from(reader.read_u8("waypoint.conn_count")?);
            if conn_count > MAX_CONNECTIONS_PER_WAYPOINT {
                return Err(WayError::LimitExceeded(format!(
                    "waypoint[{wp_idx}] connection count {conn_count} exceeds \
                     MAX_CONNECTIONS_PER_WAYPOINT ({MAX_CONNECTIONS_PER_WAYPOINT})"
                )));
            }
            let need = conn_count.saturating_mul(CONNECTION_BYTES);
            if reader.remaining() < need {
                return Err(WayError::Truncated {
                    context: "connections",
                    expected: need,
                    actual: reader.remaining(),
                });
            }
            let mut conns = Vec::with_capacity(conn_count);
            for _ in 0..conn_count {
                let target_index = reader.read_u32("conn.target_index")?;
                let raw_conn_flags = reader.read_u32("conn.flags")?;
                if target_index as usize >= num_waypoints {
                    return Err(WayError::InvalidData(format!(
                        "waypoint[{wp_idx}] connection target {target_index} >= {num_waypoints}"
                    )));
                }
                let mapped_flags = remap_flags(u64::from(raw_conn_flags), &flag_remap) as u32;
                conns.push(WayConnection {
                    target_index,
                    flags: mapped_flags,
                });
            }
            wp.connections = conns;
        }

        Ok(Self {
            version,
            comments,
            waypoints,
        })
    }

    /// Deterministically encode this [`WayGraph`] into binary Omni-Bot `.way` bytes using
    /// `self.version` (`7`, `8`, or `9`).
    pub fn encode(&self) -> Result<Vec<u8>, WayError> {
        if !(MIN_WAY_VERSION..=MAX_WAY_VERSION).contains(&self.version) {
            return Err(WayError::UnsupportedVersion {
                found: self.version,
            });
        }
        if self.waypoints.len() > MAX_WAYPOINTS {
            return Err(WayError::LimitExceeded(format!(
                "waypoint count {} exceeds MAX_WAYPOINTS ({MAX_WAYPOINTS})",
                self.waypoints.len()
            )));
        }

        let mut out = Vec::new();
        out.push(self.version);
        out.extend_from_slice(&(self.waypoints.len() as u32).to_le_bytes());

        let mut comment_buf = [0u8; 32];
        let cbytes = self.comments.as_bytes();
        let copy_len = cbytes.len().min(32);
        comment_buf[..copy_len].copy_from_slice(&cbytes[..copy_len]);
        out.extend_from_slice(&comment_buf);

        if self.version == 9 {
            let dict = canonical_v9_flag_dictionary();
            out.extend_from_slice(&(dict.len() as u16).to_le_bytes());
            for &(bit, name) in dict {
                out.extend_from_slice(&bit.to_le_bytes());
                push_len8_str(&mut out, name)?;
            }
        }

        for (wp_idx, wp) in self.waypoints.iter().enumerate() {
            validate_way_vec3("waypoint.position", wp.position)?;
            if !wp.radius.is_finite() || wp.radius < 0.0 || wp.radius > EGW_HARD_COORD_BOUND {
                return Err(WayError::OutOfBounds(format!(
                    "waypoint[{wp_idx}].radius {} is invalid",
                    wp.radius
                )));
            }
            if !wp.facing.is_finite() {
                return Err(WayError::OutOfBounds(format!(
                    "waypoint[{wp_idx}].facing {:?} is non-finite",
                    wp.facing
                )));
            }
            if wp.properties.len() > MAX_PROPERTIES_PER_WAYPOINT {
                return Err(WayError::LimitExceeded(format!(
                    "waypoint[{wp_idx}] properties exceed MAX_PROPERTIES_PER_WAYPOINT"
                )));
            }
            push_vec3(&mut out, wp.position);
            out.extend_from_slice(&wp.flags.to_le_bytes());
            out.push(wp.properties.len() as u8);
            for (k, v) in &wp.properties {
                push_len8_str(&mut out, k)?;
                push_len8_str(&mut out, v)?;
            }
            out.extend_from_slice(&wp.radius.to_le_bytes());
            push_vec3(&mut out, wp.facing);
            out.extend_from_slice(&wp.uid.to_le_bytes());
            push_len8_str(&mut out, &wp.name)?;
        }

        for (wp_idx, wp) in self.waypoints.iter().enumerate() {
            if wp.connections.len() > MAX_CONNECTIONS_PER_WAYPOINT {
                return Err(WayError::LimitExceeded(format!(
                    "waypoint[{wp_idx}] connections exceed MAX_CONNECTIONS_PER_WAYPOINT"
                )));
            }
            out.push(wp.connections.len() as u8);
            for conn in &wp.connections {
                if conn.target_index as usize >= self.waypoints.len() {
                    return Err(WayError::InvalidData(format!(
                        "waypoint[{wp_idx}] connection target {} >= {}",
                        conn.target_index,
                        self.waypoints.len()
                    )));
                }
                out.extend_from_slice(&conn.target_index.to_le_bytes());
                out.extend_from_slice(&conn.flags.to_le_bytes());
            }
        }

        if out.len() > MAX_WAY_BYTES {
            return Err(WayError::TooLarge {
                actual: out.len(),
                max: MAX_WAY_BYTES,
            });
        }
        Ok(out)
    }

    /// Find the nearest waypoint index within Euclidean distance `max_dist` of `pos`.
    #[must_use]
    pub fn find_nearest_waypoint(&self, pos: Vec3, max_dist: f32) -> Option<(usize, f32)> {
        self.nearest_matching(pos, max_dist, |_| true)
    }

    fn nearest_matching(
        &self,
        pos: Vec3,
        max_dist: f32,
        accepts: impl Fn(&WayWaypoint) -> bool,
    ) -> Option<(usize, f32)> {
        if !pos.is_finite() || !max_dist.is_finite() || max_dist < 0.0 {
            return None;
        }
        let mut best = None;
        let mut best_sq = max_dist * max_dist;
        for (idx, wp) in self.waypoints.iter().enumerate() {
            let d_sq = pos.distance_squared(wp.position);
            if d_sq <= best_sq && (best.is_none() || d_sq < best_sq) && accepts(wp) {
                best_sq = d_sq;
                best = Some(idx);
            }
        }
        best.map(|idx| (idx, best_sq.sqrt()))
    }
}

fn canonical_v9_flag_dictionary() -> &'static [(u64, &'static str)] {
    &[
        (way_flags::TEAM1, "team1"),
        (way_flags::TEAM2, "team2"),
        (way_flags::TEAM3, "team3"),
        (way_flags::TEAM4, "team4"),
        (way_flags::CROUCH, "crouch"),
        (way_flags::PRONE, "prone"),
        (way_flags::JUMP, "jump"),
        (way_flags::DOUBLEJUMP, "doublejump"),
        (way_flags::SPRINT, "sprint"),
        (way_flags::CLIMB, "climb"),
        (way_flags::TELEPORT, "teleport"),
        (way_flags::BLOCKABLE, "blockable"),
        (way_flags::CLOSED, "closed"),
        (way_flags::INFILTRATOR, "infiltrator"),
        (way_flags::PATHTHROUGH, "paththrough"),
        (way_flags::DOOR, "door"),
        (way_flags::WATER, "inwater"),
        (way_flags::SNEAK, "sneak"),
        (way_flags::JUMP_LOW, "jumplow"),
    ]
}

fn remap_flags(raw: u64, dict: &[(u64, u64)]) -> u64 {
    if dict.is_empty() {
        return raw;
    }
    let mut out = 0u64;
    for &(file_bit, canonical_bit) in dict {
        if (raw & file_bit) != 0 {
            out |= canonical_bit;
        }
    }
    out
}

fn validate_way_vec3(label: &str, v: Vec3) -> Result<(), WayError> {
    if !v.is_finite()
        || v.x.abs() > EGW_HARD_COORD_BOUND
        || v.y.abs() > EGW_HARD_COORD_BOUND
        || v.z.abs() > EGW_HARD_COORD_BOUND
    {
        return Err(WayError::OutOfBounds(format!(
            "{label} {v:?} exceeds hard coordinate bound ±{EGW_HARD_COORD_BOUND}"
        )));
    }
    Ok(())
}

fn push_vec3(buf: &mut Vec<u8>, v: Vec3) {
    buf.extend_from_slice(&v.x.to_le_bytes());
    buf.extend_from_slice(&v.y.to_le_bytes());
    buf.extend_from_slice(&v.z.to_le_bytes());
}

fn push_len8_str(buf: &mut Vec<u8>, s: &str) -> Result<(), WayError> {
    let bytes = s.as_bytes();
    if bytes.len() > MAX_WAY_STRING_LEN {
        return Err(WayError::LimitExceeded(format!(
            "string length {} exceeds MAX_WAY_STRING_LEN ({MAX_WAY_STRING_LEN})",
            bytes.len()
        )));
    }
    buf.push(bytes.len() as u8);
    buf.extend_from_slice(bytes);
    Ok(())
}

struct WayReader<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> WayReader<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }

    const fn remaining(&self) -> usize {
        self.data.len() - self.offset
    }

    fn read_fixed<const N: usize>(&mut self, context: &'static str) -> Result<[u8; N], WayError> {
        let end = self.offset.checked_add(N).ok_or(WayError::Truncated {
            context,
            expected: N,
            actual: self.remaining(),
        })?;
        let slice = self.data.get(self.offset..end).ok_or(WayError::Truncated {
            context,
            expected: N,
            actual: self.remaining(),
        })?;
        self.offset = end;
        let mut out = [0u8; N];
        out.copy_from_slice(slice);
        Ok(out)
    }

    fn read_u8(&mut self, context: &'static str) -> Result<u8, WayError> {
        Ok(self.read_fixed::<1>(context)?[0])
    }

    fn read_u16(&mut self, context: &'static str) -> Result<u16, WayError> {
        Ok(u16::from_le_bytes(self.read_fixed::<2>(context)?))
    }

    fn read_u32(&mut self, context: &'static str) -> Result<u32, WayError> {
        Ok(u32::from_le_bytes(self.read_fixed::<4>(context)?))
    }

    fn read_u64(&mut self, context: &'static str) -> Result<u64, WayError> {
        Ok(u64::from_le_bytes(self.read_fixed::<8>(context)?))
    }

    fn read_f32(&mut self, context: &'static str) -> Result<f32, WayError> {
        Ok(f32::from_le_bytes(self.read_fixed::<4>(context)?))
    }

    fn read_vec3(&mut self, context: &'static str) -> Result<Vec3, WayError> {
        let x = self.read_f32(context)?;
        let y = self.read_f32(context)?;
        let z = self.read_f32(context)?;
        Ok(Vec3::new(x, y, z))
    }

    fn read_len8_string(&mut self, context: &'static str) -> Result<String, WayError> {
        let len = usize::from(self.read_u8(context)?);
        self.string(len, context)
    }

    fn string(&mut self, len: usize, context: &'static str) -> Result<String, WayError> {
        if len > MAX_WAY_STRING_LEN {
            return Err(WayError::LimitExceeded(context.to_owned()));
        }
        let end = self.offset.checked_add(len).ok_or(WayError::Truncated {
            context,
            expected: len,
            actual: self.remaining(),
        })?;
        let slice = self.data.get(self.offset..end).ok_or(WayError::Truncated {
            context,
            expected: len,
            actual: self.remaining(),
        })?;
        self.offset = end;
        let nul = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
        Ok(String::from_utf8_lossy(&slice[..nul]).into_owned())
    }
}
