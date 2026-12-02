//! Server-side spatial & line-of-sight interest management, priority accumulator, MTU byte-budget
//! packing, coarse out-of-sight sound quantization, and parallel batch evaluation (issue #51).
//!
//! All spatial coordinates remain in native id Tech 3 **right-handed Z-up `f32`** (`glam::Vec3`).

use std::collections::{HashMap, HashSet};

use etgold_net::EntityState;
use etgold_physics::{CollisionWorld, MASK_OPAQUE};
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

/// Default estimated wire footprint (bytes) for a single delta-compressed `entityState_t`.
const DEFAULT_ENTITY_WIRE_BYTES: usize = 32;

/// Minimum supported cell size for [`SpatialGrid`] to guard against degenerate inputs.
const MIN_CELL_SIZE: f32 = 16.0;

/// Maximum per-axis cell span before falling back to scanning populated grid cells directly.
const MAX_QUERY_CELL_SPAN: i32 = 32;

/// Clamp bound for spatial cell integer coordinates so extreme floats cannot saturate/wrap.
const MAX_CELL_COORD: f32 = 1_000_000.0;

/// Priority threshold at or above which an entity is eligible to be packed into the next snapshot.
const PRIORITY_SEND_THRESHOLD: f32 = 1.0;

/// Upper cap on accumulated priority so temporarily budget-starved entities stay bounded.
const MAX_ACCUMULATED_PRIORITY: f32 = 16.0;

/// Minimum trace fraction considered an unobstructed line of sight to a target sample point.
const LOS_CLEAR_FRACTION: f32 = 0.99;

/// Conservative velocity lookahead window (seconds) for observer peek/latency allowance.
const PEEK_LATENCY_SECS: f32 = 0.15;

/// Maximum displacement (Quake units) applied from observer velocity during LOS sampling.
const MAX_PEEK_VEL_OFFSET: f32 = 64.0;

/// Lateral peek offset (Quake units) perpendicular to the horizontal sightline.
const LATERAL_PEEK_OFFSET: f32 = 24.0;

/// Observer count threshold below which batch evaluation stays single-threaded.
const PARALLEL_OBSERVER_THRESHOLD: usize = 8;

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
        }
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

/// Uniform 3D spatial hash grid for deterministic, bounded radius queries over [`TrackedEntity`].
#[derive(Debug, Clone)]
pub struct SpatialGrid {
    cell_size: f32,
    inv_cell_size: f32,
    cells: HashMap<(i32, i32, i32), Vec<(usize, Vec3)>>,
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
            cells: HashMap::new(),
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

    /// Convert a finite Z-up point into bounded integer cell coordinates.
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

    /// Clear and rebuild the grid from `entities` in `O(n)` time.
    ///
    /// Entities with non-finite coordinates are safely skipped.
    pub fn rebuild(&mut self, entities: &[TrackedEntity]) {
        self.cells.clear();
        self.entity_count = 0;
        for (idx, entity) in entities.iter().enumerate() {
            let origin = entity.world_origin();
            if let Some(coord) = self.cell_coord(origin) {
                self.cells.entry(coord).or_default().push((idx, origin));
                self.entity_count += 1;
            }
        }
    }

