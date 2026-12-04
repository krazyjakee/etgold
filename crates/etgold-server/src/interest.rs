//! Server-side spatial & line-of-sight interest management, priority accumulator, MTU byte-budget
//! packing, Protocol 84 carry-forward assembly, coarse out-of-sight sound quantization, and
//! persistent-worker-pool parallel batch evaluation (issues #51, #71, #76).
//!
//! All spatial coordinates remain in native id Tech 3 **right-handed Z-up `f32`** (`glam::Vec3`).

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};

use etgold_net::{
    EntityState, FRAGMENT_SIZE, MsgWriter, ProtocolProfile, Snapshot, write_delta_entity,
};
use etgold_physics::{
    CONTENTS_TRANSLUCENT, CollisionWorld, MASK_OPAQUE, SURF_ALPHASHADOW, SURF_GLASS, SURF_NONSOLID,
    TraceResult,
};
use glam::Vec3;

/// Default uniform spatial hash grid cell edge length in Quake units.
pub const DEFAULT_CELL_SIZE: f32 = 512.0;

/// Default per-snapshot entity payload budget targeting a single non-fragmented UDP MTU packet.
pub const DEFAULT_SNAPSHOT_MTU_BUDGET: usize = 1200;

/// Distance (Quake units) within which relevant entities accumulate priority to emit every tick
/// (20 Hz native server rate).
pub const NEAR_ENTITY_DISTANCE: f32 = 1024.0;

/// Distance (Quake units) at or beyond which entities are throttled to the lowest priority cadence
/// (every 4–10 ticks = 2–5 Hz).
pub const FAR_ENTITY_DISTANCE: f32 = 4096.0;

/// Conservative padding (Quake units) applied to enemy player bounding boxes during visibility
/// ray tests to absorb network latency and corner peeking without pop-in.
pub const ENEMY_LOS_PADDING: f32 = 36.0;

/// Coarse spatial grid step (Quake units) used to quantize out-of-sight sound origins so players
/// can still judge sound direction without gaining pinpoint aim through solid geometry.
pub const COARSE_SOUND_QUANT_STEP: f32 = 128.0;

/// Content mask used for line-of-sight traces (excludes water, fog, clips, and triggers; solid
/// translucent surfaces such as glass/grates are penetrated via [`is_translucent_hit`]).
pub const LOS_OPAQUE_MASK: u32 = MASK_OPAQUE;

/// Default trailer reserve (bytes) left inside a single MTU payload for the `ENTITYNUM_NONE`
/// packet-entity terminator and `svc_EOF` opcode.
pub const DEFAULT_MTU_TRAILER_RESERVE: usize = 8;

/// Default maximum MTU payload limit targeting a single non-fragmented Netchan datagram.
pub const DEFAULT_MTU_PAYLOAD_LIMIT: usize = FRAGMENT_SIZE - 4;

/// Default estimated wire footprint (bytes) for a single delta-compressed `entityState_t`.
const DEFAULT_ENTITY_WIRE_BYTES: usize = 32;

/// Minimum supported cell size for [`SpatialGrid`] to guard against degenerate inputs.
const MIN_CELL_SIZE: f32 = 16.0;

/// Maximum per-axis cell span before falling back to scanning populated grid cells directly.
const MAX_QUERY_CELL_SPAN: i32 = 32;

/// Clamp bound for spatial cell integer coordinates so extreme floats cannot saturate/wrap.
const MAX_CELL_COORD: f32 = 1_000_000.0;

/// Dense `O(1)` entity-number lookup table bound (`NATIVE_MAX_GENTITIES`).
const DENSE_ENTITY_LOOKUP_LIMIT: usize = 8192;

/// Priority threshold at or above which an entity is eligible to be packed into the next snapshot.
const PRIORITY_SEND_THRESHOLD: f32 = 1.0;

/// Upper cap on accumulated priority so temporarily budget-starved entities stay bounded.
const MAX_ACCUMULATED_PRIORITY: f32 = 16.0;

/// Minimum trace fraction considered an unobstructed line of sight to a target sample point.
const LOS_CLEAR_FRACTION: f32 = 0.99;

/// Surface flags denoting see-through solid geometry (glass, alpha-tested grates/foliage,
/// non-solid decorative surfaces) that must not occlude enemy line of sight.
const LOS_TRANSLUCENT_SURFACE_FLAGS: u32 = SURF_GLASS | SURF_ALPHASHADOW | SURF_NONSOLID;

/// Maximum consecutive translucent/glass surfaces a single LOS ray may penetrate.
const MAX_TRANSLUCENT_STEPS: usize = 4;

/// Conservative velocity lookahead window (seconds) for observer/target peek allowance.
const PEEK_LATENCY_SECS: f32 = 0.15;

/// Maximum displacement (Quake units) applied from linear velocity during LOS sampling.
const MAX_PEEK_VEL_OFFSET: f32 = 64.0;

/// Lateral peek offset (Quake units) along world-cardinal axes around the observer eye.
const LATERAL_PEEK_OFFSET: f32 = 24.0;

/// Observer count threshold below which batch evaluation stays single-threaded.
const PARALLEL_OBSERVER_THRESHOLD: usize = 8;

/// Number of observers claimed per atomic work-stealing batch on the persistent worker pool.
const WORK_STEAL_BATCH_SIZE: usize = 4;

/// Maximum worker threads provisioned for the process-global fallback pool.
const MAX_GLOBAL_POOL_THREADS: usize = 32;

/// Maximum observer count using the flat upper-triangular symmetric eye-to-eye ray cache.
const MAX_SYMMETRIC_CACHE_OBSERVERS: usize = 512;

/// Number of ticks a deeply occluded negative LOS verdict may be reused when neither endpoint
/// moves or changes velocity (4 ticks = 200 ms at 20 Hz).
const TEMPORAL_LOS_TTL_TICKS: u64 = 4;

/// Squared displacement threshold (Quake units^2) beyond which a cached occluded LOS verdict is
/// immediately invalidated (`16.0^2 = 256.0`, smaller than player radius + LOS padding).
const TEMPORAL_LOS_MOVE_THRESHOLD_SQ: f32 = 16.0 * 16.0;

/// Squared velocity-change threshold (Quake units/sec)^2 beyond which a cached occluded LOS
/// verdict is immediately invalidated (detects sudden strafe/peek acceleration).
const TEMPORAL_LOS_VEL_DELTA_SQ: f32 = 64.0 * 64.0;

/// Maximum cached occluded LOS entries retained per client to bound memory strictly.
const MAX_OCCLUDED_LOS_CACHE_ENTRIES: usize = 256;

/// Scratch buffer capacity (bytes) for measuring a single delta-encoded `EntityState`.
const DELTA_MEASURE_BUFFER_BYTES: usize = 1024;

/// Team affiliation used to decide whether enemy line-of-sight occlusion hiding applies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum EntityTeam {
    /// World props, objectives, spectators, or unassigned entities.
    #[default]
    Neutral,
    /// Axis team.
    Axis,
    /// Allied team.
    Allies,
}

impl EntityTeam {
    /// Returns `true` when `self` and `other` belong to opposing active teams (`Axis` vs `Allies`).
    #[must_use]
    pub const fn is_enemy_of(self, other: Self) -> bool {
        matches!(
            (self, other),
            (Self::Axis, Self::Allies) | (Self::Allies, Self::Axis)
        )
    }
}

/// Server-tracked entity snapshot candidate with team, player/vehicle flags, local bounds, and
/// wire cost.
#[derive(Debug, Clone)]
pub struct TrackedEntity {
    /// Networked Protocol 84 entity state.
    pub state: EntityState,
    /// Team affiliation for enemy visibility filtering.
    pub team: EntityTeam,
    /// `true` if this entity represents a player client.
    pub is_player: bool,
    /// `true` if this entity represents a Native drivable vehicle (padded-bounds LOS filtering).
    pub is_vehicle: bool,
    /// Client entity numbers of externally exposed occupants seated in this vehicle (e.g. tank top
    /// MG gunner, transport truck rear-bed passengers) who must be replicated whenever this
    /// vehicle is visible to an observer (plan §7b.3, issue #58).
    pub vehicle_exposed_occupants: Vec<i32>,
    /// Local bounding box minimum in native Z-up Quake units.
    pub mins: Vec3,
    /// Local bounding box maximum in native Z-up Quake units.
    pub maxs: Vec3,
    /// Estimated delta-encoded byte size on the wire (defaults to ~32 bytes).
    pub estimated_wire_bytes: usize,
    /// When `Some(client_num)`, replicate this entity only to `client_num` (`SVF_SINGLECLIENT`,
    /// e.g. HQ voice-over events `EV_ARTYMESSAGE` / `EV_AIRSTRIKEMESSAGE`).
    pub single_client: Option<i32>,
    /// Always relevant regardless of distance (`SVF_BROADCAST`-like), e.g. the few static
    /// landmark models of map objectives (a radar dish seen across the valley). Enemy LOS
    /// filtering still applies to players and vehicles; this only bypasses the view radius.
    pub broadcast: bool,
}

impl TrackedEntity {
    /// Construct a [`TrackedEntity`] with the default estimated delta wire size (`32` bytes).
    #[must_use]
    pub const fn new(
        state: EntityState,
        team: EntityTeam,
        is_player: bool,
        mins: Vec3,
        maxs: Vec3,
    ) -> Self {
        Self {
            state,
            team,
            is_player,
            is_vehicle: false,
            vehicle_exposed_occupants: Vec::new(),
            mins,
            maxs,
            estimated_wire_bytes: DEFAULT_ENTITY_WIRE_BYTES,
            single_client: None,
            broadcast: false,
        }
    }

    /// Replicate this entity to every observer regardless of view distance.
    #[must_use]
    pub const fn with_broadcast(mut self) -> Self {
        self.broadcast = true;
        self
    }

    /// Restrict replication of this entity to `client_num` (`SVF_SINGLECLIENT`).
    #[must_use]
    pub const fn with_single_client(mut self, client_num: i32) -> Self {
        self.single_client = Some(client_num);
        self
    }

    /// Mark this entity as a drivable vehicle with the list of currently exposed occupant client
    /// entity numbers (replicated whenever the vehicle passes LOS filtering).
    #[must_use]
    pub fn with_vehicle(mut self, exposed_occupants: Vec<i32>) -> Self {
        self.is_vehicle = true;
        self.vehicle_exposed_occupants = exposed_occupants;
        self
    }

    /// Canonical world-space Z-up origin for this entity (`pos.tr_base`, falling back to `origin`).
    #[must_use]
    pub fn world_origin(&self) -> Vec3 {
        let base = self.state.pos.tr_base;
        if base != Vec3::ZERO {
            base
        } else {
            self.state.origin
        }
    }

    /// Linear world velocity from `pos.tr_delta` (zero if non-finite).
    #[inline]
    fn world_velocity(&self) -> Vec3 {
        let vel = self.state.pos.tr_delta;
        if vel.is_finite() { vel } else { Vec3::ZERO }
    }
}

/// Per-client observer parameters used to cull, filter, and budget snapshot entities.
#[derive(Debug, Clone, Copy)]
pub struct ObserverView {
    /// Observer client/entity slot number (excluded from its own packet entities).
    pub client_num: i32,
    /// Observer eye position in native Z-up Quake units.
    pub eye_origin: Vec3,
    /// Observer linear velocity in native Z-up Quake units/second.
    pub velocity: Vec3,
    /// Observer team affiliation.
    pub team: EntityTeam,
    /// Maximum view/interest radius in Quake units.
    pub view_distance: f32,
    /// Maximum aggregate entity payload budget in bytes (aiming for a single MTU packet).
    pub byte_budget: usize,
}

/// Uniform 3D spatial grid storing entities in a flat CSR (Compressed Sparse Row) layout with
/// reusable backing storage (zero per-tick cell `Vec` allocations) and an `O(1)`
/// `entity_num -> slice_index` lookup table (#76).
#[derive(Debug, Clone)]
pub struct SpatialGrid {
    cell_size: f32,
    inv_cell_size: f32,
    /// Maps active cell coordinates to dense indices into `active_cells`.
    cell_lookup: HashMap<(i32, i32, i32), u32>,
    /// Populated cells as `(coord, csr_start, count)` indexing into `entries`.
    active_cells: Vec<((i32, i32, i32), u32, u32)>,
    /// Scratch per-entity assigned active cell slot (`u32::MAX` for skipped non-finite entities).
    entity_cell_slots: Vec<u32>,
    /// Scratch write cursors used during counting-sort scatter into `entries`.
    cell_cursors: Vec<u32>,
    /// Contiguous CSR entity bucket entries `(entity_slice_idx, world_origin)`.
    entries: Vec<(usize, Vec3)>,
    /// Dense `O(1)` lookup mapping `entity_num -> entity_slice_idx` (`u32::MAX` = absent).
    entity_num_to_idx: Vec<u32>,
    /// Indices written into `entity_num_to_idx` on the latest rebuild for `O(E)` reset.
    touched_dense_slots: Vec<u16>,
    /// Fallback map for entity numbers outside `0..DENSE_ENTITY_LOOKUP_LIMIT`.
    overflow_entity_num_to_idx: HashMap<i32, usize>,
    entity_count: usize,
}

impl Default for SpatialGrid {
    fn default() -> Self {
        Self::new(DEFAULT_CELL_SIZE)
    }
}

impl SpatialGrid {
    /// Construct an empty [`SpatialGrid`] with the given `cell_size` (sanitized against invalid
    /// values).
    #[must_use]
    pub fn new(cell_size: f32) -> Self {
        let valid_size = if cell_size.is_finite() && cell_size > 0.0 {
            cell_size.max(MIN_CELL_SIZE)
        } else {
            DEFAULT_CELL_SIZE
        };
        Self {
            cell_size: valid_size,
            inv_cell_size: 1.0 / valid_size,
            cell_lookup: HashMap::new(),
            active_cells: Vec::new(),
            entity_cell_slots: Vec::new(),
            cell_cursors: Vec::new(),
            entries: Vec::new(),
            entity_num_to_idx: Vec::new(),
            touched_dense_slots: Vec::new(),
            overflow_entity_num_to_idx: HashMap::new(),
            entity_count: 0,
        }
    }

    /// Effective cell size in Quake units.
    #[must_use]
    pub const fn cell_size(&self) -> f32 {
        self.cell_size
    }

