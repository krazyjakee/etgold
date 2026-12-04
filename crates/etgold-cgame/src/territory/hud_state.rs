use std::collections::{BTreeMap, VecDeque};

use glam::Vec3;

use super::announcer::{TerritoryCue, TerritoryCueClock, TerritoryCueInput, TerritoryCueTracker};
use super::types::{
    ActiveCaptureZoneHud, CapturePointView, FireteamRallyStatus, TerritoryAnnouncement,
    TerritoryAnnouncementKind, TerritoryLinkView, TerritoryMapOverlay, TerritoryMapOverlayRef,
    TerritoryRegionView,
};
use super::wire_decode::{
    MAX_DECODED_CAPPOINTS, MAX_DECODED_LINKS, MAX_DECODED_REGIONS, is_active_team,
    parse_cappoint_chunk, parse_link_chunk, parse_meta_configstring, parse_region_chunk,
};
use super::{
    CS_TERRITORY_CAPPOINTS_BASE, CS_TERRITORY_END, CS_TERRITORY_LINKS_BASE, CS_TERRITORY_META,
    CS_TERRITORY_REGIONS_BASE, MAX_TERRITORY_CAPPOINT_SLOTS, MAX_TERRITORY_LINK_SLOTS,
    MAX_TERRITORY_REGION_SLOTS, TerritoryPreset, is_territory_configstring,
};
use crate::classes::Team;

/// Hard upper bound on queued HUD announcements.
const MAX_PENDING_ANNOUNCEMENTS: usize = 32;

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
    hold_duration_ms: i32,
    hold_regions_needed: usize,
    rally_status: Option<FireteamRallyStatus>,
    region_slots: [Vec<TerritoryRegionView>; MAX_TERRITORY_REGION_SLOTS],
    link_slots: [Vec<TerritoryLinkView>; MAX_TERRITORY_LINK_SLOTS],
    cappoint_slots: [Vec<CapturePointView>; MAX_TERRITORY_CAPPOINT_SLOTS],
    regions: Vec<TerritoryRegionView>,
    links: Vec<TerritoryLinkView>,
    capture_points: Vec<CapturePointView>,
    prev_regions: BTreeMap<usize, PrevRegionSnapshot>,
    announcements: VecDeque<TerritoryAnnouncement>,
    cues: TerritoryCueTracker,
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
            hold_duration_ms: 0,
            hold_regions_needed: 0,
            rally_status: None,
            region_slots: std::array::from_fn(|_| Vec::new()),
            link_slots: std::array::from_fn(|_| Vec::new()),
            cappoint_slots: std::array::from_fn(|_| Vec::new()),
            regions: Vec::new(),
            links: Vec::new(),
            capture_points: Vec::new(),
            prev_regions: BTreeMap::new(),
            announcements: VecDeque::new(),
            cues: TerritoryCueTracker::default(),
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

    /// Current fireteam rally point status, if reported for the local squad.
    #[must_use]
    pub const fn rally_status(&self) -> Option<FireteamRallyStatus> {
        self.rally_status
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

    /// Milliseconds left on the active dominance-hold countdown, or `None` when no team holds
    /// the threshold or the server does not advertise the hold duration (`hd`).
    #[must_use]
    pub fn dominance_hold_remaining_ms(&self) -> Option<i32> {
        if !self.active
            || self.winner.is_some()
            || self.hold_team.is_none()
            || self.hold_duration_ms <= 0
        {
            return None;
        }
        let left_pct = i64::from(100 - self.hold_progress_pct.min(100));
        Some((i64::from(self.hold_duration_ms) * left_pct / 100) as i32)
    }

    /// Non-HQ regions a team must hold to start the dominance countdown (`None` if unknown).
    #[must_use]
    pub fn dominance_regions_needed(&self) -> Option<usize> {
        (self.hold_regions_needed > 0).then_some(self.hold_regions_needed)
    }

    /// `true` while `team`'s own HQ region is contested (enemy pressure on its capture point).
    #[must_use]
    pub fn hq_under_attack(&self, team: Team) -> bool {
        is_active_team(team)
            && self
                .regions
                .iter()
                .any(|r| r.is_hq_team == Some(team) && r.owner == team && r.contested)
    }

    /// Advance the match-deciding voice / centre-print cue tracker (dominance countdown, match
    /// time warnings, HQ under attack) for the local team at `clock`.
    pub fn step_cues(&mut self, clock: TerritoryCueClock) -> Vec<TerritoryCue> {
        if !self.active {
            return Vec::new();
        }
        let input = TerritoryCueInput {
            local_team: self.local_team,
            clock,
            winner: self.winner,
            hold_team: self.hold_team,
            hold_remaining_ms: self.dominance_hold_remaining_ms(),
            hold_duration_ms: self.hold_duration_ms,
            hold_regions_needed: self.hold_regions_needed,
            hq_under_attack: self.hq_under_attack(self.local_team),
        };
        self.cues.step(&input)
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
        let Some(parsed) = parse_meta_configstring(value, self.rally_status) else {
            return;
        };

        let prev_winner = self.winner;
        self.active = true;
        self.mode = parsed.mode;
        self.declared_region_count = parsed.declared_region_count;
        self.declared_link_count = parsed.declared_link_count;
        self.axis_tickets = parsed.axis_tickets;
        self.allies_tickets = parsed.allies_tickets;
        self.axis_score = parsed.axis_score;
        self.allies_score = parsed.allies_score;
        self.active_front_index = parsed.active_front_index;
        self.winner = parsed.winner;
        self.hold_team = parsed.hold_team;
        self.hold_progress_pct = parsed.hold_progress_pct;
        self.hold_duration_ms = parsed.hold_duration_ms;
        self.hold_regions_needed = parsed.hold_regions_needed;
        self.rally_status = parsed.rally_status;

        if prev_winner.is_none()
            && let Some(win_team) = parsed.winner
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
