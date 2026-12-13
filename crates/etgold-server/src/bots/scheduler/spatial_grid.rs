use glam::Vec3;

use crate::bots::path::BotTeam;

/// Default uniform XY cell size (Quake units) for [`BotSpatialGrid`].
pub const DEFAULT_SPATIAL_GRID_CELL_SIZE: f32 = 512.0;

const EMPTY_SLOT: u32 = u32::MAX;
const INITIAL_TABLE_CAP: usize = 32;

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

#[derive(Debug, Clone, Copy)]
struct ActiveCell {
    cx: i32,
    cy: i32,
    table_slot: u32,
}

#[inline]
fn cell_hash(cx: i32, cy: i32) -> usize {
    let h = (cx as u32).wrapping_mul(0x9E37_79B1) ^ (cy as u32).wrapping_mul(0x85EB_CA77);
    let h = (h ^ (h >> 16)).wrapping_mul(0x7FEB_352D);
    (h ^ (h >> 15)) as usize
}

/// Uniform XY spatial active-cell grid broadphase (`O(1)` open-addressed cell lookup with zero
/// dead-key retention across ticks and direct active-cell iteration for wide radii) used before
/// issuing LOS raycasts, proximity hazard checks, or pickup/revive watches.
#[derive(Debug, Clone)]
pub struct BotSpatialGrid {
    cell_size: f32,
    inv_cell_size: f32,
    /// Open-addressed power-of-two lookup table mapping `(cx, cy)` -> index in `active_cells`,
    /// or `EMPTY_SLOT` when unoccupied.
    table: Vec<u32>,
    /// Occupied cells for the current frame (strictly non-empty; cleared in `O(active_cells)`).
    active_cells: Vec<ActiveCell>,
    /// Reusable entry buffers indexed by `active_cells` index (`buckets.len() >= active_cells.len()`).
    buckets: Vec<Vec<SpatialEntry>>,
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
            table: Vec::new(),
            active_cells: Vec::new(),
            buckets: Vec::new(),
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

    /// Clear all active cells and lookup slots without retaining dead keys while preserving
    /// allocated entry buffers for reuse on the next tick.
    pub fn clear(&mut self) {
        for (idx, cell) in self.active_cells.drain(..).enumerate() {
            self.buckets[idx].clear();
            self.table[cell.table_slot as usize] = EMPTY_SLOT;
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

    fn rehash(&mut self, new_cap: usize) {
        let cap = new_cap.max(INITIAL_TABLE_CAP).next_power_of_two();
        self.table.clear();
        self.table.resize(cap, EMPTY_SLOT);
        let mask = cap - 1;
        for (active_idx, cell) in self.active_cells.iter_mut().enumerate() {
            let mut slot = cell_hash(cell.cx, cell.cy) & mask;
            while self.table[slot] != EMPTY_SLOT {
                slot = (slot + 1) & mask;
            }
            self.table[slot] = active_idx as u32;
            cell.table_slot = slot as u32;
        }
    }

    #[inline]
    fn cell_entries(&self, cx: i32, cy: i32) -> Option<&[SpatialEntry]> {
        let len = self.table.len();
        if len == 0 || self.active_cells.is_empty() {
            return None;
        }
        let mask = len - 1;
        let mut slot = cell_hash(cx, cy) & mask;
        loop {
            let val = self.table[slot];
            if val == EMPTY_SLOT {
                return None;
            }
            let idx = val as usize;
            let cell = self.active_cells[idx];
            if cell.cx == cx && cell.cy == cy {
                return Some(&self.buckets[idx]);
            }
            slot = (slot + 1) & mask;
        }
    }

    #[inline]
    fn for_each_candidate_bucket(
        &self,
        center: Vec3,
        radius: f32,
        mut visit: impl FnMut(&[SpatialEntry]),
    ) {
        if self.active_cells.is_empty() {
            return;
        }
        let (min_cx, min_cy) = self.cell_coords(center.x - radius, center.y - radius);
        let (max_cx, max_cy) = self.cell_coords(center.x + radius, center.y + radius);
        let dx = (i64::from(max_cx) - i64::from(min_cx) + 1).max(0) as u64;
        let dy = (i64::from(max_cy) - i64::from(min_cy) + 1).max(0) as u64;
        let area = dx.saturating_mul(dy);

        if area > self.active_cells.len() as u64 {
            for (idx, cell) in self.active_cells.iter().enumerate() {
                if cell.cx < min_cx || cell.cx > max_cx || cell.cy < min_cy || cell.cy > max_cy {
                    continue;
                }
                visit(&self.buckets[idx]);
            }
        } else {
            for cx in min_cx..=max_cx {
                for cy in min_cy..=max_cy {
                    if let Some(bucket) = self.cell_entries(cx, cy) {
                        visit(bucket);
                    }
                }
            }
        }
    }

    /// Insert `entry` into its XY cell (ignoring non-finite positions safely).
    pub fn insert(&mut self, entry: SpatialEntry) {
        if !entry.pos.is_finite() {
            return;
        }
        if self.table.is_empty() {
            self.rehash(INITIAL_TABLE_CAP);
        } else if (self.active_cells.len() + 1) * 2 > self.table.len() {
            self.rehash(self.table.len() * 2);
        }

        let (cx, cy) = self.cell_coords(entry.pos.x, entry.pos.y);
        let mask = self.table.len() - 1;
        let mut slot = cell_hash(cx, cy) & mask;
        loop {
            let val = self.table[slot];
            if val == EMPTY_SLOT {
                let active_idx = self.active_cells.len();
                if active_idx == self.buckets.len() {
                    self.buckets.push(Vec::new());
                }
                self.buckets[active_idx].push(entry);
                self.active_cells.push(ActiveCell {
                    cx,
                    cy,
                    table_slot: slot as u32,
                });
                self.table[slot] = active_idx as u32;
                self.count += 1;
                return;
            }
            let idx = val as usize;
            let cell = self.active_cells[idx];
            if cell.cx == cx && cell.cy == cy {
                self.buckets[idx].push(entry);
                self.count += 1;
                return;
            }
            slot = (slot + 1) & mask;
        }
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
        self.for_each_candidate_bucket(center, radius, |bucket| {
            for &entry in bucket {
                if (entry.flags & required_flags) == required_flags
                    && entry.pos.distance_squared(center) <= radius_sq
                {
                    out.push(entry);
                }
            }
        });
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
        self.for_each_candidate_bucket(center, radius, |bucket| {
            for &entry in bucket {
                if (any_flags == 0 || (entry.flags & any_flags) != 0)
                    && entry.pos.distance_squared(center) <= radius_sq
                {
                    out.push(entry);
                }
            }
        });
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
        self.for_each_candidate_bucket(center, radius, |bucket| {
            for &entry in bucket {
                let dist_sq = entry.pos.distance_squared(center);
                if dist_sq <= best_dist_sq && pred(&entry) {
                    best_dist_sq = dist_sq;
                    best = Some((entry, dist_sq.sqrt()));
                }
            }
        });
        best
    }
}