    /// Number of valid entities currently indexed in the grid.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entity_count
    }

    /// Returns `true` if no entities are currently indexed.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entity_count == 0
    }

    /// `O(1)` lookup returning the slice index into the `entities` slice passed to the most recent
    /// [`Self::rebuild`] call for `entity_num`, or `None` if absent.
    #[inline]
    #[must_use]
    pub fn entity_index(&self, entity_num: i32) -> Option<usize> {
        if let Ok(slot) = usize::try_from(entity_num)
            && slot < DENSE_ENTITY_LOOKUP_LIMIT
        {
            let idx = self.entity_num_to_idx.get(slot).copied()?;
            return (idx != u32::MAX).then_some(idx as usize);
        }
        self.overflow_entity_num_to_idx.get(&entity_num).copied()
    }

    /// Convert a finite Z-up point into bounded integer cell coordinates.
    #[inline]
    fn cell_coord(&self, point: Vec3) -> Option<(i32, i32, i32)> {
        if !point.is_finite() {
            return None;
        }
        let cx = (point.x * self.inv_cell_size)
            .floor()
            .clamp(-MAX_CELL_COORD, MAX_CELL_COORD) as i32;
        let cy = (point.y * self.inv_cell_size)
            .floor()
            .clamp(-MAX_CELL_COORD, MAX_CELL_COORD) as i32;
        let cz = (point.z * self.inv_cell_size)
            .floor()
            .clamp(-MAX_CELL_COORD, MAX_CELL_COORD) as i32;
        Some((cx, cy, cz))
    }

    /// Clear and rebuild the flat CSR spatial grid and `O(1)` entity lookup table from `entities`
    /// in `O(n)` time, reusing all existing heap allocations across ticks.
    ///
    /// Entities with non-finite coordinates are safely skipped from spatial buckets while still
    /// keeping the grid valid.
    pub fn rebuild(&mut self, entities: &[TrackedEntity]) {
        self.cell_lookup.clear();
        self.active_cells.clear();
        self.entity_cell_slots.clear();
        self.cell_cursors.clear();
        self.entries.clear();
        for &slot in &self.touched_dense_slots {
            self.entity_num_to_idx[usize::from(slot)] = u32::MAX;
        }
        self.touched_dense_slots.clear();
        self.overflow_entity_num_to_idx.clear();
        self.entity_count = 0;

        self.entity_cell_slots.reserve(entities.len());

        // Pass 1: count entities per active cell and populate O(1) entity_num -> idx lookup.
        for (idx, entity) in entities.iter().enumerate() {
            let num = entity.state.number;
            if let Ok(slot) = usize::try_from(num)
                && slot < DENSE_ENTITY_LOOKUP_LIMIT
            {
                if self.entity_num_to_idx.len() <= slot {
                    self.entity_num_to_idx.resize(slot + 1, u32::MAX);
                }
                if self.entity_num_to_idx[slot] == u32::MAX {
                    self.touched_dense_slots.push(slot as u16);
                }
                self.entity_num_to_idx[slot] = idx as u32;
            } else {
                self.overflow_entity_num_to_idx.insert(num, idx);
            }

            let origin = entity.world_origin();
            if let Some(coord) = self.cell_coord(origin) {
                let cell_slot = match self.cell_lookup.entry(coord) {
                    Entry::Occupied(occ) => {
                        let s = *occ.get();
                        self.active_cells[s as usize].2 += 1;
                        s
                    }
                    Entry::Vacant(vac) => {
                        let s = self.active_cells.len() as u32;
                        vac.insert(s);
                        self.active_cells.push((coord, 0, 1));
                        s
                    }
                };
                self.entity_cell_slots.push(cell_slot);
                self.entity_count += 1;
            } else {
                self.entity_cell_slots.push(u32::MAX);
            }
        }

        // Pass 2: prefix-sum active cell counts into CSR offsets.
        let mut offset = 0u32;
        self.cell_cursors.reserve(self.active_cells.len());
        for cell in &mut self.active_cells {
            cell.1 = offset;
            self.cell_cursors.push(offset);
            offset += cell.2;
        }
        self.entries.resize(offset as usize, (0, Vec3::ZERO));

        // Pass 3: counting-sort scatter into contiguous CSR `entries`.
        for (idx, &cell_slot) in self.entity_cell_slots.iter().enumerate() {
            if cell_slot == u32::MAX {
                continue;
            }
            let cursor = &mut self.cell_cursors[cell_slot as usize];
            self.entries[*cursor as usize] = (idx, entities[idx].world_origin());
            *cursor += 1;
        }
    }

    #[inline]
    fn cell_slice(&self, start: u32, count: u32) -> &[(usize, Vec3)] {
        let s = start as usize;
        let e = s + count as usize;
        &self.entries[s..e]
    }

    /// Populate `out` with entity indices within Euclidean `radius` of `origin` in deterministic
    /// ascending index order.
    pub fn query_radius(&self, origin: Vec3, radius: f32, out: &mut Vec<usize>) {
        out.clear();
        if !origin.is_finite()
            || !radius.is_finite()
            || radius < 0.0
            || self.active_cells.is_empty()
        {
            return;
        }

        let clamped_radius = radius.min(MAX_CELL_COORD * self.cell_size);
        let radius_sq = f64::from(clamped_radius) * f64::from(clamped_radius);
        let ext = Vec3::splat(clamped_radius);
        let Some(min_cell) = self.cell_coord(origin - ext) else {
            return;
        };
        let Some(max_cell) = self.cell_coord(origin + ext) else {
            return;
        };

        let dx = i64::from(max_cell.0) - i64::from(min_cell.0) + 1;
        let dy = i64::from(max_cell.1) - i64::from(min_cell.1) + 1;
        let dz = i64::from(max_cell.2) - i64::from(min_cell.2) + 1;
        let max_span = i64::from(MAX_QUERY_CELL_SPAN);
        let cell_volume = dx.saturating_mul(dy).saturating_mul(dz);
        let scan_limit = (self.active_cells.len() as i64).saturating_mul(2).max(64);

        if dx <= max_span && dy <= max_span && dz <= max_span && cell_volume <= scan_limit {
            for cx in min_cell.0..=max_cell.0 {
                for cy in min_cell.1..=max_cell.1 {
                    for cz in min_cell.2..=max_cell.2 {
                        if let Some(&slot) = self.cell_lookup.get(&(cx, cy, cz)) {
                            let (_, start, count) = self.active_cells[slot as usize];
                            collect_within_radius(
                                self.cell_slice(start, count),
                                origin,
                                radius_sq,
                                out,
                            );
                        }
                    }
                }
            }
        } else {
            for &((cx, cy, cz), start, count) in &self.active_cells {
                if cx >= min_cell.0
                    && cx <= max_cell.0
                    && cy >= min_cell.1
                    && cy <= max_cell.1
                    && cz >= min_cell.2
                    && cz <= max_cell.2
                {
                    collect_within_radius(self.cell_slice(start, count), origin, radius_sq, out);
                }
            }
        }

        out.sort_unstable();
    }
}

fn collect_within_radius(
    bucket: &[(usize, Vec3)],
    origin: Vec3,
    radius_sq: f64,
    out: &mut Vec<usize>,
) {
    for &(idx, pos) in bucket {
        let dx = f64::from(pos.x) - f64::from(origin.x);
        let dy = f64::from(pos.y) - f64::from(origin.y);
        let dz = f64::from(pos.z) - f64::from(origin.z);
        if dx * dx + dy * dy + dz * dz <= radius_sq {
            out.push(idx);
        }
    }
}

/// Cached negative (deeply occluded) LOS verdict for a single enemy entity, invalidated
/// immediately on observer/target movement, velocity change, teleport, or TTL expiry (#76).
#[derive(Debug, Clone, Copy, PartialEq)]
struct OccludedLosCacheEntry {
    observer_eye: Vec3,
    observer_vel: Vec3,
    target_origin: Vec3,
    target_vel: Vec3,
    recorded_tick: u64,
}

impl OccludedLosCacheEntry {
    #[inline]
    fn is_valid(
        &self,
        observer_eye: Vec3,
        observer_vel: Vec3,
        target_origin: Vec3,
        target_vel: Vec3,
        current_tick: u64,
    ) -> bool {
        if current_tick.saturating_sub(self.recorded_tick) >= TEMPORAL_LOS_TTL_TICKS {
            return false;
        }
        observer_eye.distance_squared(self.observer_eye) <= TEMPORAL_LOS_MOVE_THRESHOLD_SQ
            && target_origin.distance_squared(self.target_origin) <= TEMPORAL_LOS_MOVE_THRESHOLD_SQ
            && observer_vel.distance_squared(self.observer_vel) <= TEMPORAL_LOS_VEL_DELTA_SQ
            && target_vel.distance_squared(self.target_vel) <= TEMPORAL_LOS_VEL_DELTA_SQ
    }
}

/// Per-client interest state storing entity priority accumulators, emitted visible enemy IDs
/// (sorted & deduplicated for `binary_search`), and bounded temporal LOS cache entries (#51, #71,
/// #76).
#[derive(Debug, Clone, Default)]
pub struct ClientInterestState {
    /// Accumulated per-entity send priority; reset to `0.0` whenever a fresh update is emitted.
    pub priority_accumulator: HashMap<i32, f32>,
    /// Sorted, deduplicated entity numbers of enemy players/vehicles that passed PVS + LOS AND
    /// were actually emitted/present in the client's latest snapshot (feeds #55 visibility
    /// tracking and supports `binary_search`).
    pub visible_enemies: Vec<i32>,
    /// Monotonic evaluation tick counter driving bounded temporal LOS cache expiry.
    tick_counter: u64,
    /// Bounded negative LOS cache for deeply occluded enemy pairs.
    occluded_los_cache: HashMap<i32, OccludedLosCacheEntry>,
}

impl ClientInterestState {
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

    /// Current accumulated priority for `entity_num` (`0.0` if untracked).
    #[must_use]
    pub fn priority_of(&self, entity_num: i32) -> f32 {
        self.priority_accumulator
            .get(&entity_num)
            .copied()
            .unwrap_or(0.0)
    }

    /// Number of currently cached deeply occluded enemy LOS entries.
    #[must_use]
    pub fn los_cache_len(&self) -> usize {
        self.occluded_los_cache.len()
    }

    /// Invalidate all cached temporal LOS entries (e.g. after a map restart, teleport, or dynamic
    /// area-portal door state change).
    pub fn invalidate_los_cache(&mut self) {
        self.occluded_los_cache.clear();
    }

    /// Clear all accumulated priorities, visible enemy records, and temporal LOS caches.
    pub fn clear(&mut self) {
        self.priority_accumulator.clear();
        self.visible_enemies.clear();
        self.occluded_los_cache.clear();
        self.tick_counter = 0;
    }

    #[inline]
    fn has_valid_occluded_los(
        &self,
        entity_num: i32,
        observer_eye: Vec3,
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
                    observer_vel,
                    target_origin,
                    target_vel,
                    current_tick,
                )
            })
    }

    #[inline]
    fn record_occluded_los(
        &mut self,
        entity_num: i32,
        observer_eye: Vec3,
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

/// Output of per-observer interest evaluation clearly separating **relevancy** (in-range + PVS +
/// LOS) from **update selection** (`priority >= 1.0` & within MTU budget) (#71).
///
/// Use [`Self::assemble_snapshot_entities`] with the client's acknowledged `old_snap` to emit
/// fresh updates for `updated_entities`, carry forward unchanged `EntityState`s from `old_snap`
/// for still-relevant deferred entities (**0 bits** in Protocol 84 `write_delta_entity`), and
/// remove entities that left relevancy.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InterestResult {
    /// Entities selected for fresh delta transmission this tick, sorted by ascending `number`.
    pub updated_entities: Vec<EntityState>,
    /// Sorted, deduplicated entity numbers that passed range, PVS, and LOS relevancy checks this
    /// tick (a superset of `updated_entities`).
    pub relevant_entity_nums: Vec<i32>,
    /// Sorted, deduplicated enemy entity numbers that passed LOS AND were emitted in
    /// `updated_entities`.
    pub visible_enemies: Vec<i32>,
    /// Sorted, deduplicated enemy entity numbers that passed LOS but were deferred (priority < 1.0
    /// or budget-capped) this tick; carried-forward enemies from this set are included in
    /// [`AssembledSnapshotEntities::visible_enemies`].
    pub deferred_visible_enemies: Vec<i32>,
    /// Aggregate estimated wire bytes consumed by `updated_entities`.
    pub estimated_bytes_used: usize,
}

/// Final Protocol 84 `Snapshot.entities` payload assembled with carry-forward semantics (#71, #76).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AssembledSnapshotEntities {
    /// Sorted ascending `EntityState` records ready to assign to `Snapshot::entities`:
    /// fresh updates merged with carried-forward `old_snap` records for still-relevant deferred
    /// entities (0-bit delta encoding; no entity blinking) and omitting non-relevant entities.
    pub entities: Vec<EntityState>,
    /// Sorted, deduplicated enemy entity numbers actually present in `entities` (supports
    /// `binary_search`).
    pub visible_enemies: Vec<i32>,
    /// Sorted, deduplicated relevant entity numbers for this observer (also usable for
    /// [`route_sound_origin_for_observer`]).
    pub relevant_entity_nums: Vec<i32>,
    /// Count of entities emitted with fresh state this tick.
    pub updated_count: usize,
    /// Count of still-relevant entities carried forward unchanged from `old_snap` (0 wire bits).
    pub carried_forward_count: usize,
    /// Count of previously present `old_snap` entities omitted so Protocol 84 sends `remove = 1`.
    pub removed_count: usize,
    /// Wire byte cost accounted for fresh updates + removals (exact when built via dynamic MTU
    /// packing, estimated otherwise).
    pub wire_bytes_used: usize,
}

impl AssembledSnapshotEntities {
    /// Route a spatial sound origin from `source_entity_num`: exact when the source is relevant /
    /// visible to this observer, or coarsely quantized to [`COARSE_SOUND_QUANT_STEP`] when out of
    /// sight (#71).
    #[must_use]
    pub fn route_sound_origin(
        &self,
        source_entity_num: i32,
        raw_origin: Vec3,
    ) -> QuantizedSoundOrigin {
        route_sound_origin_for_observer(source_entity_num, raw_origin, &self.relevant_entity_nums)
    }
}

/// Spatial sound event routed for a specific observer with exact origin when the source entity is
/// visible/relevant and coarsely quantized origin ([`COARSE_SOUND_QUANT_STEP`]) when out of sight
/// (#71).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuantizedSoundOrigin {
    /// Source entity number that emitted the sound.
    pub source_entity_num: i32,
    /// Routed native Z-up sound origin (exact if visible, quantized to 128u grid if hidden).
    pub origin: Vec3,
    /// `true` when the source entity is visible/relevant to the observer; `false` when quantized.
    pub in_line_of_sight: bool,
}

/// Exact Protocol 84 wire-budget context for dynamic MTU entity packing using live
/// [`MsgWriter::len()`] remaining capacity and [`write_delta_entity`] byte measurement (#76).
pub struct DynamicMtuBudget<'a> {
    /// Client's acknowledged delta reference snapshot (`None` for full non-delta snapshots).
    pub old_snap: Option<&'a Snapshot>,
    /// Static map entity baselines used for newly appearing entities.
    pub baselines: &'a BTreeMap<u16, EntityState>,
    /// Negotiated protocol profile (`Et260b`, `EtLegacy`, or `EtGoldNative`).
    pub profile: ProtocolProfile,
    /// Exact remaining byte budget available for packet entities (typically computed via
    /// [`remaining_mtu_budget`] from the live [`MsgWriter::len()`]).
    pub remaining_bytes: usize,
    /// Maximum entity count allowed in the assembled snapshot (`256` for Classic clients,
    /// `usize::MAX` for Native clients).
    pub max_entities: usize,
}

/// Compute the exact remaining byte budget available for packet entities in `writer` before
/// reaching `mtu_payload_limit` (reserving `reserve_trailer_bytes` for the `ENTITYNUM_NONE`
/// sentinel and `svc_EOF` opcode) (#76).
#[must_use]
pub fn remaining_mtu_budget(
    writer: &MsgWriter,
    mtu_payload_limit: usize,
    reserve_trailer_bytes: usize,
) -> usize {
    mtu_payload_limit
        .saturating_sub(reserve_trailer_bytes)
        .saturating_sub(writer.len())
}

/// Measure the exact Protocol 84 bitstream cost (in bits) of delta-encoding `new_state` relative
/// to `from_state` using a reusable scratch [`MsgWriter`].
///
/// Returns `None` if `new_state.number` is outside `0..profile.max_gentities()` or encoding fails.
#[must_use]
pub fn measure_delta_entity_bits(
    scratch: &mut MsgWriter,
    from_state: &EntityState,
    new_state: &EntityState,
    force: bool,
    profile: ProtocolProfile,
) -> Option<usize> {
    scratch.reset();
    write_delta_entity(scratch, from_state, Some(new_state), force, profile).ok()?;
    Some(scratch.bit_pos())
}

