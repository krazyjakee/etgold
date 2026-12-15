//! Embedded IBSP v47 interior prefab colliders placed inside an [`super::EgwCollisionWorld`].

use std::sync::Arc;

use etgold_bsp::EgwBspPrefab;
use glam::Vec3;

use crate::clipmap::{RADIUS_EPSILON, TraceResult, TraceSphere, rotation_basis_for_angles};
use crate::collision_world::{CollisionWorld, IbspCollisionWorld};
use crate::contents::ENTITYNUM_WORLD;

/// Loop-invariant sweep parameters hoisted outside prefab broadphase and trace loops.
pub(super) struct PrefabSweepQuery {
    start: Vec3,
    end: Vec3,
    delta: Vec3,
    mins: Vec3,
    maxs: Vec3,
    start_c: Vec3,
    axial_ext: Vec3,
    rotated_ext: Vec3,
    content_mask: u32,
    capsule: bool,
    cur_frac: f32,
    cur_end: Vec3,
    pub(super) axial_mins: Vec3,
    pub(super) axial_maxs: Vec3,
    pub(super) rotated_mins: Vec3,
    pub(super) rotated_maxs: Vec3,
}

impl PrefabSweepQuery {
    pub(super) fn new(
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
        capsule: bool,
    ) -> Self {
        let offset = (mins + maxs) * 0.5;
        let sym_mins = mins - offset;
        let sym_maxs = maxs - offset;
        let abs_ext = sym_mins.abs().max(sym_maxs.abs());
        let mut axial_ext = abs_ext;
        let mut rotated_ext = Vec3::splat(abs_ext.length());
        if capsule {
            let s = TraceSphere::from_symmetric_size(sym_maxs);
            let cap_ext = Vec3::new(s.radius, s.radius, s.half_height);
            axial_ext = axial_ext.max(cap_ext);
            rotated_ext = rotated_ext.max(cap_ext);
        }
        let pad = Vec3::splat(1.0 + RADIUS_EPSILON);
        axial_ext += pad;
        rotated_ext += pad;

        let start_c = start + offset;
        let end_c = end + offset;
        let seg_min = start_c.min(end_c);
        let seg_max = start_c.max(end_c);
        Self {
            start,
            end,
            delta: end - start,
            mins,
            maxs,
            start_c,
            axial_ext,
            rotated_ext,
            content_mask,
            capsule,
            cur_frac: 1.0,
            cur_end: end,
            axial_mins: seg_min - axial_ext,
            axial_maxs: seg_max + axial_ext,
            rotated_mins: seg_min - rotated_ext,
            rotated_maxs: seg_max + rotated_ext,
        }
    }

    #[inline]
    pub(super) fn tighten(&mut self, frac: f32) {
        if frac >= self.cur_frac {
            return;
        }
        self.cur_frac = frac;
        self.cur_end = self.start + self.delta * frac;
        let end_c = self.start_c + self.delta * frac;
        let seg_min = self.start_c.min(end_c);
        let seg_max = self.start_c.max(end_c);
        self.axial_mins = seg_min - self.axial_ext;
        self.axial_maxs = seg_max + self.axial_ext;
        self.rotated_mins = seg_min - self.rotated_ext;
        self.rotated_maxs = seg_max + self.rotated_ext;
    }

    #[inline]
    pub(super) fn dda_half_ext(&self, has_rotated: bool) -> Vec3 {
        if has_rotated {
            self.rotated_ext
        } else {
            self.axial_ext
        }
    }
}

/// Embedded IBSP v47 interior prefab placed inside an [`super::EgwCollisionWorld`].
///
/// Transforms world-space traces and `point_contents` queries into the prefab's local frame
/// (inverse origin + inverse `angles_deg` rotation), evaluates [`IbspCollisionWorld`], and
/// transforms hit `end_pos` and `plane_normal` back to world space.
#[derive(Debug, Clone)]
pub struct EgwBspPrefabCollider {
    /// World-space Z-up placement origin.
    pub origin: Vec3,
    /// Euler orientation `[pitch, yaw, roll]` in degrees.
    pub angles_deg: Vec3,
    /// Portal area ID assigned to this interior (`-1` if unassigned).
    pub portal_area: i32,
    /// Compiled IBSP collision world for the prefab's local geometry.
    pub world: Arc<IbspCollisionWorld>,
    pub(super) world_mins: Vec3,
    pub(super) world_maxs: Vec3,
    pub(super) has_bounds: bool,
    pub(super) is_rotated: bool,
    pub(super) basis: Option<[Vec3; 3]>,
}

impl EgwBspPrefabCollider {
    /// Construct a placed IBSP prefab collider at `origin` and `angles_deg`.
    #[must_use]
    pub fn new(
        origin: Vec3,
        angles_deg: Vec3,
        portal_area: i32,
        world: impl Into<Arc<IbspCollisionWorld>>,
    ) -> Self {
        let world = world.into();
        let basis = rotation_basis_for_angles(angles_deg);
        let (world_mins, world_maxs, has_bounds) =
            compute_prefab_world_bounds(&world, origin, angles_deg, basis);
        Self {
            origin,
            angles_deg,
            portal_area,
            world,
            world_mins,
            world_maxs,
            has_bounds,
            is_rotated: basis.is_some(),
            basis,
        }
    }

    /// Construct a placed IBSP prefab collider from an [`EgwBspPrefab`] manifest entry.
    #[must_use]
    pub fn from_prefab(prefab: &EgwBspPrefab, world: impl Into<Arc<IbspCollisionWorld>>) -> Self {
        Self::new(
            Vec3::from_array(prefab.origin),
            Vec3::from_array(prefab.angles_deg),
            prefab.portal_area,
            world,
        )
    }

