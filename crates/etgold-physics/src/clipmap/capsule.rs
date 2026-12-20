//! Temp box models and ET's capsule / sphere traces (`CM_TempBoxModel`, `cm_trace.c`).

use glam::Vec3;

use super::{ClipMap, ClipPlane, RADIUS_EPSILON, TraceResult, TraceSphere, TraceWork};
use crate::contents::{CONTENTS_BODY, SURFACE_CLIP_EPSILON};

impl ClipMap {
    /// Sweep `[mins, maxs]` from `start` to `end` against a dynamic axis-aligned bounding box
    /// positioned at `box_origin` with local bounds `[box_mins, box_maxs]` (`CM_TempBoxModel`).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn trace_temp_box(
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        box_origin: Vec3,
        box_mins: Vec3,
        box_maxs: Vec3,
        contents: u32,
    ) -> TraceResult {
        let mut trace = TraceResult::clear(end);
        if contents == 0 {
            return trace;
        }

        let offset = (mins + maxs) * 0.5;
        let size_mins = mins - offset;
        let size_maxs = maxs - offset;
        let tw_start = start + offset;
        let tw_end = end + offset;

        let world_mins = box_origin + box_mins;
        let world_maxs = box_origin + box_maxs;

        // Exact `CM_InitBoxHull` slab distances in order `+X, -X, +Y, -Y, +Z, -Z`:
        // `+axis`: `dist = world_maxs[a] - size_mins[a]`, `d = tw_p[a] - dist`
        // `-axis`: `dist = -world_mins[a] - (-size_maxs[a])`, `d = -tw_p[a] - dist`
        let dist_px = world_maxs.x - size_mins.x;
        let dist_nx = -world_mins.x - (-size_maxs.x);
        let dist_py = world_maxs.y - size_mins.y;
        let dist_ny = -world_mins.y - (-size_maxs.y);
        let dist_pz = world_maxs.z - size_mins.z;
        let dist_nz = -world_mins.z - (-size_maxs.z);

        if start == end {
            if tw_start.x - dist_px > 0.0
                || -tw_start.x - dist_nx > 0.0
                || tw_start.y - dist_py > 0.0
                || -tw_start.y - dist_ny > 0.0
                || tw_start.z - dist_pz > 0.0
                || -tw_start.z - dist_nz > 0.0
            {
                return trace;
            }
            trace.start_solid = true;
            trace.all_solid = true;
            trace.fraction = 0.0;
            trace.end_pos = start;
            trace.contents = contents;
            return trace;
        }

        let slabs = [
            (tw_start.x - dist_px, tw_end.x - dist_px),
            (-tw_start.x - dist_nx, -tw_end.x - dist_nx),
            (tw_start.y - dist_py, tw_end.y - dist_py),
            (-tw_start.y - dist_ny, -tw_end.y - dist_ny),
            (tw_start.z - dist_pz, tw_end.z - dist_pz),
            (-tw_start.z - dist_nz, -tw_end.z - dist_nz),
        ];

        let mut enter_frac = -1.0_f32;
        let mut leave_frac = 1.0_f32;
        let mut hit_slab = u8::MAX;
        let mut getout = false;
        let mut startout = false;

        for (slab_idx, (d1, d2)) in slabs.into_iter().enumerate() {
            if d2 > 0.0 {
                getout = true;
            }
            if d1 > 0.0 {
                startout = true;
            }

            if d1 > 0.0 && (d2 >= SURFACE_CLIP_EPSILON || d2 >= d1) {
                return trace;
            }
            if d1 <= 0.0 && d2 <= 0.0 {
                continue;
            }

            if d1 > d2 {
                let f = ((d1 - SURFACE_CLIP_EPSILON) / (d1 - d2)).max(0.0);
                if f > enter_frac {
                    enter_frac = f;
                    hit_slab = slab_idx as u8;
                }
            } else {
                let f = ((d1 + SURFACE_CLIP_EPSILON) / (d1 - d2)).min(1.0);
                if f < leave_frac {
                    leave_frac = f;
                }
            }
        }

        if !startout {
            trace.start_solid = true;
            if !getout {
                trace.all_solid = true;
                trace.fraction = 0.0;
                trace.contents = contents;
            }
            trace.end_pos = start + (end - start) * trace.fraction;
            return trace;
        }

        if enter_frac < leave_frac && enter_frac > -1.0 && enter_frac < trace.fraction {
            trace.fraction = enter_frac.max(0.0);
            if hit_slab < 6 {
                let (normal, dist) = axial_box_plane(hit_slab, world_mins, world_maxs);
                trace.plane_normal = normal;
                trace.plane_dist = dist;
            }
            trace.contents = contents;
            trace.end_pos = start + (end - start) * trace.fraction;
        }

        trace
    }

    /// Sweep the capsule fitted to `[mins, maxs]` from `start` to `end` against a dynamic
    /// axis-aligned temp box at `box_origin` with local bounds `[box_mins, box_maxs]`.
    ///
    /// Exact native Z-up port of ET `CM_TransformedBoxTrace(BOX_MODEL_HANDLE, capsule = qtrue)`
    /// as used by `trap_TraceCapsule` / `CG_ClipMoveToEntities(capsule)` against players and
    /// other box entities: the trace runs in box-local space through the 6-sided temp box brush
    /// using the capsule branch of `CM_TraceThroughBrush`; position tests use
    /// `CM_TestBoxInBrush`, whose only test for the all-axial box brush is the capsule's trace
    /// bounds against the brush bounds.
    ///
    /// `plane_dist` is returned in world space (like [`Self::trace_temp_box`]).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn trace_temp_box_capsule(
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        box_origin: Vec3,
        box_mins: Vec3,
        box_maxs: Vec3,
        contents: u32,
    ) -> TraceResult {
        let mut trace = TraceResult::clear(end);
        if contents == 0 {
            return trace;
        }

        let offset = (mins + maxs) * 0.5;
        let size_mins = mins - offset;
        let size_maxs = maxs - offset;
        let start_l = start + offset - box_origin;
        let end_l = end + offset - box_origin;
        let sphere = TraceSphere::from_symmetric_size(size_maxs);

        if start_l == end_l {
            // `CM_CalcTraceBounds(tw, qfalse)` capsule branch, then the axial bounds rejection of
            // `CM_TestBoxInBrush` (the temp box brush has no non-axial sides).
            let (lo, hi) =
                et_calc_trace_bounds(start_l, end_l, size_mins, size_maxs, Some(sphere), false);
            if lo.x > box_maxs.x
                || lo.y > box_maxs.y
                || lo.z > box_maxs.z
                || hi.x < box_mins.x
                || hi.y < box_mins.y
                || hi.z < box_mins.z
            {
                return trace;
            }
            trace.start_solid = true;
            trace.all_solid = true;
            trace.fraction = 0.0;
            trace.contents = contents;
            trace.end_pos = start;
            return trace;
        }

        // Evaluate the 6 upright-capsule axial slabs directly in `CM_InitBoxHull` order
        // (`+X, -X, +Y, -Y, +Z, -Z`), preserving exact `SURFACE_CLIP_EPSILON` math and ties.
        let r = sphere.radius;
        let oz = sphere.offset.z;
        let (sz_pos, ez_pos) = if oz > 0.0 {
            (start_l.z - oz, end_l.z - oz)
        } else {
            (start_l.z + oz, end_l.z + oz)
        };
        let (sz_neg, ez_neg) = if oz < 0.0 {
            (start_l.z - oz, end_l.z - oz)
        } else {
            (start_l.z + oz, end_l.z + oz)
        };
        let slabs = [
            (start_l.x - (box_maxs.x + r), end_l.x - (box_maxs.x + r)),
            (-start_l.x - (-box_mins.x + r), -end_l.x - (-box_mins.x + r)),
            (start_l.y - (box_maxs.y + r), end_l.y - (box_maxs.y + r)),
            (-start_l.y - (-box_mins.y + r), -end_l.y - (-box_mins.y + r)),
            (sz_pos - (box_maxs.z + r), ez_pos - (box_maxs.z + r)),
            (-sz_neg - (-box_mins.z + r), -ez_neg - (-box_mins.z + r)),
        ];

        let mut enter_frac = -1.0_f32;
        let mut leave_frac = 1.0_f32;
        let mut hit_slab = u8::MAX;
        let mut getout = false;
        let mut startout = false;

        for (slab_idx, (d1, d2)) in slabs.into_iter().enumerate() {
            if d2 > 0.0 {
                getout = true;
            }
            if d1 > 0.0 {
                startout = true;
            }
            if d1 > 0.0 && (d2 >= SURFACE_CLIP_EPSILON || d2 >= d1) {
                return trace;
            }
            if d1 <= 0.0 && d2 <= 0.0 {
                continue;
            }
            if d1 > d2 {
                let f = ((d1 - SURFACE_CLIP_EPSILON) / (d1 - d2)).max(0.0);
                if f > enter_frac {
                    enter_frac = f;
                    hit_slab = slab_idx as u8;
                }
            } else {
                let f = ((d1 + SURFACE_CLIP_EPSILON) / (d1 - d2)).min(1.0);
                if f < leave_frac {
                    leave_frac = f;
                }
            }
        }

        if !startout {
            trace.start_solid = true;
            if !getout {
                trace.all_solid = true;
                trace.fraction = 0.0;
                trace.contents = contents;
            }
        } else if enter_frac < leave_frac && enter_frac > -1.0 && enter_frac < trace.fraction {
            trace.fraction = enter_frac.max(0.0);
            trace.surface_flags = 0;
            trace.contents = contents;
            if hit_slab < 6 {
                let (normal, local_dist) = axial_box_plane(hit_slab, box_mins, box_maxs);
                trace.plane_normal = normal;
                trace.plane_dist = local_dist + normal.dot(box_origin);
            }
        }

        trace.end_pos = if trace.fraction == 1.0 {
            end
        } else {
            start + (end - start) * trace.fraction
        };
        trace
    }

    /// Sweep `[mins, maxs]` (as a capsule when `trace_capsule`, else as a box) from `start` to
    /// `end` against a temp *capsule* model (`CM_TempBoxModel(mins, maxs, qtrue)`, i.e. an
    /// `SVF_CAPSULE` entity) at `capsule_origin` with local bounds `[capsule_mins, capsule_maxs]`.
    ///
    /// Exact native Z-up port of the `CAPSULE_MODEL_HANDLE` paths of ET `CM_Trace`:
    /// `CM_TraceCapsuleThroughCapsule` / `CM_TestCapsuleInCapsule` for capsule traces and
    /// `CM_TraceBoundingBoxThroughCapsule` / `CM_TestBoundingBoxInCapsule` for box traces
    /// (including the reference's culling quirks). `box_contents` is the temp box brush
    /// contents used by the box-vs-capsule path (`CONTENTS_BODY` in the engine).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn trace_temp_capsule(
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        capsule_origin: Vec3,
        capsule_mins: Vec3,
        capsule_maxs: Vec3,
        brush_mask: u32,
        box_contents: u32,
        trace_capsule: bool,
    ) -> TraceResult {
        let mut trace = TraceResult::clear(end);

        let offset = (mins + maxs) * 0.5;
        let size_mins = mins - offset;
        let size_maxs = maxs - offset;
        let start_l = start + offset - capsule_origin;
        let end_l = end + offset - capsule_origin;
        let position_test = start_l == end_l;
        let tracer = TraceSphere::from_symmetric_size(size_maxs);

        if trace_capsule {
            if position_test {
                test_capsule_in_capsule(start_l, &tracer, capsule_mins, capsule_maxs, &mut trace);
            } else {
                let (lo, hi) =
                    et_calc_trace_bounds(start_l, end_l, size_mins, size_maxs, Some(tracer), true);
                trace_capsule_through_capsule(
                    start_l,
                    end_l,
                    &tracer,
                    (lo, hi),
                    capsule_mins,
                    capsule_maxs,
                    capsule_origin,
                    &mut trace,
                );
            }
        } else if (box_contents & brush_mask) != 0 {
            if position_test {
                // `CM_TestBoundingBoxInCapsule`: the trace bounds (box branch, computed before
                // the start is shifted) are tested against a temp box of the tracer's own size;
                // the box brush has only axial sides, so nothing else is tested.
                let (lo, hi) =
                    et_calc_trace_bounds(start_l, end_l, size_mins, size_maxs, None, false);
                let outside = lo.x > size_maxs.x
                    || lo.y > size_maxs.y
                    || lo.z > size_maxs.z
                    || hi.x < size_mins.x
                    || hi.y < size_mins.y
                    || hi.z < size_mins.z;
                if !outside {
                    trace.start_solid = true;
                    trace.all_solid = true;
                    trace.fraction = 0.0;
                    trace.contents = box_contents;
                }
            } else {
                trace_bounding_box_through_capsule(
                    start_l,
                    end_l,
                    size_mins,
                    size_maxs,
                    capsule_mins,
                    capsule_maxs,
                    box_contents,
                    &mut trace,
                );
            }
        }

        trace.end_pos = if trace.fraction == 1.0 {
            end
        } else {
            start + (end - start) * trace.fraction
        };
        trace
    }
}

