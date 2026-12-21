//! Server-observed player suspicion signals and per-player scoring.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::game_abi::HostCombatEvent;

/// Default suspicion score threshold above which a player is flagged for admin review.
pub const DEFAULT_SUSPICION_FLAG_THRESHOLD: f32 = 45.0;
/// Default passive suspicion decay rate in points per second.
pub const DEFAULT_SUSPICION_DECAY_PER_SEC: f32 = 0.25;
/// Reaction times below this threshold (ms) after an enemy first enters LOS are suspicious.
pub const SUBHUMAN_REACTION_MS: i32 = 90;
/// Minimum single-command angular jump (degrees) directly preceding a hit to count as an aim snap.
pub const AIM_SNAP_THRESHOLD_DEG: f32 = 45.0;
/// Minimum hits before statistical hit/headshot anomaly scoring activates.
pub const MIN_STAT_SAMPLE_SHOTS: u32 = 25;
/// Minimum interval (ms) between consecutive `StatisticalAnomaly` score additions.
pub const STAT_ANOMALY_COOLDOWN_MS: i32 = 30_000;

/// Categories of server-observed suspicion signals.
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
    /// Most recent cached view-angle delta (degrees) observed via `record_view_angles`.
    last_angle_delta_deg: f32,
    /// Server timestamp (ms) when `last_angle_delta_deg` was recorded.
    last_angle_delta_time_ms: i32,
    /// Last server timestamp (ms) used for time-based suspicion decay.
    last_update_time_ms: Option<i32>,
    /// Last server timestamp (ms) when a `StatisticalAnomaly` penalty was applied.
    last_stat_anomaly_ms: Option<i32>,
    /// Recent suspicion events (bounded to 128).
    pub events: VecDeque<SuspicionEvent>,
    /// Whether this player has already been flagged for admin review.
    pub flagged: bool,
}

impl PlayerSuspicionProfile {
    /// Current headshot ratio among hits (`0.0..=1.0`).
    #[must_use]
    pub fn headshot_rate(&self) -> f32 {
        if self.shots_hit == 0 {
            0.0
        } else {
            self.headshots as f32 / self.shots_hit as f32
        }
    }

    fn apply_decay(&mut self, server_time_ms: i32, decay_per_sec: f32) {
        if let Some(prev_ms) = self.last_update_time_ms {
            let dt_ms = server_time_ms.saturating_sub(prev_ms);
            if dt_ms > 0 && decay_per_sec > 0.0 && self.score > 0.0 {
                let decay = (dt_ms as f32 / 1000.0) * decay_per_sec;
                self.score = (self.score - decay).max(0.0);
            }
        }
        self.last_update_time_ms = Some(server_time_ms);
    }

    fn push_event(&mut self, event: SuspicionEvent) {
        self.score = (self.score + event.score_delta).clamp(0.0, 100.0);
        if self.events.len() >= 128 {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }
}

/// Server-wide rolling hit and headshot averages used to normalize per-player anomaly scores.
#[derive(Debug, Clone, Default)]
pub struct ServerCombatBaseline {
    pub total_shots: u64,
    pub total_hits: u64,
    pub total_headshots: u64,
}

impl ServerCombatBaseline {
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
    decay_per_sec: f32,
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
        Self::with_decay_rate(flag_threshold, DEFAULT_SUSPICION_DECAY_PER_SEC)
    }

    /// Create a new [`SuspicionTracker`] with explicit flag threshold and passive decay rate
    /// (points per second).
    #[must_use]
    pub fn with_decay_rate(flag_threshold: f32, decay_per_sec: f32) -> Self {
        let clamped_decay = if decay_per_sec.is_finite() {
            decay_per_sec.clamp(0.0, 20.0)
        } else {
            DEFAULT_SUSPICION_DECAY_PER_SEC
        };
        Self {
            profiles: HashMap::new(),
            baseline: ServerCombatBaseline::default(),
            flag_threshold: flag_threshold.clamp(1.0, 100.0),
            decay_per_sec: clamped_decay,
        }
    }

    /// Apply time-based suspicion decay across all tracked clients up to `server_time_ms`.
    pub fn decay_all(&mut self, server_time_ms: i32) {
        let rate = self.decay_per_sec;
        for profile in self.profiles.values_mut() {
            profile.apply_decay(server_time_ms, rate);
        }
    }

