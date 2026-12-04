//! Pure-Rust Territory / Frontline / Conquest large-scale objective mode engine (issue #53 /
//! plan §7).
//!
//! This module is 100% Bevy-free and operates strictly in native id Tech 3 **right-handed Z-up
//! `f32`** Quake units (`glam::Vec3`).
//!
//! Provides:
//! - Unified territory graph supporting all three Native presets:
//!   - [`TerritoryMode::Territory`] (`GT_WOLF_TERRITORY = 7`): arbitrary adjacency lattice from
//!     team HQs with HQ supply-line BFS cut-off enforcement.
//!   - [`TerritoryMode::Frontline`] (`GT_WOLF_FRONTLINE = 8`): linear sector chain where only the
//!     active front sector(s) can be captured, pushing the front line forward or backward.
//!   - [`TerritoryMode::Conquest`] (`GT_WOLF_CONQUEST = 9`): free-form capture of any non-HQ
//!     region with majority ticket bleed.
//! - Multi-point regions (`1..N` capture points per region; majority or all-points flip rule).
//! - Living, non-idle attacker-minus-defender capture scaling (capped; equal counts stall).
//! - HQ supply-line BFS cut-off rule: disconnected regions disable spawning and resupply (ammo /
//!   health stations) until reconnected.
//! - Region-owned spawns, engineer-constructible forward spawns, squad rally points with cooldown
//!   and enemy-proximity blocking, and expanded Native fireteams (up to 128 players).
//! - Compact deterministic Protocol 84 / `EtGoldNative` reserved configstring encoder (`943..960`)
//!   carrying region ownership, capture progress, supply cut-off bits, adjacency links, and
//!   time-based capture-point interpolation rates.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use etgold_bsp::{EgwManifest, EgwTerritoryRegion, MAX_EGW_TERRITORIES};
use etgold_net::{CS_PLAYERS_EXT, MAX_CONFIGSTRINGS, MAX_STRING_CHARS, NATIVE_MAX_CLIENTS};
use etgold_physics::{CollisionWorld, MASK_SOLID};
use glam::Vec3;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::CLASSIC_MAX_GAMETYPE;
use crate::interest::EntityTeam;
use crate::world::tokenize_entity_string;

/// Native gametype ID for **Territory** (adjacency lattice from team HQs).
pub const GT_WOLF_TERRITORY: i32 = 7;
/// Native gametype ID for **Frontline** (linear sector chain with active front).
pub const GT_WOLF_FRONTLINE: i32 = 8;
/// Native gametype ID for **Conquest** (free-form non-HQ capture with ticket bleed).
pub const GT_WOLF_CONQUEST: i32 = 9;

const _: () = assert!(
    GT_WOLF_TERRITORY > CLASSIC_MAX_GAMETYPE
        && GT_WOLF_FRONTLINE > CLASSIC_MAX_GAMETYPE
        && GT_WOLF_CONQUEST > CLASSIC_MAX_GAMETYPE,
    "Native territory gametypes must be strictly above CLASSIC_MAX_GAMETYPE"
);

/// Wire schema version carried in [`CS_TERRITORY_META`].
pub const TERRITORY_WIRE_VERSION: u8 = 1;

/// Default minimum interval (ms) between smooth capture-progress / ticket-bleed configstring
/// flushes (~4 Hz) when no discrete territory event occurred (#132).
pub const DEFAULT_TERRITORY_SMOOTH_CONFIGSTRING_INTERVAL_MS: i32 = 250;

/// Reserved configstring slot (`943`) for mode metadata, tickets, scores, active front, and winner.
pub const CS_TERRITORY_META: u16 = 943;
/// First reserved configstring slot (`944..954`) for chunked region state records.
pub const CS_TERRITORY_REGIONS_BASE: u16 = 944;
/// Number of configstring slots reserved for region state records (`944..954`).
pub const MAX_TERRITORY_REGION_SLOTS: usize = 10;
/// First reserved configstring slot (`954..958`) for chunked adjacency link index pairs.
pub const CS_TERRITORY_LINKS_BASE: u16 = 954;
/// Number of configstring slots reserved for adjacency links (`954..958`).
pub const MAX_TERRITORY_LINK_SLOTS: usize = 4;
/// First reserved configstring slot (`958..960`) for time-based capture-point telemetry.
pub const CS_TERRITORY_CAPPOINTS_BASE: u16 = 958;
/// Number of configstring slots reserved for capture-point telemetry (`958..960`).
pub const MAX_TERRITORY_CAPPOINT_SLOTS: usize = 2;

/// Maximum byte budget per emitted territory configstring (safely below `MAX_STRING_CHARS = 1024`).
pub const MAX_TERRITORY_CONFIGSTRING_BYTES: usize = 960;

const _: () = assert!(
    MAX_TERRITORY_CONFIGSTRING_BYTES < MAX_STRING_CHARS,
    "territory configstring budget must stay strictly under MAX_STRING_CHARS"
);
const _: () = assert!(
    (CS_TERRITORY_REGIONS_BASE as usize) + MAX_TERRITORY_REGION_SLOTS
        == CS_TERRITORY_LINKS_BASE as usize
        && (CS_TERRITORY_LINKS_BASE as usize) + MAX_TERRITORY_LINK_SLOTS
            == CS_TERRITORY_CAPPOINTS_BASE as usize
        && (CS_TERRITORY_CAPPOINTS_BASE as usize) + MAX_TERRITORY_CAPPOINT_SLOTS
            <= CS_PLAYERS_EXT as usize
        && (CS_PLAYERS_EXT as usize) < MAX_CONFIGSTRINGS,
    "territory configstrings must fit cleanly in reserved slots 943..CS_PLAYERS_EXT"
);

/// Wire flag bit: region is the Axis HQ.
pub const REGION_FLAG_HQ_AXIS: u8 = 1 << 0;
/// Wire flag bit: region is the Allies HQ.
pub const REGION_FLAG_HQ_ALLIES: u8 = 1 << 1;
/// Wire flag bit: region is disconnected from its owning team's HQ (spawning/resupply disabled).
pub const REGION_FLAG_CUT_OFF: u8 = 1 << 2;
/// Wire flag bit: region has an active fight or non-idle capture contest.
pub const REGION_FLAG_CONTESTED: u8 = 1 << 3;
/// Wire flag bit: region has an active constructed engineer forward spawn.
pub const REGION_FLAG_FORWARD_SPAWN: u8 = 1 << 4;
/// Wire flag bit: region has an active unblocked squad rally point.
pub const REGION_FLAG_RALLY_POINT: u8 = 1 << 5;
/// Wire flag bit: Axis is currently permitted to attack/capture this region.
pub const REGION_FLAG_ATTACKABLE_AXIS: u8 = 1 << 6;
/// Wire flag bit: Allies is currently permitted to attack/capture this region.
pub const REGION_FLAG_ATTACKABLE_ALLIES: u8 = 1 << 7;
/// Extended region wire flag (optional 16th region-record field, appended after the 15 legacy
/// fields so older decoders ignore it): the region is disabled for this round because the
/// server population is below its `min_players` (small-population layout).
pub const REGION_EXT_FLAG_INACTIVE: u8 = 1 << 0;

/// Maximum expanded fireteams per team in Native 128-player mode (`16` Axis + `16` Allies = `32`).
pub const MAX_NATIVE_FIRETEAMS_PER_TEAM: usize = 16;
/// Maximum players per expanded fireteam (`16 * 8 = 128`, covering full 64v64 teams with headroom).
pub const MAX_NATIVE_FIRETEAM_SIZE: usize = 8;

/// Phonetic callsigns for up to 16 expanded Allied fireteams.
pub const NATIVE_FIRETEAM_NAMES_ALLIES: [&str; MAX_NATIVE_FIRETEAMS_PER_TEAM] = [
    "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel", "India", "Juliet",
    "Kilo", "Lima", "Mike", "November", "Oscar", "Papa",
];

/// Phonetic callsigns for up to 16 expanded Axis fireteams.
pub const NATIVE_FIRETEAM_NAMES_AXIS: [&str; MAX_NATIVE_FIRETEAMS_PER_TEAM] = [
    "Anton", "Bruno", "Casar", "Dora", "Emil", "Fritz", "Gustav", "Heinrich", "Ida", "Julius",
    "Kaufmann", "Ludwig", "Martha", "Nordpol", "Otto", "Paula",
];

/// Default capture-point spherical radius (Quake units) when no brush AABB is present.
pub const DEFAULT_CAPTURE_POINT_RADIUS: f32 = 256.0;
/// Default vertical half-height tolerance (Quake units) for spherical capture-point radius checks.
pub const DEFAULT_CAPTURE_POINT_HEIGHT: f32 = 160.0;

/// Errors returned while constructing or mutating a [`TerritoryEngine`].
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TerritoryError {
    /// Map has no territory regions or exceeds [`MAX_EGW_TERRITORIES`].
    #[error("invalid territory region count: {0}")]
    InvalidRegionCount(String),
    /// Duplicate or empty region identifier.
    #[error("invalid territory region id: {0}")]
    InvalidRegionId(String),
    /// Adjacency link references an unknown region or forms a self-loop.
    #[error("invalid territory link: {0}")]
    InvalidLink(String),
    /// Missing required Axis or Allies HQ region.
    #[error("missing team HQ: {0}")]
    MissingHq(String),
    /// Invalid team argument for an operation requiring `Axis` or `Allies`.
    #[error("operation requires an active team (Axis or Allies)")]
    InvalidTeam,
    /// Invalid region index.
    #[error("unknown region index {0}")]
    UnknownRegion(usize),
    /// Invalid client slot (`0..NATIVE_MAX_CLIENTS`).
    #[error("invalid client slot {0}")]
    InvalidClient(i32),
    /// Gameplay rule rejected a constructible forward spawn or rally point action.
    #[error("{0}")]
    RuleViolation(String),
}

/// Active territory game-mode preset (plan §7.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum TerritoryMode {
    /// Arbitrary adjacency lattice rooted at each team's HQ with supply cut-off enforcement.
    #[default]
    Territory = 0,
    /// Linear chain of sectors where only the active front sector(s) can be captured.
    Frontline = 1,
    /// Fully connected free-form capture of non-HQ regions with majority ticket bleed.
    Conquest = 2,
}

impl TerritoryMode {
    /// Decode a Native `g_gametype` integer (`7..=9`) into a [`TerritoryMode`].
    #[must_use]
    pub const fn from_gametype(gametype: i32) -> Option<Self> {
        match gametype {
            GT_WOLF_TERRITORY => Some(Self::Territory),
            GT_WOLF_FRONTLINE => Some(Self::Frontline),
            GT_WOLF_CONQUEST => Some(Self::Conquest),
            _ => None,
        }
    }

    /// Return the corresponding Native `g_gametype` integer (`7..=9`).
    #[must_use]
    pub const fn gametype_id(self) -> i32 {
        match self {
            Self::Territory => GT_WOLF_TERRITORY,
            Self::Frontline => GT_WOLF_FRONTLINE,
            Self::Conquest => GT_WOLF_CONQUEST,
        }
    }

    /// Compact numeric wire ID (`0`, `1`, `2`).
    #[must_use]
    pub const fn wire_id(self) -> u8 {
        self as u8
    }

    /// Decode a compact wire ID (`0`, `1`, `2`).
    #[must_use]
    pub const fn from_wire_id(id: u8) -> Option<Self> {
        match id {
            0 => Some(Self::Territory),
            1 => Some(Self::Frontline),
            2 => Some(Self::Conquest),
            _ => None,
        }
    }

    /// Human-readable mode title for HUD and server status output.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Territory => "Territory",
            Self::Frontline => "Frontline",
            Self::Conquest => "Conquest",
        }
    }
}

/// Rule determining when a multi-point region changes ownership.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RegionCaptureRule {
    /// Owning strictly more than half of the region's capture points (`owned * 2 > total`) flips
    /// the region (plan §7.2 default).
    #[default]
    Majority,
    /// A team must own every capture point in the region before the region flips.
    AllPoints,
}

/// Tunable match rules for [`TerritoryEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TerritoryConfig {
    /// Base capture/decap speed in percent per second for a 1-player net advantage.
    pub base_capture_rate_pct_per_sec: f32,
    /// Additional percent per second per extra player in the net attacker-minus-defender count.
    pub extra_player_rate_pct_per_sec: f32,
    /// Hard ceiling on net player advantage counted toward capture scaling.
    pub max_capture_advantage: u16,
    /// Hard ceiling on capture/decap speed in percent per second.
    pub max_capture_rate_pct_per_sec: f32,
    /// Passive recovery rate (percent per second) toward the owning team when a partially
    /// decapped point has no players inside (`0.0` pauses progress).
    pub idle_recovery_rate_pct_per_sec: f32,
    /// Maximum milliseconds since a player's last input before they are considered idle (AFK) and
    /// excluded from capture/defense counts.
    pub idle_timeout_ms: i32,
    /// Multi-point ownership flip rule (`Majority` or `AllPoints`).
    pub multi_point_rule: RegionCaptureRule,
    /// Whether capturing the enemy HQ region is permitted in `Territory` / `Frontline` modes
    /// (always `false` in `Conquest`, where HQs are uncapturable safe bases).
    pub allow_hq_capture: bool,
    /// Fraction (`0.0..=1.0`) of non-HQ regions a team must hold continuously for
    /// [`Self::dominance_hold_duration_ms`] to win by territorial dominance (`0.0` disables).
    pub dominance_hold_fraction: f32,
    /// Continuous hold duration (ms) required to win via [`Self::dominance_hold_fraction`].
    pub dominance_hold_duration_ms: i32,
    /// Starting tickets per team in [`TerritoryMode::Conquest`].
    pub conquest_initial_tickets: u32,
    /// Conquest ticket bleed per second for each net non-HQ region advantage.
    pub conquest_bleed_per_region_per_sec: f32,
    /// Conquest ticket penalty per player death (`0` disables death bleed).
    pub conquest_ticket_loss_per_death: u32,
    /// Match time limit in milliseconds (`0` disables time limit).
    pub time_limit_ms: i32,
    /// Maximum constructed forward spawns allowed simultaneously per region.
    pub max_forward_spawns_per_region: usize,
    /// Maximum hit points of a constructed engineer forward spawn.
    pub forward_spawn_max_health: i32,
    /// Cooldown (ms) between squad rally point placements per fireteam.
    pub rally_cooldown_ms: i32,
    /// Lifetime (ms) of a placed squad rally point before it expires.
    pub rally_lifetime_ms: i32,
    /// Maximum number of player spawns supported by a single squad rally point.
    pub rally_max_spawns: u16,
    /// Distance (Quake units) within which a living enemy blocks spawning at a squad rally point.
    pub rally_enemy_block_radius: f32,
    /// Distance (Quake units) within which a living enemy immediately overruns/destroys a rally.
    pub rally_overrun_radius: f32,
    /// Maximum hit points of a squad rally point.
    pub rally_max_health: i32,
}

impl Default for TerritoryConfig {
    fn default() -> Self {
        Self {
            base_capture_rate_pct_per_sec: 10.0,
            extra_player_rate_pct_per_sec: 4.0,
            max_capture_advantage: 6,
            max_capture_rate_pct_per_sec: 30.0,
            idle_recovery_rate_pct_per_sec: 2.0,
            idle_timeout_ms: 15_000,
            multi_point_rule: RegionCaptureRule::Majority,
            allow_hq_capture: true,
            dominance_hold_fraction: 0.75,
            dominance_hold_duration_ms: 60_000,
            conquest_initial_tickets: 500,
            conquest_bleed_per_region_per_sec: 1.5,
            conquest_ticket_loss_per_death: 1,
            time_limit_ms: 20 * 60 * 1000,
            max_forward_spawns_per_region: 1,
            forward_spawn_max_health: 250,
            rally_cooldown_ms: 60_000,
            rally_lifetime_ms: 120_000,
            rally_max_spawns: 12,
            rally_enemy_block_radius: 512.0,
            rally_overrun_radius: 128.0,
            rally_max_health: 100,
        }
    }
}

/// Static definition of a capture point belonging to a territory region.
#[derive(Debug, Clone, PartialEq)]
pub struct CapturePointDef {
    /// Short display label (`"A"`, `"B"`, `"C"`).
    pub name: String,
    /// World-space Z-up center origin.
    pub origin: Vec3,
    /// Optional explicit brush AABB minimum (`None` falls back to [`Self::capture_radius`]).
    pub mins: Option<Vec3>,
    /// Optional explicit brush AABB maximum (`None` falls back to [`Self::capture_radius`]).
    pub maxs: Option<Vec3>,
    /// Spherical XY capture radius (Quake units) used when `mins`/`maxs` are absent or for HUD.
    pub capture_radius: f32,
    /// Minimum active player count (`min_players` key) at match start for this point to be
    /// enabled (`0` = always enabled).
    pub min_players: u16,
}

impl CapturePointDef {
    /// Create a spherical capture point at `origin` with `capture_radius`.
    #[must_use]
    pub fn spherical(name: impl Into<String>, origin: Vec3, capture_radius: f32) -> Self {
        Self {
            name: name.into(),
            origin,
            mins: None,
            maxs: None,
            capture_radius: capture_radius.max(32.0),
            min_players: 0,
        }
    }

    /// Set the small-population [`Self::min_players`] threshold.
    #[must_use]
    pub const fn with_min_players(mut self, min_players: u16) -> Self {
        self.min_players = min_players;
        self
    }

    /// Create a brush-volume capture point spanning `[mins, maxs]` in Z-up space.
    #[must_use]
    pub fn volume(name: impl Into<String>, mins: Vec3, maxs: Vec3) -> Self {
        let origin = (mins + maxs) * 0.5;
        let half = (maxs - mins) * 0.5;
        let radius = half.x.abs().max(half.y.abs()).max(32.0);
        Self {
            name: name.into(),
            origin,
            mins: Some(mins),
            maxs: Some(maxs),
            capture_radius: radius,
            min_players: 0,
        }
    }
}

/// Static region-owned spawn point definition.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RegionSpawnPoint {
    /// World-space Z-up spawn origin.
    pub origin: Vec3,
    /// Initial facing yaw in degrees.
    pub yaw_deg: f32,
    /// Optional team restriction (`Neutral` = usable by whichever team owns & supplies the region).
    pub preferred_team: EntityTeam,
}

/// Static blueprint for constructing a region in [`TerritoryEngine::new`].
#[derive(Debug, Clone, PartialEq)]
pub struct TerritoryRegionDef {
    /// Unique short identifier (e.g. `"axis_hq"`, `"bridge"`).
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// World-space Z-up region AABB minimum.
    pub mins: Vec3,
    /// World-space Z-up region AABB maximum.
    pub maxs: Vec3,
    /// Permanent HQ designation (`Some(Axis)` / `Some(Allies)` / `None`).
    pub hq_team: Option<EntityTeam>,
    /// Initial owning team (`Neutral` for contested midfield, or `Axis`/`Allies`).
    pub initial_owner: EntityTeam,
    /// Capture points inside this region (non-empty for capturable regions).
    pub capture_points: Vec<CapturePointDef>,
    /// Permanent region-owned spawn points.
    pub spawns: Vec<RegionSpawnPoint>,
}

/// Live runtime state of a single capture point inside a territory region.
#[derive(Debug, Clone, PartialEq)]
pub struct CapturePointState {
    /// Zero-based index within the parent region.
    pub point_index: usize,
    /// Short label (`"A"`, `"B"`, `"C"`).
    pub name: String,
    /// World-space Z-up center origin.
    pub origin: Vec3,
    /// Optional explicit brush AABB minimum.
    pub mins: Option<Vec3>,
    /// Optional explicit brush AABB maximum.
    pub maxs: Option<Vec3>,
    /// Capture radius in Quake units.
    pub capture_radius: f32,
    /// Current controlling team (`Neutral` when neutralized/unowned).
    pub owner: EntityTeam,
    /// Team currently owning partial progress (`0..100`) when neutral or pushing.
    pub capturing_team: EntityTeam,
    /// Capture progress in `0.0..=100.0`.
    pub progress: f32,
    /// Signed capture progress rate in percent per second at [`Self::last_update_ms`].
    pub rate_pct_per_sec: f32,
    /// Server timestamp (ms) when [`Self::progress`] and [`Self::rate_pct_per_sec`] were computed.
    pub last_update_ms: i32,
    /// `true` when opposing players are contesting the point or enemy capture pressure is active.
    pub contested: bool,
    /// Living, non-idle Axis players inside the point on the latest tick.
    pub axis_present: u16,
    /// Living, non-idle Allies players inside the point on the latest tick.
    pub allies_present: u16,
    /// Small-population threshold copied from [`CapturePointDef::min_players`].
    pub min_players: u16,
    /// `true` when this point was auto-synthesized for a capturable region that omitted explicit
    /// `territory_capture_point` entities (e.g. HQ fallback capture points).
    pub synthesized: bool,
}