/// Materialize the outward `(normal, dist)` for slab `slab_idx` (`0..6`) in `CM_InitBoxHull`
/// order (`+X, -X, +Y, -Y, +Z, -Z`).
#[inline]
fn axial_box_plane(slab_idx: u8, mins: Vec3, maxs: Vec3) -> (Vec3, f32) {
    match slab_idx {
        0 => (Vec3::X, maxs.x),
        1 => (-Vec3::X, -mins.x),
        2 => (Vec3::Y, maxs.y),
        3 => (-Vec3::Y, -mins.y),
        4 => (Vec3::Z, maxs.z),
        _ => (-Vec3::Z, -mins.z),
    }
}

/// The 6 sides of the temp box brush in `CM_InitBoxHull` order (`+X, -X, +Y, -Y, +Z, -Z`).
fn temp_box_planes(mins: Vec3, maxs: Vec3) -> [ClipPlane; 6] {
    [
        ClipPlane::new(Vec3::X, maxs.x),
        ClipPlane::new(-Vec3::X, -mins.x),
        ClipPlane::new(Vec3::Y, maxs.y),
        ClipPlane::new(-Vec3::Y, -mins.y),
        ClipPlane::new(Vec3::Z, maxs.z),
        ClipPlane::new(-Vec3::Z, -mins.z),
    ]
}