    /// Remove all suspicion state for a disconnected player and purge stale LOS timestamps
    /// referencing that slot on every other player.
    pub fn remove_client(&mut self, client_num: i32) {
        self.profiles.remove(&client_num);
        for profile in self.profiles.values_mut() {
            profile.enemy_visible_since.remove(&client_num);
        }
    }

    /// Clear a player's flagged state (e.g. after admin review).
    pub fn clear_flag(&mut self, client_num: i32) {
        if let Some(profile) = self.profiles.get_mut(&client_num) {
            profile.flagged = false;
        }
    }

    /// Look up a player's suspicion profile.
    #[must_use]
    pub fn profile(&self, client_num: i32) -> Option<&PlayerSuspicionProfile> {
        self.profiles.get(&client_num)
    }

    /// Return a player's current suspicion score (`0.0` if untracked).
    #[must_use]
    pub fn score(&self, client_num: i32) -> f32 {
        self.profiles.get(&client_num).map_or(0.0, |p| p.score)
    }

    /// Update the set of enemies currently visible to `observer` from the LOS interest manager.
    ///
    /// Newly visible enemies are timestamped with `server_time_ms`; enemies no longer visible are
    /// cleared so re-peeks measure fresh reaction times. Uses `binary_search` over a sorted enemy
    /// slice so updates scale in `O(V log V)` instead of `O(V^2)`.
    pub fn update_visible_enemies(
        &mut self,
        observer: i32,
        visible_enemies: &[i32],
        server_time_ms: i32,
    ) {
        if visible_enemies.is_empty() {
            if let Some(profile) = self.profiles.get_mut(&observer)
                && !profile.enemy_visible_since.is_empty()
            {
                profile.enemy_visible_since.clear();
            }
            return;
        }
        let sorted: Cow<'_, [i32]> = if visible_enemies.windows(2).all(|w| w[0] <= w[1]) {
            Cow::Borrowed(visible_enemies)
        } else {
            let mut v = visible_enemies.to_vec();
            v.sort_unstable();
            v.dedup();
            Cow::Owned(v)
        };
        let profile = self.profiles.entry(observer).or_default();
        profile
            .enemy_visible_since
            .retain(|enemy, _| sorted.binary_search(enemy).is_ok());
        for &enemy in sorted.iter() {
            profile
                .enemy_visible_since
                .entry(enemy)
                .or_insert(server_time_ms);
        }
    }

    /// Record a player's view-angle update on `ClientThink` so subsequent combat events drained
    /// from [`crate::GameHost::drain_combat_events`] can evaluate aim snaps accurately.
    pub fn record_view_angles(&mut self, client_num: i32, server_time_ms: i32, view_angles: Vec3) {
        let profile = self.profiles.entry(client_num).or_default();
        profile.apply_decay(server_time_ms, self.decay_per_sec);
        let angle_delta_deg = profile
            .last_view_angles
            .map_or(0.0, |prev| angular_delta_degrees(prev, view_angles));
        profile.last_view_angles = Some(view_angles);
        profile.last_angle_delta_deg = angle_delta_deg;
        profile.last_angle_delta_time_ms = server_time_ms;
    }

    /// Record a game-host combat event drained via [`crate::GameHost::drain_combat_events`].
    ///
    /// Indirect / explosive splash events (`event.indirect == true`) are excluded from reaction
    /// time, aim-snap, and direct-fire statistical anomaly scoring to prevent false positives on
    /// grenades, artillery, and mortar splash damage.
    ///
    /// Returns `true` if this event newly crossed the admin-review flag threshold.
    pub fn record_combat_event(
        &mut self,
        event: &HostCombatEvent,
        view_angles: Option<Vec3>,
        aimed_at_hidden_enemy: Option<i32>,
    ) -> bool {
        let hit_target = (event.hit && event.victim >= 0).then_some((event.victim, event.headshot));
        self.record_observation(
            event.attacker,
            event.time_ms,
            view_angles,
            true,
            hit_target,
            aimed_at_hidden_enemy,
            event.indirect,
        )
    }

    /// Record a player command's aim update, firing action, and target alignment.
    ///
    /// Returns `true` if this observation caused the player to cross into flagged-for-review state
    /// for the first time (signaling the server to save a clip from [`super::RollingDemoBuffer`]).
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
        self.record_observation(
            client_num,
            server_time_ms,
            Some(view_angles),
            fired,
            hit_target,
            aimed_at_hidden_enemy,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn record_observation(
        &mut self,
        client_num: i32,
        server_time_ms: i32,
        view_angles: Option<Vec3>,
        fired: bool,
        hit_target: Option<(i32, bool)>,
        aimed_at_hidden_enemy: Option<i32>,
        indirect: bool,
    ) -> bool {
        let decay_rate = self.decay_per_sec;
        let profile = self.profiles.entry(client_num).or_default();
        profile.apply_decay(server_time_ms, decay_rate);

        let angle_delta_deg = if let Some(angles) = view_angles {
            let delta = profile
                .last_view_angles
                .map_or(0.0, |prev| angular_delta_degrees(prev, angles));
            profile.last_view_angles = Some(angles);
            profile.last_angle_delta_deg = 0.0;
            delta
        } else if server_time_ms
            .saturating_sub(profile.last_angle_delta_time_ms)
            .abs()
            <= 100
        {
            let delta = profile.last_angle_delta_deg;
            profile.last_angle_delta_deg = 0.0;
            delta
        } else {
            0.0
        };

        // Strongest signal: LOS filtering never sent this enemy to an honest client.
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

        if !indirect {
            Self::score_direct_hit(
                profile,
                &mut self.baseline,
                server_time_ms,
                fired,
                hit_target,
                angle_delta_deg,
            );
        }

        if !profile.flagged && profile.score >= self.flag_threshold {
            profile.flagged = true;
            return true;
        }
        false
    }

    fn score_direct_hit(
        profile: &mut PlayerSuspicionProfile,
        baseline: &mut ServerCombatBaseline,
        server_time_ms: i32,
        fired: bool,
        hit_target: Option<(i32, bool)>,
        angle_delta_deg: f32,
    ) {
        if fired {
            profile.shots_fired = profile.shots_fired.saturating_add(1);
            baseline.total_shots = baseline.total_shots.saturating_add(1);
        }

        let Some((target_num, is_headshot)) = hit_target else {
            return;
        };

        profile.shots_hit = profile.shots_hit.saturating_add(1);
        baseline.total_hits = baseline.total_hits.saturating_add(1);
        if is_headshot {
            profile.headshots = profile.headshots.saturating_add(1);
            baseline.total_headshots = baseline.total_headshots.saturating_add(1);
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

        if is_headshot && profile.shots_fired >= MIN_STAT_SAMPLE_SHOTS {
            let cooldown_elapsed = profile
                .last_stat_anomaly_ms
                .is_none_or(|prev| server_time_ms.saturating_sub(prev) >= STAT_ANOMALY_COOLDOWN_MS);
            if cooldown_elapsed {
                let srv_hs = baseline.average_headshot_rate();
                let own_hs = profile.baseline_headshot_rate.unwrap_or(srv_hs);
                let ref_hs = srv_hs.max(own_hs).max(0.15);
                if profile.headshot_rate() > (ref_hs * 3.0).min(0.80) && profile.headshots >= 10 {
                    profile.last_stat_anomaly_ms = Some(server_time_ms);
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

pub(super) fn angular_delta_degrees(a: Vec3, b: Vec3) -> f32 {
    if !a.x.is_finite() || !a.y.is_finite() || !b.x.is_finite() || !b.y.is_finite() {
        return 0.0;
    }
    let dp = etgold_physics::shortest_deg_delta(a.x, b.x);
    let dy = etgold_physics::shortest_deg_delta(a.y, b.y);
    if !dp.is_finite() || !dy.is_finite() {
        return 0.0;
    }
    let avg_pitch_rad = (0.5 * (a.x.clamp(-90.0, 90.0) + b.x.clamp(-90.0, 90.0))).to_radians();
    let scaled_dy = dy * avg_pitch_rad.cos().abs();
    dp.hypot(scaled_dy)
}
