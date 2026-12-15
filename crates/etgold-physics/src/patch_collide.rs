//! Bezier patch collision (`patchCollide_t`) — exact port of ET:Legacy `cm_patch.c` together
//! with the `cm_polylib.c` winding helpers it relies on.
//!
//! Generation follows `CM_GeneratePatchCollide`: the control-point grid is adaptively subdivided
//! (`SUBDIVIDE_DISTANCE` 16), wrap-detected, degenerate columns are removed, the grid is
//! transposed and processed again, and `CM_PatchCollideFromGrid` builds quad / triangle facets
//! with border planes (`CM_EdgePlaneNum`, `CM_SetBorderInward`, `CM_ValidateFacet`) and bevels
//! (`CM_AddFacetBevels`). Plane deduplication uses `CM_FindPlane` / `CM_FindPlane2` exactly.
//!
//! Tracing follows `CM_TraceThroughPatchCollide` / `CM_TracePointThroughPatchCollide` /
//! `CM_CheckFacetPlane` / `CM_PositionTestInPatchCollide`, including the capsule
//! (`tw->sphere.use`) branches. All float / double evaluation orders mirror the C code
//! (`DotProductDPf`, `CrossProductDP`, `VectorNormalizeDP`, `vec3_length`, ...).

// Index loops mirror the reference C over several parallel arrays.
#![allow(clippy::needless_range_loop)]

use std::cell::RefCell;

use glam::Vec3;

use crate::clipmap::{TraceResult, TraceWork};
use crate::contents::SURFACE_CLIP_EPSILON;

mod generate;
mod winding;

/// `MAX_FACETS` (`cm_patch.h`).
pub const MAX_FACETS: usize = 1024;
/// `MAX_PATCH_PLANES` (`cm_patch.h`).
pub const MAX_PATCH_PLANES: usize = 2048 + 128;
/// `MAX_GRID_SIZE` (`cm_patch.h`).
pub const MAX_GRID_SIZE: usize = 129;
/// Capacity of `facet_t::borderPlanes` (`4 + 6 + 16`).
pub const MAX_FACET_BORDERS: usize = 4 + 6 + 16;

/// `SUBDIVIDE_DISTANCE`: never more than this many units away from the true curve.
const SUBDIVIDE_DISTANCE: f32 = 16.0;
/// `PLANE_TRI_EPSILON` (`0.1f`).
const PLANE_TRI_EPSILON: f32 = 0.1;
/// `WRAP_POINT_EPSILON` (`0.1f`).
const WRAP_POINT_EPSILON: f32 = 0.1;
/// `POINT_EPSILON` (`0.1f`).
const POINT_EPSILON: f32 = 0.1;
/// `NORMAL_EPSILON` (double literal `0.0001`).
const NORMAL_EPSILON: f64 = 0.0001;
/// `DIST_EPSILON` (double literal `0.02`).
const DIST_EPSILON: f64 = 0.02;
/// `MAX_MAP_BOUNDS` (`cm_polylib.h`).
const MAX_MAP_BOUNDS: f32 = 65535.0;
/// Epsilon passed to every `ChopWindingInPlace` call in `cm_patch.c` (`0.1f`).
const CHOP_EPSILON: f32 = 0.1;

const SIDE_FRONT: u8 = 0;
const SIDE_BACK: u8 = 1;
const SIDE_ON: u8 = 2;

const EN_TOP: usize = 0;
const EN_RIGHT: usize = 1;
const EN_BOTTOM: usize = 2;
const EN_LEFT: usize = 3;

const _: () = assert!(MAX_PATCH_PLANES < u16::MAX as usize);
const _: () = assert!(MAX_FACET_BORDERS <= 32 && MAX_FACET_BORDERS <= u8::MAX as usize);

/// Stack-backed winding capacity matching id Tech 3 `MAX_POINTS_ON_WINDING` (64) + 4 guard slots.
const MAX_WINDING_POINTS: usize = 68;

