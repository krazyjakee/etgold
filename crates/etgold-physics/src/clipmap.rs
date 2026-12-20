//! Exact native Z-up id Tech 3 / W:ET BSP ClipMap (`CM_BoxTrace`, `CM_TransformedBoxTrace`,
//! `CM_PointContents`, `CM_TempBoxModel`), including ET's capsule traces (`capsule = qtrue`:
//! `trap_TraceCapsule`, `trap_CM_CapsuleTrace`, `trap_CM_TransformedCapsuleTrace`).

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use etgold_bsp::BspMap;
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::collision_world::CollisionWorld;
use crate::contents::{ENTITYNUM_NONE, ENTITYNUM_WORLD};
use crate::egw_collision::EgwCollisionWorld;
use crate::patch_collide::PatchCollide;

mod capsule;
mod load;
mod tree;

pub(crate) use tree::{BrushClipMode, test_box_in_brush_planes, trace_through_brush_planes};

/// Result of a swept box/ray trace matching id Tech 3 `trace_t`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TraceResult {
    /// `true` if the entire trace segment remained inside solid geometry.
    pub all_solid: bool,
    /// `true` if the trace began inside solid geometry.
    pub start_solid: bool,
    /// Fraction of travel completed in `[0.0, 1.0]` (`1.0` = no collision).
    pub fraction: f32,
    /// Final world-space Z-up position of the swept box origin.
    pub end_pos: Vec3,
    /// Outward unit normal of the impacted plane (zero if `fraction == 1.0`).
    pub plane_normal: Vec3,
    /// Signed plane distance (`plane_normal.dot(p) == plane_dist`).
    pub plane_dist: f32,
    /// Surface flags (`SURF_*`) of the impacted brush side or patch.
    pub surface_flags: u32,
    /// Content flags (`CONTENTS_*`) of the impacted brush or patch.
    pub contents: u32,
    /// Entity number hit (`ENTITYNUM_WORLD` for world geometry, `ENTITYNUM_NONE` if no hit).
    pub entity_num: i32,
}

impl TraceResult {
    /// Construct an unobstructed trace result reaching `end` with `fraction = 1.0`.
    #[must_use]
    pub const fn clear(end: Vec3) -> Self {
        Self {
            all_solid: false,
            start_solid: false,
            fraction: 1.0,
            end_pos: end,
            plane_normal: Vec3::ZERO,
            plane_dist: 0.0,
            surface_flags: 0,
            contents: 0,
            entity_num: ENTITYNUM_NONE,
        }
    }
}

impl Default for TraceResult {
    fn default() -> Self {
        Self::clear(Vec3::ZERO)
    }
}

/// Collision plane with precomputed axial type and signbits matching id Tech 3 `cplane_t`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClipPlane {
    /// Unit plane normal in native Z-up space.
    pub normal: Vec3,
    /// Signed plane distance (`normal.dot(p) == dist`).
    pub dist: f32,
    /// Axial classification: `0 = +X`, `1 = +Y`, `2 = +Z`, `3 = non-axial`.
    pub plane_type: u8,
    /// Bitmask of negative normal components: bit 0 (`x < 0`), bit 1 (`y < 0`), bit 2 (`z < 0`).
    pub signbits: u8,
}

impl ClipPlane {
    /// Construct a [`ClipPlane`] and precompute its axial classification and signbits.
    #[must_use]
    pub fn new(normal: Vec3, dist: f32) -> Self {
        let plane_type = if normal.x == 1.0 {
            0
        } else if normal.y == 1.0 {
            1
        } else if normal.z == 1.0 {
            2
        } else {
            3
        };

        let mut signbits = 0_u8;
        if normal.x < 0.0 {
            signbits |= 1;
        }
        if normal.y < 0.0 {
            signbits |= 2;
        }
        if normal.z < 0.0 {
            signbits |= 4;
        }

        Self {
            normal,
            dist,
            plane_type,
            signbits,
        }
    }

    /// Signed distance from `point` to this plane.
    #[inline]
    #[must_use]
    pub fn signed_distance(&self, point: Vec3) -> f32 {
        match self.plane_type {
            0 => point.x - self.dist,
            1 => point.y - self.dist,
            2 => point.z - self.dist,
            _ => self.normal.dot(point) - self.dist,
        }
    }
}

/// Sentinel [`ClipPlane`] marking an out-of-bounds plane index from a malformed BSP.
pub(crate) const INVALID_CLIP_PLANE: ClipPlane = ClipPlane {
    normal: Vec3::ZERO,
    dist: 0.0,
    plane_type: u8::MAX,
    signbits: 0,
};

/// Internal BSP node in the collision tree with its splitting [`ClipPlane`] embedded inline.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ClipNode {
    plane: ClipPlane,
    children: [i32; 2],
}

/// Leaf node referencing contiguous slices in [`ClipMap::leaf_brushes`] and [`ClipMap::leaf_patches`].
#[derive(Debug, Clone, Copy, Default)]
struct ClipLeaf {
    first_brush: u32,
    num_brushes: u32,
    first_patch: u32,
    num_patches: u32,
}

/// Single side of a convex collision brush with its [`ClipPlane`] embedded inline.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ClipBrushSide {
    plane: ClipPlane,
    surface_flags: u32,
}

/// Convex collision brush with tight axial bounds (when axial sides are present).
#[derive(Debug, Clone)]
struct ClipBrush {
    contents: u32,
    mins: Vec3,
    maxs: Vec3,
    first_side: u32,
    num_sides: u32,
}

/// Worldspawn (`0`) or inline brush model (`1..`) collision entry.
#[derive(Debug, Clone, Copy)]
struct ClipModel {
    mins: Vec3,
    maxs: Vec3,
    /// Precomputed `RadiusFromBounds(mins, maxs)` (`mins.abs().max(maxs.abs()).length()`) so
    /// rotated conservative world-space AABB broadphase checks never invoke `sqrt` per query.
    radius: f32,
    /// Precomputed `mins.cmple(maxs).all()` (whether `[mins, maxs]` is a non-inverted AABB).
    bounds_valid: bool,
    leaf: ClipLeaf,
}

