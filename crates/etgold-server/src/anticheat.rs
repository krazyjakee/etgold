//! Server-side cheat detection signals, rolling server demo buffer with incident evidence clips,
//! and admin review / vote-kick scaling tools (plan §10.4–§10.5, issue #55).
//!
//! Design principle (§10.1): statistical suspicion signals **only flag players for human admin
//! review** and NEVER auto-ban.

use std::collections::{HashMap, VecDeque};

use etgold_net::{EntityState, PlayerState};
use glam::Vec3;
use serde::{Deserialize, Serialize};

/// Default rolling demo buffer capacity: 3 minutes at 20 Hz (`3600` frames).
pub const DEFAULT_DEMO_BUFFER_FRAMES: usize = 3600;
/// Default suspicion score threshold above which a player is flagged for admin review.
pub const DEFAULT_SUSPICION_FLAG_THRESHOLD: f32 = 45.0;
/// Reaction times below this threshold (ms) after an enemy first enters LOS are suspicious.
pub const SUBHUMAN_REACTION_MS: i32 = 90;
/// Minimum single-command angular jump (degrees) directly preceding a hit to count as an aim snap.
pub const AIM_SNAP_THRESHOLD_DEG: f32 = 45.0;
/// Minimum hits before statistical hit/headshot anomaly scoring activates.
pub const MIN_STAT_SAMPLE_SHOTS: u32 = 25;

/// Categories of server-observed suspicion signals (§10.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SuspicionSignalKind {
    /// Repeated sub-human reaction time from enemy becoming visible to firing/aiming.
    SubhumanReaction,
    /// Large instantaneous view-angle snap immediately before landing a hit.
    AimSnapBeforeHit,
    /// Hit or headshot rate far above both the player's own history and the server average.
    StatisticalAnomaly,
    /// Aiming at or firing toward an enemy the shooter was never sent by LOS filtering.
    HiddenTargetTracking,
}

/// Single recorded suspicion event attached to a player's review dossier.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SuspicionEvent {
    /// Server simulation time (ms).
    pub server_time_ms: i32,
    /// Signal category.
    pub kind: SuspicionSignalKind,
    /// Incremental score added for this observation.
    pub score_delta: f32,
    /// Human-readable detail for admins.
    pub detail: String,
}

/// Per-player rolling suspicion statistics and admin flag state.
#[derive(Debug, Clone, Default)]
pub struct PlayerSuspicionProfile {
    /// Cumulative suspicion score (clamped `0.0..=100.0`).
    pub score: f32,
    /// Total shots fired by this player.
    pub shots_fired: u32,
    /// Total shots that hit an enemy.
    pub shots_hit: u32,
    /// Total headshots landed.
    pub headshots: u32,
    /// Historical baseline headshot ratio from earlier sessions/rounds (optional).
    pub baseline_headshot_rate: Option<f32>,
    /// Timestamp (ms) when each enemy `client_num` first became visible to this player.
    enemy_visible_since: HashMap<i32, i32>,
    /// Last view angles `[pitch, yaw, roll]` observed on the previous command.
    last_view_angles: Option<Vec3>,
    /// Recent suspicion events (bounded to 128).
    pub events: VecDeque<SuspicionEvent>,
    /// Whether this player has already been flagged for admin review.
    pub flagged: bool,
}

impl PlayerSuspicionProfile {
    /// Current hit rate (`0.0..=1.0`).
    #[must_use]
    pub fn hit_rate(&self) -> f32 {
        if self.shots_fired == 0 {
            0.0
        } else {
            self.shots_hit as f32 / self.shots_fired as f32
        }
    }

    /// Current headshot ratio among hits (`0.0..=1.0`).
    #[must_use]
    pub fn headshot_rate(&self) -> f32 {
        if self.shots_hit == 0 {
            0.0
        } else {
            self.headshots as f32 / self.shots_hit as f32
        }
    }

