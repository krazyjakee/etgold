//! Server-side cheat detection signals, rolling server demo buffer with incident evidence clips,
//! and admin review / vote-kick scaling tools (plan §10.4–§10.5, issue #55, #77, #81).
//!
//! Design principle (§10.1): statistical suspicion signals **only flag players for human admin
//! review** and NEVER auto-ban.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use etgold_net::{EntityState, PlayerState};
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::game_abi::HostCombatEvent;

/// Default rolling demo buffer capacity: 3 minutes at 20 Hz (`3600` frames).
pub const DEFAULT_DEMO_BUFFER_FRAMES: usize = 3600;
/// Default hard memory budget for [`RollingDemoBuffer`] (64 MiB, #77).
pub const DEFAULT_DEMO_BUFFER_MAX_BYTES: usize = 64 * 1024 * 1024;
/// Default keyframe interval in [`RollingDemoBuffer`] (20 frames = 1 s at 20 Hz, #77).
pub const DEFAULT_DEMO_KEYFRAME_INTERVAL: usize = 20;
/// Default suspicion score threshold above which a player is flagged for admin review.
pub const DEFAULT_SUSPICION_FLAG_THRESHOLD: f32 = 45.0;
/// Default passive suspicion decay rate in points per second (#81).
pub const DEFAULT_SUSPICION_DECAY_PER_SEC: f32 = 0.25;
/// Reaction times below this threshold (ms) after an enemy first enters LOS are suspicious.
pub const SUBHUMAN_REACTION_MS: i32 = 90;
/// Minimum single-command angular jump (degrees) directly preceding a hit to count as an aim snap.
pub const AIM_SNAP_THRESHOLD_DEG: f32 = 45.0;
/// Minimum hits before statistical hit/headshot anomaly scoring activates.
pub const MIN_STAT_SAMPLE_SHOTS: u32 = 25;
/// Minimum interval (ms) between consecutive `StatisticalAnomaly` score additions (#81).
pub const STAT_ANOMALY_COOLDOWN_MS: i32 = 30_000;
/// Maximum evidence clips retained in [`AdminReviewState`].
pub const MAX_ADMIN_CLIPS: usize = 128;

