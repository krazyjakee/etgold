//! Client-side Territory / Frontline / Conquest state decoder, command-map overlay model,
//! time-interpolated HUD capture bar, and event announcements (issue #53 / plan §7).
//!
//! This module is 100% pure Rust (Bevy-free) and preserves native id Tech 3 **right-handed Z-up
//! `f32`** Quake units (`glam::Vec3`). Convert to Bevy Y-up only at the render boundary.
//!
//! Wire format matches `crates/etgold-server/src/territory.rs` over reserved Protocol 84 /
//! `EtGoldNative` configstring slots `943..960`:
//! - `943` ([`CS_TERRITORY_META`]): mode preset, region/link counts, tickets, scores, active front,
//!   winner, and dominance hold progress.
//! - `944..954` ([`CS_TERRITORY_REGIONS_BASE`]): chunked region ownership, progress, flags, bounds.
//! - `954..958` ([`CS_TERRITORY_LINKS_BASE`]): chunked undirected adjacency links (`a-b`).
//! - `958..960` ([`CS_TERRITORY_CAPPOINTS_BASE`]): time-based capture-point telemetry for smooth
//!   client-side capture bar interpolation without a stream of server progress packets.

use std::collections::{BTreeMap, VecDeque};

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::classes::Team;
use crate::objectives::{CS_MAX, CS_PLAYERS_EXT};

/// Native gametype ID for **Territory** (adjacency lattice from team HQs).
pub const GT_WOLF_TERRITORY: i32 = 7;
/// Native gametype ID for **Frontline** (linear sector chain with active front).
pub const GT_WOLF_FRONTLINE: i32 = 8;
/// Native gametype ID for **Conquest** (free-form non-HQ capture with ticket bleed).
pub const GT_WOLF_CONQUEST: i32 = 9;

/// Supported territory configstring wire schema version.
pub const TERRITORY_WIRE_VERSION: u8 = 1;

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

/// Exclusive upper bound of the reserved territory configstring range (`960 == CS_PLAYERS_EXT`).
pub const CS_TERRITORY_END: u16 = CS_TERRITORY_CAPPOINTS_BASE + MAX_TERRITORY_CAPPOINT_SLOTS as u16;

const _: () = assert!(
    CS_TERRITORY_META >= CS_MAX && CS_TERRITORY_END <= CS_PLAYERS_EXT,
    "territory configstring range must fit strictly within CS_MAX..=CS_PLAYERS_EXT"
);

/// Wire flag bit: region is the Axis HQ.
pub const REGION_FLAG_HQ_AXIS: u8 = 1 << 0;
/// Wire flag bit: region is the Allies HQ.
pub const REGION_FLAG_HQ_ALLIES: u8 = 1 << 1;
/// Wire flag bit: region is disconnected from its owning team's HQ (spawning/resupply disabled).
pub const REGION_FLAG_CUT_OFF: u8 = 1 << 2;
/// Wire flag bit: region has an active fight / contested capture point.
pub const REGION_FLAG_CONTESTED: u8 = 1 << 3;
/// Wire flag bit: region has an active engineer-constructed forward spawn.
pub const REGION_FLAG_FORWARD_SPAWN: u8 = 1 << 4;
/// Wire flag bit: region has an active unblocked squad rally point.
pub const REGION_FLAG_RALLY_POINT: u8 = 1 << 5;
/// Wire flag bit: Axis may currently attack/capture this region.
pub const REGION_FLAG_ATTACKABLE_AXIS: u8 = 1 << 6;
/// Wire flag bit: Allies may currently attack/capture this region.
pub const REGION_FLAG_ATTACKABLE_ALLIES: u8 = 1 << 7;
/// Extended wire flag bit (optional 16th region field): region is disabled for this round by the
/// small-population layout (`min_players`). Older servers omit the field, which decodes as active.
pub const REGION_EXT_FLAG_INACTIVE: u8 = 1 << 0;

/// Hard upper bound on decoded regions to protect the client against untrusted server payloads.
const MAX_DECODED_REGIONS: usize = 128;
/// Hard upper bound on decoded adjacency links.
const MAX_DECODED_LINKS: usize = 1024;
/// Hard upper bound on decoded capture points.
const MAX_DECODED_CAPPOINTS: usize = 256;
/// Hard upper bound on queued HUD announcements.
const MAX_PENDING_ANNOUNCEMENTS: usize = 32;
/// Vertical half-height tolerance (Quake units) when testing if the local player stands in a
/// capture zone.
const CAPTURE_ZONE_VERTICAL_TOLERANCE: f32 = 160.0;
/// Maximum extrapolation window (seconds) for client-side time-based capture bar prediction.
const MAX_PREDICT_EXTRAPOLATION_SECS: f32 = 30.0;

/// Returns `true` if configstring `index` belongs to the reserved territory range (`943..960`).
#[must_use]
pub const fn is_territory_configstring(index: u16) -> bool {
    index >= CS_TERRITORY_META && index < CS_TERRITORY_END
}

/// Active territory game-mode preset decoded from [`CS_TERRITORY_META`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum TerritoryPreset {
    /// Adjacency lattice from team HQs with HQ supply-line cut-off enforcement.
    #[default]
    Territory = 0,
    /// Linear sector chain with an advancing/retreating front line.
    Frontline = 1,
    /// Fully connected free-form non-HQ capture with ticket bleed.
    Conquest = 2,
}

impl TerritoryPreset {
    /// Decode a Native `g_gametype` integer (`7..=9`).
    #[must_use]
    pub const fn from_gametype(gametype: i32) -> Option<Self> {
        match gametype {
            GT_WOLF_TERRITORY => Some(Self::Territory),
            GT_WOLF_FRONTLINE => Some(Self::Frontline),
            GT_WOLF_CONQUEST => Some(Self::Conquest),
            _ => None,
        }
    }

    /// Return the Native `g_gametype` integer (`7..=9`).
    #[must_use]
    pub const fn gametype_id(self) -> i32 {
        match self {
            Self::Territory => GT_WOLF_TERRITORY,
            Self::Frontline => GT_WOLF_FRONTLINE,
            Self::Conquest => GT_WOLF_CONQUEST,
        }
    }

    /// Decode a wire preset identifier (`0`, `1`, `2`).
    #[must_use]
    pub const fn from_wire_id(id: u8) -> Option<Self> {
        match id {
            0 => Some(Self::Territory),
            1 => Some(Self::Frontline),
            2 => Some(Self::Conquest),
            _ => None,
        }
    }

    /// Human-readable display label for HUD headers.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Territory => "Territory",
            Self::Frontline => "Frontline",
            Self::Conquest => "Conquest",
        }
    }
}