impl CapturePointState {
    /// Returns `true` if world-space Z-up position `pos` lies inside this capture point's volume
    /// (brush AABB when present, otherwise horizontal radius + vertical height tolerance).
    #[must_use]
    pub fn contains_point(&self, pos: Vec3) -> bool {
        if !pos.is_finite() {
            return false;
        }
        if let (Some(mins), Some(maxs)) = (self.mins, self.maxs) {
            return pos.x >= mins.x
                && pos.x <= maxs.x
                && pos.y >= mins.y
                && pos.y <= maxs.y
                && pos.z >= mins.z
                && pos.z <= maxs.z;
        }
        let dx = pos.x - self.origin.x;
        let dy = pos.y - self.origin.y;
        let dz = (pos.z - self.origin.z).abs();
        dx * dx + dy * dy <= self.capture_radius * self.capture_radius
            && dz <= DEFAULT_CAPTURE_POINT_HEIGHT
    }

    /// Rounded progress percentage (`0..=100`).
    #[must_use]
    pub fn progress_pct(&self) -> u8 {
        self.progress.round().clamp(0.0, 100.0) as u8
    }
}

/// Live runtime state of a strategic territory region node.
#[derive(Debug, Clone, PartialEq)]
pub struct TerritoryRegionState {
    /// Dense zero-based region index (`0..regions.len()`).
    pub index: usize,
    /// Unique short region identifier.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// World-space Z-up AABB minimum.
    pub mins: Vec3,
    /// World-space Z-up AABB maximum.
    pub maxs: Vec3,
    /// Permanent HQ designation (`Some(Axis)` / `Some(Allies)` / `None`).
    pub hq_team: Option<EntityTeam>,
    /// Current owning team (`Neutral`, `Axis`, or `Allies`).
    pub owner: EntityTeam,
    /// `true` if connected to the owning team's HQ (always `true` for owned regions in Conquest).
    /// Cut-off regions (`owner != Neutral && !supplied`) disable spawning and resupply.
    pub supplied: bool,
    /// `true` when any capture point in this region is actively contested.
    pub contested: bool,
    /// Capture points contained within this region.
    pub capture_points: Vec<CapturePointState>,
    /// Permanent region-owned spawn points.
    pub spawns: Vec<RegionSpawnPoint>,
    /// Sorted neighbor region indices forming the undirected adjacency graph.
    pub neighbors: Vec<usize>,
    /// `false` when the region was disabled at match start because the server population was
    /// below [`Self::min_players`]: it stays neutral, cannot be captured, has no links, and its
    /// spawns are unusable for the rest of the round.
    pub active: bool,
    /// Small-population threshold (`min_players` key on `territory_region`; `0` = always on).
    pub min_players: u16,
    /// `false` while a `command_post` `egw_objective` of this region is not built for the
    /// owner: its forward (`info_player_deathmatch`) spawns are unusable (S2,
    /// [`TerritoryEngine::set_region_spawn_gate`]). Team-specific spawns are never gated.
    pub forward_spawns_open: bool,
}

impl TerritoryRegionState {
    /// World-space Z-up center of this region's bounding volume.
    #[must_use]
    pub fn center(&self) -> Vec3 {
        (self.mins + self.maxs) * 0.5
    }

    /// Half-extents along X and Y in Quake units.
    #[must_use]
    pub fn half_extents_xy(&self) -> [f32; 2] {
        [
            ((self.maxs.x - self.mins.x) * 0.5).abs(),
            ((self.maxs.y - self.mins.y) * 0.5).abs(),
        ]
    }

    /// Returns `true` if world-space Z-up position `pos` lies inside this region's AABB.
    #[must_use]
    pub fn contains_point(&self, pos: Vec3) -> bool {
        pos.is_finite()
            && pos.x >= self.mins.x
            && pos.x <= self.maxs.x
            && pos.y >= self.mins.y
            && pos.y <= self.maxs.y
            && pos.z >= self.mins.z
            && pos.z <= self.maxs.z
    }

    /// Count `(axis_points, allies_points, total_points)` inside this region.
    #[must_use]
    pub fn point_ownership_counts(&self) -> (u8, u8, u8) {
        let mut axis = 0u8;
        let mut allies = 0u8;
        for pt in &self.capture_points {
            match pt.owner {
                EntityTeam::Axis => axis = axis.saturating_add(1),
                EntityTeam::Allies => allies = allies.saturating_add(1),
                EntityTeam::Neutral => {}
            }
        }
        let total = u8::try_from(self.capture_points.len()).unwrap_or(u8::MAX);
        (axis, allies, total)
    }

    /// Aggregate `(capturing_team, progress_pct)` for HUD / wire summary.
    #[must_use]
    pub fn summary_progress(&self) -> (EntityTeam, u8) {
        if self.capture_points.is_empty() {
            let pct = if self.owner == EntityTeam::Neutral {
                0
            } else {
                100
            };
            return (self.owner, pct);
        }
        if self.capture_points.len() == 1 {
            let pt = &self.capture_points[0];
            let team = if pt.owner != EntityTeam::Neutral {
                pt.owner
            } else {
                pt.capturing_team
            };
            return (team, pt.progress_pct());
        }
        let mut axis_sum = 0.0f32;
        let mut allies_sum = 0.0f32;
        for pt in &self.capture_points {
            let active = if pt.owner != EntityTeam::Neutral {
                pt.owner
            } else {
                pt.capturing_team
            };
            match active {
                EntityTeam::Axis => axis_sum += pt.progress,
                EntityTeam::Allies => allies_sum += pt.progress,
                EntityTeam::Neutral => {}
            }
        }
        let n = self.capture_points.len() as f32;
        if axis_sum >= allies_sum && axis_sum > 0.0 {
            (
                EntityTeam::Axis,
                (axis_sum / n).round().clamp(0.0, 100.0) as u8,
            )
        } else if allies_sum > 0.0 {
            (
                EntityTeam::Allies,
                (allies_sum / n).round().clamp(0.0, 100.0) as u8,
            )
        } else {
            (EntityTeam::Neutral, 0)
        }
    }
}

/// Snapshot of a player's spatial & activity state supplied to [`TerritoryEngine::tick`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerPresence {
    /// Client slot number (`0..NATIVE_MAX_CLIENTS`).
    pub client_num: i32,
    /// Player team (`Axis`, `Allies`, or `Neutral` for spectators/unassigned).
    pub team: EntityTeam,
    /// World-space Z-up position.
    pub origin: Vec3,
    /// `true` if living (not dead, limbo, or spectating).
    pub alive: bool,
    /// Server timestamp (ms) of the player's most recent non-idle input.
    pub last_input_ms: i32,
}

impl PlayerPresence {
    /// Returns `true` if this player is eligible to contribute to capture/defense at
    /// `server_time_ms` (living, on Axis or Allies, and not idle beyond `idle_timeout_ms`).
    #[must_use]
    pub fn counts_for_capture(&self, server_time_ms: i32, idle_timeout_ms: i32) -> bool {
        if !self.alive || self.team == EntityTeam::Neutral {
            return false;
        }
        if idle_timeout_ms <= 0 {
            return true;
        }
        let elapsed = i64::from(server_time_ms) - i64::from(self.last_input_ms);
        elapsed <= i64::from(idle_timeout_ms)
    }
}

/// Engineer-constructible command-post-style forward spawn inside a friendly supplied region.
#[derive(Debug, Clone, PartialEq)]
pub struct ForwardSpawnState {
    /// Unique monotonic forward-spawn identifier.
    pub id: u32,
    /// Owning region index.
    pub region_idx: usize,
    /// Owning team (`Axis` or `Allies`).
    pub team: EntityTeam,
    /// World-space Z-up origin.
    pub origin: Vec3,
    /// Facing yaw in degrees.
    pub yaw_deg: f32,
    /// Construction completion in `0.0..=100.0`.
    pub build_progress: f32,
    /// Current structural hit points.
    pub health: i32,
    /// Maximum hit points when fully constructed.
    pub max_health: i32,
    /// `true` once [`Self::build_progress`] reaches `100.0` and health is positive.
    pub constructed: bool,
}

/// Temporary squad-only forward spawn placed by a fireteam leader.
#[derive(Debug, Clone, PartialEq)]
pub struct SquadRallyPoint {
    /// Owning expanded fireteam identifier.
    pub fireteam_id: u16,
    /// Team of the owning fireteam.
    pub team: EntityTeam,
    /// Client slot of the squad leader who deployed the rally point.
    pub leader_client_num: i32,
    /// World-space Z-up position.
    pub origin: Vec3,
    /// Facing yaw in degrees.
    pub yaw_deg: f32,
    /// Optional region containing this rally point.
    pub region_idx: Option<usize>,
    /// Server timestamp (ms) when placed.
    pub placed_at_ms: i32,
    /// Server timestamp (ms) when this rally expires automatically.
    pub expires_at_ms: i32,
    /// Remaining squad respawns available before depletion.
    pub remaining_spawns: u16,
    /// Current hit points.
    pub health: i32,
    /// `true` while an enemy is within `rally_enemy_block_radius`.
    pub enemy_blocked: bool,
}

/// Classification of an available player spawn option.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnOptionKind {
    /// Permanent spawn owned by a friendly supplied region.
    RegionSpawn {
        /// Owning region index.
        region_idx: usize,
    },
    /// Active engineer-constructed forward spawn in a friendly supplied region.
    ForwardSpawn {
        /// Forward spawn ID.
        forward_spawn_id: u32,
        /// Owning region index.
        region_idx: usize,
    },
    /// Active, unblocked squad rally point belonging to the player's fireteam.
    SquadRally {
        /// Owning fireteam ID.
        fireteam_id: u16,
    },
}

/// Concrete spawn location returned by [`TerritoryEngine::available_spawns_for_player`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpawnOption {
    /// Source category of this spawn point.
    pub kind: SpawnOptionKind,
    /// World-space Z-up spawn origin.
    pub origin: Vec3,
    /// Initial facing yaw in degrees.
    pub yaw_deg: f32,
}

/// Player's explicit territory spawn point preference (`setspawnpt`), resolved against cached
/// per-team base spawns and the player's own active fireteam rally point (#132).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerritorySpawnChoice {
    /// Permanent spawn owned by region index.
    Region(usize),
    /// Engineer-constructed forward spawn ID.
    ForwardSpawn(u32),
    /// Active, unblocked rally point belonging to the player's fireteam.
    SquadRally,
}

/// Per-client territory HQ-supply and preferred-spawn sync payload passed directly across
/// [`crate::game_abi::GameEngineBridge`] without string encoding/parsing (#132).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerritoryClientSync {
    /// `true` when the player is inside an HQ-supplied friendly region (or outside all regions).
    /// Cut-off regions set this to `false` to disable resupply.
    pub supplied: bool,
    /// Resolved respawn override `(origin, yaw_deg, is_squad_rally)` in native Z-up Quake units.
    pub preferred_spawn: Option<(Vec3, f32, bool)>,
}

impl TerritoryClientSync {
    /// Legacy pipe-delimited string representation retained for `vm_ext_get_value` compatibility.
    #[must_use]
    pub fn encode(self) -> String {
        match self.preferred_spawn {
            Some((pos, yaw, is_rally)) => format!(
                "{}|1|{}|{:.3}|{:.3}|{:.3}|{:.3}",
                u8::from(self.supplied),
                u8::from(is_rally),
                pos.x,
                pos.y,
                pos.z,
                yaw
            ),
            None => format!("{}|0|0|0|0|0|0", u8::from(self.supplied)),
        }
    }
}

/// Single expanded fireteam supporting Native 128-player battles (`16` per team × `8` members).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeFireteam {
    /// Unique fireteam identifier (`0..32`).
    pub id: u16,
    /// Team affiliation (`Axis` or `Allies`).
    pub team: EntityTeam,
    /// Phonetic display callsign (`"Alpha"`, `"Anton"`, ...).
    pub name: String,
    /// Current squad leader client slot (`0..NATIVE_MAX_CLIENTS`).
    pub leader_client_num: i32,
    /// Ordered member client slots (always contains [`Self::leader_client_num`]).
    pub members: Vec<i32>,
    /// Whether join requests require an invite.
    pub private: bool,
}

/// Expanded fireteam roster for Native 128-player territory battles (up to 16 fireteams per team,
/// 8 players per fireteam).
#[derive(Debug, Clone, Default)]
pub struct ExpandedFireteamManager {
    fireteams: BTreeMap<u16, NativeFireteam>,
    client_to_fireteam: BTreeMap<i32, u16>,
    last_rally_placed_ms: BTreeMap<u16, i32>,
}

impl ExpandedFireteamManager {
    /// Create an empty expanded fireteam manager.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a new fireteam led by `leader_client_num` on `team`.
    pub fn create_fireteam(
        &mut self,
        team: EntityTeam,
        leader_client_num: i32,
        private: bool,
    ) -> Result<u16, TerritoryError> {
        validate_active_team(team)?;
        validate_client_slot(leader_client_num)?;
        if self.client_to_fireteam.contains_key(&leader_client_num) {
            return Err(TerritoryError::RuleViolation(format!(
                "client {leader_client_num} is already in a fireteam"
            )));
        }

        let base_id: u16 = match team {
            EntityTeam::Axis => 0,
            EntityTeam::Allies => MAX_NATIVE_FIRETEAMS_PER_TEAM as u16,
            EntityTeam::Neutral => return Err(TerritoryError::InvalidTeam),
        };
        let mut chosen_slot = None;
        for offset in 0..MAX_NATIVE_FIRETEAMS_PER_TEAM {
            let candidate = base_id + offset as u16;
            if !self.fireteams.contains_key(&candidate) {
                chosen_slot = Some((candidate, offset));
                break;
            }
        }
        let Some((id, offset)) = chosen_slot else {
            return Err(TerritoryError::RuleViolation(format!(
                "team {team:?} reached MAX_NATIVE_FIRETEAMS_PER_TEAM \
                 ({MAX_NATIVE_FIRETEAMS_PER_TEAM})"
            )));
        };

        let name = match team {
            EntityTeam::Axis => NATIVE_FIRETEAM_NAMES_AXIS[offset],
            EntityTeam::Allies => NATIVE_FIRETEAM_NAMES_ALLIES[offset],
            EntityTeam::Neutral => "Squad",
        }
        .to_owned();

        self.fireteams.insert(
            id,
            NativeFireteam {
                id,
                team,
                name,
                leader_client_num,
                members: vec![leader_client_num],
                private,
            },
        );
        self.client_to_fireteam.insert(leader_client_num, id);
        Ok(id)
    }

    /// Add `client_num` (on `team`) to fireteam `fireteam_id`.
    pub fn join_fireteam(
        &mut self,
        fireteam_id: u16,
        client_num: i32,
        team: EntityTeam,
    ) -> Result<(), TerritoryError> {
        validate_active_team(team)?;
        validate_client_slot(client_num)?;
        if self.client_to_fireteam.contains_key(&client_num) {
            return Err(TerritoryError::RuleViolation(format!(
                "client {client_num} is already in a fireteam"
            )));
        }
        let ft = self.fireteams.get_mut(&fireteam_id).ok_or_else(|| {
            TerritoryError::RuleViolation(format!("unknown fireteam {fireteam_id}"))
        })?;
        if ft.team != team {
            return Err(TerritoryError::RuleViolation(
                "cannot join an opposing team's fireteam".to_owned(),
            ));
        }
        if ft.members.len() >= MAX_NATIVE_FIRETEAM_SIZE {
            return Err(TerritoryError::RuleViolation(format!(
                "fireteam {} is full (max {MAX_NATIVE_FIRETEAM_SIZE})",
                ft.name
            )));
        }
        ft.members.push(client_num);
        self.client_to_fireteam.insert(client_num, fireteam_id);
        Ok(())
    }

    /// Remove `client_num` from their current fireteam, promoting the next member if the leader
    /// left or disbanding the fireteam if empty. Returns `Some(disbanded_fireteam_id)` when a
    /// fireteam was disbanded.
    pub fn leave_fireteam(&mut self, client_num: i32) -> Option<u16> {
        let ft_id = self.client_to_fireteam.remove(&client_num)?;
        let should_disband = if let Some(ft) = self.fireteams.get_mut(&ft_id) {
            ft.members.retain(|&m| m != client_num);
            if ft.members.is_empty() {
                true
            } else {
                if ft.leader_client_num == client_num {
                    ft.leader_client_num = ft.members[0];
                }
                false
            }
        } else {
            false
        };
        if should_disband {
            self.fireteams.remove(&ft_id);
            self.last_rally_placed_ms.remove(&ft_id);
            Some(ft_id)
        } else {
            None
        }
    }

    /// Look up the fireteam containing `client_num`.
    #[must_use]
    pub fn fireteam_of(&self, client_num: i32) -> Option<&NativeFireteam> {
        let &ft_id = self.client_to_fireteam.get(&client_num)?;
        self.fireteams.get(&ft_id)
    }

    /// Look up a fireteam by its identifier.
    #[must_use]
    pub fn get(&self, fireteam_id: u16) -> Option<&NativeFireteam> {
        self.fireteams.get(&fireteam_id)
    }

    /// Total number of active fireteams across both teams.
    #[must_use]
    pub fn len(&self) -> usize {
        self.fireteams.len()
    }

    /// Returns `true` when no fireteams exist.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fireteams.is_empty()
    }

    /// Number of active fireteams belonging to `team`.
    #[must_use]
    pub fn count_for_team(&self, team: EntityTeam) -> usize {
        self.fireteams.values().filter(|ft| ft.team == team).count()
    }
}

/// Reason a territory match ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WinReason {
    /// Enemy HQ region was captured (Territory / Frontline).
    EnemyHqCaptured,
    /// Holding the configured dominance fraction of regions for the hold duration.
    DominanceHold,
    /// Opposing team ran out of tickets (Conquest).
    TicketsExhausted,
    /// Match time limit elapsed; resolved by score / controlled regions / tickets.
    TimeLimit,
}

/// Terminal match result recorded on [`TerritoryEngine::outcome`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchOutcome {
    /// Winning team (`None` for a tie at time limit).
    pub winner: Option<EntityTeam>,
    /// Triggering win condition.
    pub reason: WinReason,
}

/// Semantic gameplay events emitted during [`TerritoryEngine::tick`] and constructible actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerritoryEvent {
    /// A single capture point changed owner.
    CapturePointFlipped {
        /// Parent region index.
        region_idx: usize,
        /// Capture point index within the region.
        point_idx: usize,
        /// Previous owner.
        old_owner: EntityTeam,
        /// New owner.
        new_owner: EntityTeam,
    },
    /// A strategic region changed ownership.
    RegionOwnerChanged {
        /// Region index.
        region_idx: usize,
        /// Previous owner.
        old_owner: EntityTeam,
        /// New owner.
        new_owner: EntityTeam,
    },
    /// A region lost its friendly supply path to team HQ (spawning & resupply disabled).
    RegionCutOff {
        /// Cut-off region index.
        region_idx: usize,
        /// Owning team affected.
        team: EntityTeam,
    },
    /// A previously cut-off region reconnected to its team's HQ.
    RegionReconnected {
        /// Reconnected region index.
        region_idx: usize,
        /// Owning team restored.
        team: EntityTeam,
    },
    /// An engineer completed constructing a forward spawn.
    ForwardSpawnConstructed {
        /// Forward spawn ID.
        forward_spawn_id: u32,
        /// Owning region index.
        region_idx: usize,
        /// Owning team.
        team: EntityTeam,
    },
    /// A forward spawn was destroyed by explosives, enemy fire, or region loss.
    ForwardSpawnDestroyed {
        /// Forward spawn ID.
        forward_spawn_id: u32,
        /// Owning region index.
        region_idx: usize,
        /// Former owning team.
        team: EntityTeam,
    },
    /// A squad leader placed a new rally point.
    RallyPointPlaced {
        /// Fireteam ID.
        fireteam_id: u16,
        /// Team.
        team: EntityTeam,
    },
    /// A squad rally point expired, was depleted, or was destroyed/overrun.
    RallyPointRemoved {
        /// Fireteam ID.
        fireteam_id: u16,
        /// Team.
        team: EntityTeam,
    },
    /// Match concluded with a winner or time-limit draw.
    MatchEnded(MatchOutcome),
}

