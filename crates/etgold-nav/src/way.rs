//! Bounded pure-Rust Omni-Bot `.way` waypoint graph parser (format versions 7–9, Omni-Bot
//! 0.7x–0.9x), `ENAV1` navmesh off-mesh/gate enrichment, and optional waypoint-graph A* fallback.
//!
//! Strictly Bevy-free and preserves native id Tech 3 **right-handed Z-up `f32`** Quake units
//! (`glam::Vec3`). All counts, string lengths, and coordinates are validated before allocation so
//! truncated or malicious community `.way` files never panic or OOM.

mod et_file;

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};

use etgold_bsp::EGW_HARD_COORD_BOUND;
use etgold_bsp::navmesh::{
    EgwNavMesh, MAX_NAV_OFFMESH_LINKS, NAV_AREA_CROUCH, NAV_AREA_DOORWAY, NAV_AREA_DROP,
    NAV_AREA_DYNAMIC_GATE, NAV_AREA_JUMP_PAD, NAV_AREA_LADDER, NAV_AREA_PRONE, NAV_AREA_STAIR,
    NAV_AREA_TELEPORT, NAV_AREA_WATER, NavOffMeshLink, NavPolyRef, nav_area_with_gate_id,
};
use glam::Vec3;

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
        if !pos.is_finite() || !max_dist.is_finite() || max_dist < 0.0 {
            return None;
        }
        let mut best: Option<(usize, f32)> = None;
        let mut best_sq = max_dist * max_dist;
        for (idx, wp) in self.waypoints.iter().enumerate() {
            let d_sq = pos.distance_squared(wp.position);
            if d_sq <= best_sq && (best.is_none() || d_sq < best_sq) {
                best_sq = d_sq;
                best = Some((idx, d_sq.sqrt()));
            }
        }
        best
    }
}

/// Configuration controlling how [`WayGraph`] links and dynamic gates project onto [`EgwNavMesh`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WayEnrichConfig {
    /// Maximum Euclidean snap distance (Quake units) when attaching `.way` endpoints to `ENAV1`
    /// polygons.
    pub snap_radius: f32,
    /// Endpoints closer than this to an already-present off-mesh link with matching primary area
    /// flag are skipped as duplicates.
    pub dedup_radius: f32,
    /// Starting 16-bit gate ID allocated to `.way` dynamic gates when an overlapped polygon does
    /// not already carry a BSP `*N` inline model gate ID.
    pub base_gate_id: u16,
}

impl Default for WayEnrichConfig {
    fn default() -> Self {
        Self {
            snap_radius: 128.0,
            dedup_radius: 28.0,
            base_gate_id: 10_000,
        }
    }
}

/// Semantic dynamic gate type extracted from Omni-Bot `.way` flags for runtime `DynamicNavState`
/// synchronization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WayGateKind {
    /// `BLOCKABLE` path (constructible bridge or explosive barricade).
    Blockable {
        /// `true` unless the waypoint/edge also carries `CLOSED`.
        initially_open: bool,
    },
    /// `TEAM1` (Axis) or `TEAM2` (Allies) restricted door.
    TeamDoor {
        /// `1` = Axis (`TEAM1`), `2` = Allies (`TEAM2`).
        owner_team: u8,
        /// `true` when disguised Covert Ops (`INFILTRATOR`) may bypass this door.
        allow_infiltrator: bool,
    },
    /// Explicitly `CLOSED` gate without `BLOCKABLE` or team restriction.
    Closed,
    /// `PATHTHROUGH` transit link (lift, tram, elevator, switch-controlled barrier).
    Paththrough,
}