impl ClipModel {
    /// Conservative world-space AABB `(mins, maxs)` for this model placed at `origin`, using the
    /// precomputed bounding-sphere `radius` when `rotated` is `true`.
    #[inline]
    fn conservative_world_bounds_rotated(&self, origin: Vec3, rotated: bool) -> (Vec3, Vec3) {
        if rotated {
            let ext = Vec3::splat(self.radius);
            (origin - ext, origin + ext)
        } else {
            (origin + self.mins, origin + self.maxs)
        }
    }

    /// Conservative world-space AABB `(mins, maxs)` for this model placed at `origin` with Euler
    /// angles `angles_deg`, using the precomputed bounding-sphere `radius` when rotated.
    #[inline]
    fn conservative_world_bounds(&self, origin: Vec3, angles_deg: Vec3) -> (Vec3, Vec3) {
        crate::spatial_util::conservative_world_bounds(
            self.mins,
            self.maxs,
            self.radius,
            origin,
            angles_deg,
        )
    }
}

/// Broadphase lookup result for an inline model's conservative world-space AABB.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ModelWorldBounds {
    /// Valid conservative world-space AABB `(mins, maxs)`.
    Bounds(Vec3, Vec3),
    /// Model exists (or `model_idx == 0` on an empty map) but has no valid AABB to cull with.
    Unbounded,
    /// `model_idx > 0` does not exist in `ClipMap::models` or has no brushes/patches to collide.
    Missing,
}

/// `RADIUS_EPSILON` from `cm_trace.c`: extra radius used when solving capsule/sphere and
/// capsule/cylinder intersections.
pub const RADIUS_EPSILON: f32 = 1.0;

/// Oriented capsule description matching id Tech 3 / ET `sphere_t` (`cm_local.h`).
///
/// The capsule is the set of points within `radius` of the segment
/// `[center - offset, center + offset]`; for an upright capsule
/// `offset = (0, 0, halfheight - radius)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TraceSphere {
    /// Sphere radius (`min(halfwidth, halfheight)` of the symmetric box).
    pub radius: f32,
    /// Half height of the capsule (`size[1][2]` of the symmetric box).
    pub half_height: f32,
    /// Offset from the capsule centre to the centre of the top sphere (bottom sphere is `-offset`).
    pub offset: Vec3,
}

impl TraceSphere {
    /// Upright capsule for a symmetric box with half sizes `size_maxs` (`CM_Trace` default sphere):
    /// `radius = min(size[1][0], size[1][2])`, `offset = (0, 0, size[1][2] - radius)`.
    #[must_use]
    pub fn from_symmetric_size(size_maxs: Vec3) -> Self {
        let radius = if size_maxs.x > size_maxs.z {
            size_maxs.z
        } else {
            size_maxs.x
        };
        Self {
            radius,
            half_height: size_maxs.z,
            offset: Vec3::new(0.0, 0.0, size_maxs.z - radius),
        }
    }
}

/// How `CM_Trace` sweeps the volume: plain box, default upright capsule, or an explicit
/// (possibly rotated) sphere from `CM_TransformedBoxTrace`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum SphereMode {
    Box,
    Capsule,
    Explicit(TraceSphere),
}

/// Per-trace working state (stack-allocated, zero heap allocations in common cases).
pub(crate) struct TraceWork {
    pub(crate) start: Vec3,
    pub(crate) end: Vec3,
    pub(crate) extents: Vec3,
    pub(crate) bounds_mins: Vec3,
    pub(crate) bounds_maxs: Vec3,
    /// Precomputed AABB corner offsets indexed by `plane.signbits` (`0..8`).
    offsets: [Vec3; 8],
    pub(crate) is_point: bool,
    brush_mask: u32,
    /// Capsule used instead of the box when set (`tw->sphere.use`).
    pub(crate) sphere: Option<TraceSphere>,
    /// Precomputed `start - sphere.offset` for capsule plane clipping.
    start_minus_off: Vec3,
    /// Precomputed `start + sphere.offset` for capsule plane clipping.
    start_plus_off: Vec3,
    /// Precomputed `end - sphere.offset` for capsule plane clipping.
    end_minus_off: Vec3,
    /// Precomputed `end + sphere.offset` for capsule plane clipping.
    end_plus_off: Vec3,
    /// `true` when `sphere` is an upright capsule (`offset == (0, 0, z)` with `z > 0.0`).
    upright_capsule: bool,
    /// `tw->maxOffset = size[1][0] + size[1][1] + size[1][2]`: `CM_TraceThroughTree` expands
    /// every non-axial node plane by this (not by the projected extents).
    pub(crate) max_offset: f32,
}