/// `CM_TraceThroughBrush` against an explicit convex plane set (box or capsule per `tw`).
///
/// Returns the clip plane when the trace fraction was lowered.
fn sweep_convex_planes(
    tw: &TraceWork,
    planes: &[ClipPlane],
    contents: u32,
    trace: &mut TraceResult,
) -> Option<ClipPlane> {
    let mut enter_frac = -1.0_f32;
    let mut leave_frac = 1.0_f32;
    let mut clip_plane: Option<ClipPlane> = None;
    let mut getout = false;
    let mut startout = false;

    for plane in planes {
        let (dist, startp, endp) = tw.clip_plane(plane);
        let d1 = startp.dot(plane.normal) - dist;
        let d2 = endp.dot(plane.normal) - dist;

        if d2 > 0.0 {
            getout = true;
        }
        if d1 > 0.0 {
            startout = true;
        }
        if d1 > 0.0 && (d2 >= SURFACE_CLIP_EPSILON || d2 >= d1) {
            return None;
        }
        if d1 <= 0.0 && d2 <= 0.0 {
            continue;
        }
        if d1 > d2 {
            let f = ((d1 - SURFACE_CLIP_EPSILON) / (d1 - d2)).max(0.0);
            if f > enter_frac {
                enter_frac = f;
                clip_plane = Some(*plane);
            }
        } else {
            let f = ((d1 + SURFACE_CLIP_EPSILON) / (d1 - d2)).min(1.0);
            if f < leave_frac {
                leave_frac = f;
            }
        }
    }

    if !startout {
        trace.start_solid = true;
        if !getout {
            trace.all_solid = true;
            trace.fraction = 0.0;
            trace.contents = contents;
        }
        return None;
    }

    if enter_frac < leave_frac && enter_frac > -1.0 && enter_frac < trace.fraction {
        trace.fraction = enter_frac.max(0.0);
        trace.surface_flags = 0;
        trace.contents = contents;
        return clip_plane;
    }
    None
}