/// Complete server-authoritative Territory / Frontline / Conquest state machine.
#[derive(Debug, Clone)]
pub struct TerritoryEngine {
    mode: TerritoryMode,
    config: TerritoryConfig,
    regions: Vec<TerritoryRegionState>,
    region_index_by_id: BTreeMap<String, usize>,
    links: Vec<(usize, usize)>,
    /// Linear sector chain order in [`TerritoryMode::Frontline`] (Axis HQ -> ... -> Allies HQ).
    frontline_chain: Vec<usize>,
    /// Conquest ticket counters (f32 accumulators for smooth sub-integer bleed).
    axis_tickets: f32,
    allies_tickets: f32,
    /// Match score counters (incremented by held regions over time / captures).
    axis_score: u32,
    allies_score: u32,
    /// Continuous dominance hold state (`(team, held_ms)`).
    dominance_hold_team: EntityTeam,
    dominance_hold_ms: i32,
    /// Elapsed active match time in milliseconds.
    elapsed_match_ms: i32,
    /// Terminal outcome once a win condition triggers.
    outcome: Option<MatchOutcome>,
    /// Active engineer-constructible forward spawns keyed by ID.
    forward_spawns: BTreeMap<u32, ForwardSpawnState>,
    next_forward_spawn_id: u32,
    /// Active squad rally points keyed by fireteam ID.
    rally_points: BTreeMap<u16, SquadRallyPoint>,
    /// Expanded Native fireteam manager (up to 128 players).
    pub fireteams: ExpandedFireteamManager,
    /// Pending events emitted since the last [`Self::drain_events`].
    events: Vec<TerritoryEvent>,
    /// Monotonic revision bumped whenever wire-visible or spawn-visible territory state changes
    /// (#132).
    revision: u64,
    /// Last [`Self::revision`] emitted via [`Self::encode_configstrings_if_dirty`].
    last_encoded_revision: u64,
    /// Server timestamp (ms) of the last configstring emission.
    last_encoded_ms: Option<i32>,
    /// `true` when a discrete state change requires an immediate configstring flush.
    discrete_dirty: bool,
    /// `true` when smooth progress/ticket/dominance updates await a throttled flush.
    smooth_dirty: bool,
    /// Cached per-team base spawn lists (`[Axis, Allies]`: permanent region spawns + constructed
    /// forward spawns) keyed against [`Self::revision`] (#132).
    cached_base_spawns: [Vec<SpawnOption>; 2],
    /// Revision stamp of each entry in [`Self::cached_base_spawns`].
    cached_base_spawns_rev: [u64; 2],
    /// Every authored adjacency edge `(a, b)` (`a < b`) before small-population filtering.
    all_links: Vec<(usize, usize)>,
    /// Per-edge `min_players` thresholds from `territory_link` entities (absent = `0`).
    link_min_players: BTreeMap<(usize, usize), u16>,
    /// Active player count the small-population layout was evaluated with this round.
    population_applied: Option<usize>,
}

impl TerritoryEngine {
    /// Construct and validate a [`TerritoryEngine`] from explicit region definitions and links.
    pub fn new(
        mode: TerritoryMode,
        config: TerritoryConfig,
        region_defs: Vec<TerritoryRegionDef>,
        raw_links: Vec<(String, String)>,
    ) -> Result<Self, TerritoryError> {
        if region_defs.is_empty() || region_defs.len() > MAX_EGW_TERRITORIES {
            return Err(TerritoryError::InvalidRegionCount(format!(
                "expected 1..={MAX_EGW_TERRITORIES} regions, got {}",
                region_defs.len()
            )));
        }

        let mut region_index_by_id = BTreeMap::new();
        let mut regions = Vec::with_capacity(region_defs.len());

        for (index, def) in region_defs.into_iter().enumerate() {
            let id = def.id.trim().to_owned();
            if id.is_empty() {
                return Err(TerritoryError::InvalidRegionId(
                    "region id must not be empty".to_owned(),
                ));
            }
            if region_index_by_id.contains_key(&id) {
                return Err(TerritoryError::InvalidRegionId(format!(
                    "duplicate region id '{id}'"
                )));
            }
            let owner = def.hq_team.unwrap_or(def.initial_owner);
            let mut capture_points = Vec::with_capacity(def.capture_points.len());
            for (point_index, pt) in def.capture_points.into_iter().enumerate() {
                let initial_progress = if owner == EntityTeam::Neutral {
                    0.0
                } else {
                    100.0
                };
                capture_points.push(CapturePointState {
                    point_index,
                    name: if pt.name.trim().is_empty() {
                        format!("P{}", point_index + 1)
                    } else {
                        pt.name.trim().to_owned()
                    },
                    origin: pt.origin,
                    mins: pt.mins,
                    maxs: pt.maxs,
                    capture_radius: pt.capture_radius.max(32.0),
                    owner,
                    capturing_team: owner,
                    progress: initial_progress,
                    rate_pct_per_sec: 0.0,
                    last_update_ms: 0,
                    contested: false,
                    axis_present: 0,
                    allies_present: 0,
                    min_players: pt.min_players,
                    synthesized: false,
                });
            }
            // Ensure capturable regions have at least one capture point at their center.
            let hq_capturable = mode != TerritoryMode::Conquest && config.allow_hq_capture;
            if capture_points.is_empty() && (def.hq_team.is_none() || hq_capturable) {
                let mut center = (def.mins + def.maxs) * 0.5;
                // Region AABBs commonly span full skybox height (e.g. -1024..4096), so anchor
                // synthesized fallback points near the region's spawns when available rather than
                // floating in mid-air until world collision grounding runs.
                if !def.spawns.is_empty() {
                    let sum_z: f32 = def.spawns.iter().map(|sp| sp.origin.z).sum();
                    let avg_z = sum_z / def.spawns.len() as f32;
                    if avg_z.is_finite() {
                        center.z = avg_z;
                    }
                }
                let initial_progress = if owner == EntityTeam::Neutral {
                    0.0
                } else {
                    100.0
                };
                capture_points.push(CapturePointState {
                    point_index: 0,
                    name: "A".to_owned(),
                    origin: center,
                    mins: None,
                    maxs: None,
                    capture_radius: DEFAULT_CAPTURE_POINT_RADIUS,
                    owner,
                    capturing_team: owner,
                    progress: initial_progress,
                    rate_pct_per_sec: 0.0,
                    last_update_ms: 0,
                    contested: false,
                    axis_present: 0,
                    allies_present: 0,
                    min_players: 0,
                    synthesized: true,
                });
            }

            region_index_by_id.insert(id.clone(), index);
            regions.push(TerritoryRegionState {
                index,
                id,
                name: if def.name.trim().is_empty() {
                    format!("Sector {}", index + 1)
                } else {
                    def.name.trim().to_owned()
                },
                mins: def.mins,
                maxs: def.maxs,
                hq_team: def.hq_team,
                owner,
                supplied: owner != EntityTeam::Neutral,
                contested: false,
                capture_points,
                spawns: def.spawns,
                neighbors: Vec::new(),
                active: true,
                min_players: 0,
                forward_spawns_open: true,
            });
        }

        let axis_hq = regions
            .iter()
            .position(|r| r.hq_team == Some(EntityTeam::Axis));
        let allies_hq = regions
            .iter()
            .position(|r| r.hq_team == Some(EntityTeam::Allies));
        if axis_hq.is_none() {
            return Err(TerritoryError::MissingHq(
                "missing Axis HQ region".to_owned(),
            ));
        }
        if allies_hq.is_none() {
            return Err(TerritoryError::MissingHq(
                "missing Allies HQ region".to_owned(),
            ));
        }

        let mut unique_edges: BTreeSet<(usize, usize)> = BTreeSet::new();
        for (a_id, b_id) in raw_links {
            let &a = region_index_by_id.get(a_id.trim()).ok_or_else(|| {
                TerritoryError::InvalidLink(format!("unknown link endpoint '{a_id}'"))
            })?;
            let &b = region_index_by_id.get(b_id.trim()).ok_or_else(|| {
                TerritoryError::InvalidLink(format!("unknown link endpoint '{b_id}'"))
            })?;
            if a == b {
                return Err(TerritoryError::InvalidLink(format!(
                    "self-loop link on region '{a_id}'"
                )));
            }
            let edge = if a < b { (a, b) } else { (b, a) };
            unique_edges.insert(edge);
        }

        // In Conquest, if no explicit links were authored we keep links empty (mode is fully
        // connected by rule); explicit links are still preserved for optional map display.
        let links: Vec<(usize, usize)> = unique_edges.into_iter().collect();
        for &(a, b) in &links {
            regions[a].neighbors.push(b);
            regions[b].neighbors.push(a);
        }
        for region in &mut regions {
            region.neighbors.sort_unstable();
            region.neighbors.dedup();
        }

        let frontline_chain = if mode == TerritoryMode::Frontline {
            build_frontline_chain(
                &regions,
                axis_hq.unwrap_or(0),
                allies_hq.unwrap_or(regions.len() - 1),
            )
        } else {
            Vec::new()
        };

        let initial_tickets = if mode == TerritoryMode::Conquest {
            config.conquest_initial_tickets as f32
        } else {
            0.0
        };

        let mut engine = Self {
            mode,
            config,
            regions,
            region_index_by_id,
            all_links: links.clone(),
            links,
            link_min_players: BTreeMap::new(),
            population_applied: None,
            frontline_chain,
            axis_tickets: initial_tickets,
            allies_tickets: initial_tickets,
            axis_score: 0,
            allies_score: 0,
            dominance_hold_team: EntityTeam::Neutral,
            dominance_hold_ms: 0,
            elapsed_match_ms: 0,
            outcome: None,
            forward_spawns: BTreeMap::new(),
            next_forward_spawn_id: 1,
            rally_points: BTreeMap::new(),
            fireteams: ExpandedFireteamManager::new(),
            events: Vec::new(),
            revision: 1,
            last_encoded_revision: 0,
            last_encoded_ms: None,
            discrete_dirty: true,
            smooth_dirty: false,
            cached_base_spawns: [Vec::new(), Vec::new()],
            cached_base_spawns_rev: [0, 0],
        };
        let _ = engine.recompute_supply(false);
        Ok(engine)
    }

    /// Build a [`TerritoryEngine`] directly from a compiled [`EgwManifest`], extracting
    /// `territory_capture_point` and player spawn entities from `manifest.entity_string`.
    pub fn from_egw_manifest(
        manifest: &EgwManifest,
        mode: TerritoryMode,
        config: TerritoryConfig,
    ) -> Result<Self, TerritoryError> {
        let mut capture_points_by_region: BTreeMap<String, Vec<CapturePointDef>> = BTreeMap::new();
        let mut raw_spawns: Vec<RegionSpawnPoint> = Vec::new();
        let mut region_min_players: BTreeMap<String, u16> = BTreeMap::new();
        let mut link_min_players: Vec<(String, String, u16)> = Vec::new();

        for ent in parse_entity_maps(&manifest.entity_string) {
            let Some(classname) = ent.get("classname").map(String::as_str) else {
                continue;
            };
            if classname.eq_ignore_ascii_case("territory_region") {
                let min_players = parse_min_players(&ent, classname);
                if min_players > 0
                    && let Some(id) = ent
                        .get("region_id")
                        .or_else(|| ent.get("targetname"))
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                {
                    region_min_players.insert(id.to_owned(), min_players);
                }
            } else if classname.eq_ignore_ascii_case("territory_link") {
                let min_players = parse_min_players(&ent, classname);
                if min_players > 0
                    && let (Some(a), Some(b)) = (ent.get("from_region"), ent.get("to_region"))
                {
                    link_min_players.push((a.trim().to_owned(), b.trim().to_owned(), min_players));
                }
            } else if classname.eq_ignore_ascii_case("territory_capture_point") {
                let Some(region_id) = ent
                    .get("region_id")
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let point_name = ent
                    .get("point_name")
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("A")
                    .to_owned();
                let mins = ent.get("mins").and_then(|s| parse_vec3(s));
                let maxs = ent.get("maxs").and_then(|s| parse_vec3(s));
                let radius = ent
                    .get("radius")
                    .and_then(|s| s.parse::<f32>().ok())
                    .filter(|r| r.is_finite() && *r >= 32.0)
                    .unwrap_or(DEFAULT_CAPTURE_POINT_RADIUS);

                let def = if let (Some(b_mins), Some(b_maxs)) = (mins, maxs) {
                    CapturePointDef::volume(point_name, b_mins, b_maxs)
                } else if let Some(origin) = ent.get("origin").and_then(|s| parse_vec3(s)) {
                    CapturePointDef::spherical(point_name, origin, radius)
                } else {
                    continue;
                }
                .with_min_players(parse_min_players(&ent, classname));
                capture_points_by_region
                    .entry(region_id.to_owned())
                    .or_default()
                    .push(def);
            } else if classname.eq_ignore_ascii_case("team_CTF_redspawn")
                || classname.eq_ignore_ascii_case("team_CTF_bluespawn")
                || classname.eq_ignore_ascii_case("info_player_deathmatch")
            {
                let Some(origin) = ent.get("origin").and_then(|s| parse_vec3(s)) else {
                    continue;
                };
                let yaw_deg = ent
                    .get("angle")
                    .and_then(|s| s.parse::<f32>().ok())
                    .filter(|v| v.is_finite())
                    .unwrap_or(0.0);
                let preferred_team = if classname.eq_ignore_ascii_case("team_CTF_redspawn") {
                    EntityTeam::Axis
                } else if classname.eq_ignore_ascii_case("team_CTF_bluespawn") {
                    EntityTeam::Allies
                } else {
                    EntityTeam::Neutral
                };
                raw_spawns.push(RegionSpawnPoint {
                    origin,
                    yaw_deg,
                    preferred_team,
                });
            }
        }

        let mut region_defs = Vec::with_capacity(manifest.territories.len());
        for region in &manifest.territories {
            let hq_team = parse_hq_team_opt(region.is_hq_team.as_deref());
            let mins = Vec3::from_array(region.mins);
            let maxs = Vec3::from_array(region.maxs);
            let spawns = raw_spawns
                .iter()
                .copied()
                .filter(|sp| point_in_aabb(sp.origin, mins, maxs))
                .collect();
            let capture_points = capture_points_by_region
                .remove(&region.id)
                .unwrap_or_default();
            region_defs.push(TerritoryRegionDef {
                id: region.id.clone(),
                name: region.name.clone(),
                mins,
                maxs,
                hq_team,
                initial_owner: hq_team.unwrap_or(EntityTeam::Neutral),
                capture_points,
                spawns,
            });
        }

        let mut engine = Self::new(mode, config, region_defs, manifest.territory_links.clone())?;
        engine.set_min_players_thresholds(&region_min_players, &link_min_players);
        Ok(engine)
    }

    /// Snap auto-synthesized capture points (regions without explicit `territory_capture_point`
    /// entities, such as capturable HQs) down onto solid world geometry so their flagpoles,
    /// perimeter stakes, HUD markers, and capture checks sit on the ground rather than mid-air.
    pub fn ground_synthesized_capture_points(&mut self, world: &dyn CollisionWorld) {
        for region in &mut self.regions {
            let min_z = region.mins.z;
            let top_z = (region.maxs.z - 16.0).max(min_z + 1.0);
            for pt in &mut region.capture_points {
                if !pt.synthesized || !pt.origin.is_finite() {
                    continue;
                }
                let x = pt.origin.x;
                let y = pt.origin.y;
                let end = Vec3::new(x, y, min_z);
                // First trace from just above the initial Z estimate (spawn elevation when known)
                // to avoid landing on high overhangs or roofs above an open courtyard.
                let near_start = Vec3::new(x, y, (pt.origin.z + 192.0).min(top_z));
                let tr = world.box_trace(near_start, end, Vec3::ZERO, Vec3::ZERO, 0, MASK_SOLID);
                if !tr.start_solid && tr.fraction < 1.0 && tr.end_pos.z.is_finite() {
                    pt.origin.z = tr.end_pos.z;
                    continue;
                }
                // Fall back to a full-column downward sweep from the top of the region volume.
                let sky_start = Vec3::new(x, y, top_z);
                let sky_tr =
                    world.box_trace(sky_start, end, Vec3::ZERO, Vec3::ZERO, 0, MASK_SOLID);
                if !sky_tr.start_solid && sky_tr.fraction < 1.0 && sky_tr.end_pos.z.is_finite() {
                    pt.origin.z = sky_tr.end_pos.z;
                }
            }
        }
    }

    /// Install small-population `min_players` thresholds for regions (by id) and links (by
    /// endpoint ids). Unknown ids are logged and ignored. HQ regions are never disabled.
    pub fn set_min_players_thresholds(
        &mut self,
        regions: &BTreeMap<String, u16>,
        links: &[(String, String, u16)],
    ) {
        for (id, &min_players) in regions {
            let Some(&idx) = self.region_index_by_id.get(id.as_str()) else {
                tracing::warn!(region = %id, "min_players on unknown territory_region; ignored");
                continue;
            };
            if self.regions[idx].hq_team.is_some() {
                tracing::warn!(region = %id, "min_players on an HQ region is ignored");
                continue;
            }
            self.regions[idx].min_players = min_players;
        }
        for (a, b, min_players) in links {
            let (Some(&ia), Some(&ib)) = (
                self.region_index_by_id.get(a.as_str()),
                self.region_index_by_id.get(b.as_str()),
            ) else {
                tracing::warn!(
                    from = %a,
                    to = %b,
                    "min_players on unknown territory_link; ignored"
                );
                continue;
            };
            let edge = if ia < ib { (ia, ib) } else { (ib, ia) };
            let slot = self.link_min_players.entry(edge).or_insert(0);
            *slot = (*slot).max(*min_players);
        }
    }

    /// Active player count the small-population layout was evaluated with this round, if any.
    #[must_use]
    pub const fn population_applied(&self) -> Option<usize> {
        self.population_applied
    }

    /// `true` when any region, link or capture point carries a `min_players` threshold.
    #[must_use]
    pub fn has_min_players_layout(&self) -> bool {
        !self.link_min_players.is_empty()
            || self
                .regions
                .iter()
                .any(|r| r.min_players > 0 || r.capture_points.iter().any(|p| p.min_players > 0))
    }

    /// Evaluate the small-population layout once at match / round start (never mid-match).
    ///
    /// With `active_players` below an element's `min_players`:
    /// - a region becomes inactive (forced neutral, uncapturable, no links, no spawns);
    /// - a link is dropped from the lattice (and so is every link touching an inactive region);
    /// - a capture point is removed from its region. A non-HQ region left without capture
    ///   points becomes inactive too.
    ///
    /// Later calls in the same round are ignored. Returns the number of inactive regions.
    pub fn apply_min_players(&mut self, active_players: usize) -> usize {
        if self.population_applied.is_some() {
            return self.regions.iter().filter(|r| !r.active).count();
        }
        self.population_applied = Some(active_players);
        if !self.has_min_players_layout() {
            return 0;
        }
        let below = |min: u16| min > 0 && active_players < usize::from(min);

        let mut changed = false;
        for region in &mut self.regions {
            let had_points = !region.capture_points.is_empty();
            let before = region.capture_points.len();
            region.capture_points.retain(|pt| !below(pt.min_players));
            if region.capture_points.len() != before {
                changed = true;
                for (i, pt) in region.capture_points.iter_mut().enumerate() {
                    pt.point_index = i;
                }
            }
            let starved = had_points && region.capture_points.is_empty();
            if region.hq_team.is_none() && (below(region.min_players) || starved) {
                region.active = false;
                region.owner = EntityTeam::Neutral;
                region.contested = false;
                region.capture_points.clear();
                changed = true;
            }
        }

        let links: Vec<(usize, usize)> = self
            .all_links
            .iter()
            .copied()
            .filter(|&(a, b)| {
                self.regions[a].active
                    && self.regions[b].active
                    && !below(self.link_min_players.get(&(a, b)).copied().unwrap_or(0))
            })
            .collect();
        if links != self.links {
            changed = true;
        }
        self.links = links;
        for region in &mut self.regions {
            region.neighbors.clear();
        }
        for &(a, b) in &self.links {
            self.regions[a].neighbors.push(b);
            self.regions[b].neighbors.push(a);
        }
        for region in &mut self.regions {
            region.neighbors.sort_unstable();
        }
        if self.mode == TerritoryMode::Frontline {
            let axis_hq = self
                .regions
                .iter()
                .position(|r| r.hq_team == Some(EntityTeam::Axis))
                .unwrap_or(0);
            let allies_hq = self
                .regions
                .iter()
                .position(|r| r.hq_team == Some(EntityTeam::Allies))
                .unwrap_or(self.regions.len().saturating_sub(1));
            self.frontline_chain = build_frontline_chain(&self.regions, axis_hq, allies_hq);
        }

        let inactive: Vec<usize> = self
            .regions
            .iter()
            .filter(|r| !r.active)
            .map(|r| r.index)
            .collect();
        for &idx in &inactive {
            self.destroy_forward_spawns_in_region_not_owned_by(idx, EntityTeam::Neutral);
        }
        let _ = self.recompute_supply(false);
        if changed {
            self.mark_discrete_dirty();
        }
        tracing::info!(
            active_players,
            inactive_regions = inactive.len(),
            links = self.links.len(),
            "territory small-population layout applied"
        );
        inactive.len()
    }

    /// `true` when region `idx` takes part in this round (see [`Self::apply_min_players`]).
    #[must_use]
    pub fn is_region_active(&self, idx: usize) -> bool {
        self.regions.get(idx).is_some_and(|r| r.active)
    }

    /// Active game-mode preset.
    #[must_use]
    pub const fn mode(&self) -> TerritoryMode {
        self.mode
    }

    /// Active configuration parameters.
    #[must_use]
    pub const fn config(&self) -> &TerritoryConfig {
        &self.config
    }

    /// All regions in dense index order.
    #[must_use]
    pub fn regions(&self) -> &[TerritoryRegionState] {
        &self.regions
    }

    /// Open or close the neutral (`info_player_deathmatch`) forward spawns of region `id`
    /// (`command_post` objectives, S2). Returns `false` for an unknown region.
    pub fn set_region_spawn_gate(&mut self, id: &str, open: bool) -> bool {
        let Some(&idx) = self.region_index_by_id.get(id) else {
            return false;
        };
        let region = &mut self.regions[idx];
        if region.forward_spawns_open != open {
            region.forward_spawns_open = open;
            self.mark_discrete_dirty();
        }
        true
    }

