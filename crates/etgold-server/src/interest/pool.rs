//! Persistent work-stealing thread pool and parallel batch interest evaluation engine.

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};

use etgold_net::protocol::ENTITY_RAW_FIELDS;
use etgold_net::{EntityState, MsgWriter};
use etgold_physics::CollisionWorld;

use super::grid::{DEFAULT_CELL_SIZE, EntityTeam, ObserverView, SpatialGrid, TrackedEntity};
use super::los::{
    ObserverPvs, PointPvs, PrecomputedObserverPeeks, PrecomputedTargetSamples, SymmetricRayCache,
    TargetBaseGeom, TickContext, WorldPvsMode,
};
use super::mtu::{AssembledSnapshotEntities, DynamicMtuBudget};
use super::priority::{
    ClientInterestState, InterestResult, WorkerScratch, evaluate_observer_with_context,
    evaluate_observer_with_dynamic_mtu_inner,
};

/// Observer count threshold below which batch evaluation stays single-threaded.
const PARALLEL_OBSERVER_THRESHOLD: usize = 8;

/// Combined entity + observer threshold below which LOS sample precompute stays single-threaded.
const PARALLEL_PRECOMPUTE_THRESHOLD: usize = 16;

/// Number of observers claimed per atomic work-stealing batch on the persistent worker pool.
const WORK_STEAL_BATCH_SIZE: usize = 4;

/// Number of precompute items claimed per atomic work-stealing batch.
const PRECOMPUTE_STEAL_BATCH_SIZE: usize = 8;

/// Maximum worker threads provisioned for the process-global fallback pool.
const MAX_GLOBAL_POOL_THREADS: usize = 32;

/// Type-erased job invocation executed by persistent workers while the caller is blocked inside
/// [`InterestWorkerPool::dispatch`].
#[derive(Clone, Copy)]
struct ActiveJob {
    ctx_ptr: *const (),
    run_fn: unsafe fn(*const (), &mut WorkerScratch),
}

// SAFETY: `ActiveJob` is only dispatched while the caller thread is blocked on `done_cv` waiting
// for `pending_workers == 0`, and every concrete job context contains only `Sync` references plus
// disjoint per-index mutable slots partitioned atomically by `AtomicUsize::fetch_add`.
unsafe impl Send for ActiveJob {}
// SAFETY: Same invariants as `Send` above; `run_fn` is a pure function pointer and `ctx_ptr` is
// shared read-only across workers for the duration of the dispatch barrier.
unsafe impl Sync for ActiveJob {}

struct PoolControl {
    epoch: u64,
    current_job: Option<ActiveJob>,
    pending_workers: usize,
    live_workers: usize,
    shutdown: bool,
}

struct PoolShared {
    state: Mutex<PoolControl>,
    job_cv: Condvar,
    done_cv: Condvar,
}

/// RAII fence ensuring [`InterestWorkerPool::dispatch`] NEVER returns (even on panic unwind)
/// while any background worker still holds a pointer into the caller's stack frame.
struct JobFenceGuard<'a> {
    shared: &'a PoolShared,
}

impl Drop for JobFenceGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self
            .shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while guard.pending_workers > 0 {
            guard = self
                .shared
                .done_cv
                .wait(guard)
                .unwrap_or_else(PoisonError::into_inner);
        }
        guard.current_job = None;
    }
}

/// Reusable persistent worker thread pool with dynamic small-batch work stealing and clean
/// [`Drop`] shutdown.
///
/// Keeping OS threads alive across server ticks avoids per-tick thread spawn overhead and keeps
/// physics thread-local check-count arrays and per-worker [`WorkerScratch`] buffers hot.
pub struct InterestWorkerPool {
    workers: Vec<Option<JoinHandle<()>>>,
    shared: Arc<PoolShared>,
    caller_scratch: WorkerScratch,
}

impl fmt::Debug for InterestWorkerPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InterestWorkerPool")
            .field("background_workers", &self.workers.len())
            .finish()
    }
}

impl InterestWorkerPool {
    /// Spawn a persistent worker pool targeting `max_threads` total participating threads
    /// (including the calling thread).
    ///
    /// Passing `0` or `1` creates zero background threads (pure single-threaded execution on the
    /// calling thread).
    #[must_use]
    pub fn new(max_threads: usize) -> Self {
        let bg_count = max_threads.saturating_sub(1);
        let shared = Arc::new(PoolShared {
            state: Mutex::new(PoolControl {
                epoch: 0,
                current_job: None,
                pending_workers: 0,
                live_workers: 0,
                shutdown: false,
            }),
            job_cv: Condvar::new(),
            done_cv: Condvar::new(),
        });

        let mut workers = Vec::with_capacity(bg_count);
        for worker_id in 0..bg_count {
            let shared_clone = Arc::clone(&shared);
            let spawn_res = thread::Builder::new()
                .name(format!("etgold-interest-{worker_id}"))
                .spawn(move || worker_thread_main(shared_clone));
            match spawn_res {
                Ok(handle) => {
                    let mut guard = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                    guard.live_workers += 1;
                    drop(guard);
                    workers.push(Some(handle));
                }
                Err(err) => {
                    tracing::warn!(
                        worker_id,
                        %err,
                        "failed to spawn persistent interest worker; continuing with fewer workers"
                    );
                }
            }
        }

        Self {
            workers,
            shared,
            caller_scratch: WorkerScratch::new(),
        }
    }