    /// Populate `out` with entity indices within Euclidean `radius` of `origin` in deterministic
    /// ascending index order.
    pub fn query_radius(&self, origin: Vec3, radius: f32, out: &mut Vec<usize>) {
        out.clear();
        if !origin.is_finite() || !radius.is_finite() || radius < 0.0 || self.cells.is_empty() {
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
        let scan_limit = (self.cells.len() as i64).saturating_mul(2).max(64);

        if dx <= max_span && dy <= max_span && dz <= max_span && cell_volume <= scan_limit {
            for cx in min_cell.0..=max_cell.0 {
                for cy in min_cell.1..=max_cell.1 {
                    for cz in min_cell.2..=max_cell.2 {
                        if let Some(bucket) = self.cells.get(&(cx, cy, cz)) {
                            collect_within_radius(bucket, origin, radius_sq, out);
                        }
                    }
                }
            }
        } else {
            for (&(cx, cy, cz), bucket) in &self.cells {
                if cx >= min_cell.0
                    && cx <= max_cell.0
                    && cy >= min_cell.1
                    && cy <= max_cell.1
                    && cz >= min_cell.2
                    && cz <= max_cell.2
                {
                    collect_within_radius(bucket, origin, radius_sq, out);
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

/// Per-client interest state storing entity priority accumulators and the currently visible enemy
/// entity set (also feeding #55 reaction-time/visibility tracking).
#[derive(Debug, Clone, Default)]
pub struct ClientInterestState {
    /// Accumulated per-entity send priority; reset to `0.0` whenever the entity is emitted.
    pub priority_accumulator: HashMap<i32, f32>,
    /// Entity numbers of enemy players that passed PVS + conservative LOS on the latest tick.
    pub visible_enemies: HashSet<i32>,
}

impl ClientInterestState {
    /// Create a fresh, empty [`ClientInterestState`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Borrow the set of enemy player entity numbers visible on the latest tick.
    #[must_use]
    pub const fn visible_enemies(&self) -> &HashSet<i32> {
        &self.visible_enemies
    }

    /// Current accumulated priority for `entity_num` (`0.0` if untracked).
    #[must_use]
    pub fn priority_of(&self, entity_num: i32) -> f32 {
        self.priority_accumulator
            .get(&entity_num)
            .copied()
            .unwrap_or(0.0)
    }

    /// Clear all accumulated priorities and visible enemy records.
    pub fn clear(&mut self) {
        self.priority_accumulator.clear();
        self.visible_enemies.clear();
    }
}

/// Check PVS visibility between `p1` and `p2`, treating unpopulated worlds (no clusters and no
/// assigned BSP areas, such as [`etgold_physics::IbspCollisionWorld::empty`]) as open.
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

/// Clamp a conservative sample point offset from `anchor` against `MASK_OPAQUE` so neither
/// observer peek offsets nor target padding can ever poke *through* a solid wall.
fn clamp_sample_point(world: &dyn CollisionWorld, anchor: Vec3, desired: Vec3) -> Vec3 {
    if anchor.distance_squared(desired) <= 1e-4 {
        return anchor;
    }
    let tr = world.box_trace(anchor, desired, Vec3::ZERO, Vec3::ZERO, 0, MASK_OPAQUE);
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

/// Return `true` if a zero-size opaque ray from `start` reaches `end` (`fraction >= 0.99`).
fn ray_reaches(world: &dyn CollisionWorld, start: Vec3, end: Vec3) -> bool {
    let tr = world.box_trace(start, end, Vec3::ZERO, Vec3::ZERO, 0, MASK_OPAQUE);
    !tr.all_solid && !tr.start_solid && tr.fraction >= LOS_CLEAR_FRACTION
}

/// Conservative anti-wallhack visibility test for snapshot filtering.
///
/// - Allies and non-enemy neutral entities bypass enemy LOS hiding (returning `true`; callers still
///   apply distance and PVS culling).
/// - Enemy players are tested against PVS first and then traced with conservative sample rays from
///   `observer.eye_origin` (plus wall-clamped velocity/lateral peek offsets) to the center and
///   padded bounds corners (`ENEMY_LOS_PADDING`) against [`MASK_OPAQUE`].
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

    let unpadded_center = target_origin + (lo + hi) * 0.5;
    if !points_in_pvs(world, observer.eye_origin, target_origin)
        && !points_in_pvs(world, observer.eye_origin, unpadded_center)
    {
        return false;
    }

    // Fast path: direct ray from current eye to target center succeeds in one trace when open.
    if ray_reaches(world, observer.eye_origin, unpadded_center) {
        return true;
    }

    let pad = Vec3::splat(ENEMY_LOS_PADDING);
    let wmin = target_origin + lo - pad;
    let wmax = target_origin + hi + pad;

    // Build wall-clamped target sample points: head, feet, and 8 padded bounding-box corners.
    let raw_target_points = [
        Vec3::new(unpadded_center.x, unpadded_center.y, wmax.z),
        Vec3::new(unpadded_center.x, unpadded_center.y, wmin.z),
        Vec3::new(wmin.x, wmin.y, wmin.z),
        Vec3::new(wmax.x, wmin.y, wmin.z),
        Vec3::new(wmin.x, wmax.y, wmin.z),
        Vec3::new(wmax.x, wmax.y, wmin.z),
        Vec3::new(wmin.x, wmin.y, wmax.z),
        Vec3::new(wmax.x, wmin.y, wmax.z),
        Vec3::new(wmin.x, wmax.y, wmax.z),
        Vec3::new(wmax.x, wmax.y, wmax.z),
    ];

    let mut target_samples = [Vec3::ZERO; 11];
    target_samples[0] = unpadded_center;
    for (i, &raw_pt) in raw_target_points.iter().enumerate() {
        target_samples[i + 1] = clamp_sample_point(world, unpadded_center, raw_pt);
    }

    // Check remaining target samples from current observer eye.
    for &sample_pt in &target_samples[1..] {
        if ray_reaches(world, observer.eye_origin, sample_pt) {
            return true;
        }
    }

    // Build wall-clamped observer peek origins (velocity lookahead + left/right lateral peek).
    let mut peek_origins = [Vec3::ZERO; 3];
    let mut peek_count = 0usize;

    if observer.velocity.is_finite() && observer.velocity.length_squared() > 1.0 {
        let vel_offset =
            (observer.velocity * PEEK_LATENCY_SECS).clamp_length_max(MAX_PEEK_VEL_OFFSET);
        let vel_eye =
            clamp_sample_point(world, observer.eye_origin, observer.eye_origin + vel_offset);
        if vel_eye.distance_squared(observer.eye_origin) > 1.0 {
            peek_origins[peek_count] = vel_eye;
            peek_count += 1;
        }
    }

    let horiz = Vec3::new(
        unpadded_center.x - observer.eye_origin.x,
        unpadded_center.y - observer.eye_origin.y,
        0.0,
    );
    if horiz.length_squared() > 1e-4 {
        let dir = horiz.normalize();
        let right = Vec3::new(dir.y, -dir.x, 0.0);
        for sign in [-1.0_f32, 1.0_f32] {
            let desired = observer.eye_origin + right * (sign * LATERAL_PEEK_OFFSET);
            let clamped = clamp_sample_point(world, observer.eye_origin, desired);
            if clamped.distance_squared(observer.eye_origin) > 1.0 {
                peek_origins[peek_count] = clamped;
                peek_count += 1;
            }
        }
    }

    for &peek_eye in &peek_origins[..peek_count] {
        for &sample_pt in &target_samples {
            if ray_reaches(world, peek_eye, sample_pt) {
                return true;
            }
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

/// Compute the per-tick priority increment for an entity at Euclidean `distance`.
///
/// - Entities within [`NEAR_ENTITY_DISTANCE`] yield `>= 1.0` so they emit every tick (20 Hz).
/// - Entities near or beyond [`FAR_ENTITY_DISTANCE`] yield `~0.125–0.16`, emitting every 4–10
///   ticks (2–5 Hz).
/// - Visible enemy players receive a threat priority boost so they outrank non-threat entities
///   when competing for the MTU byte budget.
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

/// Select relevant, visible entities for `observer` in descending priority order up to
/// `observer.byte_budget`, returning `(sorted_entities, visible_enemy_nums)`.
///
/// - Returned `EntityState` records are sorted by ascending `entity.number` (matching Protocol 84
///   snapshot ordering).
/// - Returned `visible_enemy_nums` are sorted ascending and mirrored into
///   `interest_state.visible_enemies`.
/// - Occluded enemy players are strictly excluded from both returned vectors and from the priority
///   accumulator.
pub fn select_entities_for_observer(
    world: &dyn CollisionWorld,
    grid: &SpatialGrid,
    entities: &[TrackedEntity],
    observer: &ObserverView,
    interest_state: &mut ClientInterestState,
) -> (Vec<EntityState>, Vec<i32>) {
    interest_state.visible_enemies.clear();

    if !observer.eye_origin.is_finite()
        || !observer.view_distance.is_finite()
        || observer.view_distance <= 0.0
    {
        interest_state.priority_accumulator.clear();
        return (Vec::new(), Vec::new());
    }

    let mut candidate_indices = Vec::new();
    grid.query_radius(
        observer.eye_origin,
        observer.view_distance,
        &mut candidate_indices,
    );

    let mut relevant_nums = HashSet::with_capacity(candidate_indices.len());
    let mut eligible: Vec<(f32, usize)> = Vec::with_capacity(candidate_indices.len());
    let mut visible_enemy_nums: Vec<i32> = Vec::new();
    let mut forced_exposed_occupants: HashSet<i32> = HashSet::new();

    for &idx in &candidate_indices {
        let Some(entity) = entities.get(idx) else {
            continue;
        };
        if entity.state.number == observer.client_num {
            continue;
        }
        let origin = entity.world_origin();
        if !origin.is_finite() {
            continue;
        }
        let dist = observer.eye_origin.distance(origin);
        if dist > observer.view_distance {
            continue;
        }

        let is_enemy_target =
            (entity.is_player || entity.is_vehicle) && observer.team.is_enemy_of(entity.team);
        if is_enemy_target {
            if !is_enemy_visible(world, observer, entity) {
                continue;
            }
            interest_state.visible_enemies.insert(entity.state.number);
            visible_enemy_nums.push(entity.state.number);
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
                if occ != observer.client_num {
                    forced_exposed_occupants.insert(occ);
                }
            }
        }

        relevant_nums.insert(entity.state.number);
        let inc =
            entity_priority_increment(dist, entity.is_player || entity.is_vehicle, is_enemy_target);
        let acc = interest_state
            .priority_accumulator
            .entry(entity.state.number)
            .or_insert(0.0);
        *acc = (*acc + inc).min(MAX_ACCUMULATED_PRIORITY);
        let score = *acc;

        if score >= PRIORITY_SEND_THRESHOLD {
            eligible.push((score, idx));
        }
    }

    // Guarantee that exposed occupants of any visible vehicle (e.g. tank top MG gunner, transport
    // truck bed passengers) are included in the snapshot even if an individual point trace to the
    // occupant's body was clipped by the vehicle hull or turret (plan §7b.3, issue #58).
    if !forced_exposed_occupants.is_empty() {
        for (idx, entity) in entities.iter().enumerate() {
            let num = entity.state.number;
            if !forced_exposed_occupants.contains(&num) || relevant_nums.contains(&num) {
                continue;
            }
            let origin = entity.world_origin();
            if !origin.is_finite() {
                continue;
            }
            if observer.team.is_enemy_of(entity.team) {
                interest_state.visible_enemies.insert(num);
                visible_enemy_nums.push(num);
            }
            relevant_nums.insert(num);
            let dist = observer.eye_origin.distance(origin);
            let inc = entity_priority_increment(dist, true, observer.team.is_enemy_of(entity.team))
                .max(PRIORITY_SEND_THRESHOLD);
            let acc = interest_state
                .priority_accumulator
                .entry(num)
                .or_insert(0.0);
            *acc = (*acc + inc)
                .max(PRIORITY_SEND_THRESHOLD)
                .min(MAX_ACCUMULATED_PRIORITY);
            eligible.push((*acc, idx));
        }
    }

    // Prune entities that left range, PVS, or visibility so the map cannot grow unbounded.
    interest_state
        .priority_accumulator
        .retain(|num, _| relevant_nums.contains(num));

    // Highest accumulated priority first; deterministic tie-break on ascending entity number.
    eligible.sort_by(|&(score_a, idx_a), &(score_b, idx_b)| {
        score_b.total_cmp(&score_a).then_with(|| {
            entities[idx_a]
                .state
                .number
                .cmp(&entities[idx_b].state.number)
        })
    });

    let mut used_bytes = 0usize;
    let mut selected = Vec::new();
    for (_score, idx) in eligible {
        let entity = &entities[idx];
        let cost = entity.estimated_wire_bytes.max(1);
        if used_bytes.saturating_add(cost) > observer.byte_budget {
            continue;
        }
        used_bytes += cost;
        selected.push(entity.state);
        if let Some(acc) = interest_state
            .priority_accumulator
            .get_mut(&entity.state.number)
        {
            *acc = 0.0;
        }
    }

    selected.sort_by_key(|state| state.number);
    visible_enemy_nums.sort_unstable();
    visible_enemy_nums.dedup();

    (selected, visible_enemy_nums)
}

/// Evaluate interest management for a batch of `observers` and their corresponding `states` in
/// parallel using [`std::thread::scope`], partitioning across up to `max_threads` workers.
///
/// Falls back to single-threaded execution for small observer counts (`<= 8`) or `max_threads <= 1`.
/// Results are returned in exact `observers` index order and match sequential evaluation.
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
        return observers[..count]
            .iter()
            .zip(states[..count].iter_mut())
            .map(|(obs, st)| select_entities_for_observer(world, grid, entities, obs, st))
            .collect();
    }

    let worker_count = max_threads.min(count);
    let chunk_size = count.div_ceil(worker_count);
    let mut results = Vec::with_capacity(count);

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(worker_count);
        for (obs_chunk, state_chunk) in observers[..count]
            .chunks(chunk_size)
            .zip(states[..count].chunks_mut(chunk_size))
        {
            handles.push(scope.spawn(move || {
                obs_chunk
                    .iter()
                    .zip(state_chunk.iter_mut())
                    .map(|(obs, st)| select_entities_for_observer(world, grid, entities, obs, st))
                    .collect::<Vec<_>>()
            }));
        }

        for handle in handles {
            match handle.join() {
                Ok(chunk_results) => results.extend(chunk_results),
                Err(_) => {
                    tracing::error!("interest worker thread panicked during parallel evaluation");
                }
            }
        }
    });

    results
}

#[cfg(test)]
mod tests {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspMap, BspModel,
        BspNode, BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };
    use etgold_net::EntityState;
    use etgold_physics::{CONTENTS_SOLID, IbspCollisionWorld};
    use glam::Vec3;

    use super::{
        COARSE_SOUND_QUANT_STEP, ClientInterestState, DEFAULT_CELL_SIZE,
        DEFAULT_SNAPSHOT_MTU_BUDGET, EntityTeam, ObserverView, SpatialGrid, TrackedEntity,
        evaluate_interest_parallel, is_enemy_visible, quantize_out_of_sight_sound_origin,
        select_entities_for_observer,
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

    /// Build a real IBSP v47 collision world containing a tall, wide solid opaque wall spanning
    /// `x in [-32, 32]`, `y in [-512, 512]`, `z in [-512, 512]`.
    fn make_wall_world() -> IbspCollisionWorld {
        let shaders = vec![BspShader {
            name: "textures/test/solid_wall".to_owned(),
            surface_flags: 0,
            content_flags: CONTENTS_SOLID as i32,
        }];
        let mut planes = vec![BspPlane {
            normal: Vec3::X,
            dist: 0.0,
        }];
        let mut brush_sides = Vec::new();
        let mut brushes = Vec::new();

        let wall_brush = make_axial_box_brush(
            &mut planes,
            &mut brush_sides,
            &mut brushes,
            Vec3::new(-32.0, -512.0, -512.0),
            Vec3::new(32.0, 512.0, 512.0),
            0,
        );

        let nodes = vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-1024, -1024, -1024],
            maxs: [1024, 1024, 1024],
        }];
        let leaf_brushes = vec![wall_brush];
        let leaves = vec![
            BspLeaf {
                cluster: 0,
                area: 0,
                mins: [0, -1024, -1024],
                maxs: [1024, 1024, 1024],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: 1,
            },
            BspLeaf {
                cluster: 0,
                area: 0,
                mins: [-1024, -1024, -1024],
                maxs: [0, 1024, 1024],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: 1,
            },
        ];
        let models = vec![BspModel {
            mins: Vec3::new(-1024.0, -1024.0, -1024.0),
            maxs: Vec3::new(1024.0, 1024.0, 1024.0),
            first_face: 0,
            num_faces: 0,
            first_brush: wall_brush,
            num_brushes: 1,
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
}