impl InterestResult {
    /// Assemble the final sorted `Snapshot.entities` vector using Protocol 84 carry-forward
    /// semantics (#71):
    ///
    /// - Entities in [`Self::updated_entities`] are emitted with their fresh `EntityState`.
    /// - Entities in [`Self::relevant_entity_nums`] that were NOT updated this tick (throttled
    ///   `priority < 1.0` or MTU-deferred) but exist in `old_snap` are **carried forward** with
    ///   their exact `old_snap` `EntityState`, so `write_delta_entity` emits **0 bits** instead of
    ///   sending `remove = 1` (preventing far/throttled entities from blinking).
    /// - Entities in `old_snap` that are NO LONGER in [`Self::relevant_entity_nums`] (out of
    ///   range, outside PVS, or occluded behind solid geometry) are omitted so `write_snapshot`
    ///   sends `remove = 1` cleanly.
    /// - If `interest_state` is provided, its `visible_enemies` list is synchronized to match the
    ///   exact sorted, deduplicated enemy set present in the assembled snapshot.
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
    /// [`Self::relevant_entity_nums`], or quantized to [`COARSE_SOUND_QUANT_STEP`] when out of
    /// sight (#71).
    #[must_use]
    pub fn route_sound_origin(
        &self,
        source_entity_num: i32,
        raw_origin: Vec3,
    ) -> QuantizedSoundOrigin {
        route_sound_origin_for_observer(source_entity_num, raw_origin, &self.relevant_entity_nums)
    }
}

/// Merge fresh `updated_entities` (sorted ascending by `number`) with carried-forward `old_snap`
/// entities that remain in `relevant_entity_nums` (sorted ascending), capping at `max_entities`
/// while prioritizing fresh updates over carried-forward slots.
#[allow(clippy::too_many_arguments)]
fn merge_carry_forward_entities(
    updated_entities: &[EntityState],
    relevant_entity_nums: &[i32],
    emitted_enemies: &[i32],
    deferred_enemies: &[i32],
    old_snap: Option<&Snapshot>,
    max_entities: usize,
    wire_bytes_used: usize,
    mut entities: Vec<EntityState>,
) -> AssembledSnapshotEntities {
    entities.clear();
    let fresh_limit = updated_entities.len().min(max_entities);
    let carry_budget = max_entities.saturating_sub(fresh_limit);

    let Some(old) = old_snap else {
        entities.extend_from_slice(&updated_entities[..fresh_limit]);
        let mut visible_enemies = Vec::with_capacity(emitted_enemies.len());
        for &enemy_num in emitted_enemies {
            if entities
                .binary_search_by_key(&enemy_num, |e| e.number)
                .is_ok()
            {
                visible_enemies.push(enemy_num);
            }
        }
        return AssembledSnapshotEntities {
            updated_count: entities.len(),
            entities,
            visible_enemies,
            relevant_entity_nums: Vec::new(),
            carried_forward_count: 0,
            removed_count: 0,
            wire_bytes_used,
        };
    };

    // Fast path: `old.entities` is sorted ascending in valid Protocol 84 snapshots; if a caller
    // passes an unsorted slice in tests, sort a temporary copy so the two-pointer merge stays
    // exact and deterministic.
    let old_sorted_buf: Vec<EntityState>;
    let old_ents: &[EntityState] = if old.entities.windows(2).all(|w| w[0].number < w[1].number) {
        &old.entities
    } else {
        let mut tmp = old.entities.clone();
        tmp.sort_by_key(|e| e.number);
        tmp.dedup_by_key(|e| e.number);
        old_sorted_buf = tmp;
        &old_sorted_buf
    };

    let fresh_slice = &updated_entities[..fresh_limit];
    let cap = fresh_slice
        .len()
        .saturating_add(carry_budget.min(old_ents.len()));
    if entities.capacity() < cap {
        entities.reserve(cap);
    }
    let mut visible_enemies = Vec::with_capacity(emitted_enemies.len() + deferred_enemies.len());

    let mut fresh_idx = 0usize;
    let mut old_idx = 0usize;
    let mut updated_count = 0usize;
    let mut carried_forward_count = 0usize;
    let mut removed_count = 0usize;

    while fresh_idx < fresh_slice.len() || old_idx < old_ents.len() {
        let fresh_num = fresh_slice.get(fresh_idx).map_or(i32::MAX, |e| e.number);
        let old_num = old_ents.get(old_idx).map_or(i32::MAX, |e| e.number);

        if fresh_num <= old_num {
            let state = fresh_slice[fresh_idx];
            entities.push(state);
            updated_count += 1;
            if emitted_enemies.binary_search(&state.number).is_ok() {
                visible_enemies.push(state.number);
            }
            fresh_idx += 1;
            if fresh_num == old_num {
                old_idx += 1;
            }
        } else {
            let old_state = old_ents[old_idx];
            old_idx += 1;
            if relevant_entity_nums
                .binary_search(&old_state.number)
                .is_ok()
                && carried_forward_count < carry_budget
            {
                entities.push(old_state);
                carried_forward_count += 1;
                if deferred_enemies.binary_search(&old_state.number).is_ok()
                    || emitted_enemies.binary_search(&old_state.number).is_ok()
                {
                    visible_enemies.push(old_state.number);
                }
            } else {
                removed_count += 1;
            }
        }
    }

    visible_enemies.sort_unstable();
    visible_enemies.dedup();

    AssembledSnapshotEntities {
        entities,
        visible_enemies,
        relevant_entity_nums: Vec::new(),
        updated_count,
        carried_forward_count,
        removed_count,
        wire_bytes_used,
    }
}

/// Check PVS visibility between `p1` and `p2`, treating unpopulated worlds (no clusters and no
/// assigned BSP areas, such as [`etgold_physics::IbspCollisionWorld::empty`]) as open.
#[inline]
fn points_in_pvs(world: &dyn CollisionWorld, p1: Vec3, p2: Vec3) -> bool {
    if world.num_clusters() > 0 {
        return world.in_pvs(p1, p2);
    }
    let area1 = world.leaf_area(world.point_leafnum(p1));
    let area2 = world.leaf_area(world.point_leafnum(p2));
    if area1 >= 0 && area2 >= 0 {
        return world.in_pvs(p1, p2);
    }
    true
}

/// Returns `true` when `tr` impacted a see-through solid brush or surface (glass window, alpha
/// grate/fence, non-solid decorative brush) that must not block enemy LOS.
#[inline]
const fn is_translucent_hit(tr: &TraceResult) -> bool {
    (tr.contents & CONTENTS_TRANSLUCENT) != 0
        || (tr.surface_flags & LOS_TRANSLUCENT_SURFACE_FLAGS) != 0
}

/// Clamp a conservative padded sample offset from `anchor` against [`LOS_OPAQUE_MASK`] so neither
/// observer peek offsets nor padded target corners can ever poke *through* a solid wall.
fn clamp_sample_point(world: &dyn CollisionWorld, anchor: Vec3, desired: Vec3) -> Vec3 {
    if anchor.distance_squared(desired) <= 1e-4 {
        return anchor;
    }
    let tr = world.box_trace(anchor, desired, Vec3::ZERO, Vec3::ZERO, 0, LOS_OPAQUE_MASK);
    if tr.all_solid || tr.start_solid {
        return anchor;
    }
    if tr.fraction >= 1.0 {
        desired
    } else {
        // Pull back slightly from the wall face so follow-up rays remain on the anchor's side.
        anchor.lerp(desired, (tr.fraction * 0.9).clamp(0.0, 1.0))
    }
}

/// Return `true` if a zero-size opaque ray from `start` reaches `end` (`fraction >= 0.99`),
/// penetrating translucent/glass surfaces up to [`MAX_TRANSLUCENT_STEPS`] times while remaining
/// strictly blocked by opaque solid geometry (#71).
fn ray_reaches(world: &dyn CollisionWorld, start: Vec3, end: Vec3) -> bool {
    let delta = end - start;
    let total_dist = delta.length();
    if !total_dist.is_finite() {
        return false;
    }
    if total_dist <= 1e-4 {
        let tr = world.box_trace(start, end, Vec3::ZERO, Vec3::ZERO, 0, LOS_OPAQUE_MASK);
        return !tr.all_solid && !tr.start_solid && tr.fraction >= LOS_CLEAR_FRACTION;
    }

    let dir = delta / total_dist;
    let mut cur = start;

    for step in 0..=MAX_TRANSLUCENT_STEPS {
        let tr = world.box_trace(cur, end, Vec3::ZERO, Vec3::ZERO, 0, LOS_OPAQUE_MASK);
        if tr.all_solid {
            return false;
        }
        if step == 0 && tr.start_solid {
            return false;
        }
        if tr.fraction >= LOS_CLEAR_FRACTION {
            return true;
        }
        if step == MAX_TRANSLUCENT_STEPS || !is_translucent_hit(&tr) {
            return false;
        }

        // Advance just across the entry plane of the translucent brush along `dir` so the next
        // trace starts inside the glass pane (`start_solid = true`, `all_solid = false`), exits
        // it without clipping `fraction`, and still catches any opaque wall behind it.
        let denom = -dir.dot(tr.plane_normal);
        let advance = if denom > 1e-3 && tr.plane_normal.is_finite() {
            let dist_to_plane = tr.plane_normal.dot(tr.end_pos) - tr.plane_dist;
            ((dist_to_plane.max(0.0) + 0.25) / denom).clamp(0.5, 8.0)
        } else {
            0.5
        };

        let next = tr.end_pos + dir * advance;
        if (next - cur).dot(dir) <= 1e-3 {
            return false;
        }
        if (next - start).dot(dir) >= total_dist * LOS_CLEAR_FRACTION {
            return true;
        }
        cur = next;
    }

    false
}

/// Precomputed per-entity LOS target sample geometry built ONCE per tick (`O(N)`) (#71, #76).
///
/// Unpadded `center`, `head`, and `feet` are traced directly (never clamped from `center`, so
/// enemies peeking over window sills or visible under low gaps are never pulled behind cover).
/// Four horizontal padded silhouette corners and an optional velocity-ahead point are wall-clamped
/// once from `head` so padding cannot poke through solid walls.
#[derive(Debug, Clone, Copy, Default)]
struct PrecomputedTargetSamples {
    origin: Vec3,
    center: Vec3,
    head: Vec3,
    feet: Vec3,
    padded_corners: [Vec3; 4],
    vel_ahead: Option<Vec3>,
    valid: bool,
}

impl PrecomputedTargetSamples {
    fn compute(world: &dyn CollisionWorld, target: &TrackedEntity) -> Self {
        let origin = target.world_origin();
        if !origin.is_finite() {
            return Self::default();
        }
        let (lo, hi) = if target.mins.is_finite() && target.maxs.is_finite() {
            (target.mins.min(target.maxs), target.mins.max(target.maxs))
        } else {
            (Vec3::ZERO, Vec3::ZERO)
        };

        let center = origin + (lo + hi) * 0.5;
        let head = Vec3::new(center.x, center.y, origin.z + hi.z);
        let feet = Vec3::new(center.x, center.y, origin.z + lo.z);

        let min_x = origin.x + lo.x - ENEMY_LOS_PADDING;
        let max_x = origin.x + hi.x + ENEMY_LOS_PADDING;
        let min_y = origin.y + lo.y - ENEMY_LOS_PADDING;
        let max_y = origin.y + hi.y + ENEMY_LOS_PADDING;

        // Clamp horizontal padded corners from unpadded `head` so head-height silhouettes are
        // never pulled down behind waist-high cover while still respecting solid side walls.
        let padded_corners = [
            clamp_sample_point(world, head, Vec3::new(min_x, min_y, head.z)),
            clamp_sample_point(world, head, Vec3::new(max_x, min_y, head.z)),
            clamp_sample_point(world, head, Vec3::new(min_x, max_y, head.z)),
            clamp_sample_point(world, head, Vec3::new(max_x, max_y, head.z)),
        ];

        let vel = target.world_velocity();
        let vel_ahead = if vel.length_squared() > 1.0 {
            let offset = (vel * PEEK_LATENCY_SECS).clamp_length_max(MAX_PEEK_VEL_OFFSET);
            let clamped = clamp_sample_point(world, head, head + offset);
            (clamped.distance_squared(head) > 1.0).then_some(clamped)
        } else {
            None
        };

        Self {
            origin,
            center,
            head,
            feet,
            padded_corners,
            vel_ahead,
            valid: true,
        }
    }
}

/// Precomputed per-observer wall-clamped peek origins built ONCE per tick (`O(M)`) (#76).
#[derive(Debug, Clone, Copy, Default)]
struct PrecomputedObserverPeeks {
    eye: Vec3,
    vel_eye: Option<Vec3>,
    /// Pre-clamped cardinal lateral peek origins `[+X, -X, +Y, -Y]`.
    cardinal_peeks: [Option<Vec3>; 4],
    valid: bool,
}

impl PrecomputedObserverPeeks {
    fn compute(world: &dyn CollisionWorld, observer: &ObserverView) -> Self {
        let eye = observer.eye_origin;
        if !eye.is_finite() {
            return Self::default();
        }

        let vel_eye = if observer.velocity.is_finite() && observer.velocity.length_squared() > 1.0 {
            let vel_offset =
                (observer.velocity * PEEK_LATENCY_SECS).clamp_length_max(MAX_PEEK_VEL_OFFSET);
            let clamped = clamp_sample_point(world, eye, eye + vel_offset);
            (clamped.distance_squared(eye) > 1.0).then_some(clamped)
        } else {
            None
        };

        let dirs = [Vec3::X, Vec3::NEG_X, Vec3::Y, Vec3::NEG_Y];
        let mut cardinal_peeks = [None; 4];
        for (i, dir) in dirs.into_iter().enumerate() {
            let desired = eye + dir * LATERAL_PEEK_OFFSET;
            let clamped = clamp_sample_point(world, eye, desired);
            if clamped.distance_squared(eye) > 1.0 {
                cardinal_peeks[i] = Some(clamped);
            }
        }

        Self {
            eye,
            vel_eye,
            cardinal_peeks,
            valid: true,
        }
    }

    /// Return the two pre-clamped lateral peek origins most perpendicular to the horizontal
    /// sightline toward `target_center`.
    #[inline]
    fn perpendicular_peeks(&self, target_center: Vec3) -> [Option<Vec3>; 2] {
        let dx = (target_center.x - self.eye.x).abs();
        let dy = (target_center.y - self.eye.y).abs();
        if dx >= dy {
            [self.cardinal_peeks[2], self.cardinal_peeks[3]]
        } else {
            [self.cardinal_peeks[0], self.cardinal_peeks[1]]
        }
    }
}

/// Lock-free upper-triangular per-tick symmetric eye-to-eye ray cache (`0` = unknown, `1` = clear,
/// `2` = blocked) (#76).
///
/// Rays are always traced in the canonical direction `eye[lo] -> eye[hi]` (`lo < hi`) so results
/// are 100% deterministic across sequential and parallel evaluation regardless of scheduling order.
#[derive(Debug, Default)]
struct SymmetricRayCache {
    dim: usize,
    slots: Vec<AtomicU8>,
}