    fn push_event(&mut self, event: SuspicionEvent) {
        self.score = (self.score + event.score_delta).clamp(0.0, 100.0);
        if self.events.len() >= 128 {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }
}

/// Server-wide rolling hit & headshot averages used to normalize per-player anomaly scores.
#[derive(Debug, Clone, Default)]
pub struct ServerCombatBaseline {
    pub total_shots: u64,
    pub total_hits: u64,
    pub total_headshots: u64,
}

impl ServerCombatBaseline {
    /// Server-wide average hit rate (defaults to `0.25` when samples are low).
    #[must_use]
    pub fn average_hit_rate(&self) -> f32 {
        if self.total_shots < 100 {
            0.25
        } else {
            self.total_hits as f32 / self.total_shots as f32
        }
    }

    /// Server-wide average headshot ratio among hits (defaults to `0.15` when samples are low).
    #[must_use]
    pub fn average_headshot_rate(&self) -> f32 {
        if self.total_hits < 50 {
            0.15
        } else {
            self.total_headshots as f32 / self.total_hits as f32
        }
    }
}

/// Tracks suspicion signals across all connected players without ever issuing automatic bans.
#[derive(Debug)]
pub struct SuspicionTracker {
    profiles: HashMap<i32, PlayerSuspicionProfile>,
    baseline: ServerCombatBaseline,
    flag_threshold: f32,
}

impl Default for SuspicionTracker {
    fn default() -> Self {
        Self::new(DEFAULT_SUSPICION_FLAG_THRESHOLD)
    }
}

impl SuspicionTracker {
    /// Create a new [`SuspicionTracker`] with the given admin-review flag threshold.
    #[must_use]
    pub fn new(flag_threshold: f32) -> Self {
        Self {
            profiles: HashMap::new(),
            baseline: ServerCombatBaseline::default(),
            flag_threshold: flag_threshold.clamp(1.0, 100.0),
        }
    }

    /// Remove state for a disconnected player.
    pub fn remove_client(&mut self, client_num: i32) {
        self.profiles.remove(&client_num);
    }

    /// Look up a player's suspicion profile.
    #[must_use]
    pub fn profile(&self, client_num: i32) -> Option<&PlayerSuspicionProfile> {
        self.profiles.get(&client_num)
    }

    /// Seed a player's historical headshot rate baseline (e.g. from prior rounds).
    pub fn set_player_baseline_headshot_rate(&mut self, client_num: i32, rate: f32) {
        let profile = self.profiles.entry(client_num).or_default();
        profile.baseline_headshot_rate = Some(rate.clamp(0.0, 1.0));
    }

    /// Update the set of enemies currently visible to `observer` from the LOS interest manager.
    ///
    /// Newly visible enemies are timestamped with `server_time_ms`; enemies no longer visible are
    /// cleared so re-peeks measure fresh reaction times.
    pub fn update_visible_enemies(
        &mut self,
        observer: i32,
        visible_enemies: &[i32],
        server_time_ms: i32,
    ) {
        let profile = self.profiles.entry(observer).or_default();
        profile
            .enemy_visible_since
            .retain(|enemy, _| visible_enemies.contains(enemy));
        for &enemy in visible_enemies {
            profile
                .enemy_visible_since
                .entry(enemy)
                .or_insert(server_time_ms);
        }
    }