    /// Total concurrency capacity (background worker threads + calling thread).
    #[must_use]
    pub fn max_threads(&self) -> usize {
        self.workers.len() + 1
    }

    /// Number of persistent background OS worker threads currently owned by this pool.
    #[must_use]
    pub fn background_worker_count(&self) -> usize {
        self.workers.len()
    }

    /// Dispatch a job across all persistent background workers AND the calling thread, blocking
    /// until every worker has completed the epoch.
    ///
    /// # Safety
    ///
    /// `ctx_ptr` must remain valid for shared read access (and disjoint per-index mutable access
    /// as coordinated by `run_fn`) until `dispatch` returns.
    unsafe fn dispatch(
        &mut self,
        ctx_ptr: *const (),
        run_fn: unsafe fn(*const (), &mut WorkerScratch),
    ) {
        let active_job = ActiveJob { ctx_ptr, run_fn };
        {
            let mut guard = self
                .shared
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let live = guard.live_workers;
            if live > 0 {
                guard.current_job = Some(active_job);
                guard.pending_workers = live;
                guard.epoch = guard.epoch.wrapping_add(1);
                self.shared.job_cv.notify_all();
            }
        }

        // Fence guarantees all background workers finish and `current_job` is cleared before we
        // return, even if the caller's work-stealing loop panics.
        let _fence = JobFenceGuard {
            shared: &self.shared,
        };

        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: Caller guarantees `ctx_ptr` is valid for the duration of `dispatch`, and
            // `_fence` synchronizes completion of all background workers before returning.
            unsafe {
                run_fn(ctx_ptr, &mut self.caller_scratch);
            }
        }));
    }
}

impl Drop for InterestWorkerPool {
    fn drop(&mut self) {
        {
            let mut guard = self
                .shared
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.shutdown = true;
            guard.current_job = None;
            self.shared.job_cv.notify_all();
        }
        for slot in &mut self.workers {
            if let Some(handle) = slot.take() {
                let _ = handle.join();
            }
        }
    }
}

fn worker_thread_main(shared: Arc<PoolShared>) {
    let mut scratch = WorkerScratch::new();
    let mut seen_epoch = 0u64;

    loop {
        let (job, job_epoch) = {
            let mut guard = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            while !guard.shutdown && guard.epoch == seen_epoch {
                guard = shared
                    .job_cv
                    .wait(guard)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            if guard.shutdown {
                guard.live_workers = guard.live_workers.saturating_sub(1);
                shared.done_cv.notify_all();
                return;
            }
            (guard.current_job, guard.epoch)
        };

        seen_epoch = job_epoch;
        if let Some(active) = job {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: `active` remains valid until we decrement `pending_workers` below.
                unsafe {
                    (active.run_fn)(active.ctx_ptr, &mut scratch);
                }
            }));
        }

        {
            let mut guard = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            guard.pending_workers = guard.pending_workers.saturating_sub(1);
            if guard.pending_workers == 0 {
                shared.done_cv.notify_all();
            }
        }
    }
}

struct BatchEvalJob<'a> {
    next_observer: AtomicUsize,
    count: usize,
    world: &'a dyn CollisionWorld,
    grid: &'a SpatialGrid,
    entities: &'a [TrackedEntity],
    observers: &'a [ObserverView],
    tick_ctx: &'a TickContext<'a>,
    states_ptr: *mut ClientInterestState,
    results_ptr: *mut InterestResult,
}

unsafe fn run_batch_eval_job(ctx_ptr: *const (), scratch: &mut WorkerScratch) {
    // SAFETY: `ctx_ptr` points to a live `BatchEvalJob` on the dispatching thread's stack for
    // the entire duration of `InterestWorkerPool::dispatch`.
    let job = unsafe { &*ctx_ptr.cast::<BatchEvalJob<'_>>() };

    loop {
        let start = job
            .next_observer
            .fetch_add(WORK_STEAL_BATCH_SIZE, Ordering::Relaxed);
        if start >= job.count {
            break;
        }
        let end = (start + WORK_STEAL_BATCH_SIZE).min(job.count);
        for idx in start..end {
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: `fetch_add` partitions `0..job.count` into strictly disjoint ranges so
                // index `idx` is uniquely accessed by this thread while `dispatch` owns the
                // exclusive `&mut [ClientInterestState]` and `&mut [InterestResult]` slices.
                let (state, result_slot) = unsafe {
                    (
                        &mut *job.states_ptr.add(idx),
                        &mut *job.results_ptr.add(idx),
                    )
                };
                *result_slot = evaluate_observer_with_context(
                    job.world,
                    job.grid,
                    job.entities,
                    &job.observers[idx],
                    Some(idx),
                    state,
                    Some(job.tick_ctx),
                    scratch,
                );
            }))
            .is_err();

            if panicked {
                tracing::error!(
                    observer_idx = idx,
                    client_num = job.observers[idx].client_num,
                    "interest worker panicked during parallel eval; preserving index alignment"
                );
                // SAFETY: `idx` is uniquely owned by this thread; reset slot to empty default.
                unsafe {
                    *job.results_ptr.add(idx) = InterestResult::default();
                    (*job.states_ptr.add(idx)).visible_enemies.clear();
                }
            }
        }
    }
}