impl SymmetricRayCache {
    fn reset(&mut self, observer_count: usize) {
        if !(2..=MAX_SYMMETRIC_CACHE_OBSERVERS).contains(&observer_count) {
            self.dim = 0;
            return;
        }
        let needed = observer_count * (observer_count - 1) / 2;
        if self.slots.len() < needed {
            self.slots.resize_with(needed, || AtomicU8::new(0));
        }
        for slot in &mut self.slots[..needed] {
            *slot.get_mut() = 0;
        }
        self.dim = observer_count;
    }

    #[inline]
    fn slot_index(&self, a: usize, b: usize) -> Option<(usize, usize, usize)> {
        if a == b || a >= self.dim || b >= self.dim {
            return None;
        }
        let (lo, hi) = if a < b { (a, b) } else { (b, a) };
        let idx = lo * (2 * self.dim - lo - 1) / 2 + (hi - lo - 1);
        Some((lo, hi, idx))
    }

    /// Test the canonical symmetric ray `eye[lo] -> eye[hi]`, reusing any cached verdict written
    /// by the twin observer on the same tick.
    #[inline]
    fn test_eye_pair(
        &self,
        world: &dyn CollisionWorld,
        a: usize,
        b: usize,
        observer_peeks: &[PrecomputedObserverPeeks],
    ) -> Option<bool> {
        let (lo, hi, idx) = self.slot_index(a, b)?;
        let eye_lo = observer_peeks.get(lo)?.eye;
        let eye_hi = observer_peeks.get(hi)?.eye;
        if !eye_lo.is_finite() || !eye_hi.is_finite() {
            return None;
        }
        let cached = self.slots[idx].load(Ordering::Relaxed);
        if cached != 0 {
            return Some(cached == 1);
        }
        let clear = ray_reaches(world, eye_lo, eye_hi);
        self.slots[idx].store(if clear { 1 } else { 2 }, Ordering::Relaxed);
        Some(clear)
    }
}

/// Shared read-only precomputed per-tick LOS context passed to all worker threads (#76).
struct TickContext<'a> {
    target_samples: &'a [PrecomputedTargetSamples],
    observer_peeks: &'a [PrecomputedObserverPeeks],
    /// Maps `entity_slice_idx -> observer_idx` (`u32::MAX` if not an observer in this batch or if
    /// the observer's eye lies outside the entity's hull).
    entity_to_observer: &'a [u32],
    sym_cache: &'a SymmetricRayCache,
}

/// Evaluate conservative enemy LOS using precomputed `O(N)` target samples, precomputed `O(M)`
/// observer peeks, optional symmetric eye-to-eye ray caching, and at most 12 rays worst-case
/// (#71, #76).
fn is_enemy_visible_precomputed(
    world: &dyn CollisionWorld,
    observer_peeks: &PrecomputedObserverPeeks,
    target_samples: &PrecomputedTargetSamples,
    sym_eye_clear: Option<bool>,
    other_eye: Option<Vec3>,
) -> bool {
    if !observer_peeks.valid || !target_samples.valid {
        return false;
    }

    let eye = observer_peeks.eye;
    if !points_in_pvs(world, eye, target_samples.origin)
        && !points_in_pvs(world, eye, target_samples.center)
    {
        return false;
    }

    // 1. Symmetric eye-to-eye fast path (shared across opposing pairs -> 0 traces on twin).
    if sym_eye_clear == Some(true) {
        return true;
    }

    // 2. Direct unpadded center ray.
    if ray_reaches(world, eye, target_samples.center) {
        return true;
    }

    // 3. Direct unpadded head ray (never clamped from center; skips if coincident with center or
    //    with an already-tested symmetric `other_eye`).
    let head_distinct_from_center =
        target_samples.head.distance_squared(target_samples.center) > 1e-2;
    let head_already_tested_sym = sym_eye_clear.is_some()
        && other_eye.is_some_and(|oe| oe.distance_squared(target_samples.head) <= 1.0);
    if head_distinct_from_center
        && !head_already_tested_sym
        && ray_reaches(world, eye, target_samples.head)
    {
        return true;
    }

    // 4. Direct unpadded feet ray (never clamped from center).
    if target_samples.feet.distance_squared(target_samples.center) > 1e-2
        && ray_reaches(world, eye, target_samples.feet)
    {
        return true;
    }

    // 5. Four pre-clamped horizontal padded silhouette corners.
    for &corner in &target_samples.padded_corners {
        if corner.distance_squared(target_samples.head) > 1e-2 && ray_reaches(world, eye, corner) {
            return true;
        }
    }

    // 6. Optional target velocity-ahead sample (for fast corner-peeking targets).
    if let Some(vel_pt) = target_samples.vel_ahead
        && ray_reaches(world, eye, vel_pt)
    {
        return true;
    }

    // 7. Optional observer velocity-ahead peek toward target head (or center).
    let primary_peek_target = if head_distinct_from_center {
        target_samples.head
    } else {
        target_samples.center
    };
    if let Some(vel_eye) = observer_peeks.vel_eye
        && ray_reaches(world, vel_eye, primary_peek_target)
    {
        return true;
    }

    // 8. Two pre-clamped perpendicular lateral observer peeks toward target head.
    for peek_eye in observer_peeks
        .perpendicular_peeks(target_samples.center)
        .into_iter()
        .flatten()
    {
        if ray_reaches(world, peek_eye, primary_peek_target) {
            return true;
        }
    }

    false
}

/// Conservative anti-wallhack visibility test for snapshot filtering.
///
/// - Allies and non-enemy neutral entities bypass enemy LOS hiding (returning `true`; callers still
///   apply distance and PVS culling).
/// - Enemy players/vehicles are tested against PVS first and then traced with conservative sample
///   rays from `observer.eye_origin` (plus wall-clamped velocity/lateral peek offsets) directly to
///   unpadded `center`, `head`, `feet`, four wall-clamped padded silhouette corners, and optional
///   velocity-ahead samples against [`LOS_OPAQUE_MASK`] (penetrating translucent/glass surfaces).
/// - If **any** sample ray reaches the target (`fraction >= 0.99`), returns `true`. Otherwise
///   returns `false` so occluded enemies are never leaked in snapshots.
#[must_use]
pub fn is_enemy_visible(
    world: &dyn CollisionWorld,
    observer: &ObserverView,
    target: &TrackedEntity,
) -> bool {
    if (!target.is_player && !target.is_vehicle) || !observer.team.is_enemy_of(target.team) {
        return true;
    }

    let target_origin = target.world_origin();
    if !observer.eye_origin.is_finite() || !target_origin.is_finite() {
        return false;
    }

    let (lo, hi) = if target.mins.is_finite() && target.maxs.is_finite() {
        (target.mins.min(target.maxs), target.mins.max(target.maxs))
    } else {
        (Vec3::ZERO, Vec3::ZERO)
    };
    let center = target_origin + (lo + hi) * 0.5;
    if !points_in_pvs(world, observer.eye_origin, target_origin)
        && !points_in_pvs(world, observer.eye_origin, center)
    {
        return false;
    }

    // Fast path: direct center ray avoids precomputing clamp traces on open sightlines.
    if ray_reaches(world, observer.eye_origin, center) {
        return true;
    }

    let head = Vec3::new(center.x, center.y, target_origin.z + hi.z);
    if head.distance_squared(center) > 1e-2 && ray_reaches(world, observer.eye_origin, head) {
        return true;
    }

    let feet = Vec3::new(center.x, center.y, target_origin.z + lo.z);
    if feet.distance_squared(center) > 1e-2 && ray_reaches(world, observer.eye_origin, feet) {
        return true;
    }

    let target_samples = PrecomputedTargetSamples::compute(world, target);
    let observer_peeks = PrecomputedObserverPeeks::compute(world, observer);

    for &corner in &target_samples.padded_corners {
        if corner.distance_squared(target_samples.head) > 1e-2
            && ray_reaches(world, observer_peeks.eye, corner)
        {
            return true;
        }
    }

    if let Some(vel_pt) = target_samples.vel_ahead
        && ray_reaches(world, observer_peeks.eye, vel_pt)
    {
        return true;
    }

    let primary_peek_target = if head.distance_squared(center) > 1e-2 {
        target_samples.head
    } else {
        target_samples.center
    };
    if let Some(vel_eye) = observer_peeks.vel_eye
        && ray_reaches(world, vel_eye, primary_peek_target)
    {
        return true;
    }

    for peek_eye in observer_peeks
        .perpendicular_peeks(target_samples.center)
        .into_iter()
        .flatten()
    {
        if ray_reaches(world, peek_eye, primary_peek_target) {
            return true;
        }
    }

    false
}

/// Quantize an out-of-sight sound origin onto a coarse [`COARSE_SOUND_QUANT_STEP`] grid so
/// clients can hear approximate sound location without aiming through walls.
#[must_use]
pub fn quantize_out_of_sight_sound_origin(origin: Vec3) -> Vec3 {
    if !origin.is_finite() {
        return Vec3::ZERO;
    }
    let snap = |v: f32| {
        let q = (v / COARSE_SOUND_QUANT_STEP).round() * COARSE_SOUND_QUANT_STEP;
        if q == 0.0 { 0.0 } else { q }
    };
    Vec3::new(snap(origin.x), snap(origin.y), snap(origin.z))
}

/// Route a spatial sound event at `raw_origin` from `source_entity_num` for an observer whose
/// currently visible/relevant entity numbers are `visible_entity_nums` (sorted ascending, e.g.
/// [`InterestResult::relevant_entity_nums`] or [`ClientInterestState::visible_enemies`]) (#71).
#[must_use]
pub fn route_sound_origin_for_observer(
    source_entity_num: i32,
    raw_origin: Vec3,
    visible_entity_nums: &[i32],
) -> QuantizedSoundOrigin {
    let in_los = visible_entity_nums
        .binary_search(&source_entity_num)
        .is_ok();
    let origin = if in_los {
        if raw_origin.is_finite() {
            raw_origin
        } else {
            Vec3::ZERO
        }
    } else {
        quantize_out_of_sight_sound_origin(raw_origin)
    };
    QuantizedSoundOrigin {
        source_entity_num,
        origin,
        in_line_of_sight: in_los,
    }
}

/// Compute the per-tick priority increment for an entity at Euclidean `distance`.
///
/// - Entities within [`NEAR_ENTITY_DISTANCE`] yield `>= 1.0` so they emit every tick (20 Hz).
/// - Entities near or beyond [`FAR_ENTITY_DISTANCE`] yield `~0.125–0.16`, emitting every 4–10
///   ticks (2–5 Hz).
/// - Visible enemy players receive a threat priority boost so they outrank non-threat entities
///   when competing for the MTU byte budget.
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
            base * 1.25
        }
    } else if is_player {
        if distance <= NEAR_ENTITY_DISTANCE {
            base + 0.5
        } else {
            base * 1.1
        }
    } else {
        base
    }
}

/// Generation-stamped O(1) mark table reused across observers without zeroing or allocating.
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
/// `HashSet<i32>` and temporary `Vec` heap allocations on the hot interest-management path (#76).
struct WorkerScratch {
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
    fn new() -> Self {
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

/// Core relevancy, LOS, exposed-occupant, and priority-accumulation pass writing candidates into
/// `scratch` with zero `HashSet` allocations.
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
        scratch.begin_observer(entities.len());
        return;
    }

    scratch.begin_observer(entities.len());
    grid.query_radius(
        observer.eye_origin,
        observer.view_distance,
        &mut scratch.candidate_indices,
    );
    // Broadcast entities beyond the view radius join the candidates (the few in range were
    // already returned by the grid query).
    for (idx, entity) in entities.iter().enumerate() {
        if entity.broadcast
            && observer.eye_origin.distance(entity.world_origin()) > observer.view_distance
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
        let origin = entity.world_origin();
        if !origin.is_finite() {
            continue;
        }
        let dist = observer.eye_origin.distance(origin);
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
                is_enemy_visible_precomputed(
                    world,
                    &ctx.observer_peeks[obs_i],
                    &ctx.target_samples[idx],
                    sym_clear,
                    other_eye,
                )
            } else {
                // Standalone single-observer path: lazily compute observer peeks once.
                let target_samples = PrecomputedTargetSamples::compute(world, entity);
                let obs_peeks = local_obs_peeks
                    .get_or_insert_with(|| PrecomputedObserverPeeks::compute(world, observer));
                is_enemy_visible_precomputed(world, obs_peeks, &target_samples, None, None)
            };

