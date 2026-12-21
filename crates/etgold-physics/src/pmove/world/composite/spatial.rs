//! Precomputed collider bounds, CSR 2D spatial grid index ([`CompositeColliderIndex`]), and
//! prepared collider query helpers for [`super::CompositeWorld`] and
//! [`super::IndexedCompositeWorld`].

use std::cell::RefCell;

use glam::Vec3;

use super::super::DynamicEntityCollider;
use crate::clipmap::{ClipMap, ModelWorldBounds, TraceResult, rotation_basis_for_angles};
use crate::collision_world::dda_traverse_2d;
use crate::contents::ENTITYNUM_NONE;
use crate::spatial_util::{QueryMarks, grid_cell_range, sweep_center_and_extents};
use crate::vehicle::OrientedBox;

/// Minimum prepared collider count before building a 2D XY spatial grid in
/// [`CompositeColliderIndex`].
const COMPOSITE_GRID_THRESHOLD: usize = 32;

/// Maximum cells per axis for the [`CompositeColliderIndex`] 2D spatial grid (`32 × 32 = 1024` max).
const COMPOSITE_GRID_MAX_DIM: usize = 32;

/// Minimum cell width (Quake units) for the [`CompositeColliderIndex`] 2D spatial grid.
const COMPOSITE_GRID_MIN_CELL_SIZE: f32 = 256.0;

/// Colliders spanning more than this many cells are placed in the unbounded fallback list
/// instead of replicating across many buckets.
const COMPOSITE_GRID_MAX_CELL_SPAN: usize = 64;

/// Conservative world-space sweep AABB for [`CompositeColliderIndex`], tightened whenever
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
        let (start_c, end_c, half_ext) = sweep_center_and_extents(start, end, mins, maxs);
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

/// Compact hot broadphase entry stored parallel to [`PreparedColliderKind`] in
/// [`CompositeColliderIndex`] so linear scans (`<= 32` colliders) touch ~1 KB instead of ~13 KB.
#[derive(Debug, Clone, Copy)]
struct PreparedColliderBounds {
    wmin: Vec3,
    wmax: Vec3,
    entity_num: i32,
    contents: u32,
    has_bounds: bool,
    is_inline_model: bool,
}

/// Precomputed narrow-phase collider payload stored parallel to [`PreparedColliderBounds`], with
/// large [`OrientedBox`] instances stored out-of-line in [`CompositeColliderIndex::obbs`].
#[derive(Debug, Clone, Copy)]
enum PreparedColliderKind {
    TempBox {
        origin: Vec3,
        mins: Vec3,
        maxs: Vec3,
    },
    InlineModel {
        model_idx: usize,
        origin: Vec3,
        basis: Option<[Vec3; 3]>,
    },
    OrientedBox {
        obb_idx: u32,
    },
}

/// Reusable caller-owned spatial index holding precomputed world AABBs, [`OrientedBox`] bases,
/// and an optional flat CSR 2D spatial grid for dynamic entity colliders.
///
/// Build or update once per frame/rebuild via [`Self::sync`] or [`Self::rebuild`], then pass by
/// shared reference to [`super::CompositeWorld::with_collider_index`] /
/// [`super::IndexedCompositeWorld::new`] to trace without per-trace `O(E)` collider slice
/// comparisons or thread-local cache thrashing.
#[derive(Debug, Clone)]
pub struct CompositeColliderIndex {
    clipmap_id: u64,
    snapshot_valid: bool,
    snapshot: Vec<DynamicEntityCollider>,
    bounds: Vec<PreparedColliderBounds>,
    kinds: Vec<PreparedColliderKind>,
    obbs: Vec<OrientedBox>,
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
}