#[inline]
const fn team_bit(team: EntityTeam) -> u8 {
    match team {
        EntityTeam::Axis => 0b01,
        EntityTeam::Allies => 0b10,
        EntityTeam::Neutral => 0,
    }
}

#[inline]
const fn has_opposing_team(team: EntityTeam, other_mask: u8) -> bool {
    match team {
        EntityTeam::Axis => (other_mask & 0b10) != 0,
        EntityTeam::Allies => (other_mask & 0b01) != 0,
        EntityTeam::Neutral => false,
    }
}

#[inline]
fn precompute_entity_pvs(
    world: &dyn CollisionWorld,
    geom: &TargetBaseGeom,
) -> (PointPvs, PointPvs) {
    if !geom.valid {
        return (PointPvs::default(), PointPvs::default());
    }
    let origin_pvs = PointPvs::compute(world, geom.origin);
    let center_pvs = if geom.center.distance_squared(geom.origin) <= 1e-4 {
        origin_pvs
    } else {
        PointPvs::compute(world, geom.center)
    };
    (origin_pvs, center_pvs)
}

#[inline]
fn precompute_observer_pvs(world: &dyn CollisionWorld, obs: &ObserverView) -> ObserverPvs {
    let eye = PointPvs::compute(world, obs.eye_origin);
    let (chase_eye, chase_pivot) = match obs.chase_camera {
        Some(c) if c.eye_origin.is_finite() => (
            Some(PointPvs::compute(world, c.eye_origin)),
            c.pivot_origin
                .filter(|p| p.is_finite())
                .map(|p| PointPvs::compute(world, p)),
        ),
        _ => (None, None),
    };
    ObserverPvs {
        eye,
        chase_eye,
        chase_pivot,
    }
}

struct BatchPrecomputeJob<'a> {
    next_item: AtomicUsize,
    entity_count: usize,
    total_items: usize,
    compute_raw_fields: bool,
    entity_combat_team_mask: u8,
    world: &'a dyn CollisionWorld,
    entities: &'a [TrackedEntity],
    observers: &'a [ObserverView],
    entity_pvs_ptr: *mut (PointPvs, PointPvs),
    entity_base_geom_ptr: *mut TargetBaseGeom,
    entity_raw_fields_ptr: *mut [u32; ENTITY_RAW_FIELDS],
    observer_pvs_ptr: *mut ObserverPvs,
    observer_peeks_ptr: *mut PrecomputedObserverPeeks,
    observer_chase_peeks_ptr: *mut Option<PrecomputedObserverPeeks>,
}

unsafe fn run_batch_precompute_job(ctx_ptr: *const (), _scratch: &mut WorkerScratch) {
    // SAFETY: `ctx_ptr` points to a live `BatchPrecomputeJob` on the dispatching thread's stack
    // for the entire duration of `InterestWorkerPool::dispatch`.
    let job = unsafe { &*ctx_ptr.cast::<BatchPrecomputeJob<'_>>() };

    loop {
        let start = job
            .next_item
            .fetch_add(PRECOMPUTE_STEAL_BATCH_SIZE, Ordering::Relaxed);
        if start >= job.total_items {
            break;
        }
        let end = (start + PRECOMPUTE_STEAL_BATCH_SIZE).min(job.total_items);
        for item in start..end {
            if item < job.entity_count {
                let entity = &job.entities[item];
                let geom = TargetBaseGeom::compute(entity);
                let pvs = precompute_entity_pvs(job.world, &geom);
                // SAFETY: `fetch_add` partitions `0..job.total_items` into strictly disjoint
                // ranges and `item < job.entity_count`.
                unsafe {
                    *job.entity_base_geom_ptr.add(item) = geom;
                    *job.entity_pvs_ptr.add(item) = pvs;
                    if job.compute_raw_fields {
                        *job.entity_raw_fields_ptr.add(item) = entity.state.raw_fields();
                    }
                }
            } else {
                let obs_idx = item - job.entity_count;
                let obs = &job.observers[obs_idx];
                let obs_pvs = precompute_observer_pvs(job.world, obs);
                let need_peeks = has_opposing_team(obs.team, job.entity_combat_team_mask);
                let (peeks, chase) = if need_peeks {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        (
                            PrecomputedObserverPeeks::compute(job.world, obs),
                            PrecomputedObserverPeeks::compute_chase(job.world, obs),
                        )
                    }))
                    .unwrap_or((PrecomputedObserverPeeks::default(), None))
                } else {
                    (PrecomputedObserverPeeks::compute_eye_only(obs), None)
                };
                // SAFETY: `fetch_add` partitions `0..job.total_items` into strictly disjoint
                // ranges and `obs_idx < observers.len()`.
                unsafe {
                    *job.observer_pvs_ptr.add(obs_idx) = obs_pvs;
                    *job.observer_peeks_ptr.add(obs_idx) = peeks;
                    *job.observer_chase_peeks_ptr.add(obs_idx) = chase;
                }
            }
        }
    }
}