/// Decoded strategic region view for command-map rendering and HUD readouts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TerritoryRegionView {
    /// Dense zero-based region index (`0..128`).
    pub index: usize,
    /// Unique short region identifier.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// Current owning team (`Team::Free` = neutral, `Team::Axis`, `Team::Allies`).
    pub owner: Team,
    /// Team currently holding/advancing capture progress.
    pub capturing_team: Team,
    /// Aggregate capture progress percentage (`0..=100`).
    pub progress_pct: u8,
    /// Permanent HQ team (`Some(Axis)` / `Some(Allies)` / `None`).
    pub is_hq_team: Option<Team>,
    /// `true` when disconnected from owning team's HQ (spawns & resupply disabled).
    pub cut_off: bool,
    /// `true` when actively contested or under capture pressure.
    pub contested: bool,
    /// `true` when an engineer forward spawn is active in this region.
    pub has_forward_spawn: bool,
    /// `true` when an active squad rally point is deployed in this region.
    pub has_rally_point: bool,
    /// `true` when Axis is permitted to capture this region right now.
    pub attackable_by_axis: bool,
    /// `true` when Allies is permitted to capture this region right now.
    pub attackable_by_allies: bool,
    /// World-space Z-up center coordinate.
    pub center: Vec3,
    /// World-space XY half-extents for command-map region overlays.
    pub half_extents_xy: [f32; 2],
    /// Capture points currently owned by Axis.
    pub points_axis: u8,
    /// Capture points currently owned by Allies.
    pub points_allies: u8,
    /// Total capture points inside this region.
    pub points_total: u8,
    /// `true` when the server disabled this region for the round (small-population layout):
    /// forced neutral, uncapturable, unlinked and without spawns.
    #[serde(default)]
    pub inactive: bool,
}

/// Decoded undirected adjacency edge between two regions (`from < to`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct TerritoryLinkView {
    /// First region index.
    pub from: usize,
    /// Second region index.
    pub to: usize,
}

/// Decoded time-based capture-point state enabling smooth client-side progress interpolation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapturePointView {
    /// Parent region index.
    pub region_index: usize,
    /// Zero-based capture-point index within the parent region.
    pub point_index: usize,
    /// Short display label (`"A"`, `"B"`, `"C"`).
    pub name: String,
    /// Current controlling team (`Team::Free` = neutral).
    pub owner: Team,
    /// Team currently owning partial progress.
    pub capturing_team: Team,
    /// Base capture progress (`0.0..=100.0`) at [`Self::stamp_ms`].
    pub base_progress_pct: f32,
    /// Signed progress change rate in percent per second at [`Self::stamp_ms`].
    pub rate_pct_per_sec: f32,
    /// Server timestamp (ms) at which [`Self::base_progress_pct`] was sampled.
    pub stamp_ms: i32,
    /// World-space Z-up origin.
    pub origin: Vec3,
    /// Horizontal capture radius in Quake units.
    pub radius: f32,
}

impl CapturePointView {
    /// Extrapolate smooth capture progress (`0.0..=100.0`) at `client_time_ms` from the server's
    /// time-based progress + rate snapshot.
    #[must_use]
    pub fn predicted_progress_pct(&self, client_time_ms: i32) -> f32 {
        let dt_ms = i64::from(client_time_ms) - i64::from(self.stamp_ms);
        if dt_ms <= 0 || self.rate_pct_per_sec == 0.0 {
            return self.base_progress_pct.clamp(0.0, 100.0);
        }
        let dt_sec = ((dt_ms as f32) * 0.001).min(MAX_PREDICT_EXTRAPOLATION_SECS);
        (self.base_progress_pct + self.rate_pct_per_sec * dt_sec).clamp(0.0, 100.0)
    }

    /// Returns `true` if world-space Z-up point `pos` lies inside this capture point's zone.
    #[must_use]
    pub fn contains_point(&self, pos: Vec3) -> bool {
        if !pos.is_finite() || !self.radius.is_finite() || self.radius <= 0.0 {
            return false;
        }
        let dx = pos.x - self.origin.x;
        let dy = pos.y - self.origin.y;
        let dz = (pos.z - self.origin.z).abs();
        dx * dx + dy * dy <= self.radius * self.radius && dz <= CAPTURE_ZONE_VERTICAL_TOLERANCE
    }
}

/// Live HUD capture bar model when the local player stands inside a capture point.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveCaptureZoneHud {
    /// Parent region index.
    pub region_index: usize,
    /// Parent region display name.
    pub region_name: String,
    /// Capture point index within the region.
    pub point_index: usize,
    /// Capture point short label (`"A"`, `"B"`, ...).
    pub point_name: String,
    /// Current owner of this capture point (`Team::Free` = neutral).
    pub owner: Team,
    /// Team currently holding/pushing progress.
    pub capturing_team: Team,
    /// Normalized progress bar fill in `0.0..=1.0` (smoothly time-interpolated).
    pub progress: f32,
    /// Rounded integer percentage (`0..=100`).
    pub progress_pct: u8,
    /// `true` when the parent region is contested.
    pub contested: bool,
    /// `true` when the parent region is cut off from HQ supply.
    pub cut_off: bool,
    /// Signed capture rate in percent per second (`0.0` when stalled).
    pub rate_pct_per_sec: f32,
}

/// Semantic category for HUD territory banner announcements.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TerritoryAnnouncementKind {
    /// A region was captured (friendly capture or neutral takeover).
    RegionCaptured {
        /// Region display name.
        region_name: String,
        /// Capturing team.
        by_team: Team,
    },
    /// A region formerly held by the local team was lost to the enemy.
    RegionLost {
        /// Region display name.
        region_name: String,
        /// Capturing enemy team.
        to_team: Team,
    },
    /// A region lost its HQ supply link (spawning & resupply disabled).
    RegionCutOff {
        /// Region display name.
        region_name: String,
        /// Affected owning team.
        team: Team,
    },
    /// A cut-off region reconnected to its team's HQ.
    RegionReconnected {
        /// Region display name.
        region_name: String,
        /// Restored owning team.
        team: Team,
    },
    /// Match concluded with a victorious team.
    MatchWon {
        /// Winning team.
        winner: Team,
    },
}

/// Client-side status of the local fireteam's squad rally point (#167).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FireteamRallyStatus {
    /// `true` when an active squad rally point is deployed for the local fireteam.
    pub active: bool,
    /// Remaining squad respawns available before depletion.
    pub remaining_spawns: u16,
    /// Maximum squad respawns per deployment (`0` if unspecified).
    pub max_spawns: u16,
    /// Remaining lifetime in seconds (when active).
    pub time_left_secs: u32,
    /// Remaining re-deploy cooldown in seconds (when inactive and on cooldown).
    pub cooldown_secs: u32,
    /// `true` when nearby enemies are blocking squad spawns on the rally point.
    pub enemy_blocked: bool,
}