    /// Conservative world-space AABB of this prefab, if its IBSP `*0` bounds are valid.
    #[must_use]
    pub fn world_bounds(&self) -> Option<(Vec3, Vec3)> {
        self.has_bounds
            .then_some((self.world_mins, self.world_maxs))
    }

    /// Trace an axial box or capsule in world space against this transformed IBSP prefab.
    #[must_use]
    pub fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        if content_mask == 0 {
            return TraceResult::clear(end);
        }
        let query = PrefabSweepQuery::new(start, end, mins, maxs, content_mask, capsule);
        self.trace_with_query(&query)
            .unwrap_or_else(|| TraceResult::clear(end))
    }

    pub(super) fn trace_with_query(&self, query: &PrefabSweepQuery) -> Option<TraceResult> {
        if self.has_bounds {
            let (trace_mins, trace_maxs) = if self.is_rotated {
                (query.rotated_mins, query.rotated_maxs)
            } else {
                (query.axial_mins, query.axial_maxs)
            };
            if trace_maxs.x < self.world_mins.x
                || trace_mins.x > self.world_maxs.x
                || trace_maxs.y < self.world_mins.y
                || trace_mins.y > self.world_maxs.y
                || trace_maxs.z < self.world_mins.z
                || trace_mins.z > self.world_maxs.z
            {
                return None;
            }
        }
        let mut candidate = self.trace_world_segment(
            query.start,
            query.cur_end,
            query.mins,
            query.maxs,
            query.content_mask,
            query.capsule,
        );
        if query.cur_frac < 1.0 {
            if candidate.all_solid {
                // Verify against the full segment in case the mover started inside this prefab
                // and would have exited between `cur_frac` and `1.0`.
                candidate = self.trace_world_segment(
                    query.start,
                    query.end,
                    query.mins,
                    query.maxs,
                    query.content_mask,
                    query.capsule,
                );
            } else if candidate.fraction < 1.0 {
                candidate.fraction *= query.cur_frac;
            }
        }
        Some(candidate)
    }

    #[inline]
    fn trace_world_segment(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        if capsule {
            self.world.transformed_capsule_trace_with_basis(
                start,
                end,
                mins,
                maxs,
                0,
                content_mask,
                self.origin,
                self.angles_deg,
                self.basis,
            )
        } else {
            self.world.transformed_box_trace_with_basis(
                start,
                end,
                mins,
                maxs,
                0,
                content_mask,
                self.origin,
                self.angles_deg,
                self.basis,
            )
        }
    }

    /// Combined `CONTENTS_*` flags at world-space `point` inside this transformed IBSP prefab.
    #[must_use]
    pub fn point_contents(&self, point: Vec3) -> u32 {
        if self.has_bounds
            && (point.x < self.world_mins.x
                || point.x > self.world_maxs.x
                || point.y < self.world_mins.y
                || point.y > self.world_maxs.y
                || point.z < self.world_mins.z
                || point.z > self.world_maxs.z)
        {
            return 0;
        }
        self.world.transformed_point_contents_with_basis(
            point,
            0,
            self.origin,
            self.angles_deg,
            self.basis,
        )
    }
}

fn compute_prefab_world_bounds(
    world: &IbspCollisionWorld,
    origin: Vec3,
    angles_deg: Vec3,
    basis: Option<[Vec3; 3]>,
) -> (Vec3, Vec3, bool) {
    let Some((raw_mins, raw_maxs)) = world.inline_model_bounds(0) else {
        return (Vec3::ZERO, Vec3::ZERO, false);
    };
    if !origin.is_finite()
        || !angles_deg.is_finite()
        || !raw_mins.is_finite()
        || !raw_maxs.is_finite()
    {
        return (Vec3::ZERO, Vec3::ZERO, false);
    }
    let lo = raw_mins.min(raw_maxs);
    let hi = raw_mins.max(raw_maxs);
    let Some([fwd, left, up]) = basis else {
        return (origin + lo, origin + hi, true);
    };
    let mut wmin = Vec3::splat(f32::INFINITY);
    let mut wmax = Vec3::splat(f32::NEG_INFINITY);
    for sx in [lo.x, hi.x] {
        for sy in [lo.y, hi.y] {
            for sz in [lo.z, hi.z] {
                let corner = origin + fwd * sx + left * sy + up * sz;
                wmin = wmin.min(corner);
                wmax = wmax.max(corner);
            }
        }
    }
    (wmin, wmax, true)
}

/// Merge a prefab candidate trace into `trace` and tighten `query`.
/// Returns `true` when tracing can abort immediately (`all_solid` or `fraction == 0.0`).
#[inline]
pub(super) fn merge_prefab_candidate(
    mut candidate: TraceResult,
    trace: &mut TraceResult,
    query: &mut PrefabSweepQuery,
) -> bool {
    if candidate.all_solid {
        candidate.start_solid = true;
        candidate.entity_num = ENTITYNUM_WORLD;
        *trace = candidate;
        return true;
    }
    if candidate.start_solid {
        trace.start_solid = true;
    }
    if candidate.fraction < trace.fraction {
        let old_start_solid = trace.start_solid;
        candidate.entity_num = ENTITYNUM_WORLD;
        *trace = candidate;
        trace.start_solid |= old_start_solid;
        if trace.fraction == 0.0 {
            return true;
        }
        query.tighten(trace.fraction);
    }
    false
}