struct ParFusedEvalJob<'a, F> {
    next_idx: AtomicUsize,
    count: usize,
    grid: &'a SpatialGrid,
    tick_ctx: &'a TickContext<'a>,
    entity_raw_fields: &'a [[u32; ENTITY_RAW_FIELDS]],
    f: &'a F,
}

unsafe fn run_par_fused_eval_job<F>(ctx_ptr: *const (), scratch: &mut WorkerScratch)
where
    F: Fn(
            usize,
            &SpatialGrid,
            &TickContext<'_>,
            &[[u32; ENTITY_RAW_FIELDS]],
            &mut WorkerScratch,
        ) + Sync,
{
    // SAFETY: `ctx_ptr` points to a live `ParFusedEvalJob<F>` on the dispatching thread's stack
    // for the entire duration of `InterestWorkerPool::dispatch`.
    let job = unsafe { &*ctx_ptr.cast::<ParFusedEvalJob<'_, F>>() };

    loop {
        let start = job
            .next_idx
            .fetch_add(WORK_STEAL_BATCH_SIZE, Ordering::Relaxed);
        if start >= job.count {
            break;
        }
        let end = (start + WORK_STEAL_BATCH_SIZE).min(job.count);
        for idx in start..end {
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (job.f)(idx, job.grid, job.tick_ctx, job.entity_raw_fields, scratch);
            }))
            .is_err();
            if panicked {
                tracing::error!(
                    item_idx = idx,
                    "worker panicked during fused interest + snapshot encode dispatch"
                );
            }
        }
    }
}

struct ParForEachWriterJob<'a, F> {
    next_idx: AtomicUsize,
    count: usize,
    f: &'a F,
}

unsafe fn run_par_for_each_writer_job<F>(ctx_ptr: *const (), scratch: &mut WorkerScratch)
where
    F: Fn(usize, &mut MsgWriter) + Sync,
{
    // SAFETY: `ctx_ptr` points to a live `ParForEachWriterJob<F>` on the dispatching thread's
    // stack for the entire duration of `InterestWorkerPool::dispatch`.
    let job = unsafe { &*ctx_ptr.cast::<ParForEachWriterJob<'_, F>>() };
    let writer = scratch.snapshot_writer();

    loop {
        let start = job
            .next_idx
            .fetch_add(WORK_STEAL_BATCH_SIZE, Ordering::Relaxed);
        if start >= job.count {
            break;
        }
        let end = (start + WORK_STEAL_BATCH_SIZE).min(job.count);
        for idx in start..end {
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (job.f)(idx, writer);
            }))
            .is_err();
            if panicked {
                tracing::error!(
                    item_idx = idx,
                    "worker panicked during parallel writer dispatch"
                );
            }
        }
    }
}

struct BatchMtuEvalJob<'a> {
    next_observer: AtomicUsize,
    count: usize,
    world: &'a dyn CollisionWorld,
    grid: &'a SpatialGrid,
    entities: &'a [TrackedEntity],
    entity_raw_fields: &'a [[u32; ENTITY_RAW_FIELDS]],
    observers: &'a [ObserverView],
    budgets: &'a [DynamicMtuBudget<'a>],
    flat_baselines: Option<&'a [EntityState]>,
    tick_ctx: &'a TickContext<'a>,
    states_ptr: *mut ClientInterestState,
    results_ptr: *mut AssembledSnapshotEntities,
}

unsafe fn run_batch_mtu_eval_job(ctx_ptr: *const (), scratch: &mut WorkerScratch) {
    // SAFETY: `ctx_ptr` points to a live `BatchMtuEvalJob` on the dispatching thread's stack for
    // the entire duration of `InterestWorkerPool::dispatch`.
    let job = unsafe { &*ctx_ptr.cast::<BatchMtuEvalJob<'_>>() };

    loop {
        let start = job
            .next_observer
            .fetch_add(WORK_STEAL_BATCH_SIZE, Ordering::Relaxed);
        if start >= job.count {
            break;
        }
        let end = (start + WORK_STEAL_BATCH_SIZE).min(job.count);
        for idx in start..end {
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // SAFETY: `fetch_add` partitions `0..job.count` into strictly disjoint ranges so
                // index `idx` is uniquely accessed by this thread.
                let (state, result_slot) = unsafe {
                    (
                        &mut *job.states_ptr.add(idx),
                        &mut *job.results_ptr.add(idx),
                    )
                };
                let recycled_entities = std::mem::take(&mut result_slot.entities);
                let recycled_enemies = std::mem::take(&mut result_slot.visible_enemies);
                let recycled_relevant = std::mem::take(&mut result_slot.relevant_entity_nums);
                *result_slot = evaluate_observer_with_dynamic_mtu_inner(
                    job.world,
                    job.grid,
                    job.entities,
                    Some(job.entity_raw_fields),
                    &job.observers[idx],
                    Some(idx),
                    state,
                    &job.budgets[idx],
                    job.flat_baselines,
                    Some(job.tick_ctx),
                    scratch,
                    recycled_entities,
                    recycled_enemies,
                    recycled_relevant,
                );
            }))
            .is_err();

            if panicked {
                tracing::error!(
                    observer_idx = idx,
                    client_num = job.observers[idx].client_num,
                    "interest worker panicked during dynamic MTU eval; preserving index alignment"
                );
                // SAFETY: `idx` is uniquely owned by this thread; reset slot to empty default.
                unsafe {
                    *job.results_ptr.add(idx) = AssembledSnapshotEntities::default();
                    (*job.states_ptr.add(idx)).visible_enemies.clear();
                }
            }
        }
    }
}