/// Formatted HUD announcement event emitted when replicated territory state changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerritoryAnnouncement {
    /// Structured announcement variant.
    pub kind: TerritoryAnnouncementKind,
    /// Ready-to-display HUD banner text.
    pub text: String,
    /// Client timestamp (ms) when the transition was observed.
    pub timestamp_ms: i32,
}

/// Render-ready territory overlay snapshot consumed by the client command map UI.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TerritoryMapOverlay {
    /// Active territory mode preset.
    pub mode: TerritoryPreset,
    /// Ordered territory regions with ownership, progress, and cut-off/contested flags.
    pub regions: Vec<TerritoryRegionView>,
    /// Undirected adjacency lattice links between region indices.
    pub links: Vec<TerritoryLinkView>,
    /// Time-based capture points for map markers and local HUD interpolation.
    pub capture_points: Vec<CapturePointView>,
    /// Active Frontline sector index, if applicable.
    pub active_front_index: Option<usize>,
    /// Axis Conquest tickets (`0` outside Conquest).
    pub axis_tickets: u32,
    /// Allies Conquest tickets (`0` outside Conquest).
    pub allies_tickets: u32,
    /// Axis match score.
    pub axis_score: u32,
    /// Allies match score.
    pub allies_score: u32,
    /// Winning team once the match ends.
    pub winner: Option<Team>,
    /// Team currently ticking down a dominance hold victory, if any.
    pub hold_team: Option<Team>,
    /// Dominance hold progress (`0..=100`).
    pub hold_progress_pct: u8,
}

/// Borrowed, zero-clone territory overlay view for per-frame command map rendering.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TerritoryMapOverlayRef<'a> {
    /// Active territory mode preset.
    pub mode: TerritoryPreset,
    /// Ordered territory regions with ownership, progress, and cut-off/contested flags.
    pub regions: &'a [TerritoryRegionView],
    /// Undirected adjacency lattice links between region indices.
    pub links: &'a [TerritoryLinkView],
    /// Time-based capture points for map markers and local HUD interpolation.
    pub capture_points: &'a [CapturePointView],
    /// Active Frontline sector index, if applicable.
    pub active_front_index: Option<usize>,
    /// Axis Conquest tickets (`0` outside Conquest).
    pub axis_tickets: u32,
    /// Allies Conquest tickets (`0` outside Conquest).
    pub allies_tickets: u32,
    /// Axis match score.
    pub axis_score: u32,
    /// Allies match score.
    pub allies_score: u32,
    /// Winning team once the match ends.
    pub winner: Option<Team>,
    /// Team currently ticking down a dominance hold victory, if any.
    pub hold_team: Option<Team>,
    /// Dominance hold progress (`0..=100`).
    pub hold_progress_pct: u8,
}

impl TerritoryMapOverlay {
    /// Borrow this owned overlay snapshot as a zero-clone [`TerritoryMapOverlayRef`].
    #[must_use]
    pub fn as_overlay_ref(&self) -> TerritoryMapOverlayRef<'_> {
        TerritoryMapOverlayRef {
            mode: self.mode,
            regions: &self.regions,
            links: &self.links,
            capture_points: &self.capture_points,
            active_front_index: self.active_front_index,
            axis_tickets: self.axis_tickets,
            allies_tickets: self.allies_tickets,
            axis_score: self.axis_score,
            allies_score: self.allies_score,
            winner: self.winner,
            hold_team: self.hold_team,
            hold_progress_pct: self.hold_progress_pct,
        }
    }
}

impl<'a> From<&'a TerritoryMapOverlay> for TerritoryMapOverlayRef<'a> {
    fn from(overlay: &'a TerritoryMapOverlay) -> Self {
        overlay.as_overlay_ref()
    }
}

