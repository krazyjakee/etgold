//! Ray, box, capsule, and point-contents queries for [`super::EgwCollisionWorld`].

use glam::Vec3;

use super::super::brush::{EgwTraceWork, SphereMode, test_box_in_brush, trace_through_brush};
use super::super::grid::EGW_CHECK_COUNTS;
use super::super::prefab::{PrefabSweepQuery, merge_prefab_candidate};
use super::EgwCollisionWorld;
use crate::clipmap::{ModelWorldBounds, RADIUS_EPSILON, TraceResult, TraceSphere, angle_vectors};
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
        match self.models.get(model_idx) {
            Some(model) if model_idx > 0 && model.brushes.is_empty() => ModelWorldBounds::Missing,
            Some(model) if model.bounds_valid => {
                let (wmin, wmax) = model.conservative_world_bounds(origin, angles_deg);
                ModelWorldBounds::Bounds(wmin, wmax)
            }
            Some(_) => ModelWorldBounds::Unbounded,
            None if model_idx > 0 => ModelWorldBounds::Missing,
            None => ModelWorldBounds::Unbounded,
        }
    }

    /// Transformed box/capsule trace with caller-controlled broadphase check (used by
    /// [`ClipMap::transformed_trace_unchecked_bounds`]).
    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[must_use]
    pub(crate) fn transformed_trace_with_broadphase(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
        capsule: bool,
        check_broadphase: bool,
    ) -> TraceResult {
        self.transformed_trace_internal(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            angles_deg,
            capsule,
            check_broadphase,
        )
    }

    /// Transformed `point_contents` when the caller has already verified the model's broadphase
    /// AABB via [`Self::model_conservative_world_bounds`].
    #[inline]
    #[must_use]
    pub(crate) fn transformed_point_contents_unchecked_bounds(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> u32 {
        let rel = point - origin;
        let local = if angles_deg != Vec3::ZERO {
            let (fwd, right, up) = angle_vectors(angles_deg);
            let left = -right;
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
                    test_box_in_brush(brush, &tw, &mut trace);
                    if trace.all_solid {
                        break;
                    }
                } else {
                    trace_through_brush(brush, &tw, &mut trace);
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
                                for &raw_b in &self.grid.brush_cells[cell_idx] {
                                    let b_idx = raw_b as usize;
                                    let Some(brush) = self.brushes.get(b_idx) else {
                                        continue;
                                    };
                                    if (brush.contents & tw.brush_mask) == 0
                                        || !checks.mark_brush(b_idx, cc)
                                    {
                                        continue;
                                    }
                                    test_box_in_brush(brush, &tw, &mut trace);
                                    if trace.all_solid {
                                        break 'cells;
                                    }
                                }

                                if (CONTENTS_SOLID & tw.brush_mask) != 0 {
                                    for &raw_t in &self.grid.tile_cells[cell_idx] {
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
                                    for &raw_p in &self.grid.prefab_cells[cell_idx] {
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
            } else if self.grid.cols > 0 && self.grid.rows > 0 {
                let dda_half_ext = prefab_query.as_ref().map_or(tw.half_ext, |pq| {
                    tw.half_ext
                        .max(pq.dda_half_ext(self.grid.has_rotated_prefabs))
                });
                EGW_CHECK_COUNTS.with_borrow_mut(|checks| {
                    let cc = checks.begin_trace(
                        self.brushes.len(),
                        self.heightfields.len(),
                        self.bsp_prefabs.len(),
                    );
                    self.grid
                        .dda_traverse(&tw, dda_half_ext, trace.fraction, |cell_idx| {
                            for &raw_b in &self.grid.brush_cells[cell_idx] {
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
                                trace_through_brush(brush, &tw, &mut trace);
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
                                for &raw_t in &self.grid.tile_cells[cell_idx] {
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
                                for &raw_p in &self.grid.prefab_cells[cell_idx] {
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

    #[allow(clippy::too_many_arguments)]
    pub(super) fn transformed_trace_internal(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
        capsule: bool,
        check_broadphase: bool,
    ) -> TraceResult {
        if content_mask == 0 {
            return TraceResult::clear(end);
        }

        let offset = (mins + maxs) * 0.5;
        let sym_mins = mins - offset;
        let sym_maxs = maxs - offset;
        let rotated = angles_deg != Vec3::ZERO;

        if check_broadphase && model_idx > 0 {
            let Some(model) = self.models.get(model_idx) else {
                return TraceResult::clear(end);
            };
            if model.brushes.is_empty() {
                return TraceResult::clear(end);
            }
            if model.bounds_valid {
                let (model_wmins, model_wmaxs) =
                    model.conservative_world_bounds(origin, angles_deg);
                let start_c = start + offset;
                let end_c = end + offset;
                let pad = Vec3::splat(1.0 + RADIUS_EPSILON);
                let trace_ext = if rotated {
                    Vec3::splat(sym_mins.abs().max(sym_maxs.abs()).length()) + pad
                } else {
                    let mut ext = sym_mins.abs().max(sym_maxs.abs());
                    if capsule {
                        let s = TraceSphere::from_symmetric_size(sym_maxs);
                        ext = ext.max(Vec3::new(s.radius, s.radius, s.half_height));
                    }
                    ext + pad
                };
                let trace_mins = start_c.min(end_c) - trace_ext;
                let trace_maxs = start_c.max(end_c) + trace_ext;
                if trace_maxs.x < model_wmins.x
                    || trace_mins.x > model_wmaxs.x
                    || trace_maxs.y < model_wmins.y
                    || trace_mins.y > model_wmaxs.y
                    || trace_maxs.z < model_wmins.z
                    || trace_mins.z > model_wmaxs.z
                {
                    return TraceResult::clear(end);
                }
            }
        }

        let rel_start = start + offset - origin;
        let rel_end = end + offset - origin;

        let (forward, left, up) = if rotated {
            let (fwd, right, up) = angle_vectors(angles_deg);
            (fwd, -right, up)
        } else {
            (Vec3::X, Vec3::Y, Vec3::Z)
        };

        let (start_l, end_l) = if rotated {
            (
                Vec3::new(
                    rel_start.dot(forward),
                    rel_start.dot(left),
                    rel_start.dot(up),
                ),
                Vec3::new(rel_end.dot(forward), rel_end.dot(left), rel_end.dot(up)),
            )
        } else {
            (rel_start, rel_end)
        };

        let sphere_mode = if capsule {
            let mut sphere = TraceSphere::from_symmetric_size(sym_maxs);
            let t = sphere.half_height - sphere.radius;
            sphere.offset = if rotated {
                Vec3::new(forward.z * t, -left.z * t, up.z * t)
            } else {
                Vec3::new(0.0, 0.0, t)
            };
            SphereMode::Explicit(sphere)
        } else {
            SphereMode::Box
        };

        let mut trace = self.trace_internal(
            start_l,
            end_l,
            sym_mins,
            sym_maxs,
            model_idx,
            content_mask,
            sphere_mode,
        );

        if trace.fraction == 1.0 {
            trace.end_pos = end;
        } else {
            trace.end_pos = start + (end - start) * trace.fraction;
            if trace.plane_normal.length_squared() > 0.0 {
                if rotated {
                    let n = trace.plane_normal;
                    trace.plane_normal =
                        (forward * n.x + left * n.y + up * n.z).normalize_or_zero();
                }
                trace.plane_dist += trace.plane_normal.dot(origin);
            }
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
                if brush.contains_point(point) {
                    contents |= brush.contents;
                }
            }
            return contents;
        }

        let mut contents = 0_u32;
        if let Some(cell_idx) = self.grid.point_cell(point.x, point.y) {
            for &raw_b in &self.grid.brush_cells[cell_idx] {
                if let Some(brush) = self.brushes.get(raw_b as usize)
                    && brush.contains_point(point)
                {
                    contents |= brush.contents;
                }
            }
            for &raw_t in &self.grid.tile_cells[cell_idx] {
                if let Some(tile) = self.heightfields.get(raw_t as usize) {
                    contents |= tile.point_contents(point);
                }
            }
            for &raw_p in &self.grid.prefab_cells[cell_idx] {
                if let Some(prefab) = self.bsp_prefabs.get(raw_p as usize) {
                    contents |= prefab.point_contents(point);
                }
            }
        }
        for &raw_p in &self.grid.unbounded_prefabs {
            if let Some(prefab) = self.bsp_prefabs.get(raw_p as usize) {
                contents |= prefab.point_contents(point);
            }
        }
        contents
    }

    pub(super) fn transformed_point_contents_internal(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> u32 {
        if model_idx > 0 {
            let Some(model) = self.models.get(model_idx) else {
                return 0;
            };
            if model.brushes.is_empty() {
                return 0;
            }
            if model.bounds_valid {
                let (wmin, wmax) = model.conservative_world_bounds(origin, angles_deg);
                if !(wmin.x - 1.0..=wmax.x + 1.0).contains(&point.x)
                    || !(wmin.y - 1.0..=wmax.y + 1.0).contains(&point.y)
                    || !(wmin.z - 1.0..=wmax.z + 1.0).contains(&point.z)
                {
                    return 0;
                }
            }
        }
        self.transformed_point_contents_unchecked_bounds(point, model_idx, origin, angles_deg)
    }
}
