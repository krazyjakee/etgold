//! Per-client priority accumulator, temporal occluded-LOS cache, and single-observer selection.

mod cadence;
mod state;

use std::collections::BTreeMap;

use etgold_net::far_noise::{is_far_noise_entity, profile_accepts_far_noise};
use etgold_net::protocol::ENTITY_RAW_FIELDS;
use etgold_net::{EntityState, MAX_MSGLEN, MsgWriter, ProtocolProfile};
use etgold_physics::CollisionWorld;
use glam::Vec3;

pub use self::state::{ClientInterestState, InterestResult};
use super::grid::{ObserverChaseCamera, ObserverView, SpatialGrid, TrackedEntity};
use super::los::{
    PrecomputedObserverPeeks, PrecomputedTargetSamples, TickContext, is_enemy_visible_precomputed,
    points_in_pvs,
};
use super::mtu::{
    AssembledSnapshotEntities, DELTA_MEASURE_BUFFER_BYTES, DynamicMtuBudget,
    extrapolated_carry_state, measure_delta_entity_bits, measure_delta_entity_bits_with_to_raw,
    merge_carry_forward_entities_into,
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
    updated_entities: Vec<EntityState>,
    emitted_enemies: Vec<i32>,
    deferred_enemies: Vec<i32>,
    carry_bits: Vec<usize>,
    delta_writer: MsgWriter,
    tx_msg_writer: Option<MsgWriter>,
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
            updated_entities: Vec::new(),
            emitted_enemies: Vec::new(),
            deferred_enemies: Vec::new(),
            carry_bits: Vec::new(),
            delta_writer: MsgWriter::new(DELTA_MEASURE_BUFFER_BYTES),
            tx_msg_writer: None,
        }
    }

    pub(super) fn snapshot_writer(&mut self) -> &mut MsgWriter {
        self.tx_msg_writer
            .get_or_insert_with(|| MsgWriter::new(MAX_MSGLEN))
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
        self.updated_entities.clear();
        self.emitted_enemies.clear();
        self.deferred_enemies.clear();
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
    // Broadcast entities beyond the view radius join the candidates (`query_radius` leaves
    // `candidate_indices[..grid_len]` sorted ascending).
    let grid_len = scratch.candidate_indices.len();
    for &idx in grid.broadcast_indices() {
        if let Some(entity) = entities.get(idx)
            && observer.eye_origin.distance(entity.world_origin()) > query_radius
            && scratch.candidate_indices[..grid_len]
                .binary_search(&idx)
                .is_err()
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
                let sym_probe = ctx
                    .entity_to_observer
                    .get(idx)
                    .copied()
                    .filter(|&v| v != u32::MAX)
                    .map(|other_i| (ctx.sym_cache, obs_i, other_i as usize, ctx.observer_peeks));
                let primary_vis = is_enemy_visible_precomputed(
                    world,
                    &ctx.observer_peeks[obs_i],
                    &ctx.target_samples[idx],
                    sym_probe,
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
                            )
                        })
            } else {
                let target_samples = PrecomputedTargetSamples::compute(world, entity);
                let obs_peeks = local_obs_peeks
                    .get_or_insert_with(|| PrecomputedObserverPeeks::compute(world, observer));
                let primary_vis =
                    is_enemy_visible_precomputed(world, obs_peeks, &target_samples, None);
                primary_vis
                    || local_chase_peeks
                        .get_or_insert_with(|| {
                            PrecomputedObserverPeeks::compute_chase(world, observer)
                        })
                        .as_ref()
                        .is_some_and(|chase_peeks| {
                            is_enemy_visible_precomputed(world, chase_peeks, &target_samples, None)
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
        // Distant props can wait eight ticks. Short mover trajectories and
        // transient sound cues would expire between updates at that cadence.
        if entity.full_rate || is_far_noise_entity(&entity.state) {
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

#[inline]
fn lookup_baseline<'a>(
    num: i32,
    flat_baselines: Option<&'a [EntityState]>,
    baselines: &'a BTreeMap<u16, EntityState>,
    default_baseline: &'a EntityState,
) -> &'a EntityState {
    if let Some(flat) = flat_baselines {
        return usize::try_from(num)
            .ok()
            .and_then(|idx| flat.get(idx))
            .unwrap_or(default_baseline);
    }
    u16::try_from(num)
        .ok()
        .and_then(|k| baselines.get(&k))
        .unwrap_or(default_baseline)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate_observer_with_dynamic_mtu_inner(
    world: &dyn CollisionWorld,
    grid: &SpatialGrid,
    entities: &[TrackedEntity],
    entity_raw_fields: Option<&[[u32; ENTITY_RAW_FIELDS]]>,
    observer: &ObserverView,
    observer_idx: Option<usize>,
    interest_state: &mut ClientInterestState,
    budget: &DynamicMtuBudget<'_>,
    flat_baselines: Option<&[EntityState]>,
    tick_ctx: Option<&TickContext<'_>>,
    scratch: &mut WorkerScratch,
    recycled_entities: Vec<EntityState>,
    recycled_visible_enemies: Vec<i32>,
    mut recycled_relevant_nums: Vec<i32>,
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
    let old_is_sorted =
        old_ents_opt.is_some_and(|ents| ents.windows(2).all(|w| w[0].number < w[1].number));

    let mut pending_removals = 0usize;
    if let Some(old_ents) = old_ents_opt {
        if old_is_sorted {
            let rel = &scratch.relevant_nums;
            let mut rel_idx = 0usize;
            for old_e in old_ents {
                let num = old_e.number;
                while rel_idx < rel.len() && rel[rel_idx] < num {
                    rel_idx += 1;
                }
                if rel_idx >= rel.len() || rel[rel_idx] != num {
                    pending_removals += 1;
                }
            }
        } else {
            for old_e in old_ents {
                if scratch.relevant_nums.binary_search(&old_e.number).is_err() {
                    pending_removals += 1;
                }
            }
        }
    }
    let removal_overhead_bits = pending_removals.saturating_mul(remove_bits_each);
    let total_budget_bits = budget.remaining_bytes.saturating_mul(8);
    let mut available_bits = total_budget_bits.saturating_sub(removal_overhead_bits);
    let mut used_delta_bits = 0usize;

    let default_baseline = EntityState::default();

    let track_sparse_cadence = budget.profile == ProtocolProfile::EtGoldNative;
    let WorkerScratch {
        eligible,
        relevant_nums,
        all_visible_enemy_indices,
        updated_entities,
        emitted_enemies,
        deferred_enemies,
        carry_bits,
        relevant_marks,
        delta_writer,
        ..
    } = scratch;
    updated_entities.clear();
    emitted_enemies.clear();

    let last_sent_sorted = interest_state
        .last_sent_entities
        .windows(2)
        .all(|w| w[0].number < w[1].number);
    // A throttled entity still costs bits until the client acknowledges its most
    // recently sent state (#184). Reserve those bits before spending the packet on
    // fresh updates (#272). A fresh update replaces its own carry, never both.
    let mut reserved_bits = 0usize;
    carry_bits.clear();
    if let Some(old) = old_ents_opt
        && !interest_state.last_sent_entities.is_empty()
    {
        carry_bits.resize(entities.len(), 0);
        let mut old_cursor = 0;
        for last in &interest_state.last_sent_entities {
            let num = last.number;
            let Some(idx) = grid
                .entity_index(num)
                .filter(|&i| i < entities.len() && relevant_marks.is_marked(i))
            else {
                continue;
            };
            let ack = if old_is_sorted && last_sent_sorted {
                advance_entity_state(old, &mut old_cursor, num)
            } else {
                find_entity_state(old, num, old_is_sorted)
            };
            if ack == Some(last) {
                continue;
            }
            let from = ack.unwrap_or_else(|| {
                lookup_baseline(num, flat_baselines, budget.baselines, &default_baseline)
            });
            if let Some(bits) =
                measure_delta_entity_bits(delta_writer, from, last, ack.is_none(), budget.profile)
            {
                carry_bits[idx] = bits;
                reserved_bits += bits;
            }
        }
    }

    for &(_score, idx, is_enemy) in eligible.iter() {
        if updated_entities.len() >= budget.max_entities {
            break;
        }
        let entity = &entities[idx];
        let num = entity.state.number;
        // Native far noise cues: never to stock profiles (a stock cgame errors on unknown
        // events), nor back to the client that made the noise.
        if is_far_noise_entity(&entity.state)
            && (!profile_accepts_far_noise(budget.profile)
                || entity.state.other_entity_num == observer.client_num)
        {
            continue;
        }

        let old_state = old_ents_opt.and_then(|ents| find_entity_state(ents, num, old_is_sorted));

        let (from_state, force) = if let Some(old) = old_state {
            (old, false)
        } else {
            let base = lookup_baseline(num, flat_baselines, budget.baselines, &default_baseline);
            (base, true)
        };

        let Some(delta_bits) = (if let Some(raws) = entity_raw_fields {
            measure_delta_entity_bits_with_to_raw(
                from_state,
                &entity.state,
                &raws[idx],
                &default_baseline,
                force,
                budget.profile,
            )
        } else {
            measure_delta_entity_bits(
                delta_writer,
                from_state,
                &entity.state,
                force,
                budget.profile,
            )
        }) else {
            continue;
        };

        let other_carries = reserved_bits.saturating_sub(carry_bits.get(idx).copied().unwrap_or(0));
        if delta_bits > available_bits.saturating_sub(other_carries) {
            continue;
        }
        reserved_bits = other_carries;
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
        // Only optional extrapolation can spend the remainder. If mandatory carries
        // alone exceed a shrinking budget, preserve continuity instead of rolling back.
        available_bits = available_bits.saturating_sub(reserved_bits);
        let fresh_count = updated_entities.len();
        let last_sent = std::mem::take(&mut interest_state.last_sent_entities);
        let mut fresh_cursor = 0usize;
        let mut old_cursor = 0usize;
        let mut last_cursor = 0usize;
        for &num in relevant_nums.iter() {
            if updated_entities.len() >= budget.max_entities {
                break;
            }
            while fresh_cursor < fresh_count && updated_entities[fresh_cursor].number < num {
                fresh_cursor += 1;
            }
            if fresh_cursor < fresh_count && updated_entities[fresh_cursor].number == num {
                continue;
            }
            let old_state = if old_is_sorted {
                advance_entity_state(old_ents, &mut old_cursor, num)
            } else {
                old_ents.iter().find(|e| e.number == num)
            };
            let last_state = if last_sent_sorted {
                advance_entity_state(&last_sent, &mut last_cursor, num)
            } else {
                last_sent.iter().find(|e| e.number == num)
            };
            let Some(base) = last_state.or(old_state) else {
                continue;
            };
            let Some(idx) = grid.entity_index(num) else {
                continue;
            };
            if old_state != Some(base) {
                // Already measured and reserved against this exact delta base above.
                if let Some(&bits) = carry_bits.get(idx).filter(|&&bits| bits > 0) {
                    used_delta_bits += bits;
                    updated_entities.push(*base);
                }
                continue;
            }
            // An acknowledged unchanged state costs nothing in the merge. Only
            // moving players may need a new delta for bounded extrapolation.
            if !entities
                .get(idx)
                .is_some_and(|e| e.state.number == num && e.is_player)
            {
                continue;
            }
            let Some(carry) = extrapolated_carry_state(base, old.server_time) else {
                continue;
            };
            let Some(delta_bits) =
                measure_delta_entity_bits(delta_writer, base, &carry, false, budget.profile)
            else {
                continue;
            };
            if delta_bits > available_bits {
                continue;
            }
            available_bits -= delta_bits;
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

    deferred_enemies.clear();
    for &idx in all_visible_enemy_indices.iter() {
        let num = entities[idx].state.number;
        if emitted_enemies.binary_search(&num).is_err() {
            deferred_enemies.push(num);
        }
    }
    deferred_enemies.sort_unstable();
    deferred_enemies.dedup();

    let wire_bytes_used = (used_delta_bits + removal_overhead_bits).div_ceil(8);
    let mut assembled = merge_carry_forward_entities_into(
        updated_entities,
        relevant_nums,
        emitted_enemies,
        deferred_enemies,
        budget.old_snap,
        budget.max_entities,
        wire_bytes_used,
        recycled_entities,
        recycled_visible_enemies,
    );
    recycled_relevant_nums.clear();
    recycled_relevant_nums.extend_from_slice(relevant_nums);
    assembled.relevant_entity_nums = recycled_relevant_nums;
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

/// Advance monotonic `cursor` through `states` (sorted ascending by `number`) to find `num`.
#[inline]
fn advance_entity_state<'a>(
    states: &'a [EntityState],
    cursor: &mut usize,
    num: i32,
) -> Option<&'a EntityState> {
    while *cursor < states.len() && states[*cursor].number < num {
        *cursor += 1;
    }
    states.get(*cursor).filter(|e| e.number == num)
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
        None,
        observer,
        None,
        interest_state,
        budget,
        None,
        None,
        &mut scratch,
        Vec::new(),
        Vec::new(),
        Vec::new(),
    )
}
