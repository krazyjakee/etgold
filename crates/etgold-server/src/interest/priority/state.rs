//! Per-client interest state, temporal occluded-LOS cache, and single-observer result types.

use std::collections::HashMap;

use etgold_net::{EntityState, Snapshot, TrajectoryType};
use glam::Vec3;

use super::cadence::{
    EF_TELEPORT_BIT, EntityCadenceTrack, MAX_SPARSE_INTERP_DELAY_MS, NATIVE_SNAP_INTERVAL_MS,
};
use crate::interest::grid::{ObserverChaseCamera, SpatialGrid, TrackedEntity};
use crate::interest::los::{
    QuantizedSoundOrigin, TEMPORAL_LOS_TTL_TICKS, route_sound_origin_for_observer,
};
use crate::interest::mtu::{AssembledSnapshotEntities, merge_carry_forward_entities};

/// Squared displacement threshold beyond which a cached occluded LOS verdict is invalidated.
const TEMPORAL_LOS_MOVE_THRESHOLD_SQ: f32 = 16.0 * 16.0;

/// Squared velocity-change threshold beyond which a cached occluded LOS verdict is invalidated.
const TEMPORAL_LOS_VEL_DELTA_SQ: f32 = 64.0 * 64.0;

/// Maximum cached occluded LOS entries retained per client to bound memory strictly.
const MAX_OCCLUDED_LOS_CACHE_ENTRIES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct OccludedLosCacheEntry {
    observer_eye: Vec3,
    observer_chase: Option<ObserverChaseCamera>,
    observer_vel: Vec3,
    target_origin: Vec3,
    target_vel: Vec3,
    recorded_tick: u64,
}

#[inline]
fn optional_point_within_threshold(a: Option<Vec3>, b: Option<Vec3>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(pa), Some(pb)) => pa.distance_squared(pb) <= TEMPORAL_LOS_MOVE_THRESHOLD_SQ,
        _ => false,
    }
}

#[inline]
fn chase_camera_within_threshold(
    a: Option<ObserverChaseCamera>,
    b: Option<ObserverChaseCamera>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(ca), Some(cb)) => {
            ca.eye_origin.distance_squared(cb.eye_origin) <= TEMPORAL_LOS_MOVE_THRESHOLD_SQ
                && optional_point_within_threshold(ca.pivot_origin, cb.pivot_origin)
        }
        _ => false,
    }
}

impl OccludedLosCacheEntry {
    #[inline]
    fn is_valid(
        &self,
        observer_eye: Vec3,
        observer_chase: Option<ObserverChaseCamera>,
        observer_vel: Vec3,
        target_origin: Vec3,
        target_vel: Vec3,
        current_tick: u64,
    ) -> bool {
        if current_tick.saturating_sub(self.recorded_tick) >= TEMPORAL_LOS_TTL_TICKS {
            return false;
        }
        observer_eye.distance_squared(self.observer_eye) <= TEMPORAL_LOS_MOVE_THRESHOLD_SQ
            && chase_camera_within_threshold(observer_chase, self.observer_chase)
            && target_origin.distance_squared(self.target_origin) <= TEMPORAL_LOS_MOVE_THRESHOLD_SQ
            && observer_vel.distance_squared(self.observer_vel) <= TEMPORAL_LOS_VEL_DELTA_SQ
            && target_vel.distance_squared(self.target_vel) <= TEMPORAL_LOS_VEL_DELTA_SQ
    }
}

/// Per-client interest state storing entity priority accumulators, emitted visible enemy IDs
/// (sorted & deduplicated for `binary_search`), and bounded temporal LOS cache entries.
#[derive(Debug, Clone, Default)]
pub struct ClientInterestState {
    /// Accumulated per-entity send priority; reset to `0.0` whenever a fresh update is emitted.
    pub priority_accumulator: HashMap<i32, f32>,
    /// Sorted, deduplicated entity numbers of enemy players/vehicles that passed PVS + LOS AND
    /// were actually emitted/present in the client's latest snapshot.
    pub visible_enemies: Vec<i32>,
    pub(super) tick_counter: u64,
    pub(super) occluded_los_cache: HashMap<i32, OccludedLosCacheEntry>,
    /// Entities (sorted ascending) of the latest snapshot assembled for this client when no
    /// external `ServerClient::snapshot_ring` is supplied (standalone tests / single-observer API).
    /// On the live server, [`Self::last_sent_snapshot_seq`] references `snapshot_ring` directly so
    /// zero bytes are copied per tick.
    pub(super) last_sent_entities: Vec<EntityState>,
    /// Netchan sequence number of the latest snapshot stored in `ServerClient::snapshot_ring` for
    /// zero-copy consistency carry-forward (guarded by `ring[idx].message_num == seq`).
    pub(crate) last_sent_snapshot_seq: Option<i32>,
    /// Per-entity send-cadence tracks mirroring client-side `RemoteMotionTracks` extra
    /// interpolation delay for sparsely updated distant players and vehicles.
    pub(super) cadence_tracks: HashMap<i32, EntityCadenceTrack>,
}