    /// Record a player command's aim update, firing action, and target alignment.
    ///
    /// Returns `true` if this observation caused the player to cross into flagged-for-review state
    /// for the first time (signaling the server to save a clip from [`RollingDemoBuffer`]).
    #[allow(clippy::too_many_arguments)]
    pub fn record_command(
        &mut self,
        client_num: i32,
        server_time_ms: i32,
        view_angles: Vec3,
        fired: bool,
        hit_target: Option<(i32, bool)>,
        aimed_at_hidden_enemy: Option<i32>,
    ) -> bool {
        let profile = self.profiles.entry(client_num).or_default();

        // 1. Measure angular snap since the previous command.
        let angle_delta_deg = profile
            .last_view_angles
            .map_or(0.0, |prev| angular_delta_degrees(prev, view_angles));
        profile.last_view_angles = Some(view_angles);

        // 2. Hidden-enemy tracking / shooting (strongest signal because LOS filtering never sent
        //    this enemy to an honest client).
        if let Some(hidden_enemy) = aimed_at_hidden_enemy {
            let delta = if fired { 18.0 } else { 8.0 };
            profile.push_event(SuspicionEvent {
                server_time_ms,
                kind: SuspicionSignalKind::HiddenTargetTracking,
                score_delta: delta,
                detail: format!(
                    "tracked/fired at hidden enemy {hidden_enemy} never sent in snapshots"
                ),
            });
        }

        // 3. Reaction time & aim-snap checks on hits/shots against visible enemies.
        if fired {
            profile.shots_fired = profile.shots_fired.saturating_add(1);
            self.baseline.total_shots = self.baseline.total_shots.saturating_add(1);
        }

        if let Some((target_num, is_headshot)) = hit_target {
            profile.shots_hit = profile.shots_hit.saturating_add(1);
            self.baseline.total_hits = self.baseline.total_hits.saturating_add(1);
            if is_headshot {
                profile.headshots = profile.headshots.saturating_add(1);
                self.baseline.total_headshots = self.baseline.total_headshots.saturating_add(1);
            }

            if let Some(&visible_since) = profile.enemy_visible_since.get(&target_num) {
                let reaction_ms = server_time_ms.saturating_sub(visible_since);
                if (0..SUBHUMAN_REACTION_MS).contains(&reaction_ms) {
                    profile.push_event(SuspicionEvent {
                        server_time_ms,
                        kind: SuspicionSignalKind::SubhumanReaction,
                        score_delta: 12.0,
                        detail: format!(
                            "hit enemy {target_num} {reaction_ms}ms after becoming visible"
                        ),
                    });
                }
            }

            if angle_delta_deg >= AIM_SNAP_THRESHOLD_DEG {
                profile.push_event(SuspicionEvent {
                    server_time_ms,
                    kind: SuspicionSignalKind::AimSnapBeforeHit,
                    score_delta: 14.0,
                    detail: format!(
                        "{angle_delta_deg:.1} deg snap right before hitting enemy {target_num}"
                    ),
                });
            }

            // 4. Statistical hit/headshot anomaly check once enough samples exist.
            if profile.shots_fired >= MIN_STAT_SAMPLE_SHOTS {
                let srv_hs = self.baseline.average_headshot_rate();
                let own_hs = profile.baseline_headshot_rate.unwrap_or(srv_hs);
                let ref_hs = srv_hs.max(own_hs).max(0.15);
                if profile.headshot_rate() > (ref_hs * 3.0).min(0.80) && profile.headshots >= 10 {
                    profile.push_event(SuspicionEvent {
                        server_time_ms,
                        kind: SuspicionSignalKind::StatisticalAnomaly,
                        score_delta: 10.0,
                        detail: format!(
                            "headshot rate {:.0}% vs baseline {:.0}%",
                            profile.headshot_rate() * 100.0,
                            ref_hs * 100.0
                        ),
                    });
                }
            }
        }

        if !profile.flagged && profile.score >= self.flag_threshold {
            profile.flagged = true;
            return true;
        }
        false
    }

    /// Return all currently flagged client numbers sorted by descending suspicion score.
    #[must_use]
    pub fn flagged_clients(&self) -> Vec<(i32, f32)> {
        let mut out: Vec<(i32, f32)> = self
            .profiles
            .iter()
            .filter(|(_, p)| p.flagged)
            .map(|(&c, p)| (c, p.score))
            .collect();
        out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out
    }
}

/// Snapshot of server world state stored in the rolling server demo ring buffer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerDemoFrame {
    /// Server simulation time (ms).
    pub server_time_ms: i32,
    /// Active player states across connected slots.
    pub players: Vec<PlayerState>,
    /// Active world entities at this tick.
    pub entities: Vec<EntityState>,
}

/// Immutable incident clip sliced out of [`RollingDemoBuffer`] on player report or admin flag.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceClip {
    /// Monotonic clip identifier.
    pub clip_id: u64,
    /// Subject player slot number.
    pub subject_client: i32,
    /// Map name when the clip was captured.
    pub map_name: String,
    /// Human-readable reason (report text or suspicion summary).
    pub reason: String,
    /// First and last server timestamps in the clip.
    pub start_time_ms: i32,
    pub end_time_ms: i32,
    /// Recorded server frames covering the incident window.
    pub frames: Vec<ServerDemoFrame>,
}