#[derive(Debug, Default)]
struct TickPrecomputeBuffers {
    world_pvs_mode: WorldPvsMode,
    entity_pvs: Vec<(PointPvs, PointPvs)>,
    entity_base_geom: Vec<TargetBaseGeom>,
    target_samples: Vec<OnceLock<PrecomputedTargetSamples>>,
    entity_raw_fields: Vec<[u32; ENTITY_RAW_FIELDS]>,
    observer_pvs: Vec<ObserverPvs>,
    observer_peeks: Vec<PrecomputedObserverPeeks>,
    observer_chase_peeks: Vec<Option<PrecomputedObserverPeeks>>,
    entity_to_observer: Vec<u32>,
    sym_cache: SymmetricRayCache,
}

impl TickPrecomputeBuffers {
    fn prepare(
        &mut self,
        pool: &mut InterestWorkerPool,
        world: &dyn CollisionWorld,
        grid: &SpatialGrid,
        entities: &[TrackedEntity],
        observers: &[ObserverView],
        compute_raw_fields: bool,
    ) {
        self.world_pvs_mode = WorldPvsMode::detect(world);
        self.entity_pvs
            .resize(entities.len(), (PointPvs::default(), PointPvs::default()));
        self.entity_base_geom
            .resize(entities.len(), TargetBaseGeom::default());
        for slot in &mut self.target_samples {
            let _ = slot.take();
        }
        if self.target_samples.len() < entities.len() {
            self.target_samples
                .resize_with(entities.len(), OnceLock::new);
        }
        if compute_raw_fields {
            self.entity_raw_fields
                .resize(entities.len(), [0u32; ENTITY_RAW_FIELDS]);
        }
        self.observer_pvs
            .resize(observers.len(), ObserverPvs::default());
        self.observer_peeks
            .resize(observers.len(), PrecomputedObserverPeeks::default());
        self.observer_chase_peeks.resize(observers.len(), None);

        let mut observer_team_mask = 0u8;
        for obs in observers {
            observer_team_mask |= team_bit(obs.team);
        }
        let mut entity_combat_team_mask = 0u8;
        if observer_team_mask != 0 {
            for ent in entities {
                if ent.is_player || ent.is_vehicle {
                    entity_combat_team_mask |= team_bit(ent.team);
                    if entity_combat_team_mask == 0b11 {
                        break;
                    }
                }
            }
        }

        let total_items = entities.len() + observers.len();
        if total_items > PARALLEL_PRECOMPUTE_THRESHOLD && pool.background_worker_count() > 0 {
            let job = BatchPrecomputeJob {
                next_item: AtomicUsize::new(0),
                entity_count: entities.len(),
                total_items,
                compute_raw_fields,
                entity_combat_team_mask,
                world,
                entities,
                observers,
                entity_pvs_ptr: self.entity_pvs.as_mut_ptr(),
                entity_base_geom_ptr: self.entity_base_geom.as_mut_ptr(),
                entity_raw_fields_ptr: self.entity_raw_fields.as_mut_ptr(),
                observer_pvs_ptr: self.observer_pvs.as_mut_ptr(),
                observer_peeks_ptr: self.observer_peeks.as_mut_ptr(),
                observer_chase_peeks_ptr: self.observer_chase_peeks.as_mut_ptr(),
            };
            // SAFETY: `job` lives on our stack until `dispatch` completes at the epoch barrier;
            // each output slice has length matching `entities.len()` / `observers.len()` and is
            // written at strictly disjoint indices.
            unsafe {
                pool.dispatch((&raw const job).cast::<()>(), run_batch_precompute_job);
            }
        } else {
            for (idx, entity) in entities.iter().enumerate() {
                let geom = TargetBaseGeom::compute(entity);
                self.entity_pvs[idx] = precompute_entity_pvs(world, &geom);
                self.entity_base_geom[idx] = geom;
                if compute_raw_fields {
                    entity
                        .state
                        .raw_fields_into(&mut self.entity_raw_fields[idx]);
                }
            }
            for (obs_idx, obs) in observers.iter().enumerate() {
                self.observer_pvs[obs_idx] = precompute_observer_pvs(world, obs);
                if has_opposing_team(obs.team, entity_combat_team_mask) {
                    self.observer_peeks[obs_idx] = PrecomputedObserverPeeks::compute(world, obs);
                    self.observer_chase_peeks[obs_idx] =
                        PrecomputedObserverPeeks::compute_chase(world, obs);
                } else {
                    self.observer_peeks[obs_idx] = PrecomputedObserverPeeks::compute_eye_only(obs);
                    self.observer_chase_peeks[obs_idx] = None;
                }
            }
        }

        self.entity_to_observer.clear();
        self.entity_to_observer.resize(entities.len(), u32::MAX);
        for (obs_idx, obs) in observers.iter().enumerate() {
            if let Some(ent_idx) = grid.entity_index(obs.client_num)
                && let Some(entity) = entities.get(ent_idx)
                && entity.state.number == obs.client_num
                && entity.is_player
                && obs.chase_camera.is_none()
                && obs.eye_origin.is_finite()
                && entity.world_origin().distance_squared(obs.eye_origin) <= 96.0 * 96.0
            {
                self.entity_to_observer[ent_idx] = obs_idx as u32;
            }
        }

        self.sym_cache.reset(observers.len());
    }

