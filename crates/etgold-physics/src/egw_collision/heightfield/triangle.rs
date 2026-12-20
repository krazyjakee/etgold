//! Triangle-prism position test and swept trace clipping for Z-up heightfields.

use glam::Vec3;

use super::super::brush::EgwTraceWork;
use crate::clipmap::{ClipPlane, TraceResult};
use crate::contents::{CONTENTS_SOLID, SURFACE_CLIP_EPSILON};

/// Active surface hit classification while clipping against a heightfield triangle prism.
#[derive(Clone, Copy)]
enum TriHitKind {
    None,
    Surface(ClipPlane),
    Edge,
}

/// Compute the strictly supporting slanted edge bevel planes (`cross(edge, ±X)` and
/// `cross(edge, ±Y)` with `normal.z > 0`) for an upward-facing heightfield triangle prism
/// `(a, b, c)`.
///
/// For any right-triangular heightfield cell prism, at most one X-Z bevel and one Y-Z bevel
/// strictly support the prism, completing the exact Minkowski sum `Prism(a, b, c) ⊕ AABB` so
/// sloped diagonal and axial ridges cannot project phantom solid wedges above adjacent triangles.
#[inline]
fn triangle_edge_bevels(a: Vec3, b: Vec3, c: Vec3) -> ([ClipPlane; 2], usize) {
    let dummy = ClipPlane {
        normal: Vec3::Z,
        dist: 0.0,
        plane_type: 2,
        signbits: 0,
    };
    let mut out = [dummy, dummy];
    let mut count = 0_usize;
    let mut has_xz = false;
    let mut has_yz = false;

    for (p0, p1, p2) in [(a, b, c), (b, c, a), (c, a, b)] {
        let e = p1 - p0;
        if e.z.abs() <= 1e-4 {
            continue;
        }
        // Cross edge with ±X -> Y-Z plane `(0, ny, nz)` with `nz > 0`.
        if !has_yz && e.y.abs() > 1e-4 {
            let ny_raw = if e.y > 0.0 { -e.z } else { e.z };
            let nz_raw = e.y.abs();
            let len = ny_raw.hypot(nz_raw);
            if len > 1e-6 && len.is_finite() {
                let inv = 1.0 / len;
                let ny = ny_raw * inv;
                let nz = nz_raw * inv;
                let behind = ny * (p2.y - p0.y) + nz * (p2.z - p0.z);
                if behind < -1e-4 {
                    let n = Vec3::new(0.0, ny, nz);
                    let dist = (ny * p0.y + nz * p0.z).max(ny * p1.y + nz * p1.z);
                    out[count] = ClipPlane::new(n, dist);
                    count += 1;
                    has_yz = true;
                }
            }
        }
        // Cross edge with ±Y -> X-Z plane `(nx, 0, nz)` with `nz > 0`.
        if !has_xz && e.x.abs() > 1e-4 {
            let nx_raw = if e.x > 0.0 { -e.z } else { e.z };
            let nz_raw = e.x.abs();
            let len = nx_raw.hypot(nz_raw);
            if len > 1e-6 && len.is_finite() {
                let inv = 1.0 / len;
                let nx = nx_raw * inv;
                let nz = nz_raw * inv;
                let behind = nx * (p2.x - p0.x) + nz * (p2.z - p0.z);
                if behind < -1e-4 {
                    let n = Vec3::new(nx, 0.0, nz);
                    let dist = (nx * p0.x + nz * p0.z).max(nx * p1.x + nz * p1.z);
                    out[count] = ClipPlane::new(n, dist);
                    count += 1;
                    has_xz = true;
                }
            }
        }
        if count == 2 {
            break;
        }
    }

    (out, count)
}