            if !visible {
                interest_state.record_occluded_los(
                    entity.state.number,
                    observer.eye_origin,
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
            if !points_in_pvs(world, observer.eye_origin, origin)
                && !points_in_pvs(world, observer.eye_origin, center)
            {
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

        if scratch.relevant_marks.mark(idx) {
            scratch.relevant_nums.push(entity.state.number);
        }
        let inc =
            entity_priority_increment(dist, entity.is_player || entity.is_vehicle, is_enemy_target);
        let acc = interest_state
            .priority_accumulator
            .entry(entity.state.number)
            .or_insert(0.0);
        *acc = (*acc + inc).min(MAX_ACCUMULATED_PRIORITY);
        let score = *acc;

        if score >= PRIORITY_SEND_THRESHOLD {
            scratch.eligible.push((score, idx, is_enemy_target));
        }
    }

    // Guarantee exposed occupants of any visible vehicle are included in `O(1)` per occupant
    // without scanning the full `entities` slice (plan §7b.3, issues #58, #76).
    for &occ_idx in &scratch.forced_exposed_indices {
        if scratch.relevant_marks.is_marked(occ_idx) {
            continue;
        }
        let entity = &entities[occ_idx];
        let num = entity.state.number;
        let origin = entity.world_origin();
        if !origin.is_finite() {
            continue;
        }
        let is_enemy = observer.team.is_enemy_of(entity.team);
        if is_enemy {
            interest_state.occluded_los_cache.remove(&num);
            if scratch.enemy_visible_marks.mark(occ_idx) {
                scratch.all_visible_enemy_indices.push(occ_idx);
            }
        }
        if scratch.relevant_marks.mark(occ_idx) {
            scratch.relevant_nums.push(num);
        }
        let dist = observer.eye_origin.distance(origin);
        let inc = entity_priority_increment(dist, true, is_enemy).max(PRIORITY_SEND_THRESHOLD);
        let acc = interest_state
            .priority_accumulator
            .entry(num)
            .or_insert(0.0);
        *acc = (*acc + inc).clamp(PRIORITY_SEND_THRESHOLD, MAX_ACCUMULATED_PRIORITY);
        scratch.eligible.push((*acc, occ_idx, is_enemy));
    }

    // Prune entities that left range, PVS, or visibility using O(1) lookup + generation stamp.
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

    // Highest accumulated priority first; deterministic tie-break on ascending entity number.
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

/// Evaluate an observer with precomputed context and fixed/estimated `observer.byte_budget`,
/// returning an [`InterestResult`] that cleanly separates relevancy from update selection (#71).
#[allow(clippy::too_many_arguments)]
fn evaluate_observer_with_context(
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

    updated_entities.sort_by_key(|state| state.number);
    visible_enemies.sort_unstable();
    visible_enemies.dedup();

    // Collect relevant enemies that passed LOS but were deferred (priority < 1.0 or budget cap).
    let mut deferred_visible_enemies = Vec::new();
    for &idx in &scratch.all_visible_enemy_indices {
        let num = entities[idx].state.number;
        if visible_enemies.binary_search(&num).is_err() {
            deferred_visible_enemies.push(num);
        }
    }
    deferred_visible_enemies.sort_unstable();
    deferred_visible_enemies.dedup();

    // Record ONLY enemies actually emitted into `interest_state.visible_enemies` (#71).
    interest_state.set_visible_enemies(&visible_enemies);

    InterestResult {
        updated_entities,
        relevant_entity_nums: scratch.relevant_nums.clone(),
        visible_enemies,
        deferred_visible_enemies,
        estimated_bytes_used: used_bytes,
    }
}

/// Evaluate an observer using **exact** Protocol 84 wire-byte measurement (`write_delta_entity`)
/// against a dynamic remaining MTU byte budget and immediately assemble the carry-forward
/// `Snapshot.entities` vector (#71, #76).
#[allow(clippy::too_many_arguments)]
fn evaluate_observer_with_dynamic_mtu_inner(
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

    // Account for removal records that `write_snapshot` will emit for entities leaving relevancy.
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

    let mut updated_entities = Vec::with_capacity(scratch.eligible.len().min(budget.max_entities));
    let mut emitted_enemies = Vec::new();

    for &(_score, idx, is_enemy) in &scratch.eligible {
        if updated_entities.len() >= budget.max_entities {
            break;
        }
        let entity = &entities[idx];
        let num = entity.state.number;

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
        if let Some(acc) = interest_state.priority_accumulator.get_mut(&num) {
            *acc = 0.0;
        }
        if is_enemy {
            emitted_enemies.push(num);
        }
    }

    updated_entities.sort_by_key(|e| e.number);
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
    assembled
}

/// Select relevant, visible entities for `observer` in descending priority order up to
/// `observer.byte_budget`, returning `(sorted_entities, visible_enemy_nums)`.
///
/// - Returned `EntityState` records are sorted by ascending `entity.number` (matching Protocol 84
///   snapshot ordering).
/// - Returned `visible_enemy_nums` are sorted ascending, deduplicated, include ONLY enemies
///   actually emitted into `sorted_entities`, and are mirrored into
///   `interest_state.visible_enemies`.
/// - Occluded enemy players are strictly excluded from both returned vectors and from the priority
///   accumulator.
///
/// For Protocol 84 carry-forward semantics (preventing entity blinking for far/throttled entities)
/// or exact dynamic MTU wire-byte packing, prefer [`evaluate_observer_interest`],
/// [`select_entities_with_dynamic_mtu`], or [`InterestEngine`].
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
/// separating relevancy from update selection for Protocol 84 carry-forward assembly (#71).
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
/// measurement (`write_delta_entity`) against `budget.remaining_bytes` (from live
/// [`MsgWriter::len()`]) and return the carry-forward assembled [`AssembledSnapshotEntities`]
/// (#71, #76).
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
/// [`Drop`] shutdown (#76).
///
/// Keeping OS threads alive across server ticks avoids per-tick thread spawn overhead and keeps
/// physics thread-local check-count arrays (`TRACE_CHECK_COUNTS` / `EGW_CHECK_COUNTS`) and
/// per-worker [`WorkerScratch`] buffers permanently hot.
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

/// Per-batch work-stealing job context for [`InterestEngine::evaluate_batch`].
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

/// Per-batch work-stealing job context for [`InterestEngine::evaluate_batch_with_mtu`].
struct BatchMtuEvalJob<'a> {
    next_observer: AtomicUsize,
    count: usize,
    world: &'a dyn CollisionWorld,
    grid: &'a SpatialGrid,
    entities: &'a [TrackedEntity],
    observers: &'a [ObserverView],
    budgets: &'a [DynamicMtuBudget<'a>],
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
                let recycled = std::mem::take(&mut result_slot.entities);
                *result_slot = evaluate_observer_with_dynamic_mtu_inner(
                    job.world,
                    job.grid,
                    job.entities,
                    &job.observers[idx],
                    Some(idx),
                    state,
                    &job.budgets[idx],
                    Some(job.tick_ctx),
                    scratch,
                    recycled,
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

/// Reusable per-tick precomputation storage owned by [`InterestEngine`] (kept disjoint from
/// `grid` and `pool` so internal methods borrow `&self.grid` alongside `&mut self.precompute`
/// safely with zero raw-pointer aliasing).
#[derive(Debug, Default)]
struct TickPrecomputeBuffers {
    target_samples: Vec<PrecomputedTargetSamples>,
    observer_peeks: Vec<PrecomputedObserverPeeks>,
    entity_to_observer: Vec<u32>,
    sym_cache: SymmetricRayCache,
}

impl TickPrecomputeBuffers {
    fn prepare(
        &mut self,
        world: &dyn CollisionWorld,
        grid: &SpatialGrid,
        entities: &[TrackedEntity],
        observers: &[ObserverView],
    ) {
        self.target_samples.clear();
        self.target_samples.reserve(entities.len());
        for entity in entities {
            if entity.is_player || entity.is_vehicle {
                self.target_samples
                    .push(PrecomputedTargetSamples::compute(world, entity));
            } else {
                self.target_samples
                    .push(PrecomputedTargetSamples::default());
            }
        }

        self.observer_peeks.clear();
        self.observer_peeks.reserve(observers.len());
        for obs in observers {
            self.observer_peeks
                .push(PrecomputedObserverPeeks::compute(world, obs));
        }

        self.entity_to_observer.clear();
        self.entity_to_observer.resize(entities.len(), u32::MAX);
        for (obs_idx, obs) in observers.iter().enumerate() {
            if let Some(ent_idx) = grid.entity_index(obs.client_num)
                && let Some(entity) = entities.get(ent_idx)
                && entity.state.number == obs.client_num
                && entity.is_player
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
            target_samples: &self.target_samples,
            observer_peeks: &self.observer_peeks,
            entity_to_observer: &self.entity_to_observer,
            sym_cache: &self.sym_cache,
        }
    }
}

/// Stateful, zero-allocation-per-tick server interest management engine combining a reusable CSR
/// [`SpatialGrid`], persistent [`InterestWorkerPool`], `O(N)` precomputed LOS target/peek buffers,
/// and lock-free symmetric eye-to-eye ray caching (#71, #76).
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

    /// Borrow the engine's persistent [`InterestWorkerPool`].
    #[must_use]
    pub const fn worker_pool(&self) -> &InterestWorkerPool {
        &self.pool
    }

    /// Rebuild the internal CSR spatial grid and `O(1)` entity lookup table for this tick.
    pub fn rebuild_grid(&mut self, entities: &[TrackedEntity]) {
        self.grid.rebuild(entities);
    }

    /// Evaluate interest management for `observers` and their corresponding `states` using the
    /// engine's internal [`SpatialGrid`] (call [`Self::rebuild_grid`] once per tick first).
    ///
    /// Returns [`InterestResult`] in exact `observers` index order, even if a worker encounters a
    /// panic on a single observer (#71, #76).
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

    /// Evaluate interest management AND exact dynamic Protocol 84 MTU carry-forward packing for a
    /// batch of `observers` using the engine's internal [`SpatialGrid`] and persistent worker pool
    /// (#71, #76).
    pub fn evaluate_batch_with_mtu(
        &mut self,
        world: &dyn CollisionWorld,
        entities: &[TrackedEntity],
        observers: &[ObserverView],
        budgets: &[DynamicMtuBudget<'_>],
        states: &mut [ClientInterestState],
    ) -> Vec<AssembledSnapshotEntities> {
        let count = observers.len().min(states.len()).min(budgets.len());
        let mut results = vec![AssembledSnapshotEntities::default(); count];
        self.evaluate_batch_with_mtu_into(
            world,
            entities,
            observers,
            budgets,
            states,
            &mut results,
        );
        results
    }

    /// Evaluate interest management AND exact dynamic Protocol 84 MTU carry-forward packing into
    /// caller-provided `out` slots, reusing any pre-allocated `out[i].entities` capacity recycled
    /// from the client snapshot ring (#78).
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
            states,
            out,
        );
    }

    /// Evaluate dynamic-MTU carry-forward interest management against an externally supplied
    /// `grid`.
    pub fn evaluate_batch_with_grid_and_mtu(
        &mut self,
        world: &dyn CollisionWorld,
        grid: &SpatialGrid,
        entities: &[TrackedEntity],
        observers: &[ObserverView],
        budgets: &[DynamicMtuBudget<'_>],
        states: &mut [ClientInterestState],
    ) -> Vec<AssembledSnapshotEntities> {
        let count = observers.len().min(states.len()).min(budgets.len());
        let mut results = vec![AssembledSnapshotEntities::default(); count];
        evaluate_batch_with_mtu_into_inner(
            &mut self.pool,
            &mut self.precompute,
            world,
            grid,
            entities,
            observers,
            budgets,
            states,
            &mut results,
        );
        results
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

    precompute.prepare(world, grid, entities, &observers[..count]);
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

    precompute.prepare(world, grid, entities, &observers[..count]);
    let tick_ctx = precompute.as_context();

    if count <= PARALLEL_OBSERVER_THRESHOLD || pool.background_worker_count() == 0 {
        for idx in 0..count {
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let recycled = std::mem::take(&mut results[idx].entities);
                results[idx] = evaluate_observer_with_dynamic_mtu_inner(
                    world,
                    grid,
                    entities,
                    &observers[idx],
                    Some(idx),
                    &mut states[idx],
                    &budgets[idx],
                    Some(&tick_ctx),
                    &mut pool.caller_scratch,
                    recycled,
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
        observers: &observers[..count],
        budgets: &budgets[..count],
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

/// Process-global reusable persistent engine backing the stateless [`evaluate_interest_parallel`]
/// convenience entry point so repeated calls never spawn fresh OS threads per tick (#76).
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
/// parallel using a persistent worker thread pool with dynamic small-batch work stealing (#71,
/// #76).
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspMap, BspModel,
        BspNode, BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };
    use etgold_net::{
        EntityState, FRAGMENT_SIZE, InlineAreaMask, MsgReader, MsgWriter, PlayerState,
        ProtocolProfile, Snapshot, parse_packet_entities, write_snapshot,
    };
    use etgold_physics::{
        CONTENTS_SOLID, CONTENTS_TRANSLUCENT, CollisionWorld, IbspCollisionWorld, LinkedEntity,
        SURF_GLASS, TraceResult,
    };
    use glam::Vec3;

    use super::{
        COARSE_SOUND_QUANT_STEP, ClientInterestState, DEFAULT_CELL_SIZE, DEFAULT_MTU_PAYLOAD_LIMIT,
        DEFAULT_MTU_TRAILER_RESERVE, DEFAULT_SNAPSHOT_MTU_BUDGET, DynamicMtuBudget, EntityTeam,
        InterestEngine, InterestWorkerPool, ObserverView, SpatialGrid, TEMPORAL_LOS_TTL_TICKS,
        TrackedEntity, evaluate_interest_parallel, evaluate_observer_interest, is_enemy_visible,
        quantize_out_of_sight_sound_origin, remaining_mtu_budget, select_entities_for_observer,
        select_entities_with_dynamic_mtu,
    };

    const PLAYER_MINS: Vec3 = Vec3::new(-15.0, -15.0, -24.0);
    const PLAYER_MAXS: Vec3 = Vec3::new(15.0, 15.0, 48.0);

    fn make_entity(
        number: i32,
        pos: Vec3,
        team: EntityTeam,
        is_player: bool,
        wire_bytes: usize,
    ) -> TrackedEntity {
        let mut state = EntityState {
            number,
            ..EntityState::default()
        };
        state.pos.tr_base = pos;
        TrackedEntity {
            state,
            team,
            is_player,
            mins: PLAYER_MINS,
            maxs: PLAYER_MAXS,
            estimated_wire_bytes: wire_bytes,
            is_vehicle: false,
            vehicle_exposed_occupants: Vec::new(),
            single_client: None,
            broadcast: false,
        }
    }

    fn make_axial_box_brush(
        planes: &mut Vec<BspPlane>,
        brush_sides: &mut Vec<BspBrushSide>,
        brushes: &mut Vec<BspBrush>,
        mins: Vec3,
        maxs: Vec3,
        shader_num: i32,
    ) -> i32 {
        let first_side = brush_sides.len() as i32;
        let faces = [
            (Vec3::X, maxs.x),
            (-Vec3::X, -mins.x),
            (Vec3::Y, maxs.y),
            (-Vec3::Y, -mins.y),
            (Vec3::Z, maxs.z),
            (-Vec3::Z, -mins.z),
        ];
        for (normal, dist) in faces {
            let plane_num = planes.len() as i32;
            planes.push(BspPlane { normal, dist });
            brush_sides.push(BspBrushSide {
                plane_num,
                shader_num,
            });
        }
        let brush_idx = brushes.len() as i32;
        brushes.push(BspBrush {
            first_side,
            num_sides: 6,
            shader_num,
        });
        brush_idx
    }

    /// Build a real IBSP v47 collision world from a list of `(mins, maxs, surface_flags,
    /// content_flags)` axial brushes.
    fn make_box_brushes_world(box_defs: &[(Vec3, Vec3, u32, u32)]) -> IbspCollisionWorld {
        let mut shaders = Vec::with_capacity(box_defs.len());
        let mut planes = vec![BspPlane {
            normal: Vec3::X,
            dist: 0.0,
        }];
        let mut brush_sides = Vec::new();
        let mut brushes = Vec::new();
        let mut leaf_brushes = Vec::new();

        for (i, &(mins, maxs, surface_flags, content_flags)) in box_defs.iter().enumerate() {
            shaders.push(BspShader {
                name: format!("textures/test/brush_{i}"),
                surface_flags: surface_flags as i32,
                content_flags: content_flags as i32,
            });
            let brush = make_axial_box_brush(
                &mut planes,
                &mut brush_sides,
                &mut brushes,
                mins,
                maxs,
                i as i32,
            );
            leaf_brushes.push(brush);
        }

        let nodes = vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-1024, -1024, -1024],
            maxs: [1024, 1024, 1024],
        }];
        let num_lb = leaf_brushes.len() as i32;
        let leaves = vec![
            BspLeaf {
                cluster: 0,
                area: 0,
                mins: [0, -1024, -1024],
                maxs: [1024, 1024, 1024],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: num_lb,
            },
            BspLeaf {
                cluster: 0,
                area: 0,
                mins: [-1024, -1024, -1024],
                maxs: [0, 1024, 1024],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: num_lb,
            },
        ];
        let models = vec![BspModel {
            mins: Vec3::new(-1024.0, -1024.0, -1024.0),
            maxs: Vec3::new(1024.0, 1024.0, 1024.0),
            first_face: 0,
            num_faces: 0,
            first_brush: 0,
            num_brushes: num_lb,
        }];

        let bsp = BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders,
            planes,
            nodes,
            leaves,
            leaf_faces: Vec::new(),
            leaf_brushes,
            models,
            brushes,
            brush_sides,
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        };

        IbspCollisionWorld::from_bsp(&bsp, "")
    }

    /// Build a real IBSP v47 collision world containing a tall, wide solid opaque wall spanning
    /// `x in [-32, 32]`, `y in [-512, 512]`, `z in [-512, 512]`.
    fn make_wall_world() -> IbspCollisionWorld {
        make_box_brushes_world(&[(
            Vec3::new(-32.0, -512.0, -512.0),
            Vec3::new(32.0, 512.0, 512.0),
            0,
            CONTENTS_SOLID,
        )])
    }

    /// Wrapper around [`IbspCollisionWorld`] that counts `box_trace` invocations and optionally
    /// panics when a trace starts near `panic_origin` (for testing ray budgets, caching, and
    /// worker panic resilience).
    struct InstrumentedWorld<'a> {
        inner: &'a IbspCollisionWorld,
        trace_count: AtomicUsize,
        panic_origin: Option<Vec3>,
    }

    impl<'a> InstrumentedWorld<'a> {
        fn new(inner: &'a IbspCollisionWorld) -> Self {
            Self {
                inner,
                trace_count: AtomicUsize::new(0),
                panic_origin: None,
            }
        }