type V3 = [f32; 3];

/// Stack-backed polygon winding avoiding heap allocations during patch facet generation.
#[derive(Clone, Copy)]
struct WindingBuf {
    pts: [V3; MAX_WINDING_POINTS],
    len: usize,
}

impl WindingBuf {
    #[inline]
    const fn new() -> Self {
        Self {
            pts: [[0.0; 3]; MAX_WINDING_POINTS],
            len: 0,
        }
    }

    #[inline]
    fn push(&mut self, p: V3) {
        if self.len < MAX_WINDING_POINTS {
            self.pts[self.len] = p;
            self.len += 1;
        }
    }

    #[inline]
    fn as_slice(&self) -> &[V3] {
        &self.pts[..self.len]
    }
}

/// `patchPlane_t`: plane `[nx, ny, nz, dist]` plus precomputed signbits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PatchPlane {
    /// `[normal.x, normal.y, normal.z, dist]`.
    pub plane: [f32; 4],
    /// `signx + (signy << 1) + (signz << 2)` (`CM_SignbitsForNormal`).
    pub signbits: u8,
}

impl PatchPlane {
    fn new(plane: [f32; 4]) -> Self {
        Self {
            plane,
            signbits: signbits_for_normal(&plane),
        }
    }

    #[inline]
    fn normal(&self) -> Vec3 {
        Vec3::new(self.plane[0], self.plane[1], self.plane[2])
    }
}

/// `facet_t`: one convex facet of a patch, bounded by border planes (indices into
/// [`PatchCollide::planes`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PatchFacet {
    /// Bitmask of border planes facing into the facet (bit `j` = `borderInward[j]`,
    /// used negated when tracing).
    pub border_inward_mask: u32,
    /// Index of the facet's surface plane.
    pub surface_plane: u16,
    /// Border plane indices (edges, axial bevels, edge bevels, and finally the back side).
    pub border_planes: [u16; MAX_FACET_BORDERS],
    /// Number of valid entries in `border_planes` / `border_inward_mask`.
    pub num_borders: u8,
}

impl PatchFacet {
    /// Returns `true` if the stored border plane at `index` faces into the facet.
    #[inline]
    #[must_use]
    pub const fn border_inward(&self, index: usize) -> bool {
        ((self.border_inward_mask >> index) & 1) != 0
    }
}

/// Build-time facet holding signed `-1` sentinels until validation and compaction into
/// [`PatchFacet`].
struct BuildFacet {
    surface_plane: i32,
    num_borders: usize,
    border_planes: [i32; MAX_FACET_BORDERS],
    border_inward: [bool; MAX_FACET_BORDERS],
}

impl BuildFacet {
    /// `Com_Memset(facet, 0, sizeof(*facet))`.
    const fn zeroed() -> Self {
        Self {
            surface_plane: 0,
            num_borders: 0,
            border_planes: [0; MAX_FACET_BORDERS],
            border_inward: [false; MAX_FACET_BORDERS],
        }
    }

    fn into_patch_facet(self) -> PatchFacet {
        let mut border_planes = [0_u16; MAX_FACET_BORDERS];
        let mut border_inward_mask = 0_u32;
        for i in 0..self.num_borders {
            border_planes[i] = self.border_planes[i] as u16;
            if self.border_inward[i] {
                border_inward_mask |= 1_u32 << i;
            }
        }
        PatchFacet {
            border_inward_mask,
            surface_plane: self.surface_plane as u16,
            border_planes,
            num_borders: self.num_borders as u8,
        }
    }
}

