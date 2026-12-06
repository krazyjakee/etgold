//! [`CompositeWorld`]: static [`ClipMap`] paired with spatially-indexed dynamic entity colliders.

mod spatial;

use glam::Vec3;

use self::spatial::{
    COMPOSITE_SPATIAL_CACHE, CompositeSweepBounds, point_contents_prepared_collider,
    test_prepared_collider,
};
use super::{DynamicEntityCollider, PmoveWorld};
use crate::clipmap::{ClipMap, TraceResult};
use crate::collision_world::{CollisionWorld, LinkedEntity, dda_traverse_2d};
use crate::contents::ENTITYNUM_NONE;

/// World adapter combining a static [`ClipMap`] with a slice of dynamic entity colliders.
///
/// Its [`PmoveWorld::trace`] is ET's `CG_TraceCapsule` / `trap_TraceCapsule`: a world capsule
/// trace followed by `CG_ClipMoveToEntities(capsule = qtrue)` — capsule vs. temp box
/// ([`ClipMap::trace_temp_box_capsule`]) and capsule vs. inline model
/// (`CM_TransformedCapsuleTrace`). An empty `entities` slice gives
/// `CG_TraceCapsule_World` (spectators).
pub struct CompositeWorld<'a> {
    pub clipmap: &'a ClipMap,
    pub entities: &'a [DynamicEntityCollider],
}