    fn as_context(&self) -> TickContext<'_> {
        TickContext {
            world_pvs_mode: self.world_pvs_mode,
            entity_pvs: &self.entity_pvs,
            entity_base_geom: &self.entity_base_geom,
            target_samples: &self.target_samples,
            observer_pvs: &self.observer_pvs,
            observer_peeks: &self.observer_peeks,
            observer_chase_peeks: &self.observer_chase_peeks,
            entity_to_observer: &self.entity_to_observer,
            sym_cache: &self.sym_cache,
        }
    }
}

/// Stateful, zero-allocation-per-tick server interest management engine combining a reusable CSR
/// [`SpatialGrid`], persistent [`InterestWorkerPool`], `O(N)` precomputed LOS target/peek buffers,
/// and lock-free symmetric eye-to-eye ray caching.
#[derive(Debug)]
pub struct InterestEngine {
    grid: SpatialGrid,
    pool: InterestWorkerPool,
    precompute: TickPrecomputeBuffers,
}

impl InterestEngine {
    /// Construct an [`InterestEngine`] with spatial cell size `cell_size` and persistent worker
    /// concurrency `max_threads`.
    #[must_use]
    pub fn new(cell_size: f32, max_threads: usize) -> Self {
        Self {
            grid: SpatialGrid::new(cell_size),
            pool: InterestWorkerPool::new(max_threads),
            precompute: TickPrecomputeBuffers::default(),
        }
    }

    /// Borrow the engine's internal [`SpatialGrid`].
    #[must_use]
    pub const fn grid(&self) -> &SpatialGrid {
        &self.grid
    }

    /// Rebuild the internal CSR spatial grid and `O(1)` entity lookup table for this tick.
    pub fn rebuild_grid(&mut self, entities: &[TrackedEntity]) {
        self.grid.rebuild(entities);
    }

    /// Evaluate interest management for `observers` and their corresponding `states` using the
    /// engine's internal [`SpatialGrid`].
    ///
    /// Returns [`InterestResult`] in exact `observers` index order, even if a worker encounters a
    /// panic on a single observer.
    pub fn evaluate_batch(
        &mut self,
        world: &dyn CollisionWorld,
        entities: &[TrackedEntity],
        observers: &[ObserverView],
        states: &mut [ClientInterestState],
    ) -> Vec<InterestResult> {
        evaluate_batch_inner(
            &mut self.pool,
            &mut self.precompute,
            world,
            &self.grid,
            entities,
            observers,
            states,
        )
    }

    /// Evaluate interest management for `observers` against an externally provided `grid` using
    /// the engine's persistent worker pool and reusable precompute buffers.
    pub fn evaluate_batch_with_grid(
        &mut self,
        world: &dyn CollisionWorld,
        grid: &SpatialGrid,
        entities: &[TrackedEntity],
        observers: &[ObserverView],
        states: &mut [ClientInterestState],
    ) -> Vec<InterestResult> {
        evaluate_batch_inner(
            &mut self.pool,
            &mut self.precompute,
            world,
            grid,
            entities,
            observers,
            states,
        )
    }