impl TraceWork {
    fn with_sphere(
        start: Vec3,
        end: Vec3,
        size_mins: Vec3,
        size_maxs: Vec3,
        brush_mask: u32,
        sphere: Option<TraceSphere>,
    ) -> Self {
        let is_point = size_mins == Vec3::ZERO && size_maxs == Vec3::ZERO;
        let mut extents = Vec3::new(
            (-size_mins.x).max(size_maxs.x),
            (-size_mins.y).max(size_maxs.y),
            (-size_mins.z).max(size_maxs.z),
        );

        let mut offsets = [Vec3::ZERO; 8];
        if !is_point {
            for (bits, slot) in offsets.iter_mut().enumerate() {
                *slot = Vec3::new(
                    if (bits & 1) != 0 {
                        size_maxs.x
                    } else {
                        size_mins.x
                    },
                    if (bits & 2) != 0 {
                        size_maxs.y
                    } else {
                        size_mins.y
                    },
                    if (bits & 4) != 0 {
                        size_maxs.z
                    } else {
                        size_mins.z
                    },
                );
            }
        }

        let (
            bounds_mins,
            bounds_maxs,
            start_minus_off,
            start_plus_off,
            end_minus_off,
            end_plus_off,
            upright_capsule,
        ) = if let Some(s) = sphere {
            // `CM_CalcTraceBounds` capsule branch (conservative: whole sweep, +1 epsilon).
            let half = s.offset.abs() + Vec3::splat(s.radius);
            // Tree traversal / broadphase must enclose both the box and the capsule.
            extents = extents.max(half);
            let upright = s.offset.x == 0.0 && s.offset.y == 0.0 && s.offset.z > 0.0;
            (
                start.min(end) - half - Vec3::splat(1.0),
                start.max(end) + half + Vec3::splat(1.0),
                start - s.offset,
                start + s.offset,
                end - s.offset,
                end + s.offset,
                upright,
            )
        } else {
            (
                start.min(end) + size_mins - Vec3::splat(1.0),
                start.max(end) + size_maxs + Vec3::splat(1.0),
                start,
                start,
                end,
                end,
                false,
            )
        };

        Self {
            start,
            end,
            extents,
            bounds_mins,
            bounds_maxs,
            offsets,
            is_point,
            brush_mask,
            sphere,
            start_minus_off,
            start_plus_off,
            end_minus_off,
            end_plus_off,
            upright_capsule,
            max_offset: size_maxs.x + size_maxs.y + size_maxs.z,
        }
    }

    /// Build a hoisted [`BrushClipMode`] selecting point, box, or capsule evaluation once per brush.
    #[inline]
    pub(crate) fn brush_clip_mode(&self) -> BrushClipMode<'_> {
        if let Some(s) = self.sphere {
            BrushClipMode::Capsule {
                radius: s.radius,
                offset: s.offset,
                upright: self.upright_capsule,
                start_minus_off: self.start_minus_off,
                start_plus_off: self.start_plus_off,
                end_minus_off: self.end_minus_off,
                end_plus_off: self.end_plus_off,
            }
        } else if self.is_point {
            BrushClipMode::Point {
                start: self.start,
                end: self.end,
            }
        } else {
            BrushClipMode::Box {
                start: self.start,
                end: self.end,
                offsets: &self.offsets,
            }
        }
    }

    /// Expanded plane distance and the (possibly capsule-offset) start/end points to test against
    /// `plane`, exactly as `CM_TraceThroughBrush` / `CM_TestBoxInBrush` / patch facets do:
    ///
    /// - box: `dist = plane.dist - offsets[signbits]·normal`, points are `tw.start`/`tw.end`;
    /// - capsule: `dist = plane.dist + sphere.radius`, points are shifted by `∓sphere.offset`
    ///   (the capsule end closest to the plane, chosen by `sign(normal·offset)`).
    #[inline]
    pub(crate) fn plane_clip(
        &self,
        normal: Vec3,
        plane_dist: f32,
        signbits: u8,
    ) -> (f32, Vec3, Vec3) {
        if let Some(s) = self.sphere {
            let dist = plane_dist + s.radius;
            let use_minus = if self.upright_capsule {
                normal.z > 0.0
            } else {
                normal.dot(s.offset) > 0.0
            };
            if use_minus {
                (dist, self.start_minus_off, self.end_minus_off)
            } else {
                (dist, self.start_plus_off, self.end_plus_off)
            }
        } else if self.is_point {
            (plane_dist, self.start, self.end)
        } else {
            let dist = plane_dist - self.offsets[(signbits & 7) as usize].dot(normal);
            (dist, self.start, self.end)
        }
    }

    /// [`Self::plane_clip`] for a [`ClipPlane`].
    #[inline]
    pub(crate) fn clip_plane(&self, plane: &ClipPlane) -> (f32, Vec3, Vec3) {
        self.plane_clip(plane.normal, plane.dist, plane.signbits)
    }
}

/// Thread-local monotonic checkcount table replacing per-trace visited sets (`cm.checkcount`).
struct TraceCheckCounts {
    brush_checkcounts: Vec<u32>,
    patch_checkcounts: Vec<u32>,
    checkcount: u32,
}

impl TraceCheckCounts {
    const fn new() -> Self {
        Self {
            brush_checkcounts: Vec::new(),
            patch_checkcounts: Vec::new(),
            checkcount: 0,
        }
    }

    /// Advance the monotonic checkcount for a new trace, resetting tables on `u32` wraparound,
    /// and ensure both tables cover `num_brushes` and `num_patches`.
    #[inline]
    fn begin_trace(&mut self, num_brushes: usize, num_patches: usize) -> u32 {
        self.checkcount = self.checkcount.wrapping_add(1);
        if self.checkcount == 0 {
            self.brush_checkcounts.fill(0);
            self.patch_checkcounts.fill(0);
            self.checkcount = 1;
        }
        if self.brush_checkcounts.len() < num_brushes {
            self.brush_checkcounts.resize(num_brushes, 0);
        }
        if self.patch_checkcounts.len() < num_patches {
            self.patch_checkcounts.resize(num_patches, 0);
        }
        self.checkcount
    }

    /// Mark `brush_idx` as visited for `checkcount`; returns `true` on first visit.
    #[inline]
    fn mark_brush(&mut self, brush_idx: usize, checkcount: u32) -> bool {
        let slot = &mut self.brush_checkcounts[brush_idx];
        if *slot == checkcount {
            return false;
        }
        *slot = checkcount;
        true
    }

    /// Mark `patch_idx` as visited for `checkcount`; returns `true` on first visit.
    #[inline]
    fn mark_patch(&mut self, patch_idx: usize, checkcount: u32) -> bool {
        let slot = &mut self.patch_checkcounts[patch_idx];
        if *slot == checkcount {
            return false;
        }
        *slot = checkcount;
        true
    }
}