impl CompositeWorld<'_> {
    /// `CG_Trace`: an axial box sweep against the world and the dynamic colliders
    /// (`CG_ClipMoveToEntities(capsule = qfalse)`), as the camera traces use (third-person
    /// camera, view shake).
    #[must_use]
    pub fn box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.sweep(start, end, mins, maxs, content_mask, false)
    }

    fn sweep(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        self.sweep_filtered(
            start,
            end,
            mins,
            maxs,
            ENTITYNUM_NONE,
            content_mask,
            capsule,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn sweep_filtered(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        pass_entity_num: i32,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        let mut best = if capsule {
            self.clipmap
                .capsule_trace(start, end, mins, maxs, 0, content_mask)
        } else {
            self.clipmap
                .box_trace(start, end, mins, maxs, 0, content_mask)
        };
        if best.all_solid || self.entities.is_empty() || content_mask == 0 {
            return best;
        }

        let mut bounds = CompositeSweepBounds::new(start, end, mins, maxs, best.fraction);
        let finite_sweep = bounds.start_c.is_finite() && bounds.delta_c.is_finite();

        COMPOSITE_SPATIAL_CACHE.with_borrow_mut(|cache| {
            cache.sync(self.clipmap, self.entities);
            if cache.prepared.is_empty() {
                return;
            }

            if cache.has_grid && finite_sweep {
                let cols = cache.cols;
                let rows = cache.rows;
                let origin_x = cache.origin_x;
                let origin_y = cache.origin_y;
                let inv_cell_size = cache.inv_cell_size;
                let end_c = bounds.start_c + bounds.delta_c;
                let prepared = &cache.prepared;
                let cell_offsets = &cache.cell_offsets;
                let cell_entries = &cache.cell_entries;
                let unbounded = &cache.unbounded;
                let marks = &mut cache.marks;
                let stamp = marks.begin(prepared.len());

                dda_traverse_2d(
                    origin_x,
                    origin_y,
                    inv_cell_size,
                    inv_cell_size,
                    cols,
                    rows,
                    bounds.start_c.x,
                    bounds.start_c.y,
                    end_c.x,
                    end_c.y,
                    bounds.model_pad_ext.x,
                    bounds.model_pad_ext.y,
                    best.fraction,
                    |c, r| {
                        let cell = r * cols + c;
                        let lo = cell_offsets[cell] as usize;
                        let hi = cell_offsets[cell + 1] as usize;
                        for &raw_idx in &cell_entries[lo..hi] {
                            let idx = raw_idx as usize;
                            if !marks.mark(idx, stamp) {
                                continue;
                            }
                            if test_prepared_collider(
                                self.clipmap,
                                &prepared[idx],
                                start,
                                end,
                                mins,
                                maxs,
                                pass_entity_num,
                                content_mask,
                                capsule,
                                &mut bounds,
                                &mut best,
                            ) {
                                return -1.0;
                            }
                        }
                        best.fraction
                    },
                );

                if !best.all_solid {
                    for &raw_idx in unbounded {
                        if test_prepared_collider(
                            self.clipmap,
                            &prepared[raw_idx as usize],
                            start,
                            end,
                            mins,
                            maxs,
                            pass_entity_num,
                            content_mask,
                            capsule,
                            &mut bounds,
                            &mut best,
                        ) {
                            break;
                        }
                    }
                }
            } else {
                for item in &cache.prepared {
                    if test_prepared_collider(
                        self.clipmap,
                        item,
                        start,
                        end,
                        mins,
                        maxs,
                        pass_entity_num,
                        content_mask,
                        capsule,
                        &mut bounds,
                        &mut best,
                    ) {
                        break;
                    }
                }
            }
        });

        best
    }

    fn point_contents_filtered(&self, point: Vec3, pass_entity_num: i32) -> u32 {
        let mut contents = self.clipmap.point_contents(point, 0);
        if self.entities.is_empty() || !point.is_finite() {
            return contents;
        }
        let point_min = point - Vec3::splat(2.0);
        let point_max = point + Vec3::splat(2.0);

        COMPOSITE_SPATIAL_CACHE.with_borrow_mut(|cache| {
            cache.sync(self.clipmap, self.entities);
            if cache.prepared.is_empty() {
                return;
            }

            if cache.has_grid {
                let cols = cache.cols;
                let range = cache.cell_range(point_min.x, point_min.y, point_max.x, point_max.y);
                let prepared = &cache.prepared;
                let cell_offsets = &cache.cell_offsets;
                let cell_entries = &cache.cell_entries;
                let unbounded = &cache.unbounded;

                if let Some((c0, c1, r0, r1)) = range {
                    if c0 == c1 && r0 == r1 {
                        let cell = r0 * cols + c0;
                        let lo = cell_offsets[cell] as usize;
                        let hi = cell_offsets[cell + 1] as usize;
                        for &raw_idx in &cell_entries[lo..hi] {
                            contents |= point_contents_prepared_collider(
                                self.clipmap,
                                &prepared[raw_idx as usize],
                                point,
                                point_min,
                                point_max,
                                pass_entity_num,
                            );
                        }
                    } else {
                        let marks = &mut cache.marks;
                        let stamp = marks.begin(prepared.len());
                        for r in r0..=r1 {
                            let row_base = r * cols;
                            for c in c0..=c1 {
                                let cell = row_base + c;
                                let lo = cell_offsets[cell] as usize;
                                let hi = cell_offsets[cell + 1] as usize;
                                for &raw_idx in &cell_entries[lo..hi] {
                                    let idx = raw_idx as usize;
                                    if !marks.mark(idx, stamp) {
                                        continue;
                                    }
                                    contents |= point_contents_prepared_collider(
                                        self.clipmap,
                                        &prepared[idx],
                                        point,
                                        point_min,
                                        point_max,
                                        pass_entity_num,
                                    );
                                }
                            }
                        }
                    }
                }

                for &raw_idx in unbounded {
                    contents |= point_contents_prepared_collider(
                        self.clipmap,
                        &prepared[raw_idx as usize],
                        point,
                        point_min,
                        point_max,
                        pass_entity_num,
                    );
                }
            } else {
                for item in &cache.prepared {
                    contents |= point_contents_prepared_collider(
                        self.clipmap,
                        item,
                        point,
                        point_min,
                        point_max,
                        pass_entity_num,
                    );
                }
            }
        });

        contents
    }
}

impl PmoveWorld for CompositeWorld<'_> {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.sweep(start, end, mins, maxs, content_mask, true)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        self.point_contents_filtered(point, ENTITYNUM_NONE)
    }
}