    /// Look up a region index by its string ID.
    #[must_use]
    pub fn region_index(&self, id: &str) -> Option<usize> {
        self.region_index_by_id.get(id).copied()
    }

    /// Look up a region by index.
    #[must_use]
    pub fn region(&self, idx: usize) -> Option<&TerritoryRegionState> {
        self.regions.get(idx)
    }

    /// Canonical undirected adjacency edges `(a, b)` with `a < b`.
    #[must_use]
    pub fn links(&self) -> &[(usize, usize)] {
        &self.links
    }

    /// Ordered sector indices in [`TerritoryMode::Frontline`].
    #[must_use]
    pub fn frontline_chain(&self) -> &[usize] {
        &self.frontline_chain
    }

    /// Current rounded Axis Conquest tickets.
    #[must_use]
    pub fn axis_tickets(&self) -> u32 {
        self.axis_tickets.ceil().max(0.0) as u32
    }

    /// Current rounded Allies Conquest tickets.
    #[must_use]
    pub fn allies_tickets(&self) -> u32 {
        self.allies_tickets.ceil().max(0.0) as u32
    }

    /// Current Axis match score.
    #[must_use]
    pub const fn axis_score(&self) -> u32 {
        self.axis_score
    }

    /// Current Allies match score.
    #[must_use]
    pub const fn allies_score(&self) -> u32 {
        self.allies_score
    }

    /// Terminal match outcome, if a win condition has triggered.
    #[must_use]
    pub const fn outcome(&self) -> Option<MatchOutcome> {
        self.outcome
    }

    /// Active forward spawns keyed by ID.
    #[must_use]
    pub const fn forward_spawns(&self) -> &BTreeMap<u32, ForwardSpawnState> {
        &self.forward_spawns
    }

    /// Active squad rally points keyed by fireteam ID.
    #[must_use]
    pub const fn rally_points(&self) -> &BTreeMap<u16, SquadRallyPoint> {
        &self.rally_points
    }

