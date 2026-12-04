//! [`CompositeWorld`]: static [`ClipMap`] paired with spatially-indexed dynamic entity colliders.

use std::cell::RefCell;

use glam::Vec3;

use super::{DynamicEntityCollider, PmoveWorld};
use crate::clipmap::{ClipMap, ModelWorldBounds, TraceResult};
use crate::collision_world::{CollisionWorld, LinkedEntity, dda_traverse_2d};
use crate::contents::ENTITYNUM_NONE;
use crate::vehicle::OrientedBox;

/// Minimum prepared collider count before building a 2D XY spatial grid in [`CompositeWorld`].
const COMPOSITE_GRID_THRESHOLD: usize = 32;

/// Maximum cells per axis for the [`CompositeWorld`] 2D spatial grid (`32 × 32 = 1024` max).
const COMPOSITE_GRID_MAX_DIM: usize = 32;

/// Minimum cell width (Quake units) for the [`CompositeWorld`] 2D spatial grid.
const COMPOSITE_GRID_MIN_CELL_SIZE: f32 = 256.0;

/// Colliders spanning more than this many cells are placed in the unbounded fallback list
/// instead of replicating across many buckets.
const COMPOSITE_GRID_MAX_CELL_SPAN: usize = 64;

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

/// Conservative world-space sweep AABB for [`CompositeWorld::sweep`], tightened whenever
/// `best.fraction` decreases.
struct CompositeSweepBounds {
    start_c: Vec3,
    delta_c: Vec3,
    pad_ext: Vec3,
    model_pad_ext: Vec3,
    trace_mins: Vec3,
    trace_maxs: Vec3,
    model_trace_mins: Vec3,
    model_trace_maxs: Vec3,
}

impl CompositeSweepBounds {
    #[inline]
    fn new(start: Vec3, end: Vec3, mins: Vec3, maxs: Vec3, initial_frac: f32) -> Self {
        let offset = (mins + maxs) * 0.5;
        let sym_maxs = maxs - offset;
        let sym_mins = mins - offset;
        let radius = sym_maxs.x.min(sym_maxs.z);
        let half_ext = sym_mins
            .abs()
            .max(sym_maxs.abs())
            .max(Vec3::new(radius, radius, sym_maxs.z));
        let start_c = start + offset;
        let end_c = end + offset;
        let delta_c = end_c - start_c;
        let pad_ext = half_ext + Vec3::splat(2.0);
        let model_pad_ext = pad_ext + Vec3::splat(2.0);
        let cur_end_c = if initial_frac < 1.0 {
            start_c + delta_c * initial_frac
        } else {
            end_c
        };
        let seg_min = start_c.min(cur_end_c);
        let seg_max = start_c.max(cur_end_c);
        Self {
            start_c,
            delta_c,
            pad_ext,
            model_pad_ext,
            trace_mins: seg_min - pad_ext,
            trace_maxs: seg_max + pad_ext,
            model_trace_mins: seg_min - model_pad_ext,
            model_trace_maxs: seg_max + model_pad_ext,
        }
    }

    #[inline]
    fn tighten(&mut self, frac: f32) {
        let cur_end_c = self.start_c + self.delta_c * frac;
        let seg_min = self.start_c.min(cur_end_c);
        let seg_max = self.start_c.max(cur_end_c);
        self.trace_mins = seg_min - self.pad_ext;
        self.trace_maxs = seg_max + self.pad_ext;
        self.model_trace_mins = seg_min - self.model_pad_ext;
        self.model_trace_maxs = seg_max + self.model_pad_ext;
    }
}

/// Precomputed collider variant with cached [`OrientedBox`] axes and world-space bounds.
#[derive(Clone, Copy)]
enum PreparedColliderKind {
    TempBox {
        entity_num: i32,
        origin: Vec3,
        mins: Vec3,
        maxs: Vec3,
        contents: u32,
    },
    InlineModel {
        entity_num: i32,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    },
    OrientedBox {
        entity_num: i32,
        obb: OrientedBox,
        contents: u32,
    },
}