/// `cPatch_t` + `patchCollide_t`: collision structure for one IBSP `FaceType::Patch` surface.
#[derive(Debug, Clone)]
pub struct PatchCollide {
    /// `pc->bounds[0]` (grid bounds expanded by one unit).
    pub mins: Vec3,
    /// `pc->bounds[1]` (grid bounds expanded by one unit).
    pub maxs: Vec3,
    /// Content flags (`CONTENTS_*`) of the patch's shader.
    pub contents: u32,
    /// Surface flags (`SURF_*`) of the patch's shader.
    pub surface_flags: u32,
    /// Deduplicated surface, border and bevel planes.
    pub planes: Vec<PatchPlane>,
    /// Collision facets.
    pub facets: Vec<PatchFacet>,
    /// Conservative per-facet AABBs `(mins, maxs)` parallel to [`Self::facets`].
    pub facet_bounds: Vec<(Vec3, Vec3)>,
}

impl PatchCollide {
    /// `CM_TraceThroughPatch`: sweep the box / capsule / point described by `tw`, updating
    /// `trace` (fraction, plane, and — when the fraction was lowered — surface flags and
    /// contents). Never sets `start_solid` / `all_solid`.
    pub(crate) fn trace(&self, tw: &TraceWork, trace: &mut TraceResult) {
        // `CM_TraceThroughBounds` against `pc->bounds` (cm_optimize); conservative culling only.
        if !aabb_overlaps(tw.bounds_mins, tw.bounds_maxs, self.mins, self.maxs) {
            return;
        }

        let old_frac = trace.fraction;

        if tw.is_point {
            self.trace_point(tw, trace);
        } else {
            self.trace_volume(tw, trace);
        }

        if trace.fraction < old_frac {
            trace.surface_flags = self.surface_flags;
            trace.contents = self.contents;
        }
    }

    /// `CM_TestInLeaf` patch branch: `CM_PositionTestInPatchCollide` sets
    /// `startsolid = allsolid = qtrue`, `fraction = 0` (contents are not touched).
    pub(crate) fn position_test(&self, tw: &TraceWork, trace: &mut TraceResult) {
        if self.position_test_in_patch_collide(tw) {
            trace.start_solid = true;
            trace.all_solid = true;
            trace.fraction = 0.0;
        }
    }

