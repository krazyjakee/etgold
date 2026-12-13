//! Shared spatial-indexing primitives used across clipmap, EGW collision, linked-entity broadphase,
//! and dynamic composite worlds.

use glam::Vec3;

/// Generation-stamped deduplication table for spatial grid queries.
///
/// Clearing between queries is `O(1)` via a wrapping generation counter (`stamp`), only zeroing
/// the backing buffer once every `2^32 - 1` queries.
#[derive(Debug, Clone, Default)]
pub struct QueryMarks {
    marks: Vec<u32>,
    stamp: u32,
}

impl QueryMarks {
    /// Create an empty mark table with no heap allocation.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            marks: Vec::new(),
            stamp: 0,
        }
    }

    /// Begin a new query covering indices `0..len`, returning the generation stamp to pass to
    /// [`Self::mark`].
    #[inline]
    pub fn begin(&mut self, len: usize) -> u32 {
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

    /// Mark `idx` for the active `stamp`, returning `true` on the first visit and `false` if
    /// `idx` was already visited during this query.
    #[inline]
    pub fn mark(&mut self, idx: usize, stamp: u32) -> bool {
        let slot = &mut self.marks[idx];
        if *slot == stamp {
            return false;
        }
        *slot = stamp;
        true
    }
}

/// Compute the inclusive 2D uniform-grid cell range `(col_min, col_max, row_min, row_max)`
/// overlapping `[query_min_x, query_max_x] × [query_min_y, query_max_y]`, or `None` if the grid
/// is empty, any query bound is non-finite, or the query box lies completely outside the grid.
#[inline]
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn grid_cell_range(
    origin_x: f32,
    origin_y: f32,
    max_x: f32,
    max_y: f32,
    inv_cell_size: f32,
    cols: usize,
    rows: usize,
    query_min_x: f32,
    query_min_y: f32,
    query_max_x: f32,
    query_max_y: f32,
) -> Option<(usize, usize, usize, usize)> {
    if cols == 0
        || rows == 0
        || !query_min_x.is_finite()
        || !query_min_y.is_finite()
        || !query_max_x.is_finite()
        || !query_max_y.is_finite()
        || query_max_x < origin_x
        || query_min_x > max_x
        || query_max_y < origin_y
        || query_min_y > max_y
    {
        return None;
    }
    let max_c = (cols - 1) as f32;
    let max_r = (rows - 1) as f32;
    let c0 = ((query_min_x - origin_x) * inv_cell_size)
        .floor()
        .clamp(0.0, max_c) as usize;
    let c1 = ((query_max_x - origin_x) * inv_cell_size)
        .floor()
        .clamp(0.0, max_c) as usize;
    let r0 = ((query_min_y - origin_y) * inv_cell_size)
        .floor()
        .clamp(0.0, max_r) as usize;
    let r1 = ((query_max_y - origin_y) * inv_cell_size)
        .floor()
        .clamp(0.0, max_r) as usize;
    Some((c0, c1, r0, r1))
}

/// Conservative world-space AABB `(mins, maxs)` for a model with local bounds `[mins, maxs]` and
/// precomputed bounding-sphere `radius` placed at `origin` with Euler angles `angles_deg`.
#[inline]
#[must_use]
pub fn conservative_world_bounds(
    mins: Vec3,
    maxs: Vec3,
    radius: f32,
    origin: Vec3,
    angles_deg: Vec3,
) -> (Vec3, Vec3) {
    if angles_deg == Vec3::ZERO {
        (origin + mins, origin + maxs)
    } else {
        let ext = Vec3::splat(radius);
        (origin - ext, origin + ext)
    }
}

/// Center-shifted sweep endpoints `(start_c, end_c)` and unpadded conservative half-extents
/// enclosing both an axis-aligned box and an upright capsule fitted to `[mins, maxs]`.
#[inline]
pub(crate) fn sweep_center_and_extents(
    start: Vec3,
    end: Vec3,
    mins: Vec3,
    maxs: Vec3,
) -> (Vec3, Vec3, Vec3) {
    let offset = (mins + maxs) * 0.5;
    let sym_mins = mins - offset;
    let sym_maxs = maxs - offset;
    let radius = sym_maxs.x.min(sym_maxs.z);
    let half_ext = sym_mins
        .abs()
        .max(sym_maxs.abs())
        .max(Vec3::new(radius, radius, sym_maxs.z));
    (start + offset, end + offset, half_ext)
}

/// Conservative world-space sweep AABB `(mins, maxs)` enclosing a traced box or capsule swept
/// from `start` to `end` with local bounds `[mins, maxs]` plus a 2-unit padding margin.
#[inline]
#[must_use]
pub fn compute_sweep_aabb(start: Vec3, end: Vec3, mins: Vec3, maxs: Vec3) -> (Vec3, Vec3) {
    let (start_c, end_c, half_ext) = sweep_center_and_extents(start, end, mins, maxs);
    let pad_ext = half_ext + Vec3::splat(2.0);
    (start_c.min(end_c) - pad_ext, start_c.max(end_c) + pad_ext)
}
