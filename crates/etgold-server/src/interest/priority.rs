//! Per-client priority accumulator, temporal occluded-LOS cache, and single-observer selection.

mod cadence;
mod state;

use std::collections::BTreeMap;

use etgold_net::far_noise::{is_far_noise_entity, profile_accepts_far_noise};
use etgold_net::protocol::{ENTITY_RAW_FIELDS, ZERO_ENTITY_RAW_FIELDS, delta_entity_bit_len_raw};
use etgold_net::{EntityState, MAX_MSGLEN, MsgWriter, ProtocolProfile};
use etgold_physics::CollisionWorld;
use glam::Vec3;

pub use self::state::{ClientInterestState, InterestResult};
use super::grid::{ObserverChaseCamera, ObserverView, SpatialGrid, TrackedEntity};
use super::los::{
    PrecomputedObserverPeeks, PrecomputedTargetSamples, TickContext, is_enemy_visible_lazy,
    is_enemy_visible_precomputed, points_in_pvs, pvs_point_visible_with_row,
};
use super::mtu::{
    AssembledSnapshotEntities, DELTA_MEASURE_BUFFER_BYTES, DynamicMtuBudget,
    extrapolated_carry_state, measure_delta_entity_bits, measure_delta_entity_bits_with_to_raw,
    merge_carry_forward_entities_into, merge_carry_forward_entities_with_raw_into,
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
pub(crate) struct WorkerScratch {
    candidate_indices: Vec<usize>,
    relevant_marks: GenerationMarks,
    enemy_visible_marks: GenerationMarks,
    forced_marks: GenerationMarks,
    forced_exposed_indices: Vec<usize>,
    relevant_nums: Vec<i32>,
    eligible: Vec<(f32, usize, bool)>,
    all_visible_enemy_indices: Vec<usize>,
    updated_entities: Vec<EntityState>,
    updated_raws: Vec<[u32; ENTITY_RAW_FIELDS]>,
    updated_order: Vec<(i32, u32)>,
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
            updated_raws: Vec::new(),
            updated_order: Vec::new(),
            emitted_enemies: Vec::new(),
            deferred_enemies: Vec::new(),
            carry_bits: Vec::new(),
            delta_writer: MsgWriter::new(DELTA_MEASURE_BUFFER_BYTES),
            tx_msg_writer: None,
        }
    }

    pub(crate) fn snapshot_writer(&mut self) -> &mut MsgWriter {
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
        self.updated_raws.clear();
        self.updated_order.clear();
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

    // Pre-fetch the observer's cluster PVS bitset row(s) ONCE per observer when precomputed PVS
    // context is active, turning inner-loop PVS tests into O(1) bit checks + `areas_connected`.
    let precomputed_obs_pvs = match (tick_ctx, observer_idx) {
        (Some(ctx), Some(obs_i)) => {
            let obs_pvs = ctx.observer_pvs[obs_i];
            let eye_row = if ctx.world_pvs_mode.has_vis {
                world.cluster_pvs(obs_pvs.eye.cluster)
            } else {
                None
            };
            let chase_eye_row = if ctx.world_pvs_mode.has_vis {
                obs_pvs.chase_eye.and_then(|p| world.cluster_pvs(p.cluster))
            } else {
                None
            };
            let chase_pivot_row = if ctx.world_pvs_mode.has_vis {
                obs_pvs
                    .chase_pivot
                    .and_then(|p| world.cluster_pvs(p.cluster))
            } else {
                None
            };
            Some((
                ctx.world_pvs_mode,
                obs_pvs,
                eye_row,
                chase_eye_row,
                chase_pivot_row,
            ))
        }
        _ => None,
    };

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

            let visible = if let (
                Some(ctx),
                Some(obs_i),
                Some((pvs_mode, obs_pvs, eye_row, chase_eye_row, _)),
            ) = (tick_ctx, observer_idx, precomputed_obs_pvs)
            {
                let sym_probe = ctx
                    .entity_to_observer
                    .get(idx)
                    .copied()
                    .filter(|&v| v != u32::MAX)
                    .map(|other_i| (ctx.sym_cache, obs_i, other_i as usize, ctx.observer_peeks));
                let primary_vis = is_enemy_visible_lazy(
                    world,
                    pvs_mode,
                    &ctx.observer_peeks[obs_i],
                    obs_pvs.eye,
                    eye_row,
                    None,
                    entity,
                    &ctx.entity_base_geom[idx],
                    ctx.entity_pvs[idx],
                    &ctx.target_samples[idx],
                    sym_probe,
                );
                primary_vis
                    || ctx
                        .observer_chase_peeks
                        .get(obs_i)
                        .and_then(Option::as_ref)
                        .is_some_and(|chase_peeks| {
                            is_enemy_visible_lazy(
                                world,
                                pvs_mode,
                                chase_peeks,
                                obs_pvs.chase_eye.unwrap_or_default(),
                                chase_eye_row,
                                obs_pvs.chase_pivot,
                                entity,
                                &ctx.entity_base_geom[idx],
                                ctx.entity_pvs[idx],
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
            // Far noise cues are heard over hills and through walls: they skip the PVS test.
            let in_pvs = if is_far_noise_entity(&entity.state) {
                true
            } else if let (
                Some(ctx),
                Some((pvs_mode, obs_pvs, eye_row, chase_eye_row, chase_pivot_row)),
            ) = (tick_ctx, precomputed_obs_pvs)
            {
                let (ent_origin_pvs, ent_center_pvs) = ctx.entity_pvs[idx];
                pvs_point_visible_with_row(world, pvs_mode, obs_pvs.eye, eye_row, ent_origin_pvs)
                    || (ent_center_pvs != ent_origin_pvs
                        && pvs_point_visible_with_row(
                            world,
                            pvs_mode,
                            obs_pvs.eye,
                            eye_row,
                            ent_center_pvs,
                        ))
                    || obs_pvs.chase_eye.is_some_and(|ce| {
                        pvs_point_visible_with_row(
                            world,
                            pvs_mode,
                            ce,
                            chase_eye_row,
                            ent_origin_pvs,
                        ) || (ent_center_pvs != ent_origin_pvs
                            && pvs_point_visible_with_row(
                                world,
                                pvs_mode,
                                ce,
                                chase_eye_row,
                                ent_center_pvs,
                            ))
                    })
                    || obs_pvs.chase_pivot.is_some_and(|cp| {
                        pvs_point_visible_with_row(
                            world,
                            pvs_mode,
                            cp,
                            chase_pivot_row,
                            ent_origin_pvs,
                        ) || (ent_center_pvs != ent_origin_pvs
                            && pvs_point_visible_with_row(
                                world,
                                pvs_mode,
                                cp,
                                chase_pivot_row,
                                ent_center_pvs,
                            ))
                    })
            } else {
                let center = if entity.mins.is_finite() && entity.maxs.is_finite() {
                    origin + (entity.mins + entity.maxs) * 0.5
                } else {
                    origin
                };
                points_in_pvs(world, observer.eye_origin, origin)
                    || points_in_pvs(world, observer.eye_origin, center)
                    || chase_cam.is_some_and(|c| {
                        points_in_pvs(world, c.eye_origin, origin)
                            || points_in_pvs(world, c.eye_origin, center)
                            || c.pivot_origin.is_some_and(|p| {
                                points_in_pvs(world, p, origin) || points_in_pvs(world, p, center)
                            })
                    })
            };
            if !in_pvs {
                continue;
            }
        }

        if entity.is_vehicle {
            for &occ in entity.exposed_occupants() {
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
            for &occ in entity.exposed_occupants() {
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

#[inline]
fn lookup_baseline_raw<'a>(
    num: i32,
    flat_baselines_raw: Option<&'a [[u32; ENTITY_RAW_FIELDS]]>,
) -> Option<&'a [u32; ENTITY_RAW_FIELDS]> {
    let flat = flat_baselines_raw?;
    Some(
        usize::try_from(num)
            .ok()
            .and_then(|idx| flat.get(idx))
            .unwrap_or(&ZERO_ENTITY_RAW_FIELDS),
    )
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) fn evaluate_observer_with_dynamic_mtu_raw_into(
    world: &dyn CollisionWorld,
    grid: &SpatialGrid,
    entities: &[TrackedEntity],
    entity_raw_fields: Option<&[[u32; ENTITY_RAW_FIELDS]]>,
    observer: &ObserverView,
    observer_idx: Option<usize>,
    interest_state: &mut ClientInterestState,
    budget: &DynamicMtuBudget<'_>,
    old_raw: Option<&[[u32; ENTITY_RAW_FIELDS]]>,
    last_sent_override: Option<Option<(&[EntityState], &[[u32; ENTITY_RAW_FIELDS]])>>,
    flat_baselines: Option<&[EntityState]>,
    flat_baselines_raw: Option<&[[u32; ENTITY_RAW_FIELDS]]>,
    tick_ctx: Option<&TickContext<'_>>,
    scratch: &mut WorkerScratch,
    recycled_entities: Vec<EntityState>,
    recycled_entities_raw: Vec<[u32; ENTITY_RAW_FIELDS]>,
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
    let old_raw_valid = old_ents_opt
        .zip(old_raw)
        .and_then(|(ents, raws)| (raws.len() == ents.len()).then_some(raws));
    if let Some(ents) = old_ents_opt {
        debug_assert!(ents.windows(2).all(|w| w[0].number < w[1].number));
    }

    let mut pending_removals = 0usize;
    if let Some(old_ents) = old_ents_opt {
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
    }
    let removal_overhead_bits = pending_removals.saturating_mul(remove_bits_each);
    let total_budget_bits = budget.remaining_bytes.saturating_mul(8);
    let mut available_bits = total_budget_bits.saturating_sub(removal_overhead_bits);
    let mut used_delta_bits = 0usize;

    let default_baseline = EntityState::default();

    let track_sparse_cadence = budget.profile == ProtocolProfile::EtGoldNative;
    let produce_raw = entity_raw_fields.is_some();
    let use_external_last_sent = last_sent_override.is_some();

    let WorkerScratch {
        eligible,
        relevant_nums,
        all_visible_enemy_indices,
        updated_entities,
        updated_raws,
        updated_order,
        emitted_enemies,
        deferred_enemies,
        carry_bits,
        relevant_marks,
        delta_writer,
        ..
    } = scratch;
    updated_entities.clear();
    updated_raws.clear();
    updated_order.clear();
    emitted_enemies.clear();

    let (last_sent_slice, last_sent_raw_valid): (
        &[EntityState],
        Option<&[[u32; ENTITY_RAW_FIELDS]]>,
    ) = match last_sent_override {
        Some(Some((ents, raws))) => (ents, (raws.len() == ents.len()).then_some(raws)),
        Some(None) => (&[], None),
        None => (interest_state.last_sent_entities.as_slice(), None),
    };
    debug_assert!(
        last_sent_slice
            .windows(2)
            .all(|w| w[0].number < w[1].number)
    );

    // A throttled entity still costs bits until the client acknowledges its most
    // recently sent state (#184). Reserve those bits before spending the packet on
    // fresh updates (#272). A fresh update replaces its own carry, never both.
    let mut reserved_bits = 0usize;
    carry_bits.clear();
    if let Some(old) = old_ents_opt
        && !last_sent_slice.is_empty()
    {
        carry_bits.resize(entities.len(), 0);
        let mut old_cursor = 0usize;
        for (last_idx, last) in last_sent_slice.iter().enumerate() {
            let num = last.number;
            let Some(idx) = grid
                .entity_index(num)
                .filter(|&i| i < entities.len() && relevant_marks.is_marked(i))
            else {
                continue;
            };
            let ack_idx = advance_entity_index(old, &mut old_cursor, num);
            let ack = ack_idx.map(|i| &old[i]);
            if ack == Some(last) {
                continue;
            }
            let bits = if let Some(last_raws) = last_sent_raw_valid {
                let to_raw = &last_raws[last_idx];
                if let Some(ai) = ack_idx {
                    if let Some(oraws) = old_raw_valid {
                        delta_entity_bit_len_raw(&oraws[ai], to_raw, num, false, budget.profile)
                    } else {
                        measure_delta_entity_bits_with_to_raw(
                            &old[ai],
                            last,
                            to_raw,
                            &default_baseline,
                            false,
                            budget.profile,
                        )
                    }
                } else if let Some(base_raw) = lookup_baseline_raw(num, flat_baselines_raw) {
                    delta_entity_bit_len_raw(base_raw, to_raw, num, true, budget.profile)
                } else {
                    let base =
                        lookup_baseline(num, flat_baselines, budget.baselines, &default_baseline);
                    measure_delta_entity_bits_with_to_raw(
                        base,
                        last,
                        to_raw,
                        &default_baseline,
                        true,
                        budget.profile,
                    )
                }
            } else {
                let from = ack.unwrap_or_else(|| {
                    lookup_baseline(num, flat_baselines, budget.baselines, &default_baseline)
                });
                measure_delta_entity_bits(delta_writer, from, last, ack.is_none(), budget.profile)
            };
            if let Some(bits) = bits {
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

        let old_idx = old_ents_opt.and_then(|ents| find_entity_index(ents, num));

        let delta_bits = if let Some(raws) = entity_raw_fields {
            let to_raw = &raws[idx];
            if let Some(oi) = old_idx {
                if let Some(oraws) = old_raw_valid {
                    delta_entity_bit_len_raw(&oraws[oi], to_raw, num, false, budget.profile)
                } else {
                    measure_delta_entity_bits_with_to_raw(
                        &old_ents_opt.unwrap()[oi],
                        &entity.state,
                        to_raw,
                        &default_baseline,
                        false,
                        budget.profile,
                    )
                }
            } else if let Some(base_raw) = lookup_baseline_raw(num, flat_baselines_raw) {
                delta_entity_bit_len_raw(base_raw, to_raw, num, true, budget.profile)
            } else {
                let base =
                    lookup_baseline(num, flat_baselines, budget.baselines, &default_baseline);
                measure_delta_entity_bits_with_to_raw(
                    base,
                    &entity.state,
                    to_raw,
                    &default_baseline,
                    true,
                    budget.profile,
                )
            }
        } else {
            let (from_state, force) = if let Some(oi) = old_idx {
                (&old_ents_opt.unwrap()[oi], false)
            } else {
                let base =
                    lookup_baseline(num, flat_baselines, budget.baselines, &default_baseline);
                (base, true)
            };
            measure_delta_entity_bits(
                delta_writer,
                from_state,
                &entity.state,
                force,
                budget.profile,
            )
        };

        let Some(delta_bits) = delta_bits else {
            continue;
        };

        let other_carries = reserved_bits.saturating_sub(carry_bits.get(idx).copied().unwrap_or(0));
        if delta_bits > available_bits.saturating_sub(other_carries) {
            continue;
        }
        reserved_bits = other_carries;
        available_bits -= delta_bits;
        used_delta_bits += delta_bits;
        let slot = updated_entities.len() as u32;
        updated_entities.push(entity.state);
        if produce_raw {
            updated_raws.push(entity_raw_fields.unwrap()[idx]);
            updated_order.push((num, slot));
        }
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

    if produce_raw {
        updated_order.sort_unstable_by_key(|&(n, _)| n);
    } else {
        updated_entities.sort_by_key(|e| e.number);
    }

    // Relevant entities not refreshed this tick are carried forward from the latest snapshot
    // assembled for this client, not from its acknowledged delta base `old_snap`.
    if let (Some(old), Some(old_ents)) = (budget.old_snap, old_ents_opt) {
        available_bits = available_bits.saturating_sub(reserved_bits);
        let fresh_count = updated_entities.len();
        let owned_last_sent = if use_external_last_sent {
            Vec::new()
        } else {
            std::mem::take(&mut interest_state.last_sent_entities)
        };
        let last_sent: &[EntityState] = match last_sent_override {
            Some(Some((ents, _))) => ents,
            Some(None) => &[],
            None => owned_last_sent.as_slice(),
        };
        let mut fresh_cursor = 0usize;
        let mut old_cursor = 0usize;
        let mut last_cursor = 0usize;
        for &num in relevant_nums.iter() {
            if updated_entities.len() >= budget.max_entities {
                break;
            }
            if produce_raw {
                while fresh_cursor < fresh_count && updated_order[fresh_cursor].0 < num {
                    fresh_cursor += 1;
                }
                if fresh_cursor < fresh_count && updated_order[fresh_cursor].0 == num {
                    continue;
                }
            } else {
                while fresh_cursor < fresh_count && updated_entities[fresh_cursor].number < num {
                    fresh_cursor += 1;
                }
                if fresh_cursor < fresh_count && updated_entities[fresh_cursor].number == num {
                    continue;
                }
            }
            let old_idx = advance_entity_index(old_ents, &mut old_cursor, num);
            let old_state = old_idx.map(|i| &old_ents[i]);
            let last_idx = advance_entity_index(last_sent, &mut last_cursor, num);
            let last_state = last_idx.map(|i| &last_sent[i]);
            let Some(base) = last_state.or(old_state) else {
                continue;
            };
            let Some(idx) = grid.entity_index(num) else {
                continue;
            };
            if old_state != Some(base) {
                if let Some(&bits) = carry_bits.get(idx).filter(|&&bits| bits > 0) {
                    used_delta_bits += bits;
                    let slot = updated_entities.len() as u32;
                    updated_entities.push(*base);
                    if produce_raw {
                        let raw = last_idx
                            .and_then(|li| last_sent_raw_valid.map(|r| r[li]))
                            .unwrap_or_else(|| base.raw_fields());
                        updated_raws.push(raw);
                        updated_order.push((num, slot));
                    }
                }
                continue;
            }
            if !entities
                .get(idx)
                .is_some_and(|e| e.state.number == num && e.is_player)
            {
                continue;
            }
            let Some(carry) = extrapolated_carry_state(base, old.server_time) else {
                continue;
            };
            let carry_raw = produce_raw.then(|| carry.raw_fields());
            let delta_bits = if let (Some(oi), Some(oraws), Some(cr)) =
                (old_idx, old_raw_valid, carry_raw.as_ref())
            {
                delta_entity_bit_len_raw(&oraws[oi], cr, num, false, budget.profile)
            } else {
                measure_delta_entity_bits(delta_writer, base, &carry, false, budget.profile)
            };
            let Some(delta_bits) = delta_bits else {
                continue;
            };
            if delta_bits > available_bits {
                continue;
            }
            available_bits -= delta_bits;
            used_delta_bits += delta_bits;
            let slot = updated_entities.len() as u32;
            updated_entities.push(carry);
            if let Some(cr) = carry_raw {
                updated_raws.push(cr);
                updated_order.push((num, slot));
            }
        }
        if !use_external_last_sent {
            interest_state.last_sent_entities = owned_last_sent;
        }
        if updated_entities.len() > fresh_count {
            if produce_raw {
                updated_order.sort_unstable_by_key(|&(n, _)| n);
            } else {
                updated_entities.sort_by_key(|e| e.number);
            }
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
    let mut assembled = if produce_raw {
        merge_carry_forward_entities_with_raw_into(
            updated_order,
            updated_entities,
            updated_raws,
            relevant_nums,
            emitted_enemies,
            deferred_enemies,
            budget.old_snap,
            old_raw_valid,
            budget.max_entities,
            wire_bytes_used,
            recycled_entities,
            recycled_entities_raw,
            recycled_visible_enemies,
        )
    } else {
        merge_carry_forward_entities_into(
            updated_entities,
            relevant_nums,
            emitted_enemies,
            deferred_enemies,
            budget.old_snap,
            budget.max_entities,
            wire_bytes_used,
            recycled_entities,
            recycled_visible_enemies,
        )
    };
    recycled_relevant_nums.clear();
    recycled_relevant_nums.extend_from_slice(relevant_nums);
    assembled.relevant_entity_nums = recycled_relevant_nums;
    interest_state.set_visible_enemies(&assembled.visible_enemies);
    if track_sparse_cadence {
        interest_state.retain_cadence_tracks_by_entities(&assembled.entities);
    } else {
        interest_state.cadence_tracks.clear();
    }
    if !use_external_last_sent {
        interest_state.last_sent_entities.clear();
        interest_state
            .last_sent_entities
            .extend_from_slice(&assembled.entities);
    }
    assembled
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
    recycled_relevant_nums: Vec<i32>,
) -> AssembledSnapshotEntities {
    evaluate_observer_with_dynamic_mtu_raw_into(
        world,
        grid,
        entities,
        entity_raw_fields,
        observer,
        observer_idx,
        interest_state,
        budget,
        None,
        None,
        flat_baselines,
        None,
        tick_ctx,
        scratch,
        recycled_entities,
        Vec::new(),
        recycled_visible_enemies,
        recycled_relevant_nums,
    )
}

/// Advance monotonic `cursor` through `states` (sorted ascending by `number`) to find `num`.
#[inline]
fn advance_entity_index(states: &[EntityState], cursor: &mut usize, num: i32) -> Option<usize> {
    while *cursor < states.len() && states[*cursor].number < num {
        *cursor += 1;
    }
    (*cursor < states.len() && states[*cursor].number == num).then_some(*cursor)
}

/// Binary-search `num` in `states` (sorted ascending by `number`).
#[inline]
fn find_entity_index(states: &[EntityState], num: i32) -> Option<usize> {
    states.binary_search_by_key(&num, |e| e.number).ok()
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