/// `CM_CalcTraceBounds` at `trace.fraction == 1` (`tw->dir = end - start`; zero for position
/// tests, where `tw->dir` stays cleared).
fn et_calc_trace_bounds(
    start: Vec3,
    end: Vec3,
    size_mins: Vec3,
    size_maxs: Vec3,
    sphere: Option<TraceSphere>,
    expand: bool,
) -> (Vec3, Vec3) {
    let dir = if start == end {
        Vec3::ZERO
    } else {
        end - start
    };
    let axis = |s: f32, e: f32, d: f32, smin: f32, smax: f32, off: f32| -> (f32, f32) {
        // `start + trace.fraction * dir` with `fraction == 1`.
        let moved = s + d;
        if let Some(sp) = sphere {
            let off = off.abs();
            if s < e {
                (s - off - sp.radius, moved + off + sp.radius)
            } else {
                (moved - off - sp.radius, s + off + sp.radius)
            }
        } else if s < e {
            (s + smin, moved + smax)
        } else {
            (moved + smin, s + smax)
        }
    };
    let off = sphere.map_or(Vec3::ZERO, |sp| sp.offset);
    let (lx, hx) = axis(start.x, end.x, dir.x, size_mins.x, size_maxs.x, off.x);
    let (ly, hy) = axis(start.y, end.y, dir.y, size_mins.y, size_maxs.y, off.y);
    let (lz, hz) = axis(start.z, end.z, dir.z, size_mins.z, size_maxs.z, off.z);
    let mut lo = Vec3::new(lx, ly, lz);
    let mut hi = Vec3::new(hx, hy, hz);
    if expand {
        lo -= Vec3::splat(1.0);
        hi += Vec3::splat(1.0);
    }
    (lo, hi)
}