    /// Current monotonic state revision bumped whenever wire-visible or spawn-visible territory
    /// state changes (#132).
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Mark the current [`Self::revision`] as already encoded at `server_time_ms` (e.g. after an
    /// explicit map-load call to [`Self::encode_configstrings`]).
    pub fn mark_configstrings_encoded(&mut self, server_time_ms: i32) {
        self.last_encoded_revision = self.revision;
        self.last_encoded_ms = Some(server_time_ms);
        self.discrete_dirty = false;
        self.smooth_dirty = false;
    }

    /// Encode territory configstrings only when territory state changed since the previous encode
    /// (#132):
    /// - Discrete transitions (ownership flips, contested/supply/forward-spawn/rally/win changes,
    ///   capture-rate changes) flush **immediately**.
    /// - Smooth ticks (capture progress percentage, Conquest ticket bleed, dominance hold %) are
    ///   throttled to `min_smooth_interval_ms` (e.g.
    ///   [`DEFAULT_TERRITORY_SMOOTH_CONFIGSTRING_INTERVAL_MS`] = 250 ms / 4 Hz).
    /// - Steady idle ticks return `None` with zero `String` allocations.
    #[must_use]
    pub fn encode_configstrings_if_dirty(
        &mut self,
        server_time_ms: i32,
        min_smooth_interval_ms: i32,
    ) -> Option<Vec<(u16, String)>> {
        if self.last_encoded_revision == self.revision && !self.discrete_dirty && !self.smooth_dirty
        {
            return None;
        }
        let force_immediate = self.last_encoded_revision == 0 || self.discrete_dirty;
        if !force_immediate {
            let min_interval = min_smooth_interval_ms.max(0);
            if let Some(prev_ms) = self.last_encoded_ms
                && server_time_ms.saturating_sub(prev_ms) < min_interval
            {
                return None;
            }
        }
        let encoded = self.encode_configstrings(server_time_ms);
        self.mark_configstrings_encoded(server_time_ms);
        Some(encoded)
    }

    /// Drain all semantic events accumulated since the previous drain.
    pub fn drain_events(&mut self) -> Vec<TerritoryEvent> {
        std::mem::take(&mut self.events)
    }

    /// Force-set a region's ownership (useful for map scripting, initial frontline split, or tests)
    /// and immediately recompute HQ supply lines.
    pub fn set_region_owner(
        &mut self,
        region_idx: usize,
        owner: EntityTeam,
    ) -> Result<(), TerritoryError> {
        let region = self
            .regions
            .get_mut(region_idx)
            .ok_or(TerritoryError::UnknownRegion(region_idx))?;
        let old_owner = region.owner;
        region.owner = owner;
        let pct = if owner == EntityTeam::Neutral {
            0.0
        } else {
            100.0
        };
        let mut pt_changed = false;
        for pt in &mut region.capture_points {
            if pt.owner != owner
                || pt.capturing_team != owner
                || (pt.progress - pct).abs() > f32::EPSILON
                || pt.rate_pct_per_sec != 0.0
                || pt.contested
            {
                pt_changed = true;
            }
            pt.owner = owner;
            pt.capturing_team = owner;
            pt.progress = pct;
            pt.rate_pct_per_sec = 0.0;
            pt.contested = false;
        }
        if region.contested {
            region.contested = false;
            pt_changed = true;
        }
        if old_owner != owner {
            self.destroy_forward_spawns_in_region_not_owned_by(region_idx, owner);
        }
        let supply_changed = self.recompute_supply(true);
        if old_owner != owner || pt_changed || supply_changed {
            self.mark_discrete_dirty();
        }
        Ok(())
    }

    /// Returns `true` if `team` is currently allowed to spawn inside `region_idx`.
    ///
    /// Enforces the HQ cut-off rule: regions disconnected from the team's HQ (`!supplied`) cannot
    /// be spawned in until reconnected.
    #[must_use]
    pub fn can_spawn_in_region(&self, team: EntityTeam, region_idx: usize) -> bool {
        if team == EntityTeam::Neutral {
            return false;
        }
        self.regions
            .get(region_idx)
            .is_some_and(|r| r.owner == team && r.supplied)
    }

    /// Returns `true` if `team` may use resupply (ammo/health stations) inside `region_idx`.
    ///
    /// Enforces the HQ cut-off rule: cut-off regions disable resupply until reconnected to HQ.
    #[must_use]
    pub fn can_resupply_in_region(&self, team: EntityTeam, region_idx: usize) -> bool {
        self.can_spawn_in_region(team, region_idx)
    }

    /// Find the first region containing world-space Z-up point `pos`.
    #[must_use]
    pub fn region_at_position(&self, pos: Vec3) -> Option<usize> {
        self.regions
            .iter()
            .find(|r| r.contains_point(pos))
            .map(|r| r.index)
    }

    /// Returns `true` if `team` is allowed to attack/capture `region_idx` under the active
    /// [`TerritoryMode`] rules.
    #[must_use]
    pub fn can_team_capture_region(&self, team: EntityTeam, region_idx: usize) -> bool {
        if team == EntityTeam::Neutral {
            return false;
        }
        let Some(region) = self.regions.get(region_idx) else {
            return false;
        };
        if region.hq_team == Some(team) || !region.active {
            return false;
        }

        match self.mode {
            TerritoryMode::Conquest => region.hq_team.is_none(),
            TerritoryMode::Territory => {
                if region.hq_team.is_some() && !self.config.allow_hq_capture {
                    return false;
                }
                region
                    .neighbors
                    .iter()
                    .any(|&n_idx| self.regions[n_idx].owner == team && self.regions[n_idx].supplied)
            }
            TerritoryMode::Frontline => {
                if region.hq_team.is_some() && !self.config.allow_hq_capture {
                    return false;
                }
                self.is_frontline_attackable(team, region_idx)
            }
        }
    }

    /// Active Frontline sector index for HUD & command-map focus (returns `None` outside
    /// [`TerritoryMode::Frontline`]).
    #[must_use]
    pub fn active_front_index(&self) -> Option<usize> {
        if self.mode != TerritoryMode::Frontline || self.frontline_chain.is_empty() {
            return None;
        }
        // Prefer any neutral sector sitting between the two teams.
        if let Some(&r_idx) = self
            .frontline_chain
            .iter()
            .find(|&&r_idx| self.regions[r_idx].owner == EntityTeam::Neutral)
        {
            return Some(r_idx);
        }
        // Next prefer an actively contested frontline sector.
        if let Some(&r_idx) = self
            .frontline_chain
            .iter()
            .find(|&&r_idx| self.regions[r_idx].contested)
        {
            return Some(r_idx);
        }
        // Otherwise pick the first transition boundary between Axis and Allies.
        for pair in self.frontline_chain.windows(2) {
            let a = pair[0];
            let b = pair[1];
            if self.regions[a].owner != self.regions[b].owner {
                return Some(b);
            }
        }
        self.frontline_chain.first().copied()
    }

    /// Record a player death for Conquest ticket attrition (no-op in Territory / Frontline).
    pub fn record_player_death(&mut self, victim_team: EntityTeam) {
        if self.outcome.is_some()
            || self.mode != TerritoryMode::Conquest
            || self.config.conquest_ticket_loss_per_death == 0
        {
            return;
        }
        let prev_axis = self.axis_tickets();
        let prev_allies = self.allies_tickets();
        let loss = self.config.conquest_ticket_loss_per_death as f32;
        match victim_team {
            EntityTeam::Axis => self.axis_tickets = (self.axis_tickets - loss).max(0.0),
            EntityTeam::Allies => self.allies_tickets = (self.allies_tickets - loss).max(0.0),
            EntityTeam::Neutral => return,
        }
        let won = self.check_ticket_victory();
        if !won && (self.axis_tickets() != prev_axis || self.allies_tickets() != prev_allies) {
            self.mark_discrete_dirty();
        }
    }

    /// Advance the territory simulation by `dt_ms` milliseconds at `server_time_ms` given the
    /// current player positions/activity states.
    pub fn tick(&mut self, server_time_ms: i32, dt_ms: i32, players: &[PlayerPresence]) {
        if self.outcome.is_some() || dt_ms <= 0 {
            return;
        }

        let dt_sec = (dt_ms as f32) * 0.001;
        self.elapsed_match_ms = self.elapsed_match_ms.saturating_add(dt_ms);
        let mut discrete_changed = false;
        let mut smooth_changed = false;

        // 1. Update squad rally points (expiry, enemy proximity block, enemy overrun).
        if self.update_rally_points(server_time_ms, players) {
            discrete_changed = true;
        }

        // 2. Step every capture point in every region.
        let region_count = self.regions.len();
        let mut any_region_flipped = false;
        let mut enemy_hq_winner: Option<EntityTeam> = None;

        for r_idx in 0..region_count {
            let axis_can_attack = self.can_team_capture_region(EntityTeam::Axis, r_idx);
            let allies_can_attack = self.can_team_capture_region(EntityTeam::Allies, r_idx);
            let current_region_owner = self.regions[r_idx].owner;
            let old_region_contested = self.regions[r_idx].contested;

            let mut region_contested = false;
            let point_count = self.regions[r_idx].capture_points.len();
            for p_idx in 0..point_count {
                let (axis_count, allies_count) = {
                    let pt = &self.regions[r_idx].capture_points[p_idx];
                    count_qualifying_players(
                        pt,
                        players,
                        server_time_ms,
                        self.config.idle_timeout_ms,
                    )
                };

                let (old_pt_owner, old_cap_team, old_pct, old_rate10, old_contested) = {
                    let pt = &self.regions[r_idx].capture_points[p_idx];
                    (
                        pt.owner,
                        pt.capturing_team,
                        pt.progress_pct(),
                        encode_rate10(pt.rate_pct_per_sec),
                        pt.contested,
                    )
                };
                let step = step_capture_point(
                    &mut self.regions[r_idx].capture_points[p_idx],
                    &self.config,
                    CaptureStepInput {
                        axis_count,
                        allies_count,
                        axis_can_attack: axis_can_attack
                            || current_region_owner == EntityTeam::Axis,
                        allies_can_attack: allies_can_attack
                            || current_region_owner == EntityTeam::Allies,
                        dt_sec,
                        server_time_ms,
                    },
                );
                let (new_cap_team, new_pct, new_rate10, new_contested) = {
                    let pt = &self.regions[r_idx].capture_points[p_idx];
                    (
                        pt.capturing_team,
                        pt.progress_pct(),
                        encode_rate10(pt.rate_pct_per_sec),
                        pt.contested,
                    )
                };
                if step.new_owner != old_pt_owner
                    || new_cap_team != old_cap_team
                    || new_rate10 != old_rate10
                    || new_contested != old_contested
                {
                    discrete_changed = true;
                } else if new_pct != old_pct {
                    smooth_changed = true;
                }
                if step.contested {
                    region_contested = true;
                }
                if step.new_owner != old_pt_owner {
                    self.events.push(TerritoryEvent::CapturePointFlipped {
                        region_idx: r_idx,
                        point_idx: p_idx,
                        old_owner: old_pt_owner,
                        new_owner: step.new_owner,
                    });
                }
            }

            self.regions[r_idx].contested = region_contested;
            if region_contested != old_region_contested {
                discrete_changed = true;
            }

            // Check multi-point / single-point region ownership rule.
            if let Some(new_owner) = evaluate_region_owner(
                &self.regions[r_idx],
                self.config.multi_point_rule,
                axis_can_attack,
                allies_can_attack,
            ) && new_owner != current_region_owner
            {
                self.regions[r_idx].owner = new_owner;
                any_region_flipped = true;
                discrete_changed = true;
                self.destroy_forward_spawns_in_region_not_owned_by(r_idx, new_owner);
                self.events.push(TerritoryEvent::RegionOwnerChanged {
                    region_idx: r_idx,
                    old_owner: current_region_owner,
                    new_owner,
                });

                if let Some(hq_team) = self.regions[r_idx].hq_team
                    && hq_team.is_enemy_of(new_owner)
                {
                    enemy_hq_winner = Some(new_owner);
                }

                // Award capture score.
                match new_owner {
                    EntityTeam::Axis => self.axis_score = self.axis_score.saturating_add(10),
                    EntityTeam::Allies => self.allies_score = self.allies_score.saturating_add(10),
                    EntityTeam::Neutral => {}
                }
            }
        }

        // 3. Recompute HQ supply-line BFS whenever ownership changes.
        if any_region_flipped {
            let _ = self.recompute_supply(true);
            discrete_changed = true;
        }

        // 4. Check immediate enemy HQ capture victory.
        if let Some(winner) = enemy_hq_winner {
            self.finish_match(MatchOutcome {
                winner: Some(winner),
                reason: WinReason::EnemyHqCaptured,
            });
            return;
        }

        // 5. Conquest ticket bleed & regional score accumulation.
        let (axis_non_hq, allies_non_hq, total_non_hq) = self.count_non_hq_regions();
        if self.mode == TerritoryMode::Conquest {
            let prev_axis_tickets = self.axis_tickets();
            let prev_allies_tickets = self.allies_tickets();
            if axis_non_hq > allies_non_hq {
                let diff = (axis_non_hq - allies_non_hq) as f32;
                let bleed = diff * self.config.conquest_bleed_per_region_per_sec * dt_sec;
                self.allies_tickets = (self.allies_tickets - bleed).max(0.0);
            } else if allies_non_hq > axis_non_hq {
                let diff = (allies_non_hq - axis_non_hq) as f32;
                let bleed = diff * self.config.conquest_bleed_per_region_per_sec * dt_sec;
                self.axis_tickets = (self.axis_tickets - bleed).max(0.0);
            }
            if self.axis_tickets() != prev_axis_tickets
                || self.allies_tickets() != prev_allies_tickets
            {
                smooth_changed = true;
            }
            if self.check_ticket_victory() {
                return;
            }
        }

        // 6. Dominance hold win condition (when configured and non-HQ regions exist).
        if self.config.dominance_hold_fraction > 0.0
            && self.config.dominance_hold_duration_ms > 0
            && total_non_hq > 0
        {
            let prev_dom_team = self.dominance_hold_team;
            let prev_dom_pct = self.dominance_hold_pct();
            let threshold =
                ((total_non_hq as f32) * self.config.dominance_hold_fraction).ceil() as usize;
            let threshold = threshold.max(1);
            let dominant = if axis_non_hq >= threshold && axis_non_hq > allies_non_hq {
                EntityTeam::Axis
            } else if allies_non_hq >= threshold && allies_non_hq > axis_non_hq {
                EntityTeam::Allies
            } else {
                EntityTeam::Neutral
            };

            if dominant != EntityTeam::Neutral && dominant == self.dominance_hold_team {
                self.dominance_hold_ms = self.dominance_hold_ms.saturating_add(dt_ms);
            } else {
                self.dominance_hold_team = dominant;
                self.dominance_hold_ms = if dominant == EntityTeam::Neutral {
                    0
                } else {
                    dt_ms
                };
            }

            if self.dominance_hold_team != prev_dom_team {
                discrete_changed = true;
            } else if self.dominance_hold_pct() != prev_dom_pct {
                smooth_changed = true;
            }

            if self.dominance_hold_team != EntityTeam::Neutral
                && self.dominance_hold_ms >= self.config.dominance_hold_duration_ms
            {
                self.finish_match(MatchOutcome {
                    winner: Some(self.dominance_hold_team),
                    reason: WinReason::DominanceHold,
                });
                return;
            }
        }

        // 7. Time-limit win condition.
        if self.config.time_limit_ms > 0 && self.elapsed_match_ms >= self.config.time_limit_ms {
            let winner = self.resolve_time_limit_winner();
            self.finish_match(MatchOutcome {
                winner,
                reason: WinReason::TimeLimit,
            });
            return;
        }

        if discrete_changed {
            self.mark_discrete_dirty();
        } else if smooth_changed {
            self.mark_smooth_dirty();
        }
    }

    /// Begin placing an engineer-constructible forward spawn in a friendly supplied region.
    pub fn start_forward_spawn(
        &mut self,
        team: EntityTeam,
        region_idx: usize,
        origin: Vec3,
        yaw_deg: f32,
        is_engineer: bool,
    ) -> Result<u32, TerritoryError> {
        validate_active_team(team)?;
        if !is_engineer {
            return Err(TerritoryError::RuleViolation(
                "only Engineers can build forward spawns".to_owned(),
            ));
        }
        let region = self
            .regions
            .get(region_idx)
            .ok_or(TerritoryError::UnknownRegion(region_idx))?;
        if region.owner != team {
            return Err(TerritoryError::RuleViolation(format!(
                "region '{}' is not owned by {:?}",
                region.id, team
            )));
        }
        if !region.supplied {
            return Err(TerritoryError::RuleViolation(format!(
                "region '{}' is cut off from HQ; forward spawns require supply",
                region.id
            )));
        }
        let existing_count = self
            .forward_spawns
            .values()
            .filter(|fs| fs.region_idx == region_idx && fs.team == team)
            .count();
        if existing_count >= self.config.max_forward_spawns_per_region {
            return Err(TerritoryError::RuleViolation(format!(
                "region '{}' already has the maximum number of forward spawns ({})",
                region.id, self.config.max_forward_spawns_per_region
            )));
        }

        let id = self.next_forward_spawn_id;
        self.next_forward_spawn_id = self.next_forward_spawn_id.saturating_add(1);
        self.forward_spawns.insert(
            id,
            ForwardSpawnState {
                id,
                region_idx,
                team,
                origin,
                yaw_deg,
                build_progress: 0.0,
                health: 1,
                max_health: self.config.forward_spawn_max_health.max(1),
                constructed: false,
            },
        );
        self.mark_discrete_dirty();
        Ok(id)
    }

    /// Apply engineer pliers construction progress (`delta_pct` in `0.0..=100.0`) to a forward
    /// spawn. Returns `Ok(true)` if the forward spawn is now constructed.
    pub fn contribute_forward_spawn_build(
        &mut self,
        forward_spawn_id: u32,
        team: EntityTeam,
        is_engineer: bool,
        delta_pct: f32,
    ) -> Result<bool, TerritoryError> {
        if !is_engineer {
            return Err(TerritoryError::RuleViolation(
                "only Engineers can construct forward spawns".to_owned(),
            ));
        }
        if !delta_pct.is_finite() || delta_pct <= 0.0 {
            return Ok(self
                .forward_spawns
                .get(&forward_spawn_id)
                .is_some_and(|fs| fs.constructed));
        }
        let region_idx = self
            .forward_spawns
            .get(&forward_spawn_id)
            .ok_or_else(|| {
                TerritoryError::RuleViolation(format!("unknown forward spawn {forward_spawn_id}"))
            })?
            .region_idx;
        if !self.can_spawn_in_region(team, region_idx) {
            return Err(TerritoryError::RuleViolation(
                "cannot construct forward spawn in an unowned or cut-off region".to_owned(),
            ));
        }

        let fs = self
            .forward_spawns
            .get_mut(&forward_spawn_id)
            .ok_or_else(|| {
                TerritoryError::RuleViolation(format!("unknown forward spawn {forward_spawn_id}"))
            })?;
        if fs.team != team {
            return Err(TerritoryError::RuleViolation(
                "cannot construct an enemy forward spawn".to_owned(),
            ));
        }
        let was_built = fs.constructed;
        fs.build_progress = (fs.build_progress + delta_pct).clamp(0.0, 100.0);
        fs.health = ((fs.build_progress / 100.0) * fs.max_health as f32)
            .round()
            .max(1.0) as i32;
        if fs.build_progress >= 100.0 {
            fs.constructed = true;
            fs.health = fs.max_health;
        }
        let now_built = fs.constructed;
        if !was_built && now_built {
            self.events.push(TerritoryEvent::ForwardSpawnConstructed {
                forward_spawn_id,
                region_idx,
                team,
            });
            self.mark_discrete_dirty();
        }
        Ok(now_built)
    }

    /// Apply enemy damage (satchel, dynamite, or heavy fire) to a forward spawn.
    ///
    /// Satchel/dynamite (`is_explosive = true`) applies full damage; non-explosive small arms apply
    /// reduced (25%) damage. Returns `true` if the forward spawn was destroyed.
    pub fn damage_forward_spawn(
        &mut self,
        forward_spawn_id: u32,
        attacker_team: EntityTeam,
        raw_damage: i32,
        is_explosive: bool,
    ) -> bool {
        if raw_damage <= 0 {
            return false;
        }
        let Some(fs) = self.forward_spawns.get_mut(&forward_spawn_id) else {
            return false;
        };
        if !attacker_team.is_enemy_of(fs.team) {
            return false;
        }
        let effective = if is_explosive {
            raw_damage
        } else {
            (raw_damage / 4).max(1)
        };
        fs.health = fs.health.saturating_sub(effective);
        if fs.health <= 0 {
            let removed = self.forward_spawns.remove(&forward_spawn_id);
            if let Some(removed) = removed {
                self.events.push(TerritoryEvent::ForwardSpawnDestroyed {
                    forward_spawn_id: removed.id,
                    region_idx: removed.region_idx,
                    team: removed.team,
                });
                self.mark_discrete_dirty();
            }
            return true;
        }
        false
    }

    /// Place a temporary squad rally point for `leader_client_num`'s fireteam.
    pub fn place_squad_rally_point(
        &mut self,
        leader_client_num: i32,
        origin: Vec3,
        yaw_deg: f32,
        server_time_ms: i32,
        players: &[PlayerPresence],
    ) -> Result<u16, TerritoryError> {
        let ft = self
            .fireteams
            .fireteam_of(leader_client_num)
            .ok_or_else(|| {
                TerritoryError::RuleViolation(format!(
                    "client {leader_client_num} is not in a fireteam"
                ))
            })?;
        if ft.leader_client_num != leader_client_num {
            return Err(TerritoryError::RuleViolation(
                "only the fireteam leader can place a squad rally point".to_owned(),
            ));
        }
        let fireteam_id = ft.id;
        let team = ft.team;

        if let Some(&last_ms) = self.fireteams.last_rally_placed_ms.get(&fireteam_id)
            && i64::from(server_time_ms) - i64::from(last_ms)
                < i64::from(self.config.rally_cooldown_ms)
        {
            return Err(TerritoryError::RuleViolation(
                "squad rally point is still on cooldown".to_owned(),
            ));
        }

        let region_idx = self.region_at_position(origin);
        if let Some(r_idx) = region_idx
            && let Some(hq_team) = self.regions[r_idx].hq_team
            && hq_team.is_enemy_of(team)
        {
            return Err(TerritoryError::RuleViolation(
                "cannot place a squad rally point inside enemy HQ".to_owned(),
            ));
        }

        if has_living_enemy_within(origin, team, self.config.rally_enemy_block_radius, players) {
            return Err(TerritoryError::RuleViolation(
                "cannot place squad rally point while enemies are nearby".to_owned(),
            ));
        }

        self.fireteams
            .last_rally_placed_ms
            .insert(fireteam_id, server_time_ms);
        self.rally_points.insert(
            fireteam_id,
            SquadRallyPoint {
                fireteam_id,
                team,
                leader_client_num,
                origin,
                yaw_deg,
                region_idx,
                placed_at_ms: server_time_ms,
                expires_at_ms: server_time_ms.saturating_add(self.config.rally_lifetime_ms),
                remaining_spawns: self.config.rally_max_spawns,
                health: self.config.rally_max_health.max(1),
                enemy_blocked: false,
            },
        );
        self.events
            .push(TerritoryEvent::RallyPointPlaced { fireteam_id, team });
        self.mark_discrete_dirty();
        Ok(fireteam_id)
    }

    /// Consume one spawn use from a fireteam's rally point if it is active and not enemy-blocked.
    pub fn consume_rally_spawn(
        &mut self,
        client_num: i32,
        server_time_ms: i32,
    ) -> Option<SpawnOption> {
        let ft = self.fireteams.fireteam_of(client_num)?;
        let ft_id = ft.id;
        let rally = self.rally_points.get_mut(&ft_id)?;
        if rally.enemy_blocked
            || rally.remaining_spawns == 0
            || server_time_ms >= rally.expires_at_ms
        {
            return None;
        }
        rally.remaining_spawns -= 1;
        let option = SpawnOption {
            kind: SpawnOptionKind::SquadRally { fireteam_id: ft_id },
            origin: rally.origin,
            yaw_deg: rally.yaw_deg,
        };
        if rally.remaining_spawns == 0 {
            let team = rally.team;
            self.rally_points.remove(&ft_id);
            self.events.push(TerritoryEvent::RallyPointRemoved {
                fireteam_id: ft_id,
                team,
            });
            self.mark_discrete_dirty();
        }
        Some(option)
    }

    /// Apply enemy damage to a squad rally point. Returns `true` if destroyed.
    pub fn damage_rally_point(
        &mut self,
        fireteam_id: u16,
        attacker_team: EntityTeam,
        damage: i32,
    ) -> bool {
        if damage <= 0 {
            return false;
        }
        let Some(rally) = self.rally_points.get_mut(&fireteam_id) else {
            return false;
        };
        if !attacker_team.is_enemy_of(rally.team) {
            return false;
        }
        rally.health = rally.health.saturating_sub(damage);
        if rally.health <= 0 {
            let team = rally.team;
            self.rally_points.remove(&fireteam_id);
            self.events
                .push(TerritoryEvent::RallyPointRemoved { fireteam_id, team });
            self.mark_discrete_dirty();
            return true;
        }
        false
    }

    /// Return cached per-team base spawn options (permanent spawns in friendly supplied regions +
    /// constructed forward spawns in friendly supplied regions), recomputed at most once per
    /// `(revision, team)` (#132).
    #[must_use]
    pub fn team_base_spawns(&mut self, team: EntityTeam) -> &[SpawnOption] {
        let slot = match team {
            EntityTeam::Axis => 0,
            EntityTeam::Allies => 1,
            EntityTeam::Neutral => return &[],
        };
        if self.cached_base_spawns_rev[slot] != self.revision {
            collect_team_base_spawns_into(
                &self.regions,
                &self.forward_spawns,
                team,
                &mut self.cached_base_spawns[slot],
            );
            self.cached_base_spawns_rev[slot] = self.revision;
        }
        &self.cached_base_spawns[slot]
    }

    /// Zero-allocation `O(1)` lookup of `client_num`'s active, unblocked fireteam rally spawn at
    /// `server_time_ms` (#132).
    #[must_use]
    pub fn active_rally_spawn_for_player(
        &self,
        client_num: i32,
        team: EntityTeam,
        server_time_ms: i32,
    ) -> Option<SpawnOption> {
        if team == EntityTeam::Neutral {
            return None;
        }
        let ft = self.fireteams.fireteam_of(client_num)?;
        if ft.team != team {
            return None;
        }
        let rally = self.rally_points.get(&ft.id)?;
        if rally.enemy_blocked
            || rally.remaining_spawns == 0
            || server_time_ms >= rally.expires_at_ms
        {
            return None;
        }
        Some(SpawnOption {
            kind: SpawnOptionKind::SquadRally { fireteam_id: ft.id },
            origin: rally.origin,
            yaw_deg: rally.yaw_deg,
        })
    }

    /// Resolve a client's [`TerritoryClientSync`] (HQ supply status + preferred respawn override)
    /// using the per-revision cached [`Self::team_base_spawns`] slice and `O(1)` rally lookup —
    /// zero heap allocations per player (#132).
    #[must_use]
    pub fn resolve_client_sync_cached(
        &mut self,
        client_num: i32,
        team: EntityTeam,
        origin: Vec3,
        server_time_ms: i32,
        selected_spawn: Option<TerritorySpawnChoice>,
    ) -> TerritoryClientSync {
        let supplied = if team == EntityTeam::Neutral {
            false
        } else if let Some(r_idx) = self.region_at_position(origin) {
            let region = &self.regions[r_idx];
            region.owner == team && region.supplied
        } else {
            true
        };
        let rally_opt = self.active_rally_spawn_for_player(client_num, team, server_time_ms);
        let base = self.team_base_spawns(team);
        let preferred_opt = match selected_spawn {
            Some(TerritorySpawnChoice::Region(r_idx)) => base
                .iter()
                .copied()
                .find(|opt| {
                    matches!(
                        opt.kind,
                        SpawnOptionKind::RegionSpawn { region_idx } if region_idx == r_idx
                    )
                })
                .or_else(|| base.first().copied())
                .or(rally_opt),
            Some(TerritorySpawnChoice::ForwardSpawn(fs_id)) => base
                .iter()
                .copied()
                .find(|opt| {
                    matches!(
                        opt.kind,
                        SpawnOptionKind::ForwardSpawn {
                            forward_spawn_id, ..
                        } if forward_spawn_id == fs_id
                    )
                })
                .or_else(|| base.first().copied())
                .or(rally_opt),
            Some(TerritorySpawnChoice::SquadRally) => rally_opt.or_else(|| base.first().copied()),
            None => base.first().copied().or(rally_opt),
        };
        let preferred_spawn = preferred_opt.map(|opt| {
            let is_rally = matches!(opt.kind, SpawnOptionKind::SquadRally { .. });
            (opt.origin, opt.yaw_deg, is_rally)
        });
        TerritoryClientSync {
            supplied,
            preferred_spawn,
        }
    }

    /// List all currently valid spawn options for `client_num` on `team` at `server_time_ms`:
    /// - permanent region spawns in friendly **supplied** regions (cut-off regions excluded),
    /// - constructed forward spawns in friendly **supplied** regions, and
    /// - the player's own fireteam rally point (when active and not enemy-blocked).
    #[must_use]
    pub fn available_spawns_for_player(
        &self,
        client_num: i32,
        team: EntityTeam,
        server_time_ms: i32,
    ) -> Vec<SpawnOption> {
        if team == EntityTeam::Neutral {
            return Vec::new();
        }
        let mut out = Vec::new();
        collect_team_base_spawns_into(&self.regions, &self.forward_spawns, team, &mut out);
        if let Some(rally) = self.active_rally_spawn_for_player(client_num, team, server_time_ms) {
            out.push(rally);
        }
        out
    }

    /// Encode the full territory state into deterministic Protocol 84 / `EtGoldNative` reserved
    /// configstrings (`943..960`).
    ///
    /// Unused slots in the reserved range are emitted as empty strings `""` so incremental
    /// configstring updates cleanly clear stale chunks on map transitions or shrinking lists.
    #[must_use]
    pub fn encode_configstrings(&self, _server_time_ms: i32) -> Vec<(u16, String)> {
        let mut out = Vec::with_capacity(
            1 + MAX_TERRITORY_REGION_SLOTS
                + MAX_TERRITORY_LINK_SLOTS
                + MAX_TERRITORY_CAPPOINT_SLOTS,
        );

        let active_front = self
            .active_front_index()
            .and_then(|idx| i32::try_from(idx).ok())
            .unwrap_or(-1);
        let winner_code = self
            .outcome
            .and_then(|o| o.winner)
            .map(team_to_wire)
            .unwrap_or(0);
        let hold_pct = self.dominance_hold_pct();

        let meta = format!(
            "v={};m={};rc={};lc={};at={};lt={};as={};ls={};af={};w={};wh={}:{}",
            TERRITORY_WIRE_VERSION,
            self.mode.wire_id(),
            self.regions.len(),
            self.links.len(),
            self.axis_tickets(),
            self.allies_tickets(),
            self.axis_score,
            self.allies_score,
            active_front,
            winner_code,
            team_to_wire(self.dominance_hold_team),
            hold_pct,
        );
        out.push((CS_TERRITORY_META, meta));

        // Pack region records into `CS_TERRITORY_REGIONS_BASE..+MAX_TERRITORY_REGION_SLOTS`.
        let region_records: Vec<String> = self
            .regions
            .iter()
            .map(|r| self.encode_region_record(r))
            .collect();
        let region_chunks = pack_delimited_chunks(
            &region_records,
            '|',
            MAX_TERRITORY_REGION_SLOTS,
            MAX_TERRITORY_CONFIGSTRING_BYTES,
        );
        for (slot, payload) in region_chunks.into_iter().enumerate() {
            out.push((CS_TERRITORY_REGIONS_BASE + slot as u16, payload));
        }

        // Pack undirected link index pairs into `CS_TERRITORY_LINKS_BASE` slots.
        let link_records: Vec<String> = self
            .links
            .iter()
            .map(|&(a, b)| format!("{a}-{b}"))
            .collect();
        let link_chunks = pack_delimited_chunks(
            &link_records,
            ',',
            MAX_TERRITORY_LINK_SLOTS,
            MAX_TERRITORY_CONFIGSTRING_BYTES,
        );
        for (slot, payload) in link_chunks.into_iter().enumerate() {
            out.push((CS_TERRITORY_LINKS_BASE + slot as u16, payload));
        }

        // Pack time-based capture-point telemetry into `CS_TERRITORY_CAPPOINTS_BASE..`.
        let mut cap_records = Vec::new();
        for region in &self.regions {
            for pt in &region.capture_points {
                let rate10 = encode_rate10(pt.rate_pct_per_sec);
                let stamp = pt.last_update_ms;
                cap_records.push(format!(
                    "{},{},{},{},{},{},{},{},{},{},{},{}",
                    region.index,
                    pt.point_index,
                    sanitize_wire_field(&pt.name, 16),
                    team_to_wire(pt.owner),
                    team_to_wire(pt.capturing_team),
                    pt.progress_pct(),
                    rate10,
                    stamp,
                    pt.origin.x.round() as i32,
                    pt.origin.y.round() as i32,
                    pt.origin.z.round() as i32,
                    pt.capture_radius.round().clamp(1.0, f32::from(u16::MAX)) as u16,
                ));
            }
        }
        let cap_chunks = pack_delimited_chunks(
            &cap_records,
            '|',
            MAX_TERRITORY_CAPPOINT_SLOTS,
            MAX_TERRITORY_CONFIGSTRING_BYTES,
        );
        for (slot, payload) in cap_chunks.into_iter().enumerate() {
            out.push((CS_TERRITORY_CAPPOINTS_BASE + slot as u16, payload));
        }

        out
    }

    fn encode_region_record(&self, region: &TerritoryRegionState) -> String {
        let mut flags = 0u8;
        if region.hq_team == Some(EntityTeam::Axis) {
            flags |= REGION_FLAG_HQ_AXIS;
        }
        if region.hq_team == Some(EntityTeam::Allies) {
            flags |= REGION_FLAG_HQ_ALLIES;
        }
        if region.owner != EntityTeam::Neutral && !region.supplied {
            flags |= REGION_FLAG_CUT_OFF;
        }
        if region.contested {
            flags |= REGION_FLAG_CONTESTED;
        }
        if self
            .forward_spawns
            .values()
            .any(|fs| fs.constructed && fs.region_idx == region.index)
        {
            flags |= REGION_FLAG_FORWARD_SPAWN;
        }
        if self
            .rally_points
            .values()
            .any(|r| !r.enemy_blocked && r.region_idx == Some(region.index))
        {
            flags |= REGION_FLAG_RALLY_POINT;
        }
        if self.can_team_capture_region(EntityTeam::Axis, region.index) {
            flags |= REGION_FLAG_ATTACKABLE_AXIS;
        }
        if self.can_team_capture_region(EntityTeam::Allies, region.index) {
            flags |= REGION_FLAG_ATTACKABLE_ALLIES;
        }

        let (cap_team, progress_pct) = region.summary_progress();
        let center = region.center();
        let half = region.half_extents_xy();
        let (pa, pl, pt) = region.point_ownership_counts();
        let ext_flags = if region.active {
            0
        } else {
            REGION_EXT_FLAG_INACTIVE
        };

        format!(
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            region.index,
            sanitize_wire_field(&region.id, 32),
            sanitize_wire_field(&region.name, 40),
            team_to_wire(region.owner),
            team_to_wire(cap_team),
            progress_pct,
            flags,
            center.x.round() as i32,
            center.y.round() as i32,
            center.z.round() as i32,
            half[0].round() as i32,
            half[1].round() as i32,
            pa,
            pl,
            pt,
            ext_flags,
        )
    }

    /// Recompute `supplied` on every region using BFS rooted at each team's HQ region(s).
    /// Returns `true` if any region's `supplied` flag changed.
    fn recompute_supply(&mut self, emit_events: bool) -> bool {
        let prev_supplied: Vec<(EntityTeam, bool)> =
            self.regions.iter().map(|r| (r.owner, r.supplied)).collect();

        if self.mode == TerritoryMode::Conquest {
            let mut any_changed = false;
            for region in &mut self.regions {
                let new_sup = region.owner != EntityTeam::Neutral;
                if region.supplied != new_sup {
                    any_changed = true;
                }
                region.supplied = new_sup;
            }
            return any_changed;
        }

        let mut supplied = vec![false; self.regions.len()];
        for team in [EntityTeam::Axis, EntityTeam::Allies] {
            let mut queue = VecDeque::new();
            for region in &self.regions {
                if region.hq_team == Some(team) && region.owner == team {
                    supplied[region.index] = true;
                    queue.push_back(region.index);
                }
            }
            while let Some(cur) = queue.pop_front() {
                for &nbr in &self.regions[cur].neighbors {
                    if !supplied[nbr] && self.regions[nbr].owner == team {
                        supplied[nbr] = true;
                        queue.push_back(nbr);
                    }
                }
            }
        }

        let mut any_changed = false;
        for (idx, region) in self.regions.iter_mut().enumerate() {
            let new_sup = region.owner != EntityTeam::Neutral && supplied[idx];
            if region.supplied != new_sup {
                any_changed = true;
            }
            region.supplied = new_sup;
            if emit_events {
                let (prev_owner, prev_sup) = prev_supplied[idx];
                if region.owner != EntityTeam::Neutral && prev_owner == region.owner {
                    if prev_sup && !new_sup {
                        self.events.push(TerritoryEvent::RegionCutOff {
                            region_idx: idx,
                            team: region.owner,
                        });
                    } else if !prev_sup && new_sup {
                        self.events.push(TerritoryEvent::RegionReconnected {
                            region_idx: idx,
                            team: region.owner,
                        });
                    }
                }
            }
        }
        any_changed
    }

    fn is_frontline_attackable(&self, team: EntityTeam, region_idx: usize) -> bool {
        let Some(pos) = self.frontline_chain.iter().position(|&r| r == region_idx) else {
            return false;
        };
        let chain_len = self.frontline_chain.len();
        if chain_len == 0 {
            return false;
        }

        // If any neutral sector exists in the chain, find the frontier closest to `team`.
        let has_neutral = self
            .frontline_chain
            .iter()
            .any(|&r| self.regions[r].owner == EntityTeam::Neutral);

        let adjacent_supplied_friendly = |p: usize| -> bool {
            let check_left = p > 0 && {
                let left = self.frontline_chain[p - 1];
                self.regions[left].owner == team && self.regions[left].supplied
            };
            let check_right = p + 1 < chain_len && {
                let right = self.frontline_chain[p + 1];
                self.regions[right].owner == team && self.regions[right].supplied
            };
            check_left || check_right
        };

        if !adjacent_supplied_friendly(pos) {
            return false;
        }

        if has_neutral {
            // Only neutral sector(s) directly touching the team's supplied frontier can be taken
            // before pushing into opposing territory.
            self.regions[region_idx].owner == EntityTeam::Neutral
        } else {
            // Opposing sectors touching the team's supplied frontier form the active front.
            self.regions[region_idx].owner != team
        }
    }

    fn update_rally_points(&mut self, server_time_ms: i32, players: &[PlayerPresence]) -> bool {
        let mut to_remove = Vec::new();
        let mut any_changed = false;
        for (&ft_id, rally) in &mut self.rally_points {
            if server_time_ms >= rally.expires_at_ms || rally.remaining_spawns == 0 {
                to_remove.push((ft_id, rally.team));
                continue;
            }
            if has_living_enemy_within(
                rally.origin,
                rally.team,
                self.config.rally_overrun_radius,
                players,
            ) {
                to_remove.push((ft_id, rally.team));
                continue;
            }
            let blocked = has_living_enemy_within(
                rally.origin,
                rally.team,
                self.config.rally_enemy_block_radius,
                players,
            );
            if rally.enemy_blocked != blocked {
                rally.enemy_blocked = blocked;
                any_changed = true;
            }
        }
        for (ft_id, team) in to_remove {
            self.rally_points.remove(&ft_id);
            self.events.push(TerritoryEvent::RallyPointRemoved {
                fireteam_id: ft_id,
                team,
            });
            any_changed = true;
        }
        any_changed
    }

    fn destroy_forward_spawns_in_region_not_owned_by(
        &mut self,
        region_idx: usize,
        new_owner: EntityTeam,
    ) {
        let victim_ids: Vec<(u32, EntityTeam)> = self
            .forward_spawns
            .values()
            .filter(|fs| fs.region_idx == region_idx && fs.team != new_owner)
            .map(|fs| (fs.id, fs.team))
            .collect();
        for (id, team) in victim_ids {
            self.forward_spawns.remove(&id);
            self.events.push(TerritoryEvent::ForwardSpawnDestroyed {
                forward_spawn_id: id,
                region_idx,
                team,
            });
        }
    }

    fn count_non_hq_regions(&self) -> (usize, usize, usize) {
        let mut axis = 0usize;
        let mut allies = 0usize;
        let mut total = 0usize;
        for region in &self.regions {
            if region.hq_team.is_some() || !region.active {
                continue;
            }
            total += 1;
            match region.owner {
                EntityTeam::Axis => axis += 1,
                EntityTeam::Allies => allies += 1,
                EntityTeam::Neutral => {}
            }
        }
        (axis, allies, total)
    }

    fn check_ticket_victory(&mut self) -> bool {
        if self.axis_tickets <= 0.0 && self.allies_tickets <= 0.0 {
            self.finish_match(MatchOutcome {
                winner: None,
                reason: WinReason::TicketsExhausted,
            });
            return true;
        }
        if self.axis_tickets <= 0.0 {
            self.finish_match(MatchOutcome {
                winner: Some(EntityTeam::Allies),
                reason: WinReason::TicketsExhausted,
            });
            return true;
        }
        if self.allies_tickets <= 0.0 {
            self.finish_match(MatchOutcome {
                winner: Some(EntityTeam::Axis),
                reason: WinReason::TicketsExhausted,
            });
            return true;
        }
        false
    }

    fn resolve_time_limit_winner(&self) -> Option<EntityTeam> {
        if self.mode == TerritoryMode::Conquest {
            let at = self.axis_tickets();
            let lt = self.allies_tickets();
            if at != lt {
                return Some(if at > lt {
                    EntityTeam::Axis
                } else {
                    EntityTeam::Allies
                });
            }
        }

        let (axis_non_hq, allies_non_hq, _) = self.count_non_hq_regions();
        if axis_non_hq != allies_non_hq {
            return Some(if axis_non_hq > allies_non_hq {
                EntityTeam::Axis
            } else {
                EntityTeam::Allies
            });
        }

        let axis_supplied = self
            .regions
            .iter()
            .filter(|r| r.owner == EntityTeam::Axis && r.supplied)
            .count();
        let allies_supplied = self
            .regions
            .iter()
            .filter(|r| r.owner == EntityTeam::Allies && r.supplied)
            .count();
        if axis_supplied != allies_supplied {
            return Some(if axis_supplied > allies_supplied {
                EntityTeam::Axis
            } else {
                EntityTeam::Allies
            });
        }

        if self.axis_score != self.allies_score {
            return Some(if self.axis_score > self.allies_score {
                EntityTeam::Axis
            } else {
                EntityTeam::Allies
            });
        }

        None
    }

    #[inline]
    fn mark_discrete_dirty(&mut self) {
        self.revision = self.revision.saturating_add(1);
        self.discrete_dirty = true;
    }

    #[inline]
    fn mark_smooth_dirty(&mut self) {
        self.revision = self.revision.saturating_add(1);
        self.smooth_dirty = true;
    }

    fn dominance_hold_pct(&self) -> u8 {
        if self.dominance_hold_team != EntityTeam::Neutral
            && self.config.dominance_hold_duration_ms > 0
        {
            ((self.dominance_hold_ms as f32 / self.config.dominance_hold_duration_ms as f32)
                * 100.0)
                .round()
                .clamp(0.0, 100.0) as u8
        } else {
            0
        }
    }

    fn finish_match(&mut self, outcome: MatchOutcome) {
        if self.outcome.is_none() {
            self.outcome = Some(outcome);
            self.events.push(TerritoryEvent::MatchEnded(outcome));
            self.mark_discrete_dirty();
        }
    }
}

#[inline]
fn encode_rate10(rate_pct_per_sec: f32) -> i16 {
    (rate_pct_per_sec * 10.0)
        .round()
        .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
}

fn collect_team_base_spawns_into(
    regions: &[TerritoryRegionState],
    forward_spawns: &BTreeMap<u32, ForwardSpawnState>,
    team: EntityTeam,
    out: &mut Vec<SpawnOption>,
) {
    out.clear();
    if team == EntityTeam::Neutral {
        return;
    }
    for region in regions {
        if region.owner != team || !region.supplied {
            continue;
        }
        for sp in &region.spawns {
            // Neutral forward spawns need the region's command post (S2).
            if sp.preferred_team == EntityTeam::Neutral && !region.forward_spawns_open {
                continue;
            }
            if sp.preferred_team == EntityTeam::Neutral || sp.preferred_team == team {
                out.push(SpawnOption {
                    kind: SpawnOptionKind::RegionSpawn {
                        region_idx: region.index,
                    },
                    origin: sp.origin,
                    yaw_deg: sp.yaw_deg,
                });
            }
        }
    }

    for fs in forward_spawns.values() {
        if fs.constructed
            && fs.team == team
            && regions
                .get(fs.region_idx)
                .is_some_and(|r| r.owner == team && r.supplied)
        {
            out.push(SpawnOption {
                kind: SpawnOptionKind::ForwardSpawn {
                    forward_spawn_id: fs.id,
                    region_idx: fs.region_idx,
                },
                origin: fs.origin,
                yaw_deg: fs.yaw_deg,
            });
        }
    }
}

struct CaptureStepInput {
    axis_count: u16,
    allies_count: u16,
    axis_can_attack: bool,
    allies_can_attack: bool,
    dt_sec: f32,
    server_time_ms: i32,
}

struct CaptureStepOutput {
    new_owner: EntityTeam,
    contested: bool,
}

fn step_capture_point(
    pt: &mut CapturePointState,
    config: &TerritoryConfig,
    input: CaptureStepInput,
) -> CaptureStepOutput {
    pt.axis_present = input.axis_count;
    pt.allies_present = input.allies_count;
    pt.last_update_ms = input.server_time_ms;

    let both_present = input.axis_count > 0 && input.allies_count > 0;
    let diff = i32::from(input.axis_count) - i32::from(input.allies_count);

    if diff == 0 {
        // Equal living non-idle counts stall capture completely.
        if both_present {
            pt.contested = true;
            pt.rate_pct_per_sec = 0.0;
            return CaptureStepOutput {
                new_owner: pt.owner,
                contested: true,
            };
        }
        // Empty point: gently recover partially decapped owned point toward 100%.
        if pt.owner != EntityTeam::Neutral
            && pt.progress < 100.0
            && config.idle_recovery_rate_pct_per_sec > 0.0
        {
            pt.progress =
                (pt.progress + config.idle_recovery_rate_pct_per_sec * input.dt_sec).min(100.0);
            pt.capturing_team = pt.owner;
            pt.rate_pct_per_sec = if pt.progress < 100.0 {
                config.idle_recovery_rate_pct_per_sec
            } else {
                0.0
            };
        } else {
            pt.rate_pct_per_sec = 0.0;
        }
        pt.contested = pt.owner != EntityTeam::Neutral && pt.progress < 100.0;
        return CaptureStepOutput {
            new_owner: pt.owner,
            contested: pt.contested,
        };
    }

    let dom = if diff > 0 {
        EntityTeam::Axis
    } else {
        EntityTeam::Allies
    };
    let can_dom_act = match dom {
        EntityTeam::Axis => input.axis_can_attack,
        EntityTeam::Allies => input.allies_can_attack,
        EntityTeam::Neutral => false,
    };

    if !can_dom_act {
        pt.rate_pct_per_sec = 0.0;
        pt.contested = both_present;
        return CaptureStepOutput {
            new_owner: pt.owner,
            contested: pt.contested,
        };
    }

    let max_adv = u32::from(config.max_capture_advantage.max(1));
    let advantage = diff.unsigned_abs().min(max_adv) as u16;
    let rate = (config.base_capture_rate_pct_per_sec
        + f32::from(advantage.saturating_sub(1)) * config.extra_player_rate_pct_per_sec)
        .min(config.max_capture_rate_pct_per_sec)
        .max(0.0);
    let delta = rate * input.dt_sec;

    if pt.owner == dom {
        // Defending / restoring own point back to 100%.
        pt.capturing_team = dom;
        if pt.progress < 100.0 {
            pt.progress = (pt.progress + delta).min(100.0);
            pt.rate_pct_per_sec = if pt.progress < 100.0 { rate } else { 0.0 };
        } else {
            pt.rate_pct_per_sec = 0.0;
        }
        pt.contested = both_present || pt.progress < 100.0;
    } else if pt.owner != EntityTeam::Neutral {
        // Enemy holds point: decap from 100 -> 0, then neutralize and begin capture.
        if pt.progress > delta {
            pt.progress -= delta;
            pt.capturing_team = pt.owner;
            pt.rate_pct_per_sec = -rate;
        } else {
            let overflow = delta - pt.progress;
            pt.owner = EntityTeam::Neutral;
            pt.capturing_team = dom;
            pt.progress = overflow.min(100.0);
            if pt.progress >= 100.0 {
                pt.owner = dom;
                pt.rate_pct_per_sec = 0.0;
            } else {
                pt.rate_pct_per_sec = rate;
            }
        }
        pt.contested = pt.owner != dom || both_present;
    } else {
        // Neutral point: drain opposing partial progress first, then climb to 100%.
        if pt.capturing_team != EntityTeam::Neutral && pt.capturing_team != dom && pt.progress > 0.0
        {
            if pt.progress > delta {
                pt.progress -= delta;
                pt.rate_pct_per_sec = -rate;
            } else {
                let overflow = delta - pt.progress;
                pt.capturing_team = dom;
                pt.progress = overflow.min(100.0);
                if pt.progress >= 100.0 {
                    pt.owner = dom;
                    pt.rate_pct_per_sec = 0.0;
                } else {
                    pt.rate_pct_per_sec = rate;
                }
            }
        } else {
            pt.capturing_team = dom;
            pt.progress = (pt.progress + delta).min(100.0);
            if pt.progress >= 100.0 {
                pt.owner = dom;
                pt.rate_pct_per_sec = 0.0;
            } else {
                pt.rate_pct_per_sec = rate;
            }
        }
        pt.contested = pt.owner == EntityTeam::Neutral || both_present;
    }

    CaptureStepOutput {
        new_owner: pt.owner,
        contested: pt.contested,
    }
}

fn evaluate_region_owner(
    region: &TerritoryRegionState,
    rule: RegionCaptureRule,
    axis_can_attack: bool,
    allies_can_attack: bool,
) -> Option<EntityTeam> {
    let total = region.capture_points.len();
    if total == 0 {
        return None;
    }
    let axis_owned = region
        .capture_points
        .iter()
        .filter(|p| p.owner == EntityTeam::Axis)
        .count();
    let allies_owned = region
        .capture_points
        .iter()
        .filter(|p| p.owner == EntityTeam::Allies)
        .count();

    let qualifies = |owned: usize| -> bool {
        match rule {
            RegionCaptureRule::Majority => owned * 2 > total,
            RegionCaptureRule::AllPoints => owned == total,
        }
    };

    if qualifies(axis_owned) && (axis_can_attack || region.owner == EntityTeam::Axis) {
        Some(EntityTeam::Axis)
    } else if qualifies(allies_owned) && (allies_can_attack || region.owner == EntityTeam::Allies) {
        Some(EntityTeam::Allies)
    } else {
        None
    }
}

fn count_qualifying_players(
    pt: &CapturePointState,
    players: &[PlayerPresence],
    server_time_ms: i32,
    idle_timeout_ms: i32,
) -> (u16, u16) {
    let mut axis = 0u16;
    let mut allies = 0u16;
    for p in players {
        if !p.counts_for_capture(server_time_ms, idle_timeout_ms) {
            continue;
        }
        if !pt.contains_point(p.origin) {
            continue;
        }
        match p.team {
            EntityTeam::Axis => axis = axis.saturating_add(1),
            EntityTeam::Allies => allies = allies.saturating_add(1),
            EntityTeam::Neutral => {}
        }
    }
    (axis, allies)
}

fn has_living_enemy_within(
    origin: Vec3,
    team: EntityTeam,
    radius: f32,
    players: &[PlayerPresence],
) -> bool {
    if !radius.is_finite() || radius <= 0.0 {
        return false;
    }
    let r_sq = radius * radius;
    players.iter().any(|p| {
        p.alive
            && p.team.is_enemy_of(team)
            && p.origin.is_finite()
            && p.origin.distance_squared(origin) <= r_sq
    })
}

fn build_frontline_chain(
    regions: &[TerritoryRegionState],
    axis_hq: usize,
    allies_hq: usize,
) -> Vec<usize> {
    // Shortest path from Axis HQ to Allies HQ over the authored links; fall back to dense index
    // order if the graph is not connected.
    let mut prev: Vec<Option<usize>> = vec![None; regions.len()];
    let mut visited = vec![false; regions.len()];
    let mut queue = VecDeque::new();
    visited[axis_hq] = true;
    queue.push_back(axis_hq);

    while let Some(cur) = queue.pop_front() {
        if cur == allies_hq {
            break;
        }
        for &nbr in &regions[cur].neighbors {
            if !visited[nbr] {
                visited[nbr] = true;
                prev[nbr] = Some(cur);
                queue.push_back(nbr);
            }
        }
    }

    if visited[allies_hq] {
        let mut path = Vec::new();
        let mut cur = Some(allies_hq);
        while let Some(node) = cur {
            path.push(node);
            cur = prev[node];
        }
        path.reverse();
        return path;
    }

    (0..regions.len()).collect()
}

fn validate_active_team(team: EntityTeam) -> Result<(), TerritoryError> {
    if matches!(team, EntityTeam::Axis | EntityTeam::Allies) {
        Ok(())
    } else {
        Err(TerritoryError::InvalidTeam)
    }
}

fn validate_client_slot(client_num: i32) -> Result<(), TerritoryError> {
    if client_num >= 0 && (client_num as usize) < NATIVE_MAX_CLIENTS {
        Ok(())
    } else {
        Err(TerritoryError::InvalidClient(client_num))
    }
}

/// Convert [`EntityTeam`] into the shared Protocol 84 / territory wire team integer (`0/1/2`).
#[must_use]
pub const fn team_to_wire(team: EntityTeam) -> u8 {
    match team {
        EntityTeam::Neutral => 0,
        EntityTeam::Axis => 1,
        EntityTeam::Allies => 2,
    }
}

/// Decode a wire team integer (`0/1/2`) back into [`EntityTeam`].
#[must_use]
pub const fn team_from_wire(code: u8) -> EntityTeam {
    match code {
        1 => EntityTeam::Axis,
        2 => EntityTeam::Allies,
        _ => EntityTeam::Neutral,
    }
}

fn sanitize_wire_field(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|c| !matches!(c, ',' | '|' | ';' | '"' | '\\' | '\r' | '\n') && !c.is_control())
        .take(max_chars)
        .collect()
}