impl ClientInterestState {
    /// Maximum per-entity extra interpolation delay (ms) tracked for sparsely updated distant
    /// players and vehicles (matches `MAX_EXTRA_DELAY_MS` in `etgold_cgame::interp::remote`).
    pub const MAX_SPARSE_INTERP_DELAY_MS: i32 = MAX_SPARSE_INTERP_DELAY_MS;

    /// Create a fresh, empty [`ClientInterestState`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Borrow the sorted, deduplicated slice of enemy entity numbers emitted on the latest tick.
    #[must_use]
    pub fn visible_enemies(&self) -> &[i32] {
        &self.visible_enemies
    }

    /// Returns `true` if `entity_num` is in the emitted visible enemy set (`O(log n)` via
    /// `binary_search`).
    #[must_use]
    pub fn is_enemy_emitted(&self, entity_num: i32) -> bool {
        self.visible_enemies.binary_search(&entity_num).is_ok()
    }

    /// Replace the emitted visible enemy slice (must be sorted & deduplicated).
    pub fn set_visible_enemies(&mut self, enemies: &[i32]) {
        self.visible_enemies.clear();
        self.visible_enemies.extend_from_slice(enemies);
    }

    /// Number of currently cached deeply occluded enemy LOS entries.
    #[must_use]
    pub fn los_cache_len(&self) -> usize {
        self.occluded_los_cache.len()
    }

    #[inline]
    fn current_tick_time_ms(&self) -> f64 {
        (self.tick_counter as f64) * f64::from(NATIVE_SNAP_INTERVAL_MS)
    }

    /// Current extra interpolation delay (ms, in `0..=Self::MAX_SPARSE_INTERP_DELAY_MS`) that a
    /// Native client is applying when rendering `entity_num`.
    #[must_use]
    pub fn sparse_interp_delay_ms(&self, entity_num: i32) -> i32 {
        let Some(track) = self.cadence_tracks.get(&entity_num) else {
            return 0;
        };
        (track.delay_at(self.current_tick_time_ms()).round() as i32)
            .clamp(0, Self::MAX_SPARSE_INTERP_DELAY_MS)
    }

    /// Populate `out` with sorted `(entity_num, extra_delay_ms)` entries for every tracked entity
    /// currently rendered with a non-zero sparse interpolation delay
    /// (`1..=Self::MAX_SPARSE_INTERP_DELAY_MS`).
    pub fn collect_sparse_interp_delays(&self, out: &mut Vec<(i32, i32)>) {
        out.clear();
        let now_ms = self.current_tick_time_ms();
        for (&entity_num, track) in &self.cadence_tracks {
            let delay_ms =
                (track.delay_at(now_ms).round() as i32).clamp(0, Self::MAX_SPARSE_INTERP_DELAY_MS);
            if delay_ms > 0 {
                out.push((entity_num, delay_ms));
            }
        }
        out.sort_unstable_by_key(|&(entity_num, _)| entity_num);
    }

    pub(super) fn record_fresh_cadence_sample(&mut self, ent: &EntityState) {
        let pos = &ent.pos;
        let snapshot_driven = matches!(
            pos.tr_type,
            TrajectoryType::Interpolate | TrajectoryType::LinearStop
        );
        let finite = pos.tr_base.is_finite()
            && pos.tr_delta.is_finite()
            && ent.apos.tr_base.is_finite()
            && ent.angles.is_finite()
            && ent.angles2.is_finite();
        if !snapshot_driven || !finite {
            self.cadence_tracks.remove(&ent.number);
            return;
        }
        let current_tick = self.tick_counter;
        let now_ms = self.current_tick_time_ms();
        let teleport_bit = ent.e_flags & EF_TELEPORT_BIT;
        let track = self
            .cadence_tracks
            .entry(ent.number)
            .or_insert_with(|| EntityCadenceTrack::new(ent.e_type, teleport_bit, now_ms));
        track.record_fresh(ent, current_tick, now_ms);
    }

    pub(super) fn retain_cadence_tracks_by_nums(&mut self, sorted_nums: &[i32]) {
        self.cadence_tracks
            .retain(|num, _| sorted_nums.binary_search(num).is_ok());
    }

    pub(super) fn retain_cadence_tracks_by_entities(&mut self, sorted_entities: &[EntityState]) {
        self.cadence_tracks.retain(|&num, _| {
            sorted_entities
                .binary_search_by_key(&num, |e| e.number)
                .is_ok()
        });
    }

