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

use glam::Vec3;

use crate::clipmap::{TraceResult, TraceWork};
use crate::contents::SURFACE_CLIP_EPSILON;

/// Retained for API compatibility only.
///
/// The engine does not tessellate patches at a fixed level for collision; it uses adaptive
/// subdivision (`SUBDIVIDE_DISTANCE`), which [`PatchCollide::from_control_points`] reproduces.
pub const DEFAULT_COLLISION_PATCH_SUBDIVISIONS: usize = 4;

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

const _: () = assert!(MAX_PATCH_PLANES <= u16::MAX as usize);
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

/// Build-time facet holding signed `-1` sentinels and `border_no_adjust` prior to validation and
/// compaction into [`PatchFacet`].
struct BuildFacet {
    surface_plane: i32,
    num_borders: usize,
    border_planes: [i32; MAX_FACET_BORDERS],
    border_inward: [bool; MAX_FACET_BORDERS],
    #[allow(dead_code)]
    border_no_adjust: [bool; MAX_FACET_BORDERS],
}

impl BuildFacet {
    /// `Com_Memset(facet, 0, sizeof(*facet))`.
    const fn zeroed() -> Self {
        Self {
            surface_plane: 0,
            num_borders: 0,
            border_planes: [0; MAX_FACET_BORDERS],
            border_inward: [false; MAX_FACET_BORDERS],
            border_no_adjust: [false; MAX_FACET_BORDERS],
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
}

impl PatchCollide {
    /// Build a [`PatchCollide`] from a `width x height` control-point grid packed as concatenated
    /// rows, exactly like `CMod_LoadPatches` -> `CM_GeneratePatchCollide(width, height, points,
    /// qtrue)` with `cm_optimizePatchPlanes 0` (the ET:Legacy server default).
    ///
    /// Returns `None` where the engine would raise `ERR_DROP` (bad dimensions, too few points,
    /// `MAX_PATCH_PLANES` / `MAX_FACETS` / grid overflow).
    #[must_use]
    pub fn from_control_points(
        points: &[Vec3],
        width: usize,
        height: usize,
        contents: u32,
        surface_flags: u32,
    ) -> Option<Self> {
        Self::generate(points, width, height, true, false, contents, surface_flags)
    }

    /// Full `CM_GeneratePatchCollide`.
    ///
    /// `vanilla_patch_planes` selects `CM_UseVanillaOptimization()` (`cm_optimizePatchPlanes 1`,
    /// or a client connected to a vanilla 2.60b server) for the axial-bevel dedupe.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn generate(
        points: &[Vec3],
        width: usize,
        height: usize,
        add_bevels: bool,
        vanilla_patch_planes: bool,
        contents: u32,
        surface_flags: u32,
    ) -> Option<Self> {
        if width <= 2 || height <= 2 {
            return None;
        }
        if width.is_multiple_of(2) || height.is_multiple_of(2) {
            return None;
        }
        if width > MAX_GRID_SIZE || height > MAX_GRID_SIZE {
            return None;
        }
        let count = width.checked_mul(height)?;
        if points.len() < count {
            return None;
        }

        // build a grid: points[i][j] = column i (width), row j (height)
        let mut grid = Grid {
            wrap_width: false,
            wrap_height: false,
            height,
            points: (0..width)
                .map(|i| {
                    (0..height)
                        .map(|j| {
                            let p = points[j * width + i];
                            [p.x, p.y, p.z]
                        })
                        .collect::<Vec<V3>>()
                })
                .collect::<Vec<Vec<V3>>>(),
        };

        // subdivide the grid
        grid.set_wrap_width();
        grid.subdivide_columns().ok()?;
        grid.remove_degenerate_columns();

        grid.transpose();

        grid.set_wrap_width();
        grid.subdivide_columns().ok()?;
        grid.remove_degenerate_columns();

        // ClearBounds / AddPointToBounds
        let mut mins: V3 = [99999.0; 3];
        let mut maxs: V3 = [-99999.0; 3];
        for column in &grid.points {
            for p in column {
                for k in 0..3 {
                    if p[k] < mins[k] {
                        mins[k] = p[k];
                    }
                    if p[k] > maxs[k] {
                        maxs[k] = p[k];
                    }
                }
            }
        }

        // generate a bsp tree for the surface
        let mut builder = Builder {
            planes: Vec::new(),
            facets: Vec::new(),
            vanilla: vanilla_patch_planes,
        };
        builder.patch_collide_from_grid(&grid, add_bevels).ok()?;

        // expand by one unit for epsilon purposes
        Some(Self {
            mins: Vec3::new(mins[0] - 1.0, mins[1] - 1.0, mins[2] - 1.0),
            maxs: Vec3::new(maxs[0] + 1.0, maxs[1] + 1.0, maxs[2] + 1.0),
            contents,
            surface_flags,
            planes: builder.planes,
            facets: builder.facets,
        })
    }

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

        'facets: for facet in &self.facets {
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
        'facets: for facet in &self.facets {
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
    /// The per-plane `frontFacing` / `intersection` tables are evaluated lazily; each entry is a
    /// pure function of the plane so the result is identical. `tw->offsets` are all zero for
    /// point traces, so the `+ offset` term is omitted.
    fn trace_point(&self, tw: &TraceWork, trace: &mut TraceResult) {
        let start = tw.start;
        let end = tw.end;

        let relation = |idx: usize| -> (bool, f32) {
            let p = &self.planes[idx].plane;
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
            (front, intersection)
        };

        for facet in &self.facets {
            let sp_idx = usize::from(facet.surface_plane);
            let (front, intersect) = relation(sp_idx);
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
                let (front_k, inter_k) = relation(k);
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
    }
}

// ---------------------------------------------------------------------------
// Trace helpers
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// Grid subdivision (`cGrid_t`)
// ---------------------------------------------------------------------------

/// `MAX_PATCH_PLANES` / `MAX_FACETS` / `MAX_GRID_SIZE` overflow (`Com_Error(ERR_DROP)`).
#[derive(Debug, Clone, Copy)]
struct Overflow;

/// `cGrid_t` with `points[i][j]` = column `i` (width), row `j` (height).
struct Grid {
    wrap_width: bool,
    wrap_height: bool,
    height: usize,
    points: Vec<Vec<V3>>,
}

impl Grid {
    #[inline]
    fn width(&self) -> usize {
        self.points.len()
    }

    /// `CM_SetGridWrapWidth`: wrap if the left and right columns are (nearly) equal.
    fn set_wrap_width(&mut self) {
        let w = self.width();
        let mut wrap = true;
        'rows: for i in 0..self.height {
            for j in 0..3 {
                let d = self.points[0][i][j] - self.points[w - 1][i][j];
                if d < -WRAP_POINT_EPSILON || d > WRAP_POINT_EPSILON {
                    wrap = false;
                    break 'rows;
                }
            }
        }
        self.wrap_width = wrap;
    }

    /// `CM_SubdivideGridColumns`.
    fn subdivide_columns(&mut self) -> Result<(), Overflow> {
        let h = self.height;
        let mut i = 0;
        while i + 2 < self.width() {
            // points[i] interpolating, points[i + 1] approximating, points[i + 2] interpolating

            // first see if we can collapse the approximating column away
            let needs = (0..h).any(|j| {
                needs_subdivision(
                    &self.points[i][j],
                    &self.points[i + 1][j],
                    &self.points[i + 2][j],
                )
            });
            if !needs {
                // remove the column
                self.points.remove(i + 1);
                // go to the next curve segment
                i += 1;
                continue;
            }

            // the C grid is a fixed MAX_GRID_SIZE array; refuse to grow past it
            if self.width() + 2 > MAX_GRID_SIZE {
                return Err(Overflow);
            }

            // we need to subdivide the curve
            let mut c1 = Vec::with_capacity(h);
            let mut c2 = Vec::with_capacity(h);
            let mut c3 = Vec::with_capacity(h);
            for j in 0..h {
                let (o1, o2, o3) = subdivide(
                    &self.points[i][j],
                    &self.points[i + 1][j],
                    &self.points[i + 2][j],
                );
                c1.push(o1);
                c2.push(o2);
                c3.push(o3);
            }
            // column i + 1 is replaced, old column i + 2 becomes i + 4
            self.points[i + 1] = c1;
            self.points.insert(i + 2, c2);
            self.points.insert(i + 3, c3);

            // the new approximating point at i + 1 may need to be removed
            // or subdivided farther, so don't advance i
        }
        Ok(())
    }

    /// `CM_RemoveDegenerateColumns`: remove any column identical to its predecessor.
    fn remove_degenerate_columns(&mut self) {
        let h = self.height;
        let mut i = 0;
        while i + 1 < self.width() {
            let degenerate =
                (0..h).all(|j| compare_points(&self.points[i][j], &self.points[i + 1][j]));
            if degenerate {
                self.points.remove(i + 1);
                // check against the next column (same i)
            } else {
                i += 1;
            }
        }
    }

    /// `CM_TransposeGrid`.
    fn transpose(&mut self) {
        let w = self.width();
        let h = self.height;
        let mut transposed: Vec<Vec<V3>> = Vec::with_capacity(h);
        for j in 0..h {
            let mut column = Vec::with_capacity(w);
            for i in 0..w {
                column.push(self.points[i][j]);
            }
            transposed.push(column);
        }
        self.points = transposed;
        self.height = w;
        std::mem::swap(&mut self.wrap_width, &mut self.wrap_height);
    }
}

/// `CM_NeedsSubdivision`.
fn needs_subdivision(a: &V3, b: &V3, c: &V3) -> bool {
    let mut cmid = [0.0_f32; 3];
    let mut lmid = [0.0_f32; 3];
    for i in 0..3 {
        // calculate the linear midpoint
        lmid[i] = 0.5 * (a[i] + c[i]);
    }
    for i in 0..3 {
        // calculate the exact curve midpoint
        cmid[i] = 0.5 * (0.5 * (a[i] + b[i]) + 0.5 * (b[i] + c[i]));
    }
    // see if the curve is far enough away from the linear mid
    let delta = [cmid[0] - lmid[0], cmid[1] - lmid[1], cmid[2] - lmid[2]];
    let dist = vec3_length(&delta);
    dist >= SUBDIVIDE_DISTANCE
}

/// `CM_Subdivide`.
fn subdivide(a: &V3, b: &V3, c: &V3) -> (V3, V3, V3) {
    let mut out1 = [0.0_f32; 3];
    let mut out2 = [0.0_f32; 3];
    let mut out3 = [0.0_f32; 3];
    for i in 0..3 {
        out1[i] = 0.5 * (a[i] + b[i]);
        out3[i] = 0.5 * (b[i] + c[i]);
        out2[i] = 0.5 * (out1[i] + out3[i]);
    }
    (out1, out2, out3)
}

/// `CM_ComparePoints`.
fn compare_points(a: &V3, b: &V3) -> bool {
    for k in 0..3 {
        let d = a[k] - b[k];
        if d < -POINT_EPSILON || d > POINT_EPSILON {
            return false;
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Patch collide generation (`CM_PatchCollideFromGrid` and friends)
// ---------------------------------------------------------------------------

/// Replacement for the file-static `planes` / `facets` arrays used during generation.
struct Builder {
    planes: Vec<PatchPlane>,
    facets: Vec<PatchFacet>,
    /// `CM_UseVanillaOptimization()`.
    vanilla: bool,
}

type GridPlanes = Vec<Vec<[i32; 2]>>;

impl Builder {
    /// `CM_FindPlane2`: returns `(plane index, flipped)`.
    fn find_plane2(&mut self, plane: &[f32; 4]) -> Result<(i32, bool), Overflow> {
        // see if the points are close enough to an existing plane
        for (i, existing) in self.planes.iter().enumerate() {
            if let Some(flipped) = plane_equal(existing, plane) {
                return Ok((i as i32, flipped));
            }
        }

        // add a new plane
        if self.planes.len() == MAX_PATCH_PLANES {
            return Err(Overflow);
        }
        self.planes.push(PatchPlane::new(*plane));
        Ok(((self.planes.len() - 1) as i32, false))
    }

    /// `CM_FindPlane`: returns `-1` for degenerate triangles.
    fn find_plane(&mut self, p1: &V3, p2: &V3, p3: &V3) -> Result<i32, Overflow> {
        let Some(plane) = plane_from_points(p1, p2, p3) else {
            return Ok(-1);
        };

        // see if the points are close enough to an existing plane
        for (i, existing) in self.planes.iter().enumerate() {
            let ep = &existing.plane;
            if dot(&plane, ep) < 0.0 {
                continue; // allow backwards planes?
            }

            let d = dot(p1, ep) - ep[3];
            if d < -PLANE_TRI_EPSILON || d > PLANE_TRI_EPSILON {
                continue;
            }

            let d = dot(p2, ep) - ep[3];
            if d < -PLANE_TRI_EPSILON || d > PLANE_TRI_EPSILON {
                continue;
            }

            let d = dot(p3, ep) - ep[3];
            if d < -PLANE_TRI_EPSILON || d > PLANE_TRI_EPSILON {
                continue;
            }

            // found it
            return Ok(i as i32);
        }

        // add a new plane
        if self.planes.len() == MAX_PATCH_PLANES {
            return Err(Overflow);
        }
        self.planes.push(PatchPlane::new(plane));
        Ok((self.planes.len() - 1) as i32)
    }

    /// `CM_PointOnPlaneSide`.
    fn point_on_plane_side(&self, p: &V3, plane_num: i32) -> u8 {
        if plane_num == -1 {
            return SIDE_ON;
        }
        let plane = &self.planes[plane_num as usize].plane;

        let d = (dot_dp(p, plane) - f64::from(plane[3])) as f32;

        if d > PLANE_TRI_EPSILON {
            return SIDE_FRONT;
        }
        if d < -PLANE_TRI_EPSILON {
            return SIDE_BACK;
        }
        SIDE_ON
    }

    /// `CM_EdgePlaneNum`.
    fn edge_plane_num(
        &mut self,
        grid: &Grid,
        grid_planes: &GridPlanes,
        i: usize,
        j: usize,
        k: u8,
    ) -> Result<i32, Overflow> {
        let g = &grid.points;
        // (p1, p2, triangle used for the up vector, pass p2 first to CM_FindPlane)
        let (p1, p2, tri, swapped) = match k {
            0 => (g[i][j], g[i + 1][j], 0, false),         // top border
            2 => (g[i][j + 1], g[i + 1][j + 1], 1, true),  // bottom border
            3 => (g[i][j], g[i][j + 1], 1, true),          // left border
            1 => (g[i + 1][j], g[i + 1][j + 1], 0, false), // right border
            4 => (g[i + 1][j + 1], g[i][j], 0, false),     // diagonal out of triangle 0
            5 => (g[i][j], g[i + 1][j + 1], 1, false),     // diagonal out of triangle 1
            _ => return Ok(-1),
        };

        let p = grid_plane(grid_planes, i, j, tri);
        if p == -1 {
            return Ok(-1);
        }
        let n = self.planes[p as usize].plane;
        // VectorMA(p1, 4, planes[p].plane, up)
        let up: V3 = [p1[0] + n[0] * 4.0, p1[1] + n[1] * 4.0, p1[2] + n[2] * 4.0];
        if swapped {
            self.find_plane(&p2, &p1, &up)
        } else {
            self.find_plane(&p1, &p2, &up)
        }
    }

    /// `CM_SetBorderInward`.
    fn set_border_inward(
        &self,
        facet: &mut BuildFacet,
        grid: &Grid,
        i: usize,
        j: usize,
        which: i32,
    ) {
        let g = &grid.points;
        let (points, num_points): ([V3; 4], usize) = match which {
            -1 => ([g[i][j], g[i + 1][j], g[i + 1][j + 1], g[i][j + 1]], 4),
            0 => ([g[i][j], g[i + 1][j], g[i + 1][j + 1], [0.0; 3]], 3),
            _ => ([g[i + 1][j + 1], g[i][j + 1], g[i][j], [0.0; 3]], 3),
        };

        for k in 0..facet.num_borders {
            let mut front = 0;
            let mut back = 0;

            for p in &points[..num_points] {
                match self.point_on_plane_side(p, facet.border_planes[k]) {
                    SIDE_FRONT => front += 1,
                    SIDE_BACK => back += 1,
                    _ => {}
                }
            }

            if front > 0 && back == 0 {
                facet.border_inward[k] = true;
            } else if back > 0 && front == 0 {
                facet.border_inward[k] = false;
            } else if front == 0 && back == 0 {
                // flat side border
                facet.border_planes[k] = -1;
            } else {
                // bisecting side border
                facet.border_inward[k] = false;
            }
        }
    }

    /// `CM_ValidateFacet`: if the facet isn't bounded by its borders, we screwed up.
    /// Returns the clipped facet winding on success so [`Self::add_facet_bevels`] can reuse it
    /// directly without rebuilding it from scratch.
    fn validate_facet(&self, facet: &BuildFacet) -> Option<WindingBuf> {
        if facet.surface_plane == -1 {
            return None;
        }

        let plane = self.planes[facet.surface_plane as usize].plane;
        let mut w = base_winding_for_plane(&plane, plane[3]);
        let mut j = 0;
        while j < facet.num_borders && w.is_some() {
            if facet.border_planes[j] == -1 {
                return None;
            }
            let mut plane = self.planes[facet.border_planes[j] as usize].plane;
            if !facet.border_inward[j] {
                plane = origin_minus(plane);
            }
            chop_winding_in_place(&mut w, &plane, plane[3], CHOP_EPSILON);
            j += 1;
        }

        let w = w?; // winding was completely chopped away

        // see if the facet is unreasonably large
        let (bmins, bmaxs) = winding_bounds(&w);
        for j in 0..3 {
            if bmaxs[j] - bmins[j] > MAX_MAP_BOUNDS {
                return None; // we must be missing a plane
            }
            if bmins[j] >= MAX_MAP_BOUNDS {
                return None;
            }
            if bmaxs[j] <= -MAX_MAP_BOUNDS {
                return None;
            }
        }
        Some(w) // winding is fine
    }

    /// `CM_AddFacetBevels`.
    fn add_facet_bevels(&mut self, facet: &mut BuildFacet, w: &WindingBuf) -> Result<(), Overflow> {
        let surface = facet.surface_plane as usize;

        let (mins, maxs) = winding_bounds(w);

        // add the axial planes
        for axis in 0..3 {
            for dir in [-1_i32, 1] {
                let mut plane = [0.0_f32; 4];
                plane[axis] = dir as f32;
                plane[3] = if dir == 1 { maxs[axis] } else { -mins[axis] };

                // if it's the surface plane
                if plane_equal(&self.planes[surface], &plane).is_some() {
                    continue;
                }

                // see if the plane is already present
                let mut present = false;
                for i in 0..facet.num_borders {
                    let bp = &self.planes[facet.border_planes[i] as usize];
                    if !self.vanilla {
                        if plane_equal(bp, &plane).is_some() {
                            present = true;
                            break;
                        }
                    } else if dir > 0 {
                        // Vanilla ET behaviour, able to walk inside patch bevels on certain angles
                        if bp.plane[axis] >= 0.9999 {
                            present = true;
                            break;
                        }
                    } else if bp.plane[axis] <= -0.9999 {
                        present = true;
                        break;
                    }
                }

                if !present {
                    if facet.num_borders >= MAX_FACET_BORDERS {
                        // "CM_AddFacetBevels: ERROR - too many bevels"
                        continue;
                    }
                    let (num, flipped) = self.find_plane2(&plane)?;
                    let nb = facet.num_borders;
                    facet.border_planes[nb] = num;
                    facet.border_no_adjust[nb] = false;
                    facet.border_inward[nb] = flipped;
                    facet.num_borders += 1;
                }
            }
        }

        // add the edge bevels; test the non-axial plane edges
        let pts = w.as_slice();
        let num_points = pts.len();
        for j in 0..num_points {
            let k = (j + 1) % num_points;
            // VectorSubtractDP on double copies of the winding points, stored as float
            let mut vec: V3 = [
                (f64::from(pts[j][0]) - f64::from(pts[k][0])) as f32,
                (f64::from(pts[j][1]) - f64::from(pts[k][1])) as f32,
                (f64::from(pts[j][2]) - f64::from(pts[k][2])) as f32,
            ];
            // if it's a degenerate edge
            if normalize_dp(&mut vec) < 0.5 {
                continue;
            }
            snap_vector(&mut vec);
            if vec.iter().any(|&c| c == -1.0 || c == 1.0) {
                continue; // only test non-axial edges
            }

            // try the six possible slanted axials from this edge
            for axis in 0..3 {
                for dir in [-1_i32, 1] {
                    // construct a plane
                    let mut vec2 = [0.0_f32; 3];
                    vec2[axis] = dir as f32;
                    let cross = cross_dp(&vec, &vec2);
                    let mut plane = [cross[0], cross[1], cross[2], 0.0];
                    if normalize_dp(&mut plane) < 0.5 {
                        continue;
                    }
                    plane[3] = dot_dp(&pts[j], &plane) as f32;

                    // if all the points of the facet winding are
                    // behind this plane, it is a proper edge bevel
                    let mut min_back = 0.0_f32;
                    let mut point_in_front = false;
                    for p in pts {
                        let d = dot_dp(p, &plane) - f64::from(plane[3]);
                        if d > f64::from(0.1_f32) {
                            point_in_front = true;
                            break; // point in front
                        }
                        if d < f64::from(min_back) {
                            min_back = d as f32;
                        }
                    }
                    // if some point was at the front
                    if point_in_front {
                        continue;
                    }

                    // if no points at the back then the winding is on the bevel plane
                    if min_back > -0.1 {
                        break;
                    }

                    // if it's the surface plane
                    if plane_equal(&self.planes[surface], &plane).is_some() {
                        continue;
                    }
                    // see if the plane is already present
                    let present = (0..facet.num_borders).any(|i| {
                        plane_equal(&self.planes[facet.border_planes[i] as usize], &plane).is_some()
                    });
                    if present {
                        continue;
                    }

                    if facet.num_borders >= MAX_FACET_BORDERS {
                        // "CM_AddFacetBevels: ERROR - too many bevels"
                        continue;
                    }
                    let (num, flipped) = self.find_plane2(&plane)?;
                    let nb = facet.num_borders;
                    facet.border_planes[nb] = num;
                    facet.border_no_adjust[nb] = false;
                    facet.border_inward[nb] = flipped;

                    let mut newplane = self.planes[num as usize].plane;
                    if !flipped {
                        newplane = negate4(newplane);
                    }
                    let mut w2 = Some(*w);
                    chop_winding_in_place(&mut w2, &newplane, newplane[3], CHOP_EPSILON);
                    if w2.is_none() {
                        // invalid bevel (the plane stays in the plane list, like the engine)
                        continue;
                    }

                    facet.num_borders += 1;
                    // already got a bevel
                    //break;
                }
            }
        }

        // add opposite plane
        if facet.num_borders >= MAX_FACET_BORDERS {
            // "CM_AddFacetBevels: ERROR - too many bevels at end"
            return Ok(());
        }

        let nb = facet.num_borders;
        facet.border_planes[nb] = facet.surface_plane;
        facet.border_no_adjust[nb] = false;
        facet.border_inward[nb] = true;
        facet.num_borders += 1;
        Ok(())
    }

    /// `CM_PatchCollideFromGrid`.
    fn patch_collide_from_grid(&mut self, grid: &Grid, add_bevels: bool) -> Result<(), Overflow> {
        self.planes.clear();
        self.facets.clear();

        let gw = grid.width();
        let gh = grid.height;
        if gw < 2 || gh < 2 {
            return Ok(());
        }
        let g = &grid.points;

        // find the planes for each triangle of the grid
        let mut gp: GridPlanes = vec![vec![[-1, -1]; gh - 1]; gw - 1];
        for i in 0..gw - 1 {
            for j in 0..gh - 1 {
                gp[i][j][0] = self.find_plane(&g[i][j], &g[i + 1][j], &g[i + 1][j + 1])?;
                gp[i][j][1] = self.find_plane(&g[i + 1][j + 1], &g[i][j + 1], &g[i][j])?;
            }
        }

        // create the borders for each facet
        for i in 0..gw - 1 {
            for j in 0..gh - 1 {
                let mut borders = [-1_i32; 4];
                let mut no_adjust = [false; 4];

                if j > 0 {
                    borders[EN_TOP] = gp[i][j - 1][1];
                } else if grid.wrap_height {
                    borders[EN_TOP] = gp[i][gh - 2][1];
                }
                no_adjust[EN_TOP] = borders[EN_TOP] == gp[i][j][0];
                if borders[EN_TOP] == -1 || no_adjust[EN_TOP] {
                    borders[EN_TOP] = self.edge_plane_num(grid, &gp, i, j, 0)?;
                }

                if j < gh - 2 {
                    borders[EN_BOTTOM] = gp[i][j + 1][0];
                } else if grid.wrap_height {
                    borders[EN_BOTTOM] = gp[i][0][0];
                }
                no_adjust[EN_BOTTOM] = borders[EN_BOTTOM] == gp[i][j][1];
                if borders[EN_BOTTOM] == -1 || no_adjust[EN_BOTTOM] {
                    borders[EN_BOTTOM] = self.edge_plane_num(grid, &gp, i, j, 2)?;
                }

                if i > 0 {
                    borders[EN_LEFT] = gp[i - 1][j][0];
                } else if grid.wrap_width {
                    borders[EN_LEFT] = gp[gw - 2][j][0];
                }
                no_adjust[EN_LEFT] = borders[EN_LEFT] == gp[i][j][1];
                if borders[EN_LEFT] == -1 || no_adjust[EN_LEFT] {
                    borders[EN_LEFT] = self.edge_plane_num(grid, &gp, i, j, 3)?;
                }

                if i < gw - 2 {
                    borders[EN_RIGHT] = gp[i + 1][j][1];
                } else if grid.wrap_width {
                    borders[EN_RIGHT] = gp[0][j][1];
                }
                no_adjust[EN_RIGHT] = borders[EN_RIGHT] == gp[i][j][0];
                if borders[EN_RIGHT] == -1 || no_adjust[EN_RIGHT] {
                    borders[EN_RIGHT] = self.edge_plane_num(grid, &gp, i, j, 1)?;
                }

                if self.facets.len() == MAX_FACETS {
                    return Err(Overflow);
                }

                if gp[i][j][0] == gp[i][j][1] {
                    if gp[i][j][0] == -1 {
                        continue; // degenerate
                    }
                    let mut facet = BuildFacet::zeroed();
                    facet.surface_plane = gp[i][j][0];
                    facet.num_borders = 4;
                    facet.border_planes[0] = borders[EN_TOP];
                    facet.border_no_adjust[0] = no_adjust[EN_TOP];
                    facet.border_planes[1] = borders[EN_RIGHT];
                    facet.border_no_adjust[1] = no_adjust[EN_RIGHT];
                    facet.border_planes[2] = borders[EN_BOTTOM];
                    facet.border_no_adjust[2] = no_adjust[EN_BOTTOM];
                    facet.border_planes[3] = borders[EN_LEFT];
                    facet.border_no_adjust[3] = no_adjust[EN_LEFT];
                    self.set_border_inward(&mut facet, grid, i, j, -1);
                    if let Some(w) = self.validate_facet(&facet) {
                        if add_bevels {
                            self.add_facet_bevels(&mut facet, &w)?;
                        }
                        self.facets.push(facet.into_patch_facet());
                    }
                } else {
                    // two separate triangles
                    let mut facet = BuildFacet::zeroed();
                    facet.surface_plane = gp[i][j][0];
                    facet.num_borders = 3;
                    facet.border_planes[0] = borders[EN_TOP];
                    facet.border_no_adjust[0] = no_adjust[EN_TOP];
                    facet.border_planes[1] = borders[EN_RIGHT];
                    facet.border_no_adjust[1] = no_adjust[EN_RIGHT];
                    facet.border_planes[2] = gp[i][j][1];
                    if facet.border_planes[2] == -1 {
                        facet.border_planes[2] = borders[EN_BOTTOM];
                        if facet.border_planes[2] == -1 {
                            facet.border_planes[2] = self.edge_plane_num(grid, &gp, i, j, 4)?;
                        }
                    }
                    self.set_border_inward(&mut facet, grid, i, j, 0);
                    if let Some(w) = self.validate_facet(&facet) {
                        if add_bevels {
                            self.add_facet_bevels(&mut facet, &w)?;
                        }
                        self.facets.push(facet.into_patch_facet());
                    }

                    if self.facets.len() == MAX_FACETS {
                        return Err(Overflow);
                    }
                    let mut facet = BuildFacet::zeroed();
                    facet.surface_plane = gp[i][j][1];
                    facet.num_borders = 3;
                    facet.border_planes[0] = borders[EN_BOTTOM];
                    facet.border_no_adjust[0] = no_adjust[EN_BOTTOM];
                    facet.border_planes[1] = borders[EN_LEFT];
                    facet.border_no_adjust[1] = no_adjust[EN_LEFT];
                    facet.border_planes[2] = gp[i][j][0];
                    if facet.border_planes[2] == -1 {
                        facet.border_planes[2] = borders[EN_TOP];
                        if facet.border_planes[2] == -1 {
                            facet.border_planes[2] = self.edge_plane_num(grid, &gp, i, j, 5)?;
                        }
                    }
                    self.set_border_inward(&mut facet, grid, i, j, 1);
                    if let Some(w) = self.validate_facet(&facet) {
                        if add_bevels {
                            self.add_facet_bevels(&mut facet, &w)?;
                        }
                        self.facets.push(facet.into_patch_facet());
                    }
                }
            }
        }
        Ok(())
    }
}

/// `CM_GridPlane`.
fn grid_plane(grid_planes: &GridPlanes, i: usize, j: usize, tri: usize) -> i32 {
    let p = grid_planes[i][j][tri];
    if p != -1 {
        return p;
    }
    // "should never happen" (WARNING: CM_GridPlane unresolvable) -> may still be -1
    grid_planes[i][j][tri ^ 1]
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

/// `CM_PlaneFromPoints`.
fn plane_from_points(a: &V3, b: &V3, c: &V3) -> Option<[f32; 4]> {
    let d1: V3 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let d2: V3 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let n = cross_dp(&d2, &d1);
    let mut plane = [n[0], n[1], n[2], 0.0_f32];
    if normalize_dp(&mut plane) == 0.0 {
        return None;
    }
    plane[3] = dot_dp(a, &plane) as f32;
    Some(plane)
}

/// `CM_PlaneEqual`: `Some(flipped)` when `plane` matches `p` (directly or inverted).
fn plane_equal(p: &PatchPlane, plane: &[f32; 4]) -> Option<bool> {
    #[inline]
    fn close(a: f32, b: f32, eps: f64) -> bool {
        f64::from((a - b).abs()) < eps
    }

    let a = &p.plane;
    if close(a[0], plane[0], NORMAL_EPSILON)
        && close(a[1], plane[1], NORMAL_EPSILON)
        && close(a[2], plane[2], NORMAL_EPSILON)
        && close(a[3], plane[3], DIST_EPSILON)
    {
        return Some(false);
    }

    let inv = negate4(*plane);
    if close(a[0], inv[0], NORMAL_EPSILON)
        && close(a[1], inv[1], NORMAL_EPSILON)
        && close(a[2], inv[2], NORMAL_EPSILON)
        && close(a[3], inv[3], DIST_EPSILON)
    {
        return Some(true);
    }

    None
}

/// `CM_SnapVector`.
fn snap_vector(normal: &mut V3) {
    for i in 0..3 {
        if f64::from((normal[i] - 1.0).abs()) < NORMAL_EPSILON {
            *normal = [0.0; 3];
            normal[i] = 1.0;
            break;
        }
        if f64::from((normal[i] - -1.0).abs()) < NORMAL_EPSILON {
            *normal = [0.0; 3];
            normal[i] = -1.0;
            break;
        }
    }
}

/// `VectorSubtract(vec3_origin, plane, plane); plane[3] = -plane[3];`
#[inline]
fn origin_minus(p: [f32; 4]) -> [f32; 4] {
    [0.0 - p[0], 0.0 - p[1], 0.0 - p[2], -p[3]]
}

/// `VectorNegate(plane, plane); plane[3] = -plane[3];`
#[inline]
fn negate4(p: [f32; 4]) -> [f32; 4] {
    [-p[0], -p[1], -p[2], -p[3]]
}

// ---------------------------------------------------------------------------
// q_math helpers with the engine's float / double evaluation order
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// cm_polylib.c windings
// ---------------------------------------------------------------------------

/// `BaseWindingForPlane`.
fn base_winding_for_plane(normal: &[f32], dist: f32) -> Option<WindingBuf> {
    // find the major axis
    let mut x: i32 = -1;
    let mut max = -MAX_MAP_BOUNDS;
    for i in 0..3 {
        let v = normal[i].abs();
        if v > max {
            x = i as i32;
            max = v;
        }
    }
    if x == -1 {
        // "BaseWindingForPlane: no axis found"
        return None;
    }

    let mut vup = [0.0_f32; 3];
    match x {
        0 | 1 => vup[2] = 1.0,
        _ => vup[0] = 1.0,
    }

    let v = dot_dp(&vup, normal) as f32;
    // VectorMA(vup, -v, normal, vup)
    for i in 0..3 {
        vup[i] += normal[i] * -v;
    }
    normalize_dp(&mut vup);

    let org: V3 = [normal[0] * dist, normal[1] * dist, normal[2] * dist];

    let mut vright = cross_dp(&vup, normal);

    for i in 0..3 {
        vup[i] *= MAX_MAP_BOUNDS;
        vright[i] *= MAX_MAP_BOUNDS;
    }

    // project a really big axis aligned box onto the plane
    let p0 = add3(&sub3(&org, &vright), &vup);
    let p1 = add3(&add3(&org, &vright), &vup);
    let p2 = sub3(&add3(&org, &vright), &vup);
    let p3 = sub3(&sub3(&org, &vright), &vup);

    let mut w = WindingBuf::new();
    w.pts[0] = p0;
    w.pts[1] = p1;
    w.pts[2] = p2;
    w.pts[3] = p3;
    w.len = 4;
    Some(w)
}

#[inline]
fn add3(a: &V3, b: &V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

#[inline]
fn sub3(a: &V3, b: &V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// `WindingBounds`.
fn winding_bounds(w: &WindingBuf) -> (V3, V3) {
    let mut mins = [MAX_MAP_BOUNDS; 3];
    let mut maxs = [-MAX_MAP_BOUNDS; 3];
    for p in w.as_slice() {
        for j in 0..3 {
            let v = p[j];
            if v < mins[j] {
                mins[j] = v;
            }
            if v > maxs[j] {
                maxs[j] = v;
            }
        }
    }
    (mins, maxs)
}

/// `ChopWindingInPlace`: keeps the part of the winding in front of the plane; sets `*w` to
/// `None` when nothing remains.
fn chop_winding_in_place(w: &mut Option<WindingBuf>, normal: &[f32], dist: f32, epsilon: f32) {
    let Some(input) = w.as_ref() else {
        return;
    };
    let n = input.len;
    debug_assert!(n < MAX_WINDING_POINTS);
    let n = n.min(MAX_WINDING_POINTS - 1);

    let mut dists = [0.0_f32; MAX_WINDING_POINTS];
    let mut sides = [SIDE_FRONT; MAX_WINDING_POINTS];
    let mut counts = [0_usize; 3];

    // determine sides for each point
    for i in 0..n {
        let dot = dot_dp(&input.pts[i], normal) - f64::from(dist);
        dists[i] = dot as f32;
        sides[i] = if dot > f64::from(epsilon) {
            SIDE_FRONT
        } else if dot < f64::from(-epsilon) {
            SIDE_BACK
        } else {
            SIDE_ON
        };
        counts[usize::from(sides[i])] += 1;
    }
    sides[n] = sides[0];
    dists[n] = dists[0];

    if counts[usize::from(SIDE_FRONT)] == 0 {
        *w = None;
        return;
    }
    if counts[usize::from(SIDE_BACK)] == 0 {
        return; // inout stays the same
    }

    let mut f = WindingBuf::new();

    for i in 0..n {
        let p1 = input.pts[i];

        if sides[i] == SIDE_ON {
            f.push(p1);
            continue;
        }

        if sides[i] == SIDE_FRONT {
            f.push(p1);
        }

        if sides[i + 1] == SIDE_ON || sides[i + 1] == sides[i] {
            continue;
        }

        // generate a split point
        let p2 = input.pts[(i + 1) % n];

        let d1 = f64::from(dists[i]);
        let d2 = f64::from(dists[i + 1]);
        let dot = d1 / (d1 - d2);
        let mut mid = [0.0_f32; 3];
        for j in 0..3 {
            // avoid round off error when possible
            if normal[j] == 1.0 {
                mid[j] = dist;
            } else if normal[j] == -1.0 {
                mid[j] = -dist;
            } else {
                let a = f64::from(p1[j]);
                let b = f64::from(p2[j]);
                mid[j] = (a + dot * (b - a)) as f32;
            }
        }

        f.push(mid);
    }

    *w = Some(f);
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
        let pc = PatchCollide::from_control_points(&pts, 3, 3, 1, 0).expect("patch");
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
        let pc = PatchCollide::from_control_points(&pts, 3, 3, 1, 0).expect("patch");
        // two slopes, each a single planar quad
        assert_eq!(pc.facets.len(), 2);
        assert_eq!(pc.maxs.z, 17.0);
    }

    /// #261: `cm_optimizePatchPlanes 1` (vanilla 2.60b servers) treats any border plane within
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
        // `from_control_points` is the ET:Legacy default.
        let default = PatchCollide::from_control_points(&pts, 3, 3, 1, 0).expect("patch");
        assert_eq!(borders(&default), borders(&optimized));
    }

    #[test]
    fn rejects_even_or_small_dimensions() {
        let pts = vec![Vec3::ZERO; 16];
        assert!(PatchCollide::from_control_points(&pts, 4, 4, 1, 0).is_none());
        assert!(PatchCollide::from_control_points(&pts, 2, 3, 1, 0).is_none());
    }
}
