use glam::Vec3;
use serde::{Deserialize, Serialize};

use super::TerritoryPreset;
use super::hud_state::TerritoryHudState;
use crate::classes::Team;

/// Vertical half-height tolerance (Quake units) when testing if the local player stands in a
/// capture zone.
const CAPTURE_ZONE_VERTICAL_TOLERANCE: f32 = 160.0;
/// Maximum extrapolation window (seconds) for client-side time-based capture bar prediction.
const MAX_PREDICT_EXTRAPOLATION_SECS: f32 = 30.0;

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

/// Client-side status of the local fireteam's squad rally point.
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
