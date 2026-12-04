//! Convex collision brushes, inline clip models, and id Tech 3 brush trace helpers.

use etgold_bsp::EgwCollisionBrush;
use glam::Vec3;

use crate::clipmap::{ClipPlane, TraceResult, TraceSphere};
use crate::contents::SURFACE_CLIP_EPSILON;

/// Single outward clipping plane and surface flags of an [`EgwBrush`].
#[derive(Debug, Clone, Copy)]
pub(super) struct EgwBrushSide {
    plane: ClipPlane,
    surface_flags: u32,
}

/// Internal convex collision brush compiled from [`EgwCollisionBrush`].
#[derive(Debug, Clone)]
pub(super) struct EgwBrush {
    pub(super) mins: Vec3,
    pub(super) maxs: Vec3,
    pub(super) contents: u32,
    sides: Vec<EgwBrushSide>,
}

impl EgwBrush {
    pub(super) fn from_manifest(src: &EgwCollisionBrush) -> Self {
        let a = Vec3::from_array(src.mins);
        let b = Vec3::from_array(src.maxs);
        let mins = a.min(b);
        let maxs = a.max(b);
        let mut sides = Vec::with_capacity(src.planes.len());
        for plane in &src.planes {
            let raw_normal = Vec3::from_array(plane.normal);
            let len = raw_normal.length();
            if !len.is_finite() || len <= 1e-6 {
                continue;
            }
            let normal = raw_normal / len;
            let dist = plane.dist / len;
            if !dist.is_finite() {
                continue;
            }
            sides.push(EgwBrushSide {
                plane: ClipPlane::new(normal, dist),
                surface_flags: plane.surface_flags,
            });
        }
        Self {
            mins,
            maxs,
            contents: src.contents,
            sides,
        }
    }

    pub(super) fn contains_point(&self, point: Vec3) -> bool {
        if self.sides.is_empty() || self.contents == 0 {
            return false;
        }
        if point.x < self.mins.x
            || point.x > self.maxs.x
            || point.y < self.mins.y
            || point.y > self.maxs.y
            || point.z < self.mins.z
            || point.z > self.maxs.z
        {
            return false;
        }
        self.sides
            .iter()
            .all(|side| side.plane.signed_distance(point) <= 0.0)
    }
}

/// Worldspawn (`0`) or inline brush submodel (`1..`) metadata and local brushes.
#[derive(Debug, Clone)]
pub(super) struct EgwClipModel {
    pub(super) mins: Vec3,
    pub(super) maxs: Vec3,
    radius: f32,
    pub(super) bounds_valid: bool,
    pub(super) brushes: Vec<EgwBrush>,
}

impl EgwClipModel {
    pub(super) fn new(mins: Vec3, maxs: Vec3, brushes: Vec<EgwBrush>) -> Self {
        let bounds_valid = mins.is_finite() && maxs.is_finite() && mins.cmple(maxs).all();
        let radius = if bounds_valid {
            mins.abs().max(maxs.abs()).length()
        } else {
            0.0
        };
        Self {
            mins,
            maxs,
            radius,
            bounds_valid,
            brushes,
        }
    }

    #[inline]
    pub(super) fn conservative_world_bounds(&self, origin: Vec3, angles_deg: Vec3) -> (Vec3, Vec3) {
        if angles_deg == Vec3::ZERO {
            (origin + self.mins, origin + self.maxs)
        } else {
            let ext = Vec3::splat(self.radius);
            (origin - ext, origin + ext)
        }
    }
}

/// Sweep volume mode for [`super::EgwCollisionWorld`].
#[derive(Debug, Clone, Copy)]
pub(super) enum SphereMode {
    Box,
    Capsule,
    Explicit(TraceSphere),
}

/// Per-trace working state mirroring [`crate::clipmap::TraceWork`].
pub(super) struct EgwTraceWork {
    pub(super) start: Vec3,
    pub(super) end: Vec3,
    pub(super) half_ext: Vec3,
    pub(super) bounds_mins: Vec3,
    pub(super) bounds_maxs: Vec3,
    offsets: [Vec3; 8],
    pub(super) brush_mask: u32,
    sphere: Option<TraceSphere>,
}

