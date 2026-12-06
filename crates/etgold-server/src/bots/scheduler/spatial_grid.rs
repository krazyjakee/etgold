use std::collections::HashMap;

use glam::Vec3;

use crate::bots::path::BotTeam;

/// Default uniform XY cell size (Quake units) for [`BotSpatialGrid`].
pub const DEFAULT_SPATIAL_GRID_CELL_SIZE: f32 = 512.0;

/// Bitflags classifying entries indexed in [`BotSpatialGrid`].
pub mod spatial_flags {
    pub const PLAYER_ALIVE: u32 = 1 << 0;
    pub const PLAYER_WOUNDED: u32 = 1 << 1;
    pub const HAZARD: u32 = 1 << 2;
    pub const PICKUP: u32 = 1 << 3;
    pub const VEHICLE: u32 = 1 << 4;
}

/// Lightweight entry stored in [`BotSpatialGrid`] for broadphase neighbor filtering.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpatialEntry {
    pub id: usize,
    pub team: BotTeam,
    pub pos: Vec3,
    pub flags: u32,
}

/// Uniform XY spatial hash grid broadphase (`O(1)` cell lookup) used before issuing LOS raycasts,
/// proximity hazard checks, or pickup/revive watches.
#[derive(Debug, Clone)]
pub struct BotSpatialGrid {
    cell_size: f32,
    inv_cell_size: f32,
    cells: HashMap<(i32, i32), Vec<SpatialEntry>>,
    count: usize,
}

impl Default for BotSpatialGrid {
    fn default() -> Self {
        Self::new(DEFAULT_SPATIAL_GRID_CELL_SIZE)
    }
}

impl BotSpatialGrid {
    /// Create a spatial grid with XY cell width `cell_size` (clamped `>= 32.0` Quake units).
    #[must_use]
    pub fn new(cell_size: f32) -> Self {
        let valid = if cell_size.is_finite() && cell_size >= 32.0 {
            cell_size
        } else {
            DEFAULT_SPATIAL_GRID_CELL_SIZE
        };
        Self {
            cell_size: valid,
            inv_cell_size: 1.0 / valid,
            cells: HashMap::new(),
            count: 0,
        }
    }

    /// Configured XY cell size in Quake units.
    #[inline]
    #[must_use]
    pub const fn cell_size(&self) -> f32 {
        self.cell_size
    }

    /// Total number of indexed entries.
    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.count
    }

    /// Returns `true` if the grid contains no entries.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Clear all cells while preserving allocated buckets for reuse on the next tick.
    pub fn clear(&mut self) {
        for bucket in self.cells.values_mut() {
            bucket.clear();
        }
        self.count = 0;
    }

    #[inline]
    fn cell_coords(&self, x: f32, y: f32) -> (i32, i32) {
        (
            (x * self.inv_cell_size).floor() as i32,
            (y * self.inv_cell_size).floor() as i32,
        )
    }

    /// Insert `entry` into its XY cell (ignoring non-finite positions safely).
    pub fn insert(&mut self, entry: SpatialEntry) {
        if !entry.pos.is_finite() {
            return;
        }
        let cell = self.cell_coords(entry.pos.x, entry.pos.y);
        self.cells.entry(cell).or_default().push(entry);
        self.count += 1;
    }

    /// Populate `out` with all entries within 3D Euclidean distance `radius` of `center` whose
    /// `flags` contain all bits in `required_flags` (`0` matches all entries).
    pub fn query_radius(
        &self,
        center: Vec3,
        radius: f32,
        required_flags: u32,
        out: &mut Vec<SpatialEntry>,
    ) {
        out.clear();
        if !center.is_finite() || !radius.is_finite() || radius < 0.0 {
            return;
        }
        let radius_sq = radius * radius;
        let (min_cx, min_cy) = self.cell_coords(center.x - radius, center.y - radius);
        let (max_cx, max_cy) = self.cell_coords(center.x + radius, center.y + radius);
        for cx in min_cx..=max_cx {
            for cy in min_cy..=max_cy {
                let Some(bucket) = self.cells.get(&(cx, cy)) else {
                    continue;
                };
                for &entry in bucket {
                    if (entry.flags & required_flags) == required_flags
                        && entry.pos.distance_squared(center) <= radius_sq
                    {
                        out.push(entry);
                    }
                }
            }
        }
    }

    /// Populate `out` with all entries within 3D Euclidean distance `radius` of `center` whose
    /// `flags` share at least one bit with `any_flags` (`0` matches all entries).
    pub fn query_radius_any(
        &self,
        center: Vec3,
        radius: f32,
        any_flags: u32,
        out: &mut Vec<SpatialEntry>,
    ) {
        out.clear();
        if !center.is_finite() || !radius.is_finite() || radius < 0.0 {
            return;
        }
        let radius_sq = radius * radius;
        let (min_cx, min_cy) = self.cell_coords(center.x - radius, center.y - radius);
        let (max_cx, max_cy) = self.cell_coords(center.x + radius, center.y + radius);
        for cx in min_cx..=max_cx {
            for cy in min_cy..=max_cy {
                let Some(bucket) = self.cells.get(&(cx, cy)) else {
                    continue;
                };
                for &entry in bucket {
                    if (any_flags == 0 || (entry.flags & any_flags) != 0)
                        && entry.pos.distance_squared(center) <= radius_sq
                    {
                        out.push(entry);
                    }
                }
            }
        }
    }

    /// Return the closest entry within `radius` of `center` matching `pred` along with its
    /// Euclidean distance.
    #[must_use]
    pub fn query_nearest(
        &self,
        center: Vec3,
        radius: f32,
        mut pred: impl FnMut(&SpatialEntry) -> bool,
    ) -> Option<(SpatialEntry, f32)> {
        if !center.is_finite() || !radius.is_finite() || radius < 0.0 {
            return None;
        }
        let mut best: Option<(SpatialEntry, f32)> = None;
        let mut best_dist_sq = radius * radius;
        let (min_cx, min_cy) = self.cell_coords(center.x - radius, center.y - radius);
        let (max_cx, max_cy) = self.cell_coords(center.x + radius, center.y + radius);
        for cx in min_cx..=max_cx {
            for cy in min_cy..=max_cy {
                let Some(bucket) = self.cells.get(&(cx, cy)) else {
                    continue;
                };
                for &entry in bucket {
                    let dist_sq = entry.pos.distance_squared(center);
                    if dist_sq <= best_dist_sq && pred(&entry) {
                        best_dist_sq = dist_sq;
                        best = Some((entry, dist_sq.sqrt()));
                    }
                }
            }
        }
        best
    }
}