impl<'a> From<&'a TerritoryHudState> for TerritoryMapOverlayRef<'a> {
    fn from(state: &'a TerritoryHudState) -> Self {
        state.map_overlay_ref()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PrevRegionSnapshot {
    owner: Team,
    cut_off: bool,
}

/// Client-side stateful decoder for server territory configstrings (`943..960`).
#[derive(Debug, Clone)]
pub struct TerritoryHudState {
    active: bool,
    local_team: Team,
    mode: TerritoryPreset,
    declared_region_count: usize,
    declared_link_count: usize,
    axis_tickets: u32,
    allies_tickets: u32,
    axis_score: u32,
    allies_score: u32,
    active_front_index: Option<usize>,
    winner: Option<Team>,
    hold_team: Option<Team>,
    hold_progress_pct: u8,
    rally_status: Option<FireteamRallyStatus>,
    region_slots: [Vec<TerritoryRegionView>; MAX_TERRITORY_REGION_SLOTS],
    link_slots: [Vec<TerritoryLinkView>; MAX_TERRITORY_LINK_SLOTS],
    cappoint_slots: [Vec<CapturePointView>; MAX_TERRITORY_CAPPOINT_SLOTS],
    regions: Vec<TerritoryRegionView>,
    links: Vec<TerritoryLinkView>,
    capture_points: Vec<CapturePointView>,
    prev_regions: BTreeMap<usize, PrevRegionSnapshot>,
    announcements: VecDeque<TerritoryAnnouncement>,
}

impl Default for TerritoryHudState {
    fn default() -> Self {
        Self::new()
    }
}

impl TerritoryHudState {
    /// Construct an empty, inactive [`TerritoryHudState`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            active: false,
            local_team: Team::Spectator,
            mode: TerritoryPreset::Territory,
            declared_region_count: 0,
            declared_link_count: 0,
            axis_tickets: 0,
            allies_tickets: 0,
            axis_score: 0,
            allies_score: 0,
            active_front_index: None,
            winner: None,
            hold_team: None,
            hold_progress_pct: 0,
            rally_status: None,
            region_slots: std::array::from_fn(|_| Vec::new()),
            link_slots: std::array::from_fn(|_| Vec::new()),
            cappoint_slots: std::array::from_fn(|_| Vec::new()),
            regions: Vec::new(),
            links: Vec::new(),
            capture_points: Vec::new(),
            prev_regions: BTreeMap::new(),
            announcements: VecDeque::new(),
        }
    }

    /// Reset all decoded state (call on map change or disconnect).
    pub fn clear(&mut self) {
        *self = Self::new();
    }

    /// Update the local player's team so announcements distinguish captures vs losses.
    pub fn set_local_team(&mut self, team: Team) {
        self.local_team = team;
    }

    /// Returns `true` once a valid [`CS_TERRITORY_META`] configstring has been received.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// Active territory preset.
    #[must_use]
    pub const fn mode(&self) -> TerritoryPreset {
        self.mode
    }

    /// Total region count advertised by [`CS_TERRITORY_META`].
    #[must_use]
    pub const fn declared_region_count(&self) -> usize {
        self.declared_region_count
    }

    /// Total adjacency link count advertised by [`CS_TERRITORY_META`].
    #[must_use]
    pub const fn declared_link_count(&self) -> usize {
        self.declared_link_count
    }

    /// Decoded regions sorted by index.
    #[must_use]
    pub fn regions(&self) -> &[TerritoryRegionView] {
        &self.regions
    }

    /// Decoded undirected links.
    #[must_use]
    pub fn links(&self) -> &[TerritoryLinkView] {
        &self.links
    }

    /// Decoded capture points.
    #[must_use]
    pub fn capture_points(&self) -> &[CapturePointView] {
        &self.capture_points
    }

    /// Current fireteam rally point status, if reported for the local squad (#167).
    #[must_use]
    pub const fn rally_status(&self) -> Option<FireteamRallyStatus> {
        self.rally_status
    }

    /// Updates the cached fireteam rally status (#167).
    pub const fn set_rally_status(&mut self, status: Option<FireteamRallyStatus>) {
        self.rally_status = status;
    }

    /// Finds the territory region whose XY half-extents contain Z-up `origin` (breaking overlaps
    /// by closest region center).
    #[must_use]
    pub fn region_containing_xy(&self, origin: Vec3) -> Option<&TerritoryRegionView> {
        if !self.active || !origin.is_finite() {
            return None;
        }
        self.regions
            .iter()
            .filter(|r| {
                let rx = r.half_extents_xy[0];
                let ry = r.half_extents_xy[1];
                rx > 0.0
                    && ry > 0.0
                    && (origin.x - r.center.x).abs() <= rx
                    && (origin.y - r.center.y).abs() <= ry
            })
            .min_by(|a, b| {
                let da = (origin.x - a.center.x).powi(2) + (origin.y - a.center.y).powi(2);
                let db = (origin.x - b.center.x).powi(2) + (origin.y - b.center.y).powi(2);
                da.total_cmp(&db)
            })
    }

    /// Apply a single Protocol 84 / `EtGoldNative` configstring update (`index`, `value`).
    ///
    /// Returns `true` if `index` was handled as a territory configstring (`943..960`), `false`
    /// otherwise. Malformed or out-of-range untrusted payloads are ignored safely without panic.
    pub fn apply_configstring(&mut self, index: u16, value: &str, client_time_ms: i32) -> bool {
        if !is_territory_configstring(index) {
            return false;
        }

        if index == CS_TERRITORY_META {
            self.apply_meta_configstring(value, client_time_ms);
            return true;
        }

        if (CS_TERRITORY_REGIONS_BASE..CS_TERRITORY_LINKS_BASE).contains(&index) {
            let slot = usize::from(index - CS_TERRITORY_REGIONS_BASE);
            self.region_slots[slot] = parse_region_chunk(value);
            self.rebuild_regions_and_diff(client_time_ms);
            return true;
        }

        if (CS_TERRITORY_LINKS_BASE..CS_TERRITORY_CAPPOINTS_BASE).contains(&index) {
            let slot = usize::from(index - CS_TERRITORY_LINKS_BASE);
            self.link_slots[slot] = parse_link_chunk(value);
            self.rebuild_links();
            return true;
        }

        if (CS_TERRITORY_CAPPOINTS_BASE..CS_TERRITORY_END).contains(&index) {
            let slot = usize::from(index - CS_TERRITORY_CAPPOINTS_BASE);
            self.cappoint_slots[slot] = parse_cappoint_chunk(value);
            self.rebuild_cappoints();
            return true;
        }

        false
    }

    /// Build a complete [`TerritoryMapOverlay`] snapshot for the command map renderer.
    #[must_use]
    pub fn map_overlay(&self) -> TerritoryMapOverlay {
        TerritoryMapOverlay {
            mode: self.mode,
            regions: self.regions.clone(),
            links: self.links.clone(),
            capture_points: self.capture_points.clone(),
            active_front_index: self.active_front_index,
            axis_tickets: self.axis_tickets,
            allies_tickets: self.allies_tickets,
            axis_score: self.axis_score,
            allies_score: self.allies_score,
            winner: self.winner,
            hold_team: self.hold_team,
            hold_progress_pct: self.hold_progress_pct,
        }
    }

    /// Borrow a zero-clone [`TerritoryMapOverlayRef`] view for per-frame command map rendering.
    #[must_use]
    pub fn map_overlay_ref(&self) -> TerritoryMapOverlayRef<'_> {
        TerritoryMapOverlayRef {
            mode: self.mode,
            regions: &self.regions,
            links: &self.links,
            capture_points: &self.capture_points,
            active_front_index: self.active_front_index,
            axis_tickets: self.axis_tickets,
            allies_tickets: self.allies_tickets,
            axis_score: self.axis_score,
            allies_score: self.allies_score,
            winner: self.winner,
            hold_team: self.hold_team,
            hold_progress_pct: self.hold_progress_pct,
        }
    }

    /// Compute the local player's active capture zone HUD bar at Z-up `player_origin` and
    /// `client_time_ms`, smoothly interpolating time-based capture progress.
    #[must_use]
    pub fn active_capture_zone(
        &self,
        player_origin: Vec3,
        client_time_ms: i32,
    ) -> Option<ActiveCaptureZoneHud> {
        if !self.active || !player_origin.is_finite() {
            return None;
        }
        // Pick the closest capture point whose zone contains `player_origin`.
        let mut best: Option<(&CapturePointView, f32)> = None;
        for pt in &self.capture_points {
            if !pt.contains_point(player_origin) {
                continue;
            }
            // Never surface a capture bar for a region disabled this round.
            if self
                .regions
                .iter()
                .any(|r| r.index == pt.region_index && r.inactive)
            {
                continue;
            }
            let dist_sq = pt.origin.distance_squared(player_origin);
            if best.is_none_or(|(_, best_sq)| dist_sq < best_sq) {
                best = Some((pt, dist_sq));
            }
        }
        let (pt, _) = best?;
        let region = self.regions.iter().find(|r| r.index == pt.region_index);
        let pct_f32 = pt.predicted_progress_pct(client_time_ms);

        Some(ActiveCaptureZoneHud {
            region_index: pt.region_index,
            region_name: region
                .map(|r| r.name.clone())
                .unwrap_or_else(|| format!("Sector {}", pt.region_index + 1)),
            point_index: pt.point_index,
            point_name: pt.name.clone(),
            owner: pt.owner,
            capturing_team: pt.capturing_team,
            progress: (pct_f32 / 100.0).clamp(0.0, 1.0),
            progress_pct: pct_f32.round().clamp(0.0, 100.0) as u8,
            contested: region.is_some_and(|r| r.contested),
            cut_off: region.is_some_and(|r| r.cut_off),
            rate_pct_per_sec: pt.rate_pct_per_sec,
        })
    }

    /// Drain pending HUD announcement events in FIFO order.
    pub fn drain_announcements(&mut self) -> Vec<TerritoryAnnouncement> {
        self.announcements.drain(..).collect()
    }

    fn apply_meta_configstring(&mut self, value: &str, client_time_ms: i32) {
        if value.trim().is_empty() {
            self.clear();
            return;
        }
        let mut version = 0u8;
        let mut mode = None;
        let mut rc = 0usize;
        let mut lc = 0usize;
        let mut at = 0u32;
        let mut lt = 0u32;
        let mut a_score = 0u32;
        let mut l_score = 0u32;
        let mut af = None;
        let mut winner = None;
        let mut hold_team = None;
        let mut hold_pct = 0u8;
        let mut rally_status = self.rally_status;

        for pair in value.split(';') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            match k {
                "v" => version = v.parse().unwrap_or(0),
                "m" => mode = v.parse::<u8>().ok().and_then(TerritoryPreset::from_wire_id),
                "rc" => rc = v.parse::<usize>().unwrap_or(0).min(MAX_DECODED_REGIONS),
                "lc" => lc = v.parse::<usize>().unwrap_or(0).min(MAX_DECODED_LINKS),
                "at" => at = v.parse().unwrap_or(0),
                "lt" => lt = v.parse().unwrap_or(0),
                "as" => a_score = v.parse().unwrap_or(0),
                "ls" => l_score = v.parse().unwrap_or(0),
                "af" => {
                    if let Ok(idx) = v.parse::<i32>() {
                        af = usize::try_from(idx)
                            .ok()
                            .filter(|&i| i < MAX_DECODED_REGIONS);
                    }
                }
                "w" => {
                    winner = v.parse::<u8>().ok().and_then(wire_to_active_team);
                }
                "wh" => {
                    if let Some((t_str, p_str)) = v.split_once(':') {
                        hold_team = t_str.parse::<u8>().ok().and_then(wire_to_active_team);
                        hold_pct = p_str.parse::<u8>().unwrap_or(0).min(100);
                    }
                }
                "rl" => {
                    rally_status = parse_rally_status_token(v);
                }
                _ => {}
            }
        }

        if version != TERRITORY_WIRE_VERSION {
            return;
        }
        let Some(mode) = mode else {
            return;
        };

        let prev_winner = self.winner;
        self.active = true;
        self.mode = mode;
        self.declared_region_count = rc;
        self.declared_link_count = lc;
        self.axis_tickets = at;
        self.allies_tickets = lt;
        self.axis_score = a_score;
        self.allies_score = l_score;
        self.active_front_index = af;
        self.winner = winner;
        self.hold_team = hold_team;
        self.hold_progress_pct = hold_pct;
        self.rally_status = rally_status;

        if prev_winner.is_none()
            && let Some(win_team) = winner
        {
            self.push_announcement(TerritoryAnnouncement {
                text: format!("{} win the battle!", win_team.display_name()),
                kind: TerritoryAnnouncementKind::MatchWon { winner: win_team },
                timestamp_ms: client_time_ms,
            });
        }
    }

    fn rebuild_regions_and_diff(&mut self, client_time_ms: i32) {
        let mut by_index: BTreeMap<usize, TerritoryRegionView> = BTreeMap::new();
        for slot in &self.region_slots {
            for region in slot {
                if region.index < MAX_DECODED_REGIONS && by_index.len() < MAX_DECODED_REGIONS {
                    by_index.insert(region.index, region.clone());
                }
            }
        }
        self.regions = by_index.into_values().collect();

        // Diff against previously known region state to generate HUD announcements.
        let had_baseline = !self.prev_regions.is_empty();
        let mut next_prev = BTreeMap::new();
        let mut new_announcements = Vec::new();

        for region in &self.regions {
            if had_baseline && let Some(&prev) = self.prev_regions.get(&region.index) {
                if region.owner != prev.owner && is_active_team(region.owner) {
                    let is_local_loss =
                        is_active_team(self.local_team) && prev.owner == self.local_team;
                    if is_local_loss {
                        new_announcements.push(TerritoryAnnouncement {
                            text: format!(
                                "{} lost to {}!",
                                region.name,
                                region.owner.display_name()
                            ),
                            kind: TerritoryAnnouncementKind::RegionLost {
                                region_name: region.name.clone(),
                                to_team: region.owner,
                            },
                            timestamp_ms: client_time_ms,
                        });
                    } else {
                        new_announcements.push(TerritoryAnnouncement {
                            text: format!(
                                "{} captured {}!",
                                region.owner.display_name(),
                                region.name
                            ),
                            kind: TerritoryAnnouncementKind::RegionCaptured {
                                region_name: region.name.clone(),
                                by_team: region.owner,
                            },
                            timestamp_ms: client_time_ms,
                        });
                    }
                } else if region.owner == prev.owner && is_active_team(region.owner) {
                    if !prev.cut_off && region.cut_off {
                        new_announcements.push(TerritoryAnnouncement {
                            text: format!("{} cut off from HQ supply!", region.name),
                            kind: TerritoryAnnouncementKind::RegionCutOff {
                                region_name: region.name.clone(),
                                team: region.owner,
                            },
                            timestamp_ms: client_time_ms,
                        });
                    } else if prev.cut_off && !region.cut_off {
                        new_announcements.push(TerritoryAnnouncement {
                            text: format!("{} reconnected to HQ supply.", region.name),
                            kind: TerritoryAnnouncementKind::RegionReconnected {
                                region_name: region.name.clone(),
                                team: region.owner,
                            },
                            timestamp_ms: client_time_ms,
                        });
                    }
                }
            }
            next_prev.insert(
                region.index,
                PrevRegionSnapshot {
                    owner: region.owner,
                    cut_off: region.cut_off,
                },
            );
        }

        self.prev_regions = next_prev;
        for ann in new_announcements {
            self.push_announcement(ann);
        }
    }

    fn rebuild_links(&mut self) {
        let mut out = Vec::new();
        for slot in &self.link_slots {
            for &link in slot {
                if out.len() >= MAX_DECODED_LINKS {
                    break;
                }
                out.push(link);
            }
        }
        out.sort_unstable();
        out.dedup();
        self.links = out;
    }

    fn rebuild_cappoints(&mut self) {
        let mut out = Vec::new();
        for slot in &self.cappoint_slots {
            for pt in slot {
                if out.len() >= MAX_DECODED_CAPPOINTS {
                    break;
                }
                out.push(pt.clone());
            }
        }
        out.sort_by_key(|p| (p.region_index, p.point_index));
        self.capture_points = out;
    }

    fn push_announcement(&mut self, ann: TerritoryAnnouncement) {
        if self.announcements.len() >= MAX_PENDING_ANNOUNCEMENTS {
            self.announcements.pop_front();
        }
        self.announcements.push_back(ann);
    }
}

