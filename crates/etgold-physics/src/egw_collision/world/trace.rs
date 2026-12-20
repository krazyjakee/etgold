//! Ray, box, capsule, and point-contents queries for [`super::EgwCollisionWorld`].

use glam::Vec3;

use super::super::brush::{EgwTraceWork, test_box_in_brush, trace_through_brush};
use super::super::grid::EGW_CHECK_COUNTS;
use super::super::prefab::{PrefabSweepQuery, merge_prefab_candidate};
use super::EgwCollisionWorld;
use crate::clipmap::{
    ModelWorldBounds, SphereMode, TraceResult, TraceSphere, TransformRotation,
    transformed_trace_common_with_rotation,
};
use crate::contents::{CONTENTS_SOLID, ENTITYNUM_WORLD};

impl EgwCollisionWorld {
    /// Conservative world-space broadphase AABB status for `model_idx` placed at `origin` with
    /// Euler angles `angles_deg`, using precomputed model bounds/radius with no per-query `sqrt`.
    #[inline]
    #[must_use]
    pub(crate) fn model_conservative_world_bounds(
        &self,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> ModelWorldBounds {
        self.model_conservative_world_bounds_rotated(model_idx, origin, angles_deg != Vec3::ZERO)
    }

    #[inline]
    #[must_use]
    fn model_conservative_world_bounds_rotated(
        &self,
        model_idx: usize,
        origin: Vec3,
        rotated: bool,
    ) -> ModelWorldBounds {
        match self.models.get(model_idx) {
            Some(model) if model_idx > 0 && model.brushes.is_empty() => ModelWorldBounds::Missing,
            Some(model) if model.bounds_valid => {
                let (wmin, wmax) = model.conservative_world_bounds_rotated(origin, rotated);
                ModelWorldBounds::Bounds(wmin, wmax)
            }
            Some(_) => ModelWorldBounds::Unbounded,
            None if model_idx > 0 => ModelWorldBounds::Missing,
            None => ModelWorldBounds::Unbounded,
        }
    }

    /// Transformed box/capsule trace with caller-controlled rotation and broadphase check.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[must_use]
    pub(crate) fn transformed_trace_with_rotation(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        rotation: TransformRotation,
        capsule: bool,
        check_broadphase: bool,
    ) -> TraceResult {
        if content_mask == 0 {
            return TraceResult::clear(end);
        }

        let model_bounds = (check_broadphase && model_idx > 0).then(|| {
            self.model_conservative_world_bounds_rotated(model_idx, origin, rotation.is_rotated())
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
                self.trace_internal(
                    start_l,
                    end_l,
                    sym_mins,
                    sym_maxs,
                    model_idx,
                    content_mask,
                    sphere_mode,
                )
            },
        )
    }

    /// Transformed `point_contents` when the caller has already verified the model's broadphase
    /// AABB via [`Self::model_conservative_world_bounds`].
    #[inline]
    #[must_use]
    pub(crate) fn transformed_point_contents_unchecked_bounds_with_rotation(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        rotation: TransformRotation,
    ) -> u32 {
        let rel = point - origin;
        let local = if let Some([fwd, left, up]) = rotation.resolve_basis() {
            Vec3::new(rel.dot(fwd), rel.dot(left), rel.dot(up))
        } else {
            rel
        };
        self.point_contents_internal(local, model_idx)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn trace_internal(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        sphere_mode: SphereMode,
    ) -> TraceResult {
        let mut trace = TraceResult::clear(end);
        if content_mask == 0 {
            return trace;
        }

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
        let tw =
            EgwTraceWork::with_sphere(tw_start, tw_end, size_mins, size_maxs, content_mask, sphere);
        let is_position_test = start == end;

        if model_idx > 0 {
            let Some(model) = self.models.get(model_idx) else {
                return trace;
            };
            for brush in &model.brushes {
                if (brush.contents & tw.brush_mask) == 0 {
                    continue;
                }
                if is_position_test {
                    test_box_in_brush(brush, &self.brush_sides, &tw, &mut trace);
                    if trace.all_solid {
                        break;
                    }
                } else {
                    trace_through_brush(brush, &self.brush_sides, &tw, &mut trace);
                    if trace.fraction == 0.0 {
                        break;
                    }
                }
            }
        } else {
            let mut prefab_query = (!self.bsp_prefabs.is_empty()).then(|| {
                let capsule = !matches!(sphere_mode, SphereMode::Box);
                PrefabSweepQuery::new(start, end, mins, maxs, content_mask, capsule)
            });

            if is_position_test {
                let (qmin, qmax) = if let Some(pq) = &prefab_query {
                    if self.grid.has_rotated_prefabs {
                        (
                            tw.bounds_mins.min(pq.rotated_mins),
                            tw.bounds_maxs.max(pq.rotated_maxs),
                        )
                    } else {
                        (
                            tw.bounds_mins.min(pq.axial_mins),
                            tw.bounds_maxs.max(pq.axial_maxs),
                        )
                    }
                } else {
                    (tw.bounds_mins, tw.bounds_maxs)
                };
                if let Some((c0, c1, r0, r1)) = self.grid.cell_range(qmin.x, qmin.y, qmax.x, qmax.y)
                {
                    if c0 == c1 && r0 == r1 {
                        let cell_idx = r0 * self.grid.cols + c0;
                        for &raw_b in self.grid.brush_slice(cell_idx) {
                            let Some(brush) = self.brushes.get(raw_b as usize) else {
                                continue;
                            };
                            if (brush.contents & tw.brush_mask) == 0 {
                                continue;
                            }
                            test_box_in_brush(brush, &self.brush_sides, &tw, &mut trace);
                            if trace.all_solid {
                                break;
                            }
                        }

                        if !trace.all_solid && (CONTENTS_SOLID & tw.brush_mask) != 0 {
                            for &raw_t in self.grid.tile_slice(cell_idx) {
                                let Some(tile) = self.heightfields.get(raw_t as usize) else {
                                    continue;
                                };
                                tile.position_test(&tw, &mut trace);
                                if trace.all_solid {
                                    break;
                                }
                            }
                        }

                        if !trace.all_solid
                            && let Some(pq) = &mut prefab_query
                        {
                            for &raw_p in self.grid.prefab_slice(cell_idx) {
                                let Some(prefab) = self.bsp_prefabs.get(raw_p as usize) else {
                                    continue;
                                };
                                if let Some(candidate) = prefab.trace_with_query(pq)
                                    && merge_prefab_candidate(candidate, &mut trace, pq)
                                {
                                    break;
                                }
                            }
                        }
                    } else {
                        EGW_CHECK_COUNTS.with_borrow_mut(|checks| {
                            let cc = checks.begin_trace(
                                self.brushes.len(),
                                self.heightfields.len(),
                                self.bsp_prefabs.len(),
                            );
                            'cells: for r in r0..=r1 {
                                let row_base = r * self.grid.cols;
                                for c in c0..=c1 {
                                    let cell_idx = row_base + c;
                                    for &raw_b in self.grid.brush_slice(cell_idx) {
                                        let b_idx = raw_b as usize;
                                        let Some(brush) = self.brushes.get(b_idx) else {
                                            continue;
                                        };
                                        if (brush.contents & tw.brush_mask) == 0
                                            || !checks.mark_brush(b_idx, cc)
                                        {
                                            continue;
                                        }
                                        test_box_in_brush(
                                            brush,
                                            &self.brush_sides,
                                            &tw,
                                            &mut trace,
                                        );
                                        if trace.all_solid {
                                            break 'cells;
                                        }
                                    }

                                    if (CONTENTS_SOLID & tw.brush_mask) != 0 {
                                        for &raw_t in self.grid.tile_slice(cell_idx) {
                                            let t_idx = raw_t as usize;
                                            let Some(tile) = self.heightfields.get(t_idx) else {
                                                continue;
                                            };
                                            if !checks.mark_tile(t_idx, cc) {
                                                continue;
                                            }
                                            tile.position_test(&tw, &mut trace);
                                            if trace.all_solid {
                                                break 'cells;
                                            }
                                        }
                                    }

                                    if let Some(pq) = &mut prefab_query {
                                        for &raw_p in self.grid.prefab_slice(cell_idx) {
                                            let p_idx = raw_p as usize;
                                            let Some(prefab) = self.bsp_prefabs.get(p_idx) else {
                                                continue;
                                            };
                                            if !checks.mark_prefab(p_idx, cc) {
                                                continue;
                                            }
                                            if let Some(candidate) = prefab.trace_with_query(pq)
                                                && merge_prefab_candidate(candidate, &mut trace, pq)
                                            {
                                                break 'cells;
                                            }
                                        }
                                    }
                                }
                            }
                        });
                    }
                }
            } else if self.grid.cols > 0 && self.grid.rows > 0 {
                let dda_half_ext = prefab_query.as_ref().map_or(tw.half_ext, |pq| {
                    tw.half_ext
                        .max(pq.dda_half_ext(self.grid.has_rotated_prefabs))
                });
                let sweep_min = tw.start.min(tw.end) - dda_half_ext;
                let sweep_max = tw.start.max(tw.end) + dda_half_ext;
                if let Some((c0, c1, r0, r1)) =
                    self.grid
                        .cell_range(sweep_min.x, sweep_min.y, sweep_max.x, sweep_max.y)
                {
                    if c0 == c1 && r0 == r1 {
                        let cell_idx = r0 * self.grid.cols + c0;
                        let mut abort = false;
                        for &raw_b in self.grid.brush_slice(cell_idx) {
                            let Some(brush) = self.brushes.get(raw_b as usize) else {
                                continue;
                            };
                            if (brush.contents & tw.brush_mask) == 0 {
                                continue;
                            }
                            let old_frac = trace.fraction;
                            trace_through_brush(brush, &self.brush_sides, &tw, &mut trace);
                            if trace.fraction == 0.0 {
                                abort = true;
                                break;
                            }
                            if trace.fraction < old_frac
                                && let Some(pq) = &mut prefab_query
                            {
                                pq.tighten(trace.fraction);
                            }
                        }

                        if !abort && (CONTENTS_SOLID & tw.brush_mask) != 0 {
                            for &raw_t in self.grid.tile_slice(cell_idx) {
                                let Some(tile) = self.heightfields.get(raw_t as usize) else {
                                    continue;
                                };
                                let old_frac = trace.fraction;
                                tile.trace(&tw, &mut trace);
                                if trace.fraction == 0.0 {
                                    abort = true;
                                    break;
                                }
                                if trace.fraction < old_frac
                                    && let Some(pq) = &mut prefab_query
                                {
                                    pq.tighten(trace.fraction);
                                }
                            }
                        }

                        if !abort
                            && let Some(pq) = &mut prefab_query
                        {
                            for &raw_p in self.grid.prefab_slice(cell_idx) {
                                let Some(prefab) = self.bsp_prefabs.get(raw_p as usize) else {
                                    continue;
                                };
                                if let Some(candidate) = prefab.trace_with_query(pq)
                                    && merge_prefab_candidate(candidate, &mut trace, pq)
                                {
                                    break;
                                }
                            }
                        }
                    } else {
                        EGW_CHECK_COUNTS.with_borrow_mut(|checks| {
                            let cc = checks.begin_trace(
                                self.brushes.len(),
                                self.heightfields.len(),
                                self.bsp_prefabs.len(),
                            );
                            self.grid
                                .dda_traverse(&tw, dda_half_ext, trace.fraction, |cell_idx| {
                                    for &raw_b in self.grid.brush_slice(cell_idx) {
                                        let b_idx = raw_b as usize;
                                        let Some(brush) = self.brushes.get(b_idx) else {
                                            continue;
                                        };
                                        if (brush.contents & tw.brush_mask) == 0
                                            || !checks.mark_brush(b_idx, cc)
                                        {
                                            continue;
                                        }
                                        let old_frac = trace.fraction;
                                        trace_through_brush(
                                            brush,
                                            &self.brush_sides,
                                            &tw,
                                            &mut trace,
                                        );
                                        if trace.fraction == 0.0 {
                                            return -1.0;
                                        }
                                        if trace.fraction < old_frac
                                            && let Some(pq) = &mut prefab_query
                                        {
                                            pq.tighten(trace.fraction);
                                        }
                                    }

                                    if (CONTENTS_SOLID & tw.brush_mask) != 0 {
                                        for &raw_t in self.grid.tile_slice(cell_idx) {
                                            let t_idx = raw_t as usize;
                                            let Some(tile) = self.heightfields.get(t_idx) else {
                                                continue;
                                            };
                                            if !checks.mark_tile(t_idx, cc) {
                                                continue;
                                            }
                                            let old_frac = trace.fraction;
                                            tile.trace(&tw, &mut trace);
                                            if trace.fraction == 0.0 {
                                                return -1.0;
                                            }
                                            if trace.fraction < old_frac
                                                && let Some(pq) = &mut prefab_query
                                            {
                                                pq.tighten(trace.fraction);
                                            }
                                        }
                                    }

                                    if let Some(pq) = &mut prefab_query {
                                        for &raw_p in self.grid.prefab_slice(cell_idx) {
                                            let p_idx = raw_p as usize;
                                            let Some(prefab) = self.bsp_prefabs.get(p_idx) else {
                                                continue;
                                            };
                                            if !checks.mark_prefab(p_idx, cc) {
                                                continue;
                                            }
                                            if let Some(candidate) = prefab.trace_with_query(pq)
                                                && merge_prefab_candidate(candidate, &mut trace, pq)
                                            {
                                                return -1.0;
                                            }
                                        }
                                    }

                                    trace.fraction
                                });
                        });
                    }
                }
            }

            if !self.grid.unbounded_brushes.is_empty() && !trace.all_solid && trace.fraction > 0.0 {
                for &raw_b in &self.grid.unbounded_brushes {
                    let Some(brush) = self.brushes.get(raw_b as usize) else {
                        continue;
                    };
                    if (brush.contents & tw.brush_mask) == 0 {
                        continue;
                    }
                    if is_position_test {
                        test_box_in_brush(brush, &self.brush_sides, &tw, &mut trace);
                        if trace.all_solid {
                            break;
                        }
                    } else {
                        let old_frac = trace.fraction;
                        trace_through_brush(brush, &self.brush_sides, &tw, &mut trace);
                        if trace.fraction == 0.0 {
                            break;
                        }
                        if trace.fraction < old_frac
                            && let Some(pq) = &mut prefab_query
                        {
                            pq.tighten(trace.fraction);
                        }
                    }
                }
            }

            if !self.grid.unbounded_prefabs.is_empty()
                && !trace.all_solid
                && trace.fraction > 0.0
                && let Some(pq) = &mut prefab_query
            {
                pq.tighten(trace.fraction);
                for &raw_p in &self.grid.unbounded_prefabs {
                    let Some(prefab) = self.bsp_prefabs.get(raw_p as usize) else {
                        continue;
                    };
                    if let Some(candidate) = prefab.trace_with_query(pq)
                        && merge_prefab_candidate(candidate, &mut trace, pq)
                    {
                        break;
                    }
                }
            }
        }

        if trace.fraction == 1.0 {
            trace.end_pos = end;
        } else {
            trace.end_pos = start + (end - start) * trace.fraction;
            trace.entity_num = ENTITYNUM_WORLD;
        }

        trace
    }

    pub(super) fn point_contents_internal(&self, point: Vec3, model_idx: usize) -> u32 {
        if model_idx > 0 {
            let Some(model) = self.models.get(model_idx) else {
                return 0;
            };
            let mut contents = 0_u32;
            for brush in &model.brushes {
                if brush.contains_point(point, &self.brush_sides) {
                    contents |= brush.contents;
                }
            }
            return contents;
        }

        let mut contents = 0_u32;
        if let Some(cell_idx) = self.grid.point_cell(point.x, point.y) {
            for &raw_b in self.grid.brush_slice(cell_idx) {
                if let Some(brush) = self.brushes.get(raw_b as usize)
                    && brush.contains_point(point, &self.brush_sides)
                {
                    contents |= brush.contents;
                }
            }
            for &raw_t in self.grid.tile_slice(cell_idx) {
                if let Some(tile) = self.heightfields.get(raw_t as usize) {
                    contents |= tile.point_contents(point);
                }
            }
            for &raw_p in self.grid.prefab_slice(cell_idx) {
                if let Some(prefab) = self.bsp_prefabs.get(raw_p as usize) {
                    contents |= prefab.point_contents(point);
                }
            }
        }
        for &raw_b in &self.grid.unbounded_brushes {
            if let Some(brush) = self.brushes.get(raw_b as usize)
                && brush.contains_point(point, &self.brush_sides)
            {
                contents |= brush.contents;
            }
        }
        for &raw_p in &self.grid.unbounded_prefabs {
            if let Some(prefab) = self.bsp_prefabs.get(raw_p as usize) {
                contents |= prefab.point_contents(point);
            }
        }
        contents
    }

    pub(crate) fn transformed_point_contents_with_rotation(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        rotation: TransformRotation,
    ) -> u32 {
        if model_idx > 0 {
            let Some(model) = self.models.get(model_idx) else {
                return 0;
            };
            if model.brushes.is_empty() {
                return 0;
            }
            if model.bounds_valid {
                let (wmin, wmax) =
                    model.conservative_world_bounds_rotated(origin, rotation.is_rotated());
                if !(wmin.x - 1.0..=wmax.x + 1.0).contains(&point.x)
                    || !(wmin.y - 1.0..=wmax.y + 1.0).contains(&point.y)
                    || !(wmin.z - 1.0..=wmax.z + 1.0).contains(&point.z)
                {
                    return 0;
                }
            }
        }
        self.transformed_point_contents_unchecked_bounds_with_rotation(
            point, model_idx, origin, rotation,
        )
    }

    /// Fast opaque any-hit line-of-sight query for zero-extent rays (`start -> end`).
    ///
    /// Aborts 2D grid DDA and heightfield mip-pyramid DDA the instant any opaque brush, terrain
    /// triangle, or prefab blocks the segment before `clear_fraction` (or starts in solid).
    /// Returns `None` only when a translucent surface is hit with no opaque blocker yet so the
    /// caller can run step-through penetration tracing.
    pub(super) fn los_ray_clear_internal(
        &self,
        start: Vec3,
        end: Vec3,
        content_mask: u32,
        translucent_contents: u32,
        translucent_surface_flags: u32,
        clear_fraction: f32,
    ) -> Option<bool> {
        if content_mask == 0 {
            return Some(true);
        }
        if !start.is_finite() || !end.is_finite() {
            return Some(false);
        }
        if start == end {
            return None;
        }

        let tw = EgwTraceWork::with_sphere(start, end, Vec3::ZERO, Vec3::ZERO, content_mask, None);
        let mut prefab_query = (!self.bsp_prefabs.is_empty()).then(|| {
            PrefabSweepQuery::new(start, end, Vec3::ZERO, Vec3::ZERO, content_mask, false)
        });
        let mut opaque_blocked = false;
        let mut saw_translucent = false;

        if self.grid.cols > 0 && self.grid.rows > 0 {
            let dda_half_ext = prefab_query.as_ref().map_or(tw.half_ext, |pq| {
                tw.half_ext
                    .max(pq.dda_half_ext(self.grid.has_rotated_prefabs))
            });
            let sweep_min = tw.start.min(tw.end) - dda_half_ext;
            let sweep_max = tw.start.max(tw.end) + dda_half_ext;
            if let Some((c0, c1, r0, r1)) =
                self.grid
                    .cell_range(sweep_min.x, sweep_min.y, sweep_max.x, sweep_max.y)
            {
                if c0 == c1 && r0 == r1 {
                    let cell_idx = r0 * self.grid.cols + c0;
                    for &raw_b in self.grid.brush_slice(cell_idx) {
                        let Some(brush) = self.brushes.get(raw_b as usize) else {
                            continue;
                        };
                        if (brush.contents & tw.brush_mask) == 0 {
                            continue;
                        }
                        let mut tmp = TraceResult::clear(end);
                        trace_through_brush(brush, &self.brush_sides, &tw, &mut tmp);
                        if tmp.all_solid || tmp.start_solid {
                            opaque_blocked = true;
                            break;
                        }
                        if tmp.fraction < clear_fraction {
                            let is_translucent = (tmp.contents & translucent_contents) != 0
                                || (tmp.surface_flags & translucent_surface_flags) != 0;
                            if !is_translucent {
                                opaque_blocked = true;
                                break;
                            }
                            saw_translucent = true;
                        }
                    }

                    if !opaque_blocked && (CONTENTS_SOLID & tw.brush_mask) != 0 {
                        for &raw_t in self.grid.tile_slice(cell_idx) {
                            let Some(tile) = self.heightfields.get(raw_t as usize) else {
                                continue;
                            };
                            let tile_opaque = (CONTENTS_SOLID & translucent_contents) == 0
                                && (tile.all_surface_flags & translucent_surface_flags) == 0;
                            let mut tmp = TraceResult::clear(end);
                            if tile_opaque {
                                tile.trace_early_exit(&tw, &mut tmp, clear_fraction);
                                if tmp.all_solid || tmp.start_solid || tmp.fraction < clear_fraction
                                {
                                    opaque_blocked = true;
                                    break;
                                }
                            } else {
                                tile.trace(&tw, &mut tmp);
                                if tmp.all_solid || tmp.start_solid {
                                    opaque_blocked = true;
                                    break;
                                }
                                if tmp.fraction < clear_fraction {
                                    if (tmp.surface_flags & translucent_surface_flags) == 0 {
                                        opaque_blocked = true;
                                        break;
                                    }
                                    saw_translucent = true;
                                }
                            }
                        }
                    }

                    if !opaque_blocked
                        && let Some(pq) = &mut prefab_query
                    {
                        for &raw_p in self.grid.prefab_slice(cell_idx) {
                            let Some(prefab) = self.bsp_prefabs.get(raw_p as usize) else {
                                continue;
                            };
                            if let Some(cand) = prefab.trace_with_query(pq) {
                                if cand.all_solid || cand.start_solid {
                                    opaque_blocked = true;
                                    break;
                                }
                                if cand.fraction < clear_fraction {
                                    let is_translucent = (cand.contents & translucent_contents) != 0
                                        || (cand.surface_flags & translucent_surface_flags) != 0;
                                    if !is_translucent {
                                        opaque_blocked = true;
                                        break;
                                    }
                                    saw_translucent = true;
                                }
                            }
                        }
                    }
                } else {
                    EGW_CHECK_COUNTS.with_borrow_mut(|checks| {
                        let cc = checks.begin_trace(
                            self.brushes.len(),
                            self.heightfields.len(),
                            self.bsp_prefabs.len(),
                        );
                        self.grid
                            .dda_traverse(&tw, dda_half_ext, clear_fraction, |cell_idx| {
                                for &raw_b in self.grid.brush_slice(cell_idx) {
                                    let b_idx = raw_b as usize;
                                    let Some(brush) = self.brushes.get(b_idx) else {
                                        continue;
                                    };
                                    if (brush.contents & tw.brush_mask) == 0
                                        || !checks.mark_brush(b_idx, cc)
                                    {
                                        continue;
                                    }
                                    let mut tmp = TraceResult::clear(end);
                                    trace_through_brush(brush, &self.brush_sides, &tw, &mut tmp);
                                    if tmp.all_solid || tmp.start_solid {
                                        opaque_blocked = true;
                                        return -1.0;
                                    }
                                    if tmp.fraction < clear_fraction {
                                        let is_translucent = (tmp.contents & translucent_contents)
                                            != 0
                                            || (tmp.surface_flags & translucent_surface_flags) != 0;
                                        if !is_translucent {
                                            opaque_blocked = true;
                                            return -1.0;
                                        }
                                        saw_translucent = true;
                                    }
                                }

                                if (CONTENTS_SOLID & tw.brush_mask) != 0 {
                                    for &raw_t in self.grid.tile_slice(cell_idx) {
                                        let t_idx = raw_t as usize;
                                        let Some(tile) = self.heightfields.get(t_idx) else {
                                            continue;
                                        };
                                        if !checks.mark_tile(t_idx, cc) {
                                            continue;
                                        }
                                        let tile_opaque = (CONTENTS_SOLID & translucent_contents)
                                            == 0
                                            && (tile.all_surface_flags & translucent_surface_flags)
                                                == 0;
                                        let mut tmp = TraceResult::clear(end);
                                        if tile_opaque {
                                            tile.trace_early_exit(&tw, &mut tmp, clear_fraction);
                                            if tmp.all_solid
                                                || tmp.start_solid
                                                || tmp.fraction < clear_fraction
                                            {
                                                opaque_blocked = true;
                                                return -1.0;
                                            }
                                        } else {
                                            tile.trace(&tw, &mut tmp);
                                            if tmp.all_solid || tmp.start_solid {
                                                opaque_blocked = true;
                                                return -1.0;
                                            }
                                            if tmp.fraction < clear_fraction {
                                                if (tmp.surface_flags & translucent_surface_flags)
                                                    == 0
                                                {
                                                    opaque_blocked = true;
                                                    return -1.0;
                                                }
                                                saw_translucent = true;
                                            }
                                        }
                                    }
                                }

                                if let Some(pq) = &mut prefab_query {
                                    for &raw_p in self.grid.prefab_slice(cell_idx) {
                                        let p_idx = raw_p as usize;
                                        let Some(prefab) = self.bsp_prefabs.get(p_idx) else {
                                            continue;
                                        };
                                        if !checks.mark_prefab(p_idx, cc) {
                                            continue;
                                        }
                                        if let Some(cand) = prefab.trace_with_query(pq) {
                                            if cand.all_solid || cand.start_solid {
                                                opaque_blocked = true;
                                                return -1.0;
                                            }
                                            if cand.fraction < clear_fraction {
                                                let is_translucent =
                                                    (cand.contents & translucent_contents) != 0
                                                        || (cand.surface_flags
                                                            & translucent_surface_flags)
                                                            != 0;
                                                if !is_translucent {
                                                    opaque_blocked = true;
                                                    return -1.0;
                                                }
                                                saw_translucent = true;
                                            }
                                        }
                                    }
                                }

                                clear_fraction
                            });
                    });
                }
            }
        }

        if !opaque_blocked && !self.grid.unbounded_brushes.is_empty() {
            for &raw_b in &self.grid.unbounded_brushes {
                let Some(brush) = self.brushes.get(raw_b as usize) else {
                    continue;
                };
                if (brush.contents & tw.brush_mask) == 0 {
                    continue;
                }
                let mut tmp = TraceResult::clear(end);
                trace_through_brush(brush, &self.brush_sides, &tw, &mut tmp);
                if tmp.all_solid || tmp.start_solid {
                    opaque_blocked = true;
                    break;
                }
                if tmp.fraction < clear_fraction {
                    let is_translucent = (tmp.contents & translucent_contents) != 0
                        || (tmp.surface_flags & translucent_surface_flags) != 0;
                    if !is_translucent {
                        opaque_blocked = true;
                        break;
                    }
                    saw_translucent = true;
                }
            }
        }

        if !opaque_blocked
            && !self.grid.unbounded_prefabs.is_empty()
            && let Some(pq) = &mut prefab_query
        {
            for &raw_p in &self.grid.unbounded_prefabs {
                let Some(prefab) = self.bsp_prefabs.get(raw_p as usize) else {
                    continue;
                };
                if let Some(cand) = prefab.trace_with_query(pq) {
                    if cand.all_solid || cand.start_solid {
                        opaque_blocked = true;
                        break;
                    }
                    if cand.fraction < clear_fraction {
                        let is_translucent = (cand.contents & translucent_contents) != 0
                            || (cand.surface_flags & translucent_surface_flags) != 0;
                        if !is_translucent {
                            opaque_blocked = true;
                            break;
                        }
                        saw_translucent = true;
                    }
                }
            }
        }

        if opaque_blocked {
            Some(false)
        } else if saw_translucent {
            None
        } else {
            Some(true)
        }
    }
}