/// Position test (`start == end`) for an axial box or capsule inside a heightfield triangle prism.
///
/// The caller must already have verified that the 4 shared axial XY quad planes are `<= 0.0`.
pub(super) fn position_test_heightfield_triangle(
    a: Vec3,
    b: Vec3,
    c: Vec3,
    bottom_z: f32,
    diag_plane: &ClipPlane,
    tw: &EgwTraceWork,
    trace: &mut TraceResult,
) {
    let (e_dist, e_start, _) = tw.clip_plane(diag_plane);
    if e_start.dot(diag_plane.normal) - e_dist > 0.0 {
        return;
    }

    let raw_normal = (b - a).cross(c - a);
    let n_top = raw_normal.normalize_or_zero();
    if n_top.z <= 1e-6 {
        return;
    }
    let top_plane = ClipPlane::new(n_top, n_top.dot(a));
    let (dist, startp, _) = tw.clip_plane(&top_plane);
    if startp.dot(n_top) - dist > 0.0 {
        return;
    }

    let bottom_plane = ClipPlane {
        normal: Vec3::NEG_Z,
        dist: -bottom_z,
        plane_type: 3,
        signbits: 4,
    };
    let (bot_dist, bot_start, _) = tw.clip_plane(&bottom_plane);
    if -bot_start.z - bot_dist > 0.0 {
        return;
    }

    if n_top.z < 0.9999 {
        let tri_max_z = a.z.max(b.z).max(c.z);
        let bevel_plane = ClipPlane {
            normal: Vec3::Z,
            dist: tri_max_z,
            plane_type: 2,
            signbits: 0,
        };
        let (b_dist, b_start, _) = tw.clip_plane(&bevel_plane);
        if b_start.z - b_dist > 0.0 {
            return;
        }

        let (edge_bevels, num_bevels) = triangle_edge_bevels(a, b, c);
        for bevel in &edge_bevels[..num_bevels] {
            let (e_dist, e_start, _) = tw.clip_plane(bevel);
            if e_start.dot(bevel.normal) - e_dist > 0.0 {
                return;
            }
        }
    }

    trace.start_solid = true;
    trace.all_solid = true;
    trace.fraction = 0.0;
    trace.contents = CONTENTS_SOLID;
}