/// Precomputed [`DynamicEntityCollider`] entry stored in [`CompositeSpatialCache`].
#[derive(Clone, Copy)]
struct PreparedCollider {
    wmin: Vec3,
    wmax: Vec3,
    has_bounds: bool,
    kind: PreparedColliderKind,
}

/// Generation-stamped dedup table for multi-cell [`CompositeSpatialCache`] grid queries.
struct CompositeQueryMarks {
    marks: Vec<u32>,
    stamp: u32,
}

impl CompositeQueryMarks {
    const fn new() -> Self {
        Self {
            marks: Vec::new(),
            stamp: 0,
        }
    }

    #[inline]
    fn begin(&mut self, len: usize) -> u32 {
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.marks.fill(0);
            self.stamp = 1;
        }
        if self.marks.len() < len {
            self.marks.resize(len, 0);
        }
        self.stamp
    }

    #[inline]
    fn mark(&mut self, idx: usize, stamp: u32) -> bool {
        let slot = &mut self.marks[idx];
        if *slot == stamp {
            return false;
        }
        *slot = stamp;
        true
    }
}

/// Thread-local cache holding precomputed world AABBs, [`OrientedBox`] bases, and an optional
/// flat CSR 2D spatial grid for the active [`CompositeWorld`] collider slice.
struct CompositeSpatialCache {
    clipmap_id: u64,
    snapshot: Vec<DynamicEntityCollider>,
    prepared: Vec<PreparedCollider>,
    has_grid: bool,
    origin_x: f32,
    origin_y: f32,
    max_x: f32,
    max_y: f32,
    inv_cell_size: f32,
    cols: usize,
    rows: usize,
    cell_offsets: Vec<u32>,
    cell_cursor: Vec<u32>,
    cell_entries: Vec<u32>,
    unbounded: Vec<u32>,
    marks: CompositeQueryMarks,
}

impl CompositeSpatialCache {
    const fn new() -> Self {
        Self {
            clipmap_id: 0,
            snapshot: Vec::new(),
            prepared: Vec::new(),
            has_grid: false,
            origin_x: 0.0,
            origin_y: 0.0,
            max_x: 0.0,
            max_y: 0.0,
            inv_cell_size: 0.0,
            cols: 0,
            rows: 0,
            cell_offsets: Vec::new(),
            cell_cursor: Vec::new(),
            cell_entries: Vec::new(),
            unbounded: Vec::new(),
            marks: CompositeQueryMarks::new(),
        }
    }

