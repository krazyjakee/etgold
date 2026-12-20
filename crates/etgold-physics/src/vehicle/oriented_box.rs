//! Oriented (rotated) box collision for drivable vehicle hulls (#86, #87).
//!
//! id Tech 3 temp boxes (`CM_TempBoxModel`) are always axis-aligned, so a vehicle hull linked as
//! a plain temp box ignores its yaw/pitch/roll: at non-axial headings players walk into the nose
//! and tail or bump into invisible corners. This module sweeps an axial box or upright capsule
//! (the player volume) against a box rotated by the entity's Euler angles, using the exact
//! separating-axis set of the two shapes (3 hull axes, 3 world axes and their 9 cross products),
//! so the result is exact for boxes and Q3-brush-accurate for capsules. With zero angles the
//! sweep degenerates to the 6 axial planes in `CM_InitBoxHull` order, i.e. exactly
//! [`crate::ClipMap::trace_temp_box`].
//!
//! The same functions back the server's [`crate::EgwCollisionWorld`] narrow phase (entities
//! marked with [`mark_oriented_hull_entity`]) and client prediction's
//! [`crate::DynamicEntityCollider::OrientedBox`], so both sides collide with the identical shape.

use glam::Vec3;

use crate::clipmap::{TraceResult, TraceSphere, angle_vectors};
use crate::collision_world::LinkedEntity;
use crate::contents::SURFACE_CLIP_EPSILON;

/// Maximum number of distinct separating axes between an axial mover and an oriented box.
const MAX_SAT_AXES: usize = 15;

/// Axes closer than this (`|a · b| >= 1 - EPS`) are treated as duplicates.
const AXIS_DUPLICATE_EPSILON: f32 = 1e-5;

/// Edge cross products shorter than this are degenerate (parallel edges) and skipped.
const MIN_CROSS_AXIS_LENGTH: f32 = 1e-3;

/// Penetration increase tolerated before a move that starts inside a hull counts as deeper.
const INSIDE_DEPTH_EPSILON: f32 = 1e-3;

/// A box with half extents `half_extents` along the orthonormal `axes` (`forward, left, up`)
/// centred at `center`, all in native Z-up Quake units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OrientedBox {
    /// World-space box centre.
    pub center: Vec3,
    /// Orthonormal box axes `[forward, left, up]` (id Tech 3 `AngleVectors`, `left = -right`).
    pub axes: [Vec3; 3],
    /// Non-negative half extents along [`Self::axes`].
    pub half_extents: Vec3,
    /// Local-space box centre `(lo + hi) * 0.5` used by [`Self::update_origin`] for exact
    /// translation-only updates without recomputing trigonometric axes or SAT planes.
    local_center: Vec3,
    /// Precomputed unique SAT separating axes between this box and an axis-aligned mover.
    sat_axes: [Vec3; MAX_SAT_AXES],
    /// Number of valid entries in [`Self::sat_axes`].
    sat_axis_count: u8,
    /// Precomputed [`Self::projection_radius`] along each axis in [`Self::sat_axes`].
    sat_hull_radii: [f32; MAX_SAT_AXES],
    /// Precomputed `sat_axes[i].dot(self.center)` for each axis in [`Self::sat_axes`].
    sat_center_dots: [f32; MAX_SAT_AXES],
}