/// Swept box/capsule/ray trace against one upward-facing Z-up heightfield triangle `(a, b, c)`.
///
/// Uses the triangle's upward surface plane, an axial `+Z` ridge-crest bevel (`tri_max_z`),
/// strictly supporting slanted X-Z / Y-Z edge bevels for sloped top edges, a solid bottom bound
/// (`bottom_z`), and the 5 pre-evaluated vertical XY domain/bevel planes (`-X`, `+X`, `-Y`, `+Y`,
/// and the precomputed quad diagonal). Vertical seam edges clip the triangle's XY footprint
/// without emitting phantom wall normals during smooth horizontal or uphill movement across
/// adjacent triangles and tiles.
///
/// The caller must already have rejected any plane in `xy_dists` with
/// `d1 > 0.0 && (d2 > 0.0 || d2 >= d1)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn trace_through_heightfield_triangle(
    a: Vec3,
    b: Vec3,
    c: Vec3,
    bottom_z: f32,
    surface_flags: u32,
    xy_planes: &[ClipPlane; 5],
    xy_dists: &[(f32, f32); 5],
    tw: &EgwTraceWork,
    trace: &mut TraceResult,
) {
    let raw_normal = (b - a).cross(c - a);
    let n_top = raw_normal.normalize_or_zero();
    if n_top.z <= 1e-6 {
        return;
    }

    let top_plane = ClipPlane::new(n_top, n_top.dot(a));
    let (top_dist, top_start, top_end) = tw.clip_plane(&top_plane);
    let d1_top = top_start.dot(n_top) - top_dist;
    let d2_top = top_end.dot(n_top) - top_dist;

    if d1_top > 0.0 && (d2_top >= SURFACE_CLIP_EPSILON || d2_top >= d1_top) {
        return;
    }
    if d1_top >= SURFACE_CLIP_EPSILON - 1e-4 && d2_top >= SURFACE_CLIP_EPSILON - 1e-4 {
        return;
    }

    let mut startout = d1_top > 0.0;
    let mut getout = d2_top > 0.0;
    let mut max_upward_d1 = d1_top;
    let mut max_upward_d2 = d2_top;
    let mut enter_exact = -1.0_f32;
    let mut enter_clip = -1.0_f32;
    let mut leave_frac = 1.0_f32;
    let mut hit_kind = TriHitKind::None;
    let mut top_entered = false;

    if d1_top > 0.0 && d2_top < d1_top {
        top_entered = true;
        enter_exact = (d1_top / (d1_top - d2_top)).max(0.0);
        enter_clip = ((d1_top - SURFACE_CLIP_EPSILON) / (d1_top - d2_top)).max(0.0);
        hit_kind = TriHitKind::Surface(top_plane);
    } else if d1_top <= 0.0 && d2_top > 0.0 {
        let f = ((d1_top + SURFACE_CLIP_EPSILON) / (d1_top - d2_top)).min(1.0);
        leave_frac = leave_frac.min(f);
    }

    // Axial `+Z` top bevel eliminates phantom solid wedges over convex hilltops and spikes.
    let need_edge_bevels = !tw.is_point && n_top.z < 0.9999;
    if need_edge_bevels {
        let tri_max_z = a.z.max(b.z).max(c.z);
        let bevel_plane = ClipPlane {
            normal: Vec3::Z,
            dist: tri_max_z,
            plane_type: 2,
            signbits: 0,
        };
        let (b_dist, b_start, b_end) = tw.clip_plane(&bevel_plane);
        let d1 = b_start.z - b_dist;
        let d2 = b_end.z - b_dist;
        max_upward_d1 = max_upward_d1.max(d1);
        max_upward_d2 = max_upward_d2.max(d2);

        if d2 > 0.0 {
            getout = true;
        }
        if d1 > 0.0 {
            startout = true;
        }
        if d1 > 0.0 && (d2 >= SURFACE_CLIP_EPSILON || d2 >= d1) {
            return;
        }
        if d1 >= SURFACE_CLIP_EPSILON - 1e-4 && d2 >= SURFACE_CLIP_EPSILON - 1e-4 {
            return;
        }
        if d1 > 0.0 && d2 < d1 {
            top_entered = true;
            let f_exact = (d1 / (d1 - d2)).max(0.0);
            let f_clip = ((d1 - SURFACE_CLIP_EPSILON) / (d1 - d2)).max(0.0);
            if f_exact > enter_exact {
                enter_exact = f_exact;
                enter_clip = f_clip;
                // Keep the triangle's true steep normal when `n_top.z < 0.7` so unwalkable
                // heightfield cliffs cannot be stair-climbed via per-cell `+Z` ridge bevels.
                let report_plane = if n_top.z >= 0.7 {
                    bevel_plane
                } else {
                    top_plane
                };
                hit_kind = TriHitKind::Surface(report_plane);
            }
        } else if d1 <= 0.0 && d2 > 0.0 {
            let f = ((d1 + SURFACE_CLIP_EPSILON) / (d1 - d2)).min(1.0);
            leave_frac = leave_frac.min(f);
        }
    }

    // Evaluate bottom plane before `triangle_edge_bevels` so sweeps strictly below the solid crust
    // reject without constructing slanted edge bevels.
    let bottom_plane = ClipPlane {
        normal: Vec3::NEG_Z,
        dist: -bottom_z,
        plane_type: 3,
        signbits: 4,
    };
    let (bot_dist, bot_start, bot_end) = tw.clip_plane(&bottom_plane);
    let d1_bot = -bot_start.z - bot_dist;
    let d2_bot = -bot_end.z - bot_dist;
    if d1_bot > 0.0 && d2_bot >= 0.0 {
        return;
    }

    // Defer slanted `triangle_edge_bevels` until after bottom-plane and XY-interval rejection checks.
    if need_edge_bevels {
        let mut min_leave = leave_frac;
        if d1_bot <= 0.0 && d2_bot > 0.0 {
            min_leave = min_leave.min((d1_bot / (d1_bot - d2_bot)).min(1.0));
        }
        let mut xy_max_clip = -1.0_f32;
        let mut xy_any_startout = false;
        for &(d1, d2) in xy_dists {
            if d1 > 0.0 {
                xy_any_startout = true;
            }
            if d1 <= 0.0 && d2 <= 0.0 {
                continue;
            }
            if d1 > d2 {
                let f_clip_edge = ((d1 - SURFACE_CLIP_EPSILON) / (d1 - d2)).max(0.0);
                xy_max_clip = xy_max_clip.max(f_clip_edge);
            } else {
                min_leave = min_leave.min((d1 / (d1 - d2)).min(1.0));
            }
        }
        if top_entered {
            if xy_max_clip >= min_leave || xy_max_clip >= trace.fraction {
                return;
            }
        } else if (startout || d1_bot > 0.0 || xy_any_startout) && min_leave <= 0.0 {
            return;
        }

        let (edge_bevels, num_bevels) = triangle_edge_bevels(a, b, c);
        for &bevel in &edge_bevels[..num_bevels] {
            let (b_dist, b_start, b_end) = tw.clip_plane(&bevel);
            let d1 = b_start.dot(bevel.normal) - b_dist;
            let d2 = b_end.dot(bevel.normal) - b_dist;
            max_upward_d1 = max_upward_d1.max(d1);
            max_upward_d2 = max_upward_d2.max(d2);

            if d2 > 0.0 {
                getout = true;
            }
            if d1 > 0.0 {
                startout = true;
            }
            if d1 > 0.0 && (d2 >= SURFACE_CLIP_EPSILON || d2 >= d1) {
                return;
            }
            if d1 >= SURFACE_CLIP_EPSILON - 1e-4 && d2 >= SURFACE_CLIP_EPSILON - 1e-4 {
                return;
            }
            if d1 > 0.0 && d2 < d1 {
                top_entered = true;
                let f_exact = (d1 / (d1 - d2)).max(0.0);
                let f_clip = ((d1 - SURFACE_CLIP_EPSILON) / (d1 - d2)).max(0.0);
                if f_exact > enter_exact {
                    enter_exact = f_exact;
                    enter_clip = f_clip;
                    hit_kind = TriHitKind::Surface(bevel);
                }
            } else if d1 <= 0.0 && d2 > 0.0 {
                let f = ((d1 + SURFACE_CLIP_EPSILON) / (d1 - d2)).min(1.0);
                leave_frac = leave_frac.min(f);
            }
        }
    }

    // Apply bottom plane clipping (in exact post-edge-bevel order).
    if d2_bot > 0.0 {
        getout = true;
    }
    if d1_bot > 0.0 {
        startout = true;
    }
    if d1_bot > 0.0 && d2_bot < d1_bot {
        let f_exact = (d1_bot / (d1_bot - d2_bot)).max(0.0);
        if f_exact > enter_exact {
            enter_exact = f_exact;
            enter_clip = f_exact;
            hit_kind = TriHitKind::Edge;
        }
    } else if d1_bot <= 0.0 && d2_bot > 0.0 {
        let f = (d1_bot / (d1_bot - d2_bot)).min(1.0);
        leave_frac = leave_frac.min(f);
    }

    // Five unique vertical XY domain/bevel planes (`-X`, `+X`, `-Y`, `+Y`, and quad diagonal),
    // reusing the signed distances pre-evaluated by the caller.
    for (edge_plane, &(d1, d2)) in xy_planes.iter().zip(xy_dists.iter()) {
        if d2 > 0.0 {
            getout = true;
        }
        if d1 > 0.0 {
            startout = true;
        }
        if d1 <= 0.0 && d2 <= 0.0 {
            continue;
        }

        if d1 > d2 {
            let f_exact = (d1 / (d1 - d2)).max(0.0);
            let f_clip_edge = ((d1 - SURFACE_CLIP_EPSILON) / (d1 - d2)).max(0.0);
            if f_exact > enter_exact + 1e-5 {
                enter_exact = f_exact;
                if top_entered {
                    enter_clip = enter_clip.max(f_clip_edge);
                } else if max_upward_d1 < -1.0 && max_upward_d2 < -1.0 {
                    // Strictly below the triangle's top surface and bevels (e.g. a cutout wall or
                    // tile edge): clip against the vertical wall so traces cannot hit `all_solid`.
                    enter_clip = f_clip_edge;
                    hit_kind = TriHitKind::Surface(*edge_plane);
                } else {
                    enter_clip = f_exact;
                    hit_kind = TriHitKind::Edge;
                }
            } else if top_entered {
                enter_clip = enter_clip.max(f_clip_edge);
            }
        } else {
            let f = (d1 / (d1 - d2)).min(1.0);
            leave_frac = leave_frac.min(f);
        }
    }

    if !startout {
        trace.start_solid = true;
        if !getout {
            trace.all_solid = true;
            trace.fraction = 0.0;
        }
        return;
    }

    if enter_clip < leave_frac
        && enter_clip > -1.0
        && let TriHitKind::Surface(plane) = hit_kind
    {
        let frac = enter_clip.max(0.0);
        if frac < trace.fraction {
            trace.fraction = frac;
            trace.plane_normal = plane.normal;
            trace.plane_dist = plane.dist;
            trace.surface_flags = surface_flags;
            trace.contents = CONTENTS_SOLID;
        }
    }
}