/// Dynamic gate extracted from `.way` flags and projected onto `ENAV1` polygons/off-mesh links.
#[derive(Debug, Clone, PartialEq)]
pub struct WayDynamicGate {
    /// Assigned 16-bit gate ID packed into overlapped `ENAV1` polygons/off-mesh links.
    pub gate_id: u16,
    /// Source Omni-Bot waypoint UID.
    pub waypoint_uid: u32,
    /// Optional waypoint name or paththrough descriptor.
    pub name: String,
    /// Gate world position in Z-up Quake units.
    pub pos: Vec3,
    /// Semantic gate kind.
    pub kind: WayGateKind,
    /// Navmesh polygons overlapped and tagged by this gate.
    pub polys: Vec<NavPolyRef>,
    /// Indices into [`EgwNavMesh::offmesh_links`] associated with this gate.
    pub offmesh_links: Vec<usize>,
}

/// Summary report returned by [`enrich_navmesh_with_way`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WayEnrichReport {
    /// Total new off-mesh links appended to the navmesh.
    pub added_offmesh_links: usize,
    /// Breakdown of added off-mesh links by traversal category.
    pub added_jumps: usize,
    pub added_ladders: usize,
    pub added_teleports: usize,
    pub added_paththroughs: usize,
    pub added_doorways: usize,
    /// Dynamic gates extracted from `BLOCKABLE`, `CLOSED`, `TEAM1`/`TEAM2`, and `PATHTHROUGH`.
    pub dynamic_gates: Vec<WayDynamicGate>,
}