const fn is_active_team(team: Team) -> bool {
    matches!(team, Team::Axis | Team::Allies)
}

const fn wire_to_team(code: u8) -> Team {
    match code {
        1 => Team::Axis,
        2 => Team::Allies,
        _ => Team::Free,
    }
}

const fn wire_to_active_team(code: u8) -> Option<Team> {
    match code {
        1 => Some(Team::Axis),
        2 => Some(Team::Allies),
        _ => None,
    }
}

/// Parses optional `rl=<rem>/<max>:<ttl_secs>:<cd_secs>:<blocked>` rally telemetry token.
fn parse_rally_status_token(raw: &str) -> Option<FireteamRallyStatus> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "0" || trimmed == "none" {
        return None;
    }
    let mut parts = trimmed.split(':');
    let spawns = parts.next()?;
    let (rem_str, max_str) = spawns.split_once('/')?;
    let remaining_spawns: u16 = rem_str.parse().ok()?;
    let max_spawns: u16 = max_str.parse().ok()?;
    let time_left_secs: u32 = parts.next()?.parse().ok()?;
    let cooldown_secs: u32 = parts.next()?.parse().ok()?;
    let blocked_flag: u8 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let active = remaining_spawns > 0 && time_left_secs > 0;
    Some(FireteamRallyStatus {
        active,
        remaining_spawns,
        max_spawns,
        time_left_secs,
        cooldown_secs,
        enemy_blocked: blocked_flag != 0,
    })
}