        fn with_panic_at(inner: &'a IbspCollisionWorld, panic_origin: Vec3) -> Self {
            Self {
                inner,
                trace_count: AtomicUsize::new(0),
                panic_origin: Some(panic_origin),
            }
        }

        fn take_trace_count(&self) -> usize {
            self.trace_count.swap(0, Ordering::SeqCst)
        }
    }

    impl CollisionWorld for InstrumentedWorld<'_> {
        fn box_trace(
            &self,
            start: Vec3,
            end: Vec3,
            mins: Vec3,
            maxs: Vec3,
            model_idx: usize,
            content_mask: u32,
        ) -> TraceResult {
            if let Some(target) = self.panic_origin {
                // Only panic on observer-to-target center rays (end.z < 30.0) so precompute
                // cardinal clamp rays and canonical eye-to-eye rays (end.z == 40.0) stay intact.
                assert!(
                    !(start.distance_squared(target) <= 4.0 && end.z < 30.0),
                    "injected worker panic at {target:?}"
                );
            }
            self.trace_count.fetch_add(1, Ordering::Relaxed);
            self.inner
                .box_trace(start, end, mins, maxs, model_idx, content_mask)
        }

        fn capsule_trace(
            &self,
            start: Vec3,
            end: Vec3,
            mins: Vec3,
            maxs: Vec3,
            model_idx: usize,
            content_mask: u32,
        ) -> TraceResult {
            self.inner
                .capsule_trace(start, end, mins, maxs, model_idx, content_mask)
        }

        fn transformed_box_trace(
            &self,
            start: Vec3,
            end: Vec3,
            mins: Vec3,
            maxs: Vec3,
            model_idx: usize,
            content_mask: u32,
            origin: Vec3,
            angles_deg: Vec3,
        ) -> TraceResult {
            self.inner.transformed_box_trace(
                start,
                end,
                mins,
                maxs,
                model_idx,
                content_mask,
                origin,
                angles_deg,
            )
        }

        fn transformed_capsule_trace(
            &self,
            start: Vec3,
            end: Vec3,
            mins: Vec3,
            maxs: Vec3,
            model_idx: usize,
            content_mask: u32,
            origin: Vec3,
            angles_deg: Vec3,
        ) -> TraceResult {
            self.inner.transformed_capsule_trace(
                start,
                end,
                mins,
                maxs,
                model_idx,
                content_mask,
                origin,
                angles_deg,
            )
        }

        fn point_contents(&self, point: Vec3, model_idx: usize) -> u32 {
            self.inner.point_contents(point, model_idx)
        }

        fn transformed_point_contents(
            &self,
            point: Vec3,
            model_idx: usize,
            origin: Vec3,
            angles_deg: Vec3,
        ) -> u32 {
            self.inner
                .transformed_point_contents(point, model_idx, origin, angles_deg)
        }

        fn num_inline_models(&self) -> usize {
            self.inner.num_inline_models()
        }

        fn inline_model_bounds(&self, model_idx: usize) -> Option<(Vec3, Vec3)> {
            self.inner.inline_model_bounds(model_idx)
        }

        fn entity_string(&self) -> &str {
            self.inner.entity_string()
        }

        fn point_leafnum(&self, point: Vec3) -> usize {
            self.inner.point_leafnum(point)
        }

        fn box_leafnums(&self, mins: Vec3, maxs: Vec3, max_leaves: usize) -> Vec<usize> {
            self.inner.box_leafnums(mins, maxs, max_leaves)
        }

        fn leaf_cluster(&self, leaf_num: usize) -> i32 {
            self.inner.leaf_cluster(leaf_num)
        }

        fn leaf_area(&self, leaf_num: usize) -> i32 {
            self.inner.leaf_area(leaf_num)
        }

        fn num_clusters(&self) -> usize {
            self.inner.num_clusters()
        }

        fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool {
            self.inner.in_pvs(p1, p2)
        }

        fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool {
            self.inner.in_pvs_ignore_portals(p1, p2)
        }

        fn cluster_pvs(&self, cluster: i32) -> Option<&[u8]> {
            self.inner.cluster_pvs(cluster)
        }

        fn adjust_area_portal_state(&mut self, _area1: i32, _area2: i32, _open: bool) {}

        fn areas_connected(&self, area1: i32, area2: i32) -> bool {
            self.inner.areas_connected(area1, area2)
        }

        fn write_area_bits(&self, area: i32, out: &mut [u8]) -> usize {
            self.inner.write_area_bits(area, out)
        }

        fn link_entity(&mut self, _entity: LinkedEntity) {}

        fn unlink_entity(&mut self, _entity_num: i32) {}

        fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32> {
            self.inner.entities_in_box(mins, maxs, max_count)
        }

        fn trace_world_and_entities(
            &self,
            start: Vec3,
            end: Vec3,
            mins: Vec3,
            maxs: Vec3,
            pass_entity_num: i32,
            content_mask: u32,
            capsule: bool,
        ) -> TraceResult {
            self.inner.trace_world_and_entities(
                start,
                end,
                mins,
                maxs,
                pass_entity_num,
                content_mask,
                capsule,
            )
        }