/// Bounded rolling server demo buffer retaining the last N frames across all players (§10.5).
#[derive(Debug)]
pub struct RollingDemoBuffer {
    frames: VecDeque<ServerDemoFrame>,
    max_frames: usize,
    next_clip_id: u64,
}

impl Default for RollingDemoBuffer {
    fn default() -> Self {
        Self::new(DEFAULT_DEMO_BUFFER_FRAMES)
    }
}

impl RollingDemoBuffer {
    /// Create a new bounded [`RollingDemoBuffer`].
    #[must_use]
    pub fn new(max_frames: usize) -> Self {
        let cap = max_frames.clamp(1, 14_400);
        Self {
            frames: VecDeque::with_capacity(cap.min(256)),
            max_frames: cap,
            next_clip_id: 1,
        }
    }

    /// Append a server frame, evicting the oldest frame when at capacity.
    pub fn push_frame(&mut self, frame: ServerDemoFrame) {
        if self.frames.len() >= self.max_frames {
            self.frames.pop_front();
        }
        self.frames.push_back(frame);
    }

    /// Number of buffered frames currently retained.
    #[must_use]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Returns `true` if no frames are currently buffered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Slice an immutable [`EvidenceClip`] covering the last `window_ms` of buffered frames.
    #[must_use]
    pub fn capture_clip(
        &mut self,
        subject_client: i32,
        map_name: impl Into<String>,
        reason: impl Into<String>,
        window_ms: i32,
    ) -> EvidenceClip {
        let end_time = self.frames.back().map_or(0, |f| f.server_time_ms);
        let cutoff = end_time.saturating_sub(window_ms.max(0));
        let frames: Vec<ServerDemoFrame> = self
            .frames
            .iter()
            .filter(|f| f.server_time_ms >= cutoff)
            .cloned()
            .collect();
        let start_time = frames.first().map_or(end_time, |f| f.server_time_ms);
        let clip_id = self.next_clip_id;
        self.next_clip_id = self.next_clip_id.wrapping_add(1);

        EvidenceClip {
            clip_id,
            subject_client,
            map_name: map_name.into(),
            reason: reason.into(),
            start_time_ms: start_time,
            end_time_ms: end_time,
            frames,
        }
    }
}

/// Entry shown in the admin flagged-player review queue (§10.5).
#[derive(Debug, Clone)]
pub struct FlaggedPlayerEntry {
    pub client_num: i32,
    pub player_name: String,
    pub suspicion_score: f32,
    pub clip_ids: Vec<u64>,
    pub reports: Vec<String>,
}

/// Admin review console state: first-person spectate targets, saved clips, and flagged-player
/// review queue (§10.5).
#[derive(Debug, Default)]
pub struct AdminReviewState {
    /// Mapping from `admin_client_num` -> first-person spectated `target_client_num`.
    spectate_targets: HashMap<i32, i32>,
    /// Saved incident evidence clips indexed by `clip_id` (capped at 128).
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
    pub fn record_flag_with_clip(
        &mut self,
        client_num: i32,
        player_name: impl Into<String>,
        suspicion_score: f32,
        report_note: impl Into<String>,
        clip: EvidenceClip,
    ) -> u64 {
        let clip_id = clip.clip_id;
        if self.clips.len() >= 128 {
            self.clips.pop_front();
        }
        self.clips.push_back(clip);

        let entry = self
            .flagged
            .entry(client_num)
            .or_insert_with(|| FlaggedPlayerEntry {
                client_num,
                player_name: player_name.into(),
                suspicion_score,
                clip_ids: Vec::new(),
                reports: Vec::new(),
            });
        entry.suspicion_score = entry.suspicion_score.max(suspicion_score);
        if entry.clip_ids.len() < 16 {
            entry.clip_ids.push(clip_id);
        }
        if entry.reports.len() < 16 {
            entry.reports.push(report_note.into());
        }
        clip_id
    }