impl OrientedBox {
    /// Build the oriented box for local bounds `[mins, maxs]` placed at `origin` and rotated by
    /// `angles_deg` (`[pitch, yaw, roll]`). Returns `None` for non-finite input.
    #[must_use]
    pub fn new(origin: Vec3, angles_deg: Vec3, mins: Vec3, maxs: Vec3) -> Option<Self> {
        if !(origin.is_finite() && angles_deg.is_finite() && mins.is_finite() && maxs.is_finite()) {
            return None;
        }
        let lo = mins.min(maxs);
        let hi = mins.max(maxs);
        let (forward, right, up) = angle_vectors(angles_deg);
        let axes = [forward, -right, up];
        let local_center = (lo + hi) * 0.5;
        let center =
            origin + axes[0] * local_center.x + axes[1] * local_center.y + axes[2] * local_center.z;
        let half_extents = (hi - lo) * 0.5;
        let (sat_axes, sat_axis_count) = compute_separating_axes(axes);
        let mut sat_hull_radii = [0.0_f32; MAX_SAT_AXES];
        let mut sat_center_dots = [0.0_f32; MAX_SAT_AXES];
        for i in 0..sat_axis_count {
            let n = sat_axes[i];
            sat_hull_radii[i] = half_extents.x * n.dot(axes[0]).abs()
                + half_extents.y * n.dot(axes[1]).abs()
                + half_extents.z * n.dot(axes[2]).abs();
            sat_center_dots[i] = n.dot(center);
        }
        Some(Self {
            center,
            axes,
            half_extents,
            local_center,
            sat_axes,
            sat_axis_count: sat_axis_count as u8,
            sat_hull_radii,
            sat_center_dots,
        })
    }

    /// Translation-only update: move this box to `new_origin` while preserving its orientation,
    /// extents, and precomputed SAT axes/radii.
    ///
    /// Produces bit-identical `center` and `sat_center_dots` to calling [`Self::new`] with the
    /// same `(angles_deg, mins, maxs)` and `new_origin`.
    #[inline]
    pub fn update_origin(&mut self, new_origin: Vec3) {
        let center = new_origin
            + self.axes[0] * self.local_center.x
            + self.axes[1] * self.local_center.y
            + self.axes[2] * self.local_center.z;
        self.center = center;
        let axis_count = usize::from(self.sat_axis_count);
        for i in 0..axis_count {
            self.sat_center_dots[i] = self.sat_axes[i].dot(center);
        }
    }

    /// Projection radius of the box onto unit direction `n` (`Σ eₖ |n · aₖ|`).
    #[inline]
    #[must_use]
    pub fn projection_radius(&self, n: Vec3) -> f32 {
        self.half_extents.x * n.dot(self.axes[0]).abs()
            + self.half_extents.y * n.dot(self.axes[1]).abs()
            + self.half_extents.z * n.dot(self.axes[2]).abs()
    }

    /// Support distance of the box along unit direction `n` (`max_{p ∈ box} n · p`).
    #[inline]
    #[must_use]
    pub fn support(&self, n: Vec3) -> f32 {
        n.dot(self.center) + self.projection_radius(n)
    }

    /// Tight world-space AABB `(mins, maxs)` of the oriented box.
    #[must_use]
    pub fn world_bounds(&self) -> (Vec3, Vec3) {
        let ext = Vec3::new(
            self.projection_radius(Vec3::X),
            self.projection_radius(Vec3::Y),
            self.projection_radius(Vec3::Z),
        );
        (self.center - ext, self.center + ext)
    }

    /// `true` when `point` lies inside (or on) the box.
    #[must_use]
    pub fn contains_point(&self, point: Vec3) -> bool {
        let rel = point - self.center;
        rel.dot(self.axes[0]).abs() <= self.half_extents.x
            && rel.dot(self.axes[1]).abs() <= self.half_extents.y
            && rel.dot(self.axes[2]).abs() <= self.half_extents.z
    }

    /// Precomputed unique separating axes between this box and an axis-aligned mover, in a fixed
    /// deterministic order: box axes, world axes, then `world × box` edge crosses.
    #[inline]
    #[must_use]
    pub fn separating_axes(&self) -> &[Vec3] {
        &self.sat_axes[..usize::from(self.sat_axis_count)]
    }