    /// `CM_PositionTestInPatchCollide`.
    fn position_test_in_patch_collide(&self, tw: &TraceWork) -> bool {
        if tw.is_point {
            return false;
        }
        if !aabb_overlaps(tw.bounds_mins, tw.bounds_maxs, self.mins, self.maxs) {
            return false;
        }

        'facets: for (facet, &(fmins, fmaxs)) in self.facets.iter().zip(&self.facet_bounds) {
            if !aabb_overlaps(tw.bounds_mins, tw.bounds_maxs, fmins, fmaxs) {
                continue;
            }
            let sp = &self.planes[usize::from(facet.surface_plane)];
            let (dist, startp, _) = tw.plane_clip(sp.normal(), sp.plane[3], sp.signbits);
            if plane_side(sp.normal(), dist, startp) > 0.0 {
                continue;
            }

            let num_borders = usize::from(facet.num_borders);
            for j in 0..num_borders {
                let bp = &self.planes[usize::from(facet.border_planes[j])];
                let (normal, plane_dist) = border_plane(bp, facet.border_inward(j));
                let (dist, startp, _) = border_clip(tw, normal, plane_dist, bp.signbits);
                if plane_side(normal, dist, startp) > 0.0 {
                    continue 'facets;
                }
            }

            // inside this patch facet
            return true;
        }
        false
    }

    /// `CM_TraceThroughPatchCollide` (non-point branch, `ADDBEVELS` defined).
    fn trace_volume(&self, tw: &TraceWork, trace: &mut TraceResult) {
        'facets: for (facet, &(fmins, fmaxs)) in self.facets.iter().zip(&self.facet_bounds) {
            if !aabb_overlaps(tw.bounds_mins, tw.bounds_maxs, fmins, fmaxs) {
                continue;
            }
            let mut enter_frac = -1.0_f32;
            let mut leave_frac = 1.0_f32;
            let mut hitnum: i32 = -1;
            let mut hit = false;
            let mut best_normal = Vec3::ZERO;
            let mut best_dist = 0.0_f32;

            let sp = &self.planes[usize::from(facet.surface_plane)];
            let normal = sp.normal();
            let (dist, startp, endp) = tw.plane_clip(normal, sp.plane[3], sp.signbits);

            if !check_facet_plane(
                normal,
                dist,
                startp,
                endp,
                &mut enter_frac,
                &mut leave_frac,
                &mut hit,
            ) {
                continue;
            }
            if hit {
                best_normal = normal;
                best_dist = dist;
            }

            let num_borders = usize::from(facet.num_borders);
            for j in 0..num_borders {
                let bp = &self.planes[usize::from(facet.border_planes[j])];
                let (normal, plane_dist) = border_plane(bp, facet.border_inward(j));
                let (dist, startp, endp) = border_clip(tw, normal, plane_dist, bp.signbits);

                if !check_facet_plane(
                    normal,
                    dist,
                    startp,
                    endp,
                    &mut enter_frac,
                    &mut leave_frac,
                    &mut hit,
                ) {
                    continue 'facets;
                }
                if hit {
                    hitnum = j as i32;
                    best_normal = normal;
                    best_dist = dist;
                }
            }

            // never clip against the back side
            if hitnum == num_borders as i32 - 1 {
                continue;
            }

            if enter_frac < leave_frac && enter_frac >= 0.0 && enter_frac < trace.fraction {
                trace.fraction = enter_frac;
                // NOTE: like the engine, the stored distance is the expanded (offset) one.
                trace.plane_normal = best_normal;
                trace.plane_dist = best_dist;
            }
        }
    }

    /// `CM_TracePointThroughPatchCollide` (point traces; patch planes have no volume).
    ///
    /// Uses a thread-local generation-stamped per-plane cache so shared surface, border, and bevel
    /// planes are evaluated at most once per trace, matching reference
    /// `CM_TracePointThroughPatchCollide` without evaluating untouched planes. `tw->offsets` are
    /// all zero for point traces, so the `+ offset` term is omitted.
    fn trace_point(&self, tw: &TraceWork, trace: &mut TraceResult) {
        if self.facets.is_empty() {
            return;
        }
        let start = tw.start;
        let end = tw.end;

        PATCH_POINT_PLANE_CACHE.with_borrow_mut(|cache| {
            let stamp = cache.begin(self.planes.len());

            for (facet, &(fmins, fmaxs)) in self.facets.iter().zip(&self.facet_bounds) {
                if !aabb_overlaps(tw.bounds_mins, tw.bounds_maxs, fmins, fmaxs) {
                    continue;
                }
                let sp_idx = usize::from(facet.surface_plane);
                let (front, intersect) = cache.eval(&self.planes, sp_idx, stamp, start, end);
                if !front {
                    continue;
                }
                if intersect < 0.0 {
                    continue; // surface is behind the starting point
                }
                if intersect > trace.fraction {
                    continue; // already hit something closer
                }

                let num_borders = usize::from(facet.num_borders);
                let mut j = 0;
                while j < num_borders {
                    let k = usize::from(facet.border_planes[j]);
                    let (front_k, inter_k) = cache.eval(&self.planes, k, stamp, start, end);
                    if front_k ^ facet.border_inward(j) {
                        if inter_k > intersect {
                            break;
                        }
                    } else if inter_k < intersect {
                        break;
                    }
                    j += 1;
                }

                if j == num_borders {
                    // we hit this facet; calculate intersection with a slight pushoff
                    let p = &self.planes[sp_idx].plane;
                    let d1 = dot_v(start, p) - p[3];
                    let d2 = dot_v(end, p) - p[3];
                    let mut fraction = (d1 - SURFACE_CLIP_EPSILON) / (d1 - d2);
                    if fraction < 0.0 {
                        fraction = 0.0;
                    }
                    trace.fraction = fraction;
                    trace.plane_normal = Vec3::new(p[0], p[1], p[2]);
                    trace.plane_dist = p[3];
                }
            }
        });
    }
}