    /// Clear all accumulated priorities, visible enemy records, and temporal LOS caches.
    pub fn clear(&mut self) {
        self.priority_accumulator.clear();
        self.visible_enemies.clear();
        self.occluded_los_cache.clear();
        self.last_sent_entities.clear();
        self.last_sent_snapshot_seq = None;
        self.cadence_tracks.clear();
        self.tick_counter = 0;
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn has_valid_occluded_los(
        &self,
        entity_num: i32,
        observer_eye: Vec3,
        observer_chase: Option<ObserverChaseCamera>,
        observer_vel: Vec3,
        target_origin: Vec3,
        target_vel: Vec3,
        current_tick: u64,
    ) -> bool {
        self.occluded_los_cache
            .get(&entity_num)
            .is_some_and(|entry| {
                entry.is_valid(
                    observer_eye,
                    observer_chase,
                    observer_vel,
                    target_origin,
                    target_vel,
                    current_tick,
                )
            })
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_occluded_los(
        &mut self,
        entity_num: i32,
        observer_eye: Vec3,
        observer_chase: Option<ObserverChaseCamera>,
        observer_vel: Vec3,
        target_origin: Vec3,
        target_vel: Vec3,
        current_tick: u64,
    ) {
        if !self.occluded_los_cache.contains_key(&entity_num)
            && self.occluded_los_cache.len() >= MAX_OCCLUDED_LOS_CACHE_ENTRIES
        {
            self.occluded_los_cache.retain(|_, entry| {
                current_tick.saturating_sub(entry.recorded_tick) < TEMPORAL_LOS_TTL_TICKS
            });
            if self.occluded_los_cache.len() >= MAX_OCCLUDED_LOS_CACHE_ENTRIES {
                return;
            }
        }
        self.occluded_los_cache.insert(
            entity_num,
            OccludedLosCacheEntry {
                observer_eye,
                observer_chase,
                observer_vel,
                target_origin,
                target_vel,
                recorded_tick: current_tick,
            },
        );
    }

    pub(super) fn prune_occluded_los_cache(
        &mut self,
        grid: &SpatialGrid,
        entities: &[TrackedEntity],
        current_tick: u64,
    ) {
        self.occluded_los_cache.retain(|&num, entry| {
            if current_tick.saturating_sub(entry.recorded_tick) >= TEMPORAL_LOS_TTL_TICKS {
                return false;
            }
            grid.entity_index(num)
                .is_some_and(|idx| idx < entities.len() && entities[idx].state.number == num)
        });
    }
}

/// Output of per-observer interest evaluation separating **relevancy** (in-range + PVS + LOS) from
/// **update selection** (`priority >= 1.0` & within MTU budget).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InterestResult {
    /// Entities selected for fresh delta transmission this tick, sorted by ascending `number`.
    pub updated_entities: Vec<EntityState>,
    /// Sorted, deduplicated entity numbers that passed range, PVS, and LOS relevancy checks.
    pub relevant_entity_nums: Vec<i32>,
    /// Sorted, deduplicated enemy entity numbers that passed LOS AND were emitted.
    pub visible_enemies: Vec<i32>,
    /// Sorted, deduplicated enemy entity numbers that passed LOS but were deferred this tick.
    pub deferred_visible_enemies: Vec<i32>,
    /// Aggregate estimated wire bytes consumed by `updated_entities`.
    pub estimated_bytes_used: usize,
}

impl InterestResult {
    /// Assemble the final sorted `Snapshot.entities` vector using Protocol 84 carry-forward
    /// semantics.
    #[must_use]
    pub fn assemble_snapshot_entities(
        &self,
        old_snap: Option<&Snapshot>,
        max_entities: usize,
        interest_state: Option<&mut ClientInterestState>,
    ) -> AssembledSnapshotEntities {
        let mut assembled = merge_carry_forward_entities(
            &self.updated_entities,
            &self.relevant_entity_nums,
            &self.visible_enemies,
            &self.deferred_visible_enemies,
            old_snap,
            max_entities,
            self.estimated_bytes_used,
            Vec::new(),
        );
        assembled.relevant_entity_nums = self.relevant_entity_nums.clone();
        if let Some(state) = interest_state {
            state.set_visible_enemies(&assembled.visible_enemies);
        }
        assembled
    }

    /// Route a spatial sound origin from `source_entity_num`: exact when the source is in
    /// [`Self::relevant_entity_nums`], or quantized when out of sight.
    #[must_use]
    pub fn route_sound_origin(
        &self,
        source_entity_num: i32,
        raw_origin: Vec3,
    ) -> QuantizedSoundOrigin {
        route_sound_origin_for_observer(source_entity_num, raw_origin, &self.relevant_entity_nums)
    }
}