/// Project Omni-Bot `.way` trick-jumps, ladders, teleporters, lift/tram paththroughs, and
/// blockable/team-door connections onto `mesh` as annotated [`NavOffMeshLink`]s and dynamic gates.
///
/// Preserves existing `ENAV1` polygons, portal links, and BSP `*N` gate IDs; never panics or
/// exceeds [`MAX_NAV_OFFMESH_LINKS`].
pub fn enrich_navmesh_with_way(
    mesh: &mut EgwNavMesh,
    way: &WayGraph,
    config: &WayEnrichConfig,
) -> WayEnrichReport {
    let mut report = WayEnrichReport::default();
    if way.waypoints.is_empty() {
        return report;
    }

    let bound = Vec3::splat(EGW_HARD_COORD_BOUND);
    let mut next_gate_id = config.base_gate_id.max(1);
    let mut visited_bidir: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut wp_gate_index: BTreeMap<usize, usize> = BTreeMap::new();

    // Pass 1: Extract dynamic gate records for blockable, closed, team-restricted, and
    // paththrough waypoints and tag overlapped navmesh polygons.
    for (wp_idx, wp) in way.waypoints.iter().enumerate() {
        let Some(gate_kind) = classify_way_gate(wp.flags, &wp.properties) else {
            continue;
        };
        let gate_id = next_gate_id;
        next_gate_id = next_gate_id.saturating_add(1).max(1);

        let search_r = wp.radius.clamp(24.0, 128.0);
        let mut tagged_polys = Vec::new();
        for (tile_idx, tile) in mesh.tiles.iter_mut().enumerate() {
            let Ok(tile_u16) = u16::try_from(tile_idx) else {
                break;
            };
            for (poly_idx, poly) in tile.polys.iter_mut().enumerate() {
                let dist_sq =
                    etgold_bsp::navmesh::aabb_distance_squared(wp.position, poly.mins, poly.maxs);
                if dist_sq > search_r * search_r {
                    continue;
                }
                if matches!(gate_kind, WayGateKind::TeamDoor { .. })
                    || (wp.flags & way_flags::DOOR) != 0
                {
                    poly.area_flags |= NAV_AREA_DOORWAY;
                }
                if poly.dynamic_gate_id().is_none() {
                    poly.area_flags = nav_area_with_gate_id(poly.area_flags, gate_id);
                } else {
                    poly.area_flags |= NAV_AREA_DYNAMIC_GATE;
                }
                if let Ok(poly_u16) = u16::try_from(poly_idx) {
                    tagged_polys.push(NavPolyRef::new(tile_u16, poly_u16));
                }
            }
        }

        let gate_name = if !wp.name.is_empty() {
            wp.name.clone()
        } else if let Some(pt) = wp.properties.get("paththrough") {
            pt.clone()
        } else {
            format!("way_gate_{}", wp.uid)
        };
        let idx = report.dynamic_gates.len();
        report.dynamic_gates.push(WayDynamicGate {
            gate_id,
            waypoint_uid: wp.uid,
            name: gate_name,
            pos: wp.position.clamp(-bound, bound),
            kind: gate_kind,
            polys: tagged_polys,
            offmesh_links: Vec::new(),
        });
        wp_gate_index.insert(wp_idx, idx);
    }

    // Pass 2: Project special traversal connections onto `mesh.offmesh_links`.
    for (src_idx, src) in way.waypoints.iter().enumerate() {
        for conn in &src.connections {
            if mesh.offmesh_links.len() >= MAX_NAV_OFFMESH_LINKS {
                return report;
            }
            let dst_idx = conn.target_index as usize;
            let Some(dst) = way.waypoints.get(dst_idx) else {
                continue;
            };
            if dst_idx == src_idx {
                continue;
            }

            let combined = src.flags | dst.flags | u64::from(conn.flags);
            let has_pt_prop = src.properties.contains_key("paththrough")
                || dst.properties.contains_key("paththrough");
            let Some((primary_flag, is_one_way_kind)) =
                classify_offmesh_edge(combined, has_pt_prop)
            else {
                continue;
            };

            let reverse_exists = dst
                .connections
                .iter()
                .any(|c| c.target_index as usize == src_idx);
            let bidirectional = !is_one_way_kind && reverse_exists;
            if bidirectional {
                let pair = if src_idx < dst_idx {
                    (src_idx, dst_idx)
                } else {
                    (dst_idx, src_idx)
                };
                if !visited_bidir.insert(pair) {
                    continue;
                }
            }

            let mut area_flags = primary_flag;
            if (combined & way_flags::CROUCH) != 0 {
                area_flags |= NAV_AREA_CROUCH;
            }
            if (combined & way_flags::PRONE) != 0 {
                area_flags |= NAV_AREA_PRONE;
            }
            if (combined & way_flags::WATER) != 0 {
                area_flags |= NAV_AREA_WATER;
            }

            let attached_gate_idx = wp_gate_index
                .get(&src_idx)
                .or_else(|| wp_gate_index.get(&dst_idx))
                .copied();
            if let Some(g_idx) = attached_gate_idx {
                let gid = report.dynamic_gates[g_idx].gate_id;
                area_flags = nav_area_with_gate_id(area_flags, gid);
            }

            let start_pos = src.position.clamp(-bound, bound);
            let end_pos = dst.position.clamp(-bound, bound);
            if start_pos.distance(end_pos) < 4.0 {
                continue;
            }

            let (start, start_poly) = match mesh.find_nearest_poly(start_pos, config.snap_radius) {
                Some((r, pt, _)) => (pt, Some(r)),
                None => (start_pos, None),
            };
            let (end, end_poly) = match mesh.find_nearest_poly(end_pos, config.snap_radius) {
                Some((r, pt, _)) => (pt, Some(r)),
                None => (end_pos, None),
            };

            let duplicate = mesh.offmesh_links.iter().any(|existing| {
                (existing.area_flags & primary_flag) != 0
                    && ((existing.start.distance(start) < config.dedup_radius
                        && existing.end.distance(end) < config.dedup_radius)
                        || (existing.bidirectional
                            && existing.start.distance(end) < config.dedup_radius
                            && existing.end.distance(start) < config.dedup_radius))
            });
            if duplicate {
                continue;
            }

            let link_idx = mesh.offmesh_links.len();
            let radius = src.radius.min(dst.radius).clamp(16.0, 96.0);
            mesh.offmesh_links.push(NavOffMeshLink {
                start: start.clamp(-bound, bound),
                end: end.clamp(-bound, bound),
                radius,
                area_flags,
                bidirectional,
                start_poly,
                end_poly,
            });
            if let Some(g_idx) = attached_gate_idx {
                report.dynamic_gates[g_idx].offmesh_links.push(link_idx);
            }
            report.added_offmesh_links += 1;
            if primary_flag == NAV_AREA_LADDER {
                report.added_ladders += 1;
            } else if primary_flag == NAV_AREA_TELEPORT {
                report.added_teleports += 1;
            } else if primary_flag == NAV_AREA_JUMP_PAD
                || primary_flag == NAV_AREA_STAIR
                || primary_flag == NAV_AREA_DROP
            {
                report.added_jumps += 1;
            } else if (combined & way_flags::PATHTHROUGH) != 0 || has_pt_prop {
                report.added_paththroughs += 1;
            } else {
                report.added_doorways += 1;
            }
        }
    }

    report
}