impl Default for CompositeColliderIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl CompositeColliderIndex {
    /// Create an empty spatial index with no heap allocation.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            clipmap_id: 0,
            snapshot_valid: false,
            snapshot: Vec::new(),
            bounds: Vec::new(),
            kinds: Vec::new(),
            obbs: Vec::new(),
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
        }
    }

    /// Build a new spatial index populated from `clipmap` and `entities`.
    #[must_use]
    pub fn from_colliders(clipmap: &ClipMap, entities: &[DynamicEntityCollider]) -> Self {
        let mut index = Self::new();
        index.sync(clipmap, entities);
        index
    }

    /// Number of active prepared dynamic colliders in this index.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.bounds.len()
    }

    /// `true` when the index contains no active dynamic colliders.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bounds.is_empty()
    }

    /// Remove all indexed colliders while retaining allocated backing buffers for reuse.
    pub fn clear(&mut self) {
        self.snapshot_valid = false;
        self.snapshot.clear();
        self.bounds.clear();
        self.kinds.clear();
        self.obbs.clear();
        self.unbounded.clear();
        self.has_grid = false;
    }

    /// Synchronize the index with `(clipmap, entities)`, skipping the rebuild when the clipmap
    /// identity and collider slice are bitwise identical to the previous [`Self::sync`].
    pub fn sync(&mut self, clipmap: &ClipMap, entities: &[DynamicEntityCollider]) {
        let clipmap_id = clipmap.cache_id();
        if self.snapshot_valid
            && self.clipmap_id == clipmap_id
            && colliders_slice_eq(&self.snapshot, entities)
        {
            return;
        }

        self.clipmap_id = clipmap_id;
        self.snapshot.clear();
        self.snapshot.extend_from_slice(entities);
        self.snapshot_valid = true;
        self.prepare_and_build(clipmap, entities);
    }

    /// Unconditionally rebuild the prepared colliders and spatial grid from `(clipmap, entities)`
    /// without storing or diffing a snapshot copy.
    ///
    /// Prefer this when the caller already tracks dirty state and calls rebuild once per
    /// snapshot/frame.
    pub fn rebuild(&mut self, clipmap: &ClipMap, entities: &[DynamicEntityCollider]) {
        self.clipmap_id = clipmap.cache_id();
        self.snapshot.clear();
        self.snapshot_valid = false;
        self.prepare_and_build(clipmap, entities);
    }

    fn prepare_and_build(&mut self, clipmap: &ClipMap, entities: &[DynamicEntityCollider]) {
        self.bounds.clear();
        self.kinds.clear();
        self.obbs.clear();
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
                    self.bounds.push(PreparedColliderBounds {
                        wmin,
                        wmax,
                        entity_num,
                        contents,
                        has_bounds: wmin.is_finite() && wmax.is_finite(),
                        is_inline_model: false,
                    });
                    self.kinds
                        .push(PreparedColliderKind::TempBox { origin, mins, maxs });
                }
                DynamicEntityCollider::InlineModel {
                    entity_num,
                    model_idx,
                    origin,
                    angles_deg,
                } => match clipmap.model_conservative_world_bounds(model_idx, origin, angles_deg) {
                    ModelWorldBounds::Bounds(wmin, wmax) => {
                        let basis = rotation_basis_for_angles(angles_deg);
                        self.bounds.push(PreparedColliderBounds {
                            wmin,
                            wmax,
                            entity_num,
                            contents: u32::MAX,
                            has_bounds: wmin.is_finite() && wmax.is_finite(),
                            is_inline_model: true,
                        });
                        self.kinds.push(PreparedColliderKind::InlineModel {
                            model_idx,
                            origin,
                            basis,
                        });
                    }
                    ModelWorldBounds::Missing => continue,
                    ModelWorldBounds::Unbounded => {
                        let basis = rotation_basis_for_angles(angles_deg);
                        self.bounds.push(PreparedColliderBounds {
                            wmin: Vec3::ZERO,
                            wmax: Vec3::ZERO,
                            entity_num,
                            contents: u32::MAX,
                            has_bounds: false,
                            is_inline_model: true,
                        });
                        self.kinds.push(PreparedColliderKind::InlineModel {
                            model_idx,
                            origin,
                            basis,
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
                    let Ok(obb_idx) = u32::try_from(self.obbs.len()) else {
                        continue;
                    };
                    let (wmin, wmax) = obb.world_bounds();
                    self.obbs.push(obb);
                    self.bounds.push(PreparedColliderBounds {
                        wmin,
                        wmax,
                        entity_num,
                        contents,
                        has_bounds: wmin.is_finite() && wmax.is_finite(),
                        is_inline_model: false,
                    });
                    self.kinds
                        .push(PreparedColliderKind::OrientedBox { obb_idx });
                }
            }
        }

        if self.bounds.len() > COMPOSITE_GRID_THRESHOLD {
            self.build_grid();
        }
    }

    fn build_grid(&mut self) {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for item in &self.bounds {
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
        for (idx, item) in self.bounds.iter().enumerate() {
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
        for (idx, item) in self.bounds.iter().enumerate() {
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
        grid_cell_range(
            self.origin_x,
            self.origin_y,
            self.max_x,
            self.max_y,
            self.inv_cell_size,
            self.cols,
            self.rows,
            min_x,
            min_y,
            max_x,
            max_y,
        )
    }

    /// Sweep all indexed dynamic colliders against `[start -> end]` and merge into `best`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sweep_prepared(
        &self,
        clipmap: &ClipMap,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        pass_entity_num: i32,
        content_mask: u32,
        capsule: bool,
        best: &mut TraceResult,
    ) {
        if self.bounds.is_empty() {
            return;
        }
        let mut sweep = CompositeSweepBounds::new(start, end, mins, maxs, best.fraction);
        let finite_sweep = sweep.start_c.is_finite() && sweep.delta_c.is_finite();
        let all_bounds = &self.bounds;
        let kinds = &self.kinds;
        let obbs = &self.obbs;

        if self.has_grid && finite_sweep {
            let cols = self.cols;
            let rows = self.rows;
            let cell_offsets = &self.cell_offsets;
            let cell_entries = &self.cell_entries;
            let unbounded = &self.unbounded;

            if let Some((c0, c1, r0, r1)) = self.cell_range(
                sweep.model_trace_mins.x,
                sweep.model_trace_mins.y,
                sweep.model_trace_maxs.x,
                sweep.model_trace_maxs.y,
            ) {
                if c0 == c1 && r0 == r1 {
                    let cell = r0 * cols + c0;
                    let lo = cell_offsets[cell] as usize;
                    let hi = cell_offsets[cell + 1] as usize;
                    for &raw_idx in &cell_entries[lo..hi] {
                        let idx = raw_idx as usize;
                        if test_prepared_collider(
                            clipmap,
                            &all_bounds[idx],
                            &kinds[idx],
                            obbs,
                            start,
                            end,
                            mins,
                            maxs,
                            pass_entity_num,
                            content_mask,
                            capsule,
                            &mut sweep,
                            best,
                        ) {
                            break;
                        }
                    }
                } else {
                    let origin_x = self.origin_x;
                    let origin_y = self.origin_y;
                    let inv_cell_size = self.inv_cell_size;
                    let end_c = sweep.start_c + sweep.delta_c;
                    COMPOSITE_QUERY_MARKS.with_borrow_mut(|marks| {
                        let stamp = marks.begin(all_bounds.len());
                        dda_traverse_2d(
                            origin_x,
                            origin_y,
                            inv_cell_size,
                            inv_cell_size,
                            cols,
                            rows,
                            sweep.start_c.x,
                            sweep.start_c.y,
                            end_c.x,
                            end_c.y,
                            sweep.model_pad_ext.x,
                            sweep.model_pad_ext.y,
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
                                        clipmap,
                                        &all_bounds[idx],
                                        &kinds[idx],
                                        obbs,
                                        start,
                                        end,
                                        mins,
                                        maxs,
                                        pass_entity_num,
                                        content_mask,
                                        capsule,
                                        &mut sweep,
                                        best,
                                    ) {
                                        return -1.0;
                                    }
                                }
                                best.fraction
                            },
                        );
                    });
                }
            }

            if !best.all_solid {
                for &raw_idx in unbounded {
                    let idx = raw_idx as usize;
                    if test_prepared_collider(
                        clipmap,
                        &all_bounds[idx],
                        &kinds[idx],
                        obbs,
                        start,
                        end,
                        mins,
                        maxs,
                        pass_entity_num,
                        content_mask,
                        capsule,
                        &mut sweep,
                        best,
                    ) {
                        break;
                    }
                }
            }
        } else {
            for (idx, item_bounds) in all_bounds.iter().enumerate() {
                if test_prepared_collider(
                    clipmap,
                    item_bounds,
                    &kinds[idx],
                    obbs,
                    start,
                    end,
                    mins,
                    maxs,
                    pass_entity_num,
                    content_mask,
                    capsule,
                    &mut sweep,
                    best,
                ) {
                    break;
                }
            }
        }
    }

    /// Evaluate combined `CONTENTS_*` flags across all indexed dynamic colliders at `point`.
    pub(super) fn point_contents_prepared(
        &self,
        clipmap: &ClipMap,
        point: Vec3,
        pass_entity_num: i32,
    ) -> u32 {
        if self.bounds.is_empty() {
            return 0;
        }
        let point_min = point - Vec3::splat(2.0);
        let point_max = point + Vec3::splat(2.0);
        let mut contents = 0u32;
        let all_bounds = &self.bounds;
        let kinds = &self.kinds;
        let obbs = &self.obbs;

        if self.has_grid {
            let cols = self.cols;
            let range = self.cell_range(point_min.x, point_min.y, point_max.x, point_max.y);
            let cell_offsets = &self.cell_offsets;
            let cell_entries = &self.cell_entries;
            let unbounded = &self.unbounded;

            if let Some((c0, c1, r0, r1)) = range {
                if c0 == c1 && r0 == r1 {
                    let cell = r0 * cols + c0;
                    let lo = cell_offsets[cell] as usize;
                    let hi = cell_offsets[cell + 1] as usize;
                    for &raw_idx in &cell_entries[lo..hi] {
                        let idx = raw_idx as usize;
                        contents |= point_contents_prepared_collider(
                            clipmap,
                            &all_bounds[idx],
                            &kinds[idx],
                            obbs,
                            point,
                            point_min,
                            point_max,
                            pass_entity_num,
                        );
                    }
                } else {
                    COMPOSITE_QUERY_MARKS.with_borrow_mut(|marks| {
                        let stamp = marks.begin(all_bounds.len());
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
                                        clipmap,
                                        &all_bounds[idx],
                                        &kinds[idx],
                                        obbs,
                                        point,
                                        point_min,
                                        point_max,
                                        pass_entity_num,
                                    );
                                }
                            }
                        }
                    });
                }
            }

            for &raw_idx in unbounded {
                let idx = raw_idx as usize;
                contents |= point_contents_prepared_collider(
                    clipmap,
                    &all_bounds[idx],
                    &kinds[idx],
                    obbs,
                    point,
                    point_min,
                    point_max,
                    pass_entity_num,
                );
            }
        } else {
            for (idx, item_bounds) in all_bounds.iter().enumerate() {
                contents |= point_contents_prepared_collider(
                    clipmap,
                    item_bounds,
                    &kinds[idx],
                    obbs,
                    point,
                    point_min,
                    point_max,
                    pass_entity_num,
                );
            }
        }

        contents
    }
}