/// Cached per-plane evaluation for [`PatchCollide::trace_point`].
#[derive(Clone, Copy)]
struct PatchPlaneCacheEntry {
    stamp: u32,
    front: bool,
    intersection: f32,
}

/// Thread-local generation-stamped per-plane cache avoiding redundant dot products and divisions
/// across facets sharing border/bevel planes in [`PatchCollide::trace_point`].
struct PatchPointPlaneCache {
    entries: Vec<PatchPlaneCacheEntry>,
    stamp: u32,
}

impl PatchPointPlaneCache {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
            stamp: 0,
        }
    }

    #[inline]
    fn begin(&mut self, num_planes: usize) -> u32 {
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            for entry in &mut self.entries {
                entry.stamp = 0;
            }
            self.stamp = 1;
        }
        if self.entries.len() < num_planes {
            self.entries.resize(
                num_planes,
                PatchPlaneCacheEntry {
                    stamp: 0,
                    front: false,
                    intersection: 0.0,
                },
            );
        }
        self.stamp
    }

    #[inline]
    fn eval(
        &mut self,
        planes: &[PatchPlane],
        idx: usize,
        stamp: u32,
        start: Vec3,
        end: Vec3,
    ) -> (bool, f32) {
        let entry = &mut self.entries[idx];
        if entry.stamp == stamp {
            return (entry.front, entry.intersection);
        }
        let p = &planes[idx].plane;
        let d1 = dot_v(start, p) - p[3];
        let d2 = dot_v(end, p) - p[3];
        // `if (d1 <= 0) frontFacing = qfalse; else qtrue;` (NaN counts as front facing)
        #[allow(clippy::neg_cmp_op_on_partial_ord)]
        let front = !(d1 <= 0.0);
        let intersection = if d1 == d2 {
            99999.0
        } else {
            let x = d1 / (d1 - d2);
            if x <= 0.0 { 99999.0 } else { x }
        };
        entry.stamp = stamp;
        entry.front = front;
        entry.intersection = intersection;
        (front, intersection)
    }
}

thread_local! {
    static PATCH_POINT_PLANE_CACHE: RefCell<PatchPointPlaneCache> =
        const { RefCell::new(PatchPointPlaneCache::new()) };
}

/// Border plane as used by the trace code: negated when `borderInward` is set.
#[inline]
fn border_plane(bp: &PatchPlane, inward: bool) -> (Vec3, f32) {
    if inward {
        (
            Vec3::new(-bp.plane[0], -bp.plane[1], -bp.plane[2]),
            -bp.plane[3],
        )
    } else {
        (bp.normal(), bp.plane[3])
    }
}

/// Border-plane expansion from `CM_TraceThroughPatchCollide` / `CM_PositionTestInPatchCollide`:
///
/// - capsule: `plane[3] += radius`, closest capsule end chosen by `DotProduct(plane, offset)`
///   (identical to [`TraceWork::plane_clip`]);
/// - box: `plane[3] += Q_fabs(DotProduct(tw->offsets[storedPlane.signbits], plane))` with the
///   (possibly negated) normal and the *stored* plane's signbits.
#[inline]
fn border_clip(tw: &TraceWork, normal: Vec3, plane_dist: f32, signbits: u8) -> (f32, Vec3, Vec3) {
    if tw.sphere.is_some() {
        tw.plane_clip(normal, plane_dist, signbits)
    } else {
        // `plane_clip` with a zero distance yields `0 - offsets[signbits]·normal`; only its
        // magnitude is used, so this is exactly `Q_fabs(offset)`.
        let (neg_offset, _, _) = tw.plane_clip(normal, 0.0, signbits);
        (plane_dist + neg_offset.abs(), tw.start, tw.end)
    }
}