fn parse_region_chunk(raw: &str) -> Vec<TerritoryRegionView> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for record in raw.split('|') {
        if out.len() >= MAX_DECODED_REGIONS {
            break;
        }
        if let Some(region) = parse_region_record(record) {
            out.push(region);
        }
    }
    out
}

fn parse_region_record(record: &str) -> Option<TerritoryRegionView> {
    let mut parts = record.split(',');
    let index: usize = parts.next()?.parse().ok()?;
    if index >= MAX_DECODED_REGIONS {
        return None;
    }
    let id = parts.next()?.trim().to_owned();
    let name = parts.next()?.trim().to_owned();
    if id.is_empty() || name.is_empty() {
        return None;
    }
    let owner = wire_to_team(parts.next()?.parse().ok()?);
    let capturing_team = wire_to_team(parts.next()?.parse().ok()?);
    let progress_pct = parts.next()?.parse::<u8>().ok()?.min(100);
    let flags: u8 = parts.next()?.parse().ok()?;
    let cx: i32 = parts.next()?.parse().ok()?;
    let cy: i32 = parts.next()?.parse().ok()?;
    let cz: i32 = parts.next()?.parse().ok()?;
    let rx: i32 = parts.next()?.parse().ok()?;
    let ry: i32 = parts.next()?.parse().ok()?;
    let points_axis: u8 = parts.next()?.parse().ok()?;
    let points_allies: u8 = parts.next()?.parse().ok()?;
    let points_total: u8 = parts.next()?.parse().ok()?;
    // Optional 16th field (extended flags); absent or malformed on older servers -> active.
    let ext_flags: u8 = parts
        .next()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    let inactive = ext_flags & REGION_EXT_FLAG_INACTIVE != 0;

    let is_hq_team = if flags & REGION_FLAG_HQ_AXIS != 0 {
        Some(Team::Axis)
    } else if flags & REGION_FLAG_HQ_ALLIES != 0 {
        Some(Team::Allies)
    } else {
        None
    };

    Some(TerritoryRegionView {
        index,
        id,
        name,
        owner,
        capturing_team,
        progress_pct,
        is_hq_team,
        cut_off: !inactive && flags & REGION_FLAG_CUT_OFF != 0,
        contested: !inactive && flags & REGION_FLAG_CONTESTED != 0,
        has_forward_spawn: !inactive && flags & REGION_FLAG_FORWARD_SPAWN != 0,
        has_rally_point: !inactive && flags & REGION_FLAG_RALLY_POINT != 0,
        attackable_by_axis: !inactive && flags & REGION_FLAG_ATTACKABLE_AXIS != 0,
        attackable_by_allies: !inactive && flags & REGION_FLAG_ATTACKABLE_ALLIES != 0,
        center: Vec3::new(cx as f32, cy as f32, cz as f32),
        half_extents_xy: [rx.max(0) as f32, ry.max(0) as f32],
        points_axis,
        points_allies,
        points_total,
        inactive,
    })
}

fn parse_link_chunk(raw: &str) -> Vec<TerritoryLinkView> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for tok in raw.split(',') {
        if out.len() >= MAX_DECODED_LINKS {
            break;
        }
        let Some((a_str, b_str)) = tok.trim().split_once('-') else {
            continue;
        };
        let (Ok(a), Ok(b)) = (a_str.parse::<usize>(), b_str.parse::<usize>()) else {
            continue;
        };
        if a == b || a >= MAX_DECODED_REGIONS || b >= MAX_DECODED_REGIONS {
            continue;
        }
        let (from, to) = if a < b { (a, b) } else { (b, a) };
        out.push(TerritoryLinkView { from, to });
    }
    out
}

fn parse_cappoint_chunk(raw: &str) -> Vec<CapturePointView> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for record in raw.split('|') {
        if out.len() >= MAX_DECODED_CAPPOINTS {
            break;
        }
        if let Some(pt) = parse_cappoint_record(record) {
            out.push(pt);
        }
    }
    out
}