    fn sync(&mut self, clipmap: &ClipMap, entities: &[DynamicEntityCollider]) {
        let clipmap_id = clipmap.cache_id();
        if self.clipmap_id == clipmap_id && colliders_slice_eq(&self.snapshot, entities) {
            return;
        }

        self.clipmap_id = clipmap_id;
        self.snapshot.clear();
        self.snapshot.extend_from_slice(entities);
        self.prepared.clear();
        self.unbounded.clear();
        self.has_grid = false;

        for entity in entities {
            match *entity {
                DynamicEntityCollider::TempBox {
                    entity_num,
                    origin,
                    mins,
                    maxs,
                    contents,
                } => {
                    if contents == 0 {
                        continue;
                    }
                    let wmin = origin + mins;
                    let wmax = origin + maxs;
                    self.prepared.push(PreparedCollider {
                        wmin,
                        wmax,
                        has_bounds: wmin.is_finite() && wmax.is_finite(),
                        kind: PreparedColliderKind::TempBox {
                            entity_num,
                            origin,
                            mins,
                            maxs,
                            contents,
                        },
                    });
                }
                DynamicEntityCollider::InlineModel {
                    entity_num,
                    model_idx,
                    origin,
                    angles_deg,
                } => match clipmap.model_conservative_world_bounds(model_idx, origin, angles_deg) {
                    ModelWorldBounds::Bounds(wmin, wmax) => {
                        self.prepared.push(PreparedCollider {
                            wmin,
                            wmax,
                            has_bounds: wmin.is_finite() && wmax.is_finite(),
                            kind: PreparedColliderKind::InlineModel {
                                entity_num,
                                model_idx,
                                origin,
                                angles_deg,
                            },
                        });
                    }
                    ModelWorldBounds::Missing => continue,
                    ModelWorldBounds::Unbounded => {
                        self.prepared.push(PreparedCollider {
                            wmin: Vec3::ZERO,
                            wmax: Vec3::ZERO,
                            has_bounds: false,
                            kind: PreparedColliderKind::InlineModel {
                                entity_num,
                                model_idx,
                                origin,
                                angles_deg,
                            },
                        });
                    }
                },
                DynamicEntityCollider::OrientedBox {
                    entity_num,
                    origin,
                    angles_deg,
                    mins,
                    maxs,
                    contents,
                } => {
                    if contents == 0 {
                        continue;
                    }
                    let Some(obb) = OrientedBox::new(origin, angles_deg, mins, maxs) else {
                        continue;
                    };
                    let (wmin, wmax) = obb.world_bounds();
                    self.prepared.push(PreparedCollider {
                        wmin,
                        wmax,
                        has_bounds: wmin.is_finite() && wmax.is_finite(),
                        kind: PreparedColliderKind::OrientedBox {
                            entity_num,
                            obb,
                            contents,
                        },
                    });
                }
            }
        }

        if self.prepared.len() > COMPOSITE_GRID_THRESHOLD {
            self.build_grid();
        }
    }

    fn build_grid(&mut self) {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for item in &self.prepared {
            if item.has_bounds && item.wmin.x <= item.wmax.x && item.wmin.y <= item.wmax.y {
                min_x = min_x.min(item.wmin.x);
                min_y = min_y.min(item.wmin.y);
                max_x = max_x.max(item.wmax.x);
                max_y = max_y.max(item.wmax.y);
            }
        }
        if !(min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite()) {
            return;
        }

        let span_x = (max_x - min_x).max(COMPOSITE_GRID_MIN_CELL_SIZE);
        let span_y = (max_y - min_y).max(COMPOSITE_GRID_MIN_CELL_SIZE);
        let cell_size =
            (span_x.max(span_y) / COMPOSITE_GRID_MAX_DIM as f32).max(COMPOSITE_GRID_MIN_CELL_SIZE);
        if !cell_size.is_finite() || cell_size <= 0.0 {
            return;
        }
        let inv_cell_size = 1.0 / cell_size;
        let cols = ((span_x * inv_cell_size).ceil() as usize).clamp(1, COMPOSITE_GRID_MAX_DIM);
        let rows = ((span_y * inv_cell_size).ceil() as usize).clamp(1, COMPOSITE_GRID_MAX_DIM);
        let cell_count = cols * rows;

        self.origin_x = min_x;
        self.origin_y = min_y;
        self.max_x = min_x + cols as f32 * cell_size;
        self.max_y = min_y + rows as f32 * cell_size;
        self.inv_cell_size = inv_cell_size;
        self.cols = cols;
        self.rows = rows;

        self.cell_offsets.clear();
        self.cell_offsets.resize(cell_count + 1, 0);
        self.unbounded.clear();

        // Pass 1: count entries per cell; route unbounded or oversized colliders to `unbounded`.
        for (idx, item) in self.prepared.iter().enumerate() {
            let Ok(idx_u32) = u32::try_from(idx) else {
                break;
            };
            if !item.has_bounds || item.wmin.x > item.wmax.x || item.wmin.y > item.wmax.y {
                self.unbounded.push(idx_u32);
                continue;
            }
            let Some((c0, c1, r0, r1)) =
                self.cell_range(item.wmin.x, item.wmin.y, item.wmax.x, item.wmax.y)
            else {
                self.unbounded.push(idx_u32);
                continue;
            };
            let span_cells = (c1 - c0 + 1) * (r1 - r0 + 1);
            if span_cells > COMPOSITE_GRID_MAX_CELL_SPAN {
                self.unbounded.push(idx_u32);
                continue;
            }
            for r in r0..=r1 {
                let row_base = r * cols;
                for c in c0..=c1 {
                    self.cell_offsets[row_base + c + 1] += 1;
                }
            }
        }

        let mut running = 0_u32;
        for slot in &mut self.cell_offsets {
            running += *slot;
            *slot = running;
        }
        self.cell_entries.resize(running as usize, 0);
        self.cell_cursor.clear();
        self.cell_cursor
            .extend_from_slice(&self.cell_offsets[..cell_count]);

        // Pass 2: scatter collider indices into CSR buckets in ascending order.
        for (idx, item) in self.prepared.iter().enumerate() {
            let Ok(idx_u32) = u32::try_from(idx) else {
                break;
            };
            if !item.has_bounds || item.wmin.x > item.wmax.x || item.wmin.y > item.wmax.y {
                continue;
            }
            let Some((c0, c1, r0, r1)) =
                self.cell_range(item.wmin.x, item.wmin.y, item.wmax.x, item.wmax.y)
            else {
                continue;
            };
            let span_cells = (c1 - c0 + 1) * (r1 - r0 + 1);
            if span_cells > COMPOSITE_GRID_MAX_CELL_SPAN {
                continue;
            }
            for r in r0..=r1 {
                let row_base = r * cols;
                for c in c0..=c1 {
                    let cell = row_base + c;
                    let pos = self.cell_cursor[cell] as usize;
                    self.cell_entries[pos] = idx_u32;
                    self.cell_cursor[cell] = (pos + 1) as u32;
                }
            }
        }

        self.has_grid = true;
    }

