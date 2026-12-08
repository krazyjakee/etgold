//! Uniform 2D XY spatial grid broadphase and monotonic trace checkcounts for EGW worlds.

use std::cell::RefCell;

use glam::Vec3;

use super::brush::{EgwBrush, EgwTraceWork};
use super::heightfield::EgwHeightfieldCollider;
use super::prefab::EgwBspPrefabCollider;
use crate::collision_world::dda_traverse_2d;

/// Maximum cells per axis for the 2D XY spatial broadphase grid (`128 * 128 = 16_384` cells max).
const MAX_GRID_DIM: usize = 128;

/// Minimum spatial broadphase cell width in Quake units.
const MIN_GRID_CELL_SIZE: f32 = 256.0;

/// Maximum grid cells an individual brush or prefab may be replicated into before it is placed in
/// the corresponding unbounded fallback list (prevents 4–8 GiB OOM amplification when many
/// world-spanning brushes cover all `128 * 128` cells).
const MAX_CELLS_PER_ITEM: usize = 64;

/// Flat Compressed Sparse Row (CSR) cell index storing contiguous slices per 2D grid cell with
/// zero per-cell heap allocations.
#[derive(Debug, Clone, Default)]
pub(super) struct CsrCells<T> {
    offsets: Vec<u32>,
    data: Vec<T>,
}

impl<T: Copy + Default> CsrCells<T> {
    fn from_counts_and_ranges<I, R>(cell_count: usize, cols: usize, items: I) -> Self
    where
        I: Clone + IntoIterator<Item = (T, R)>,
        R: Into<Option<(usize, usize, usize, usize)>>,
    {
        if cell_count == 0 {
            return Self {
                offsets: Vec::new(),
                data: Vec::new(),
            };
        }
        let mut counts = vec![0_u32; cell_count];
        let mut total = 0_usize;
        for (_, range) in items.clone() {
            if let Some((c0, c1, r0, r1)) = range.into() {
                for r in r0..=r1 {
                    let row_base = r * cols;
                    for c in c0..=c1 {
                        counts[row_base + c] = counts[row_base + c].saturating_add(1);
                        total += 1;
                    }
                }
            }
        }

        let mut offsets = Vec::with_capacity(cell_count + 1);
        let mut cursors = Vec::with_capacity(cell_count);
        let mut acc = 0_u32;
        for count in counts {
            offsets.push(acc);
            cursors.push(acc);
            acc = acc.saturating_add(count);
        }
        offsets.push(acc);

        let mut data = vec![T::default(); total];
        for (val, range) in items {
            if let Some((c0, c1, r0, r1)) = range.into() {
                for r in r0..=r1 {
                    let row_base = r * cols;
                    for c in c0..=c1 {
                        let slot = row_base + c;
                        let pos = cursors[slot] as usize;
                        if pos < data.len() {
                            data[pos] = val;
                            cursors[slot] += 1;
                        }
                    }
                }
            }
        }

        Self { offsets, data }
    }

    #[inline]
    pub(super) fn slice(&self, cell_idx: usize) -> &[T] {
        let Some(&start) = self.offsets.get(cell_idx) else {
            return &[];
        };
        let Some(&end) = self.offsets.get(cell_idx + 1) else {
            return &[];
        };
        &self.data[start as usize..end as usize]
    }
}

/// Uniform 2D XY spatial grid broadphase over static world brushes, heightfield tiles, and
/// embedded IBSP interior prefabs.
#[derive(Debug, Clone, Default)]
pub(super) struct SpatialGrid2D {
    origin_x: f32,
    origin_y: f32,
    max_x: f32,
    max_y: f32,
    inv_cell_size: f32,
    pub(super) cols: usize,
    pub(super) rows: usize,
    brush_cells: CsrCells<u32>,
    pub(super) unbounded_brushes: Vec<u32>,
    tile_cells: CsrCells<u16>,
    prefab_cells: CsrCells<u32>,
    pub(super) unbounded_prefabs: Vec<u32>,
    pub(super) has_rotated_prefabs: bool,
}

impl SpatialGrid2D {
    #[inline]
    pub(super) fn brush_slice(&self, cell_idx: usize) -> &[u32] {
        self.brush_cells.slice(cell_idx)
    }

    #[inline]
    pub(super) fn tile_slice(&self, cell_idx: usize) -> &[u16] {
        self.tile_cells.slice(cell_idx)
    }

    #[inline]
    pub(super) fn prefab_slice(&self, cell_idx: usize) -> &[u32] {
        self.prefab_cells.slice(cell_idx)
    }