thread_local! {
    static TRACE_CHECK_COUNTS: RefCell<TraceCheckCounts> = const { RefCell::new(TraceCheckCounts::new()) };
}

static NEXT_CLIPMAP_CACHE_ID: AtomicU64 = AtomicU64::new(1);

#[inline]
pub(super) fn next_clipmap_cache_id() -> u64 {
    NEXT_CLIPMAP_CACHE_ID.fetch_add(1, Ordering::Relaxed)
}

/// Static IBSP v47 collision data owned by [`ClipMapBackend::Ibsp`].
#[derive(Debug, Clone, Default)]
struct IbspClipData {
    nodes: Vec<ClipNode>,
    leaves: Vec<ClipLeaf>,
    leaf_brushes: Vec<u32>,
    leaf_patches: Vec<u32>,
    brushes: Vec<ClipBrush>,
    brush_sides: Vec<ClipBrushSide>,
    patches: Vec<PatchCollide>,
    models: Vec<ClipModel>,
}

impl IbspClipData {
    #[inline]
    fn model_conservative_world_bounds_rotated(
        &self,
        model_idx: usize,
        origin: Vec3,
        rotated: bool,
    ) -> ModelWorldBounds {
        match self.models.get(model_idx) {
            Some(model)
                if model_idx > 0 && model.leaf.num_brushes == 0 && model.leaf.num_patches == 0 =>
            {
                ModelWorldBounds::Missing
            }
            Some(model) if model.bounds_valid => {
                let (wmin, wmax) = model.conservative_world_bounds_rotated(origin, rotated);
                ModelWorldBounds::Bounds(wmin, wmax)
            }
            Some(_) => ModelWorldBounds::Unbounded,
            None if model_idx > 0 => ModelWorldBounds::Missing,
            None => ModelWorldBounds::Unbounded,
        }
    }