/// `vec3_norm`: normalize in place (unless zero length) and return the original length.
fn vec3_norm(v: &mut Vec3) -> f32 {
    let length = (v.x * v.x + v.y * v.y + v.z * v.z).sqrt();
    if length != 0.0 {
        let ilength = 1.0 / length;
        *v *= ilength;
    }
    length
}

/// `SquareRootFloat`: `number * Q_rsqrt(number)` with two Newton iterations.
fn square_root_float(number: f32) -> f32 {
    const F: f32 = 1.5;
    let x = number * 0.5;
    let i = 0x5f37_59df_i32.wrapping_sub((number.to_bits() as i32) >> 1);
    let mut y = f32::from_bits(i as u32);
    y *= F - (x * y * y);
    y *= F - (x * y * y);
    number * y
}

/// `CM_DistanceFromLineSquared`: squared distance from `p` to the segment `[lp1, lp2]`
/// (`dir` is the normalized segment direction).
fn distance_from_line_squared(p: Vec3, lp1: Vec3, lp2: Vec3, dir: Vec3) -> f32 {
    // CM_ProjectPointOntoVector
    let proj = lp1 + dir * (p - lp1).dot(dir);
    let axes = [
        (proj.x, lp1.x, lp2.x),
        (proj.y, lp1.y, lp2.y),
        (proj.z, lp1.z, lp2.z),
    ];
    for (pj, a, b) in axes {
        // The projection lies outside the segment on this axis: use the nearest end point.
        if (pj > a && pj > b) || (pj < a && pj < b) {
            let t = if (pj - a).abs() < (pj - b).abs() {
                p - lp1
            } else {
                p - lp2
            };
            return t.length_squared();
        }
    }
    (p - proj).length_squared()
}

