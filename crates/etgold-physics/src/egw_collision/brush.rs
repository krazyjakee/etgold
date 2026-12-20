//! Convex collision brushes, inline clip models, and id Tech 3 brush trace helpers.

use etgold_bsp::EgwCollisionBrush;
use glam::Vec3;

use crate::clipmap::{
    BrushClipMode, ClipPlane, TraceResult, TraceSphere, test_box_in_brush_planes,
    trace_through_brush_planes,
};

/// Single outward clipping plane and surface flags of an [`EgwBrush`].
#[derive(Debug, Clone, Copy)]
pub(super) struct EgwBrushSide {
    plane: ClipPlane,
    surface_flags: u32,
}

/// Internal convex collision brush compiled from [`EgwCollisionBrush`], referencing a contiguous
/// slice in [`super::EgwCollisionWorld`]'s flattened `brush_sides` pool.
#[derive(Debug, Clone, Copy)]
pub(super) struct EgwBrush {
    pub(super) mins: Vec3,
    pub(super) maxs: Vec3,
    pub(super) contents: u32,
    pub(super) first_side: u32,
    pub(super) num_sides: u16,
}

impl EgwBrush {
    pub(super) fn from_manifest(
        src: &EgwCollisionBrush,
        sides_pool: &mut Vec<EgwBrushSide>,
    ) -> Self {
        let a = Vec3::from_array(src.mins);
        let b = Vec3::from_array(src.maxs);
        let mins = a.min(b);
        let maxs = a.max(b);
        let start = sides_pool.len();
        let Ok(first_side) = u32::try_from(start) else {
            return Self {
                mins,
                maxs,
                contents: src.contents,
                first_side: 0,
                num_sides: 0,
            };
        };
        let mut count = 0_u16;
        for plane in &src.planes {
            if count == u16::MAX {
                break;
            }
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
            sides_pool.push(EgwBrushSide {
                plane: ClipPlane::new(normal, dist),
                surface_flags: plane.surface_flags,
            });
            count += 1;
        }
        Self {
            mins,
            maxs,
            contents: src.contents,
            first_side,
            num_sides: count,
        }
    }

