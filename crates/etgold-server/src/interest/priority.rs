//! Per-client priority accumulator, temporal occluded-LOS cache, and single-observer selection.

use std::collections::HashMap;

use etgold_net::far_noise::{is_far_noise_entity, profile_accepts_far_noise};
use etgold_net::{EntityState, MsgWriter, ProtocolProfile, Snapshot, TrajectoryType};
use etgold_physics::{CollisionWorld, EntityFlags};
use glam::Vec3;

use super::grid::{ObserverChaseCamera, ObserverView, SpatialGrid, TrackedEntity};
use super::los::{
    PrecomputedObserverPeeks, PrecomputedTargetSamples, QuantizedSoundOrigin,
    TEMPORAL_LOS_TTL_TICKS, TickContext, is_enemy_visible_precomputed, points_in_pvs,
    route_sound_origin_for_observer,
};
use super::mtu::{
    AssembledSnapshotEntities, DELTA_MEASURE_BUFFER_BYTES, DynamicMtuBudget,
    extrapolated_carry_state, measure_delta_entity_bits, merge_carry_forward_entities,
};

/// Distance (Quake units) within which relevant entities accumulate priority to emit every tick
/// (20 Hz native server rate).
pub const NEAR_ENTITY_DISTANCE: f32 = 1024.0;

/// Distance (Quake units) at or beyond which entities are throttled to the lowest priority cadence
/// (every 4–10 ticks = 2–5 Hz; players and vehicles never drop below every 3 ticks).
pub const FAR_ENTITY_DISTANCE: f32 = 4096.0;

/// Priority threshold at or above which an entity is eligible to be packed into the next snapshot.
const PRIORITY_SEND_THRESHOLD: f32 = 1.0;

/// Minimum per-tick priority for players and vehicles beyond [`NEAR_ENTITY_DISTANCE`]: keeps
/// distant combatants at >= ~6.7 Hz (every 3 ticks at 20 Hz) so carry-forward extrapolation
/// ([`super::mtu::CARRY_EXTRAPOLATE_MS`]) only has to bridge short gaps.
const FAR_PLAYER_MIN_INCREMENT: f32 = 0.34;

/// Upper cap on accumulated priority so temporarily budget-starved entities stay bounded.
const MAX_ACCUMULATED_PRIORITY: f32 = 16.0;

/// Squared displacement threshold beyond which a cached occluded LOS verdict is invalidated.
const TEMPORAL_LOS_MOVE_THRESHOLD_SQ: f32 = 16.0 * 16.0;

/// Squared velocity-change threshold beyond which a cached occluded LOS verdict is invalidated.
const TEMPORAL_LOS_VEL_DELTA_SQ: f32 = 64.0 * 64.0;

/// Maximum cached occluded LOS entries retained per client to bound memory strictly.
const MAX_OCCLUDED_LOS_CACHE_ENTRIES: usize = 256;

/// Largest per-entity extra interpolation delay (ms) that an ETGold Native client applies to
/// sparsely updated distant players and vehicles (`etgold_cgame::interp::remote`).
const MAX_SPARSE_INTERP_DELAY_MS: i32 = 150;

/// Native snapshot interval in milliseconds (`sv_fps = 20`, matching `DEFAULT_INTERVAL_MS` in
/// `etgold_cgame::interp::remote`).
const NATIVE_SNAP_INTERVAL_MS: f32 = 50.0;

/// Time (ms) over which a remote entity's extra interpolation delay slews to a new target
/// (`DELAY_SLEW_MS` in `etgold_cgame::interp::remote`).
const SPARSE_DELAY_SLEW_MS: f64 = 750.0;

/// Moving-average weight for newly observed update gaps (`INTERVAL_EMA_WEIGHT` in
/// `etgold_cgame::interp::remote`).
const SPARSE_INTERVAL_EMA_WEIGHT: f32 = 0.25;

/// Update gaps longer than this (ms) are idle periods, not a send cadence (`MAX_CADENCE_GAP_MS`
/// in `etgold_cgame::interp::remote`).
const SPARSE_MAX_CADENCE_GAP_MS: u64 = 600;

/// Speed slack (u/s) in the client's warp detector (`WARP_SLACK_SPEED` in
/// `etgold_cgame::interp::remote`).
const SPARSE_WARP_SLACK_SPEED: f32 = 400.0;

/// Distance slack (units) in the client's warp detector (`WARP_SLACK_DIST` in
/// `etgold_cgame::interp::remote`).
const SPARSE_WARP_SLACK_DIST: f32 = 128.0;

/// `EF_TELEPORT_BIT`: flips on respawn / teleport so client tracks reset their delay.
const EF_TELEPORT_BIT: i32 = EntityFlags::TELEPORT_BIT.bits() as i32;

/// Motion fields that distinguish fresh updates from carry-forward frames on the client's
/// `RemoteMotionTracks` (`etgold-cgame/src/interp/remote.rs`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct SparseSampleKey {
    pos_base: Vec3,
    pos_delta: Vec3,
    apos_base: Vec3,
    angles: Vec3,
    angles2: Vec3,
}