fn classify_way_gate(flags: u64, properties: &BTreeMap<String, String>) -> Option<WayGateKind> {
    if (flags & (way_flags::TEAM1 | way_flags::TEAM2)) != 0 {
        let team1 = (flags & way_flags::TEAM1) != 0;
        let team2 = (flags & way_flags::TEAM2) != 0;
        if team1 ^ team2 {
            return Some(WayGateKind::TeamDoor {
                owner_team: if team1 { 1 } else { 2 },
                allow_infiltrator: (flags & way_flags::INFILTRATOR) != 0,
            });
        }
    }
    if (flags & way_flags::BLOCKABLE) != 0 {
        return Some(WayGateKind::Blockable {
            initially_open: (flags & way_flags::CLOSED) == 0,
        });
    }
    if (flags & way_flags::CLOSED) != 0 {
        return Some(WayGateKind::Closed);
    }
    if (flags & way_flags::PATHTHROUGH) != 0 || properties.contains_key("paththrough") {
        return Some(WayGateKind::Paththrough);
    }
    None
}

/// Classify a `.way` connection as a special off-mesh traversal link (`(primary_area_flag,
/// forced_one_way)`), returning `None` for ordinary ground walking connections.
fn classify_offmesh_edge(combined: u64, has_pt_prop: bool) -> Option<(u32, bool)> {
    if (combined & way_flags::TELEPORT) != 0 {
        return Some((NAV_AREA_TELEPORT, true));
    }
    if (combined & way_flags::CLIMB) != 0 {
        return Some((NAV_AREA_LADDER, false));
    }
    if (combined & (way_flags::JUMP | way_flags::DOUBLEJUMP)) != 0 {
        return Some((NAV_AREA_JUMP_PAD, true));
    }
    if (combined & way_flags::JUMP_LOW) != 0 {
        return Some((NAV_AREA_DROP, true));
    }
    if (combined & way_flags::PATHTHROUGH) != 0 || has_pt_prop {
        return Some((NAV_AREA_DOORWAY | NAV_AREA_DYNAMIC_GATE, false));
    }
    if (combined & (way_flags::DOOR | way_flags::BLOCKABLE | way_flags::TEAM1 | way_flags::TEAM2))
        != 0
    {
        return Some((NAV_AREA_DOORWAY, false));
    }
    None
}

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