/// `DotProduct(plane, p) - plane[3]` in C evaluation order.
#[inline]
fn plane_side(normal: Vec3, dist: f32, p: Vec3) -> f32 {
    normal.x * p.x + normal.y * p.y + normal.z * p.z - dist
}

/// `DotProduct(v, plane)` (float) for a [`Vec3`] against a plane array.
#[inline]
fn dot_v(v: Vec3, p: &[f32; 4]) -> f32 {
    v.x * p[0] + v.y * p[1] + v.z * p[2]
}

/// `CM_CheckFacetPlane`.
#[inline]
fn check_facet_plane(
    normal: Vec3,
    dist: f32,
    start: Vec3,
    end: Vec3,
    enter_frac: &mut f32,
    leave_frac: &mut f32,
    hit: &mut bool,
) -> bool {
    *hit = false;

    let d1 = start.x * normal.x + start.y * normal.y + start.z * normal.z - dist;
    let d2 = end.x * normal.x + end.y * normal.y + end.z * normal.z - dist;

    // if completely in front of face, no intersection with the entire facet
    if d1 > 0.0 && (d2 >= SURFACE_CLIP_EPSILON || d2 >= d1) {
        return false;
    }

    // if it doesn't cross the plane, the plane isn't relevent
    if d1 <= 0.0 && d2 <= 0.0 {
        return true;
    }

    // crosses face
    if d1 > d2 {
        // enter
        let mut f = (d1 - SURFACE_CLIP_EPSILON) / (d1 - d2);
        if f < 0.0 {
            f = 0.0;
        }
        // always favor previous plane hits and thus also the surface plane hit
        if f > *enter_frac {
            *enter_frac = f;
            *hit = true;
        }
    } else {
        // leave
        let mut f = (d1 + SURFACE_CLIP_EPSILON) / (d1 - d2);
        if f > 1.0 {
            f = 1.0;
        }
        if f < *leave_frac {
            *leave_frac = f;
        }
    }
    true
}

#[inline]
fn aabb_overlaps(a_mins: Vec3, a_maxs: Vec3, b_mins: Vec3, b_maxs: Vec3) -> bool {
    a_maxs.x >= b_mins.x
        && a_mins.x <= b_maxs.x
        && a_maxs.y >= b_mins.y
        && a_mins.y <= b_maxs.y
        && a_maxs.z >= b_mins.z
        && a_mins.z <= b_maxs.z
}

/// `CM_SignbitsForNormal`.
fn signbits_for_normal(normal: &[f32]) -> u8 {
    let mut bits = 0_u8;
    for j in 0..3 {
        if normal[j] < 0.0 {
            bits |= 1 << j;
        }
    }
    bits
}

// q_math helpers with the engine's float / double evaluation order.

/// `DotProduct` (float).
#[inline]
fn dot(a: &[f32], b: &[f32]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// `DotProductDPf` / `DotProductDP` (double).
#[inline]
fn dot_dp(a: &[f32], b: &[f32]) -> f64 {
    f64::from(a[0]) * f64::from(b[0])
        + f64::from(a[1]) * f64::from(b[1])
        + f64::from(a[2]) * f64::from(b[2])
}

/// `CrossProductDP` (double math, float result).
#[inline]
fn cross_dp(v1: &[f32], v2: &[f32]) -> V3 {
    let d1 = [f64::from(v1[0]), f64::from(v1[1]), f64::from(v1[2])];
    let d2 = [f64::from(v2[0]), f64::from(v2[1]), f64::from(v2[2])];
    [
        (d1[1] * d2[2] - d1[2] * d2[1]) as f32,
        (d1[2] * d2[0] - d1[0] * d2[2]) as f32,
        (d1[0] * d2[1] - d1[1] * d2[0]) as f32,
    ]
}

/// `VectorNormalizeDP`: normalizes the first three components in double precision and returns
/// the length as `vec_t`.
#[inline]
fn normalize_dp(v: &mut [f32]) -> f32 {
    let d = [f64::from(v[0]), f64::from(v[1]), f64::from(v[2])];
    let mut length = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];

    if length != 0.0 {
        let ilength = 1.0 / length.sqrt();
        length *= ilength;
        v[0] = (d[0] * ilength) as f32;
        v[1] = (d[1] * ilength) as f32;
        v[2] = (d[2] * ilength) as f32;
    }

    length as f32
}

