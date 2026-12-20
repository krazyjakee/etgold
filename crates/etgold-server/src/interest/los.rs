//! Conservative anti-wallhack line-of-sight visibility, symmetric eye-to-eye ray caching, and
//! coarse out-of-sight sound quantization.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use etgold_physics::{
    CONTENTS_TRANSLUCENT, CollisionWorld, MASK_OPAQUE, SURF_ALPHASHADOW, SURF_GLASS, SURF_NONSOLID,
    TraceResult,
};
use glam::Vec3;

use super::grid::{ObserverView, TrackedEntity};

/// Conservative padding (Quake units) applied to enemy player bounding boxes during visibility
/// ray tests to absorb network latency and corner peeking without pop-in.
pub const ENEMY_LOS_PADDING: f32 = 36.0;

/// Coarse spatial grid step (Quake units) used to quantize out-of-sight sound origins so players
/// can still judge sound direction without gaining pinpoint aim through solid geometry.
pub const COARSE_SOUND_QUANT_STEP: f32 = 128.0;

/// Content mask used for line-of-sight traces (excludes water, fog, clips, and triggers; solid
/// translucent surfaces such as glass/grates are penetrated via [`is_translucent_hit`]).
pub const LOS_OPAQUE_MASK: u32 = MASK_OPAQUE;

/// Minimum trace fraction considered an unobstructed line of sight to a target sample point.
const LOS_CLEAR_FRACTION: f32 = 0.99;

/// Surface flags denoting see-through solid geometry (glass, alpha-tested grates/foliage,
/// non-solid decorative surfaces) that must not block enemy line of sight.
const LOS_TRANSLUCENT_SURFACE_FLAGS: u32 = SURF_GLASS | SURF_ALPHASHADOW | SURF_NONSOLID;

/// Maximum consecutive translucent/glass surfaces a single LOS ray may penetrate.
const MAX_TRANSLUCENT_STEPS: usize = 4;

/// Conservative velocity lookahead window (seconds) for observer/target peek allowance.
const PEEK_LATENCY_SECS: f32 = 0.15;

/// Maximum displacement (Quake units) applied from linear velocity during LOS sampling.
const MAX_PEEK_VEL_OFFSET: f32 = 64.0;

/// Lateral peek offset (Quake units) along world-cardinal axes around the observer eye.
const LATERAL_PEEK_OFFSET: f32 = 24.0;

/// Maximum observer count using the flat upper-triangular symmetric eye-to-eye ray cache.
const MAX_SYMMETRIC_CACHE_OBSERVERS: usize = 512;

/// Number of ticks a deeply occluded negative LOS verdict may be reused when neither endpoint
/// moves or changes velocity (4 ticks = 200 ms at 20 Hz).
pub(super) const TEMPORAL_LOS_TTL_TICKS: u64 = 4;

/// Spatial sound event routed for a specific observer with exact origin when the source entity is
/// visible/relevant and coarsely quantized origin ([`COARSE_SOUND_QUANT_STEP`]) when out of sight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuantizedSoundOrigin {
    /// Source entity number that emitted the sound.
    pub source_entity_num: i32,
    /// Routed native Z-up sound origin (exact if visible, quantized to 128u grid if hidden).
    pub origin: Vec3,
    /// `true` when the source entity is visible/relevant to the observer; `false` when quantized.
    pub in_line_of_sight: bool,
}

/// Check PVS visibility between `p1` and `p2`, treating unpopulated worlds (no clusters and no
/// assigned BSP areas, such as [`etgold_physics::IbspCollisionWorld::empty`]) as open.
#[inline]
pub(super) fn points_in_pvs(world: &dyn CollisionWorld, p1: Vec3, p2: Vec3) -> bool {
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

/// Precomputed BSP/EGW leaf `(cluster, area)` for a single 3D point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PointPvs {
    pub cluster: i32,
    pub area: i32,
}

impl Default for PointPvs {
    fn default() -> Self {
        Self {
            cluster: -1,
            area: -1,
        }
    }
}