const EVIDENCE_CLIP_MAGIC: &[u8; 4] = b"EGCL";
const EVIDENCE_CLIP_VERSION: u32 = 1;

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

    /// Update the passive suspicion decay rate (points per second).
    pub fn set_decay_per_sec(&mut self, decay_per_sec: f32) {
        if decay_per_sec.is_finite() {
            self.decay_per_sec = decay_per_sec.clamp(0.0, 20.0);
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
    /// referencing that slot on every other player (#81).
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

    /// Seed a player's historical headshot rate baseline (e.g. from prior rounds).
    pub fn set_player_baseline_headshot_rate(&mut self, client_num: i32, rate: f32) {
        let profile = self.profiles.entry(client_num).or_default();
        profile.baseline_headshot_rate = Some(rate.clamp(0.0, 1.0));
    }

    /// Update the set of enemies currently visible to `observer` from the LOS interest manager.
    ///
    /// Newly visible enemies are timestamped with `server_time_ms`; enemies no longer visible are
    /// cleared so re-peeks measure fresh reaction times. Uses `binary_search` over a sorted enemy
    /// slice so updates scale in `O(V log V)` instead of `O(V^2)` (#81).
    pub fn update_visible_enemies(
        &mut self,
        observer: i32,
        visible_enemies: &[i32],
        server_time_ms: i32,
    ) {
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

    /// Record a game-host combat event drained via [`crate::GameHost::drain_combat_events`] (#81).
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

        // 1. Measure angular snap since the previous command (or reuse recent ClientThink delta).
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

        // 3. Direct-fire reaction time, aim-snap, and statistical anomaly checks.
        //    Indirect / explosive splash damage is excluded so grenades/artillery/mortars never
        //    cause false positives (#81).
        if !indirect {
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

                // 4. Rate-limited statistical headshot anomaly check on headshots once enough
                //    samples exist (never re-fires on body shots or within cooldown, #81).
                if is_headshot && profile.shots_fired >= MIN_STAT_SAMPLE_SHOTS {
                    let cooldown_elapsed = profile.last_stat_anomaly_ms.is_none_or(|prev| {
                        server_time_ms.saturating_sub(prev) >= STAT_ANOMALY_COOLDOWN_MS
                    });
                    if cooldown_elapsed {
                        let srv_hs = self.baseline.average_headshot_rate();
                        let own_hs = profile.baseline_headshot_rate.unwrap_or(srv_hs);
                        let ref_hs = srv_hs.max(own_hs).max(0.15);
                        if profile.headshot_rate() > (ref_hs * 3.0).min(0.80)
                            && profile.headshots >= 10
                        {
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

/// Compact review-only player pose extracted from [`PlayerState`] (~52 B vs ~728 B, #77).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DemoPlayerPose {
    /// World origin in id Tech 3 Z-up coordinates.
    pub origin: [f32; 3],
    /// Linear velocity in id Tech 3 Z-up coordinates.
    pub velocity: [f32; 3],
    /// View angles `[pitch, yaw, roll]` in degrees.
    pub viewangles: [f32; 3],
    /// Movement flags (`PMF_*`).
    pub pm_flags: i32,
    /// Entity flags (`EF_*`).
    pub e_flags: i32,
    /// Client slot index.
    pub client_num: i16,
    /// Active weapon ID.
    pub weapon: i16,
    /// Weapon state (`WEAPON_*`).
    pub weaponstate: i16,
    /// Eye height above origin.
    pub viewheight: i16,
}

impl DemoPlayerPose {
    /// Extract a compact review pose from a full [`PlayerState`].
    #[must_use]
    pub fn from_player_state(ps: &PlayerState) -> Self {
        Self {
            origin: ps.origin.to_array(),
            velocity: ps.velocity.to_array(),
            viewangles: ps.viewangles.to_array(),
            pm_flags: ps.pm_flags,
            e_flags: ps.e_flags,
            client_num: clamp_i16(ps.client_num),
            weapon: clamp_i16(ps.weapon),
            weaponstate: clamp_i16(ps.weaponstate),
            viewheight: clamp_i16(ps.viewheight),
        }
    }
}

/// Compact review-only entity pose extracted from [`EntityState`] (~40 B vs ~296 B, #77).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DemoEntityPose {
    /// World position in id Tech 3 Z-up coordinates (`pos.tr_base`).
    pub origin: [f32; 3],
    /// World angles (`apos.tr_base`).
    pub angles: [f32; 3],
    /// Entity flags (`EF_*`).
    pub e_flags: i32,
    /// Entity slot number.
    pub number: i16,
    /// Entity type (`entityType_t`).
    pub e_type: i16,
    /// Active weapon ID.
    pub weapon: i16,
    /// Associated client number.
    pub client_num: i16,
    /// Single-shot entity event ID.
    pub event: i16,
}

impl DemoEntityPose {
    /// Extract a compact review pose from a full [`EntityState`].
    #[must_use]
    pub fn from_entity_state(es: &EntityState) -> Self {
        Self {
            origin: es.pos.tr_base.to_array(),
            angles: es.apos.tr_base.to_array(),
            e_flags: es.e_flags,
            number: clamp_i16(es.number),
            e_type: clamp_i16(es.e_type),
            weapon: clamp_i16(es.weapon),
            client_num: clamp_i16(es.client_num),
            event: clamp_i16(es.event),
        }
    }
}

/// Compact, immutable demo frame stored in [`RollingDemoBuffer`] and shared via [`Arc`] inside
/// [`EvidenceClip`] (#77).
///
/// Keyframes (`is_keyframe == true`) store all active poses; delta frames (`is_keyframe == false`)
/// store only poses that changed since the previous frame plus removed IDs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerDemoFrame {
    /// Server simulation time (ms).
    pub server_time_ms: i32,
    /// `true` for full keyframes, `false` for delta frames against the previous tick.
    pub is_keyframe: bool,
    /// Active (keyframe) or changed (delta) player poses at this tick.
    pub players: Vec<DemoPlayerPose>,
    /// Player `client_num`s removed since the previous frame (delta frames only).
    pub removed_players: Vec<i16>,
    /// Active (keyframe) or changed (delta) entity poses at this tick.
    pub entities: Vec<DemoEntityPose>,
    /// Entity `number`s removed since the previous frame (delta frames only).
    pub removed_entities: Vec<i16>,
}

impl ServerDemoFrame {
    /// Construct a full keyframe from borrowed [`PlayerState`] and [`EntityState`] slices.
    #[must_use]
    pub fn keyframe_from_slices(
        server_time_ms: i32,
        players: &[PlayerState],
        entities: &[EntityState],
    ) -> Self {
        Self {
            server_time_ms,
            is_keyframe: true,
            players: players
                .iter()
                .map(DemoPlayerPose::from_player_state)
                .collect(),
            removed_players: Vec::new(),
            entities: entities
                .iter()
                .map(DemoEntityPose::from_entity_state)
                .collect(),
            removed_entities: Vec::new(),
        }
    }

    /// Estimated heap + inline byte footprint of this frame for hard budget enforcement (#77).
    #[must_use]
    pub fn estimated_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.players.capacity() * std::mem::size_of::<DemoPlayerPose>()
            + self.removed_players.capacity() * std::mem::size_of::<i16>()
            + self.entities.capacity() * std::mem::size_of::<DemoEntityPose>()
            + self.removed_entities.capacity() * std::mem::size_of::<i16>()
    }

    fn shrink_to_fit(&mut self) {
        self.players.shrink_to_fit();
        self.removed_players.shrink_to_fit();
        self.entities.shrink_to_fit();
        self.removed_entities.shrink_to_fit();
    }
}

mod arc_vec_serde {
    use std::sync::Arc;

    use serde::ser::SerializeSeq;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S, T>(items: &[Arc<T>], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        T: Serialize,
    {
        let mut seq = serializer.serialize_seq(Some(items.len()))?;
        for item in items {
            seq.serialize_element(item.as_ref())?;
        }
        seq.end()
    }

    pub fn deserialize<'de, D, T>(deserializer: D) -> Result<Vec<Arc<T>>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de>,
    {
        let raw = Vec::<T>::deserialize(deserializer)?;
        Ok(raw.into_iter().map(Arc::new).collect())
    }
}

/// Immutable incident clip sliced out of [`RollingDemoBuffer`] on player report or admin flag.
///
/// Frames are shared via [`Arc`] so capturing or retaining clips in [`AdminReviewState`] never
/// deep-clones frame payloads (#77).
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
    /// Shared immutable server frames covering the incident window (starting at a keyframe when
    /// available in the rolling buffer).
    #[serde(with = "arc_vec_serde")]
    pub frames: Vec<Arc<ServerDemoFrame>>,
}

impl EvidenceClip {
    /// Estimated byte footprint of the frames referenced by this clip.
    #[must_use]
    pub fn estimated_bytes(&self) -> usize {
        self.frames.iter().map(|f| f.estimated_bytes()).sum()
    }

    /// Reconstruct the complete player and entity pose sets at `frame_index` by applying keyframes
    /// and delta frames from the start of the clip.
    #[must_use]
    pub fn reconstruct_frame_at(
        &self,
        frame_index: usize,
    ) -> Option<(Vec<DemoPlayerPose>, Vec<DemoEntityPose>)> {
        if frame_index >= self.frames.len() {
            return None;
        }
        let mut players: HashMap<i16, DemoPlayerPose> = HashMap::new();
        let mut entities: HashMap<i16, DemoEntityPose> = HashMap::new();
        for frame in &self.frames[..=frame_index] {
            if frame.is_keyframe {
                players.clear();
                entities.clear();
            } else {
                for id in &frame.removed_players {
                    players.remove(id);
                }
                for id in &frame.removed_entities {
                    entities.remove(id);
                }
            }
            for &p in &frame.players {
                players.insert(p.client_num, p);
            }
            for &e in &frame.entities {
                entities.insert(e.number, e);
            }
        }
        let mut out_players: Vec<DemoPlayerPose> = players.into_values().collect();
        out_players.sort_by_key(|p| p.client_num);
        let mut out_entities: Vec<DemoEntityPose> = entities.into_values().collect();
        out_entities.sort_by_key(|e| e.number);
        Some((out_players, out_entities))
    }

    /// Atomically serialize this evidence clip to `path` using a compact binary format.
    pub fn write_to_path(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let mut bytes = Vec::with_capacity(256 + self.frames.len() * 64);
        bytes.extend_from_slice(EVIDENCE_CLIP_MAGIC);
        bytes.extend_from_slice(&EVIDENCE_CLIP_VERSION.to_le_bytes());
        bytes.extend_from_slice(&self.clip_id.to_le_bytes());
        bytes.extend_from_slice(&self.subject_client.to_le_bytes());
        bytes.extend_from_slice(&self.start_time_ms.to_le_bytes());
        bytes.extend_from_slice(&self.end_time_ms.to_le_bytes());
        write_len_str(&mut bytes, &self.map_name);
        write_len_str(&mut bytes, &self.reason);
        bytes.extend_from_slice(&(self.frames.len() as u32).to_le_bytes());
        for frame in &self.frames {
            bytes.extend_from_slice(&frame.server_time_ms.to_le_bytes());
            bytes.push(u8::from(frame.is_keyframe));
            bytes.extend_from_slice(&(frame.players.len() as u32).to_le_bytes());
            for p in &frame.players {
                write_f32_3(&mut bytes, p.origin);
                write_f32_3(&mut bytes, p.velocity);
                write_f32_3(&mut bytes, p.viewangles);
                bytes.extend_from_slice(&p.pm_flags.to_le_bytes());
                bytes.extend_from_slice(&p.e_flags.to_le_bytes());
                bytes.extend_from_slice(&p.client_num.to_le_bytes());
                bytes.extend_from_slice(&p.weapon.to_le_bytes());
                bytes.extend_from_slice(&p.weaponstate.to_le_bytes());
                bytes.extend_from_slice(&p.viewheight.to_le_bytes());
            }
            bytes.extend_from_slice(&(frame.removed_players.len() as u32).to_le_bytes());
            for &id in &frame.removed_players {
                bytes.extend_from_slice(&id.to_le_bytes());
            }
            bytes.extend_from_slice(&(frame.entities.len() as u32).to_le_bytes());
            for e in &frame.entities {
                write_f32_3(&mut bytes, e.origin);
                write_f32_3(&mut bytes, e.angles);
                bytes.extend_from_slice(&e.e_flags.to_le_bytes());
                bytes.extend_from_slice(&e.number.to_le_bytes());
                bytes.extend_from_slice(&e.e_type.to_le_bytes());
                bytes.extend_from_slice(&e.weapon.to_le_bytes());
                bytes.extend_from_slice(&e.client_num.to_le_bytes());
                bytes.extend_from_slice(&e.event.to_le_bytes());
            }
            bytes.extend_from_slice(&(frame.removed_entities.len() as u32).to_le_bytes());
            for &id in &frame.removed_entities {
                bytes.extend_from_slice(&id.to_le_bytes());
            }
        }

        let tmp_path = temp_sibling_path(path);
        let write_result = (|| -> io::Result<()> {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result
    }

    /// Spawn a background worker thread that flushes this clip to `path` without blocking the
    /// server simulation tick (#77). Only the lightweight [`Arc`] handles are cloned.
    #[must_use]
    pub fn flush_to_path_async(&self, path: PathBuf) -> thread::JoinHandle<io::Result<()>> {
        let clip_handle = self.clone();
        thread::spawn(move || clip_handle.write_to_path(&path))
    }
}

/// Bounded rolling server demo buffer retaining compact keyframe + delta-compressed frames under a
/// hard byte budget (§10.5, #77).
#[derive(Debug)]
pub struct RollingDemoBuffer {
    frames: VecDeque<Arc<ServerDemoFrame>>,
    max_frames: usize,
    max_bytes: usize,
    current_bytes: usize,
    keyframe_interval: usize,
    frames_since_keyframe: usize,
    last_players: HashMap<i16, DemoPlayerPose>,
    last_entities: HashMap<i16, DemoEntityPose>,
    enabled: bool,
    next_clip_id: u64,
}

impl Default for RollingDemoBuffer {
    fn default() -> Self {
        Self::new(DEFAULT_DEMO_BUFFER_FRAMES)
    }
}

impl RollingDemoBuffer {
    /// Create a new bounded [`RollingDemoBuffer`] with the default 64 MiB byte budget.
    #[must_use]
    pub fn new(max_frames: usize) -> Self {
        Self::with_limits(max_frames, DEFAULT_DEMO_BUFFER_MAX_BYTES)
    }

    /// Create a new bounded [`RollingDemoBuffer`] with explicit frame and byte limits (#77).
    #[must_use]
    pub fn with_limits(max_frames: usize, max_bytes: usize) -> Self {
        let cap = max_frames.clamp(1, 14_400);
        let byte_cap = max_bytes.max(1024);
        Self {
            frames: VecDeque::with_capacity(cap.min(256)),
            max_frames: cap,
            max_bytes: byte_cap,
            current_bytes: 0,
            keyframe_interval: DEFAULT_DEMO_KEYFRAME_INTERVAL,
            frames_since_keyframe: 0,
            last_players: HashMap::new(),
            last_entities: HashMap::new(),
            enabled: true,
            next_clip_id: 1,
        }
    }

    /// Enable or pause rolling demo recording (e.g. from a server cvar, #77).
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Returns `true` if rolling demo recording is currently enabled.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Configured hard byte budget for buffered frames.
    #[must_use]
    pub const fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// Current estimated bytes retained in the rolling ring buffer.
    #[must_use]
    pub const fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    /// Adjust the hard byte budget at runtime, immediately evicting oldest frames if over budget.
    pub fn set_max_bytes(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes.max(1024);
        while self.current_bytes > self.max_bytes {
            if let Some(evicted) = self.frames.pop_front() {
                self.current_bytes = self.current_bytes.saturating_sub(evicted.estimated_bytes());
            } else {
                self.current_bytes = 0;
                break;
            }
        }
    }

    /// Clear all buffered frames and delta baselines (call on map change to prevent cross-map clip
    /// contamination, #77). Preserves monotonic clip IDs.
    pub fn clear(&mut self) {
        self.frames.clear();
        self.current_bytes = 0;
        self.frames_since_keyframe = 0;
        self.last_players.clear();
        self.last_entities.clear();
    }

    /// Record a tick directly from borrowed [`PlayerState`] and [`EntityState`] slices without
    /// cloning raw network structs (#77).
    pub fn record_snapshot(
        &mut self,
        server_time_ms: i32,
        players: &[PlayerState],
        entities: &[EntityState],
    ) {
        self.record_snapshot_iter(server_time_ms, players.iter(), entities.iter());
    }

    /// Record a tick from arbitrary borrowed [`PlayerState`] and [`EntityState`] iterators (e.g.
    /// `snapshot_entries.iter().map(|e| &e.entity)` from `DedicatedServer::tick`, #77).
    pub fn record_snapshot_iter<'a, P, E>(&mut self, server_time_ms: i32, players: P, entities: E)
    where
        P: IntoIterator<Item = &'a PlayerState>,
        E: IntoIterator<Item = &'a EntityState>,
    {
        if !self.enabled {
            return;
        }
        let is_keyframe =
            self.frames.is_empty() || self.frames_since_keyframe >= self.keyframe_interval;

        if is_keyframe {
            self.last_players.clear();
            self.last_entities.clear();
            let mut kf_players = Vec::new();
            for ps in players {
                let pose = DemoPlayerPose::from_player_state(ps);
                self.last_players.insert(pose.client_num, pose);
                kf_players.push(pose);
            }
            let mut kf_entities = Vec::new();
            for es in entities {
                let pose = DemoEntityPose::from_entity_state(es);
                self.last_entities.insert(pose.number, pose);
                kf_entities.push(pose);
            }
            self.frames_since_keyframe = 1;
            self.push_frame_internal(ServerDemoFrame {
                server_time_ms,
                is_keyframe: true,
                players: kf_players,
                removed_players: Vec::new(),
                entities: kf_entities,
                removed_entities: Vec::new(),
            });
            return;
        }

        let mut seen_players = HashSet::with_capacity(self.last_players.len());
        let mut delta_players = Vec::new();
        for ps in players {
            let pose = DemoPlayerPose::from_player_state(ps);
            seen_players.insert(pose.client_num);
            if self.last_players.get(&pose.client_num) != Some(&pose) {
                self.last_players.insert(pose.client_num, pose);
                delta_players.push(pose);
            }
        }
        let mut removed_players = Vec::new();
        self.last_players.retain(|&id, _| {
            if seen_players.contains(&id) {
                true
            } else {
                removed_players.push(id);
                false
            }
        });

        let mut seen_entities = HashSet::with_capacity(self.last_entities.len());
        let mut delta_entities = Vec::new();
        for es in entities {
            let pose = DemoEntityPose::from_entity_state(es);
            seen_entities.insert(pose.number);
            if self.last_entities.get(&pose.number) != Some(&pose) {
                self.last_entities.insert(pose.number, pose);
                delta_entities.push(pose);
            }
        }
        let mut removed_entities = Vec::new();
        self.last_entities.retain(|&id, _| {
            if seen_entities.contains(&id) {
                true
            } else {
                removed_entities.push(id);
                false
            }
        });

        self.frames_since_keyframe = self.frames_since_keyframe.saturating_add(1);
        self.push_frame_internal(ServerDemoFrame {
            server_time_ms,
            is_keyframe: false,
            players: delta_players,
            removed_players,
            entities: delta_entities,
            removed_entities,
        });
    }

    /// Append a pre-built compact [`ServerDemoFrame`], evicting oldest frames when over frame or
    /// byte budget.
    pub fn push_frame(&mut self, frame: ServerDemoFrame) {
        if !self.enabled {
            return;
        }
        if frame.is_keyframe {
            self.frames_since_keyframe = 1;
        } else {
            self.frames_since_keyframe = self.frames_since_keyframe.saturating_add(1);
        }
        self.push_frame_internal(frame);
    }

    fn push_frame_internal(&mut self, mut frame: ServerDemoFrame) {
        frame.shrink_to_fit();
        let frame_bytes = frame.estimated_bytes();
        if frame_bytes > self.max_bytes {
            // Single frame exceeds the entire configured byte budget; never violate the hard cap.
            return;
        }
        while self.frames.len() >= self.max_frames
            || self.current_bytes.saturating_add(frame_bytes) > self.max_bytes
        {
            if let Some(evicted) = self.frames.pop_front() {
                self.current_bytes = self.current_bytes.saturating_sub(evicted.estimated_bytes());
            } else {
                self.current_bytes = 0;
                break;
            }
        }
        self.current_bytes = self.current_bytes.saturating_add(frame_bytes);
        self.frames.push_back(Arc::new(frame));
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

    /// Slice an immutable [`Arc`]-backed [`EvidenceClip`] covering the last `window_ms` of buffered
    /// frames (expanding back to the nearest preceding keyframe so delta frames remain decodable).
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

        let first_in_window = self
            .frames
            .iter()
            .position(|f| f.server_time_ms >= cutoff)
            .unwrap_or(self.frames.len());
        let start_idx = if first_in_window < self.frames.len() {
            (0..=first_in_window)
                .rev()
                .find(|&idx| self.frames[idx].is_keyframe)
                .unwrap_or(first_in_window)
        } else {
            self.frames.len()
        };

        let frames: Vec<Arc<ServerDemoFrame>> =
            self.frames.iter().skip(start_idx).map(Arc::clone).collect();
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

    /// Clean up per-slot admin review state when `client_num` disconnects (#81):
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
    /// [`FlaggedPlayerEntry`] so no dangling clip IDs remain (#81).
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

/// Compute a suspicion-adjusted vote-kick quorum (#81): starts from [`scaled_votekick_threshold`]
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

fn clamp_i16(v: i32) -> i16 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

fn write_len_str(out: &mut Vec<u8>, s: &str) {
    let mut end = s.len().min(u16::MAX as usize);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let bytes = &s.as_bytes()[..end];
    let len = bytes.len() as u16;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
}

fn write_f32_3(out: &mut Vec<u8>, v: [f32; 3]) {
    for c in v {
        out.extend_from_slice(&c.to_le_bytes());
    }
}

fn temp_sibling_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "clip".to_owned());
    let pid = std::process::id();
    path.with_file_name(format!("{file_name}.tmp.{pid}"))
}

fn angular_delta_degrees(a: Vec3, b: Vec3) -> f32 {
    if !a.x.is_finite() || !a.y.is_finite() || !b.x.is_finite() || !b.y.is_finite() {
        return 0.0;
    }
    let dp = wrap_angle_180(b.x - a.x);
    let dy = wrap_angle_180(b.y - a.y);
    let avg_pitch_rad = (0.5 * (a.x.clamp(-90.0, 90.0) + b.x.clamp(-90.0, 90.0))).to_radians();
    let scaled_dy = dy * avg_pitch_rad.cos().abs();
    dp.hypot(scaled_dy)
}

fn wrap_angle_180(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let shifted = deg.rem_euclid(360.0);
    let wrapped = (shifted + 180.0).rem_euclid(360.0) - 180.0;
    if wrapped == -180.0 && deg > 0.0 {
        180.0
    } else {
        wrapped
    }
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
                is_keyframe: tick % 20 == 0,
                players: Vec::new(),
                removed_players: Vec::new(),
                entities: Vec::new(),
                removed_entities: Vec::new(),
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
    fn wrap_angle_handles_nan_inf_and_huge_values_without_hanging() {
        assert_eq!(wrap_angle_180(f32::NAN), 0.0);
        assert_eq!(wrap_angle_180(f32::INFINITY), 0.0);
        assert_eq!(wrap_angle_180(f32::NEG_INFINITY), 0.0);
        let huge = wrap_angle_180(1.0e12);
        assert!(huge.is_finite() && (-180.0..=180.0).contains(&huge));
        let max_val = wrap_angle_180(f32::MAX);
        assert!(max_val.is_finite() && (-180.0..=180.0).contains(&max_val));
        assert!((wrap_angle_180(190.0) - (-170.0)).abs() < 1e-4);
        assert!((wrap_angle_180(-190.0) - 170.0).abs() < 1e-4);
        assert!((wrap_angle_180(180.0) - 180.0).abs() < 1e-4);
        assert!((wrap_angle_180(-180.0) - (-180.0)).abs() < 1e-4);
    }

    #[test]
    fn angular_delta_applies_cos_pitch_spherical_scaling() {
        // Horizontal yaw change of 90 deg at pitch=0 -> full 90 deg.
        let flat = angular_delta_degrees(Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.0, 90.0, 0.0));
        assert!((flat - 90.0).abs() < 1e-3);

        // At pitch=60 deg, cos(60)=0.5 -> 90 deg yaw change is 45 deg true angular delta.
        let pitched = angular_delta_degrees(Vec3::new(60.0, 0.0, 0.0), Vec3::new(60.0, 90.0, 0.0));
        assert!((pitched - 45.0).abs() < 1e-3);

        // Looking straight up/down (pitch=85 deg), a 90 deg yaw spin is < 10 deg, not an aim snap.
        let zenith = angular_delta_degrees(Vec3::new(85.0, 0.0, 0.0), Vec3::new(85.0, 90.0, 0.0));
        assert!(zenith < 10.0);

        // Non-finite angles return 0 instead of NaN.
        assert_eq!(
            angular_delta_degrees(Vec3::new(f32::NAN, 0.0, 0.0), Vec3::ZERO),
            0.0
        );
    }

    #[test]
    fn suspicion_decays_over_time_and_rate_limits_statistical_anomalies() {
        let mut tracker = SuspicionTracker::with_decay_rate(95.0, 1.0);
        tracker.update_visible_enemies(1, &[2], 0);
        // Trigger a single aim-snap (+14.0) at t=1000.
        let _ = tracker.record_command(1, 500, Vec3::ZERO, false, None, None);
        let _ = tracker.record_command(
            1,
            1000,
            Vec3::new(0.0, 90.0, 0.0),
            true,
            Some((2, false)),
            None,
        );
        let after_snap = tracker.score(1);
        assert!((after_snap - 14.0).abs() < 0.01);

        // 10 seconds later with clean play, score decays by 10.0 pts (1.0/s).
        let _ = tracker.record_command(1, 11_000, Vec3::new(0.0, 92.0, 0.0), false, None, None);
        let after_decay = tracker.score(1);
        assert!((after_decay - 4.0).abs() < 0.05);

        // Build up 25+ headshots cleanly (no snap, long reaction time) and check StatisticalAnomaly
        // fires once and does NOT spam +10.0 on subsequent body shots or within cooldown.
        let mut stat_tracker = SuspicionTracker::with_decay_rate(100.0, 0.0);
        stat_tracker.update_visible_enemies(3, &[4], 0);
        for i in 0..30 {
            let t = 2000 + i * 200;
            let _ = stat_tracker.record_command(3, t, Vec3::ZERO, true, Some((4, true)), None);
        }
        let stat_events_first: usize = stat_tracker
            .profile(3)
            .unwrap()
            .events
            .iter()
            .filter(|e| e.kind == SuspicionSignalKind::StatisticalAnomaly)
            .count();
        assert_eq!(stat_events_first, 1);

        // Body shot after cooldown must not trigger headshot StatisticalAnomaly.
        let _ = stat_tracker.record_command(
            3,
            2000 + 30 * 200 + STAT_ANOMALY_COOLDOWN_MS + 1000,
            Vec3::ZERO,
            true,
            Some((4, false)),
            None,
        );
        let stat_events_after_body: usize = stat_tracker
            .profile(3)
            .unwrap()
            .events
            .iter()
            .filter(|e| e.kind == SuspicionSignalKind::StatisticalAnomaly)
            .count();
        assert_eq!(stat_events_after_body, 1);
    }

    #[test]
    fn indirect_explosive_combat_events_do_not_trigger_reaction_or_snap_penalties() {
        let mut tracker = SuspicionTracker::default();
        tracker.update_visible_enemies(1, &[5, 2], 1000);
        let _ = tracker.record_command(1, 1000, Vec3::ZERO, false, None, None);

        // Indirect grenade/artillery splash 10ms after enemy enters LOS with a 90 deg turn.
        let indirect_event = HostCombatEvent {
            attacker: 1,
            victim: 2,
            hit: true,
            headshot: false,
            indirect: true,
            damage: 120,
            time_ms: 1010,
        };
        let flagged =
            tracker.record_combat_event(&indirect_event, Some(Vec3::new(0.0, 90.0, 0.0)), None);
        assert!(!flagged);
        assert_eq!(tracker.score(1), 0.0);
        assert_eq!(tracker.profile(1).unwrap().shots_hit, 0);
    }

    #[test]
    fn rolling_demo_buffer_enforces_byte_budget_delta_compression_and_arc_sharing() {
        let mut demo = RollingDemoBuffer::with_limits(500, 32 * 1024);
        let mut ps = PlayerState {
            client_num: 1,
            origin: Vec3::new(10.0, 20.0, 30.0),
            viewangles: Vec3::new(0.0, 45.0, 0.0),
            ..PlayerState::default()
        };
        let static_entities: Vec<EntityState> = (0..32)
            .map(|i| EntityState {
                number: i + 10,
                e_type: 1,
                ..EntityState::default()
            })
            .collect();

        for tick in 0..80 {
            ps.origin.x += 1.0;
            demo.record_snapshot(tick * 50, &[ps.clone()], &static_entities);
            assert!(
                demo.current_bytes() <= demo.max_bytes(),
                "buffer exceeded byte budget: {} > {}",
                demo.current_bytes(),
                demo.max_bytes()
            );
        }

        let clip = demo.capture_clip(1, "oasis", "test", 2000);
        assert!(!clip.frames.is_empty());
        assert!(clip.frames[0].is_keyframe);
        // Delta frames should omit unchanged static entities.
        let delta_frame = clip
            .frames
            .iter()
            .find(|f| !f.is_keyframe)
            .expect("delta frame");
        assert!(delta_frame.entities.is_empty());
        assert_eq!(delta_frame.players.len(), 1);

        // Full reconstruction at a delta frame restores all 32 static entities + moving player.
        let delta_idx = clip.frames.iter().position(|f| !f.is_keyframe).unwrap();
        let (reconstructed_players, reconstructed_entities) =
            clip.reconstruct_frame_at(delta_idx).unwrap();
        assert_eq!(reconstructed_players.len(), 1);
        assert_eq!(reconstructed_entities.len(), 32);

        // Capturing a second clip shares the exact same Arc<ServerDemoFrame> allocations.
        let clip2 = demo.capture_clip(1, "oasis", "second", 2000);
        assert!(Arc::ptr_eq(&clip.frames[0], &clip2.frames[0]));

        // Disabling gates recording, and clear() empties the buffer on map change.
        demo.set_enabled(false);
        let count_before = demo.len();
        demo.record_snapshot(99_000, &[ps], &static_entities);
        assert_eq!(demo.len(), count_before);
        demo.clear();
        assert!(demo.is_empty());
        assert_eq!(demo.current_bytes(), 0);
    }

    #[test]
    fn admin_review_prunes_evicted_clip_ids_and_cleans_disconnecting_clients() {
        let mut demo = RollingDemoBuffer::new(16);
        demo.push_frame(ServerDemoFrame {
            server_time_ms: 100,
            is_keyframe: true,
            players: Vec::new(),
            removed_players: Vec::new(),
            entities: Vec::new(),
            removed_entities: Vec::new(),
        });

        let mut admin = AdminReviewState::new();
        let first_clip = demo.capture_clip(1, "oasis", "first", 1000);
        let first_id = admin.record_flag_with_clip(1, "Alpha", 50.0, "r0", first_clip);
        assert!(admin.clip(first_id).is_some());

        // Push MAX_ADMIN_CLIPS additional clips to evict `first_id`.
        for i in 0..MAX_ADMIN_CLIPS {
            let clip = demo.capture_clip(2, "oasis", format!("clip {i}"), 1000);
            admin.record_flag_with_clip(2, "Bravo", 60.0, "report", clip);
        }
        assert!(admin.clip(first_id).is_none());
        let alpha = admin
            .flagged_players()
            .into_iter()
            .find(|e| e.client_num == 1)
            .expect("alpha still flagged");
        assert!(
            !alpha.clip_ids.contains(&first_id),
            "evicted clip_id must be pruned from FlaggedPlayerEntry"
        );

        // Disconnect cleanup clears both flagged entry and spectate assignments (admin or target).
        admin.set_first_person_spectate(10, Some(1));
        admin.set_first_person_spectate(1, Some(2));
        admin.remove_client(1);
        assert!(admin.flagged_players().iter().all(|e| e.client_num != 1));
        assert_eq!(admin.spectate_target(10), None);
        assert_eq!(admin.spectate_target(1), None);
    }

    #[test]
    fn scaled_votekick_threshold_scales_from_small_to_128_players() {
        assert_eq!(scaled_votekick_threshold(8), 5);
        assert_eq!(scaled_votekick_threshold(32), 18);
        assert_eq!(scaled_votekick_threshold(64), 23);
        assert_eq!(scaled_votekick_threshold(128), 40);

        // Suspicion below threshold keeps base quorum; high suspicion reduces quorum safely.
        assert_eq!(suspicion_scaled_votekick_threshold(64, 20.0), 23);
        assert!(suspicion_scaled_votekick_threshold(64, 90.0) < 23);
        assert!(suspicion_scaled_votekick_threshold(64, 100.0) >= 17);
        assert_eq!(suspicion_scaled_votekick_threshold(128, 100.0), 30);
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