impl SparseSampleKey {
    #[inline]
    fn of(ent: &EntityState) -> Self {
        Self {
            pos_base: ent.pos.tr_base,
            pos_delta: ent.pos.tr_delta,
            apos_base: ent.apos.tr_base,
            angles: ent.angles,
            angles2: ent.angles2,
        }
    }
}

/// Mirror of client-side `RemoteMotionTracks` per-entity extra interpolation delay state for a
/// single `(viewer, entity)` pair on the ETGold Native path (#196).
#[derive(Debug, Clone, Copy, PartialEq)]
struct EntityCadenceTrack {
    e_type: i32,
    teleport_bit: i32,
    key: SparseSampleKey,
    has_sample: bool,
    last_sample_tick: u64,
    last_origin: Vec3,
    last_velocity: Vec3,
    interval_ms: f32,
    delay_from_ms: f64,
    delay_to_ms: f64,
    delay_change_ms: f64,
}

impl EntityCadenceTrack {
    fn new(e_type: i32, teleport_bit: i32, now_ms: f64) -> Self {
        Self {
            e_type,
            teleport_bit,
            key: SparseSampleKey::default(),
            has_sample: false,
            last_sample_tick: 0,
            last_origin: Vec3::ZERO,
            last_velocity: Vec3::ZERO,
            interval_ms: NATIVE_SNAP_INTERVAL_MS,
            delay_from_ms: 0.0,
            delay_to_ms: 0.0,
            delay_change_ms: now_ms,
        }
    }

    fn delay_at(&self, now_ms: f64) -> f64 {
        let t = ((now_ms - self.delay_change_ms) / SPARSE_DELAY_SLEW_MS).clamp(0.0, 1.0);
        let delay = self.delay_from_ms + (self.delay_to_ms - self.delay_from_ms) * t;
        if delay.is_finite() {
            delay.clamp(0.0, f64::from(MAX_SPARSE_INTERP_DELAY_MS))
        } else {
            0.0
        }
    }

    fn retarget_delay(&mut self, now_ms: f64) {
        let target = f64::from(self.interval_ms - NATIVE_SNAP_INTERVAL_MS)
            .clamp(0.0, f64::from(MAX_SPARSE_INTERP_DELAY_MS));
        self.delay_from_ms = self.delay_at(now_ms);
        self.delay_to_ms = target;
        self.delay_change_ms = now_ms;
    }

    fn record_fresh(&mut self, ent: &EntityState, current_tick: u64, now_ms: f64) {
        let teleport_bit = ent.e_flags & EF_TELEPORT_BIT;
        if !self.has_sample || self.e_type != ent.e_type || self.teleport_bit != teleport_bit {
            *self = Self::new(ent.e_type, teleport_bit, now_ms);
        }
        let key = SparseSampleKey::of(ent);
        if self.has_sample && self.key == key {
            return;
        }
        self.key = key;
        let origin = ent.pos.tr_base;
        let velocity = ent.pos.tr_delta;
        if self.has_sample {
            let tick_gap = current_tick.saturating_sub(self.last_sample_tick);
            if tick_gap == 0 {
                self.last_origin = origin;
                self.last_velocity = velocity;
                return;
            }
            let gap_ms = tick_gap.saturating_mul(NATIVE_SNAP_INTERVAL_MS as u64);
            let max_speed = self.last_velocity.length().max(velocity.length());
            let warp_limit = (max_speed * 2.0 + SPARSE_WARP_SLACK_SPEED) * gap_ms as f32 * 0.001
                + SPARSE_WARP_SLACK_DIST;
            let warped = origin.distance(self.last_origin) > warp_limit;
            if !warped && gap_ms <= SPARSE_MAX_CADENCE_GAP_MS {
                self.interval_ms += (gap_ms as f32 - self.interval_ms) * SPARSE_INTERVAL_EMA_WEIGHT;
            }
        }
        self.has_sample = true;
        self.last_sample_tick = current_tick;
        self.last_origin = origin;
        self.last_velocity = velocity;
        self.retarget_delay(now_ms);
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct OccludedLosCacheEntry {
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
    tick_counter: u64,
    occluded_los_cache: HashMap<i32, OccludedLosCacheEntry>,
    /// Entities (sorted ascending) of the latest snapshot assembled for this client: what it
    /// holds, or will hold once in-flight snapshots arrive, newer than its acknowledged delta
    /// base. Throttled entities are carried forward from here so they never roll back.
    last_sent_entities: Vec<EntityState>,
    /// Per-entity send-cadence tracks mirroring client-side `RemoteMotionTracks` extra
    /// interpolation delay for sparsely updated distant players and vehicles (#196).
    cadence_tracks: HashMap<i32, EntityCadenceTrack>,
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
    /// Native client is applying when rendering `entity_num` (#196).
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
            let delay_ms = (track.delay_at(now_ms).round() as i32)
                .clamp(0, Self::MAX_SPARSE_INTERP_DELAY_MS);
            if delay_ms > 0 {
                out.push((entity_num, delay_ms));
            }
        }
        out.sort_unstable_by_key(|&(entity_num, _)| entity_num);
    }