    /// Sweep the axial box `[mins, maxs]` (or upright capsule when `capsule` is `true`) from
    /// `start` to `end` against this precomputed oriented box.
    ///
    /// Identical to [`trace_oriented_box`] without recomputing the box axes from Euler angles.
    #[must_use]
    pub fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        contents: u32,
        capsule: bool,
    ) -> TraceResult {
        let mut trace = TraceResult::clear(end);
        let finite_mover =
            start.is_finite() && end.is_finite() && mins.is_finite() && maxs.is_finite();
        if contents == 0 || !finite_mover {
            return trace;
        }

        // Sweep the mover's centre point against the Minkowski sum expressed as plane offsets.
        let offset = (mins + maxs) * 0.5;
        let half = ((maxs - mins) * 0.5).abs();
        let sphere = capsule.then(|| TraceSphere::from_symmetric_size(half));
        let mover_radius = |n: Vec3| -> f32 {
            sphere.map_or_else(
                || half.x * n.x.abs() + half.y * n.y.abs() + half.z * n.z.abs(),
                |s| s.radius + s.offset.z.abs() * n.z.abs(),
            )
        };
        let start_c = start + offset;
        let end_c = end + offset;

        let axis_count = usize::from(self.sat_axis_count);
        let mut enter_frac = -1.0_f32;
        let mut leave_frac = 1.0_f32;
        let mut clip: Option<(Vec3, f32)> = None;
        let mut getout = false;
        let mut startout = false;
        // Signed distance to the nearest face (negative = penetration depth) at start / end.
        let mut start_depth = f32::NEG_INFINITY;
        let mut end_depth = f32::NEG_INFINITY;

        for i in 0..axis_count {
            let axis = self.sat_axes[i];
            let hull_rad = self.sat_hull_radii[i];
            let center_dot = self.sat_center_dots[i];
            let mover_rad = mover_radius(axis);
            let start_dot = start_c.dot(axis);
            let end_dot = end_c.dot(axis);

            // Evaluate `+axis` then `-axis` in one pass, reusing the symmetric projections.
            for (normal, hull_dist, d1, d2) in [
                (
                    axis,
                    center_dot + hull_rad,
                    start_dot - (center_dot + hull_rad + mover_rad),
                    end_dot - (center_dot + hull_rad + mover_rad),
                ),
                (
                    -axis,
                    -center_dot + hull_rad,
                    -start_dot - (-center_dot + hull_rad + mover_rad),
                    -end_dot - (-center_dot + hull_rad + mover_rad),
                ),
            ] {
                start_depth = start_depth.max(d1);
                end_depth = end_depth.max(d2);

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
                        clip = Some((normal, hull_dist));
                    }
                } else {
                    let f = ((d1 + SURFACE_CLIP_EPSILON) / (d1 - d2)).min(1.0);
                    if f < leave_frac {
                        leave_frac = f;
                    }
                }
            }
        }

        if !startout {
            trace.start_solid = true;
            // A mover that starts inside the hull (a vehicle drove into a standing player, a hull
            // bobbing on its suspension under a rider, or two hulls respawned overlapping) may
            // move along or out of it but never deeper, so nobody stays stuck inside a vehicle
            // (#87). Position tests (`start == end`) stay solid.
            if !getout && (start == end || end_depth < start_depth - INSIDE_DEPTH_EPSILON) {
                trace.all_solid = true;
                trace.fraction = 0.0;
                trace.contents = contents;
            }
            trace.end_pos = start + (end - start) * trace.fraction;
            return trace;
        }

        if enter_frac < leave_frac && enter_frac > -1.0 && enter_frac < trace.fraction {
            trace.fraction = enter_frac.max(0.0);
            if let Some((normal, dist)) = clip {
                trace.plane_normal = normal;
                trace.plane_dist = dist;
            }
            trace.contents = contents;
            trace.end_pos = start + (end - start) * trace.fraction;
        }
        trace
    }
}

/// Compute unique separating axes between a box with orthonormal `axes` and an axis-aligned mover,
/// in a fixed deterministic order: box axes, world axes, then `world × box` edge crosses.
fn compute_separating_axes(axes: [Vec3; 3]) -> ([Vec3; MAX_SAT_AXES], usize) {
    fn push(axis: Vec3, out: &mut [Vec3; MAX_SAT_AXES], count: &mut usize) {
        if *count >= MAX_SAT_AXES
            || out[..*count]
                .iter()
                .any(|existing| existing.dot(axis).abs() >= 1.0 - AXIS_DUPLICATE_EPSILON)
        {
            return;
        }
        out[*count] = axis;
        *count += 1;
    }
    let mut out = [Vec3::ZERO; MAX_SAT_AXES];
    let mut count = 0usize;
    for axis in axes {
        push(axis, &mut out, &mut count);
    }
    for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
        push(axis, &mut out, &mut count);
    }
    for world_axis in [Vec3::X, Vec3::Y, Vec3::Z] {
        for box_axis in axes {
            let cross = world_axis.cross(box_axis);
            let len = cross.length();
            if len > MIN_CROSS_AXIS_LENGTH {
                push(cross / len, &mut out, &mut count);
            }
        }
    }
    (out, count)
}