impl WayPathFilter {
    fn allows_flags(&self, flags: u64, uid: u32) -> bool {
        if self.blocked_uids.contains(&uid) {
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
    index: usize,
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

/// Optional bounded A* pathfinder operating directly over an Omni-Bot [`WayGraph`] for niche
/// custom maps (trick-jump courses, complex multi-lift maps) where `.way` links govern traversal.
#[must_use]
pub fn find_way_path(
    way: &WayGraph,
    start: Vec3,
    goal: Vec3,
    filter: &WayPathFilter,
) -> Option<WayPath> {
    if way.waypoints.is_empty() || !start.is_finite() || !goal.is_finite() {
        return None;
    }
    let start_idx = find_nearest_passable_waypoint(way, start, filter)?;
    let goal_idx = find_nearest_passable_waypoint(way, goal, filter)?;
    let goal_pos = way.waypoints[goal_idx].position;

    let n = way.waypoints.len();
    let mut g_score = vec![f32::INFINITY; n];
    let mut parent: Vec<Option<(usize, u64)>> = vec![None; n];
    let mut closed = vec![false; n];
    let mut open = BinaryHeap::new();

    g_score[start_idx] = 0.0;
    open.push(WayOpenEntry {
        index: start_idx,
        f_score: way.waypoints[start_idx].position.distance(goal_pos) * 0.5,
        g_score: 0.0,
    });

    let max_exp = filter.max_expansions.max(1);
    let mut expansions = 0usize;
    let mut best_idx = start_idx;
    let mut best_goal_dist = way.waypoints[start_idx].position.distance(goal_pos);
    let mut reached_goal = start_idx == goal_idx;

    while let Some(cur) = open.pop() {
        if cur.index == goal_idx {
            reached_goal = true;
            best_idx = cur.index;
            break;
        }
        if closed[cur.index] {
            continue;
        }
        closed[cur.index] = true;
        expansions += 1;

        let cur_wp = &way.waypoints[cur.index];
        let d_goal = cur_wp.position.distance(goal_pos);
        if d_goal < best_goal_dist {
            best_goal_dist = d_goal;
            best_idx = cur.index;
        }
        if expansions >= max_exp {
            break;
        }

        for conn in &cur_wp.connections {
            let nb_idx = conn.target_index as usize;
            if nb_idx >= n || closed[nb_idx] {
                continue;
            }
            let nb = &way.waypoints[nb_idx];
            let edge_flags = u64::from(conn.flags);
            if !filter.allows_flags(nb.flags | edge_flags, nb.uid) {
                continue;
            }
            let dist = cur_wp.position.distance(nb.position).max(1.0);
            let step_cost = dist * way_edge_cost_multiplier(nb.flags | edge_flags);
            let cand_g = g_score[cur.index] + step_cost;
            if cand_g < g_score[nb_idx] {
                g_score[nb_idx] = cand_g;
                parent[nb_idx] = Some((cur.index, edge_flags));
                let h = nb.position.distance(goal_pos) * 0.5;
                open.push(WayOpenEntry {
                    index: nb_idx,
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
        let (prev, edge_flags) = match parent[cursor] {
            Some((p, ef)) => (Some(p), ef),
            None => (None, 0),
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

    Some(WayPath {
        nodes: rev_nodes,
        total_cost: g_score[end_idx],
        partial: !reached_goal,
        expansions,
    })
}

fn find_nearest_passable_waypoint(
    way: &WayGraph,
    pos: Vec3,
    filter: &WayPathFilter,
) -> Option<usize> {
    let max_d = filter.max_snap_distance;
    if !max_d.is_finite() || max_d < 0.0 {
        return None;
    }
    let mut best: Option<usize> = None;
    let mut best_sq = max_d * max_d;
    for (idx, wp) in way.waypoints.iter().enumerate() {
        if !filter.allows_flags(wp.flags, wp.uid) {
            continue;
        }
        let d_sq = pos.distance_squared(wp.position);
        if d_sq <= best_sq && (best.is_none() || d_sq < best_sq) {
            best_sq = d_sq;
            best = Some(idx);
        }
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

#[cfg(test)]
mod tests {
    use etgold_bsp::navmesh::{ENAV_FORMAT_VERSION, NAV_AREA_WALKABLE, NavPoly, NavTile};

    use super::*;

    fn sample_way_graph(version: u8) -> WayGraph {
        let mut props_lift = BTreeMap::new();
        props_lift.insert("paththrough".to_owned(), "Navigation_PT:lift".to_owned());

        WayGraph {
            version,
            comments: "Omni-Bot 0.85 test".to_owned(),
            waypoints: vec![
                WayWaypoint {
                    uid: 100,
                    position: Vec3::new(64.0, 64.0, 0.0),
                    radius: 35.0,
                    facing: Vec3::X,
                    flags: way_flags::SPRINT,
                    name: "spawn_yard".to_owned(),
                    properties: BTreeMap::new(),
                    connections: vec![
                        WayConnection {
                            target_index: 1,
                            flags: way_flags::JUMP as u32,
                        },
                        WayConnection {
                            target_index: 2,
                            flags: way_flags::CLIMB as u32,
                        },
                        WayConnection {
                            target_index: 3,
                            flags: 0,
                        },
                    ],
                },
                WayWaypoint {
                    uid: 101,
                    position: Vec3::new(192.0, 64.0, 48.0),
                    radius: 32.0,
                    facing: Vec3::Y,
                    flags: way_flags::DOUBLEJUMP | way_flags::CROUCH,
                    name: "trick_ledge".to_owned(),
                    properties: BTreeMap::new(),
                    connections: vec![WayConnection {
                        target_index: 4,
                        flags: way_flags::TELEPORT as u32,
                    }],
                },
                WayWaypoint {
                    uid: 102,
                    position: Vec3::new(64.0, 192.0, 128.0),
                    radius: 35.0,
                    facing: Vec3::NEG_Y,
                    flags: way_flags::CLIMB,
                    name: "ladder_top".to_owned(),
                    properties: BTreeMap::new(),
                    connections: vec![WayConnection {
                        target_index: 0,
                        flags: way_flags::CLIMB as u32,
                    }],
                },
                WayWaypoint {
                    uid: 103,
                    position: Vec3::new(192.0, 192.0, 0.0),
                    radius: 40.0,
                    facing: Vec3::X,
                    flags: way_flags::TEAM1 | way_flags::INFILTRATOR | way_flags::DOOR,
                    name: "axis_side_door".to_owned(),
                    properties: BTreeMap::new(),
                    connections: vec![
                        WayConnection {
                            target_index: 0,
                            flags: 0,
                        },
                        WayConnection {
                            target_index: 4,
                            flags: 0,
                        },
                    ],
                },
                WayWaypoint {
                    uid: 104,
                    position: Vec3::new(320.0, 192.0, 0.0),
                    radius: 40.0,
                    facing: Vec3::X,
                    flags: way_flags::BLOCKABLE | way_flags::CLOSED | way_flags::PATHTHROUGH,
                    name: "bridge_lift".to_owned(),
                    properties: props_lift,
                    connections: vec![WayConnection {
                        target_index: 3,
                        flags: 0,
                    }],
                },
            ],
        }
    }

    fn flat_navmesh_for_way_tests() -> EgwNavMesh {
        let tile = NavTile {
            tx: 0,
            ty: 0,
            mins: Vec3::new(0.0, 0.0, 0.0),
            maxs: Vec3::new(512.0, 512.0, 128.0),
            verts: vec![
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(512.0, 0.0, 0.0),
                Vec3::new(512.0, 512.0, 0.0),
                Vec3::new(0.0, 512.0, 0.0),
            ],
            polys: vec![NavPoly {
                verts: vec![0, 1, 2, 3],
                mins: Vec3::new(0.0, 0.0, 0.0),
                maxs: Vec3::new(512.0, 512.0, 0.0),
                center: Vec3::new(256.0, 256.0, 0.0),
                normal: Vec3::Z,
                area_flags: NAV_AREA_WALKABLE,
                clearance_radius: 128.0,
                first_link: 0,
                link_count: 0,
            }],
            links: Vec::new(),
        };
        EgwNavMesh {
            version: ENAV_FORMAT_VERSION,
            origin_xy: [0.0, 0.0],
            tile_size: 512.0,
            grid_dims: [1, 1],
            agent_radius: 18.0,
            agent_height: 72.0,
            agent_crouch_height: 48.0,
            max_step_height: 18.0,
            world_mins: Vec3::new(0.0, 0.0, 0.0),
            world_maxs: Vec3::new(512.0, 512.0, 128.0),
            tiles: vec![tile],
            offmesh_links: Vec::new(),
        }
    }

    #[test]
    fn encodes_and_decodes_omnibot_way_v7_v8_and_v9_and_remaps_custom_v9_dict() {
        for ver in [7_u8, 8, 9] {
            let graph = sample_way_graph(ver);
            let encoded = graph.encode().expect("encode way");
            let decoded = WayGraph::decode(&encoded).expect("decode way");
            assert_eq!(decoded, graph, "version {ver} round-trip mismatch");
        }

        // Custom V9 dictionary with shifted bit positions must remap into canonical `way_flags`.
        let mut custom = Vec::new();
        custom.push(9_u8);
        custom.extend_from_slice(&1_u32.to_le_bytes());
        custom.extend_from_slice(&[0u8; 32]);
        // 2 dictionary entries using arbitrary bits 1<<40 and 1<<41.
        custom.extend_from_slice(&2_u16.to_le_bytes());
        custom.extend_from_slice(&(1u64 << 40).to_le_bytes());
        push_len8_str(&mut custom, "climb").expect("str");
        custom.extend_from_slice(&(1u64 << 41).to_le_bytes());
        push_len8_str(&mut custom, "infiltrator").expect("str");
        // Single waypoint carrying both shifted bits.
        push_vec3(&mut custom, Vec3::new(10.0, 20.0, 30.0));
        custom.extend_from_slice(&((1u64 << 40) | (1u64 << 41)).to_le_bytes());
        custom.push(0); // 0 props
        custom.extend_from_slice(&35.0_f32.to_le_bytes());
        push_vec3(&mut custom, Vec3::X);
        custom.extend_from_slice(&7_u32.to_le_bytes());
        push_len8_str(&mut custom, "custom_wp").expect("str");
        custom.push(0); // 0 connections

        let parsed = WayGraph::decode(&custom).expect("decode custom V9 dict");
        assert_eq!(parsed.waypoints.len(), 1);
        assert_eq!(
            parsed.waypoints[0].flags,
            way_flags::CLIMB | way_flags::INFILTRATOR
        );
    }

    #[test]
    fn rejects_truncated_corrupt_oversized_and_fuzzed_way_files_without_panicking() {
        let valid = sample_way_graph(9).encode().expect("encode V9");

        for cut in [0, 1, 10, 36, 37, 50, valid.len() - 1] {
            let err = WayGraph::decode(&valid[..cut]).expect_err("truncated must fail");
            assert!(
                matches!(err, WayError::Truncated { .. }),
                "cut {cut}: got {err:?}"
            );
        }

        // Unsupported version.
        let mut bad_ver = valid.clone();
        bad_ver[0] = 42;
        assert!(matches!(
            WayGraph::decode(&bad_ver),
            Err(WayError::UnsupportedVersion { found: 42 })
        ));

        // Oversized waypoint count in tiny buffer (OOM protection).
        let mut oom = valid[..WAY_HEADER_BYTES].to_vec();
        oom[0] = 7;
        oom[1..5].copy_from_slice(&(MAX_WAYPOINTS as u32 + 1).to_le_bytes());
        assert!(matches!(
            WayGraph::decode(&oom),
            Err(WayError::LimitExceeded(_))
        ));

        // Claiming MAX_WAYPOINTS in short payload must fail Truncated before allocating.
        let mut short_max = valid[..WAY_HEADER_BYTES].to_vec();
        short_max[0] = 7;
        short_max[1..5].copy_from_slice(&(MAX_WAYPOINTS as u32).to_le_bytes());
        assert!(matches!(
            WayGraph::decode(&short_max),
            Err(WayError::Truncated { .. })
        ));

        // Deterministic byte-flip smoke across every offset: must never panic.
        for pos in 0..valid.len() {
            let mut mutated = valid.clone();
            mutated[pos] ^= 0xFF;
            let _ = WayGraph::decode(&mutated);
        }
    }

    #[test]
    fn enriches_enav1_navmesh_with_way_offmesh_links_and_dynamic_gates() {
        let way = sample_way_graph(9);
        let mut mesh = flat_navmesh_for_way_tests();
        let report = enrich_navmesh_with_way(&mut mesh, &way, &WayEnrichConfig::default());

        assert!(mesh.validate().is_ok(), "enriched ENAV1 must stay valid");
        assert!(report.added_jumps >= 1);
        assert!(report.added_ladders >= 1);
        assert!(report.added_teleports >= 1);
        assert!(report.added_doorways >= 1);
        assert!(report.dynamic_gates.len() >= 2);

        let team_gate = report
            .dynamic_gates
            .iter()
            .find(|g| g.name == "axis_side_door")
            .expect("axis team door gate");
        assert_eq!(
            team_gate.kind,
            WayGateKind::TeamDoor {
                owner_team: 1,
                allow_infiltrator: true,
            }
        );
        assert!(!team_gate.polys.is_empty());

        let block_gate = report
            .dynamic_gates
            .iter()
            .find(|g| g.name == "bridge_lift")
            .expect("blockable bridge gate");
        assert_eq!(
            block_gate.kind,
            WayGateKind::Blockable {
                initially_open: false
            }
        );

        // Re-running enrichment must not emit duplicate off-mesh links.
        let before = mesh.offmesh_links.len();
        let second = enrich_navmesh_with_way(&mut mesh, &way, &WayEnrichConfig::default());
        assert_eq!(second.added_offmesh_links, 0);
        assert_eq!(mesh.offmesh_links.len(), before);
    }

    #[test]
    fn waypoint_fallback_astar_respects_team_doors_infiltrators_and_closed_gates() {
        let mut way = sample_way_graph(8);
        // Open waypoint 4 (`bridge_lift`) so Allies/Axis can test team door 3 vs trick jump 1.
        way.waypoints[4].flags &= !way_flags::CLOSED;

        // Axis bot can take direct route through `axis_side_door` (0 -> 3 -> 4).
        let axis_filter = WayPathFilter {
            team_flag: way_flags::TEAM1,
            ..WayPathFilter::default()
        };
        let axis_path = find_way_path(
            &way,
            Vec3::new(64.0, 64.0, 0.0),
            Vec3::new(320.0, 192.0, 0.0),
            &axis_filter,
        )
        .expect("axis way path");
        assert!(!axis_path.partial);
        assert_eq!(axis_path.nodes.last().map(|n| n.uid), Some(104));

        // Undisguised Allies bot cannot enter Axis team door (uid 103); routes via trick jump 101.
        let allies_filter = WayPathFilter {
            team_flag: way_flags::TEAM2,
            is_infiltrator: false,
            ..WayPathFilter::default()
        };
        let allies_path = find_way_path(
            &way,
            Vec3::new(64.0, 64.0, 0.0),
            Vec3::new(320.0, 192.0, 0.0),
            &allies_filter,
        )
        .expect("allies way path");
        assert!(!allies_path.partial);
        assert!(
            allies_path.nodes.iter().all(|n| n.uid != 103),
            "undisguised Allies must avoid Axis-only team door"
        );
        assert!(allies_path.nodes.iter().any(|n| n.uid == 101));

        // Disguised Allies Covert Ops (infiltrator) CAN use the Axis team door if trick jump is blocked.
        let mut covert_filter = WayPathFilter {
            team_flag: way_flags::TEAM2,
            is_infiltrator: true,
            ..WayPathFilter::default()
        };
        covert_filter.blocked_uids.insert(101);
        let covert_path = find_way_path(
            &way,
            Vec3::new(64.0, 64.0, 0.0),
            Vec3::new(320.0, 192.0, 0.0),
            &covert_filter,
        )
        .expect("infiltrator way path");
        assert!(!covert_path.partial);
        assert!(covert_path.nodes.iter().any(|n| n.uid == 103));
    }
}