    pub(super) fn build(
        world_mins: Vec3,
        world_maxs: Vec3,
        brushes: &[EgwBrush],
        tiles: &[EgwHeightfieldCollider],
        prefabs: &[EgwBspPrefabCollider],
    ) -> Self {
        if brushes.is_empty() && tiles.is_empty() && prefabs.is_empty() {
            return Self::default();
        }

        let mut min_x = if world_mins.x.is_finite() {
            world_mins.x
        } else {
            f32::INFINITY
        };
        let mut min_y = if world_mins.y.is_finite() {
            world_mins.y
        } else {
            f32::INFINITY
        };
        let mut max_x = if world_maxs.x.is_finite() {
            world_maxs.x
        } else {
            f32::NEG_INFINITY
        };
        let mut max_y = if world_maxs.y.is_finite() {
            world_maxs.y
        } else {
            f32::NEG_INFINITY
        };

        for brush in brushes {
            min_x = min_x.min(brush.mins.x);
            min_y = min_y.min(brush.mins.y);
            max_x = max_x.max(brush.maxs.x);
            max_y = max_y.max(brush.maxs.y);
        }
        for tile in tiles {
            min_x = min_x.min(tile.min_x);
            min_y = min_y.min(tile.min_y);
            max_x = max_x.max(tile.max_x);
            max_y = max_y.max(tile.max_y);
        }
        for prefab in prefabs {
            if prefab.has_bounds {
                min_x = min_x.min(prefab.world_mins.x);
                min_y = min_y.min(prefab.world_mins.y);
                max_x = max_x.max(prefab.world_maxs.x);
                max_y = max_y.max(prefab.world_maxs.y);
            }
        }

        if !(min_x.is_finite() && min_y.is_finite() && max_x.is_finite() && max_y.is_finite()) {
            let mut grid = Self::default();
            for (idx, prefab) in prefabs.iter().enumerate() {
                let Ok(idx_u32) = u32::try_from(idx) else {
                    break;
                };
                if prefab.is_rotated {
                    grid.has_rotated_prefabs = true;
                }
                grid.unbounded_prefabs.push(idx_u32);
            }
            return grid;
        }

        let span_x = (max_x - min_x).max(MIN_GRID_CELL_SIZE);
        let span_y = (max_y - min_y).max(MIN_GRID_CELL_SIZE);
        let cell_size = (span_x.max(span_y) / MAX_GRID_DIM as f32).max(MIN_GRID_CELL_SIZE);
        let inv_cell_size = 1.0 / cell_size;
        let cols = ((span_x * inv_cell_size).ceil() as usize).clamp(1, MAX_GRID_DIM);
        let rows = ((span_y * inv_cell_size).ceil() as usize).clamp(1, MAX_GRID_DIM);
        let cell_count = cols * rows;

        let mut grid = Self {
            origin_x: min_x,
            origin_y: min_y,
            max_x: min_x + cols as f32 * cell_size,
            max_y: min_y + rows as f32 * cell_size,
            inv_cell_size,
            cols,
            rows,
            brush_cells: CsrCells::default(),
            unbounded_brushes: Vec::new(),
            tile_cells: CsrCells::default(),
            prefab_cells: CsrCells::default(),
            unbounded_prefabs: Vec::new(),
            has_rotated_prefabs: false,
        };

        let mut brush_ranges = Vec::with_capacity(brushes.len());
        for (idx, brush) in brushes.iter().enumerate() {
            let Ok(idx_u32) = u32::try_from(idx) else {
                break;
            };
            if let Some((c0, c1, r0, r1)) =
                grid.cell_range(brush.mins.x, brush.mins.y, brush.maxs.x, brush.maxs.y)
            {
                let covered = (c1 - c0 + 1).saturating_mul(r1 - r0 + 1);
                if covered > MAX_CELLS_PER_ITEM {
                    grid.unbounded_brushes.push(idx_u32);
                } else {
                    brush_ranges.push((idx_u32, Some((c0, c1, r0, r1))));
                }
            } else {
                grid.unbounded_brushes.push(idx_u32);
            }
        }
        grid.brush_cells = CsrCells::from_counts_and_ranges(cell_count, cols, brush_ranges);

        let tile_ranges: Vec<(u16, Option<(usize, usize, usize, usize)>)> = tiles
            .iter()
            .enumerate()
            .filter_map(|(idx, tile)| {
                let idx_u16 = u16::try_from(idx).ok()?;
                Some((
                    idx_u16,
                    grid.cell_range(tile.min_x, tile.min_y, tile.max_x, tile.max_y),
                ))
            })
            .collect();
        grid.tile_cells = CsrCells::from_counts_and_ranges(cell_count, cols, tile_ranges);

        grid.rebuild_prefabs(prefabs);
        grid
    }

