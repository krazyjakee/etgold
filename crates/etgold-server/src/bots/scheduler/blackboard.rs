use std::collections::HashMap;

use crate::bots::path::BotTeam;

/// Per-goal concurrency caps mirroring Omni-bot's `MaxUsers_InProgress` and `MaxUsers_InUse`
/// reservation model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GoalSlotCaps {
    /// Maximum teammates simultaneously travelling toward this goal (`InProgress`).
    pub max_in_progress: usize,
    /// Maximum teammates simultaneously occupying/operating this goal (`InUse`).
    pub max_in_use: usize,
}

impl Default for GoalSlotCaps {
    fn default() -> Self {
        Self {
            max_in_progress: 2,
            max_in_use: 1,
        }
    }
}

impl GoalSlotCaps {
    /// Convenience constructor for explicit `(in_progress, in_use)` limits.
    #[inline]
    #[must_use]
    pub const fn new(max_in_progress: usize, max_in_use: usize) -> Self {
        Self {
            max_in_progress,
            max_in_use,
        }
    }
}

/// Reservation phase of a bot on a shared team goal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GoalReservationPhase {
    /// Bot is en route to the goal (`MaxUsers_InProgress`).
    InProgress,
    /// Bot has arrived and is actively operating/occupying the goal (`MaxUsers_InUse`).
    InUse,
}

#[derive(Debug, Clone, Default)]
struct GoalSlotState {
    caps: GoalSlotCaps,
    in_progress: Vec<usize>,
    in_use: Vec<usize>,
}

/// Shared per-team coordination blackboard preventing bot dogpiling (`MaxUsers_InProgress` /
/// `MaxUsers_InUse`) and pathfinding thrash (`BlackboardDelay`) at 128–256 player scale.
#[derive(Debug, Clone, Default)]
pub struct TeamBlackboard {
    slots: HashMap<(BotTeam, u64), GoalSlotState>,
    delays: HashMap<(usize, u64), u64>,
}

impl TeamBlackboard {
    /// Create an empty [`TeamBlackboard`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear all reservations and delays (e.g. on map change or round restart).
    pub fn clear(&mut self) {
        self.slots.clear();
        self.delays.clear();
    }

    /// Configure explicit `MaxUsers_InProgress` / `MaxUsers_InUse` caps for `(team, goal_id)`.
    pub fn set_goal_caps(&mut self, team: BotTeam, goal_id: u64, caps: GoalSlotCaps) {
        let entry = self.slots.entry((team, goal_id)).or_default();
        entry.caps = caps;
    }

    /// Update only `MaxUsers_InProgress` for `(team, goal_id)` while preserving `MaxUsers_InUse`.
    pub fn set_max_users_in_progress(
        &mut self,
        team: BotTeam,
        goal_id: u64,
        max_in_progress: usize,
    ) {
        let entry = self.slots.entry((team, goal_id)).or_default();
        entry.caps.max_in_progress = max_in_progress;
    }

    /// Update only `MaxUsers_InUse` for `(team, goal_id)` while preserving `MaxUsers_InProgress`.
    pub fn set_max_users_in_use(&mut self, team: BotTeam, goal_id: u64, max_in_use: usize) {
        let entry = self.slots.entry((team, goal_id)).or_default();
        entry.caps.max_in_use = max_in_use;
    }

    /// Currently configured [`GoalSlotCaps`] for `(team, goal_id)` (or default caps if unset).
    #[must_use]
    pub fn goal_caps(&self, team: BotTeam, goal_id: u64) -> GoalSlotCaps {
        self.slots
            .get(&(team, goal_id))
            .map_or_else(GoalSlotCaps::default, |s| s.caps)
    }

    /// Record a per-bot `BlackboardDelay` cooldown so `bot_slot` skips `goal_id` until
    /// `now_ms + duration_ms`.
    pub fn set_delay(&mut self, bot_slot: usize, goal_id: u64, duration_ms: u64, now_ms: u64) {
        if duration_ms == 0 {
            self.delays.remove(&(bot_slot, goal_id));
            return;
        }
        let expires = now_ms.saturating_add(duration_ms);
        self.delays
            .entry((bot_slot, goal_id))
            .and_modify(|prev| *prev = (*prev).max(expires))
            .or_insert(expires);
    }