    #[inline]
    pub(super) fn sides<'a>(&self, sides_pool: &'a [EgwBrushSide]) -> &'a [EgwBrushSide] {
        let start = self.first_side as usize;
        let Some(end) = start.checked_add(usize::from(self.num_sides)) else {
            return &[];
        };
        sides_pool.get(start..end).unwrap_or(&[])
    }

    pub(super) fn contains_point(&self, point: Vec3, sides_pool: &[EgwBrushSide]) -> bool {
        let sides = self.sides(sides_pool);
        if sides.is_empty() || self.contents == 0 {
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
        sides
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
    pub(super) fn conservative_world_bounds_rotated(
        &self,
        origin: Vec3,
        rotated: bool,
    ) -> (Vec3, Vec3) {
        if rotated {
            let ext = Vec3::splat(self.radius);
            (origin - ext, origin + ext)
        } else {
            (origin + self.mins, origin + self.maxs)
        }
    }
}

/// Per-trace working state mirroring [`crate::clipmap::TraceWork`].
pub(super) struct EgwTraceWork {
    pub(super) start: Vec3,
    pub(super) end: Vec3,
    pub(super) delta: Vec3,
    pub(super) inv_delta_x: f32,
    pub(super) inv_delta_y: f32,
    pub(super) half_ext: Vec3,
    pub(super) bounds_mins: Vec3,
    pub(super) bounds_maxs: Vec3,
    offsets: [Vec3; 8],
    pub(super) brush_mask: u32,
    sphere: Option<TraceSphere>,
    start_minus_off: Vec3,
    start_plus_off: Vec3,
    end_minus_off: Vec3,
    end_plus_off: Vec3,
    upright_capsule: bool,
    /// `true` when tracing a zero-extent point ray (`mins == maxs == ZERO`, no capsule sphere).
    pub(super) is_point: bool,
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
        let is_point = sphere.is_none() && size_mins == Vec3::ZERO && size_maxs == Vec3::ZERO;
        let mut offsets = [Vec3::ZERO; 8];
        if !is_point && sphere.is_none() {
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

        let (start_minus_off, start_plus_off, end_minus_off, end_plus_off, upright_capsule) =
            if let Some(s) = sphere {
                let upright = s.offset.x == 0.0 && s.offset.y == 0.0 && s.offset.z > 0.0;
                (
                    start - s.offset,
                    start + s.offset,
                    end - s.offset,
                    end + s.offset,
                    upright,
                )
            } else {
                (start, start, end, end, false)
            };

        let half_ext = if is_point {
            // 4x SURFACE_CLIP_EPSILON keeps grazing hits safe without pulling 1u neighbor cells.
            Vec3::splat(0.125)
        } else if let Some(s) = sphere {
            s.offset.abs() + Vec3::splat(s.radius) + Vec3::ONE
        } else {
            size_mins.abs().max(size_maxs.abs()) + Vec3::ONE
        };
        let bounds_mins = start.min(end) - half_ext;
        let bounds_maxs = start.max(end) + half_ext;
        let delta = end - start;
        let inv_delta_x = if delta.x.abs() > 1e-12 {
            1.0 / delta.x
        } else {
            0.0
        };
        let inv_delta_y = if delta.y.abs() > 1e-12 {
            1.0 / delta.y
        } else {
            0.0
        };

        Self {
            start,
            end,
            delta,
            inv_delta_x,
            inv_delta_y,
            half_ext,
            bounds_mins,
            bounds_maxs,
            offsets,
            brush_mask,
            sphere,
            start_minus_off,
            start_plus_off,
            end_minus_off,
            end_plus_off,
            upright_capsule,
            is_point,
        }
    }

    #[inline]
    pub(super) fn brush_clip_mode(&self) -> BrushClipMode<'_> {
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

    #[inline]
    pub(super) fn clip_plane(&self, plane: &ClipPlane) -> (f32, Vec3, Vec3) {
        if self.is_point {
            return (plane.dist, self.start, self.end);
        }
        if let Some(s) = self.sphere {
            let dist = plane.dist + s.radius;
            let use_minus = if self.upright_capsule {
                plane.normal.z > 0.0
            } else {
                plane.normal.dot(s.offset) > 0.0
            };
            if use_minus {
                (dist, self.start_minus_off, self.end_minus_off)
            } else {
                (dist, self.start_plus_off, self.end_plus_off)
            }
        } else {
            let dist = plane.dist - self.offsets[(plane.signbits & 7) as usize].dot(plane.normal);
            (dist, self.start, self.end)
        }
    }
}

/// Exact id Tech 3 `CM_TestBoxInBrush` for axial box or capsule against a convex [`EgwBrush`].
pub(super) fn test_box_in_brush(
    brush: &EgwBrush,
    sides_pool: &[EgwBrushSide],
    tw: &EgwTraceWork,
    trace: &mut TraceResult,
) {
    test_box_in_brush_planes(
        brush.mins,
        brush.maxs,
        brush.contents,
        tw.bounds_mins,
        tw.bounds_maxs,
        tw.brush_clip_mode(),
        brush.sides(sides_pool).iter().map(|side| &side.plane),
        trace,
    );
}

/// Exact id Tech 3 `CM_TraceThroughBrush` for axial box or capsule against a convex [`EgwBrush`].
pub(super) fn trace_through_brush(
    brush: &EgwBrush,
    sides_pool: &[EgwBrushSide],
    tw: &EgwTraceWork,
    trace: &mut TraceResult,
) {
    trace_through_brush_planes(
        brush.mins,
        brush.maxs,
        brush.contents,
        tw.bounds_mins,
        tw.bounds_maxs,
        tw.brush_clip_mode(),
        brush
            .sides(sides_pool)
            .iter()
            .map(|side| (&side.plane, side.surface_flags)),
        trace,
    );
}