/// `CM_TraceThroughSphere`: first intersection of the segment `start -> end` with the sphere at
/// `origin` (model-local); the hit plane distance is converted with `model_origin`.
fn trace_through_sphere(
    trace: &mut TraceResult,
    model_origin: Vec3,
    origin: Vec3,
    radius: f32,
    start: Vec3,
    end: Vec3,
) {
    let r2 = radius * radius;

    if (start - origin).length_squared() < r2 {
        trace.fraction = 0.0;
        trace.start_solid = true;
        if (end - origin).length_squared() < r2 {
            trace.all_solid = true;
        }
        return;
    }

    let mut dir = end - start;
    let length = vec3_norm(&mut dir);

    let l1 = distance_from_line_squared(origin, start, end, dir);
    let l2 = (end - origin).length_squared();
    let re = radius + SURFACE_CLIP_EPSILON;
    if l1 >= r2 && l2 > re * re {
        return;
    }

    let v1 = start - origin;
    let b = 2.0 * (dir.x * v1.x + dir.y * v1.y + dir.z * v1.z);
    let rr = radius + RADIUS_EPSILON;
    let c = v1.x * v1.x + v1.y * v1.y + v1.z * v1.z - rr * rr;

    let d = b * b - 4.0 * c;
    if d > 0.0 {
        let sqrtd = square_root_float(d);
        let mut fraction = (-b - sqrtd) * 0.5;
        if fraction < 0.0 {
            fraction = 0.0;
        } else {
            fraction /= length;
        }
        if fraction < trace.fraction {
            trace.fraction = fraction;
            let mut intersection = start + (end - start) * fraction;
            let scale = 1.0 / rr;
            let normal = (intersection - origin) * scale;
            trace.plane_normal = normal;
            intersection += model_origin;
            trace.plane_dist = normal.dot(intersection);
            trace.contents = CONTENTS_BODY;
        }
    }
}

/// `CM_TraceThroughVerticalCylinder`: first intersection of the segment with the vertical
/// cylinder at `origin` extending `half_height` above and below it (model-local).
#[allow(clippy::too_many_arguments)]
fn trace_through_vertical_cylinder(
    trace: &mut TraceResult,
    model_origin: Vec3,
    origin: Vec3,
    radius: f32,
    half_height: f32,
    start: Vec3,
    end: Vec3,
) {
    let r2 = radius * radius;
    let start2d = Vec3::new(start.x, start.y, 0.0);
    let end2d = Vec3::new(end.x, end.y, 0.0);
    let org2d = Vec3::new(origin.x, origin.y, 0.0);

    if start.z <= origin.z + half_height
        && start.z >= origin.z - half_height
        && (start2d - org2d).length_squared() < r2
    {
        trace.fraction = 0.0;
        trace.start_solid = true;
        if (end2d - org2d).length_squared() < r2 {
            trace.all_solid = true;
        }
        return;
    }

    let mut dir = end2d - start2d;
    let length = vec3_norm(&mut dir);

    let l1 = distance_from_line_squared(org2d, start2d, end2d, dir);
    let l2 = (end2d - org2d).length_squared();
    let re = radius + SURFACE_CLIP_EPSILON;
    if l1 >= r2 && l2 > re * re {
        return;
    }

    let v1 = start - origin;
    let b = 2.0 * (v1.x * dir.x + v1.y * dir.y);
    let rr = radius + RADIUS_EPSILON;
    let c = v1.x * v1.x + v1.y * v1.y - rr * rr;

    let d = b * b - 4.0 * c;
    if d > 0.0 {
        let sqrtd = square_root_float(d);
        let mut fraction = (-b - sqrtd) * 0.5;
        if fraction < 0.0 {
            fraction = 0.0;
        } else {
            fraction /= length;
        }
        if fraction < trace.fraction {
            let mut intersection = start + (end - start) * fraction;
            if intersection.z <= origin.z + half_height && intersection.z >= origin.z - half_height
            {
                trace.fraction = fraction;
                let mut radial = intersection - origin;
                radial.z = 0.0;
                let scale = 1.0 / rr;
                let normal = radial * scale;
                trace.plane_normal = normal;
                intersection += model_origin;
                trace.plane_dist = normal.dot(intersection);
                trace.contents = CONTENTS_BODY;
            }
        }
    }
}