    /// Returns `true` if `bot_slot` is currently under a `BlackboardDelay` for `goal_id`.
    #[inline]
    #[must_use]
    pub fn is_delayed(&self, bot_slot: usize, goal_id: u64, now_ms: u64) -> bool {
        self.delays
            .get(&(bot_slot, goal_id))
            .is_some_and(|&expires| now_ms < expires)
    }

    /// Remove expired `BlackboardDelay` entries to keep memory bounded across long matches.
    pub fn prune_expired_delays(&mut self, now_ms: u64) {
        self.delays.retain(|_, &mut expires| now_ms < expires);
    }

    /// Returns `true` if `bot_slot` is not delayed and either already holds a reservation for
    /// `(team, goal_id)` in `phase` or a free slot exists under the configured cap.
    #[must_use]
    pub fn can_reserve(
        &self,
        team: BotTeam,
        bot_slot: usize,
        goal_id: u64,
        phase: GoalReservationPhase,
        now_ms: u64,
    ) -> bool {
        if self.is_delayed(bot_slot, goal_id, now_ms) {
            return false;
        }
        let Some(state) = self.slots.get(&(team, goal_id)) else {
            let defaults = GoalSlotCaps::default();
            return match phase {
                GoalReservationPhase::InProgress => defaults.max_in_progress > 0,
                GoalReservationPhase::InUse => defaults.max_in_use > 0,
            };
        };
        match phase {
            GoalReservationPhase::InProgress => {
                state.in_progress.contains(&bot_slot)
                    || state.in_use.contains(&bot_slot)
                    || state.in_progress.len() < state.caps.max_in_progress
            }
            GoalReservationPhase::InUse => {
                state.in_use.contains(&bot_slot) || state.in_use.len() < state.caps.max_in_use
            }
        }
    }

    /// Attempt to reserve `(team, goal_id)` in `phase` for `bot_slot`.
    ///
    /// Promoting a bot from [`GoalReservationPhase::InProgress`] to [`GoalReservationPhase::InUse`]
    /// atomically vacates its `InProgress` slot once the `InUse` slot is acquired.
    pub fn reserve(
        &mut self,
        team: BotTeam,
        bot_slot: usize,
        goal_id: u64,
        phase: GoalReservationPhase,
        now_ms: u64,
    ) -> bool {
        if self.is_delayed(bot_slot, goal_id, now_ms) {
            return false;
        }
        let state = self.slots.entry((team, goal_id)).or_default();
        match phase {
            GoalReservationPhase::InProgress => {
                if state.in_progress.contains(&bot_slot) || state.in_use.contains(&bot_slot) {
                    return true;
                }
                if state.in_progress.len() >= state.caps.max_in_progress {
                    return false;
                }
                state.in_progress.push(bot_slot);
                true
            }
            GoalReservationPhase::InUse => {
                if state.in_use.contains(&bot_slot) {
                    return true;
                }
                if state.in_use.len() >= state.caps.max_in_use {
                    return false;
                }
                state.in_progress.retain(|&s| s != bot_slot);
                state.in_use.push(bot_slot);
                true
            }
        }
    }

    /// Release any `InProgress` or `InUse` reservation held by `bot_slot` on `(team, goal_id)`.
    pub fn release(&mut self, team: BotTeam, bot_slot: usize, goal_id: u64) {
        if let Some(state) = self.slots.get_mut(&(team, goal_id)) {
            state.in_progress.retain(|&s| s != bot_slot);
            state.in_use.retain(|&s| s != bot_slot);
        }
    }

    /// Release every reservation held by `bot_slot` across all goals (e.g. on death, team switch,
    /// or disconnect).
    pub fn release_all_for_bot(&mut self, bot_slot: usize) {
        for state in self.slots.values_mut() {
            state.in_progress.retain(|&s| s != bot_slot);
            state.in_use.retain(|&s| s != bot_slot);
        }
    }

    /// Current number of teammates reserving `(team, goal_id)` in `InProgress`.
    #[must_use]
    pub fn users_in_progress(&self, team: BotTeam, goal_id: u64) -> usize {
        self.slots
            .get(&(team, goal_id))
            .map_or(0, |s| s.in_progress.len())
    }

    /// Current number of teammates occupying `(team, goal_id)` in `InUse`.
    #[must_use]
    pub fn users_in_use(&self, team: BotTeam, goal_id: u64) -> usize {
        self.slots
            .get(&(team, goal_id))
            .map_or(0, |s| s.in_use.len())
    }
}