impl PointPvs {
    #[inline]
    pub(super) fn compute(world: &dyn CollisionWorld, point: Vec3) -> Self {
        if !point.is_finite() {
            return Self::default();
        }
        let leaf = world.point_leafnum(point);
        Self {
            cluster: world.leaf_cluster(leaf),
            area: world.leaf_area(leaf),
        }
    }
}

/// Precomputed per-tick world PVS capability flags (`num_clusters > 0`, `has_vis_bytes`).
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct WorldPvsMode {
    pub has_clusters: bool,
    pub has_vis: bool,
}

impl WorldPvsMode {
    #[inline]
    pub(super) fn detect(world: &dyn CollisionWorld) -> Self {
        let has_clusters = world.num_clusters() > 0;
        let has_vis = has_clusters && world.cluster_pvs(0).is_some();
        Self {
            has_clusters,
            has_vis,
        }
    }
}

/// Precomputed `(cluster, area)` entries for an observer's primary eye and optional chase camera.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct ObserverPvs {
    pub eye: PointPvs,
    pub chase_eye: Option<PointPvs>,
    pub chase_pivot: Option<PointPvs>,
}

/// `O(1)` PVS + area-portal check using a pre-fetched cluster PVS bitset row for `a`, semantically
/// identical to [`points_in_pvs`] without repeating BSP tree walks or EGW portal scans.
#[inline]
pub(super) fn pvs_point_visible_with_row(
    world: &dyn CollisionWorld,
    mode: WorldPvsMode,
    a: PointPvs,
    a_pvs_row: Option<&[u8]>,
    b: PointPvs,
) -> bool {
    if mode.has_clusters {
        if mode.has_vis {
            let Some(mask) = a_pvs_row else {
                return false;
            };
            let Ok(c2) = usize::try_from(b.cluster) else {
                return false;
            };
            if !mask
                .get(c2 >> 3)
                .is_some_and(|&byte| (byte & (1_u8 << (c2 & 7))) != 0)
            {
                return false;
            }
        }
        return world.areas_connected(a.area, b.area);
    }
    if a.area >= 0 && b.area >= 0 {
        return world.areas_connected(a.area, b.area);
    }
    true
}

/// `O(1)` PVS + area-portal visibility check between two precomputed [`PointPvs`] values.
#[inline]
pub(super) fn pvs_points_visible(
    world: &dyn CollisionWorld,
    mode: WorldPvsMode,
    a: PointPvs,
    b: PointPvs,
) -> bool {
    let row = if mode.has_vis {
        world.cluster_pvs(a.cluster)
    } else {
        None
    };
    pvs_point_visible_with_row(world, mode, a, row, b)
}

/// Trace-free base geometry (`origin`, `center`, `head`, `feet`) computed once per entity per
/// tick so direct LOS rays never require wall-clamped `PrecomputedTargetSamples`.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct TargetBaseGeom {
    pub origin: Vec3,
    pub center: Vec3,
    pub head: Vec3,
    pub feet: Vec3,
    pub valid: bool,
}

impl TargetBaseGeom {
    #[inline]
    pub(super) fn compute(target: &TrackedEntity) -> Self {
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
        Self {
            origin,
            center,
            head,
            feet,
            valid: true,
        }
    }
}

#[inline]
const fn is_translucent_hit(tr: &TraceResult) -> bool {
    (tr.contents & CONTENTS_TRANSLUCENT) != 0
        || (tr.surface_flags & LOS_TRANSLUCENT_SURFACE_FLAGS) != 0
}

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

    if let Some(clear) = world.los_ray_clear(
        start,
        end,
        LOS_OPAQUE_MASK,
        CONTENTS_TRANSLUCENT,
        LOS_TRANSLUCENT_SURFACE_FLAGS,
        LOS_CLEAR_FRACTION,
    ) {
        return clear;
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

/// Precomputed per-entity LOS target sample geometry built ONCE per tick (`O(N)`).
///
/// Unpadded `center`, `head`, and `feet` are traced directly (never clamped from `center`, so
/// enemies peeking over window sills or visible under low gaps are never pulled behind cover).
/// Four horizontal padded silhouette corners and an optional velocity-ahead point are wall-clamped
/// once from `head` so padding cannot poke through solid walls.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct PrecomputedTargetSamples {
    pub origin: Vec3,
    pub center: Vec3,
    pub head: Vec3,
    pub feet: Vec3,
    pub padded_corners: [Vec3; 4],
    pub vel_ahead: Option<Vec3>,
    pub valid: bool,
}