/// `vec3_length`: float sum of squares, double sqrt, float result.
#[inline]
fn vec3_length(v: &V3) -> f32 {
    f64::from(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt() as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Flat 3x3 patch: everything collapses to a single quad facet with 4 edge borders,
    /// axial bevels and the back plane.
    #[test]
    fn flat_patch_collapses_to_single_quad_facet() {
        let mut pts = Vec::new();
        for r in 0..3 {
            for c in 0..3 {
                pts.push(Vec3::new(c as f32 * 32.0, r as f32 * 32.0, 0.0));
            }
        }
        let pc = PatchCollide::generate(&pts, 3, 3, true, false, 1, 0).expect("patch");
        assert_eq!(pc.facets.len(), 1);
        let facet = &pc.facets[0];
        let last_border = usize::from(facet.num_borders) - 1;
        // last border is the opposite side of the surface plane
        assert_eq!(facet.border_planes[last_border], facet.surface_plane);
        assert!(facet.border_inward(last_border));
        assert_eq!(pc.mins, Vec3::new(-1.0, -1.0, -1.0));
        assert_eq!(pc.maxs, Vec3::new(65.0, 65.0, 1.0));
    }

    #[test]
    fn curved_patch_is_subdivided_adaptively() {
        // Quadratic arch in x peaking at z = 16 (control z = 32): needs exactly one subdivision.
        let mut pts = Vec::new();
        for r in 0..3 {
            for c in 0..3 {
                let z = if c == 1 { 32.0 } else { 0.0 };
                pts.push(Vec3::new(c as f32 * 32.0, r as f32 * 32.0, z));
            }
        }
        let pc = PatchCollide::generate(&pts, 3, 3, true, false, 1, 0).expect("patch");
        // two slopes, each a single planar quad
        assert_eq!(pc.facets.len(), 2);
        assert_eq!(pc.maxs.z, 17.0);
    }

    /// `cm_optimizePatchPlanes 1` (vanilla 2.60b servers) treats any border plane within
    /// 0.0001 of an axis as that axial bevel, so a facet whose edge is a hair off axis gets
    /// fewer bevels than with ET:Legacy's exact `CM_PlaneEqual` dedupe.
    #[test]
    fn vanilla_patch_planes_skip_near_axial_bevels() {
        let mut pts = Vec::new();
        for r in 0..3 {
            for c in 0..3 {
                // The +X edge leans 0.5 units over 64 (normal.x ~ 0.99997).
                let x = c as f32 * (32.0 + r as f32 * 0.125);
                pts.push(Vec3::new(x, r as f32 * 32.0, 0.0));
            }
        }
        let optimized =
            PatchCollide::generate(&pts, 3, 3, true, false, 1, 0).expect("optimized patch");
        let vanilla = PatchCollide::generate(&pts, 3, 3, true, true, 1, 0).expect("vanilla patch");
        let borders = |pc: &PatchCollide| {
            pc.facets
                .iter()
                .map(|f| usize::from(f.num_borders))
                .sum::<usize>()
        };
        assert!(
            borders(&vanilla) < borders(&optimized),
            "vanilla {} vs optimized {}",
            borders(&vanilla),
            borders(&optimized)
        );
    }

    #[test]
    fn rejects_even_or_small_dimensions() {
        let pts = vec![Vec3::ZERO; 16];
        assert!(PatchCollide::generate(&pts, 4, 4, true, false, 1, 0).is_none());
        assert!(PatchCollide::generate(&pts, 2, 3, true, false, 1, 0).is_none());
    }
}