    /// Evaluate interest management AND exact dynamic Protocol 84 MTU carry-forward packing into
    /// caller-provided `out` slots, reusing any pre-allocated `out[i].entities` capacity recycled
    /// from the client snapshot ring.
    pub fn evaluate_batch_with_mtu_into(
        &mut self,
        world: &dyn CollisionWorld,
        entities: &[TrackedEntity],
        observers: &[ObserverView],
        budgets: &[DynamicMtuBudget<'_>],
        states: &mut [ClientInterestState],
        out: &mut [AssembledSnapshotEntities],
    ) {
        evaluate_batch_with_mtu_into_inner(
            &mut self.pool,
            &mut self.precompute,
            world,
            &self.grid,
            entities,
            observers,
            budgets,
            None,
            states,
            out,
        );
    }

    /// Variant of [`Self::evaluate_batch_with_mtu_into`] that uses a pre-flattened
    /// `O(1)`-indexed baseline slice instead of per-entity `BTreeMap` baseline lookups.
    #[allow(clippy::too_many_arguments)]
    pub fn evaluate_batch_with_mtu_and_baselines_into(
        &mut self,
        world: &dyn CollisionWorld,
        entities: &[TrackedEntity],
        observers: &[ObserverView],
        budgets: &[DynamicMtuBudget<'_>],
        flat_baselines: &[EntityState],
        states: &mut [ClientInterestState],
        out: &mut [AssembledSnapshotEntities],
    ) {
        evaluate_batch_with_mtu_into_inner(
            &mut self.pool,
            &mut self.precompute,
            world,
            &self.grid,
            entities,
            observers,
            budgets,
            Some(flat_baselines),
            states,
            out,
        );
    }

    /// Prepare per-tick PVS/LOS/raw-field context for `observers`, then execute a single fused
    /// parallel dispatch across `job_count` items, supplying each worker with its reusable
    /// [`WorkerScratch`] (including its `MAX_MSGLEN` [`MsgWriter`]).
    pub(crate) fn run_fused_mtu_and_encode<F>(
        &mut self,
        world: &dyn CollisionWorld,
        entities: &[TrackedEntity],
        observers: &[ObserverView],
        job_count: usize,
        min_parallel: usize,
        f: F,
    ) where
        F: Fn(
                usize,
                &SpatialGrid,
                &TickContext<'_>,
                &[[u32; ENTITY_RAW_FIELDS]],
                &mut WorkerScratch,
            ) + Sync,
    {
        if job_count == 0 {
            return;
        }
        if !observers.is_empty() {
            self.precompute
                .prepare(&mut self.pool, world, &self.grid, entities, observers, true);
        }
        let tick_ctx = self.precompute.as_context();
        let entity_raw_fields = self.precompute.entity_raw_fields.as_slice();

        if job_count <= min_parallel || self.pool.background_worker_count() == 0 {
            for idx in 0..job_count {
                f(
                    idx,
                    &self.grid,
                    &tick_ctx,
                    entity_raw_fields,
                    &mut self.pool.caller_scratch,
                );
            }
            return;
        }

        let job = ParFusedEvalJob {
            next_idx: AtomicUsize::new(0),
            count: job_count,
            grid: &self.grid,
            tick_ctx: &tick_ctx,
            entity_raw_fields,
            f: &f,
        };
        // SAFETY: `job` lives on our stack until `dispatch` completes and joins all workers at
        // the epoch barrier; `F: Sync` permits concurrent execution across workers.
        unsafe {
            self.pool.dispatch(
                (&raw const job).cast::<()>(),
                run_par_fused_eval_job::<F>,
            );
        }
    }

    /// Execute `f(idx, writer)` for every `idx` in `0..count` using this engine's persistent
    /// worker pool and per-worker reusable [`MsgWriter`] (`MAX_MSGLEN` capacity).
    ///
    /// Runs sequentially on the calling thread when `count <= min_parallel` or the pool has no
    /// background workers.
    pub fn par_for_each_with_writer<F>(&mut self, count: usize, min_parallel: usize, f: F)
    where
        F: Fn(usize, &mut MsgWriter) + Sync,
    {
        if count == 0 {
            return;
        }
        if count <= min_parallel || self.pool.background_worker_count() == 0 {
            let writer = self.pool.caller_scratch.snapshot_writer();
            for idx in 0..count {
                f(idx, writer);
            }
            return;
        }
        let job = ParForEachWriterJob {
            next_idx: AtomicUsize::new(0),
            count,
            f: &f,
        };
        // SAFETY: `job` lives on our stack until `dispatch` completes and synchronizes all
        // workers at the epoch barrier; `F: Sync` permits concurrent calls across workers.
        unsafe {
            self.pool.dispatch(
                (&raw const job).cast::<()>(),
                run_par_for_each_writer_job::<F>,
            );
        }
    }
}

fn evaluate_batch_inner(
    pool: &mut InterestWorkerPool,
    precompute: &mut TickPrecomputeBuffers,
    world: &dyn CollisionWorld,
    grid: &SpatialGrid,
    entities: &[TrackedEntity],
    observers: &[ObserverView],
    states: &mut [ClientInterestState],
) -> Vec<InterestResult> {
    let count = observers.len().min(states.len());
    if count == 0 {
        return Vec::new();
    }

    precompute.prepare(pool, world, grid, entities, &observers[..count], false);
    let tick_ctx = precompute.as_context();
    let mut results = vec![InterestResult::default(); count];

    if count <= PARALLEL_OBSERVER_THRESHOLD || pool.background_worker_count() == 0 {
        for idx in 0..count {
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                results[idx] = evaluate_observer_with_context(
                    world,
                    grid,
                    entities,
                    &observers[idx],
                    Some(idx),
                    &mut states[idx],
                    Some(&tick_ctx),
                    &mut pool.caller_scratch,
                );
            }))
            .is_err();
            if panicked {
                tracing::error!(
                    observer_idx = idx,
                    client_num = observers[idx].client_num,
                    "interest evaluation panicked on observer; preserving index alignment"
                );
                results[idx] = InterestResult::default();
                states[idx].visible_enemies.clear();
            }
        }
        return results;
    }

    let job = BatchEvalJob {
        next_observer: AtomicUsize::new(0),
        count,
        world,
        grid,
        entities,
        observers: &observers[..count],
        tick_ctx: &tick_ctx,
        states_ptr: states.as_mut_ptr(),
        results_ptr: results.as_mut_ptr(),
    };

    // SAFETY: `job` lives on our stack until `dispatch` completes and joins all workers at the
    // epoch barrier; `states` and `results` have length >= `count` and are accessed disjointly.
    unsafe {
        pool.dispatch((&raw const job).cast::<()>(), run_batch_eval_job);
    }

    results
}