/// `true` when `point` lies inside local bounds `[mins, maxs]` placed at `origin` and rotated by
/// `angles_deg`.
#[must_use]
pub fn point_in_oriented_box(
    point: Vec3,
    origin: Vec3,
    angles_deg: Vec3,
    mins: Vec3,
    maxs: Vec3,
) -> bool {
    point.is_finite()
        && OrientedBox::new(origin, angles_deg, mins, maxs)
            .is_some_and(|obb| obb.contains_point(point))
}

/// Sweep the axial box `[mins, maxs]` (or, when `capsule`, the upright capsule fitted to it the
/// way `CM_Trace` fits `trap_TraceCapsule` volumes) from `start` to `end` against local bounds
/// `[box_mins, box_maxs]` placed at `box_origin` and rotated by `box_angles_deg`.
///
/// `CM_TraceThroughBrush` semantics (`SURFACE_CLIP_EPSILON` back-off, `start_solid` /
/// `all_solid`) over the exact separating-axis planes of the two shapes, except that a mover
/// starting inside the hull is only `all_solid` when the move takes it deeper (it can always
/// slide along or out of the hull; position tests still report `all_solid`).
/// `plane_normal` / `plane_dist` describe the hull face (or edge bevel) that was hit in world
/// space and `contents` is set on a hit. `entity_num` is left for the caller to fill in.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn trace_oriented_box(
    start: Vec3,
    end: Vec3,
    mins: Vec3,
    maxs: Vec3,
    box_origin: Vec3,
    box_angles_deg: Vec3,
    box_mins: Vec3,
    box_maxs: Vec3,
    contents: u32,
    capsule: bool,
) -> TraceResult {
    if contents == 0 {
        return TraceResult::clear(end);
    }
    let Some(obb) = OrientedBox::new(box_origin, box_angles_deg, box_mins, box_maxs) else {
        return TraceResult::clear(end);
    };
    obb.trace(start, end, mins, maxs, contents, capsule)
}

/// Mark a non-inline [`LinkedEntity`] as an oriented hull: collision worlds that understand the
/// marker ([`crate::EgwCollisionWorld`]) trace it as `[mins, maxs]` rotated by `angles_deg`
/// instead of an axis-aligned temp box.
///
/// [`LinkedEntity`] has no dedicated flag, so the marker is a self-owned entity
/// (`owner_num == entity_num`), which owner-based pass filtering already treats exactly like the
/// entity itself. Worlds that ignore the marker keep tracing an axial temp box.
pub fn mark_oriented_hull_entity(entity: &mut LinkedEntity) {
    entity.owner_num = entity.entity_num;
}