    #[inline]
    fn cell_range(
        &self,
        min_x: f32,
        min_y: f32,
        max_x: f32,
        max_y: f32,
    ) -> Option<(usize, usize, usize, usize)> {
        if self.cols == 0
            || self.rows == 0
            || !min_x.is_finite()
            || !min_y.is_finite()
            || !max_x.is_finite()
            || !max_y.is_finite()
            || max_x < self.origin_x
            || min_x > self.max_x
            || max_y < self.origin_y
            || min_y > self.max_y
        {
            return None;
        }
        let max_c = (self.cols - 1) as f32;
        let max_r = (self.rows - 1) as f32;
        let c0 = ((min_x - self.origin_x) * self.inv_cell_size)
            .floor()
            .clamp(0.0, max_c) as usize;
        let c1 = ((max_x - self.origin_x) * self.inv_cell_size)
            .floor()
            .clamp(0.0, max_c) as usize;
        let r0 = ((min_y - self.origin_y) * self.inv_cell_size)
            .floor()
            .clamp(0.0, max_r) as usize;
        let r1 = ((max_y - self.origin_y) * self.inv_cell_size)
            .floor()
            .clamp(0.0, max_r) as usize;
        Some((c0, c1, r0, r1))
    }
}

thread_local! {
    static COMPOSITE_SPATIAL_CACHE: RefCell<CompositeSpatialCache> =
        const { RefCell::new(CompositeSpatialCache::new()) };
}