thread_local! {
    pub(super) static COMPOSITE_SPATIAL_CACHE: RefCell<CompositeColliderIndex> =
        const { RefCell::new(CompositeColliderIndex::new()) };
    static COMPOSITE_QUERY_MARKS: RefCell<QueryMarks> =
        const { RefCell::new(QueryMarks::new()) };
}

/// Test a single precomputed dynamic collider against the current sweep, tightening `sweep`
/// whenever `best.fraction` decreases. Returns `true` if `all_solid` aborts the sweep.
#[allow(clippy::too_many_arguments)]
#[inline]
fn test_prepared_collider(
    clipmap: &ClipMap,
    item: &PreparedColliderBounds,
    kind: &PreparedColliderKind,
    obbs: &[OrientedBox],
    start: Vec3,
    end: Vec3,
    mins: Vec3,
    maxs: Vec3,
    pass_entity_num: i32,
    content_mask: u32,
    capsule: bool,
    sweep: &mut CompositeSweepBounds,
    best: &mut TraceResult,
) -> bool {
    if pass_entity_num != ENTITYNUM_NONE && item.entity_num == pass_entity_num {
        return false;
    }
    if (item.contents & content_mask) == 0 {
        return false;
    }
    if item.has_bounds {
        let (tmin, tmax) = if item.is_inline_model {
            (sweep.model_trace_mins, sweep.model_trace_maxs)
        } else {
            (sweep.trace_mins, sweep.trace_maxs)
        };
        if tmax.x < item.wmin.x
            || tmin.x > item.wmax.x
            || tmax.y < item.wmin.y
            || tmin.y > item.wmax.y
            || tmax.z < item.wmin.z
            || tmin.z > item.wmax.z
        {
            return false;
        }
    }

    let mut candidate = match *kind {
        PreparedColliderKind::TempBox {
            origin,
            mins: box_mins,
            maxs: box_maxs,
        } => {
            let sweep_box = if capsule {
                ClipMap::trace_temp_box_capsule
            } else {
                ClipMap::trace_temp_box
            };
            let mut tr = sweep_box(
                start,
                end,
                mins,
                maxs,
                origin,
                box_mins,
                box_maxs,
                item.contents,
            );
            if tr.fraction < 1.0 || tr.start_solid || tr.all_solid {
                tr.entity_num = item.entity_num;
            }
            tr
        }
        PreparedColliderKind::InlineModel {
            model_idx,
            origin,
            basis,
        } => {
            let mut tr = clipmap.transformed_trace_unchecked_bounds_with_basis(
                start,
                end,
                mins,
                maxs,
                model_idx,
                content_mask,
                origin,
                basis,
                capsule,
            );
            if tr.fraction < 1.0 || tr.start_solid || tr.all_solid {
                tr.entity_num = item.entity_num;
            }
            tr
        }
        PreparedColliderKind::OrientedBox { obb_idx } => {
            let mut tr =
                obbs[obb_idx as usize].trace(start, end, mins, maxs, item.contents, capsule);
            if tr.fraction < 1.0 || tr.start_solid || tr.all_solid {
                tr.entity_num = item.entity_num;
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
        sweep.tighten(best.fraction);
    }
    false
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn point_contents_prepared_collider(
    clipmap: &ClipMap,
    item: &PreparedColliderBounds,
    kind: &PreparedColliderKind,
    obbs: &[OrientedBox],
    point: Vec3,
    point_min: Vec3,
    point_max: Vec3,
    pass_entity_num: i32,
) -> u32 {
    if pass_entity_num != ENTITYNUM_NONE && item.entity_num == pass_entity_num {
        return 0;
    }
    match *kind {
        PreparedColliderKind::TempBox { .. } => {
            if point.x >= item.wmin.x
                && point.x <= item.wmax.x
                && point.y >= item.wmin.y
                && point.y <= item.wmax.y
                && point.z >= item.wmin.z
                && point.z <= item.wmax.z
            {
                item.contents
            } else {
                0
            }
        }
        PreparedColliderKind::InlineModel {
            model_idx,
            origin,
            basis,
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
            clipmap.transformed_point_contents_unchecked_bounds_with_basis(
                point, model_idx, origin, basis,
            )
        }
        PreparedColliderKind::OrientedBox { obb_idx } => {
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
            if obbs[obb_idx as usize].contains_point(point) {
                item.contents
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