    fn record_fresh_cadence_sample(&mut self, ent: &EntityState) {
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

    fn retain_cadence_tracks_by_nums(&mut self, sorted_nums: &[i32]) {
        self.cadence_tracks
            .retain(|num, _| sorted_nums.binary_search(num).is_ok());
    }

    fn retain_cadence_tracks_by_entities(&mut self, sorted_entities: &[EntityState]) {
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
        self.cadence_tracks.clear();
        self.tick_counter = 0;
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn has_valid_occluded_los(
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
    fn record_occluded_los(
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

    fn prune_occluded_los_cache(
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

/// Starting accumulator value for an entity that just became relevant: a deterministic
/// per-entity phase in `[0.0, 0.9)` (golden-ratio sequence over entity numbers).
///
/// Throttled entities that turn relevant together (spawn waves, a teleporting observer) would
/// otherwise all reach [`PRIORITY_SEND_THRESHOLD`] on the same tick and keep firing in lockstep:
/// periodic bursts that overflow the MTU budget, get partly deferred and turn a steady cadence
/// into irregular gaps. Staggered phases spread them evenly over their cadence; since the
/// accumulator resets to `0.0` on every send, each entity then keeps a steady interval.
#[inline]
fn initial_priority_phase(entity_num: i32) -> f32 {
    const GOLDEN_RATIO_FRAC: f32 = 0.618_034;
    ((entity_num.unsigned_abs() % 4096) as f32 * GOLDEN_RATIO_FRAC).fract() * 0.9
}

#[inline]
fn entity_priority_increment(distance: f32, is_player: bool, is_visible_enemy: bool) -> f32 {
    let base = if distance <= NEAR_ENTITY_DISTANCE {
        1.0 + (1.0 - (distance / NEAR_ENTITY_DISTANCE).clamp(0.0, 1.0))
    } else {
        let span = (FAR_ENTITY_DISTANCE - NEAR_ENTITY_DISTANCE).max(1.0);
        let t = ((distance - NEAR_ENTITY_DISTANCE) / span).clamp(0.0, 1.0);
        let inv = 1.0 - t;
        0.125 + 0.875 * inv * inv
    };

    if is_visible_enemy {
        if distance <= NEAR_ENTITY_DISTANCE {
            base + 2.0
        } else {
            (base * 1.25).max(FAR_PLAYER_MIN_INCREMENT)
        }
    } else if is_player {
        if distance <= NEAR_ENTITY_DISTANCE {
            base + 0.5
        } else {
            (base * 1.1).max(FAR_PLAYER_MIN_INCREMENT)
        }
    } else {
        base
    }
}

struct GenerationMarks {
    marks: Vec<u32>,
    stamp: u32,
}

impl GenerationMarks {
    const fn new() -> Self {
        Self {
            marks: Vec::new(),
            stamp: 0,
        }
    }

    #[inline]
    fn reset(&mut self, len: usize) {
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.marks.fill(0);
            self.stamp = 1;
        }
        if self.marks.len() < len {
            self.marks.resize(len, 0);
        }
    }

    #[inline]
    fn mark(&mut self, idx: usize) -> bool {
        let slot = &mut self.marks[idx];
        if *slot == self.stamp {
            return false;
        }
        *slot = self.stamp;
        true
    }

    #[inline]
    fn is_marked(&self, idx: usize) -> bool {
        self.marks.get(idx).is_some_and(|&v| v == self.stamp)
    }
}

/// Reusable per-worker scratch buffers with generation stamps, eliminating per-observer
/// `HashSet<i32>` and temporary `Vec` heap allocations on the hot interest-management path.
pub(super) struct WorkerScratch {
    candidate_indices: Vec<usize>,
    relevant_marks: GenerationMarks,
    enemy_visible_marks: GenerationMarks,
    forced_marks: GenerationMarks,
    forced_exposed_indices: Vec<usize>,
    relevant_nums: Vec<i32>,
    eligible: Vec<(f32, usize, bool)>,
    all_visible_enemy_indices: Vec<usize>,
    delta_writer: MsgWriter,
}

impl WorkerScratch {
    pub(super) fn new() -> Self {
        Self {
            candidate_indices: Vec::new(),
            relevant_marks: GenerationMarks::new(),
            enemy_visible_marks: GenerationMarks::new(),
            forced_marks: GenerationMarks::new(),
            forced_exposed_indices: Vec::new(),
            relevant_nums: Vec::new(),
            eligible: Vec::new(),
            all_visible_enemy_indices: Vec::new(),
            delta_writer: MsgWriter::new(DELTA_MEASURE_BUFFER_BYTES),
        }
    }

    fn begin_observer(&mut self, entity_count: usize) {
        self.relevant_marks.reset(entity_count);
        self.enemy_visible_marks.reset(entity_count);
        self.forced_marks.reset(entity_count);
        self.candidate_indices.clear();
        self.forced_exposed_indices.clear();
        self.relevant_nums.clear();
        self.eligible.clear();
        self.all_visible_enemy_indices.clear();
    }
}

#[allow(clippy::too_many_arguments)]
fn evaluate_relevancy_and_priority(
    world: &dyn CollisionWorld,
    grid: &SpatialGrid,
    entities: &[TrackedEntity],
    observer: &ObserverView,
    observer_idx: Option<usize>,
    interest_state: &mut ClientInterestState,
    tick_ctx: Option<&TickContext<'_>>,
    scratch: &mut WorkerScratch,
) {
    interest_state.tick_counter = interest_state.tick_counter.wrapping_add(1);
    let current_tick = interest_state.tick_counter;

    if !observer.eye_origin.is_finite()
        || !observer.view_distance.is_finite()
        || observer.view_distance <= 0.0
    {
        interest_state.priority_accumulator.clear();
        interest_state.visible_enemies.clear();
        interest_state.occluded_los_cache.clear();
        interest_state.cadence_tracks.clear();
        scratch.begin_observer(entities.len());
        return;
    }

    scratch.begin_observer(entities.len());
    let chase_cam = observer.chase_camera.and_then(|c| {
        c.eye_origin.is_finite().then_some(ObserverChaseCamera {
            eye_origin: c.eye_origin,
            pivot_origin: c.pivot_origin.filter(|p| p.is_finite()),
        })
    });
    let query_radius = match chase_cam {
        Some(c) => {
            let eye_pad = observer.eye_origin.distance(c.eye_origin).min(1024.0);
            let pivot_pad = c
                .pivot_origin
                .map_or(0.0, |p| observer.eye_origin.distance(p).min(1024.0));
            observer.view_distance + eye_pad.max(pivot_pad)
        }
        None => observer.view_distance,
    };
    grid.query_radius(
        observer.eye_origin,
        query_radius,
        &mut scratch.candidate_indices,
    );
    // Broadcast entities beyond the view radius join the candidates (the few in range were
    // already returned by the grid query).
    for (idx, entity) in entities.iter().enumerate() {
        if entity.broadcast
            && observer.eye_origin.distance(entity.world_origin()) > query_radius
            && !scratch.candidate_indices.contains(&idx)
        {
            scratch.candidate_indices.push(idx);
        }
    }

    let obs_vel = if observer.velocity.is_finite() {
        observer.velocity
    } else {
        Vec3::ZERO
    };
    let mut local_obs_peeks: Option<PrecomputedObserverPeeks> = None;
    let mut local_chase_peeks: Option<Option<PrecomputedObserverPeeks>> = None;

    for &idx in &scratch.candidate_indices {
        let Some(entity) = entities.get(idx) else {
            continue;
        };
        if entity.state.number == observer.client_num {
            continue;
        }
        if entity
            .single_client
            .is_some_and(|only| only != observer.client_num)
        {
            continue;
        }
        if entity.enemy_reveal.as_ref().is_some_and(|reveal| {
            observer.team.is_enemy_of(entity.team) && !reveal.contains(&observer.client_num)
        }) {
            continue;
        }
        let origin = entity.world_origin();
        if !origin.is_finite() {
            continue;
        }
        let primary_dist = observer.eye_origin.distance(origin);
        let dist = match chase_cam {
            Some(c) => primary_dist.min(c.eye_origin.distance(origin)),
            None => primary_dist,
        };
        if dist > observer.view_distance && !entity.broadcast {
            continue;
        }

        let is_enemy_target =
            (entity.is_player || entity.is_vehicle) && observer.team.is_enemy_of(entity.team);
        if is_enemy_target {
            let target_vel = entity.world_velocity();
            if interest_state.has_valid_occluded_los(
                entity.state.number,
                observer.eye_origin,
                chase_cam,
                obs_vel,
                origin,
                target_vel,
                current_tick,
            ) {
                continue;
            }

            let visible = if let (Some(ctx), Some(obs_i)) = (tick_ctx, observer_idx) {
                let target_obs_idx = ctx
                    .entity_to_observer
                    .get(idx)
                    .copied()
                    .filter(|&v| v != u32::MAX)
                    .map(|v| v as usize);
                let sym_clear = target_obs_idx.and_then(|other_i| {
                    ctx.sym_cache
                        .test_eye_pair(world, obs_i, other_i, ctx.observer_peeks)
                });
                let other_eye = target_obs_idx
                    .and_then(|other_i| ctx.observer_peeks.get(other_i))
                    .map(|p| p.eye);
                let primary_vis = is_enemy_visible_precomputed(
                    world,
                    &ctx.observer_peeks[obs_i],
                    &ctx.target_samples[idx],
                    sym_clear,
                    other_eye,
                );
                primary_vis
                    || ctx
                        .observer_chase_peeks
                        .get(obs_i)
                        .and_then(Option::as_ref)
                        .is_some_and(|chase_peeks| {
                            is_enemy_visible_precomputed(
                                world,
                                chase_peeks,
                                &ctx.target_samples[idx],
                                None,
                                None,
                            )
                        })
            } else {
                let target_samples = PrecomputedTargetSamples::compute(world, entity);
                let obs_peeks = local_obs_peeks
                    .get_or_insert_with(|| PrecomputedObserverPeeks::compute(world, observer));
                let primary_vis =
                    is_enemy_visible_precomputed(world, obs_peeks, &target_samples, None, None);
                primary_vis
                    || local_chase_peeks
                        .get_or_insert_with(|| {
                            PrecomputedObserverPeeks::compute_chase(world, observer)
                        })
                        .as_ref()
                        .is_some_and(|chase_peeks| {
                            is_enemy_visible_precomputed(
                                world,
                                chase_peeks,
                                &target_samples,
                                None,
                                None,
                            )
                        })
            };

            if !visible {
                interest_state.record_occluded_los(
                    entity.state.number,
                    observer.eye_origin,
                    chase_cam,
                    obs_vel,
                    origin,
                    target_vel,
                    current_tick,
                );
                continue;
            }
            interest_state
                .occluded_los_cache
                .remove(&entity.state.number);
            if scratch.enemy_visible_marks.mark(idx) {
                scratch.all_visible_enemy_indices.push(idx);
            }
        } else {
            let center = if entity.mins.is_finite() && entity.maxs.is_finite() {
                origin + (entity.mins + entity.maxs) * 0.5
            } else {
                origin
            };
            // Far noise cues are heard over hills and through walls: they skip the PVS test.
            let in_pvs = is_far_noise_entity(&entity.state)
                || points_in_pvs(world, observer.eye_origin, origin)
                || points_in_pvs(world, observer.eye_origin, center)
                || chase_cam.is_some_and(|c| {
                    points_in_pvs(world, c.eye_origin, origin)
                        || points_in_pvs(world, c.eye_origin, center)
                        || c.pivot_origin.is_some_and(|p| {
                            points_in_pvs(world, p, origin) || points_in_pvs(world, p, center)
                        })
                });
            if !in_pvs {
                continue;
            }
        }

        if entity.is_vehicle {
            for &occ in &entity.vehicle_exposed_occupants {
                if occ == observer.client_num {
                    continue;
                }
                if let Some(occ_idx) = grid.entity_index(occ)
                    && entities.get(occ_idx).is_some_and(|e| e.state.number == occ)
                    && scratch.forced_marks.mark(occ_idx)
                {
                    scratch.forced_exposed_indices.push(occ_idx);
                }
            }
        }
        // Symmetric guarantee: if a seated occupant is visible (e.g. an enemy in an open-top
        // light car whose head/torso clears cover before the low hull does), their vehicle MUST
        // also be replicated so riders never appear floating without a hull.
        if entity.is_player
            && let Some(seat) = etgold_net::decode_entity_vehicle_seat(&entity.state)
            && let Some(veh_idx) = grid.entity_index(seat.vehicle_entity_num)
            && entities
                .get(veh_idx)
                .is_some_and(|e| e.state.number == seat.vehicle_entity_num && e.is_vehicle)
            && scratch.forced_marks.mark(veh_idx)
        {
            scratch.forced_exposed_indices.push(veh_idx);
        }

        if scratch.relevant_marks.mark(idx) {
            scratch.relevant_nums.push(entity.state.number);
        }
        let mut inc =
            entity_priority_increment(dist, entity.is_player || entity.is_vehicle, is_enemy_target);
        if is_far_noise_entity(&entity.state) {
            // A 400 ms far noise cue must go out at once, not on a distant throttled cadence.
            inc = inc.max(PRIORITY_SEND_THRESHOLD);
        }
        let acc = interest_state
            .priority_accumulator
            .entry(entity.state.number)
            .or_insert_with(|| {
                // Throttled entities start at a staggered phase; per-tick ones need none.
                if inc < PRIORITY_SEND_THRESHOLD {
                    initial_priority_phase(entity.state.number)
                } else {
                    0.0
                }
            });
        *acc = (*acc + inc).min(MAX_ACCUMULATED_PRIORITY);
        let score = *acc;

        if score >= PRIORITY_SEND_THRESHOLD {
            scratch.eligible.push((score, idx, is_enemy_target));
        }
    }

    // Guarantee exposed occupants of any visible vehicle AND the parent vehicle of any visible
    // seated occupant are included in the snapshot in `O(1)` per link (including bumping
    // staggered priority accumulators so neither the hull nor its rider is dropped on first sight).
    let mut forced_cursor = 0;
    while forced_cursor < scratch.forced_exposed_indices.len() {
        let forced_idx = scratch.forced_exposed_indices[forced_cursor];
        forced_cursor += 1;
        let entity = &entities[forced_idx];
        let num = entity.state.number;
        let origin = entity.world_origin();
        if !origin.is_finite() {
            continue;
        }
        if entity.is_vehicle {
            for &occ in &entity.vehicle_exposed_occupants {
                if occ == observer.client_num {
                    continue;
                }
                if let Some(occ_idx) = grid.entity_index(occ)
                    && entities.get(occ_idx).is_some_and(|e| e.state.number == occ)
                    && scratch.forced_marks.mark(occ_idx)
                {
                    scratch.forced_exposed_indices.push(occ_idx);
                }
            }
        }
        let is_enemy = observer.team.is_enemy_of(entity.team);
        if scratch.relevant_marks.is_marked(forced_idx) {
            // Already relevant, but beyond `NEAR_ENTITY_DISTANCE` staggered priority throttling
            // may have left it below `PRIORITY_SEND_THRESHOLD`; promote it so vehicle and rider
            // arrive together.
            let acc = interest_state
                .priority_accumulator
                .entry(num)
                .or_insert(0.0);
            if *acc < PRIORITY_SEND_THRESHOLD {
                *acc = PRIORITY_SEND_THRESHOLD;
                scratch.eligible.push((*acc, forced_idx, is_enemy));
            }
            continue;
        }
        if is_enemy {
            interest_state.occluded_los_cache.remove(&num);
            if scratch.enemy_visible_marks.mark(forced_idx) {
                scratch.all_visible_enemy_indices.push(forced_idx);
            }
        }
        if scratch.relevant_marks.mark(forced_idx) {
            scratch.relevant_nums.push(num);
        }
        let dist = observer.eye_origin.distance(origin);
        let inc = entity_priority_increment(dist, true, is_enemy).max(PRIORITY_SEND_THRESHOLD);
        let acc = interest_state
            .priority_accumulator
            .entry(num)
            .or_insert(0.0);
        *acc = (*acc + inc).clamp(PRIORITY_SEND_THRESHOLD, MAX_ACCUMULATED_PRIORITY);
        scratch.eligible.push((*acc, forced_idx, is_enemy));
    }

    interest_state.priority_accumulator.retain(|&num, _| {
        grid.entity_index(num).is_some_and(|idx| {
            idx < entities.len()
                && entities[idx].state.number == num
                && scratch.relevant_marks.is_marked(idx)
        })
    });
    interest_state.prune_occluded_los_cache(grid, entities, current_tick);

    scratch.relevant_nums.sort_unstable();
    scratch.relevant_nums.dedup();

    scratch
        .eligible
        .sort_by(|&(score_a, idx_a, _), &(score_b, idx_b, _)| {
            score_b.total_cmp(&score_a).then_with(|| {
                entities[idx_a]
                    .state
                    .number
                    .cmp(&entities[idx_b].state.number)
            })
        });
}

#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate_observer_with_context(
    world: &dyn CollisionWorld,
    grid: &SpatialGrid,
    entities: &[TrackedEntity],
    observer: &ObserverView,
    observer_idx: Option<usize>,
    interest_state: &mut ClientInterestState,
    tick_ctx: Option<&TickContext<'_>>,
    scratch: &mut WorkerScratch,
) -> InterestResult {
    evaluate_relevancy_and_priority(
        world,
        grid,
        entities,
        observer,
        observer_idx,
        interest_state,
        tick_ctx,
        scratch,
    );

    let mut used_bytes = 0usize;
    let mut updated_entities = Vec::with_capacity(scratch.eligible.len());
    let mut visible_enemies = Vec::new();

    for &(_score, idx, is_enemy) in &scratch.eligible {
        let entity = &entities[idx];
        let cost = entity.estimated_wire_bytes.max(1);
        if used_bytes.saturating_add(cost) > observer.byte_budget {
            continue;
        }
        used_bytes += cost;
        updated_entities.push(entity.state);
        if entity.is_player || entity.is_vehicle {
            interest_state.record_fresh_cadence_sample(&entity.state);
        }
        if let Some(acc) = interest_state
            .priority_accumulator
            .get_mut(&entity.state.number)
        {
            *acc = 0.0;
        }
        if is_enemy {
            visible_enemies.push(entity.state.number);
        }
    }
    interest_state.retain_cadence_tracks_by_nums(&scratch.relevant_nums);

    updated_entities.sort_by_key(|state| state.number);
    visible_enemies.sort_unstable();
    visible_enemies.dedup();

    let mut deferred_visible_enemies = Vec::new();
    for &idx in &scratch.all_visible_enemy_indices {
        let num = entities[idx].state.number;
        if visible_enemies.binary_search(&num).is_err() {
            deferred_visible_enemies.push(num);
        }
    }
    deferred_visible_enemies.sort_unstable();
    deferred_visible_enemies.dedup();

    interest_state.set_visible_enemies(&visible_enemies);

    InterestResult {
        updated_entities,
        relevant_entity_nums: scratch.relevant_nums.clone(),
        visible_enemies,
        deferred_visible_enemies,
        estimated_bytes_used: used_bytes,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate_observer_with_dynamic_mtu_inner(
    world: &dyn CollisionWorld,
    grid: &SpatialGrid,
    entities: &[TrackedEntity],
    observer: &ObserverView,
    observer_idx: Option<usize>,
    interest_state: &mut ClientInterestState,
    budget: &DynamicMtuBudget<'_>,
    tick_ctx: Option<&TickContext<'_>>,
    scratch: &mut WorkerScratch,
    recycled_entities: Vec<EntityState>,
) -> AssembledSnapshotEntities {
    evaluate_relevancy_and_priority(
        world,
        grid,
        entities,
        observer,
        observer_idx,
        interest_state,
        tick_ctx,
        scratch,
    );

    let remove_bits_each = (budget.profile.entity_num_bits() as usize) + 1;
    let old_ents_opt = budget.old_snap.map(|s| s.entities.as_slice());

    let mut pending_removals = 0usize;
    if let Some(old_ents) = old_ents_opt {
        for old_e in old_ents {
            if scratch.relevant_nums.binary_search(&old_e.number).is_err() {
                pending_removals += 1;
            }
        }
    }
    let removal_overhead_bits = pending_removals.saturating_mul(remove_bits_each);
    let total_budget_bits = budget.remaining_bytes.saturating_mul(8);
    let mut available_bits = total_budget_bits.saturating_sub(removal_overhead_bits);
    let mut used_delta_bits = 0usize;

    let default_baseline = EntityState::default();
    let old_is_sorted =
        old_ents_opt.is_some_and(|ents| ents.windows(2).all(|w| w[0].number < w[1].number));

    let track_sparse_cadence = budget.profile == ProtocolProfile::EtGoldNative;
    let mut updated_entities = Vec::with_capacity(scratch.eligible.len().min(budget.max_entities));
    let mut emitted_enemies = Vec::new();

    for &(_score, idx, is_enemy) in &scratch.eligible {
        if updated_entities.len() >= budget.max_entities {
            break;
        }
        let entity = &entities[idx];
        let num = entity.state.number;
        // Native far noise cues (#171): never to stock profiles (a stock cgame errors on unknown
        // events), nor back to the client that made the noise.
        if is_far_noise_entity(&entity.state)
            && (!profile_accepts_far_noise(budget.profile)
                || entity.state.other_entity_num == observer.client_num)
        {
            continue;
        }

        let old_state = old_ents_opt.and_then(|ents| {
            if old_is_sorted {
                ents.binary_search_by_key(&num, |e| e.number)
                    .ok()
                    .map(|pos| &ents[pos])
            } else {
                ents.iter().find(|e| e.number == num)
            }
        });

        let (from_state, force) = if let Some(old) = old_state {
            (old, false)
        } else {
            let base = u16::try_from(num)
                .ok()
                .and_then(|k| budget.baselines.get(&k))
                .unwrap_or(&default_baseline);
            (base, true)
        };

        let Some(delta_bits) = measure_delta_entity_bits(
            &mut scratch.delta_writer,
            from_state,
            &entity.state,
            force,
            budget.profile,
        ) else {
            continue;
        };

        if delta_bits > available_bits {
            continue;
        }
        available_bits -= delta_bits;
        used_delta_bits += delta_bits;
        updated_entities.push(entity.state);
        if track_sparse_cadence && (entity.is_player || entity.is_vehicle) {
            interest_state.record_fresh_cadence_sample(&entity.state);
        }
        if let Some(acc) = interest_state.priority_accumulator.get_mut(&num) {
            *acc = 0.0;
        }
        if is_enemy {
            emitted_enemies.push(num);
        }
    }

    updated_entities.sort_by_key(|e| e.number);

    // Relevant entities not refreshed this tick are carried forward from the latest snapshot
    // assembled for this client, not from its acknowledged delta base `old_snap`: with any latency
    // the delta base lags a round trip behind, so carrying it verbatim rolls a throttled entity
    // back to an older state (distant players and vehicles jump back and forth between their
    // throttled updates) and drops entities first sent in a not-yet-acknowledged snapshot (they
    // blink out). Such consistency carries cost delta bits against `old_snap` and are always
    // sent; once the client acknowledges them they stay byte-identical (0 bits).
    //
    // A moving player whose latest state the client has acknowledged would freeze until its next
    // throttled update, then jump: it is re-timed once as a bounded `TR_LINEAR_STOP`
    // extrapolation when that fits the MTU budget.
    if let (Some(old), Some(old_ents)) = (budget.old_snap, old_ents_opt) {
        let fresh_count = updated_entities.len();
        let last_sent = std::mem::take(&mut interest_state.last_sent_entities);
        let last_sent_sorted = last_sent.windows(2).all(|w| w[0].number < w[1].number);
        for &num in &scratch.relevant_nums {
            if updated_entities.len() >= budget.max_entities {
                break;
            }
            if updated_entities[..fresh_count]
                .binary_search_by_key(&num, |e| e.number)
                .is_ok()
            {
                continue;
            }
            let old_state = find_entity_state(old_ents, num, old_is_sorted);
            let Some(base) = find_entity_state(&last_sent, num, last_sent_sorted).or(old_state)
            else {
                continue;
            };
            let acked = old_state == Some(base);
            let is_player = grid
                .entity_index(num)
                .and_then(|idx| entities.get(idx))
                .is_some_and(|e| e.state.number == num && e.is_player);
            let carry = if acked && is_player {
                extrapolated_carry_state(base, old.server_time).unwrap_or(*base)
            } else {
                *base
            };
            let (from_state, force) = match old_state {
                // Byte-identical carry: `merge_carry_forward_entities` keeps it at 0 bits.
                Some(prev) if *prev == carry => continue,
                Some(prev) => (prev, false),
                None => (
                    u16::try_from(num)
                        .ok()
                        .and_then(|k| budget.baselines.get(&k))
                        .unwrap_or(&default_baseline),
                    true,
                ),
            };
            let Some(delta_bits) = measure_delta_entity_bits(
                &mut scratch.delta_writer,
                from_state,
                &carry,
                force,
                budget.profile,
            ) else {
                continue;
            };
            if acked && delta_bits > available_bits {
                // Optional extrapolation does not fit: plain 0-bit carry instead.
                continue;
            }
            available_bits = available_bits.saturating_sub(delta_bits);
            used_delta_bits += delta_bits;
            updated_entities.push(carry);
        }
        interest_state.last_sent_entities = last_sent;
        if updated_entities.len() > fresh_count {
            updated_entities.sort_by_key(|e| e.number);
        }
    }

    emitted_enemies.sort_unstable();
    emitted_enemies.dedup();

    let mut deferred_enemies = Vec::new();
    for &idx in &scratch.all_visible_enemy_indices {
        let num = entities[idx].state.number;
        if emitted_enemies.binary_search(&num).is_err() {
            deferred_enemies.push(num);
        }
    }
    deferred_enemies.sort_unstable();
    deferred_enemies.dedup();

    let wire_bytes_used = (used_delta_bits + removal_overhead_bits).div_ceil(8);
    let mut assembled = merge_carry_forward_entities(
        &updated_entities,
        &scratch.relevant_nums,
        &emitted_enemies,
        &deferred_enemies,
        budget.old_snap,
        budget.max_entities,
        wire_bytes_used,
        recycled_entities,
    );
    assembled.relevant_entity_nums = scratch.relevant_nums.clone();
    interest_state.set_visible_enemies(&assembled.visible_enemies);
    if track_sparse_cadence {
        interest_state.retain_cadence_tracks_by_entities(&assembled.entities);
    } else {
        interest_state.cadence_tracks.clear();
    }
    interest_state.last_sent_entities.clear();
    interest_state
        .last_sent_entities
        .extend_from_slice(&assembled.entities);
    assembled
}

/// Look up `num` in `states`, by binary search when they are sorted by `number`.
#[inline]
fn find_entity_state(states: &[EntityState], num: i32, sorted: bool) -> Option<&EntityState> {
    if sorted {
        states
            .binary_search_by_key(&num, |e| e.number)
            .ok()
            .map(|idx| &states[idx])
    } else {
        states.iter().find(|e| e.number == num)
    }
}

/// Select relevant, visible entities for `observer` in descending priority order up to
/// `observer.byte_budget`, returning `(sorted_entities, visible_enemy_nums)`.
pub fn select_entities_for_observer(
    world: &dyn CollisionWorld,
    grid: &SpatialGrid,
    entities: &[TrackedEntity],
    observer: &ObserverView,
    interest_state: &mut ClientInterestState,
) -> (Vec<EntityState>, Vec<i32>) {
    let mut scratch = WorkerScratch::new();
    let result = evaluate_observer_with_context(
        world,
        grid,
        entities,
        observer,
        None,
        interest_state,
        None,
        &mut scratch,
    );
    (result.updated_entities, result.visible_enemies)
}

/// Evaluate interest management for a single observer, returning a structured [`InterestResult`]
/// separating relevancy from update selection for Protocol 84 carry-forward assembly.
pub fn evaluate_observer_interest(
    world: &dyn CollisionWorld,
    grid: &SpatialGrid,
    entities: &[TrackedEntity],
    observer: &ObserverView,
    interest_state: &mut ClientInterestState,
) -> InterestResult {
    let mut scratch = WorkerScratch::new();
    evaluate_observer_with_context(
        world,
        grid,
        entities,
        observer,
        None,
        interest_state,
        None,
        &mut scratch,
    )
}

/// Evaluate interest management for a single observer using **exact** Protocol 84 delta wire-byte
/// measurement (`write_delta_entity`) against `budget.remaining_bytes` and return the
/// carry-forward assembled [`AssembledSnapshotEntities`].
pub fn select_entities_with_dynamic_mtu(
    world: &dyn CollisionWorld,
    grid: &SpatialGrid,
    entities: &[TrackedEntity],
    observer: &ObserverView,
    interest_state: &mut ClientInterestState,
    budget: &DynamicMtuBudget<'_>,
) -> AssembledSnapshotEntities {
    let mut scratch = WorkerScratch::new();
    evaluate_observer_with_dynamic_mtu_inner(
        world,
        grid,
        entities,
        observer,
        None,
        interest_state,
        budget,
        None,
        &mut scratch,
        Vec::new(),
    )
}