/// Upright capsule `(centre, radius, half_height, offs)` fitted to the temp capsule model bounds
/// (`radius = min(halfwidth, halfheight)`, sphere centres at `centre.z ± offs`).
fn capsule_model_shape(mins: Vec3, maxs: Vec3) -> (Vec3, f32, f32, f32) {
    let offset = (mins + maxs) * 0.5;
    let sym_maxs = maxs - offset;
    let half_width = sym_maxs.x;
    let half_height = sym_maxs.z;
    let radius = if half_width > half_height {
        half_height
    } else {
        half_width
    };
    (offset, radius, half_height, half_height - radius)
}

/// `CM_TraceCapsuleThroughCapsule` (not rotated). `bounds` are the expanded capsule trace bounds.
#[allow(clippy::too_many_arguments)]
fn trace_capsule_through_capsule(
    start: Vec3,
    end: Vec3,
    sphere: &TraceSphere,
    bounds: (Vec3, Vec3),
    mins: Vec3,
    maxs: Vec3,
    model_origin: Vec3,
    trace: &mut TraceResult,
) {
    let (lo, hi) = bounds;
    if lo.x > maxs.x + RADIUS_EPSILON
        || lo.y > maxs.y + RADIUS_EPSILON
        || lo.z > maxs.z + RADIUS_EPSILON
        || hi.x < mins.x - RADIUS_EPSILON
        || hi.y < mins.y - RADIUS_EPSILON
        || hi.z < mins.z - RADIUS_EPSILON
    {
        return;
    }

    let starttop = start + sphere.offset;
    let startbottom = start - sphere.offset;
    let endtop = end + sphere.offset;
    let endbottom = end - sphere.offset;

    let (offset, model_radius, half_height, offs) = capsule_model_shape(mins, maxs);
    let mut top = offset;
    top.z += offs;
    let mut bottom = offset;
    bottom.z -= offs;
    let radius = model_radius + sphere.radius;

    if start.x != end.x || start.y != end.y {
        // Height of the expanded cylinder is the height of both cylinders minus the radius of
        // both spheres.
        let h = half_height + sphere.half_height - radius;
        if h > 0.0 {
            trace_through_vertical_cylinder(trace, model_origin, offset, radius, h, start, end);
        }
    }
    trace_through_sphere(trace, model_origin, top, radius, startbottom, endbottom);
    trace_through_sphere(trace, model_origin, bottom, radius, starttop, endtop);
}

/// `CM_TestCapsuleInCapsule`.
fn test_capsule_in_capsule(
    start: Vec3,
    sphere: &TraceSphere,
    mins: Vec3,
    maxs: Vec3,
    trace: &mut TraceResult,
) {
    let mut top = start + sphere.offset;
    let bottom = start - sphere.offset;
    let (offset, radius, _half_height, offs) = capsule_model_shape(mins, maxs);

    let sum = sphere.radius + radius;
    let r = sum * sum;
    let mut solid = false;

    let mut p1 = offset;
    p1.z += offs;
    if (p1 - top).length_squared() < r {
        solid = true;
    }
    if (p1 - bottom).length_squared() < r {
        solid = true;
    }
    let mut p2 = offset;
    p2.z -= offs;
    if (p2 - top).length_squared() < r {
        solid = true;
    }
    if (p2 - bottom).length_squared() < r {
        solid = true;
    }
    // If between cylinder up and lower bounds (reference condition kept verbatim).
    if (top.z >= p1.z && top.z <= p2.z) || (bottom.z >= p1.z && bottom.z <= p2.z) {
        top.z = 0.0;
        p1.z = 0.0;
        if (top - p1).length_squared() < r {
            solid = true;
        }
    }

    if solid {
        trace.start_solid = true;
        trace.all_solid = true;
        trace.fraction = 0.0;
    }
}