    #[inline]
    fn model_conservative_world_bounds(
        &self,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> ModelWorldBounds {
        match self.models.get(model_idx) {
            Some(model)
                if model_idx > 0 && model.leaf.num_brushes == 0 && model.leaf.num_patches == 0 =>
            {
                ModelWorldBounds::Missing
            }
            Some(model) if model.bounds_valid => {
                let (wmin, wmax) = model.conservative_world_bounds(origin, angles_deg);
                ModelWorldBounds::Bounds(wmin, wmax)
            }
            Some(_) => ModelWorldBounds::Unbounded,
            None if model_idx > 0 => ModelWorldBounds::Missing,
            None => ModelWorldBounds::Unbounded,
        }
    }

    /// Shared `CM_Trace` body for box, capsule and explicit-sphere (transformed) traces.
    #[allow(clippy::too_many_arguments)]
    fn trace_internal(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        brush_mask: u32,
        sphere_mode: SphereMode,
    ) -> TraceResult {
        let mut trace = TraceResult::clear(end);
        if brush_mask == 0 {
            return trace;
        }

        let inline_model = if model_idx > 0 {
            let Some(model) = self.models.get(model_idx) else {
                return trace;
            };
            if model.leaf.num_brushes == 0 && model.leaf.num_patches == 0 {
                return trace;
            }
            Some(model)
        } else {
            None
        };

        // Symmetrize the bounding box around its center, shifting start/end by the offset.
        let offset = (mins + maxs) * 0.5;
        let size_mins = mins - offset;
        let size_maxs = maxs - offset;
        let tw_start = start + offset;
        let tw_end = end + offset;
        let sphere = match sphere_mode {
            SphereMode::Box => None,
            SphereMode::Capsule => Some(TraceSphere::from_symmetric_size(size_maxs)),
            SphereMode::Explicit(s) => Some(s),
        };
        let tw = TraceWork::with_sphere(tw_start, tw_end, size_mins, size_maxs, brush_mask, sphere);

        let is_position_test = start == end;

        if let Some(model) = inline_model {
            // Inline brush models (`*1`, `*2`, ...) store strictly unique brush and patch indices
            // directly from `bsp.models[model_idx]`, so they need neither TLS `RefCell` access nor
            // `brush_checkcounts` / `patch_checkcounts` writes.
            if is_position_test {
                self.position_test_leaf_unique(&model.leaf, &tw, &mut trace);
            } else {
                self.trace_through_leaf_unique(&model.leaf, &tw, &mut trace);
            }
        } else if !self.nodes.is_empty() {
            TRACE_CHECK_COUNTS.with_borrow_mut(|check_counts| {
                let checkcount = check_counts.begin_trace(self.brushes.len(), self.patches.len());
                if is_position_test {
                    self.position_test_tree(0, &tw, &mut trace, check_counts, checkcount);
                } else {
                    self.trace_through_tree(
                        0,
                        0.0,
                        1.0,
                        tw.start,
                        tw.end,
                        &tw,
                        &mut trace,
                        check_counts,
                        checkcount,
                    );
                }
            });
        } else if let Some(model0) = self.models.first() {
            // Fallback for degenerate maps without BSP nodes: `model0.leaf` also contains strictly
            // unique brush and patch indices directly from `bsp.models[0]`.
            if is_position_test {
                self.position_test_leaf_unique(&model0.leaf, &tw, &mut trace);
            } else {
                self.trace_through_leaf_unique(&model0.leaf, &tw, &mut trace);
            }
        }

        // `CG_Trace` / `SV_Trace`: `entityNum = fraction != 1.0 ? ENTITYNUM_WORLD :
        // ENTITYNUM_NONE`, even when the trace started (but did not stay) in solid.
        if trace.fraction == 1.0 {
            trace.end_pos = end;
        } else {
            trace.end_pos = start + (end - start) * trace.fraction;
            trace.entity_num = ENTITYNUM_WORLD;
        }

        trace
    }

    fn point_contents(&self, point: Vec3, model_idx: usize) -> u32 {
        if model_idx > 0 {
            let Some(model) = self.models.get(model_idx) else {
                return 0;
            };
            return self.leaf_point_contents(&model.leaf, point);
        }

        if let Some(leaf_idx) = self.find_leaf(point)
            && let Some(leaf) = self.leaves.get(leaf_idx)
        {
            return self.leaf_point_contents(leaf, point);
        }

        if let Some(model0) = self.models.first() {
            return self.leaf_point_contents(&model0.leaf, point);
        }

        0
    }
}

/// Internal collision backend for [`ClipMap`].
#[derive(Debug, Clone)]
enum ClipMapBackend {
    Ibsp(Box<IbspClipData>),
    Egw(Arc<EgwCollisionWorld>),
}

/// Native Z-up BSP collision map built from an [`etgold_bsp::BspMap`].
///
/// A clip map built with [`ClipMap::from_egw`] instead answers every world query from an ETGold
/// World ([`EgwCollisionWorld`] — the exact collision the Native server runs), so client
/// prediction, camera and weapon traces work unchanged on `.egw` maps.
///
/// All query methods take `&self` and are safe to share across threads.
#[derive(Debug, Clone)]
pub struct ClipMap {
    backend: ClipMapBackend,
    /// Monotonic identity token used to validate thread-local broadphase caches.
    cache_id: u64,
}

impl ClipMap {
    /// Construct an empty [`ClipMap`] containing no solid geometry.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            backend: ClipMapBackend::Ibsp(Box::default()),
            cache_id: next_clipmap_cache_id(),
        }
    }

    #[inline]
    pub(crate) const fn cache_id(&self) -> u64 {
        self.cache_id
    }

    /// Clip map whose world and inline-model queries are answered by an ETGold World collision
    /// model (`.egw` terrain heightfields, convex brushes and inline brush models).
    #[must_use]
    pub fn from_egw(world: Arc<EgwCollisionWorld>) -> Self {
        Self {
            backend: ClipMapBackend::Egw(world),
            cache_id: next_clipmap_cache_id(),
        }
    }

    /// The ETGold World backend of a clip map built with [`ClipMap::from_egw`].
    #[must_use]
    pub fn egw_world(&self) -> Option<&EgwCollisionWorld> {
        match &self.backend {
            ClipMapBackend::Egw(world) => Some(world.as_ref()),
            ClipMapBackend::Ibsp(_) => None,
        }
    }

    /// Build a [`ClipMap`] from a parsed IBSP v47 [`BspMap`], generating convex brush
    /// structures, inline submodel leaves, and Bezier [`PatchCollide`] facets.
    #[must_use]
    pub fn from_bsp(bsp: &BspMap) -> Self {
        Self::from_bsp_for_server(bsp, false)
    }

    /// Number of collision brushes stored in this clip map.
    #[must_use]
    pub fn brush_count(&self) -> usize {
        match &self.backend {
            ClipMapBackend::Ibsp(ibsp) => ibsp.brushes.len(),
            ClipMapBackend::Egw(_) => 0,
        }
    }

    /// Number of collision Bezier patches stored in this clip map.
    #[must_use]
    pub fn patch_count(&self) -> usize {
        match &self.backend {
            ClipMapBackend::Ibsp(ibsp) => ibsp.patches.len(),
            ClipMapBackend::Egw(_) => 0,
        }
    }

    /// Number of models stored in this clip map (`*0` worldspawn plus `*1`, `*2`, ... inline
    /// brush submodels).
    #[must_use]
    pub fn num_models(&self) -> usize {
        match &self.backend {
            ClipMapBackend::Egw(egw) => egw.num_inline_models(),
            ClipMapBackend::Ibsp(ibsp) => ibsp.models.len(),
        }
    }

    /// Return the local-space AABB `(mins, maxs)` for `model_idx`, if present.
    #[must_use]
    pub fn model_bounds(&self, model_idx: usize) -> Option<(Vec3, Vec3)> {
        match &self.backend {
            ClipMapBackend::Egw(egw) => egw.inline_model_bounds(model_idx),
            ClipMapBackend::Ibsp(ibsp) => ibsp.models.get(model_idx).map(|m| (m.mins, m.maxs)),
        }
    }

    /// Return the conservative world-space broadphase AABB status for `model_idx` placed at
    /// `origin` with Euler angles `angles_deg`, using precomputed model bounds/radius with no
    /// per-query `sqrt`.
    #[inline]
    #[must_use]
    pub(crate) fn model_conservative_world_bounds(
        &self,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> ModelWorldBounds {
        match &self.backend {
            ClipMapBackend::Egw(egw) => {
                egw.model_conservative_world_bounds(model_idx, origin, angles_deg)
            }
            ClipMapBackend::Ibsp(ibsp) => {
                ibsp.model_conservative_world_bounds(model_idx, origin, angles_deg)
            }
        }
    }

    /// Sweep an axial bounding box `[mins, maxs]` from `start` to `end` against `model_idx`
    /// (`0` = worldspawn BSP tree, `1..` = inline brush submodels) filtering by `brush_mask`.
    ///
    /// Exact native Z-up port of id Tech 3 `CM_BoxTrace`.
    #[must_use]
    pub fn box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        brush_mask: u32,
    ) -> TraceResult {
        match &self.backend {
            ClipMapBackend::Egw(egw) => {
                egw.box_trace(start, end, mins, maxs, model_idx, brush_mask)
            }
            ClipMapBackend::Ibsp(ibsp) => ibsp.trace_internal(
                start,
                end,
                mins,
                maxs,
                model_idx,
                brush_mask,
                SphereMode::Box,
            ),
        }
    }

    /// Sweep the capsule fitted to `[mins, maxs]` from `start` to `end` against `model_idx`
    /// (`0` = worldspawn BSP tree, `1..` = inline brush submodels) filtering by `brush_mask`.
    ///
    /// Exact native Z-up port of ET `CM_BoxTrace(..., capsule = qtrue)` (`trap_CM_CapsuleTrace`):
    /// the box is symmetrized around its centre and replaced by an upright capsule with
    /// `radius = min(halfwidth, halfheight)` and sphere centres at `±(halfheight - radius)`.
    #[must_use]
    pub fn capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        brush_mask: u32,
    ) -> TraceResult {
        match &self.backend {
            ClipMapBackend::Egw(egw) => {
                egw.capsule_trace(start, end, mins, maxs, model_idx, brush_mask)
            }
            ClipMapBackend::Ibsp(ibsp) => ibsp.trace_internal(
                start,
                end,
                mins,
                maxs,
                model_idx,
                brush_mask,
                SphereMode::Capsule,
            ),
        }
    }

    /// Sweep an axial bounding box `[mins, maxs]` against a translated and rotated inline brush
    /// model (`*1`, `*2`, ...).
    ///
    /// Exact native Z-up port of id Tech 3 `CM_TransformedBoxTrace`.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn transformed_box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        brush_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> TraceResult {
        self.transformed_trace_with_rotation(
            start,
            end,
            mins,
            maxs,
            model_idx,
            brush_mask,
            origin,
            TransformRotation::from_angles(angles_deg),
            false,
            true,
        )
    }

    /// Sweep an axial bounding box `[mins, maxs]` against a translated and rotated inline brush
    /// model using a precomputed `[forward, left, up]` rotation basis (`None` = unrotated).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn transformed_box_trace_with_basis(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        brush_mask: u32,
        origin: Vec3,
        basis: Option<[Vec3; 3]>,
    ) -> TraceResult {
        self.transformed_trace_with_rotation(
            start,
            end,
            mins,
            maxs,
            model_idx,
            brush_mask,
            origin,
            TransformRotation::from_basis(basis),
            false,
            true,
        )
    }

    /// Sweep the capsule fitted to `[mins, maxs]` against a translated and rotated inline brush
    /// model (`*1`, `*2`, ...).
    ///
    /// Exact native Z-up port of ET `CM_TransformedBoxTrace(..., capsule = qtrue)`
    /// (`trap_CM_TransformedCapsuleTrace`): the capsule's sphere offset is rotated into the
    /// model frame together with the trace line.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn transformed_capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        brush_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> TraceResult {
        self.transformed_trace_with_rotation(
            start,
            end,
            mins,
            maxs,
            model_idx,
            brush_mask,
            origin,
            TransformRotation::from_angles(angles_deg),
            true,
            true,
        )
    }

    /// Sweep the capsule fitted to `[mins, maxs]` against a translated and rotated inline brush
    /// model using a precomputed `[forward, left, up]` rotation basis (`None` = unrotated).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn transformed_capsule_trace_with_basis(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        brush_mask: u32,
        origin: Vec3,
        basis: Option<[Vec3; 3]>,
    ) -> TraceResult {
        self.transformed_trace_with_rotation(
            start,
            end,
            mins,
            maxs,
            model_idx,
            brush_mask,
            origin,
            TransformRotation::from_basis(basis),
            true,
            true,
        )
    }

    /// Transformed box/capsule trace using a precomputed `[forward, left, up]` basis when the
    /// caller has already tested the model's conservative world-space AABB broadphase.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[must_use]
    pub(crate) fn transformed_trace_unchecked_bounds_with_basis(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        brush_mask: u32,
        origin: Vec3,
        basis: Option<[Vec3; 3]>,
        capsule: bool,
    ) -> TraceResult {
        self.transformed_trace_with_rotation(
            start,
            end,
            mins,
            maxs,
            model_idx,
            brush_mask,
            origin,
            TransformRotation::from_basis(basis),
            capsule,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn transformed_trace_with_rotation(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        brush_mask: u32,
        origin: Vec3,
        rotation: TransformRotation,
        capsule: bool,
        check_broadphase: bool,
    ) -> TraceResult {
        if brush_mask == 0 {
            return TraceResult::clear(end);
        }
        match &self.backend {
            ClipMapBackend::Egw(egw) => egw.transformed_trace_with_rotation(
                start,
                end,
                mins,
                maxs,
                model_idx,
                brush_mask,
                origin,
                rotation,
                capsule,
                check_broadphase,
            ),
            ClipMapBackend::Ibsp(ibsp) => {
                let model_bounds = (check_broadphase && model_idx > 0).then(|| {
                    ibsp.model_conservative_world_bounds_rotated(
                        model_idx,
                        origin,
                        rotation.is_rotated(),
                    )
                });
                transformed_trace_common_with_rotation(
                    start,
                    end,
                    mins,
                    maxs,
                    origin,
                    rotation,
                    capsule,
                    model_bounds,
                    |start_l, end_l, sym_mins, sym_maxs, sphere_mode| {
                        ibsp.trace_internal(
                            start_l,
                            end_l,
                            sym_mins,
                            sym_maxs,
                            model_idx,
                            brush_mask,
                            sphere_mode,
                        )
                    },
                )
            }
        }
    }

    /// Return the combined `CONTENTS_*` flags at `point` inside `model_idx`.
    ///
    /// Exact native Z-up port of id Tech 3 `CM_PointContents`.
    #[must_use]
    pub fn point_contents(&self, point: Vec3, model_idx: usize) -> u32 {
        match &self.backend {
            ClipMapBackend::Egw(egw) => egw.point_contents(point, model_idx),
            ClipMapBackend::Ibsp(ibsp) => ibsp.point_contents(point, model_idx),
        }
    }

    /// Return the combined `CONTENTS_*` flags at `point` inside a translated & rotated model
    /// (`*0` worldspawn or `*1`, `*2`, ... inline brush submodel).
    ///
    /// Exact native Z-up port of id Tech 3 `CM_TransformedPointContents`.
    #[must_use]
    pub fn transformed_point_contents(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> u32 {
        self.transformed_point_contents_with_rotation(
            point,
            model_idx,
            origin,
            TransformRotation::from_angles(angles_deg),
        )
    }

    /// Return the combined `CONTENTS_*` flags at `point` inside a translated & rotated model
    /// using a precomputed `[forward, left, up]` rotation basis (`None` = unrotated).
    #[must_use]
    pub fn transformed_point_contents_with_basis(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        basis: Option<[Vec3; 3]>,
    ) -> u32 {
        self.transformed_point_contents_with_rotation(
            point,
            model_idx,
            origin,
            TransformRotation::from_basis(basis),
        )
    }

    pub(crate) fn transformed_point_contents_with_rotation(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        rotation: TransformRotation,
    ) -> u32 {
        match &self.backend {
            ClipMapBackend::Egw(egw) => {
                egw.transformed_point_contents_with_rotation(point, model_idx, origin, rotation)
            }
            ClipMapBackend::Ibsp(ibsp) => {
                if model_idx > 0
                    && ibsp
                        .models
                        .get(model_idx)
                        .is_none_or(|m| m.leaf.num_brushes == 0)
                {
                    return 0;
                }
                self.transformed_point_contents_unchecked_bounds_with_rotation(
                    point, model_idx, origin, rotation,
                )
            }
        }
    }

    /// Combined `CONTENTS_*` flags at `point` inside a translated & rotated inline model using a
    /// precomputed `[forward, left, up]` basis, for callers that have already tested the model's
    /// conservative world-space AABB broadphase.
    #[inline]
    #[must_use]
    pub(crate) fn transformed_point_contents_unchecked_bounds_with_basis(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        basis: Option<[Vec3; 3]>,
    ) -> u32 {
        self.transformed_point_contents_unchecked_bounds_with_rotation(
            point,
            model_idx,
            origin,
            TransformRotation::from_basis(basis),
        )
    }

    #[inline]
    #[must_use]
    fn transformed_point_contents_unchecked_bounds_with_rotation(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        rotation: TransformRotation,
    ) -> u32 {
        match &self.backend {
            ClipMapBackend::Egw(egw) => egw
                .transformed_point_contents_unchecked_bounds_with_rotation(
                    point, model_idx, origin, rotation,
                ),
            ClipMapBackend::Ibsp(ibsp) => {
                let rel = point - origin;
                let local = if let Some([fwd, left, up]) = rotation.resolve_basis() {
                    Vec3::new(rel.dot(fwd), rel.dot(left), rel.dot(up))
                } else {
                    rel
                };
                ibsp.point_contents(local, model_idx)
            }
        }
    }
}

/// Rotation specification for transformed inline-model and prefab collision queries.
#[derive(Debug, Clone, Copy)]
pub(crate) enum TransformRotation {
    /// No rotation (`angles_deg == Vec3::ZERO`).
    Identity,
    /// Euler angles `[pitch, yaw, roll]` in degrees, converted lazily after broadphase culling.
    Angles(Vec3),
    /// Precomputed orthonormal `[forward, left, up]` basis (`left = -right`).
    Basis([Vec3; 3]),
}

impl TransformRotation {
    #[inline]
    pub(crate) fn from_angles(angles_deg: Vec3) -> Self {
        if angles_deg == Vec3::ZERO {
            Self::Identity
        } else {
            Self::Angles(angles_deg)
        }
    }

    #[inline]
    pub(crate) const fn from_basis(basis: Option<[Vec3; 3]>) -> Self {
        match basis {
            Some(b) => Self::Basis(b),
            None => Self::Identity,
        }
    }

    #[inline]
    pub(crate) fn from_angles_and_basis(angles_deg: Vec3, basis: Option<[Vec3; 3]>) -> Self {
        match basis {
            Some(b) => Self::Basis(b),
            None => Self::from_angles(angles_deg),
        }
    }

    #[inline]
    pub(crate) const fn is_rotated(self) -> bool {
        !matches!(self, Self::Identity)
    }

    #[inline]
    pub(crate) fn resolve_basis(self) -> Option<[Vec3; 3]> {
        match self {
            Self::Identity => None,
            Self::Angles(angles_deg) => {
                let (fwd, right, up) = angle_vectors(angles_deg);
                Some([fwd, -right, up])
            }
            Self::Basis(b) => Some(b),
        }
    }
}

/// Precompute `[forward, left, up]` (`left = -right`) from Euler `angles_deg`, or `None` when
/// `angles_deg == Vec3::ZERO`.
#[inline]
pub(crate) fn rotation_basis_for_angles(angles_deg: Vec3) -> Option<[Vec3; 3]> {
    if angles_deg == Vec3::ZERO {
        None
    } else {
        let (fwd, right, up) = angle_vectors(angles_deg);
        Some([fwd, -right, up])
    }
}

/// Shared `CM_TransformedBoxTrace` / `CM_TransformedCapsuleTrace` coordinate transform,
/// conservative broadphase culling, and hit-plane un-rotation used by both [`ClipMap`] (IBSP)
/// and [`EgwCollisionWorld`].
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn transformed_trace_common_with_rotation(
    start: Vec3,
    end: Vec3,
    mins: Vec3,
    maxs: Vec3,
    origin: Vec3,
    rotation: TransformRotation,
    capsule: bool,
    model_bounds: Option<ModelWorldBounds>,
    local_trace: impl FnOnce(Vec3, Vec3, Vec3, Vec3, SphereMode) -> TraceResult,
) -> TraceResult {
    // Shift into symmetric box space around the model's world origin.
    let offset = (mins + maxs) * 0.5;
    let sym_mins = mins - offset;
    let sym_maxs = maxs - offset;
    let rotated = rotation.is_rotated();

    // Conservative world-space AABB broadphase check before computing rotation basis & trace.
    if let Some(bounds) = model_bounds {
        match bounds {
            ModelWorldBounds::Missing => return TraceResult::clear(end),
            ModelWorldBounds::Bounds(model_wmins, model_wmaxs) => {
                let start_c = start + offset;
                let end_c = end + offset;
                let pad = Vec3::splat(1.0 + RADIUS_EPSILON);
                let trace_ext = if rotated {
                    Vec3::splat(sym_mins.abs().max(sym_maxs.abs()).length()) + pad
                } else {
                    let mut ext = sym_mins.abs().max(sym_maxs.abs());
                    if capsule {
                        let s = TraceSphere::from_symmetric_size(sym_maxs);
                        ext = ext.max(Vec3::new(s.radius, s.radius, s.half_height));
                    }
                    ext + pad
                };
                let trace_mins = start_c.min(end_c) - trace_ext;
                let trace_maxs = start_c.max(end_c) + trace_ext;
                if trace_maxs.x < model_wmins.x
                    || trace_mins.x > model_wmaxs.x
                    || trace_maxs.y < model_wmins.y
                    || trace_mins.y > model_wmaxs.y
                    || trace_maxs.z < model_wmins.z
                    || trace_mins.z > model_wmaxs.z
                {
                    return TraceResult::clear(end);
                }
            }
            ModelWorldBounds::Unbounded => {}
        }
    }

    let rel_start = start + offset - origin;
    let rel_end = end + offset - origin;

    let (forward, left, up) = if let Some([fwd, left, up]) = rotation.resolve_basis() {
        (fwd, left, up)
    } else {
        (Vec3::X, Vec3::Y, Vec3::Z)
    };

    let (start_l, end_l) = if rotated {
        (
            Vec3::new(
                rel_start.dot(forward),
                rel_start.dot(left),
                rel_start.dot(up),
            ),
            Vec3::new(rel_end.dot(forward), rel_end.dot(left), rel_end.dot(up)),
        )
    } else {
        (rel_start, rel_end)
    };

    let sphere_mode = if capsule {
        // `sphere.radius = min(halfwidth, halfheight)`, `t = halfheight - radius`; the
        // offset is rotated with `CreateRotationMatrix` rows (forward, left, up):
        // `offset = (matrix[0][2] * t, -matrix[1][2] * t, matrix[2][2] * t)`.
        let mut sphere = TraceSphere::from_symmetric_size(sym_maxs);
        let t = sphere.half_height - sphere.radius;
        sphere.offset = if rotated {
            Vec3::new(forward.z * t, -left.z * t, up.z * t)
        } else {
            Vec3::new(0.0, 0.0, t)
        };
        SphereMode::Explicit(sphere)
    } else {
        SphereMode::Box
    };

    let mut trace = local_trace(start_l, end_l, sym_mins, sym_maxs, sphere_mode);

    if trace.fraction == 1.0 {
        trace.end_pos = end;
    } else {
        trace.end_pos = start + (end - start) * trace.fraction;
        if trace.plane_normal.length_squared() > 0.0 {
            if rotated {
                let n = trace.plane_normal;
                trace.plane_normal = (forward * n.x + left * n.y + up * n.z).normalize_or_zero();
            }
            trace.plane_dist += trace.plane_normal.dot(origin);
        }
    }

    trace
}

/// `cl_optimizedPatchServer` (ET:Legacy `CL_SystemInfoChanged`): a client assumes the
/// vanilla 2.60b patch-plane optimization unless the server's `CS_SYSTEMINFO` carries
/// `cm_optimizePatchPlanes 0` (ET:Legacy servers always send the key). `systeminfo` is the
/// raw `\key\value` info string.
#[must_use]
pub fn vanilla_patch_planes_for_server(systeminfo: &str) -> bool {
    let mut parts = systeminfo
        .strip_prefix('\\')
        .unwrap_or(systeminfo)
        .split('\\');
    while let (Some(key), Some(value)) = (parts.next(), parts.next()) {
        if key.eq_ignore_ascii_case("cm_optimizePatchPlanes") {
            return value.trim().parse::<i32>().unwrap_or(0) != 0;
        }
    }
    true
}

/// Compute id Tech 3 `(forward, right, up)` unit basis vectors from Euler `angles_deg`
/// (`[pitch, yaw, roll]` in degrees) in native right-handed Z-up coordinates.
///
/// Exact port of `AngleVectors` in `q_math.c`:
/// - `angles_deg.x` = pitch (positive looks down, tilting `+X` toward `-Z`)
/// - `angles_deg.y` = yaw (positive turns left/CCW around `+Z`, tilting `+X` toward `+Y`)
/// - `angles_deg.z` = roll (positive rolls clockwise around `+X`, tilting right `-Y` toward `-Z`)
#[must_use]
pub fn angle_vectors(angles_deg: Vec3) -> (Vec3, Vec3, Vec3) {
    // `angle = (float)((double)a * (M_TAU_F / 360)); s = (float)sin((double)angle)`.
    const K: f32 = std::f32::consts::TAU / 360.0;
    let sc = |a: f32| {
        let angle = f64::from(a * K);
        (angle.sin() as f32, angle.cos() as f32)
    };
    let (sp, cp) = sc(angles_deg.x);
    let (sy, cy) = sc(angles_deg.y);
    let (sr, cr) = sc(angles_deg.z);

    let forward = Vec3::new(cp * cy, cp * sy, -sp);
    let right = Vec3::new(-sr * sp * cy + cr * sy, -sr * sp * sy - cr * cy, -sr * cp);
    let up = Vec3::new(cr * sp * cy + sr * sy, cr * sp * sy - sr * cy, cr * cp);

    (forward, right, up)
}
