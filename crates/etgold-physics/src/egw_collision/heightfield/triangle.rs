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

/// Position test (`start == end`) for an axial box or capsule inside a heightfield triangle prism.
pub(super) fn position_test_heightfield_triangle(
    a: Vec3,
    b: Vec3,
    c: Vec3,
    bottom_z: f32,
    xy_planes: &[ClipPlane; 5],
    tw: &EgwTraceWork,
    trace: &mut TraceResult,
) {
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

    for edge_plane in xy_planes {
        let (e_dist, e_start, _) = tw.clip_plane(edge_plane);
        if e_start.dot(edge_plane.normal) - e_dist > 0.0 {
            return;
        }
    }

    trace.start_solid = true;
    trace.all_solid = true;
    trace.fraction = 0.0;
    trace.contents = CONTENTS_SOLID;
}

/// Swept box/capsule/ray trace against one upward-facing Z-up heightfield triangle `(a, b, c)`.
///
/// Uses the triangle's upward surface plane, an axial `+Z` ridge-crest bevel (`tri_max_z`), a
/// solid bottom bound (`bottom_z`), and the 5 unique vertical XY domain/bevel planes (`-X`, `+X`,
/// `-Y`, `+Y`, and the precomputed quad diagonal). Vertical seam edges clip the triangle's XY
/// footprint without emitting phantom wall normals during smooth horizontal or uphill movement
/// across adjacent triangles and tiles.
#[allow(clippy::too_many_arguments)]
pub(super) fn trace_through_heightfield_triangle(
    a: Vec3,
    b: Vec3,
    c: Vec3,
    bottom_z: f32,
    surface_flags: u32,
    xy_planes: &[ClipPlane; 5],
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

    // Axial `+Z` top bevel eliminates phantom spikes over convex hilltops/ridges.
    if n_top.z < 0.9999 {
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

    // Bottom plane bounds solid ground depth below the tile.
    let bottom_plane = ClipPlane {
        normal: Vec3::NEG_Z,
        dist: -bottom_z,
        plane_type: 3,
        signbits: 4,
    };
    let (bot_dist, bot_start, bot_end) = tw.clip_plane(&bottom_plane);
    let d1_bot = -bot_start.z - bot_dist;
    let d2_bot = -bot_end.z - bot_dist;
    if d2_bot > 0.0 {
        getout = true;
    }
    if d1_bot > 0.0 {
        startout = true;
    }
    if d1_bot > 0.0 && d2_bot >= 0.0 {
        return;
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

    // Five unique vertical XY domain/bevel planes (`-X`, `+X`, `-Y`, `+Y`, and quad diagonal).
    for edge_plane in xy_planes {
        let (e_dist, e_start, e_end) = tw.clip_plane(edge_plane);
        let d1 = e_start.dot(edge_plane.normal) - e_dist;
        let d2 = e_end.dot(edge_plane.normal) - e_dist;

        if d2 > 0.0 {
            getout = true;
        }
        if d1 > 0.0 {
            startout = true;
        }
        if d1 > 0.0 && (d2 > 0.0 || d2 >= d1) {
            return;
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