/// `true` when `entity` was marked with [`mark_oriented_hull_entity`].
#[inline]
#[must_use]
pub fn is_oriented_hull_entity(entity: &LinkedEntity) -> bool {
    entity.inline_model.is_none() && entity.owner_num == entity.entity_num
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipmap::ClipMap;
    use crate::contents::CONTENTS_SOLID;
    use crate::wet_move::{STAND_MAXS, STAND_MINS};

    const HULL_MINS: Vec3 = Vec3::new(-148.0, -70.0, 0.0);
    const HULL_MAXS: Vec3 = Vec3::new(144.0, 70.0, 104.0);

    #[test]
    fn unrotated_oriented_box_matches_temp_box_exactly() {
        let origin = Vec3::new(32.0, -16.0, 8.0);
        let cases = [
            (Vec3::new(-400.0, 0.0, 40.0), Vec3::new(400.0, 0.0, 40.0)),
            (Vec3::new(0.0, -300.0, 30.0), Vec3::new(10.0, 300.0, 30.0)),
            (Vec3::new(0.0, 0.0, 400.0), Vec3::new(0.0, 0.0, -400.0)),
            (
                Vec3::new(500.0, 500.0, 300.0),
                Vec3::new(600.0, 600.0, 320.0),
            ),
            (Vec3::new(10.0, 10.0, 40.0), Vec3::new(10.0, 10.0, 40.0)),
        ];
        for (start, end) in cases {
            let expected = ClipMap::trace_temp_box(
                start,
                end,
                STAND_MINS,
                STAND_MAXS,
                origin,
                HULL_MINS,
                HULL_MAXS,
                CONTENTS_SOLID,
            );
            let got = trace_oriented_box(
                start,
                end,
                STAND_MINS,
                STAND_MAXS,
                origin,
                Vec3::ZERO,
                HULL_MINS,
                HULL_MAXS,
                CONTENTS_SOLID,
                false,
            );
            assert_eq!(got.fraction, expected.fraction, "{start:?} -> {end:?}");
            assert_eq!(got.start_solid, expected.start_solid);
            assert_eq!(got.all_solid, expected.all_solid);
            assert_eq!(got.plane_normal, expected.plane_normal);
            assert_eq!(got.end_pos, expected.end_pos);
        }
    }

    #[test]
    fn yawed_hull_blocks_along_its_rotated_length_not_its_axial_box() {
        // A tank yawed 90 degrees: its 292-unit length now runs along world Y.
        let origin = Vec3::ZERO;
        let angles = Vec3::new(0.0, 90.0, 0.0);
        for capsule in [false, true] {
            // Walking toward the nose along -Y stops ~144 + 18 units out, not at the axial
            // half-width (70 + 18) the old temp box used.
            let tr = trace_oriented_box(
                Vec3::new(0.0, 400.0, 24.0),
                Vec3::new(0.0, 0.0, 24.0),
                STAND_MINS,
                STAND_MAXS,
                origin,
                angles,
                HULL_MINS,
                HULL_MAXS,
                CONTENTS_SOLID,
                capsule,
            );
            assert!(tr.fraction < 1.0, "capsule={capsule}");
            assert!(
                (tr.end_pos.y - (144.0 + 18.0)).abs() < 1.0,
                "capsule={capsule} stopped at {:?}",
                tr.end_pos
            );
            assert!((tr.plane_normal - Vec3::Y).length() < 1e-4);

            // Walking along world X past the side stops at the rotated half-width.
            let side = trace_oriented_box(
                Vec3::new(400.0, 0.0, 24.0),
                Vec3::new(0.0, 0.0, 24.0),
                STAND_MINS,
                STAND_MAXS,
                origin,
                angles,
                HULL_MINS,
                HULL_MAXS,
                CONTENTS_SOLID,
                capsule,
            );
            assert!((side.end_pos.x - (70.0 + 18.0)).abs() < 1.0);
        }

        // Standing just past the rotated side is clear, inside the hull is solid.
        let clear = trace_oriented_box(
            Vec3::new(100.0, 0.0, 24.0),
            Vec3::new(100.0, 0.0, 24.0),
            STAND_MINS,
            STAND_MAXS,
            origin,
            angles,
            HULL_MINS,
            HULL_MAXS,
            CONTENTS_SOLID,
            false,
        );
        assert!(!clear.start_solid);
        let inside = trace_oriented_box(
            Vec3::new(0.0, 120.0, 24.0),
            Vec3::new(0.0, 120.0, 24.0),
            STAND_MINS,
            STAND_MAXS,
            origin,
            angles,
            HULL_MINS,
            HULL_MAXS,
            CONTENTS_SOLID,
            true,
        );
        assert!(inside.start_solid && inside.all_solid);
        assert!(point_in_oriented_box(
            Vec3::new(0.0, 140.0, 50.0),
            origin,
            angles,
            HULL_MINS,
            HULL_MAXS
        ));
        assert!(!point_in_oriented_box(
            Vec3::new(140.0, 0.0, 50.0),
            origin,
            angles,
            HULL_MINS,
            HULL_MAXS
        ));
    }

    #[test]
    fn diagonal_and_tilted_hulls_are_exact_against_box_movers() {
        let origin = Vec3::new(64.0, 64.0, 0.0);
        let angles = Vec3::new(-10.0, 45.0, 6.0);
        let obb = OrientedBox::new(origin, angles, HULL_MINS, HULL_MAXS).expect("finite");
        let (wmin, wmax) = obb.world_bounds();
        // Every corner lies inside the reported world bounds.
        for x in [HULL_MINS.x, HULL_MAXS.x] {
            for y in [HULL_MINS.y, HULL_MAXS.y] {
                for z in [HULL_MINS.z, HULL_MAXS.z] {
                    let (f, r, u) = angle_vectors(angles);
                    let c = origin + f * x - r * y + u * z;
                    assert!(c.cmpge(wmin - 1e-3).all() && c.cmple(wmax + 1e-3).all());
                }
            }
        }
        // A zero-size ray through the hull centre hits; one through the empty AABB corner
        // region of the 45-degree hull does not.
        let hit = trace_oriented_box(
            obb.center - Vec3::new(600.0, 0.0, 0.0),
            obb.center + Vec3::new(600.0, 0.0, 0.0),
            Vec3::ZERO,
            Vec3::ZERO,
            origin,
            angles,
            HULL_MINS,
            HULL_MAXS,
            CONTENTS_SOLID,
            false,
        );
        assert!(hit.fraction < 1.0 && !hit.start_solid);
        let corner = Vec3::new(wmax.x - 2.0, wmax.y - 2.0, obb.center.z);
        assert!(!obb.contains_point(corner));
        let miss = trace_oriented_box(
            corner + Vec3::Z * 300.0,
            corner - Vec3::Z * 300.0,
            Vec3::ZERO,
            Vec3::ZERO,
            origin,
            angles,
            HULL_MINS,
            HULL_MAXS,
            CONTENTS_SOLID,
            false,
        );
        assert_eq!(miss.fraction, 1.0);
        // Non-finite hulls never collide (untrusted snapshots must not panic or block).
        let nan = trace_oriented_box(
            Vec3::ZERO,
            Vec3::X,
            STAND_MINS,
            STAND_MAXS,
            Vec3::splat(f32::NAN),
            angles,
            HULL_MINS,
            HULL_MAXS,
            CONTENTS_SOLID,
            true,
        );
        assert_eq!(nan.fraction, 1.0);
    }

    #[test]
    fn oriented_hull_marker_round_trips() {
        let mut ent = LinkedEntity::with_world_bounds(
            600,
            Vec3::ZERO,
            Vec3::new(0.0, 30.0, 0.0),
            HULL_MINS,
            HULL_MAXS,
            CONTENTS_SOLID,
            None,
            crate::contents::ENTITYNUM_NONE,
        );
        assert!(!is_oriented_hull_entity(&ent));
        mark_oriented_hull_entity(&mut ent);
        assert!(is_oriented_hull_entity(&ent));
        ent.inline_model = Some(1);
        assert!(!is_oriented_hull_entity(&ent));
    }

    #[test]
    fn movers_inside_a_hull_can_escape_but_never_go_deeper() {
        let origin = Vec3::ZERO;
        let angles = Vec3::new(0.0, 30.0, 0.0);
        let (fwd, right, _) = angle_vectors(angles);
        // Standing inside the hull, 20 units from its left flank.
        let inside = origin + fwd * 10.0 - right * 32.0 + Vec3::new(0.0, 0.0, 40.0);
        let trace = |end: Vec3| {
            trace_oriented_box(
                inside,
                end,
                STAND_MINS,
                STAND_MAXS,
                origin,
                angles,
                HULL_MINS,
                HULL_MAXS,
                CONTENTS_SOLID,
                true,
            )
        };
        let outward = trace(inside - right * 4.0);
        assert!(outward.start_solid && !outward.all_solid && outward.fraction == 1.0);
        let along = trace(inside + fwd * 4.0);
        assert!(along.start_solid && !along.all_solid && along.fraction == 1.0);
        let deeper = trace(inside + right * 4.0);
        assert!(deeper.all_solid && deeper.fraction == 0.0);
        let stay = trace(inside);
        assert!(stay.all_solid, "position tests inside the hull stay solid");
    }
}
