//! Server-authoritative Territory / Frontline / Conquest simulation engine.

mod capture;
mod init;
mod spawns;
mod supply;

use std::collections::BTreeMap;

use glam::Vec3;

use super::TerritoryMode;
use super::fireteam::ExpandedFireteamManager;
use super::types::{
    ForwardSpawnState, MatchOutcome, PlayerPresence, SpawnOption, SquadRallyPoint, TerritoryConfig,
    TerritoryEvent, TerritoryRegionState, WinReason,
};
use crate::interest::EntityTeam;

/// Complete server-authoritative Territory / Frontline / Conquest state machine.
#[derive(Debug, Clone)]
pub struct TerritoryEngine {
    pub(super) mode: TerritoryMode,
    config: TerritoryConfig,
    pub(super) regions: Vec<TerritoryRegionState>,
    region_index_by_id: BTreeMap<String, usize>,
    pub(super) links: Vec<(usize, usize)>,
    frontline_chain: Vec<usize>,
    axis_tickets: f32,
    allies_tickets: f32,
    pub(super) axis_score: u32,
    pub(super) allies_score: u32,
    pub(super) dominance_hold_team: EntityTeam,
    dominance_hold_ms: i32,
    elapsed_match_ms: i32,
    pub(super) outcome: Option<MatchOutcome>,
    pub(super) forward_spawns: BTreeMap<u32, ForwardSpawnState>,
    next_forward_spawn_id: u32,
    pub(super) rally_points: BTreeMap<u16, SquadRallyPoint>,
    /// Expanded Native fireteam manager (up to 128 players).
    pub fireteams: ExpandedFireteamManager,
    events: Vec<TerritoryEvent>,
    pub(super) revision: u64,
    pub(super) last_encoded_revision: u64,
    pub(super) last_encoded_ms: Option<i32>,
    pub(super) discrete_dirty: bool,
    pub(super) smooth_dirty: bool,
    cached_base_spawns: [Vec<SpawnOption>; 2],
    cached_base_spawns_rev: [u64; 2],
    /// Every authored adjacency edge `(a, b)` (`a < b`) before small-population filtering.
    all_links: Vec<(usize, usize)>,
    /// Per-edge `min_players` thresholds from `territory_link` entities (absent = `0`).
    link_min_players: BTreeMap<(usize, usize), u16>,
    /// Active player count the small-population layout was evaluated with this round.
    population_applied: Option<usize>,
}

impl TerritoryEngine {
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
    /// state changes.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Drain all semantic events accumulated since the previous drain.
    pub fn drain_events(&mut self) -> Vec<TerritoryEvent> {
        std::mem::take(&mut self.events)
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

    /// Active Frontline sector index for HUD & command-map focus (returns `None` outside
    /// [`TerritoryMode::Frontline`]).
    #[must_use]
    pub fn active_front_index(&self) -> Option<usize> {
        if self.mode != TerritoryMode::Frontline || self.frontline_chain.is_empty() {
            return None;
        }
        if let Some(&r_idx) = self
            .frontline_chain
            .iter()
            .find(|&&r_idx| self.regions[r_idx].owner == EntityTeam::Neutral)
        {
            return Some(r_idx);
        }
        if let Some(&r_idx) = self
            .frontline_chain
            .iter()
            .find(|&&r_idx| self.regions[r_idx].contested)
        {
            return Some(r_idx);
        }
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

        if self.update_rally_points(server_time_ms, players) {
            discrete_changed = true;
        }

        let (flipped_regions, enemy_hq_winner, step_discrete, step_smooth) =
            self.step_regions(server_time_ms, dt_sec, players);
        discrete_changed |= step_discrete;
        smooth_changed |= step_smooth;

        if !flipped_regions.is_empty() {
            let _ = self.recompute_supply(true, &flipped_regions);
            discrete_changed = true;
        }

        if let Some(winner) = enemy_hq_winner {
            self.finish_match(MatchOutcome {
                winner: Some(winner),
                reason: WinReason::EnemyHqCaptured,
            });
            return;
        }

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

        if self.dominance_hold_enabled() && total_non_hq > 0 {
            let prev_dom_team = self.dominance_hold_team;
            let prev_dom_pct = self.dominance_hold_pct();
            let threshold = self.dominance_regions_needed_of(total_non_hq);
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
    pub(super) fn mark_discrete_dirty(&mut self) {
        self.revision = self.revision.saturating_add(1);
        self.discrete_dirty = true;
    }

    #[inline]
    pub(super) fn mark_smooth_dirty(&mut self) {
        self.revision = self.revision.saturating_add(1);
        self.smooth_dirty = true;
    }

    pub(super) fn dominance_hold_pct(&self) -> u8 {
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

    /// Whether the dominance-hold win condition is enabled by the config.
    fn dominance_hold_enabled(&self) -> bool {
        self.config.dominance_hold_fraction > 0.0 && self.config.dominance_hold_duration_ms > 0
    }

    /// Non-HQ regions a team must hold (out of `total_non_hq` active ones) to start the
    /// dominance-hold countdown.
    fn dominance_regions_needed_of(&self, total_non_hq: usize) -> usize {
        (((total_non_hq as f32) * self.config.dominance_hold_fraction).ceil() as usize).max(1)
    }

    /// `(hold duration ms, regions needed)` for the HUD countdown and announcer, or `(0, 0)`
    /// when the dominance win condition is disabled.
    pub(super) fn dominance_hold_wire(&self) -> (i32, usize) {
        let (_, _, total_non_hq) = self.count_non_hq_regions();
        if !self.dominance_hold_enabled() || total_non_hq == 0 {
            return (0, 0);
        }
        (
            self.config.dominance_hold_duration_ms,
            self.dominance_regions_needed_of(total_non_hq),
        )
    }

    fn finish_match(&mut self, outcome: MatchOutcome) {
        if self.outcome.is_none() {
            self.outcome = Some(outcome);
            self.events.push(TerritoryEvent::MatchEnded(outcome));
            self.mark_discrete_dirty();
        }
    }
}