impl PrecomputedTargetSamples {
    pub(super) fn compute(world: &dyn CollisionWorld, target: &TrackedEntity) -> Self {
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

/// Precomputed per-observer wall-clamped peek origins built ONCE per tick (`O(M)`).
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct PrecomputedObserverPeeks {
    pub eye: Vec3,
    pub vel_eye: Option<Vec3>,
    pub cardinal_peeks: [Option<Vec3>; 4],
    /// Optional wall-clamped secondary anchor (e.g. chase camera pivot above a tank hull) tested
    /// only if rays from [`Self::eye`] fail.
    pub anchor_eye: Option<Vec3>,
    pub valid: bool,
}

impl PrecomputedObserverPeeks {
    pub(super) fn compute_eye_only(observer: &ObserverView) -> Self {
        let eye = observer.eye_origin;
        if !eye.is_finite() {
            return Self::default();
        }
        Self {
            eye,
            vel_eye: None,
            cardinal_peeks: [None; 4],
            anchor_eye: None,
            valid: true,
        }
    }

    pub(super) fn compute(world: &dyn CollisionWorld, observer: &ObserverView) -> Self {
        Self::compute_from_eye(world, observer.eye_origin, observer.velocity, None)
    }

    pub(super) fn compute_chase(
        world: &dyn CollisionWorld,
        observer: &ObserverView,
    ) -> Option<Self> {
        let chase = observer.chase_camera?;
        let peeks = Self::compute_from_eye(
            world,
            chase.eye_origin,
            observer.velocity,
            chase.pivot_origin,
        );
        peeks.valid.then_some(peeks)
    }

    fn compute_from_eye(
        world: &dyn CollisionWorld,
        eye: Vec3,
        velocity: Vec3,
        anchor_eye: Option<Vec3>,
    ) -> Self {
        if !eye.is_finite() {
            return Self::default();
        }

        let vel_eye = if velocity.is_finite() && velocity.length_squared() > 1.0 {
            let vel_offset = (velocity * PEEK_LATENCY_SECS).clamp_length_max(MAX_PEEK_VEL_OFFSET);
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

        let anchor_eye = anchor_eye.filter(|p| p.is_finite() && p.distance_squared(eye) > 1.0);

        Self {
            eye,
            vel_eye,
            cardinal_peeks,
            anchor_eye,
            valid: true,
        }
    }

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
/// `2` = blocked).
///
/// Rays are always traced in the canonical direction `eye[lo] -> eye[hi]` (`lo < hi`) so results
/// are deterministic across sequential and parallel evaluation regardless of scheduling order.
#[derive(Debug, Default)]
pub(super) struct SymmetricRayCache {
    dim: usize,
    slots: Vec<AtomicU8>,
}

impl SymmetricRayCache {
    pub(super) fn reset(&mut self, observer_count: usize) {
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

    #[inline]
    pub(super) fn test_eye_pair(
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

/// Shared read-only precomputed per-tick LOS and PVS context passed to all worker threads.
pub(crate) struct TickContext<'a> {
    pub(super) world_pvs_mode: WorldPvsMode,
    pub(super) entity_pvs: &'a [(PointPvs, PointPvs)],
    pub(super) entity_base_geom: &'a [TargetBaseGeom],
    pub(super) target_samples: &'a [OnceLock<PrecomputedTargetSamples>],
    pub(super) observer_pvs: &'a [ObserverPvs],
    pub(super) observer_peeks: &'a [PrecomputedObserverPeeks],
    pub(super) observer_chase_peeks: &'a [Option<PrecomputedObserverPeeks>],
    pub(super) entity_to_observer: &'a [u32],
    pub(super) sym_cache: &'a SymmetricRayCache,
}

/// Evaluate conservative enemy LOS using precomputed `O(1)` PVS `(cluster, area)` entries,
/// trace-free [`TargetBaseGeom`] for direct rays, thread-safe lazy [`OnceLock`] initialization of
/// wall-clamped [`PrecomputedTargetSamples`] on first direct-ray miss, precomputed `O(M)`
/// observer peeks, and optional symmetric eye-to-eye ray caching.
#[allow(clippy::too_many_arguments)]
pub(super) fn is_enemy_visible_lazy(
    world: &dyn CollisionWorld,
    pvs_mode: WorldPvsMode,
    observer_peeks: &PrecomputedObserverPeeks,
    eye_pvs: PointPvs,
    eye_pvs_row: Option<&[u8]>,
    anchor_pvs: Option<PointPvs>,
    target_entity: &TrackedEntity,
    target_geom: &TargetBaseGeom,
    target_pvs: (PointPvs, PointPvs),
    lazy_samples: &OnceLock<PrecomputedTargetSamples>,
    sym_probe: Option<(
        &SymmetricRayCache,
        usize,
        usize,
        &[PrecomputedObserverPeeks],
    )>,
) -> bool {
    if !observer_peeks.valid || !target_geom.valid {
        return false;
    }

    let eye = observer_peeks.eye;
    let head_distinct_from_center = target_geom.head.distance_squared(target_geom.center) > 1e-2;
    let eye_in_pvs =
        pvs_point_visible_with_row(world, pvs_mode, eye_pvs, eye_pvs_row, target_pvs.0)
            || pvs_point_visible_with_row(world, pvs_mode, eye_pvs, eye_pvs_row, target_pvs.1);

    if eye_in_pvs {
        let (sym_eye_clear, other_eye) =
            if let Some((sym_cache, obs_i, other_i, all_peeks)) = sym_probe {
                (
                    sym_cache.test_eye_pair(world, obs_i, other_i, all_peeks),
                    all_peeks.get(other_i).map(|p| p.eye),
                )
            } else {
                (None, None)
            };
        if sym_eye_clear == Some(true) {
            return true;
        }

        if ray_reaches(world, eye, target_geom.center) {
            return true;
        }

        let head_already_tested_sym = sym_eye_clear.is_some()
            && other_eye.is_some_and(|oe| oe.distance_squared(target_geom.head) <= 1.0);
        if head_distinct_from_center
            && !head_already_tested_sym
            && ray_reaches(world, eye, target_geom.head)
        {
            return true;
        }

        if target_geom.feet.distance_squared(target_geom.center) > 1e-2
            && ray_reaches(world, eye, target_geom.feet)
        {
            return true;
        }

        // First direct-ray miss: lazily compute and cache wall-clamped padded corners +
        // velocity-ahead sample once per tick across all worker threads.
        let target_samples =
            lazy_samples.get_or_init(|| PrecomputedTargetSamples::compute(world, target_entity));
        if !target_samples.valid {
            return false;
        }

        for &corner in &target_samples.padded_corners {
            if corner.distance_squared(target_samples.head) > 1e-2
                && ray_reaches(world, eye, corner)
            {
                return true;
            }
        }

        if let Some(vel_pt) = target_samples.vel_ahead
            && ray_reaches(world, eye, vel_pt)
        {
            return true;
        }

        let primary_peek_target = if head_distinct_from_center {
            target_geom.head
        } else {
            target_geom.center
        };
        if let Some(vel_eye) = observer_peeks.vel_eye
            && ray_reaches(world, vel_eye, primary_peek_target)
        {
            return true;
        }

        for peek_eye in observer_peeks
            .perpendicular_peeks(target_geom.center)
            .into_iter()
            .flatten()
        {
            if ray_reaches(world, peek_eye, primary_peek_target) {
                return true;
            }
        }
    }

    if let Some(anchor) = observer_peeks.anchor_eye {
        let anchor_in_pvs = if let Some(ap) = anchor_pvs {
            pvs_points_visible(world, pvs_mode, ap, target_pvs.0)
                || pvs_points_visible(world, pvs_mode, ap, target_pvs.1)
        } else {
            points_in_pvs(world, anchor, target_geom.origin)
                || points_in_pvs(world, anchor, target_geom.center)
        };
        if anchor_in_pvs {
            if ray_reaches(world, anchor, target_geom.center) {
                return true;
            }
            if head_distinct_from_center && ray_reaches(world, anchor, target_geom.head) {
                return true;
            }
        }
    }

    false
}

/// Evaluate conservative enemy LOS using precomputed `O(N)` target samples, precomputed `O(M)`
/// observer peeks, optional symmetric eye-to-eye ray caching, and at most 12 rays worst-case.
pub(super) fn is_enemy_visible_precomputed(
    world: &dyn CollisionWorld,
    observer_peeks: &PrecomputedObserverPeeks,
    target_samples: &PrecomputedTargetSamples,
    sym_probe: Option<(
        &SymmetricRayCache,
        usize,
        usize,
        &[PrecomputedObserverPeeks],
    )>,
) -> bool {
    if !observer_peeks.valid || !target_samples.valid {
        return false;
    }

    let eye = observer_peeks.eye;
    let head_distinct_from_center =
        target_samples.head.distance_squared(target_samples.center) > 1e-2;
    let eye_in_pvs = points_in_pvs(world, eye, target_samples.origin)
        || points_in_pvs(world, eye, target_samples.center);

    if eye_in_pvs {
        let (sym_eye_clear, other_eye) =
            if let Some((sym_cache, obs_i, other_i, all_peeks)) = sym_probe {
                (
                    sym_cache.test_eye_pair(world, obs_i, other_i, all_peeks),
                    all_peeks.get(other_i).map(|p| p.eye),
                )
            } else {
                (None, None)
            };
        if sym_eye_clear == Some(true) {
            return true;
        }

        if ray_reaches(world, eye, target_samples.center) {
            return true;
        }

        let head_already_tested_sym = sym_eye_clear.is_some()
            && other_eye.is_some_and(|oe| oe.distance_squared(target_samples.head) <= 1.0);
        if head_distinct_from_center
            && !head_already_tested_sym
            && ray_reaches(world, eye, target_samples.head)
        {
            return true;
        }

        if target_samples.feet.distance_squared(target_samples.center) > 1e-2
            && ray_reaches(world, eye, target_samples.feet)
        {
            return true;
        }

        for &corner in &target_samples.padded_corners {
            if corner.distance_squared(target_samples.head) > 1e-2
                && ray_reaches(world, eye, corner)
            {
                return true;
            }
        }

        if let Some(vel_pt) = target_samples.vel_ahead
            && ray_reaches(world, eye, vel_pt)
        {
            return true;
        }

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

        for peek_eye in observer_peeks
            .perpendicular_peeks(target_samples.center)
            .into_iter()
            .flatten()
        {
            if ray_reaches(world, peek_eye, primary_peek_target) {
                return true;
            }
        }
    }

    if let Some(anchor) = observer_peeks.anchor_eye
        && (points_in_pvs(world, anchor, target_samples.origin)
            || points_in_pvs(world, anchor, target_samples.center))
    {
        if ray_reaches(world, anchor, target_samples.center) {
            return true;
        }
        if head_distinct_from_center && ray_reaches(world, anchor, target_samples.head) {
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
    let primary_in_pvs = points_in_pvs(world, observer.eye_origin, target_origin)
        || points_in_pvs(world, observer.eye_origin, center);

    if primary_in_pvs {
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
    } else if observer.chase_camera.is_none() {
        return false;
    }

    let target_samples = PrecomputedTargetSamples::compute(world, target);
    if primary_in_pvs {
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

        let primary_peek_target =
            if target_samples.head.distance_squared(target_samples.center) > 1e-2 {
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
    }

    if let Some(chase_peeks) = PrecomputedObserverPeeks::compute_chase(world, observer)
        && is_enemy_visible_precomputed(world, &chase_peeks, &target_samples, None)
    {
        return true;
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
/// currently visible/relevant entity numbers are `visible_entity_nums` (sorted ascending).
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