fn pack_delimited_chunks(
    records: &[String],
    sep: char,
    slot_count: usize,
    max_bytes_per_slot: usize,
) -> Vec<String> {
    let mut slots = vec![String::new(); slot_count];
    if slot_count == 0 {
        return slots;
    }
    let mut slot_idx = 0usize;
    for rec in records {
        if rec.len() > max_bytes_per_slot {
            continue;
        }
        let needed = if slots[slot_idx].is_empty() {
            rec.len()
        } else {
            rec.len() + 1
        };
        if slots[slot_idx].len() + needed > max_bytes_per_slot {
            slot_idx += 1;
            if slot_idx >= slot_count {
                break;
            }
        }
        if !slots[slot_idx].is_empty() {
            slots[slot_idx].push(sep);
        }
        slots[slot_idx].push_str(rec);
    }
    slots
}

fn parse_hq_team_opt(raw: Option<&str>) -> Option<EntityTeam> {
    let s = raw?.trim();
    if s.eq_ignore_ascii_case("axis") {
        Some(EntityTeam::Axis)
    } else if s.eq_ignore_ascii_case("allies") {
        Some(EntityTeam::Allies)
    } else {
        None
    }
}

fn parse_vec3(raw: &str) -> Option<Vec3> {
    let mut parts = raw.split_whitespace();
    let x = parts.next()?.parse::<f32>().ok()?;
    let y = parts.next()?.parse::<f32>().ok()?;
    let z = parts.next()?.parse::<f32>().ok()?;
    if parts.next().is_some() || !x.is_finite() || !y.is_finite() || !z.is_finite() {
        return None;
    }
    Some(Vec3::new(x, y, z))
}

/// Parse an entity's optional `min_players` key (`0` when absent; invalid values warn and fall
/// back to `0`).
fn parse_min_players(ent: &BTreeMap<String, String>, classname: &str) -> u16 {
    let Some(raw) = ent.get("min_players").map(|s| s.trim()) else {
        return 0;
    };
    if raw.is_empty() {
        return 0;
    }
    match raw.parse::<u32>() {
        Ok(v) => u16::try_from(v).unwrap_or(u16::MAX),
        Err(_) => {
            tracing::warn!(classname, value = raw, "invalid min_players; treating as 0");
            0
        }
    }
}

/// Region ownership as seen on the territory wire (decoded from [`CS_TERRITORY_REGIONS_BASE`]),
/// for game hosts that only see configstrings (vehicle pads, objectives).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerritoryWireRegion {
    /// Region identifier (`region_id`, sanitized to 32 chars).
    pub id: String,
    /// Current owner.
    pub owner: EntityTeam,
    /// `false` when disabled by the small-population layout ([`REGION_EXT_FLAG_INACTIVE`]).
    pub active: bool,
}

/// Decode region ids, owners and active flags from the territory region configstrings.
///
/// `get_configstring` is queried for `CS_TERRITORY_REGIONS_BASE..+MAX_TERRITORY_REGION_SLOTS`.
/// Malformed records are skipped; `out` is cleared first and holds at most
/// [`MAX_EGW_TERRITORIES`] entries.
pub fn decode_wire_regions(
    mut get_configstring: impl FnMut(u16) -> String,
    out: &mut Vec<TerritoryWireRegion>,
) {
    out.clear();
    for slot in 0..MAX_TERRITORY_REGION_SLOTS {
        let raw = get_configstring(CS_TERRITORY_REGIONS_BASE + slot as u16);
        for record in raw.split('|') {
            if out.len() >= MAX_EGW_TERRITORIES {
                return;
            }
            let mut parts = record.split(',');
            let (Some(_index), Some(id), Some(_name), Some(owner)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let id = id.trim();
            let Ok(owner) = owner.trim().parse::<u8>() else {
                continue;
            };
            if id.is_empty() {
                continue;
            }
            // Fields 5..=15 are legacy; field 16 (optional) carries the extended flags.
            let ext = parts
                .nth(11)
                .and_then(|s| s.trim().parse::<u8>().ok())
                .unwrap_or(0);
            out.push(TerritoryWireRegion {
                id: id.to_owned(),
                owner: team_from_wire(owner),
                active: ext & REGION_EXT_FLAG_INACTIVE == 0,
            });
        }
    }
}

fn point_in_aabb(pos: Vec3, mins: Vec3, maxs: Vec3) -> bool {
    pos.is_finite()
        && pos.x >= mins.x
        && pos.x <= maxs.x
        && pos.y >= mins.y
        && pos.y <= maxs.y
        && pos.z >= mins.z
        && pos.z <= maxs.z
}

fn parse_entity_maps(entity_string: &str) -> Vec<BTreeMap<String, String>> {
    let tokens = tokenize_entity_string(entity_string);
    let mut entities = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if tokens[i] != "{" {
            i += 1;
            continue;
        }
        i += 1;
        let mut map = BTreeMap::new();
        while i < tokens.len() && tokens[i] != "}" {
            let key = tokens[i].clone();
            i += 1;
            if i < tokens.len() && tokens[i] != "}" {
                let val = tokens[i].clone();
                i += 1;
                map.insert(key, val);
            }
        }
        if i < tokens.len() && tokens[i] == "}" {
            i += 1;
        }
        if !map.is_empty() {
            entities.push(map);
        }
    }
    entities
}