impl EgwTraceWork {
    pub(super) fn with_sphere(
        start: Vec3,
        end: Vec3,
        size_mins: Vec3,
        size_maxs: Vec3,
        brush_mask: u32,
        sphere: Option<TraceSphere>,
    ) -> Self {
        let mut offsets = [Vec3::ZERO; 8];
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

        let half_ext = if let Some(s) = sphere {
            s.offset.abs() + Vec3::splat(s.radius) + Vec3::ONE
        } else {
            size_mins.abs().max(size_maxs.abs()) + Vec3::ONE
        };
        let bounds_mins = start.min(end) - half_ext;
        let bounds_maxs = start.max(end) + half_ext;

        Self {
            start,
            end,
            half_ext,
            bounds_mins,
            bounds_maxs,
            offsets,
            brush_mask,
            sphere,
        }
    }

    #[inline]
    pub(super) fn clip_plane(&self, plane: &ClipPlane) -> (f32, Vec3, Vec3) {
        if let Some(s) = self.sphere {
            let dist = plane.dist + s.radius;
            let t = plane.normal.dot(s.offset);
            if t > 0.0 {
                (dist, self.start - s.offset, self.end - s.offset)
            } else {
                (dist, self.start + s.offset, self.end + s.offset)
            }
        } else {
            let dist = plane.dist - self.offsets[(plane.signbits & 7) as usize].dot(plane.normal);
            (dist, self.start, self.end)
        }
    }
}

/// Exact id Tech 3 `CM_TestBoxInBrush` for axial box or capsule against a convex [`EgwBrush`].
pub(super) fn test_box_in_brush(brush: &EgwBrush, tw: &EgwTraceWork, trace: &mut TraceResult) {
    if brush.sides.is_empty() {
        return;
    }
    if tw.bounds_maxs.x < brush.mins.x
        || tw.bounds_mins.x > brush.maxs.x
        || tw.bounds_maxs.y < brush.mins.y
        || tw.bounds_mins.y > brush.maxs.y
        || tw.bounds_maxs.z < brush.mins.z
        || tw.bounds_mins.z > brush.maxs.z
    {
        return;
    }

    for side in &brush.sides {
        let (dist, startp, _) = tw.clip_plane(&side.plane);
        if startp.dot(side.plane.normal) - dist > 0.0 {
            return;
        }
    }

    trace.start_solid = true;
    trace.all_solid = true;
    trace.fraction = 0.0;
    trace.contents = brush.contents;
}

/// Exact id Tech 3 `CM_TraceThroughBrush` for axial box or capsule against a convex [`EgwBrush`].
pub(super) fn trace_through_brush(brush: &EgwBrush, tw: &EgwTraceWork, trace: &mut TraceResult) {
    if brush.sides.is_empty() {
        return;
    }
    if tw.bounds_maxs.x < brush.mins.x
        || tw.bounds_mins.x > brush.maxs.x
        || tw.bounds_maxs.y < brush.mins.y
        || tw.bounds_mins.y > brush.maxs.y
        || tw.bounds_maxs.z < brush.mins.z
        || tw.bounds_mins.z > brush.maxs.z
    {
        return;
    }

    let mut enter_frac = -1.0_f32;
    let mut leave_frac = 1.0_f32;
    let mut clip_plane: Option<ClipPlane> = None;
    let mut hit_surface_flags = 0_u32;
    let mut getout = false;
    let mut startout = false;

    for side in &brush.sides {
        let (dist, startp, endp) = tw.clip_plane(&side.plane);
        let d1 = startp.dot(side.plane.normal) - dist;
        let d2 = endp.dot(side.plane.normal) - dist;

        if d2 > 0.0 {
            getout = true;
        }
        if d1 > 0.0 {
            startout = true;
        }

        if d1 > 0.0 && (d2 >= SURFACE_CLIP_EPSILON || d2 >= d1) {
            return;
        }
        if d1 <= 0.0 && d2 <= 0.0 {
            continue;
        }

        if d1 > d2 {
            let f = ((d1 - SURFACE_CLIP_EPSILON) / (d1 - d2)).max(0.0);
            if f > enter_frac {
                enter_frac = f;
                clip_plane = Some(side.plane);
                hit_surface_flags = side.surface_flags;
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
        }
        return;
    }

    if enter_frac < leave_frac && enter_frac > -1.0 && enter_frac < trace.fraction {
        trace.fraction = enter_frac.max(0.0);
        if let Some(plane) = clip_plane {
            trace.plane_normal = plane.normal;
            trace.plane_dist = plane.dist;
        }
        trace.surface_flags = hit_surface_flags;
        trace.contents = brush.contents;
    }
}
