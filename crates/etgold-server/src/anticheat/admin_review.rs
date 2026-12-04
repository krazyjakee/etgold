//! Admin review console state and suspicion-scaled vote-kick quorums.

use std::collections::{HashMap, VecDeque};

use super::demo_buffer::EvidenceClip;
use super::suspicion::DEFAULT_SUSPICION_FLAG_THRESHOLD;

/// Maximum evidence clips retained in [`AdminReviewState`].
pub const MAX_ADMIN_CLIPS: usize = 128;

/// Entry shown in the admin flagged-player review queue.
#[derive(Debug, Clone)]
pub struct FlaggedPlayerEntry {
    pub client_num: i32,
    pub player_name: String,
    pub suspicion_score: f32,
    pub clip_ids: Vec<u64>,
    pub reports: Vec<String>,
}

/// Admin review console state: first-person spectate targets, saved clips, and flagged-player
/// review queue.
#[derive(Debug, Default)]
pub struct AdminReviewState {
    /// Mapping from `admin_client_num` -> first-person spectated `target_client_num`.
    spectate_targets: HashMap<i32, i32>,
    /// Saved incident evidence clips indexed by `clip_id` (capped at [`MAX_ADMIN_CLIPS`]).
    clips: VecDeque<EvidenceClip>,
    /// Flagged players awaiting admin review.
    flagged: HashMap<i32, FlaggedPlayerEntry>,
}

impl AdminReviewState {
    /// Create an empty [`AdminReviewState`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clean up per-slot admin review state when `client_num` disconnects:
    /// removes the slot from `flagged` and clears any spectate assignment where `client_num` is
    /// either the spectating admin or the spectated target. Saved [`EvidenceClip`]s are retained
    /// so admins can still inspect rage-quitters.
    pub fn remove_client(&mut self, client_num: i32) {
        self.flagged.remove(&client_num);
        self.spectate_targets
            .retain(|&admin, &mut target| admin != client_num && target != client_num);
    }

    /// Dismiss a player's flag from the admin review queue. Returns `true` if the player was
    /// previously flagged.
    pub fn clear_flag(&mut self, client_num: i32) -> bool {
        self.flagged.remove(&client_num).is_some()
    }

    /// Assign an admin to spectate `target_client` in first-person view.
    pub fn set_first_person_spectate(&mut self, admin_client: i32, target_client: Option<i32>) {
        match target_client {
            Some(target) if target != admin_client => {
                self.spectate_targets.insert(admin_client, target);
            }
            _ => {
                self.spectate_targets.remove(&admin_client);
            }
        }
    }

    /// Look up which player `admin_client` is currently first-person spectating.
    #[must_use]
    pub fn spectate_target(&self, admin_client: i32) -> Option<i32> {
        self.spectate_targets.get(&admin_client).copied()
    }

    /// Store an evidence clip and link it to `client_num`'s flagged review entry.
    ///
    /// When the clip ring exceeds [`MAX_ADMIN_CLIPS`], the evicted `clip_id` is pruned from every
    /// [`FlaggedPlayerEntry`] so no dangling clip IDs remain.
    pub fn record_flag_with_clip(
        &mut self,
        client_num: i32,
        player_name: impl Into<String>,
        suspicion_score: f32,
        report_note: impl Into<String>,
        clip: EvidenceClip,
    ) -> u64 {
        let clip_id = clip.clip_id;
        if self.clips.len() >= MAX_ADMIN_CLIPS
            && let Some(evicted) = self.clips.pop_front()
        {
            let evicted_id = evicted.clip_id;
            for entry in self.flagged.values_mut() {
                entry.clip_ids.retain(|&id| id != evicted_id);
            }
        }
        self.clips.push_back(clip);

        let name = player_name.into();
        let entry = self
            .flagged
            .entry(client_num)
            .or_insert_with(|| FlaggedPlayerEntry {
                client_num,
                player_name: name.clone(),
                suspicion_score,
                clip_ids: Vec::new(),
                reports: Vec::new(),
            });
        entry.player_name = name;
        entry.suspicion_score = entry.suspicion_score.max(suspicion_score);
        if entry.clip_ids.len() >= 16 {
            entry.clip_ids.remove(0);
        }
        entry.clip_ids.push(clip_id);
        if entry.reports.len() >= 16 {
            entry.reports.remove(0);
        }
        entry.reports.push(report_note.into());
        clip_id
    }

    /// Retrieve a saved evidence clip by ID.
    #[must_use]
    pub fn clip(&self, clip_id: u64) -> Option<&EvidenceClip> {
        self.clips.iter().find(|c| c.clip_id == clip_id)
    }

    /// Number of evidence clips currently retained.
    #[must_use]
    pub fn clip_count(&self) -> usize {
        self.clips.len()
    }

    /// Iterate over all retained evidence clips from oldest to newest.
    pub fn clips(&self) -> impl Iterator<Item = &EvidenceClip> {
        self.clips.iter()
    }

    /// Return flagged players sorted by descending suspicion score.
    #[must_use]
    pub fn flagged_players(&self) -> Vec<&FlaggedPlayerEntry> {
        let mut list: Vec<&FlaggedPlayerEntry> = self.flagged.values().collect();
        list.sort_by(|a, b| {
            b.suspicion_score
                .total_cmp(&a.suspicion_score)
                .then_with(|| a.client_num.cmp(&b.client_num))
        });
        list
    }
}

/// Compute the required "yes" vote count for a vote-kick that scales safely with player count
/// (`16..=128` players):
/// - Small matches (`<= 12` players): simple majority + 1 (minimum 3 votes).
/// - Medium matches (`13..=48` players): `55%` of active players.
/// - Large Native battles (`49..=128` players): `35%` of active players (capped at 40 votes so a
///   single team can kick a blatant cheater without needing cross-team unanimity, while still
///   requiring substantial consensus against griefing).
#[must_use]
pub fn scaled_votekick_threshold(active_players: usize) -> usize {
    if active_players <= 4 {
        return active_players.max(1);
    }
    if active_players <= 12 {
        return (active_players / 2 + 1).max(3);
    }
    if active_players <= 48 {
        return (active_players * 55).div_ceil(100);
    }
    ((active_players * 35).div_ceil(100)).clamp(20, 40)
}

/// Compute a suspicion-adjusted vote-kick quorum: starts from [`scaled_votekick_threshold`]
/// and smoothly reduces the required "yes" count by 10%..=25% when the target's suspicion score
/// exceeds [`DEFAULT_SUSPICION_FLAG_THRESHOLD`], while still requiring at least 2 votes in matches
/// with multiple players.
#[must_use]
pub fn suspicion_scaled_votekick_threshold(active_players: usize, suspicion_score: f32) -> usize {
    let base = scaled_votekick_threshold(active_players);
    if !suspicion_score.is_finite()
        || suspicion_score < DEFAULT_SUSPICION_FLAG_THRESHOLD
        || active_players <= 2
    {
        return base;
    }
    let excess = ((suspicion_score.min(100.0) - DEFAULT_SUSPICION_FLAG_THRESHOLD)
        / (100.0 - DEFAULT_SUSPICION_FLAG_THRESHOLD))
        .clamp(0.0, 1.0);
    let factor = 0.90 - 0.15 * excess;
    let scaled = ((base as f32) * factor).ceil() as usize;
    scaled.clamp(2, base)
}