/// Test a single precomputed dynamic collider against the current sweep, tightening `bounds`
/// whenever `best.fraction` decreases. Returns `true` if `all_solid` aborts the sweep.
#[allow(clippy::too_many_arguments)]
#[inline]
fn test_prepared_collider(
    clipmap: &ClipMap,
    item: &PreparedCollider,
    start: Vec3,
    end: Vec3,
    mins: Vec3,
    maxs: Vec3,
    pass_entity_num: i32,
    content_mask: u32,
    capsule: bool,
    bounds: &mut CompositeSweepBounds,
    best: &mut TraceResult,
) -> bool {
    let item_entity_num = match item.kind {
        PreparedColliderKind::TempBox { entity_num, .. }
        | PreparedColliderKind::InlineModel { entity_num, .. }
        | PreparedColliderKind::OrientedBox { entity_num, .. } => entity_num,
    };
    if pass_entity_num != ENTITYNUM_NONE && item_entity_num == pass_entity_num {
        return false;
    }
    let mut candidate = match item.kind {
        PreparedColliderKind::TempBox {
            entity_num,
            origin,
            mins: box_mins,
            maxs: box_maxs,
            contents,
        } => {
            if (contents & content_mask) == 0 {
                return false;
            }
            if item.has_bounds
                && (bounds.trace_maxs.x < item.wmin.x
                    || bounds.trace_mins.x > item.wmax.x
                    || bounds.trace_maxs.y < item.wmin.y
                    || bounds.trace_mins.y > item.wmax.y
                    || bounds.trace_maxs.z < item.wmin.z
                    || bounds.trace_mins.z > item.wmax.z)
            {
                return false;
            }
            let sweep_box = if capsule {
                ClipMap::trace_temp_box_capsule
            } else {
                ClipMap::trace_temp_box
            };
            let mut tr = sweep_box(start, end, mins, maxs, origin, box_mins, box_maxs, contents);
            if tr.fraction < 1.0 || tr.start_solid || tr.all_solid {
                tr.entity_num = entity_num;
            }
            tr
        }
        PreparedColliderKind::InlineModel {
            entity_num,
            model_idx,
            origin,
            angles_deg,
        } => {
            if item.has_bounds
                && (bounds.model_trace_maxs.x < item.wmin.x
                    || bounds.model_trace_mins.x > item.wmax.x
                    || bounds.model_trace_maxs.y < item.wmin.y
                    || bounds.model_trace_mins.y > item.wmax.y
                    || bounds.model_trace_maxs.z < item.wmin.z
                    || bounds.model_trace_mins.z > item.wmax.z)
            {
                return false;
            }
            let mut tr = clipmap.transformed_trace_unchecked_bounds(
                start,
                end,
                mins,
                maxs,
                model_idx,
                content_mask,
                origin,
                angles_deg,
                capsule,
            );
            if tr.fraction < 1.0 || tr.start_solid || tr.all_solid {
                tr.entity_num = entity_num;
            }
            tr
        }
        PreparedColliderKind::OrientedBox {
            entity_num,
            obb,
            contents,
        } => {
            if (contents & content_mask) == 0 {
                return false;
            }
            if item.has_bounds
                && (bounds.trace_maxs.x < item.wmin.x
                    || bounds.trace_mins.x > item.wmax.x
                    || bounds.trace_maxs.y < item.wmin.y
                    || bounds.trace_mins.y > item.wmax.y
                    || bounds.trace_maxs.z < item.wmin.z
                    || bounds.trace_mins.z > item.wmax.z)
            {
                return false;
            }
            let mut tr = obb.trace(start, end, mins, maxs, contents, capsule);
            if tr.fraction < 1.0 || tr.start_solid || tr.all_solid {
                tr.entity_num = entity_num;
            }
            tr
        }
    };

    if candidate.all_solid {
        candidate.start_solid = true;
        *best = candidate;
        return true;
    }
    if candidate.start_solid {
        best.start_solid = true;
    }
    if candidate.fraction < best.fraction {
        let old_start_solid = best.start_solid;
        *best = candidate;
        best.start_solid |= old_start_solid;
        bounds.tighten(best.fraction);
    }
    false
}