/// Decoded header metadata from [`CS_TERRITORY_META`] for server/tool verification and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerritoryWireMeta {
    /// Wire schema version (must equal [`TERRITORY_WIRE_VERSION`]).
    pub version: u8,
    /// Active territory mode preset.
    pub mode: TerritoryMode,
    /// Declared region count.
    pub region_count: usize,
    /// Declared undirected link count.
    pub link_count: usize,
    /// Axis Conquest tickets.
    pub axis_tickets: u32,
    /// Allies Conquest tickets.
    pub allies_tickets: u32,
    /// Axis match score.
    pub axis_score: u32,
    /// Allies match score.
    pub allies_score: u32,
    /// Active Frontline sector index (`None` when `-1`).
    pub active_front: Option<usize>,
    /// Winning team (`None` while match is active or tied).
    pub winner: Option<EntityTeam>,
    /// Dominance hold team (`EntityTeam::Neutral` if none).
    pub hold_team: EntityTeam,
    /// Dominance hold progress (`0..=100`).
    pub hold_pct: u8,
}

/// Parse a [`CS_TERRITORY_META`] payload string back into [`TerritoryWireMeta`].
#[must_use]
pub fn parse_territory_meta_wire(raw: &str) -> Option<TerritoryWireMeta> {
    let mut version = 0u8;
    let mut mode = None;
    let mut region_count = 0usize;
    let mut link_count = 0usize;
    let mut axis_tickets = 0u32;
    let mut allies_tickets = 0u32;
    let mut axis_score = 0u32;
    let mut allies_score = 0u32;
    let mut active_front = None;
    let mut winner = None;
    let mut hold_team = EntityTeam::Neutral;
    let mut hold_pct = 0u8;

    for pair in raw.split(';') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        match k {
            "v" => version = v.parse().ok()?,
            "m" => mode = TerritoryMode::from_wire_id(v.parse().ok()?),
            "rc" => region_count = v.parse().ok()?,
            "lc" => link_count = v.parse().ok()?,
            "at" => axis_tickets = v.parse().ok()?,
            "lt" => allies_tickets = v.parse().ok()?,
            "as" => axis_score = v.parse().ok()?,
            "ls" => allies_score = v.parse().ok()?,
            "af" => {
                let idx: i32 = v.parse().ok()?;
                active_front = usize::try_from(idx).ok();
            }
            "w" => {
                let team = team_from_wire(v.parse().ok()?);
                winner = (team != EntityTeam::Neutral).then_some(team);
            }
            "wh" => {
                if let Some((t_str, p_str)) = v.split_once(':') {
                    hold_team = team_from_wire(t_str.parse().ok()?);
                    hold_pct = p_str.parse::<u8>().ok()?.min(100);
                }
            }
            _ => {}
        }
    }

    if version != TERRITORY_WIRE_VERSION {
        return None;
    }

    Some(TerritoryWireMeta {
        version,
        mode: mode?,
        region_count,
        link_count,
        axis_tickets,
        allies_tickets,
        axis_score,
        allies_score,
        active_front,
        winner,
        hold_team,
        hold_pct,
    })
}