        fn point_contents_world_and_entities(&self, point: Vec3, pass_entity_num: i32) -> u32 {
            self.inner
                .point_contents_world_and_entities(point, pass_entity_num)
        }
    }

    #[test]
    fn spatial_grid_radius_query_is_exact_and_deterministic() {
        let entities = vec![
            make_entity(
                1,
                Vec3::new(100.0, 0.0, 0.0),
                EntityTeam::Neutral,
                false,
                32,
            ),
            make_entity(
                2,
                Vec3::new(600.0, 0.0, 0.0),
                EntityTeam::Neutral,
                false,
                32,
            ),
            make_entity(
                3,
                Vec3::new(2000.0, 2000.0, 0.0),
                EntityTeam::Neutral,
                false,
                32,
            ),
            make_entity(
                4,
                Vec3::new(f32::NAN, 0.0, 0.0),
                EntityTeam::Neutral,
                false,
                32,
            ),
            make_entity(5, Vec3::new(-400.0, 300.0, 0.0), EntityTeam::Axis, true, 32),
        ];

        let mut grid = SpatialGrid::new(DEFAULT_CELL_SIZE);
        grid.rebuild(&entities);
        assert_eq!(grid.len(), 4);

        let mut hits = Vec::new();
        grid.query_radius(Vec3::ZERO, 650.0, &mut hits);
        assert_eq!(hits, vec![0, 1, 4]);

        // Huge radius triggers the populated-cell scan fallback and remains deterministic.
        grid.query_radius(Vec3::ZERO, 100_000.0, &mut hits);
        assert_eq!(hits, vec![0, 1, 2, 4]);

        // Non-finite query parameters never panic.
        grid.query_radius(Vec3::splat(f32::NAN), 500.0, &mut hits);
        assert!(hits.is_empty());
    }

    #[test]
    fn priority_accumulator_emits_near_every_tick_and_throttles_far() {
        let world = IbspCollisionWorld::empty();
        let entities = vec![
            make_entity(10, Vec3::new(400.0, 0.0, 0.0), EntityTeam::Allies, true, 32),
            make_entity(
                20,
                Vec3::new(4000.0, 0.0, 0.0),
                EntityTeam::Neutral,
                false,
                32,
            ),
        ];
        let mut grid = SpatialGrid::default();
        grid.rebuild(&entities);

        let observer = ObserverView {
            client_num: 0,
            eye_origin: Vec3::ZERO,
            velocity: Vec3::ZERO,
            team: EntityTeam::Allies,
            view_distance: 5000.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        };
        let mut state = ClientInterestState::new();

        let mut near_count = 0usize;
        let mut far_count = 0usize;
        for _ in 0..20 {
            let (selected, _) =
                select_entities_for_observer(&world, &grid, &entities, &observer, &mut state);
            if selected.iter().any(|e| e.number == 10) {
                near_count += 1;
            }
            if selected.iter().any(|e| e.number == 20) {
                far_count += 1;
            }
        }

        // Near entity reaches threshold every single tick (20 Hz).
        assert_eq!(near_count, 20);
        // Far entity (~4000u) emits every 4-10 ticks -> 2..=5 times in 20 ticks (2-5 Hz).
        assert!((2..=5).contains(&far_count), "far_count was {far_count}");
    }

    #[test]
    fn mtu_byte_budget_caps_emitted_entities_and_prioritizes_threats() {
        let world = IbspCollisionWorld::empty();
        let mut entities = Vec::new();
        // 10 nearby neutral props (32 bytes each) + 2 nearby visible enemies (32 bytes each).
        for i in 1..=10 {
            entities.push(make_entity(
                i,
                Vec3::new(300.0 + (i as f32) * 10.0, 0.0, 0.0),
                EntityTeam::Neutral,
                false,
                32,
            ));
        }
        entities.push(make_entity(
            100,
            Vec3::new(500.0, 50.0, 0.0),
            EntityTeam::Axis,
            true,
            32,
        ));
        entities.push(make_entity(
            101,
            Vec3::new(520.0, -50.0, 0.0),
            EntityTeam::Axis,
            true,
            32,
        ));

        let mut grid = SpatialGrid::default();
        grid.rebuild(&entities);

        let observer = ObserverView {
            client_num: 0,
            eye_origin: Vec3::ZERO,
            velocity: Vec3::ZERO,
            team: EntityTeam::Allies,
            view_distance: 2048.0,
            byte_budget: 160, // Fits at most 5 * 32 = 160 bytes.
        };
        let mut state = ClientInterestState::new();

        let (selected, visible_enemies) =
            select_entities_for_observer(&world, &grid, &entities, &observer, &mut state);

        assert_eq!(selected.len(), 5);
        assert_eq!(visible_enemies, vec![100, 101]);
        // Both enemy threats MUST be prioritized into the capped MTU budget.
        assert!(selected.iter().any(|e| e.number == 100));
        assert!(selected.iter().any(|e| e.number == 101));
        // Emitted entities must be sorted ascending by entity number for Protocol 84 wire order.
        assert!(selected.windows(2).all(|w| w[0].number < w[1].number));
    }

    #[test]
    fn hidden_enemy_behind_solid_bsp_wall_is_never_emitted_while_open_enemy_and_allies_are() {
        let world = make_wall_world();

        let hidden_enemy = make_entity(10, Vec3::new(200.0, 0.0, 0.0), EntityTeam::Axis, true, 32);
        let open_enemy = make_entity(
            11,
            Vec3::new(-200.0, 200.0, 0.0),
            EntityTeam::Axis,
            true,
            32,
        );
        let wall_ally = make_entity(
            12,
            Vec3::new(200.0, 40.0, 0.0),
            EntityTeam::Allies,
            true,
            32,
        );
        let wall_prop = make_entity(
            13,
            Vec3::new(200.0, -40.0, 0.0),
            EntityTeam::Neutral,
            false,
            32,
        );

        let observer = ObserverView {
            client_num: 0,
            eye_origin: Vec3::new(-200.0, 0.0, 40.0),
            velocity: Vec3::new(320.0, 0.0, 0.0), // Running straight toward the solid wall.
            team: EntityTeam::Allies,
            view_distance: 2048.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        };

        assert!(!is_enemy_visible(&world, &observer, &hidden_enemy));
        assert!(is_enemy_visible(&world, &observer, &open_enemy));
        assert!(is_enemy_visible(&world, &observer, &wall_ally));
        assert!(is_enemy_visible(&world, &observer, &wall_prop));

        let entities = vec![hidden_enemy, open_enemy, wall_ally, wall_prop];
        let mut grid = SpatialGrid::default();
        grid.rebuild(&entities);
        let mut state = ClientInterestState::new();

        let (selected, visible_enemies) =
            select_entities_for_observer(&world, &grid, &entities, &observer, &mut state);

        let emitted_nums: Vec<i32> = selected.iter().map(|e| e.number).collect();
        assert!(!emitted_nums.contains(&10), "hidden enemy leaked!");
        assert!(emitted_nums.contains(&11), "open enemy missing");
        assert!(emitted_nums.contains(&12), "ally missing");
        assert!(emitted_nums.contains(&13), "neutral prop missing");
        assert_eq!(visible_enemies, vec![11]);
        assert!(!state.visible_enemies.contains(&10));
        assert!(state.visible_enemies.contains(&11));
    }

    #[test]
    fn coarse_sound_quantization_snaps_to_step_and_handles_non_finite() {
        let q = quantize_out_of_sight_sound_origin(Vec3::new(195.0, -70.0, 63.0));
        assert_eq!(q, Vec3::new(256.0, -128.0, 0.0));
        assert_eq!(q.x % COARSE_SOUND_QUANT_STEP, 0.0);
        assert_eq!(q.y % COARSE_SOUND_QUANT_STEP, 0.0);
        assert_eq!(q.z % COARSE_SOUND_QUANT_STEP, 0.0);

        let bad = quantize_out_of_sight_sound_origin(Vec3::new(f32::NAN, 10.0, 20.0));
        assert_eq!(bad, Vec3::ZERO);
    }

    #[test]
    fn parallel_batch_evaluation_matches_sequential_across_128_observers() {
        let world = make_wall_world();

        let mut entities = Vec::with_capacity(128);
        for i in 0..128_i32 {
            // Mix teams on both sides of the solid wall so both visible and occluded enemies are
            // exercised concurrently across all 128 observers.
            let side = if (i % 4) < 2 { -1.0 } else { 1.0 };
            let team = if i % 2 == 0 {
                EntityTeam::Allies
            } else {
                EntityTeam::Axis
            };
            let pos = Vec3::new(
                side * (120.0 + ((i / 2) % 8) as f32 * 40.0),
                (((i / 16) as f32) - 4.0) * 60.0,
                0.0,
            );
            entities.push(make_entity(i, pos, team, true, 32));
        }

        let mut grid = SpatialGrid::default();
        grid.rebuild(&entities);

        let observers: Vec<ObserverView> = entities
            .iter()
            .map(|e| ObserverView {
                client_num: e.state.number,
                eye_origin: e.world_origin() + Vec3::new(0.0, 0.0, 40.0),
                velocity: Vec3::new(100.0, 0.0, 0.0),
                team: e.team,
                view_distance: 2048.0,
                byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
            })
            .collect();

        let mut seq_states = vec![ClientInterestState::new(); observers.len()];
        let mut par_states = vec![ClientInterestState::new(); observers.len()];

        let seq_results =
            evaluate_interest_parallel(&world, &grid, &entities, &observers, &mut seq_states, 1);
        let par_results =
            evaluate_interest_parallel(&world, &grid, &entities, &observers, &mut par_states, 4);

        assert_eq!(seq_results.len(), 128);
        assert_eq!(par_results.len(), 128);
        for idx in 0..128 {
            assert_eq!(seq_results[idx].0, par_results[idx].0);
            assert_eq!(seq_results[idx].1, par_results[idx].1);
            assert_eq!(
                seq_states[idx].visible_enemies,
                par_states[idx].visible_enemies
            );
        }
    }

    #[test]
    fn carry_forward_prevents_entity_blinking_and_emits_zero_wire_bits() {
        let world = make_wall_world();

        // Previous snapshot contained:
        // - 10: nearby open ally (will receive fresh update)
        // - 20: far throttled prop (relevant, priority < 1.0 -> MUST carry forward unchanged)
        // - 30: enemy who was visible previously but is now behind solid wall -> MUST be removed
        let old_10 = make_entity(
            10,
            Vec3::new(-180.0, 100.0, 0.0),
            EntityTeam::Allies,
            true,
            32,
        )
        .state;
        let old_20 = make_entity(
            20,
            Vec3::new(-4000.0, 0.0, 0.0),
            EntityTeam::Neutral,
            false,
            32,
        )
        .state;
        let old_30 = make_entity(
            30,
            Vec3::new(-180.0, -100.0, 0.0),
            EntityTeam::Axis,
            true,
            32,
        )
        .state;

        let old_snap = Snapshot {
            server_time: 1000,
            message_num: 10,
            delta_num: -1,
            snap_flags: 0,
            area_mask: InlineAreaMask::from_slice(&[0]),
            player_state: PlayerState::default(),
            entities: vec![old_10, old_20, old_30],
            server_command_num: 0,
            valid: true,
        };

        // Current tick: 10 moved, 20 moved slightly (but throttled!), 30 stepped behind solid wall.
        let cur_entities = vec![
            make_entity(
                10,
                Vec3::new(-160.0, 120.0, 0.0),
                EntityTeam::Allies,
                true,
                32,
            ),
            make_entity(
                20,
                Vec3::new(-4005.0, 0.0, 0.0),
                EntityTeam::Neutral,
                false,
                32,
            ),
            make_entity(30, Vec3::new(200.0, 0.0, 0.0), EntityTeam::Axis, true, 32),
        ];

        let mut grid = SpatialGrid::default();
        grid.rebuild(&cur_entities);
        let observer = ObserverView {
            client_num: 0,
            eye_origin: Vec3::new(-200.0, 0.0, 40.0),
            velocity: Vec3::ZERO,
            team: EntityTeam::Allies,
            view_distance: 5000.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        };
        let mut state = ClientInterestState::new();

        let result =
            evaluate_observer_interest(&world, &grid, &cur_entities, &observer, &mut state);
        assert_eq!(result.updated_entities.len(), 1);
        assert_eq!(result.updated_entities[0].number, 10);
        assert_eq!(result.relevant_entity_nums, vec![10, 20]);

        let assembled = result.assemble_snapshot_entities(Some(&old_snap), 256, Some(&mut state));
        assert_eq!(assembled.updated_count, 1);
        assert_eq!(assembled.carried_forward_count, 1);
        assert_eq!(assembled.removed_count, 1);
        assert_eq!(
            assembled
                .entities
                .iter()
                .map(|e| e.number)
                .collect::<Vec<_>>(),
            vec![10, 20]
        );
        // Entity 20 must carry forward the EXACT old_snap EntityState so Protocol 84 emits 0 bits.
        assert_eq!(assembled.entities[1], old_20);
        assert!(assembled.visible_enemies.is_empty());

        // Verify actual Protocol 84 wire encoding: carrying forward unchanged entity 20 emits
        // ZERO additional bits compared to a snapshot where entity 20 didn't exist in either snap.
        let baselines = BTreeMap::new();
        let profile = ProtocolProfile::EtLegacy;
        let new_snap = Snapshot {
            server_time: 1050,
            message_num: 11,
            delta_num: 10,
            snap_flags: 0,
            area_mask: InlineAreaMask::from_slice(&[0]),
            player_state: PlayerState::default(),
            entities: assembled.entities.clone(),
            server_command_num: 0,
            valid: true,
        };
        let mut w_carry = MsgWriter::new(FRAGMENT_SIZE);
        write_snapshot(
            &mut w_carry,
            &new_snap,
            Some(&old_snap),
            &baselines,
            profile,
        )
        .expect("write carry-forward snapshot");

        let old_without_20 = Snapshot {
            entities: vec![old_10, old_30],
            ..old_snap.clone()
        };
        let new_without_20 = Snapshot {
            entities: vec![assembled.entities[0]],
            ..new_snap.clone()
        };
        let mut w_ref = MsgWriter::new(FRAGMENT_SIZE);
        write_snapshot(
            &mut w_ref,
            &new_without_20,
            Some(&old_without_20),
            &baselines,
            profile,
        )
        .expect("write reference snapshot");
        assert_eq!(
            w_carry.bit_pos(),
            w_ref.bit_pos(),
            "carried-forward unchanged entity must consume 0 wire bits"
        );
    }

    #[test]
    fn head_and_feet_direct_los_detects_peeking_over_sill_and_under_gap() {
        // Window slot between chest-high sill (z <= 36) and upper lintel (z >= 54):
        // Enemy center at z = 12 is blocked by the sill, but unpadded head at z = 48 is visible!
        let sill_world = make_box_brushes_world(&[
            (
                Vec3::new(-16.0, -512.0, -512.0),
                Vec3::new(16.0, 512.0, 36.0),
                0,
                CONTENTS_SOLID,
            ),
            (
                Vec3::new(-16.0, -512.0, 54.0),
                Vec3::new(16.0, 512.0, 512.0),
                0,
                CONTENTS_SOLID,
            ),
        ]);
        let observer = ObserverView {
            client_num: 0,
            eye_origin: Vec3::new(-200.0, 0.0, 44.0),
            velocity: Vec3::ZERO,
            team: EntityTeam::Allies,
            view_distance: 2048.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        };
        let head_peeker = make_entity(10, Vec3::new(200.0, 0.0, 0.0), EntityTeam::Axis, true, 32);
        assert!(
            is_enemy_visible(&sill_world, &observer, &head_peeker),
            "enemy peeking unpadded head through window slot must be visible"
        );

        // Low gap under a hanging wall (z >= -12): center (z = 12) and head (z = 48) are blocked,
        // but unpadded feet (z = -24) are visible under the gap!
        let gap_world = make_box_brushes_world(&[(
            Vec3::new(-16.0, -512.0, -12.0),
            Vec3::new(16.0, 512.0, 512.0),
            0,
            CONTENTS_SOLID,
        )]);
        let low_observer = ObserverView {
            eye_origin: Vec3::new(-200.0, 0.0, -20.0),
            ..observer
        };
        assert!(
            is_enemy_visible(&gap_world, &low_observer, &head_peeker),
            "enemy visible by unpadded feet under wall gap must be visible"
        );
    }

    #[test]
    fn translucent_glass_allows_los_while_opaque_wall_behind_glass_still_blocks() {
        // Glass pane with CONTENTS_SOLID | CONTENTS_TRANSLUCENT + SURF_GLASS.
        let glass_world = make_box_brushes_world(&[(
            Vec3::new(-8.0, -512.0, -512.0),
            Vec3::new(8.0, 512.0, 512.0),
            SURF_GLASS,
            CONTENTS_SOLID | CONTENTS_TRANSLUCENT,
        )]);
        // Glass pane tagged only by SURF_GLASS (common in ET BSP shaders).
        let surf_glass_world = make_box_brushes_world(&[(
            Vec3::new(-8.0, -512.0, -512.0),
            Vec3::new(8.0, 512.0, 512.0),
            SURF_GLASS,
            CONTENTS_SOLID,
        )]);
        // Glass pane with a solid opaque wall behind it.
        let glass_plus_wall = make_box_brushes_world(&[
            (
                Vec3::new(-8.0, -512.0, -512.0),
                Vec3::new(8.0, 512.0, 512.0),
                SURF_GLASS,
                CONTENTS_SOLID | CONTENTS_TRANSLUCENT,
            ),
            (
                Vec3::new(80.0, -512.0, -512.0),
                Vec3::new(112.0, 512.0, 512.0),
                0,
                CONTENTS_SOLID,
            ),
        ]);

        let observer = ObserverView {
            client_num: 0,
            eye_origin: Vec3::new(-200.0, 0.0, 40.0),
            velocity: Vec3::ZERO,
            team: EntityTeam::Allies,
            view_distance: 2048.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        };
        let enemy = make_entity(10, Vec3::new(200.0, 0.0, 0.0), EntityTeam::Axis, true, 32);

        assert!(
            is_enemy_visible(&glass_world, &observer, &enemy),
            "enemy behind translucent glass must be visible"
        );
        assert!(
            is_enemy_visible(&surf_glass_world, &observer, &enemy),
            "enemy behind SURF_GLASS surface must be visible"
        );
        assert!(
            !is_enemy_visible(&glass_plus_wall, &observer, &enemy),
            "opaque wall behind glass must still occlude enemy"
        );
    }

    #[test]
    fn visible_enemies_records_only_emitted_enemies_sorted_for_binary_search() {
        let world = IbspCollisionWorld::empty();
        // Deliberately unsorted entity numbers; budget fits only 2 of the 3 enemies (64 bytes).
        let entities = vec![
            make_entity(30, Vec3::new(400.0, 0.0, 0.0), EntityTeam::Axis, true, 32),
            make_entity(10, Vec3::new(200.0, 0.0, 0.0), EntityTeam::Axis, true, 32),
            make_entity(20, Vec3::new(300.0, 0.0, 0.0), EntityTeam::Axis, true, 32),
        ];
        let mut grid = SpatialGrid::default();
        grid.rebuild(&entities);
        let observer = ObserverView {
            client_num: 0,
            eye_origin: Vec3::ZERO,
            velocity: Vec3::ZERO,
            team: EntityTeam::Allies,
            view_distance: 2048.0,
            byte_budget: 64, // Fits 2 * 32 = 64 bytes -> drops farthest enemy 30.
        };
        let mut state = ClientInterestState::new();

        let (selected, visible_enemies) =
            select_entities_for_observer(&world, &grid, &entities, &observer, &mut state);

        assert_eq!(selected.len(), 2);
        assert_eq!(visible_enemies, vec![10, 20]);
        assert_eq!(state.visible_enemies(), &[10, 20]);
        assert!(state.visible_enemies().binary_search(&10).is_ok());
        assert!(state.visible_enemies().binary_search(&20).is_ok());
        assert!(
            state.visible_enemies().binary_search(&30).is_err(),
            "budget-dropped enemy must not be recorded in visible_enemies"
        );
        assert!(state.is_enemy_emitted(10));
        assert!(!state.is_enemy_emitted(30));
    }

    #[test]
    fn los_raycast_budget_stays_within_twelve_rays_and_exploits_symmetry() {
        let wall_world = make_wall_world();
        let counted = InstrumentedWorld::new(&wall_world);

        let entities = vec![
            make_entity(0, Vec3::new(-200.0, 0.0, 0.0), EntityTeam::Allies, true, 32),
            {
                let mut e = make_entity(1, Vec3::new(200.0, 0.0, 0.0), EntityTeam::Axis, true, 32);
                e.state.pos.tr_delta = Vec3::new(0.0, 250.0, 0.0);
                e
            },
        ];
        let observers = vec![ObserverView {
            client_num: 0,
            eye_origin: Vec3::new(-200.0, 0.0, 40.0),
            velocity: Vec3::new(0.0, 250.0, 0.0),
            team: EntityTeam::Allies,
            view_distance: 2048.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        }];
        let mut states = vec![ClientInterestState::new()];
        let mut engine = InterestEngine::new(DEFAULT_CELL_SIZE, 1);
        engine.rebuild_grid(&entities);

        // Precompute (<= 5 traces per entity + <= 5 traces per observer) + pair LOS (<= 12 rays).
        let results = engine.evaluate_batch(&counted, &entities, &observers, &mut states);
        let total_traces = counted.take_trace_count();
        assert!(results[0].visible_enemies.is_empty());
        // Precompute: 2 entities * <=5 + 1 observer * <=5 = <=15; pair LOS <= 12 -> total <= 27
        // (compared to 57 traces per pair before #76!).
        assert!(
            total_traces <= 27,
            "expected <= 27 total traces including O(N) precompute, got {total_traces}"
        );

        // Symmetry check on open pair: 2 opposing observers see each other on the first canonical
        // eye-to-eye ray, so the second observer spends 0 traces on the pair.
        let empty_world = IbspCollisionWorld::empty();
        let counted_open = InstrumentedWorld::new(&empty_world);
        let open_entities = vec![
            make_entity(0, Vec3::new(-100.0, 0.0, 0.0), EntityTeam::Allies, true, 32),
            make_entity(1, Vec3::new(100.0, 0.0, 0.0), EntityTeam::Axis, true, 32),
        ];
        let open_observers = vec![
            ObserverView {
                client_num: 0,
                eye_origin: Vec3::new(-100.0, 0.0, 40.0),
                velocity: Vec3::ZERO,
                team: EntityTeam::Allies,
                view_distance: 2048.0,
                byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
            },
            ObserverView {
                client_num: 1,
                eye_origin: Vec3::new(100.0, 0.0, 40.0),
                velocity: Vec3::ZERO,
                team: EntityTeam::Axis,
                view_distance: 2048.0,
                byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
            },
        ];
        let mut open_states = vec![ClientInterestState::new(); 2];
        engine.rebuild_grid(&open_entities);
        let open_res = engine.evaluate_batch(
            &counted_open,
            &open_entities,
            &open_observers,
            &mut open_states,
        );
        let open_traces = counted_open.take_trace_count();
        assert_eq!(open_res[0].visible_enemies, vec![1]);
        assert_eq!(open_res[1].visible_enemies, vec![0]);
        // Precompute = 2 * 4 (entity corners) + 2 * 4 (observer cardinal peeks) = 16 traces,
        // plus EXACTLY 1 shared symmetric eye-to-eye trace for BOTH observers = 17 traces!
        assert_eq!(
            open_traces, 17,
            "symmetric eye-to-eye cache should use exactly 1 ray for both observers"
        );
    }

    #[test]
    fn temporal_los_cache_skips_redundant_traces_and_invalidates_on_move_teleport_and_expiry() {
        let wall_world = make_wall_world();
        let counted = InstrumentedWorld::new(&wall_world);

        let mut entities = vec![make_entity(
            10,
            Vec3::new(200.0, 0.0, 0.0),
            EntityTeam::Axis,
            true,
            32,
        )];
        let observer = ObserverView {
            client_num: 0,
            eye_origin: Vec3::new(-200.0, 0.0, 40.0),
            velocity: Vec3::ZERO,
            team: EntityTeam::Allies,
            view_distance: 2048.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        };
        let mut grid = SpatialGrid::default();
        grid.rebuild(&entities);
        let mut state = ClientInterestState::new();

        // Tick 1: occluded enemy traced and cached.
        let (_, vis1) =
            select_entities_for_observer(&counted, &grid, &entities, &observer, &mut state);
        let traces_t1 = counted.take_trace_count();
        assert!(vis1.is_empty());
        assert!(traces_t1 > 0);
        assert_eq!(state.los_cache_len(), 1);

        // Tick 2: stationary -> temporal LOS cache hit -> 0 traces!
        let (_, vis2) =
            select_entities_for_observer(&counted, &grid, &entities, &observer, &mut state);
        let traces_t2 = counted.take_trace_count();
        assert!(vis2.is_empty());
        assert_eq!(
            traces_t2, 0,
            "stationary occluded pair must hit temporal LOS cache with 0 traces"
        );

        // Tick 3: enemy moves 24u (> 16u threshold) -> invalidated immediately and re-traced!
        entities[0].state.pos.tr_base = Vec3::new(200.0, 24.0, 0.0);
        grid.rebuild(&entities);
        let (_, vis3) =
            select_entities_for_observer(&counted, &grid, &entities, &observer, &mut state);
        let traces_t3 = counted.take_trace_count();
        assert!(vis3.is_empty());
        assert!(
            traces_t3 > 0,
            "movement past threshold must invalidate temporal LOS cache"
        );

        // Tick 4: enemy teleports to observer's side of wall -> invalidated & immediately visible!
        entities[0].state.pos.tr_base = Vec3::new(-120.0, 40.0, 0.0);
        grid.rebuild(&entities);
        let (_, vis4) =
            select_entities_for_observer(&counted, &grid, &entities, &observer, &mut state);
        let _ = counted.take_trace_count();
        assert_eq!(
            vis4,
            vec![10],
            "teleport to open air must immediately invalidate cache and reveal enemy"
        );
        assert_eq!(state.los_cache_len(), 0);

        // Move enemy back behind wall and verify TTL expiry re-traces after TEMPORAL_LOS_TTL_TICKS.
        entities[0].state.pos.tr_base = Vec3::new(200.0, 0.0, 0.0);
        grid.rebuild(&entities);
        let _ = select_entities_for_observer(&counted, &grid, &entities, &observer, &mut state);
        assert!(counted.take_trace_count() > 0);

        for _ in 1..TEMPORAL_LOS_TTL_TICKS {
            let _ = select_entities_for_observer(&counted, &grid, &entities, &observer, &mut state);
            assert_eq!(counted.take_trace_count(), 0);
        }
        // Next tick hits TTL expiry -> must re-trace.
        let _ = select_entities_for_observer(&counted, &grid, &entities, &observer, &mut state);
        assert!(
            counted.take_trace_count() > 0,
            "temporal LOS cache must expire and re-trace at TEMPORAL_LOS_TTL_TICKS"
        );
    }

    #[test]
    fn persistent_worker_pool_reuses_threads_and_preserves_index_alignment_on_panic() {
        let pool = InterestWorkerPool::new(4);
        assert_eq!(pool.max_threads(), 4);
        assert_eq!(pool.background_worker_count(), 3);
        drop(pool);

        let wall_world = make_wall_world();
        let mut entities = Vec::with_capacity(17);
        for i in 0..16_i32 {
            let team = if i % 2 == 0 {
                EntityTeam::Allies
            } else {
                EntityTeam::Axis
            };
            let pos = Vec3::new(-180.0 - (i as f32) * 10.0, (i as f32 - 8.0) * 30.0, 0.0);
            entities.push(make_entity(i, pos, team, true, 32));
        }
        // Add an occluded enemy of observer 5 (Allies if even, Axis if odd -> observer 5 is Axis,
        // so add an Allied target behind the solid wall) so observer 5 misses eye-to-eye and
        // traces `eye[5] -> target.center` (end.z = 12.0 < 30.0) inside its worker thread.
        entities.push(make_entity(
            100,
            Vec3::new(200.0, 0.0, 0.0),
            EntityTeam::Allies,
            true,
            32,
        ));
        let observers: Vec<ObserverView> = entities[..16]
            .iter()
            .map(|e| ObserverView {
                client_num: e.state.number,
                eye_origin: e.world_origin() + Vec3::new(0.0, 0.0, 40.0),
                velocity: Vec3::ZERO,
                team: e.team,
                view_distance: 2048.0,
                byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
            })
            .collect();

        // Inject a panic specifically when tracing from observer index 5's eye origin.
        let panic_eye = observers[5].eye_origin;
        let panic_world = InstrumentedWorld::with_panic_at(&wall_world, panic_eye);

        // Build clean sequential baseline on the non-panicking world.
        let mut seq_engine = InterestEngine::new(DEFAULT_CELL_SIZE, 1);
        seq_engine.rebuild_grid(&entities);
        let mut seq_states = vec![ClientInterestState::new(); observers.len()];
        let seq_results =
            seq_engine.evaluate_batch(&wall_world, &entities, &observers, &mut seq_states);

        // Run parallel persistent engine on panicking world.
        let mut par_engine = InterestEngine::new(DEFAULT_CELL_SIZE, 4);
        par_engine.rebuild_grid(&entities);
        let mut par_states = vec![ClientInterestState::new(); observers.len()];
        let par_results =
            par_engine.evaluate_batch(&panic_world, &entities, &observers, &mut par_states);

        // Exact length and observer index alignment MUST be preserved!
        assert_eq!(par_results.len(), 16);
        assert!(par_results[5].updated_entities.is_empty());
        assert!(par_results[5].visible_enemies.is_empty());
        for idx in 0..16 {
            if idx == 5 {
                continue;
            }
            assert_eq!(
                par_results[idx].updated_entities, seq_results[idx].updated_entities,
                "observer index {idx} shifted or corrupted after worker panic"
            );
            assert_eq!(
                par_results[idx].visible_enemies, seq_results[idx].visible_enemies,
                "observer index {idx} visible_enemies mismatch after worker panic"
            );
        }

        // Subsequent tick on the SAME persistent engine continues cleanly with healthy workers!
        let mut fresh_states = vec![ClientInterestState::new(); observers.len()];
        let next_tick =
            par_engine.evaluate_batch(&wall_world, &entities, &observers, &mut fresh_states);
        assert_eq!(next_tick.len(), 16);
        for idx in 0..16 {
            assert_eq!(
                next_tick[idx].updated_entities,
                seq_results[idx].updated_entities
            );
        }
    }

    #[test]
    fn csr_spatial_grid_reuses_storage_and_provides_o1_exposed_occupant_lookup() {
        let wall_world = make_wall_world();

        // Visible enemy vehicle on observer's side of wall, with an exposed enemy gunner (num 42)
        // placed behind the wall so only forced exposed-occupant O(1) lookup includes it.
        let vehicle = make_entity(
            512,
            Vec3::new(-150.0, 50.0, 0.0),
            EntityTeam::Axis,
            false,
            32,
        )
        .with_vehicle(vec![42]);
        let gunner = make_entity(42, Vec3::new(200.0, 0.0, 0.0), EntityTeam::Axis, true, 32);

        let entities = vec![vehicle, gunner];
        let mut grid = SpatialGrid::new(DEFAULT_CELL_SIZE);
        grid.rebuild(&entities);
        assert_eq!(grid.entity_index(512), Some(0));
        assert_eq!(grid.entity_index(42), Some(1));
        assert_eq!(grid.entity_index(999), None);

        let observer = ObserverView {
            client_num: 0,
            eye_origin: Vec3::new(-200.0, 0.0, 40.0),
            velocity: Vec3::ZERO,
            team: EntityTeam::Allies,
            view_distance: 2048.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        };
        let mut state = ClientInterestState::new();
        let (selected, visible_enemies) =
            select_entities_for_observer(&wall_world, &grid, &entities, &observer, &mut state);

        assert!(selected.iter().any(|e| e.number == 512));
        assert!(selected.iter().any(|e| e.number == 42));
        assert_eq!(visible_enemies, vec![42, 512]);

        // Rebuilding the CSR grid with fewer entities clears stale O(1) lookup entries cleanly.
        grid.rebuild(&entities[..1]);
        assert_eq!(grid.entity_index(512), Some(0));
        assert_eq!(grid.entity_index(42), None);
    }

    #[test]
    fn dynamic_mtu_budget_packs_with_real_msg_writer_delta_size_and_carries_forward() {
        let world = IbspCollisionWorld::empty();
        let profile = ProtocolProfile::EtLegacy;
        let baselines = BTreeMap::new();

        // Simulate a live packet writer with header + reliable commands + playerstate written.
        let mut live_writer = MsgWriter::new(FRAGMENT_SIZE);
        for _ in 0..100 {
            live_writer.write_byte(0xAA).expect("write header bytes");
        }
        let rem = remaining_mtu_budget(
            &live_writer,
            DEFAULT_MTU_PAYLOAD_LIMIT,
            DEFAULT_MTU_TRAILER_RESERVE,
        );
        assert_eq!(
            rem,
            DEFAULT_MTU_PAYLOAD_LIMIT - DEFAULT_MTU_TRAILER_RESERVE - live_writer.len()
        );

        // Old snapshot has unchanged entity 10 and previously seen entity 20.
        let ent_10 = make_entity(
            10,
            Vec3::new(100.0, 0.0, 0.0),
            EntityTeam::Neutral,
            false,
            32,
        );
        let ent_20_old = make_entity(
            20,
            Vec3::new(200.0, 0.0, 0.0),
            EntityTeam::Neutral,
            false,
            32,
        );
        let old_snap = Snapshot {
            server_time: 1000,
            message_num: 1,
            delta_num: -1,
            snap_flags: 0,
            area_mask: InlineAreaMask::from_slice(&[0]),
            player_state: PlayerState::default(),
            entities: vec![ent_10.state, ent_20_old.state],
            server_command_num: 0,
            valid: true,
        };

        // Current tick:
        // - 10 is completely unchanged -> 0 bits delta!
        // - 20 changed many fields (origin + angles + weapon + frame + powerups) -> large delta!
        // - 30 is brand new nearby enemy (priority highest) -> fits tight budget!
        let mut ent_20_new = ent_20_old.clone();
        ent_20_new.state.pos.tr_base = Vec3::new(250.5, -120.25, 33.75);
        ent_20_new.state.origin = Vec3::new(250.5, -120.25, 33.75);
        ent_20_new.state.angles = Vec3::new(10.0, 90.0, 0.0);
        ent_20_new.state.weapon = 7;
        ent_20_new.state.frame = 12;
        ent_20_new.state.powerups = 4;

        let mut ent_30 = make_entity(30, Vec3::new(150.0, 0.0, 0.0), EntityTeam::Axis, true, 32);
        ent_30.state.e_type = 1;

        let entities = vec![ent_10.clone(), ent_20_new, ent_30.clone()];
        let mut grid = SpatialGrid::default();
        grid.rebuild(&entities);
        let observer = ObserverView {
            client_num: 0,
            eye_origin: Vec3::ZERO,
            velocity: Vec3::ZERO,
            team: EntityTeam::Allies,
            view_distance: 2048.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        };

        // Tight dynamic MTU budget (20 bytes): fits brand-new enemy 30 + unchanged 10 (0 bits),
        // NOT the large delta on entity 20 -> entity 20 MUST be carried forward!
        let budget = DynamicMtuBudget {
            old_snap: Some(&old_snap),
            baselines: &baselines,
            profile,
            remaining_bytes: 20,
            max_entities: 256,
        };
        let mut state = ClientInterestState::new();
        let assembled = select_entities_with_dynamic_mtu(
            &world, &grid, &entities, &observer, &mut state, &budget,
        );

        assert!(assembled.wire_bytes_used <= 20);
        assert_eq!(
            assembled
                .entities
                .iter()
                .map(|e| e.number)
                .collect::<Vec<_>>(),
            vec![10, 20, 30]
        );
        // Unchanged 10 and new threat 30 were updated; large-delta entity 20 was carried forward.
        assert_eq!(assembled.updated_count, 2);
        assert_eq!(assembled.carried_forward_count, 1);
        assert_eq!(assembled.entities[1], ent_20_old.state);
        assert_eq!(assembled.visible_enemies, vec![30]);
        assert_eq!(state.visible_enemies(), &[30]);

        // Verify actual wire snapshot roundtrips cleanly within budget!
        let new_snap = Snapshot {
            server_time: 1050,
            message_num: 2,
            delta_num: 1,
            snap_flags: 0,
            area_mask: InlineAreaMask::from_slice(&[0]),
            player_state: PlayerState::default(),
            entities: assembled.entities.clone(),
            server_command_num: 0,
            valid: true,
        };
        let mut snap_writer = MsgWriter::new(FRAGMENT_SIZE);
        write_snapshot(
            &mut snap_writer,
            &new_snap,
            Some(&old_snap),
            &baselines,
            profile,
        )
        .expect("write dynamic MTU snapshot");
        assert!(snap_writer.len() < FRAGMENT_SIZE);

        // Sanity-check packet entities decode without losing carried-forward entity 20.
        let mut reader = MsgReader::new(snap_writer.as_bytes());
        let _svc_op = reader.read_byte().expect("svc_snapshot");
        let _server_time = reader.read_long().expect("server_time");
        let _delta_byte = reader.read_byte().expect("delta_byte");
        let _snap_flags = reader.read_byte().expect("snap_flags");
        let area_len = usize::from(reader.read_byte().expect("area_len"));
        for _ in 0..area_len {
            let _ = reader.read_byte().expect("area_byte");
        }
        let _ps =
            etgold_net::read_delta_playerstate(&mut reader, Some(&old_snap.player_state), profile)
                .expect("read playerstate");
        let decoded_ents =
            parse_packet_entities(&mut reader, Some(&old_snap.entities), &baselines, profile)
                .expect("parse packet entities");
        assert_eq!(decoded_ents, assembled.entities);
    }

    #[test]
    fn out_of_sight_sound_routing_preserves_visible_and_quantizes_occluded() {
        let world = make_wall_world();
        let visible_vehicle = make_entity(
            512,
            Vec3::new(-120.0, 33.5, 10.0),
            EntityTeam::Axis,
            false,
            32,
        )
        .with_vehicle(Vec::new());
        let hidden_vehicle = make_entity(
            513,
            Vec3::new(195.0, -70.0, 63.0),
            EntityTeam::Axis,
            false,
            32,
        )
        .with_vehicle(Vec::new());

        let entities = vec![visible_vehicle, hidden_vehicle];
        let mut grid = SpatialGrid::default();
        grid.rebuild(&entities);
        let observer = ObserverView {
            client_num: 0,
            eye_origin: Vec3::new(-200.0, 0.0, 40.0),
            velocity: Vec3::ZERO,
            team: EntityTeam::Allies,
            view_distance: 2048.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        };
        let mut state = ClientInterestState::new();
        let result = evaluate_observer_interest(&world, &grid, &entities, &observer, &mut state);

        let vis_sound = result.route_sound_origin(512, Vec3::new(-120.0, 33.5, 10.0));
        assert!(vis_sound.in_line_of_sight);
        assert_eq!(vis_sound.origin, Vec3::new(-120.0, 33.5, 10.0));

        let hidden_sound = result.route_sound_origin(513, Vec3::new(195.0, -70.0, 63.0));
        assert!(!hidden_sound.in_line_of_sight);
        assert_eq!(hidden_sound.origin, Vec3::new(256.0, -128.0, 0.0));
    }

    #[test]
    fn evaluate_batch_with_mtu_into_reuses_recycled_entity_vec_capacity() {
        let world = IbspCollisionWorld::empty();
        let baselines = BTreeMap::new();
        let entities = vec![
            make_entity(10, Vec3::new(100.0, 0.0, 0.0), EntityTeam::Allies, true, 32),
            make_entity(20, Vec3::new(150.0, 0.0, 0.0), EntityTeam::Axis, true, 32),
        ];
        let mut engine = InterestEngine::new(DEFAULT_CELL_SIZE, 1);
        engine.rebuild_grid(&entities);

        let observers = vec![ObserverView {
            client_num: 0,
            eye_origin: Vec3::ZERO,
            velocity: Vec3::ZERO,
            team: EntityTeam::Allies,
            view_distance: 2048.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        }];
        let budgets = vec![DynamicMtuBudget {
            old_snap: None,
            baselines: &baselines,
            profile: ProtocolProfile::EtGoldNative,
            remaining_bytes: DEFAULT_MTU_PAYLOAD_LIMIT - DEFAULT_MTU_TRAILER_RESERVE,
            max_entities: 256,
        }];
        let mut states = vec![ClientInterestState::new()];

        let recycled = Vec::with_capacity(64);
        let original_ptr = recycled.as_ptr();
        let mut out = vec![super::AssembledSnapshotEntities {
            entities: recycled,
            ..super::AssembledSnapshotEntities::default()
        }];

        engine.evaluate_batch_with_mtu_into(
            &world,
            &entities,
            &observers,
            &budgets,
            &mut states,
            &mut out,
        );

        assert_eq!(out[0].entities.len(), 2);
        assert_eq!(out[0].entities.as_ptr(), original_ptr);
        assert!(out[0].entities.capacity() >= 64);
    }
}