#[inline]
fn point_contents_prepared_collider(
    clipmap: &ClipMap,
    item: &PreparedCollider,
    point: Vec3,
    point_min: Vec3,
    point_max: Vec3,
    pass_entity_num: i32,
) -> u32 {
    let item_entity_num = match item.kind {
        PreparedColliderKind::TempBox { entity_num, .. }
        | PreparedColliderKind::InlineModel { entity_num, .. }
        | PreparedColliderKind::OrientedBox { entity_num, .. } => entity_num,
    };
    if pass_entity_num != ENTITYNUM_NONE && item_entity_num == pass_entity_num {
        return 0;
    }
    match item.kind {
        PreparedColliderKind::TempBox { contents, .. } => {
            if point.x >= item.wmin.x
                && point.x <= item.wmax.x
                && point.y >= item.wmin.y
                && point.y <= item.wmax.y
                && point.z >= item.wmin.z
                && point.z <= item.wmax.z
            {
                contents
            } else {
                0
            }
        }
        PreparedColliderKind::InlineModel {
            model_idx,
            origin,
            angles_deg,
            ..
        } => {
            if item.has_bounds
                && (point_max.x < item.wmin.x
                    || point_min.x > item.wmax.x
                    || point_max.y < item.wmin.y
                    || point_min.y > item.wmax.y
                    || point_max.z < item.wmin.z
                    || point_min.z > item.wmax.z)
            {
                return 0;
            }
            clipmap
                .transformed_point_contents_unchecked_bounds(point, model_idx, origin, angles_deg)
        }
        PreparedColliderKind::OrientedBox { obb, contents, .. } => {
            if item.has_bounds
                && (point_max.x < item.wmin.x
                    || point_min.x > item.wmax.x
                    || point_max.y < item.wmin.y
                    || point_min.y > item.wmax.y
                    || point_max.z < item.wmin.z
                    || point_min.z > item.wmax.z)
            {
                return 0;
            }
            if obb.contains_point(point) {
                contents
            } else {
                0
            }
        }
    }
}

#[inline]
fn vec3_bits_eq(a: Vec3, b: Vec3) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.z.to_bits() == b.z.to_bits()
}

#[inline]
fn collider_bits_eq(a: &DynamicEntityCollider, b: &DynamicEntityCollider) -> bool {
    match (*a, *b) {
        (
            DynamicEntityCollider::TempBox {
                entity_num: ea,
                origin: oa,
                mins: mina,
                maxs: maxa,
                contents: ca,
            },
            DynamicEntityCollider::TempBox {
                entity_num: eb,
                origin: ob,
                mins: minb,
                maxs: maxb,
                contents: cb,
            },
        ) => {
            ea == eb
                && ca == cb
                && vec3_bits_eq(oa, ob)
                && vec3_bits_eq(mina, minb)
                && vec3_bits_eq(maxa, maxb)
        }
        (
            DynamicEntityCollider::InlineModel {
                entity_num: ea,
                model_idx: ma,
                origin: oa,
                angles_deg: aa,
            },
            DynamicEntityCollider::InlineModel {
                entity_num: eb,
                model_idx: mb,
                origin: ob,
                angles_deg: ab,
            },
        ) => ea == eb && ma == mb && vec3_bits_eq(oa, ob) && vec3_bits_eq(aa, ab),
        (
            DynamicEntityCollider::OrientedBox {
                entity_num: ea,
                origin: oa,
                angles_deg: aa,
                mins: mina,
                maxs: maxa,
                contents: ca,
            },
            DynamicEntityCollider::OrientedBox {
                entity_num: eb,
                origin: ob,
                angles_deg: ab,
                mins: minb,
                maxs: maxb,
                contents: cb,
            },
        ) => {
            ea == eb
                && ca == cb
                && vec3_bits_eq(oa, ob)
                && vec3_bits_eq(aa, ab)
                && vec3_bits_eq(mina, minb)
                && vec3_bits_eq(maxa, maxb)
        }
        _ => false,
    }
}

#[inline]
fn colliders_slice_eq(a: &[DynamicEntityCollider], b: &[DynamicEntityCollider]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| collider_bits_eq(x, y))
}