    /// Retrieve a saved evidence clip by ID.
    #[must_use]
    pub fn clip(&self, clip_id: u64) -> Option<&EvidenceClip> {
        self.clips.iter().find(|c| c.clip_id == clip_id)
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
/// (16..=128 players, §10.5):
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

fn angular_delta_degrees(a: Vec3, b: Vec3) -> f32 {
    let dp = wrap_angle_180(b.x - a.x);
    let dy = wrap_angle_180(b.y - a.y);
    (dp * dp + dy * dy).sqrt()
}

fn wrap_angle_180(mut deg: f32) -> f32 {
    while deg > 180.0 {
        deg -= 360.0;
    }
    while deg < -180.0 {
        deg += 360.0;
    }
    deg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_cheating_bot_is_flagged_with_clip_while_honest_player_is_not() {
        let mut tracker = SuspicionTracker::default();
        let mut demo = RollingDemoBuffer::new(200);
        let mut admin = AdminReviewState::new();

        // Populate rolling demo buffer.
        for tick in 0..30 {
            demo.push_frame(ServerDemoFrame {
                server_time_ms: tick * 50,
                players: Vec::new(),
                entities: Vec::new(),
            });
        }

        // Honest player (client 1): normal 250ms reaction, smooth 8-deg aim, no hidden targets.
        tracker.update_visible_enemies(1, &[10], 100);
        for i in 0..20 {
            let t = 400 + i * 100;
            let newly_flagged = tracker.record_command(
                1,
                t,
                Vec3::new(0.0, (i as f32) * 4.0, 0.0),
                i % 2 == 0,
                (i % 4 == 0).then_some((10, false)),
                None,
            );
            assert!(!newly_flagged);
        }
        assert!(tracker.flagged_clients().is_empty());

        // Seeded cheating bot (client 2): 25ms reaction, 90-deg snap before hits, aims at hidden
        // enemies never sent in snapshots.
        tracker.update_visible_enemies(2, &[10], 1000);
        let mut flagged_triggered = false;
        let _ = tracker.record_command(2, 1000, Vec3::ZERO, false, None, Some(11));
        for step in 0..3 {
            let t = 1025 + step * 50;
            let yaw = if step % 2 == 0 { 90.0 } else { 0.0 };
            if tracker.record_command(
                2,
                t,
                Vec3::new(0.0, yaw, 0.0),
                true,
                Some((10, true)),
                Some(12),
            ) {
                flagged_triggered = true;
                let clip = demo.capture_clip(2, "tank_arena", "suspicion threshold", 1000);
                assert!(!clip.frames.is_empty());
                admin.record_flag_with_clip(
                    2,
                    "CheaterBot",
                    tracker.profile(2).unwrap().score,
                    "automated suspicion flag",
                    clip,
                );
            }
        }

        assert!(flagged_triggered);
        assert_eq!(tracker.flagged_clients().len(), 1);
        assert_eq!(tracker.flagged_clients()[0].0, 2);
        assert_eq!(admin.flagged_players().len(), 1);
        let clip_id = admin.flagged_players()[0].clip_ids[0];
        assert!(admin.clip(clip_id).is_some());
    }

    #[test]
    fn scaled_votekick_threshold_scales_from_small_to_128_players() {
        assert_eq!(scaled_votekick_threshold(8), 5);
        assert_eq!(scaled_votekick_threshold(32), 18);
        assert_eq!(scaled_votekick_threshold(64), 23);
        assert_eq!(scaled_votekick_threshold(128), 40);
    }

    #[test]
    fn admin_spectate_assignment_prevents_self_spectate() {
        let mut admin = AdminReviewState::new();
        admin.set_first_person_spectate(0, Some(0));
        assert_eq!(admin.spectate_target(0), None);
        admin.set_first_person_spectate(0, Some(5));
        assert_eq!(admin.spectate_target(0), Some(5));
        admin.set_first_person_spectate(0, None);
        assert_eq!(admin.spectate_target(0), None);
    }
}