    pub(super) fn rebuild_prefabs(&mut self, prefabs: &[EgwBspPrefabCollider]) {
        self.unbounded_prefabs.clear();
        self.has_rotated_prefabs = false;
        let cell_count = self.cols * self.rows;
        let mut prefab_ranges = Vec::with_capacity(prefabs.len());
        for (idx, prefab) in prefabs.iter().enumerate() {
            let Ok(idx_u32) = u32::try_from(idx) else {
                break;
            };
            if prefab.is_rotated {
                self.has_rotated_prefabs = true;
            }
            if !prefab.has_bounds {
                self.unbounded_prefabs.push(idx_u32);
                continue;
            }
            if let Some((c0, c1, r0, r1)) = self.cell_range(
                prefab.world_mins.x,
                prefab.world_mins.y,
                prefab.world_maxs.x,
                prefab.world_maxs.y,
            ) {
                let covered = (c1 - c0 + 1).saturating_mul(r1 - r0 + 1);
                if covered > MAX_CELLS_PER_ITEM {
                    self.unbounded_prefabs.push(idx_u32);
                } else {
                    prefab_ranges.push((idx_u32, Some((c0, c1, r0, r1))));
                }
            } else {
                self.unbounded_prefabs.push(idx_u32);
            }
        }
        self.prefab_cells = CsrCells::from_counts_and_ranges(cell_count, self.cols, prefab_ranges);
    }

    #[inline]
    pub(super) fn contains_prefab_bounds(&self, prefab: &EgwBspPrefabCollider) -> bool {
        !prefab.has_bounds
            || (self.cols > 0
                && self.rows > 0
                && prefab.world_mins.x >= self.origin_x
                && prefab.world_mins.y >= self.origin_y
                && prefab.world_maxs.x <= self.max_x
                && prefab.world_maxs.y <= self.max_y)
    }

    pub(super) fn cell_range(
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

    pub(super) fn point_cell(&self, px: f32, py: f32) -> Option<usize> {
        let (c0, _, r0, _) = self.cell_range(px, py, px, py)?;
        Some(r0 * self.cols + c0)
    }

    /// 2D Amanatides-Woo DDA traversal with swept-box expansion and early exit once
    /// `next_t > best_frac`.
    pub(super) fn dda_traverse(
        &self,
        tw: &EgwTraceWork,
        half_ext: Vec3,
        best_frac: f32,
        mut visit_cell: impl FnMut(usize) -> f32,
    ) {
        if self.cols == 0 || self.rows == 0 || !tw.start.is_finite() || !tw.end.is_finite() {
            return;
        }
        let cols = self.cols;
        dda_traverse_2d(
            self.origin_x,
            self.origin_y,
            self.inv_cell_size,
            self.inv_cell_size,
            self.cols,
            self.rows,
            tw.start.x,
            tw.start.y,
            tw.end.x,
            tw.end.y,
            half_ext.x,
            half_ext.y,
            best_frac,
            |c, r| visit_cell(r * cols + c),
        );
    }
}

/// Thread-local monotonic checkcount table avoiding per-trace visited-set allocations.
pub(super) struct EgwCheckCounts {
    brush_marks: Vec<u32>,
    tile_marks: Vec<u32>,
    prefab_marks: Vec<u32>,
    checkcount: u32,
}

impl EgwCheckCounts {
    const fn new() -> Self {
        Self {
            brush_marks: Vec::new(),
            tile_marks: Vec::new(),
            prefab_marks: Vec::new(),
            checkcount: 0,
        }
    }

    #[inline]
    pub(super) fn begin_trace(
        &mut self,
        num_brushes: usize,
        num_tiles: usize,
        num_prefabs: usize,
    ) -> u32 {
        self.checkcount = self.checkcount.wrapping_add(1);
        if self.checkcount == 0 {
            self.brush_marks.fill(0);
            self.tile_marks.fill(0);
            self.prefab_marks.fill(0);
            self.checkcount = 1;
        }
        if self.brush_marks.len() < num_brushes {
            self.brush_marks.resize(num_brushes, 0);
        }
        if self.tile_marks.len() < num_tiles {
            self.tile_marks.resize(num_tiles, 0);
        }
        if self.prefab_marks.len() < num_prefabs {
            self.prefab_marks.resize(num_prefabs, 0);
        }
        self.checkcount
    }

    #[inline]
    pub(super) fn mark_brush(&mut self, idx: usize, checkcount: u32) -> bool {
        let slot = &mut self.brush_marks[idx];
        if *slot == checkcount {
            return false;
        }
        *slot = checkcount;
        true
    }

    #[inline]
    pub(super) fn mark_tile(&mut self, idx: usize, checkcount: u32) -> bool {
        let slot = &mut self.tile_marks[idx];
        if *slot == checkcount {
            return false;
        }
        *slot = checkcount;
        true
    }

    #[inline]
    pub(super) fn mark_prefab(&mut self, idx: usize, checkcount: u32) -> bool {
        let slot = &mut self.prefab_marks[idx];
        if *slot == checkcount {
            return false;
        }
        *slot = checkcount;
        true
    }
}

thread_local! {
    pub(super) static EGW_CHECK_COUNTS: RefCell<EgwCheckCounts> =
        const { RefCell::new(EgwCheckCounts::new()) };
}