impl CollisionWorld for CompositeWorld<'_> {
    fn box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
    ) -> TraceResult {
        self.clipmap
            .box_trace(start, end, mins, maxs, model_idx, content_mask)
    }

    fn capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
    ) -> TraceResult {
        self.clipmap
            .capsule_trace(start, end, mins, maxs, model_idx, content_mask)
    }

    fn transformed_box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> TraceResult {
        self.clipmap.transformed_box_trace(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            angles_deg,
        )
    }

    fn transformed_capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> TraceResult {
        self.clipmap.transformed_capsule_trace(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            angles_deg,
        )
    }

    fn point_contents(&self, point: Vec3, model_idx: usize) -> u32 {
        self.clipmap.point_contents(point, model_idx)
    }

    fn transformed_point_contents(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> u32 {
        self.clipmap
            .transformed_point_contents(point, model_idx, origin, angles_deg)
    }

    fn num_inline_models(&self) -> usize {
        self.clipmap.num_models()
    }

    fn inline_model_bounds(&self, model_idx: usize) -> Option<(Vec3, Vec3)> {
        self.clipmap.model_bounds(model_idx)
    }

    fn entity_string(&self) -> &str {
        self.clipmap
            .egw_world()
            .map_or("", CollisionWorld::entity_string)
    }

    fn point_leafnum(&self, point: Vec3) -> usize {
        self.clipmap
            .egw_world()
            .map_or(0, |w| w.point_leafnum(point))
    }

    fn box_leafnums(&self, mins: Vec3, maxs: Vec3, max_leaves: usize) -> Vec<usize> {
        self.clipmap
            .egw_world()
            .map_or_else(Vec::new, |w| w.box_leafnums(mins, maxs, max_leaves))
    }

    fn leaf_cluster(&self, leaf_num: usize) -> i32 {
        self.clipmap
            .egw_world()
            .map_or(-1, |w| w.leaf_cluster(leaf_num))
    }

    fn leaf_area(&self, leaf_num: usize) -> i32 {
        self.clipmap
            .egw_world()
            .map_or(-1, |w| w.leaf_area(leaf_num))
    }

    fn num_clusters(&self) -> usize {
        self.clipmap
            .egw_world()
            .map_or(0, CollisionWorld::num_clusters)
    }

    fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool {
        self.clipmap.egw_world().is_none_or(|w| w.in_pvs(p1, p2))
    }

    fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool {
        self.clipmap
            .egw_world()
            .is_none_or(|w| w.in_pvs_ignore_portals(p1, p2))
    }

    fn cluster_pvs(&self, cluster: i32) -> Option<&[u8]> {
        self.clipmap
            .egw_world()
            .and_then(|w| w.cluster_pvs(cluster))
    }

    fn adjust_area_portal_state(&mut self, _area1: i32, _area2: i32, _open: bool) {}

    fn areas_connected(&self, area1: i32, area2: i32) -> bool {
        self.clipmap
            .egw_world()
            .is_none_or(|w| w.areas_connected(area1, area2))
    }

    fn write_area_bits(&self, area: i32, out: &mut [u8]) -> usize {
        if let Some(w) = self.clipmap.egw_world() {
            w.write_area_bits(area, out)
        } else {
            out.fill(0);
            out.len().min(crate::collision_world::MAX_MAP_AREA_BYTES)
        }
    }

    fn link_entity(&mut self, _entity: LinkedEntity) {}

    fn unlink_entity(&mut self, _entity_num: i32) {}

    fn entities_in_box(&self, _mins: Vec3, _maxs: Vec3, _max_count: usize) -> Vec<i32> {
        Vec::new()
    }

    fn trace_world_and_entities(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        pass_entity_num: i32,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        self.sweep_filtered(
            start,
            end,
            mins,
            maxs,
            pass_entity_num,
            content_mask,
            capsule,
        )
    }

    fn point_contents_world_and_entities(&self, point: Vec3, pass_entity_num: i32) -> u32 {
        self.point_contents_filtered(point, pass_entity_num)
    }
}