/// Helper to build a [`TerritoryRegionDef`] directly from an [`EgwTerritoryRegion`].
#[must_use]
pub fn region_def_from_egw(region: &EgwTerritoryRegion) -> TerritoryRegionDef {
    let hq_team = parse_hq_team_opt(region.is_hq_team.as_deref());
    TerritoryRegionDef {
        id: region.id.clone(),
        name: region.name.clone(),
        mins: Vec3::from_array(region.mins),
        maxs: Vec3::from_array(region.maxs),
        hq_team,
        initial_owner: hq_team.unwrap_or(EntityTeam::Neutral),
        capture_points: Vec::new(),
        spawns: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use etgold_bsp::EGW_FORMAT_VERSION;

    use super::*;

    fn make_region(
        id: &str,
        name: &str,
        cx: f32,
        cy: f32,
        hq_team: Option<EntityTeam>,
        initial_owner: EntityTeam,
        point_names: &[&str],
    ) -> TerritoryRegionDef {
        let mins = Vec3::new(cx - 512.0, cy - 512.0, -64.0);
        let maxs = Vec3::new(cx + 512.0, cy + 512.0, 256.0);
        let capture_points = point_names
            .iter()
            .enumerate()
            .map(|(i, &pname)| {
                let offset = (i as f32) * 200.0;
                CapturePointDef::spherical(pname, Vec3::new(cx + offset, cy, 32.0), 128.0)
            })
            .collect();
        TerritoryRegionDef {
            id: id.to_owned(),
            name: name.to_owned(),
            mins,
            maxs,
            hq_team,
            initial_owner,
            capture_points,
            spawns: vec![RegionSpawnPoint {
                origin: Vec3::new(cx, cy - 256.0, 32.0),
                yaw_deg: 0.0,
                preferred_team: EntityTeam::Neutral,
            }],
        }
    }

    fn player(
        client_num: i32,
        team: EntityTeam,
        origin: Vec3,
        alive: bool,
        last_input_ms: i32,
    ) -> PlayerPresence {
        PlayerPresence {
            client_num,
            team,
            origin,
            alive,
            last_input_ms,
        }
    }

    #[test]
    fn territory_lattice_adjacency_and_hq_cutoff_bfs() {
        // Linear + branch lattice:
        // axis_hq(0) -- bridge(1) -- hill(2) -- bunker(3) -- allies_hq(4)
        let regions = vec![
            make_region(
                "axis_hq",
                "Axis HQ",
                -4000.0,
                0.0,
                Some(EntityTeam::Axis),
                EntityTeam::Axis,
                &["HQ"],
            ),
            make_region(
                "bridge",
                "Bridge",
                -2000.0,
                0.0,
                None,
                EntityTeam::Axis,
                &["A"],
            ),
            make_region(
                "hill",
                "Radar Hill",
                0.0,
                0.0,
                None,
                EntityTeam::Axis,
                &["A"],
            ),
            make_region(
                "bunker",
                "East Bunker",
                2000.0,
                0.0,
                None,
                EntityTeam::Allies,
                &["A"],
            ),
            make_region(
                "allies_hq",
                "Allies HQ",
                4000.0,
                0.0,
                Some(EntityTeam::Allies),
                EntityTeam::Allies,
                &["HQ"],
            ),
        ];
        let links = vec![
            ("axis_hq".to_owned(), "bridge".to_owned()),
            ("bridge".to_owned(), "hill".to_owned()),
            ("hill".to_owned(), "bunker".to_owned()),
            ("bunker".to_owned(), "allies_hq".to_owned()),
            // Side link allowing Allies to flank directly into bridge!
            ("bunker".to_owned(), "bridge".to_owned()),
        ];

        let cfg = TerritoryConfig {
            base_capture_rate_pct_per_sec: 50.0,
            max_capture_rate_pct_per_sec: 50.0,
            dominance_hold_fraction: 0.0,
            ..Default::default()
        };
        let mut engine =
            TerritoryEngine::new(TerritoryMode::Territory, cfg, regions, links).expect("init");

        // Initially all Axis regions (0, 1, 2) are supplied.
        assert!(engine.can_spawn_in_region(EntityTeam::Axis, 1));
        assert!(engine.can_spawn_in_region(EntityTeam::Axis, 2));
        assert!(engine.can_resupply_in_region(EntityTeam::Axis, 2));

        // Allies cannot attack axis_hq directly (not linked to bunker).
        assert!(!engine.can_team_capture_region(EntityTeam::Allies, 0));
        // Allies CAN attack bridge via the bunker--bridge flank link.
        assert!(engine.can_team_capture_region(EntityTeam::Allies, 1));

        // One living active Allied player captures bridge (decap 100->0 in 2s, cap 0->100 in 2s).
        let cap_pos = Vec3::new(-2000.0, 0.0, 32.0);
        for step in 1..=5 {
            let now = step * 1000;
            let p = [player(0, EntityTeam::Allies, cap_pos, true, now)];
            engine.tick(now, 1000, &p);
        }

        assert_eq!(engine.regions()[1].owner, EntityTeam::Allies);
        assert!(engine.regions()[1].supplied);

        // Hill (2) is still Axis-owned, but now DISCONNECTED from Axis HQ (0)!
        assert_eq!(engine.regions()[2].owner, EntityTeam::Axis);
        assert!(!engine.regions()[2].supplied);
        assert!(!engine.can_spawn_in_region(EntityTeam::Axis, 2));
        assert!(!engine.can_resupply_in_region(EntityTeam::Axis, 2));

        let events = engine.drain_events();
        assert!(events.iter().any(|e| matches!(
            e,
            TerritoryEvent::RegionCutOff {
                region_idx: 2,
                team: EntityTeam::Axis
            }
        )));

        // Axis cannot use the cut-off hill (2) to attack bunker (3)!
        assert!(!engine.can_team_capture_region(EntityTeam::Axis, 3));

        // Axis recaptures bridge (1) from axis_hq (0), reconnecting hill (2) to supply!
        for step in 6..=10 {
            let now = step * 1000;
            let p = [player(1, EntityTeam::Axis, cap_pos, true, now)];
            engine.tick(now, 1000, &p);
        }
        assert_eq!(engine.regions()[1].owner, EntityTeam::Axis);
        assert!(engine.regions()[2].supplied);
        assert!(engine.can_spawn_in_region(EntityTeam::Axis, 2));
        assert!(engine.can_resupply_in_region(EntityTeam::Axis, 2));
        let reconnect_events = engine.drain_events();
        assert!(reconnect_events.iter().any(|e| matches!(
            e,
            TerritoryEvent::RegionReconnected {
                region_idx: 2,
                team: EntityTeam::Axis
            }
        )));
    }

    #[test]
    fn non_idle_living_capture_scaling_and_multipoint_rules() {
        let regions = vec![
            make_region(
                "axis_hq",
                "Axis HQ",
                -2000.0,
                0.0,
                Some(EntityTeam::Axis),
                EntityTeam::Axis,
                &["HQ"],
            ),
            make_region(
                "town",
                "Town Center",
                0.0,
                0.0,
                None,
                EntityTeam::Neutral,
                &["A", "B", "C"],
            ),
            make_region(
                "allies_hq",
                "Allies HQ",
                2000.0,
                0.0,
                Some(EntityTeam::Allies),
                EntityTeam::Allies,
                &["HQ"],
            ),
        ];
        let links = vec![
            ("axis_hq".to_owned(), "town".to_owned()),
            ("town".to_owned(), "allies_hq".to_owned()),
        ];

        let cfg = TerritoryConfig {
            base_capture_rate_pct_per_sec: 10.0,
            extra_player_rate_pct_per_sec: 5.0,
            max_capture_advantage: 3,
            max_capture_rate_pct_per_sec: 20.0,
            idle_timeout_ms: 10_000,
            multi_point_rule: RegionCaptureRule::Majority,
            dominance_hold_fraction: 0.0,
            ..Default::default()
        };
        let mut engine =
            TerritoryEngine::new(TerritoryMode::Territory, cfg, regions, links).expect("init");

        let pt_a = Vec3::new(0.0, 0.0, 32.0);
        let pt_b = Vec3::new(200.0, 0.0, 32.0);

        // Idle player (last_input_ms = 0 at t = 20_000), dead player, and spectator must NOT count.
        let non_qualifying = [
            player(0, EntityTeam::Axis, pt_a, true, 0),
            player(1, EntityTeam::Axis, pt_a, false, 20_000),
            player(2, EntityTeam::Neutral, pt_a, true, 20_000),
        ];
        engine.tick(20_000, 1000, &non_qualifying);
        assert_eq!(engine.regions()[1].capture_points[0].progress_pct(), 0);

        // Equal living non-idle counts (1 Axis vs 1 Allies) must stall progress and mark contested.
        let equal_fight = [
            player(0, EntityTeam::Axis, pt_a, true, 21_000),
            player(1, EntityTeam::Allies, pt_a, true, 21_000),
        ];
        engine.tick(21_000, 1000, &equal_fight);
        assert_eq!(engine.regions()[1].capture_points[0].progress_pct(), 0);
        assert!(engine.regions()[1].capture_points[0].contested);

        // 4 Axis vs 1 Allies -> net +3 (hits max_capture_advantage = 3 -> 10 + 2*5 = 20%/sec).
        let axis_push = [
            player(0, EntityTeam::Axis, pt_a, true, 22_000),
            player(1, EntityTeam::Axis, pt_a, true, 22_000),
            player(2, EntityTeam::Axis, pt_a, true, 22_000),
            player(3, EntityTeam::Axis, pt_a, true, 22_000),
            player(4, EntityTeam::Allies, pt_a, true, 22_000),
        ];
        engine.tick(22_000, 1000, &axis_push);
        assert_eq!(engine.regions()[1].capture_points[0].progress_pct(), 20);

        // Capture point A and point B (2 of 3 points = majority -> region flips to Axis!).
        for step in 1..=5 {
            let now = 22_000 + step * 1000;
            let p = [
                player(0, EntityTeam::Axis, pt_a, true, now),
                player(1, EntityTeam::Axis, pt_a, true, now),
                player(2, EntityTeam::Axis, pt_a, true, now),
                player(3, EntityTeam::Axis, pt_b, true, now),
                player(4, EntityTeam::Axis, pt_b, true, now),
                player(5, EntityTeam::Axis, pt_b, true, now),
            ];
            engine.tick(now, 1000, &p);
        }
        assert_eq!(
            engine.regions()[1].capture_points[0].owner,
            EntityTeam::Axis
        );
        assert_eq!(
            engine.regions()[1].capture_points[1].owner,
            EntityTeam::Axis
        );
        assert_eq!(
            engine.regions()[1].capture_points[2].owner,
            EntityTeam::Neutral
        );
        assert_eq!(engine.regions()[1].owner, EntityTeam::Axis);
    }

    #[test]
    fn frontline_linear_progression_and_hq_capture_win() {
        let regions = vec![
            make_region(
                "s0",
                "Axis Base",
                -3000.0,
                0.0,
                Some(EntityTeam::Axis),
                EntityTeam::Axis,
                &["HQ"],
            ),
            make_region(
                "s1",
                "West Ridge",
                -1000.0,
                0.0,
                None,
                EntityTeam::Neutral,
                &["A"],
            ),
            make_region(
                "s2",
                "East Ridge",
                1000.0,
                0.0,
                None,
                EntityTeam::Allies,
                &["A"],
            ),
            make_region(
                "s3",
                "Allies Base",
                3000.0,
                0.0,
                Some(EntityTeam::Allies),
                EntityTeam::Allies,
                &["HQ"],
            ),
        ];
        let links = vec![
            ("s0".to_owned(), "s1".to_owned()),
            ("s1".to_owned(), "s2".to_owned()),
            ("s2".to_owned(), "s3".to_owned()),
        ];

        let cfg = TerritoryConfig {
            base_capture_rate_pct_per_sec: 100.0,
            max_capture_rate_pct_per_sec: 100.0,
            dominance_hold_fraction: 0.0,
            ..Default::default()
        };
        let mut engine =
            TerritoryEngine::new(TerritoryMode::Frontline, cfg, regions, links).expect("init");

        assert_eq!(engine.frontline_chain(), &[0, 1, 2, 3]);
        assert_eq!(engine.active_front_index(), Some(1));
        assert!(engine.can_team_capture_region(EntityTeam::Axis, 1));
        assert!(!engine.can_team_capture_region(EntityTeam::Axis, 2));
        assert!(!engine.can_team_capture_region(EntityTeam::Axis, 3));

        // Axis takes neutral front s1 (1s at 100%/s).
        engine.tick(
            1000,
            1000,
            &[player(
                0,
                EntityTeam::Axis,
                Vec3::new(-1000.0, 0.0, 32.0),
                true,
                1000,
            )],
        );
        assert_eq!(engine.regions()[1].owner, EntityTeam::Axis);
        // Front moves to s2; s3 is still locked behind the front!
        assert!(engine.can_team_capture_region(EntityTeam::Axis, 2));
        assert!(!engine.can_team_capture_region(EntityTeam::Axis, 3));

        // Axis pushes through s2 (2s: 1s decap + 1s cap).
        for step in 2..=3 {
            let now = step * 1000;
            engine.tick(
                now,
                1000,
                &[player(
                    0,
                    EntityTeam::Axis,
                    Vec3::new(1000.0, 0.0, 32.0),
                    true,
                    now,
                )],
            );
        }
        assert_eq!(engine.regions()[2].owner, EntityTeam::Axis);
        assert!(engine.can_team_capture_region(EntityTeam::Axis, 3));

        // Axis captures Allies HQ s3 -> EnemyHqCaptured win!
        for step in 4..=5 {
            let now = step * 1000;
            engine.tick(
                now,
                1000,
                &[player(
                    0,
                    EntityTeam::Axis,
                    Vec3::new(3000.0, 0.0, 32.0),
                    true,
                    now,
                )],
            );
        }
        assert_eq!(
            engine.outcome(),
            Some(MatchOutcome {
                winner: Some(EntityTeam::Axis),
                reason: WinReason::EnemyHqCaptured,
            })
        );
    }

    #[test]
    fn conquest_free_capture_and_ticket_bleed_victory() {
        let regions = vec![
            make_region(
                "axis_hq",
                "Axis HQ",
                -2000.0,
                0.0,
                Some(EntityTeam::Axis),
                EntityTeam::Axis,
                &["HQ"],
            ),
            make_region(
                "north",
                "North Farm",
                0.0,
                1000.0,
                None,
                EntityTeam::Neutral,
                &["A"],
            ),
            make_region(
                "south",
                "South Mill",
                0.0,
                -1000.0,
                None,
                EntityTeam::Neutral,
                &["A"],
            ),
            make_region(
                "allies_hq",
                "Allies HQ",
                2000.0,
                0.0,
                Some(EntityTeam::Allies),
                EntityTeam::Allies,
                &["HQ"],
            ),
        ];

        let cfg = TerritoryConfig {
            base_capture_rate_pct_per_sec: 100.0,
            max_capture_rate_pct_per_sec: 100.0,
            conquest_initial_tickets: 10,
            conquest_bleed_per_region_per_sec: 2.0,
            conquest_ticket_loss_per_death: 2,
            dominance_hold_fraction: 0.0,
            ..Default::default()
        };
        let mut engine =
            TerritoryEngine::new(TerritoryMode::Conquest, cfg, regions, Vec::new()).expect("init");

        // HQs are uncapturable in Conquest; all non-HQ regions are freely attackable without links.
        assert!(!engine.can_team_capture_region(EntityTeam::Axis, 3));
        assert!(!engine.can_team_capture_region(EntityTeam::Allies, 0));
        assert!(engine.can_team_capture_region(EntityTeam::Axis, 1));
        assert!(engine.can_team_capture_region(EntityTeam::Axis, 2));

        // Axis captures both North and South simultaneously.
        engine.tick(
            1000,
            1000,
            &[
                player(
                    0,
                    EntityTeam::Axis,
                    Vec3::new(0.0, 1000.0, 32.0),
                    true,
                    1000,
                ),
                player(
                    1,
                    EntityTeam::Axis,
                    Vec3::new(0.0, -1000.0, 32.0),
                    true,
                    1000,
                ),
            ],
        );
        assert_eq!(engine.regions()[1].owner, EntityTeam::Axis);
        assert_eq!(engine.regions()[2].owner, EntityTeam::Axis);
        // 2-region advantage * 2.0 bleed/s * 1s = 4 tickets bled from Allies (10 -> 6).
        assert_eq!(engine.allies_tickets(), 6);
        assert_eq!(engine.axis_tickets(), 10);

        // One Allied death subtracts 2 more tickets (6 -> 4).
        engine.record_player_death(EntityTeam::Allies);
        assert_eq!(engine.allies_tickets(), 4);

        // One more second bleeds 4 tickets (4 -> 0) -> Axis wins by TicketsExhausted!
        engine.tick(2000, 1000, &[]);
        assert_eq!(engine.allies_tickets(), 0);
        assert_eq!(
            engine.outcome(),
            Some(MatchOutcome {
                winner: Some(EntityTeam::Axis),
                reason: WinReason::TicketsExhausted,
            })
        );
    }

    #[test]
    fn forward_spawn_rally_point_and_128_player_fireteams_lifecycle() {
        let regions = vec![
            make_region(
                "axis_hq",
                "Axis HQ",
                -2000.0,
                0.0,
                Some(EntityTeam::Axis),
                EntityTeam::Axis,
                &["HQ"],
            ),
            make_region("mid", "Midfield", 0.0, 0.0, None, EntityTeam::Axis, &["A"]),
            make_region(
                "allies_hq",
                "Allies HQ",
                2000.0,
                0.0,
                Some(EntityTeam::Allies),
                EntityTeam::Allies,
                &["HQ"],
            ),
        ];
        let links = vec![
            ("axis_hq".to_owned(), "mid".to_owned()),
            ("mid".to_owned(), "allies_hq".to_owned()),
        ];
        let mut engine = TerritoryEngine::new(
            TerritoryMode::Territory,
            TerritoryConfig::default(),
            regions,
            links,
        )
        .expect("init");

        // Non-engineer cannot start a forward spawn.
        assert!(
            engine
                .start_forward_spawn(EntityTeam::Axis, 1, Vec3::new(0.0, 100.0, 32.0), 0.0, false)
                .is_err()
        );

        // Engineer starts and finishes forward spawn in supplied Axis midfield.
        let fs_id = engine
            .start_forward_spawn(EntityTeam::Axis, 1, Vec3::new(0.0, 100.0, 32.0), 90.0, true)
            .expect("engineer starts forward spawn");
        assert!(
            !engine
                .contribute_forward_spawn_build(fs_id, EntityTeam::Axis, true, 60.0)
                .expect("build 60%")
        );
        assert!(
            engine
                .contribute_forward_spawn_build(fs_id, EntityTeam::Axis, true, 50.0)
                .expect("build 100%")
        );

        let spawns = engine.available_spawns_for_player(10, EntityTeam::Axis, 1000);
        assert!(spawns.iter().any(|s| matches!(
            s.kind,
            SpawnOptionKind::ForwardSpawn {
                forward_spawn_id,
                region_idx: 1
            } if forward_spawn_id == fs_id
        )));

        // Enemy satchel destroys the forward spawn.
        assert!(engine.damage_forward_spawn(fs_id, EntityTeam::Allies, 300, true));
        assert!(engine.forward_spawns().is_empty());

        // Expanded fireteams: create all 16 Axis fireteams x 8 players = 128-player scale headroom.
        for sq in 0..MAX_NATIVE_FIRETEAMS_PER_TEAM {
            let leader = (sq * 4) as i32;
            let ft_id = engine
                .fireteams
                .create_fireteam(EntityTeam::Axis, leader, false)
                .expect("create expanded fireteam");
            for offset in 1..4 {
                engine
                    .fireteams
                    .join_fireteam(ft_id, leader + offset, EntityTeam::Axis)
                    .expect("join fireteam");
            }
        }
        assert_eq!(engine.fireteams.count_for_team(EntityTeam::Axis), 16);
        // Client slot 120 (Native 64..128 range) can lead an Allies fireteam cleanly.
        let allies_ft = engine
            .fireteams
            .create_fireteam(EntityTeam::Allies, 120, false)
            .expect("slot 120 fireteam");
        engine
            .fireteams
            .join_fireteam(allies_ft, 127, EntityTeam::Allies)
            .expect("slot 127 joins fireteam");

        // Squad leader places rally point; non-leader is rejected.
        assert!(
            engine
                .place_squad_rally_point(127, Vec3::new(300.0, 0.0, 32.0), 180.0, 5000, &[])
                .is_err()
        );
        engine
            .place_squad_rally_point(120, Vec3::new(300.0, 0.0, 32.0), 180.0, 5000, &[])
            .expect("leader places rally");

        // Cooldown blocks immediate re-placement.
        assert!(
            engine
                .place_squad_rally_point(120, Vec3::new(350.0, 0.0, 32.0), 180.0, 10_000, &[])
                .is_err()
        );

        // Squad member 127 sees the rally spawn when clear.
        assert!(
            engine
                .available_spawns_for_player(127, EntityTeam::Allies, 6000)
                .iter()
                .any(|s| s.kind
                    == SpawnOptionKind::SquadRally {
                        fireteam_id: allies_ft
                    })
        );

        // Enemy within rally_enemy_block_radius (512) blocks spawning.
        let nearby_enemy = [player(
            0,
            EntityTeam::Axis,
            Vec3::new(600.0, 0.0, 32.0),
            true,
            7000,
        )];
        engine.tick(7000, 500, &nearby_enemy);
        assert!(engine.rally_points()[&allies_ft].enemy_blocked);
        assert!(engine.consume_rally_spawn(127, 7000).is_none());

        // Enemy moves within rally_overrun_radius (128) -> rally is overrun and removed!
        let overrun_enemy = [player(
            0,
            EntityTeam::Axis,
            Vec3::new(350.0, 0.0, 32.0),
            true,
            8000,
        )];
        engine.tick(8000, 500, &overrun_enemy);
        assert!(!engine.rally_points().contains_key(&allies_ft));
    }

    #[test]
    fn from_egw_manifest_and_wire_configstrings_stay_within_protocol_budget() {
        let manifest = EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "valley_lattice".to_owned(),
            world_mins: [-4096.0, -4096.0, -256.0],
            world_maxs: [4096.0, 4096.0, 1024.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: concat!(
                "{\n\"classname\" \"territory_capture_point\"\n\"region_id\" \"mid\"\n",
                "\"point_name\" \"A\"\n\"origin\" \"0 0 64\"\n\"radius\" \"200\"\n}\n",
                "{\n\"classname\" \"team_CTF_redspawn\"\n\"origin\" \"-3000 0 32\"\n",
                "\"angle\" \"0\"\n}\n",
            )
            .to_owned(),
            territory_links: vec![
                ("axis_hq".to_owned(), "mid".to_owned()),
                ("mid".to_owned(), "allies_hq".to_owned()),
            ],
            interior_lightmaps: Vec::new(),
            sun: Default::default(),
            probe_volume: None,
            command_map: None,
            tiles: Vec::new(),
            instances: Vec::new(),
            collision_brushes: Vec::new(),
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: vec![
                EgwTerritoryRegion {
                    id: "axis_hq".to_owned(),
                    name: "Axis Base".to_owned(),
                    mins: [-4000.0, -1000.0, -64.0],
                    maxs: [-2000.0, 1000.0, 512.0],
                    is_hq_team: Some("axis".to_owned()),
                },
                EgwTerritoryRegion {
                    id: "mid".to_owned(),
                    name: "Central Bridge".to_owned(),
                    mins: [-1000.0, -1000.0, -64.0],
                    maxs: [1000.0, 1000.0, 512.0],
                    is_hq_team: None,
                },
                EgwTerritoryRegion {
                    id: "allies_hq".to_owned(),
                    name: "Allies Base".to_owned(),
                    mins: [2000.0, -1000.0, -64.0],
                    maxs: [4000.0, 1000.0, 512.0],
                    is_hq_team: Some("allies".to_owned()),
                },
            ],
            materials: Vec::new(),
            grass_layers: Vec::new(),
        };

        let engine = TerritoryEngine::from_egw_manifest(
            &manifest,
            TerritoryMode::Territory,
            TerritoryConfig::default(),
        )
        .expect("load from EgwManifest");

        assert_eq!(engine.regions().len(), 3);
        assert_eq!(engine.regions()[0].spawns.len(), 1);
        assert_eq!(engine.regions()[1].capture_points.len(), 1);
        assert!((engine.regions()[1].capture_points[0].capture_radius - 200.0).abs() < 1e-4);

        let configstrings = engine.encode_configstrings(12_345);
        assert_eq!(
            configstrings.len(),
            1 + MAX_TERRITORY_REGION_SLOTS
                + MAX_TERRITORY_LINK_SLOTS
                + MAX_TERRITORY_CAPPOINT_SLOTS
        );
        for (slot, payload) in &configstrings {
            assert!(
                (*slot >= CS_TERRITORY_META) && (*slot < CS_PLAYERS_EXT),
                "slot {slot} out of reserved range"
            );
            assert!(
                payload.len() <= MAX_TERRITORY_CONFIGSTRING_BYTES,
                "slot {slot} exceeded budget: {} bytes",
                payload.len()
            );
        }
        let parsed_meta =
            parse_territory_meta_wire(&configstrings[0].1).expect("meta wire must parse");
        assert_eq!(parsed_meta.version, TERRITORY_WIRE_VERSION);
        assert_eq!(parsed_meta.mode, TerritoryMode::Territory);
        assert_eq!(parsed_meta.region_count, 3);
        assert_eq!(parsed_meta.link_count, 2);
        assert_eq!(parsed_meta.winner, None);
        assert!(configstrings[1].1.contains("axis_hq,Axis Base,1,1,100,"));
        assert_eq!(configstrings[1 + MAX_TERRITORY_REGION_SLOTS].1, "0-1,1-2");
    }

    #[test]
    fn all_points_rule_and_timelimit_win_condition() {
        let regions = vec![
            make_region(
                "axis_hq",
                "Axis HQ",
                -2000.0,
                0.0,
                Some(EntityTeam::Axis),
                EntityTeam::Axis,
                &["HQ"],
            ),
            make_region(
                "fort",
                "Hill Fort",
                0.0,
                0.0,
                None,
                EntityTeam::Neutral,
                &["A", "B"],
            ),
            make_region(
                "allies_hq",
                "Allies HQ",
                2000.0,
                0.0,
                Some(EntityTeam::Allies),
                EntityTeam::Allies,
                &["HQ"],
            ),
        ];
        let links = vec![
            ("axis_hq".to_owned(), "fort".to_owned()),
            ("fort".to_owned(), "allies_hq".to_owned()),
        ];

        let cfg = TerritoryConfig {
            base_capture_rate_pct_per_sec: 100.0,
            max_capture_rate_pct_per_sec: 100.0,
            multi_point_rule: RegionCaptureRule::AllPoints,
            dominance_hold_fraction: 0.0,
            time_limit_ms: 3000,
            ..Default::default()
        };
        let mut engine =
            TerritoryEngine::new(TerritoryMode::Territory, cfg, regions, links).expect("init");

        // Capturing only A does NOT flip fort under AllPoints.
        engine.tick(
            1000,
            1000,
            &[player(
                0,
                EntityTeam::Axis,
                Vec3::new(0.0, 0.0, 32.0),
                true,
                1000,
            )],
        );
        assert_eq!(
            engine.regions()[1].capture_points[0].owner,
            EntityTeam::Axis
        );
        assert_eq!(engine.regions()[1].owner, EntityTeam::Neutral);

        // Capturing B as well flips fort to Axis!
        engine.tick(
            2000,
            1000,
            &[player(
                0,
                EntityTeam::Axis,
                Vec3::new(200.0, 0.0, 32.0),
                true,
                2000,
            )],
        );
        assert_eq!(engine.regions()[1].owner, EntityTeam::Axis);

        // Reaching timelimit (3000 ms) awards TimeLimit victory to Axis (1 non-HQ region vs 0).
        engine.tick(3000, 1000, &[]);
        assert_eq!(
            engine.outcome(),
            Some(MatchOutcome {
                winner: Some(EntityTeam::Axis),
                reason: WinReason::TimeLimit,
            })
        );
    }

    #[test]
    fn revision_and_dirty_configstrings_skip_idle_ticks_and_throttle_smooth_capture() {
        let regions = vec![
            make_region(
                "axis_hq",
                "Axis HQ",
                -2000.0,
                0.0,
                Some(EntityTeam::Axis),
                EntityTeam::Axis,
                &["HQ"],
            ),
            make_region(
                "mid",
                "Town Square",
                0.0,
                0.0,
                None,
                EntityTeam::Neutral,
                &["A"],
            ),
            make_region(
                "allies_hq",
                "Allies HQ",
                2000.0,
                0.0,
                Some(EntityTeam::Allies),
                EntityTeam::Allies,
                &["HQ"],
            ),
        ];
        let links = vec![
            ("axis_hq".to_owned(), "mid".to_owned()),
            ("mid".to_owned(), "allies_hq".to_owned()),
        ];
        let cfg = TerritoryConfig {
            base_capture_rate_pct_per_sec: 20.0,
            max_capture_rate_pct_per_sec: 20.0,
            dominance_hold_fraction: 0.0,
            time_limit_ms: 0,
            ..Default::default()
        };
        let mut engine =
            TerritoryEngine::new(TerritoryMode::Territory, cfg, regions, links).expect("init");

        let rev0 = engine.revision();
        assert!(engine.encode_configstrings_if_dirty(0, 250).is_some());

        // Steady idle ticks must not bump revision or rebuild configstrings.
        for step in 1..=5 {
            let t = step * 50;
            engine.tick(t, 50, &[]);
            assert_eq!(engine.revision(), rev0);
            assert!(engine.encode_configstrings_if_dirty(t, 250).is_none());
        }

        // First capture tick changes rate & capturing_team -> discrete immediate flush.
        let cap_player = [player(
            0,
            EntityTeam::Axis,
            Vec3::new(0.0, 0.0, 32.0),
            true,
            300,
        )];
        engine.tick(300, 50, &cap_player);
        assert!(engine.revision() > rev0);
        assert!(engine.encode_configstrings_if_dirty(300, 250).is_some());

        // Subsequent smooth progress ticks (< 250 ms) bump revision but stay throttled.
        for t in [350, 400, 450, 500] {
            let before = engine.revision();
            engine.tick(t, 50, &cap_player);
            assert!(engine.revision() > before);
            assert!(engine.encode_configstrings_if_dirty(t, 250).is_none());
        }

        // Reaching min_smooth_interval_ms (550 - 300 == 250 ms) flushes smooth updates.
        engine.tick(550, 50, &cap_player);
        assert!(engine.encode_configstrings_if_dirty(550, 250).is_some());
    }

    #[test]
    fn discrete_territory_changes_flush_configstrings_immediately() {
        let regions = vec![
            make_region(
                "axis_hq",
                "Axis HQ",
                -3000.0,
                0.0,
                Some(EntityTeam::Axis),
                EntityTeam::Axis,
                &["HQ"],
            ),
            make_region(
                "bridge",
                "Bridge",
                -1000.0,
                0.0,
                None,
                EntityTeam::Axis,
                &["A"],
            ),
            make_region(
                "outpost",
                "Outpost",
                1000.0,
                0.0,
                None,
                EntityTeam::Axis,
                &["A"],
            ),
            make_region(
                "allies_hq",
                "Allies HQ",
                3000.0,
                0.0,
                Some(EntityTeam::Allies),
                EntityTeam::Allies,
                &["HQ"],
            ),
        ];
        let links = vec![
            ("axis_hq".to_owned(), "bridge".to_owned()),
            ("bridge".to_owned(), "outpost".to_owned()),
            ("outpost".to_owned(), "allies_hq".to_owned()),
        ];
        let mut engine = TerritoryEngine::new(
            TerritoryMode::Territory,
            TerritoryConfig::default(),
            regions,
            links,
        )
        .expect("init");
        assert!(engine.encode_configstrings_if_dirty(1000, 250).is_some());

        // Forward spawn construction flushes immediately (< 250 ms).
        let fs_id = engine
            .start_forward_spawn(EntityTeam::Axis, 2, Vec3::new(1000.0, 0.0, 32.0), 0.0, true)
            .expect("start fs");
        assert!(
            engine
                .contribute_forward_spawn_build(fs_id, EntityTeam::Axis, true, 100.0)
                .unwrap()
        );
        assert!(engine.encode_configstrings_if_dirty(1050, 250).is_some());

        // Squad rally placement flushes immediately (< 250 ms).
        let _ = engine
            .fireteams
            .create_fireteam(EntityTeam::Axis, 0, false)
            .expect("create fireteam");
        engine
            .place_squad_rally_point(0, Vec3::new(-1000.0, 0.0, 32.0), 0.0, 1100, &[])
            .expect("place rally");
        assert!(engine.encode_configstrings_if_dirty(1100, 250).is_some());

        // Ownership flip + HQ supply cut-off flushes immediately (< 250 ms).
        engine
            .set_region_owner(1, EntityTeam::Allies)
            .expect("flip bridge");
        assert!(engine.encode_configstrings_if_dirty(1150, 250).is_some());
        assert!(engine.encode_configstrings_if_dirty(1200, 250).is_none());
    }

    #[test]
    fn team_base_spawns_cache_matches_available_spawns_and_invalidates_on_revision() {
        let regions = vec![
            make_region(
                "axis_hq",
                "Axis HQ",
                -3000.0,
                0.0,
                Some(EntityTeam::Axis),
                EntityTeam::Axis,
                &["HQ"],
            ),
            make_region(
                "bridge",
                "Bridge",
                -1000.0,
                0.0,
                None,
                EntityTeam::Axis,
                &["A"],
            ),
            make_region(
                "outpost",
                "Outpost",
                1000.0,
                0.0,
                None,
                EntityTeam::Axis,
                &["A"],
            ),
            make_region(
                "allies_hq",
                "Allies HQ",
                3000.0,
                0.0,
                Some(EntityTeam::Allies),
                EntityTeam::Allies,
                &["HQ"],
            ),
        ];
        let links = vec![
            ("axis_hq".to_owned(), "bridge".to_owned()),
            ("bridge".to_owned(), "outpost".to_owned()),
            ("outpost".to_owned(), "allies_hq".to_owned()),
        ];
        let mut engine = TerritoryEngine::new(
            TerritoryMode::Territory,
            TerritoryConfig::default(),
            regions,
            links,
        )
        .expect("init");

        assert!(engine.team_base_spawns(EntityTeam::Neutral).is_empty());
        let expected0 = engine.available_spawns_for_player(0, EntityTeam::Axis, 1000);
        assert_eq!(
            engine.team_base_spawns(EntityTeam::Axis),
            expected0.as_slice()
        );

        // Construct forward spawn -> revision bumps -> cache invalidates and matches live query.
        let rev_before = engine.revision();
        let fs_id = engine
            .start_forward_spawn(
                EntityTeam::Axis,
                2,
                Vec3::new(1040.0, 0.0, 32.0),
                90.0,
                true,
            )
            .expect("start fs");
        assert!(
            engine
                .contribute_forward_spawn_build(fs_id, EntityTeam::Axis, true, 100.0)
                .unwrap()
        );
        assert!(engine.revision() > rev_before);
        let expected1 = engine.available_spawns_for_player(0, EntityTeam::Axis, 1100);
        assert_eq!(
            engine.team_base_spawns(EntityTeam::Axis),
            expected1.as_slice()
        );
        assert_eq!(expected1.len(), 4);

        // Cut off outpost by flipping bridge -> cache drops bridge, outpost, and forward spawn.
        engine
            .set_region_owner(1, EntityTeam::Allies)
            .expect("flip bridge");
        let expected2 = engine.available_spawns_for_player(0, EntityTeam::Axis, 1200);
        assert_eq!(
            engine.team_base_spawns(EntityTeam::Axis),
            expected2.as_slice()
        );
        assert_eq!(expected2.len(), 1);
    }

    #[test]
    fn resolve_client_sync_cached_matches_selection_fallback_and_supply_rules() {
        let regions = vec![
            make_region(
                "axis_hq",
                "Axis HQ",
                -3000.0,
                0.0,
                Some(EntityTeam::Axis),
                EntityTeam::Axis,
                &["HQ"],
            ),
            make_region(
                "bridge",
                "Bridge",
                -1000.0,
                0.0,
                None,
                EntityTeam::Axis,
                &["A"],
            ),
            make_region(
                "outpost",
                "Outpost",
                1000.0,
                0.0,
                None,
                EntityTeam::Axis,
                &["A"],
            ),
            make_region(
                "allies_hq",
                "Allies HQ",
                3000.0,
                0.0,
                Some(EntityTeam::Allies),
                EntityTeam::Allies,
                &["HQ"],
            ),
        ];
        let links = vec![
            ("axis_hq".to_owned(), "bridge".to_owned()),
            ("bridge".to_owned(), "outpost".to_owned()),
            ("outpost".to_owned(), "allies_hq".to_owned()),
        ];
        let mut engine = TerritoryEngine::new(
            TerritoryMode::Territory,
            TerritoryConfig::default(),
            regions,
            links,
        )
        .expect("init");

        let fs_pos = Vec3::new(1040.0, 0.0, 32.0);
        let fs_id = engine
            .start_forward_spawn(EntityTeam::Axis, 2, fs_pos, 45.0, true)
            .expect("start fs");
        assert!(
            engine
                .contribute_forward_spawn_build(fs_id, EntityTeam::Axis, true, 100.0)
                .unwrap()
        );

        let rally_pos = Vec3::new(-960.0, 0.0, 32.0);
        let _ = engine
            .fireteams
            .create_fireteam(EntityTeam::Axis, 0, false)
            .expect("create fireteam");
        engine
            .place_squad_rally_point(0, rally_pos, 180.0, 1000, &[])
            .expect("place rally");

        let fs_sync = engine.resolve_client_sync_cached(
            0,
            EntityTeam::Axis,
            Vec3::new(1000.0, 0.0, 32.0),
            1050,
            Some(TerritorySpawnChoice::ForwardSpawn(fs_id)),
        );
        assert!(fs_sync.supplied);
        assert_eq!(fs_sync.preferred_spawn, Some((fs_pos, 45.0, false)));

        let rally_sync = engine.resolve_client_sync_cached(
            0,
            EntityTeam::Axis,
            Vec3::new(-1000.0, 0.0, 32.0),
            1050,
            Some(TerritorySpawnChoice::SquadRally),
        );
        assert!(rally_sync.supplied);
        assert_eq!(rally_sync.preferred_spawn, Some((rally_pos, 180.0, true)));

        // Cut off outpost -> standing inside outpost is unsupplied and forward spawn falls back to
        // Axis HQ.
        engine
            .set_region_owner(1, EntityTeam::Allies)
            .expect("cut off outpost");
        let cutoff_sync = engine.resolve_client_sync_cached(
            0,
            EntityTeam::Axis,
            Vec3::new(1000.0, 0.0, 32.0),
            1100,
            Some(TerritorySpawnChoice::ForwardSpawn(fs_id)),
        );
        assert!(!cutoff_sync.supplied);
        assert_eq!(
            cutoff_sync.preferred_spawn,
            Some((Vec3::new(-3000.0, -256.0, 32.0), 0.0, false))
        );

        let spec_sync =
            engine.resolve_client_sync_cached(1, EntityTeam::Neutral, Vec3::ZERO, 1100, None);
        assert!(!spec_sync.supplied);
        assert_eq!(spec_sync.preferred_spawn, None);
    }
}