/// `MakeNormalVectors`: two unit vectors perpendicular to `forward` (and each other).
fn make_normal_vectors(forward: Vec3) -> (Vec3, Vec3) {
    // This rotate and negate guarantees a vector not colinear with the original.
    let mut right = Vec3::new(forward.z, -forward.x, forward.y);
    let d = right.dot(forward);
    right += forward * -d;
    vec3_norm(&mut right);
    let up = right.cross(forward);
    (right, up)
}

/// `CM_BoxDistanceFromPlane`.
fn box_distance_from_plane(center: Vec3, extents: Vec3, normal: Vec3, dist: f32) -> f32 {
    let d1 = center.dot(normal) - dist;
    let d2 =
        (extents.x * normal.x).abs() + (extents.y * normal.y).abs() + (extents.z * normal.z).abs();
    if d1 - d2 > 0.0 {
        return d1 - d2;
    }
    if d1 + d2 < 0.0 {
        return d1 + d2;
    }
    0.0
}

/// `CM_TraceBoundingBoxThroughCapsule`, including `CM_TraceThroughLeaf`'s `cm_optimize`
/// culling (`CM_TraceThroughBounds`) which uses the trace bounds/planes computed *before* the
/// start/end are shifted to the capsule centre, exactly as the reference does.
#[allow(clippy::too_many_arguments)]
fn trace_bounding_box_through_capsule(
    start: Vec3,
    end: Vec3,
    size_mins: Vec3,
    size_maxs: Vec3,
    capsule_mins: Vec3,
    capsule_maxs: Vec3,
    box_contents: u32,
    trace: &mut TraceResult,
) {
    // Trace work state as set up by `CM_Trace` for the (box) tracer.
    let (lo, hi) = et_calc_trace_bounds(start, end, size_mins, size_maxs, None, true);
    let mut dir = end - start;
    vec3_norm(&mut dir);
    let (n1, n2) = make_normal_vectors(dir);
    let dist1 = n1.dot(start);
    let dist2 = n2.dot(start);
    let (trace_dist1, trace_dist2) = if size_mins == Vec3::ZERO {
        (1.0_f32, 1.0_f32)
    } else {
        let mut t1 = 0.0_f32;
        let mut t2 = 0.0_f32;
        for bits in 0..8_usize {
            let corner = Vec3::new(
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
            t1 = t1.max((n1.dot(corner) - dist1).abs());
            t2 = t2.max((n2.dot(corner) - dist2).abs());
        }
        (t1 + 1.0, t2 + 1.0)
    };

    // Replace the bounding box with the capsule (centred) and the capsule with a temp box of
    // the tracer's size.
    let offset = (capsule_mins + capsule_maxs) * 0.5;
    let sphere = TraceSphere::from_symmetric_size(capsule_maxs - offset);
    let s = start - offset;
    let e = end - offset;

    // `CM_TraceThroughBounds(tw, box_brush->bounds)`.
    let (bmins, bmaxs) = (size_mins, size_maxs);
    if bmins.x > hi.x
        || bmaxs.x < lo.x
        || bmins.y > hi.y
        || bmaxs.y < lo.y
        || bmins.z > hi.z
        || bmaxs.z < lo.z
    {
        return;
    }
    let center = (bmins + bmaxs) * 0.5;
    let extents = bmaxs - center;
    if box_distance_from_plane(center, extents, n1, dist1).abs() > trace_dist1 {
        return;
    }
    if box_distance_from_plane(center, extents, n2, dist2).abs() > trace_dist2 {
        return;
    }

    let tw = TraceWork::with_sphere(s, e, size_mins, size_maxs, box_contents, Some(sphere));
    let planes = temp_box_planes(size_mins, size_maxs);
    if let Some(plane) = sweep_convex_planes(&tw, &planes, box_contents, trace) {
        // The reference keeps the temp box plane in its local frame.
        trace.plane_normal = plane.normal;
        trace.plane_dist = plane.dist;
    }
}