#[allow(clippy::too_many_arguments)]
fn evaluate_batch_with_mtu_into_inner(
    pool: &mut InterestWorkerPool,
    precompute: &mut TickPrecomputeBuffers,
    world: &dyn CollisionWorld,
    grid: &SpatialGrid,
    entities: &[TrackedEntity],
    observers: &[ObserverView],
    budgets: &[DynamicMtuBudget<'_>],
    flat_baselines: Option<&[EntityState]>,
    states: &mut [ClientInterestState],
    results: &mut [AssembledSnapshotEntities],
) {
    let count = observers
        .len()
        .min(states.len())
        .min(budgets.len())
        .min(results.len());
    if count == 0 {
        return;
    }

    precompute.prepare(pool, world, grid, entities, &observers[..count], true);
    let tick_ctx = precompute.as_context();
    let entity_raw_fields = precompute.entity_raw_fields.as_slice();

    if count <= PARALLEL_OBSERVER_THRESHOLD || pool.background_worker_count() == 0 {
        for idx in 0..count {
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let recycled_entities = std::mem::take(&mut results[idx].entities);
                let recycled_enemies = std::mem::take(&mut results[idx].visible_enemies);
                let recycled_relevant = std::mem::take(&mut results[idx].relevant_entity_nums);
                results[idx] = evaluate_observer_with_dynamic_mtu_inner(
                    world,
                    grid,
                    entities,
                    Some(entity_raw_fields),
                    &observers[idx],
                    Some(idx),
                    &mut states[idx],
                    &budgets[idx],
                    flat_baselines,
                    Some(&tick_ctx),
                    &mut pool.caller_scratch,
                    recycled_entities,
                    recycled_enemies,
                    recycled_relevant,
                );
            }))
            .is_err();
            if panicked {
                tracing::error!(
                    observer_idx = idx,
                    client_num = observers[idx].client_num,
                    "dynamic MTU interest eval panicked on observer; preserving index alignment"
                );
                results[idx] = AssembledSnapshotEntities::default();
                states[idx].visible_enemies.clear();
            }
        }
        return;
    }

    let job = BatchMtuEvalJob {
        next_observer: AtomicUsize::new(0),
        count,
        world,
        grid,
        entities,
        entity_raw_fields,
        observers: &observers[..count],
        budgets: &budgets[..count],
        flat_baselines,
        tick_ctx: &tick_ctx,
        states_ptr: states.as_mut_ptr(),
        results_ptr: results.as_mut_ptr(),
    };

    // SAFETY: `job` lives on our stack until `dispatch` completes and joins all workers at the
    // epoch barrier; `states` and `results` have length >= `count` and are accessed disjointly.
    unsafe {
        pool.dispatch((&raw const job).cast::<()>(), run_batch_mtu_eval_job);
    }
}

fn global_interest_engine(requested_threads: usize) -> &'static Mutex<InterestEngine> {
    static ENGINE: OnceLock<Mutex<InterestEngine>> = OnceLock::new();
    ENGINE.get_or_init(|| {
        let default_threads = thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(4)
            .max(requested_threads)
            .clamp(2, MAX_GLOBAL_POOL_THREADS);
        Mutex::new(InterestEngine::new(DEFAULT_CELL_SIZE, default_threads))
    })
}

/// Evaluate interest management for a batch of `observers` and their corresponding `states` in
/// parallel using a persistent worker thread pool with dynamic small-batch work stealing.
///
/// Falls back to single-threaded execution for small observer counts (`<= 8`) or
/// `max_threads <= 1`. Results are returned in exact `observers` index order, preserve index
/// alignment even if an individual observer evaluation panics, and match sequential evaluation
/// deterministically.
pub fn evaluate_interest_parallel(
    world: &dyn CollisionWorld,
    grid: &SpatialGrid,
    entities: &[TrackedEntity],
    observers: &[ObserverView],
    states: &mut [ClientInterestState],
    max_threads: usize,
) -> Vec<(Vec<EntityState>, Vec<i32>)> {
    let count = observers.len().min(states.len());
    if count == 0 {
        return Vec::new();
    }

    if count <= PARALLEL_OBSERVER_THRESHOLD || max_threads <= 1 {
        let mut engine = InterestEngine::new(grid.cell_size(), 1);
        return engine
            .evaluate_batch_with_grid(
                world,
                grid,
                entities,
                &observers[..count],
                &mut states[..count],
            )
            .into_iter()
            .map(|res| (res.updated_entities, res.visible_enemies))
            .collect();
    }

    let engine_lock = global_interest_engine(max_threads);
    let mut engine = engine_lock.lock().unwrap_or_else(PoisonError::into_inner);
    engine
        .evaluate_batch_with_grid(
            world,
            grid,
            entities,
            &observers[..count],
            &mut states[..count],
        )
        .into_iter()
        .map(|res| (res.updated_entities, res.visible_enemies))
        .collect()
}
