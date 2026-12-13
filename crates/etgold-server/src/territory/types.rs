//! Core types, errors, configuration, and region/point runtime state for Territory modes.

use etgold_net::NATIVE_MAX_CLIENTS;
use glam::Vec3;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::interest::EntityTeam;

/// Default capture-point spherical radius (Quake units) when no brush AABB is present.
pub const DEFAULT_CAPTURE_POINT_RADIUS: f32 = 256.0;
/// Default vertical half-height tolerance (Quake units) for spherical capture-point radius checks.
pub const DEFAULT_CAPTURE_POINT_HEIGHT: f32 = 160.0;

/// Errors returned while constructing or mutating a [`super::TerritoryEngine`].
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TerritoryError {
    /// Map has no territory regions or exceeds [`etgold_bsp::MAX_EGW_TERRITORIES`].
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

/// Rule determining when a multi-point region changes ownership.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RegionCaptureRule {
    /// Owning strictly more than half of the region's capture points (`owned * 2 > total`) flips
    /// the region.
    #[default]
    Majority,
    /// A team must own every capture point in the region before the region flips.
    AllPoints,
}

/// Tunable match rules for [`super::TerritoryEngine`].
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
    /// Starting tickets per team in [`super::TerritoryMode::Conquest`].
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

/// Static blueprint for constructing a region in [`super::TerritoryEngine::new`].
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
    /// [`super::TerritoryEngine::set_region_spawn_gate`]). Team-specific spawns are never gated.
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

/// Snapshot of a player's spatial & activity state supplied to [`super::TerritoryEngine::tick`].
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
    RegionSpawn { region_idx: usize },
    /// Active engineer-constructed forward spawn in a friendly supplied region.
    ForwardSpawn {
        forward_spawn_id: u32,
        region_idx: usize,
    },
    /// Active, unblocked squad rally point belonging to the player's fireteam.
    SquadRally { fireteam_id: u16 },
}

/// Concrete spawn location returned by [`super::TerritoryEngine::available_spawns_for_player`].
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
/// per-team base spawns and the player's own active fireteam rally point.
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
/// [`crate::game_abi::GameEngineBridge`] without string encoding/parsing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerritoryClientSync {
    /// `true` when the player is inside an HQ-supplied friendly region (or outside all regions).
    /// Cut-off regions set this to `false` to disable resupply.
    pub supplied: bool,
    /// Resolved respawn override `(origin, yaw_deg, is_squad_rally)` in native Z-up Quake units.
    pub preferred_spawn: Option<(Vec3, f32, bool)>,
}

/// Typed event emitted by an in-process game host to the server's territory engine via
/// [`crate::game_abi::GameEngineBridge::push_territory_host_event`].
#[derive(Debug, Clone, PartialEq)]
pub enum TerritoryHostEvent {
    /// Client consumed a squad rally spawn charge on respawn.
    RallyConsumed { client_num: i32 },
    /// Client suffered a combat death (counts toward Conquest ticket loss).
    PlayerDied { client_num: i32 },
    /// Engineer applied pliers work near a friendly forward spawn for `dt_secs` seconds.
    PliersProgress { client_num: i32, dt_secs: f32 },
    /// Objective-driven command post opened or closed a territory region's spawn gate.
    SpawnGate { region_id: String, open: bool },
    /// Explosive detonation that may damage enemy forward spawns or squad rally points.
    Explosion {
        attacker_client_num: i32,
        origin: Vec3,
        radius: f32,
        damage: i32,
    },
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

/// Terminal match result recorded on [`super::TerritoryEngine::outcome`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchOutcome {
    /// Winning team (`None` for a tie at time limit).
    pub winner: Option<EntityTeam>,
    /// Triggering win condition.
    pub reason: WinReason,
}

/// Semantic gameplay events emitted during [`super::TerritoryEngine::tick`] and constructible
/// actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerritoryEvent {
    /// A single capture point changed owner.
    CapturePointFlipped {
        region_idx: usize,
        point_idx: usize,
        old_owner: EntityTeam,
        new_owner: EntityTeam,
    },
    /// A strategic region changed ownership.
    RegionOwnerChanged {
        region_idx: usize,
        old_owner: EntityTeam,
        new_owner: EntityTeam,
    },
    /// A region lost its friendly supply path to team HQ (spawning & resupply disabled).
    RegionCutOff { region_idx: usize, team: EntityTeam },
    /// A previously cut-off region reconnected to its team's HQ.
    RegionReconnected { region_idx: usize, team: EntityTeam },
    /// An engineer completed constructing a forward spawn.
    ForwardSpawnConstructed {
        forward_spawn_id: u32,
        region_idx: usize,
        team: EntityTeam,
    },
    /// A forward spawn was destroyed by explosives, enemy fire, or region loss.
    ForwardSpawnDestroyed {
        forward_spawn_id: u32,
        region_idx: usize,
        team: EntityTeam,
    },
    /// A squad leader placed a new rally point.
    RallyPointPlaced { fireteam_id: u16, team: EntityTeam },
    /// A squad rally point expired, was depleted, or was destroyed/overrun.
    RallyPointRemoved { fireteam_id: u16, team: EntityTeam },
    /// Match concluded with a winner or time-limit draw.
    MatchEnded(MatchOutcome),
}

pub(super) fn validate_active_team(team: EntityTeam) -> Result<(), TerritoryError> {
    if matches!(team, EntityTeam::Axis | EntityTeam::Allies) {
        Ok(())
    } else {
        Err(TerritoryError::InvalidTeam)
    }
}

pub(super) fn validate_client_slot(client_num: i32) -> Result<(), TerritoryError> {
    if client_num >= 0 && (client_num as usize) < NATIVE_MAX_CLIENTS {
        Ok(())
    } else {
        Err(TerritoryError::InvalidClient(client_num))
    }
}