fn parse_cappoint_record(record: &str) -> Option<CapturePointView> {
    let mut parts = record.split(',');
    let region_index: usize = parts.next()?.parse().ok()?;
    if region_index >= MAX_DECODED_REGIONS {
        return None;
    }
    let point_index: usize = parts.next()?.parse().ok()?;
    let name = parts.next()?.trim().to_owned();
    if name.is_empty() {
        return None;
    }
    let owner = wire_to_team(parts.next()?.parse().ok()?);
    let capturing_team = wire_to_team(parts.next()?.parse().ok()?);
    let pct = parts.next()?.parse::<u8>().ok()?.min(100);
    let rate10: i16 = parts.next()?.parse().ok()?;
    let stamp_ms: i32 = parts.next()?.parse().ok()?;
    let cx: i32 = parts.next()?.parse().ok()?;
    let cy: i32 = parts.next()?.parse().ok()?;
    let cz: i32 = parts.next()?.parse().ok()?;
    let rad: u16 = parts.next()?.parse().ok()?;
    if rad == 0 {
        return None;
    }

    Some(CapturePointView {
        region_index,
        point_index,
        name,
        owner,
        capturing_team,
        base_progress_pct: f32::from(pct),
        rate_pct_per_sec: f32::from(rate10) * 0.1,
        stamp_ms,
        origin: Vec3::new(cx as f32, cy as f32, cz as f32),
        radius: f32::from(rad),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_server_wire_configstrings_overlay_and_smooth_capture_bar() {
        let mut hud = TerritoryHudState::new();
        hud.set_local_team(Team::Axis);
        assert!(!hud.is_active());

        // Exact wire payloads matching `etgold-server/src/territory.rs::encode_configstrings`.
        let meta = "v=1;m=0;rc=3;lc=2;at=0;lt=0;as=20;ls=10;af=-1;w=0;wh=1:40";
        let region_flags_hq_axis = REGION_FLAG_HQ_AXIS;
        let region_flags_mid = REGION_FLAG_CONTESTED
            | REGION_FLAG_FORWARD_SPAWN
            | REGION_FLAG_ATTACKABLE_AXIS
            | REGION_FLAG_ATTACKABLE_ALLIES;
        let region_flags_hq_allies = REGION_FLAG_HQ_ALLIES;
        let regions_payload = format!(
            "0,axis_hq,Axis Base,1,1,100,{region_flags_hq_axis},-3000,0,64,1000,1000,1,0,1|\
             1,bridge,River Bridge,0,1,40,{region_flags_mid},0,0,64,1000,1000,0,0,1|\
             2,allies_hq,Allies Base,2,2,100,{region_flags_hq_allies},3000,0,64,1000,1000,0,1,1"
        );
        let links_payload = "0-1,1-2";
        // Capture point A at (0, 0, 64), radius 256, 40% at t=10_000 ms, +15.0%/sec (rate10=150).
        let caps_payload = "1,0,A,0,1,40,150,10000,0,0,64,256";

        assert!(hud.apply_configstring(CS_TERRITORY_META, meta, 10_000));
        assert!(hud.apply_configstring(CS_TERRITORY_REGIONS_BASE, &regions_payload, 10_000));
        assert!(hud.apply_configstring(CS_TERRITORY_LINKS_BASE, links_payload, 10_000));
        assert!(hud.apply_configstring(CS_TERRITORY_CAPPOINTS_BASE, caps_payload, 10_000));
        assert!(!hud.apply_configstring(0, "unrelated_serverinfo", 10_000));

        assert!(hud.is_active());
        assert_eq!(hud.declared_region_count(), 3);
        assert_eq!(hud.declared_link_count(), 2);
        let overlay = hud.map_overlay();
        assert_eq!(overlay.mode, TerritoryPreset::Territory);
        assert_eq!(overlay.axis_score, 20);
        assert_eq!(overlay.allies_score, 10);
        assert_eq!(overlay.hold_team, Some(Team::Axis));
        assert_eq!(overlay.hold_progress_pct, 40);
        assert_eq!(overlay.regions.len(), 3);
        assert_eq!(overlay.regions[0].is_hq_team, Some(Team::Axis));
        assert!(overlay.regions[1].contested);
        assert!(overlay.regions[1].has_forward_spawn);
        assert_eq!(overlay.regions[2].is_hq_team, Some(Team::Allies));
        assert_eq!(
            overlay.links,
            vec![
                TerritoryLinkView { from: 0, to: 1 },
                TerritoryLinkView { from: 1, to: 2 },
            ]
        );

        // Local player standing inside Bridge point A at t = 12_000 ms (+2.0s * 15%/s = 70%).
        let bar = hud
            .active_capture_zone(Vec3::new(64.0, 0.0, 64.0), 12_000)
            .expect("player inside point A sees capture bar");
        assert_eq!(bar.region_name, "River Bridge");
        assert_eq!(bar.point_name, "A");
        assert_eq!(bar.capturing_team, Team::Axis);
        assert_eq!(bar.progress_pct, 70);
        assert!((bar.progress - 0.70).abs() < 1e-4);
        assert!(bar.contested);

        // Player outside capture radius sees no active bar.
        assert!(
            hud.active_capture_zone(Vec3::new(2000.0, 0.0, 64.0), 12_000)
                .is_none()
        );
    }

    #[test]
    fn decodes_optional_inactive_ext_flag_and_defaults_to_active() {
        let mut hud = TerritoryHudState::new();
        hud.apply_configstring(
            CS_TERRITORY_META,
            "v=1;m=0;rc=3;lc=0;at=0;lt=0;as=0;ls=0;af=-1;w=0;wh=0:0",
            1000,
        );
        // Legacy 15-field record, explicit active (0), and inactive (1) with stray flag bits set.
        let mixed = REGION_FLAG_ATTACKABLE_AXIS | REGION_FLAG_FORWARD_SPAWN | REGION_FLAG_CUT_OFF;
        let payload = format!(
            "0,old,Old Server,0,0,0,{mixed},0,0,0,512,512,0,0,1|\
             1,live,Live Region,0,0,0,{mixed},0,0,0,512,512,0,0,1,0|\
             2,radar,Radar Hill,0,0,0,{mixed},0,0,0,512,512,0,0,1,{REGION_EXT_FLAG_INACTIVE}"
        );
        assert!(hud.apply_configstring(CS_TERRITORY_REGIONS_BASE, &payload, 1000));
        let regions = hud.regions();
        assert_eq!(regions.len(), 3);
        assert!(!regions[0].inactive && regions[0].attackable_by_axis);
        assert!(!regions[1].inactive && regions[1].has_forward_spawn);
        assert!(regions[2].inactive);
        assert!(!regions[2].attackable_by_axis && !regions[2].has_forward_spawn);
        assert!(!regions[2].cut_off);
    }

    #[test]
    fn emits_capture_loss_cutoff_reconnect_and_victory_announcements() {
        let mut hud = TerritoryHudState::new();
        hud.set_local_team(Team::Axis);

        hud.apply_configstring(
            CS_TERRITORY_META,
            "v=1;m=0;rc=1;lc=0;at=0;lt=0;as=0;ls=0;af=-1;w=0;wh=0:0",
            1000,
        );
        // Baseline: Axis owns Bridge, supplied.
        hud.apply_configstring(
            CS_TERRITORY_REGIONS_BASE,
            "0,bridge,River Bridge,1,1,100,0,0,0,64,512,512,1,0,1",
            1000,
        );
        assert!(hud.drain_announcements().is_empty());

        // Cut off from HQ (flag bit 4).
        hud.apply_configstring(
            CS_TERRITORY_REGIONS_BASE,
            "0,bridge,River Bridge,1,1,100,4,0,0,64,512,512,1,0,1",
            2000,
        );
        let cut_anns = hud.drain_announcements();
        assert_eq!(cut_anns.len(), 1);
        assert_eq!(
            cut_anns[0].kind,
            TerritoryAnnouncementKind::RegionCutOff {
                region_name: "River Bridge".to_owned(),
                team: Team::Axis,
            }
        );

        // Reconnected to HQ (flag 0).
        hud.apply_configstring(
            CS_TERRITORY_REGIONS_BASE,
            "0,bridge,River Bridge,1,1,100,0,0,0,64,512,512,1,0,1",
            3000,
        );
        let reconn_anns = hud.drain_announcements();
        assert_eq!(reconn_anns.len(), 1);
        assert_eq!(
            reconn_anns[0].kind,
            TerritoryAnnouncementKind::RegionReconnected {
                region_name: "River Bridge".to_owned(),
                team: Team::Axis,
            }
        );

        // Lost to Allies -> RegionLost for local Axis player!
        hud.apply_configstring(
            CS_TERRITORY_REGIONS_BASE,
            "0,bridge,River Bridge,2,2,100,0,0,0,64,512,512,0,1,1",
            4000,
        );
        let loss_anns = hud.drain_announcements();
        assert_eq!(loss_anns.len(), 1);
        assert_eq!(
            loss_anns[0].kind,
            TerritoryAnnouncementKind::RegionLost {
                region_name: "River Bridge".to_owned(),
                to_team: Team::Allies,
            }
        );

        // Recaptured by Axis -> RegionCaptured!
        hud.apply_configstring(
            CS_TERRITORY_REGIONS_BASE,
            "0,bridge,River Bridge,1,1,100,0,0,0,64,512,512,1,0,1",
            5000,
        );
        let cap_anns = hud.drain_announcements();
        assert_eq!(cap_anns.len(), 1);
        assert_eq!(
            cap_anns[0].kind,
            TerritoryAnnouncementKind::RegionCaptured {
                region_name: "River Bridge".to_owned(),
                by_team: Team::Axis,
            }
        );

        // Match won by Axis via meta update.
        hud.apply_configstring(
            CS_TERRITORY_META,
            "v=1;m=0;rc=1;lc=0;at=0;lt=0;as=50;ls=10;af=-1;w=1;wh=0:0",
            6000,
        );
        let win_anns = hud.drain_announcements();
        assert_eq!(win_anns.len(), 1);
        assert_eq!(
            win_anns[0].kind,
            TerritoryAnnouncementKind::MatchWon { winner: Team::Axis }
        );
    }

    #[test]
    fn malformed_untrusted_configstrings_never_panic_or_corrupt_state() {
        let mut hud = TerritoryHudState::new();
        assert!(hud.apply_configstring(CS_TERRITORY_META, "v=999;m=99;rc=999999", 0));
        assert!(!hud.is_active());

        let malformed_regions = concat!(
            "not_a_number|",
            "9999,bad,Name,1,1,200,0,0,0,0,0,0,0,0,0|",
            "0,,EmptyId,1,1,50,0,0,0,0,0,0,0,0,0"
        );
        assert!(hud.apply_configstring(CS_TERRITORY_REGIONS_BASE, malformed_regions, 0));
        assert!(hud.regions().is_empty());

        assert!(hud.apply_configstring(CS_TERRITORY_LINKS_BASE, "bad,1-1,999-2,abc-def", 0));
        assert!(hud.links().is_empty());

        assert!(hud.apply_configstring(
            CS_TERRITORY_CAPPOINTS_BASE,
            "bad|0,0,A,1,1,50,0,0,0,0,0,0",
            0
        ));
        assert!(hud.capture_points().is_empty());
    }

    #[test]
    fn map_overlay_ref_borrows_state_without_cloning() {
        let mut hud = TerritoryHudState::new();
        assert!(hud.apply_configstring(
            CS_TERRITORY_META,
            "v=1;m=1;rc=2;lc=1;at=120;lt=95;as=30;ls=25;af=1;w=0;wh=2:60",
            5000,
        ));
        assert!(hud.apply_configstring(
            CS_TERRITORY_REGIONS_BASE,
            "0,hq_a,Axis HQ,1,1,100,1,-1000,0,0,500,500,1,0,1|\
             1,mid,Bridge,2,1,50,8,0,0,0,500,500,0,1,1",
            5000,
        ));
        assert!(hud.apply_configstring(CS_TERRITORY_LINKS_BASE, "0-1", 5000));
        assert!(hud.apply_configstring(
            CS_TERRITORY_CAPPOINTS_BASE,
            "1,0,A,2,1,50,100,5000,0,0,0,256",
            5000,
        ));

        let borrowed = hud.map_overlay_ref();
        assert_eq!(borrowed.regions.as_ptr(), hud.regions().as_ptr());
        assert_eq!(borrowed.links.as_ptr(), hud.links().as_ptr());
        assert_eq!(
            borrowed.capture_points.as_ptr(),
            hud.capture_points().as_ptr()
        );
        assert_eq!(borrowed.mode, TerritoryPreset::Frontline);
        assert_eq!(borrowed.active_front_index, Some(1));
        assert_eq!(borrowed.axis_tickets, 120);
        assert_eq!(borrowed.allies_tickets, 95);
        assert_eq!(borrowed.axis_score, 30);
        assert_eq!(borrowed.allies_score, 25);
        assert_eq!(borrowed.hold_team, Some(Team::Allies));
        assert_eq!(borrowed.hold_progress_pct, 60);

        let owned = hud.map_overlay();
        assert_eq!(borrowed, owned.as_overlay_ref());
        assert_eq!(borrowed, TerritoryMapOverlayRef::from(&owned));
        assert_eq!(borrowed, TerritoryMapOverlayRef::from(&hud));
    }

    #[test]
    fn decodes_optional_rally_status_and_finds_region_containing_xy() {
        let mut hud = TerritoryHudState::new();
        let meta = "v=1;m=0;rc=1;lc=0;at=0;lt=0;as=0;ls=0;af=-1;w=0;wh=0:0;rl=9/12:84:0:0";
        assert!(hud.apply_configstring(CS_TERRITORY_META, meta, 1000));
        assert_eq!(
            hud.rally_status(),
            Some(FireteamRallyStatus {
                active: true,
                remaining_spawns: 9,
                max_spawns: 12,
                time_left_secs: 84,
                cooldown_secs: 0,
                enemy_blocked: false,
            })
        );
        assert!(hud.apply_configstring(
            CS_TERRITORY_REGIONS_BASE,
            "0,millford,Millford,1,1,100,0,500,-200,64,400,300,1,0,1",
            1000,
        ));
        let found = hud
            .region_containing_xy(Vec3::new(650.0, -100.0, 200.0))
            .expect("point inside XY bounds");
        assert_eq!(found.index, 0);
        assert!(
            hud.region_containing_xy(Vec3::new(2000.0, 0.0, 0.0))
                .is_none()
        );
    }
}
