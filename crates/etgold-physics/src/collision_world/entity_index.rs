//! Spatial linked-entity index ([`LinkedEntityIndex`]) and 2D swept-box DDA traversal.

use std::cell::RefCell;
use std::num::NonZeroU32;

use glam::Vec3;

use super::trait_def::{LinkedEntity, MAX_LINKED_ENTITY_INDEX};
use crate::clipmap::rotation_basis_for_angles;
use crate::vehicle::{OrientedBox, is_oriented_hull_entity};

/// Cell width (Quake units) of the 2D loose spatial grid indexing linked dynamic entities.
const ENTITY_GRID_CELL_SIZE: f32 = 512.0;

/// Reciprocal of [`ENTITY_GRID_CELL_SIZE`].
const ENTITY_GRID_INV_CELL_SIZE: f32 = 1.0 / ENTITY_GRID_CELL_SIZE;

/// Side length (cells) of the power-of-2 wrapped 2D entity grid (`64 × 64 = 4096` buckets,
/// covering `32,768 × 32,768` Quake units before wrapping).
const ENTITY_GRID_DIM: usize = 64;

/// Bitmask for wrapping signed cell coordinates into `0..ENTITY_GRID_DIM`.
const ENTITY_GRID_MASK: i64 = (ENTITY_GRID_DIM as i64) - 1;

/// Total bucket count in the wrapped 2D entity grid.
const ENTITY_GRID_BUCKETS: usize = ENTITY_GRID_DIM * ENTITY_GRID_DIM;

/// Maximum cell coordinate magnitude mapped into the grid (`±512,000,000` Quake units) so
/// `cx as f32 * ENTITY_GRID_CELL_SIZE` stays exact in IEEE-754 `f32`.
const MAX_ENTITY_GRID_COORD: f32 = 1_000_000.0;

/// Entities spanning more than this many cells on either axis (or with non-finite/extreme
/// bounds) are stored in the `large_entities` list instead of replicating across many buckets.
const MAX_ENTITY_CELL_SPAN: i64 = 16;

/// Maximum cell span per axis for 2D DDA swept-entity queries before falling back to a slot scan.
const MAX_ENTITY_DDA_SPAN: i64 = 256;

/// 2D Amanatides-Woo DDA traversal with swept-box half-extents `(half_ext_x, half_ext_y)`
/// and early exit once no remaining cell can be entered before `best_frac`.
///
/// Visits every cell `(col, row)` in `0..cols` × `0..rows` touched by the swept 2D box
/// `[p(t) - half_ext, p(t) + half_ext]` for `t in [0, 1]` in monotonically non-decreasing entry
/// time order. `visit` returns the updated `best_frac` (or a negative value such as `-1.0` to
/// abort immediately).
///
/// Safely handles zero-length sweeps, vertical/axis-aligned sweeps, negative directions,
/// out-of-bounds endpoints, and non-finite inputs without panicking or looping infinitely.
#[allow(clippy::too_many_arguments)]
pub(crate) fn dda_traverse_2d(
    origin_x: f32,
    origin_y: f32,
    inv_dx: f32,
    inv_dy: f32,
    cols: usize,
    rows: usize,
    start_x: f32,
    start_y: f32,
    end_x: f32,
    end_y: f32,
    half_ext_x: f32,
    half_ext_y: f32,
    mut best_frac: f32,
    mut visit: impl FnMut(usize, usize) -> f32,
) {
    if cols == 0
        || rows == 0
        || best_frac < 0.0
        || !best_frac.is_finite()
        || !origin_x.is_finite()
        || !origin_y.is_finite()
        || !inv_dx.is_finite()
        || !inv_dy.is_finite()
        || inv_dx <= 0.0
        || inv_dy <= 0.0
        || !start_x.is_finite()
        || !start_y.is_finite()
        || !end_x.is_finite()
        || !end_y.is_finite()
        || !half_ext_x.is_finite()
        || !half_ext_y.is_finite()
    {
        return;
    }

    let ox = f64::from(origin_x);
    let oy = f64::from(origin_y);
    let idx = f64::from(inv_dx);
    let idy = f64::from(inv_dy);

    let sx = (f64::from(start_x) - ox) * idx;
    let sy = (f64::from(start_y) - oy) * idy;
    let ex = (f64::from(end_x) - ox) * idx;
    let ey = (f64::from(end_y) - oy) * idy;
    let hx = f64::from(half_ext_x.max(0.0)) * idx;
    let hy = f64::from(half_ext_y.max(0.0)) * idy;

    if !sx.is_finite()
        || !sy.is_finite()
        || !ex.is_finite()
        || !ey.is_finite()
        || !hx.is_finite()
        || !hy.is_finite()
    {
        return;
    }

    let vx = ex - sx;
    let vy = ey - sy;
    let cols_f = cols as f64;
    let rows_f = rows as f64;

    // Clip t in [0, 1] against expanded grid bounds [-hx, cols + hx] x [-hy, rows + hy].
    let mut t_enter = 0.0_f64;
    let mut t_exit = 1.0_f64;

    if vx.abs() <= 1e-12 {
        if sx.max(ex) < -hx || sx.min(ex) > cols_f + hx {
            return;
        }
    } else {
        let inv_vx = 1.0 / vx;
        let t0 = (-hx - sx) * inv_vx;
        let t1 = (cols_f + hx - sx) * inv_vx;
        let (tmin, tmax) = if t0 <= t1 { (t0, t1) } else { (t1, t0) };
        t_enter = t_enter.max(tmin);
        t_exit = t_exit.min(tmax);
        if t_enter > t_exit {
            return;
        }
    }

    if vy.abs() <= 1e-12 {
        if sy.max(ey) < -hy || sy.min(ey) > rows_f + hy {
            return;
        }
    } else {
        let inv_vy = 1.0 / vy;
        let t0 = (-hy - sy) * inv_vy;
        let t1 = (rows_f + hy - sy) * inv_vy;
        let (tmin, tmax) = if t0 <= t1 { (t0, t1) } else { (t1, t0) };
        t_enter = t_enter.max(tmin);
        t_exit = t_exit.min(tmax);
        if t_enter > t_exit {
            return;
        }
    }

    if t_enter > f64::from(best_frac) + 1e-9 {
        return;
    }

    let max_c = (cols - 1) as isize;
    let max_r = (rows - 1) as isize;

    let x0 = sx + t_enter * vx;
    let y0 = sy + t_enter * vy;

    // Initial cell rectangle overlapped at `t_enter`.
    let (init_c0, init_c1) = if vx.abs() <= 1e-12 {
        (
            ((sx.min(ex) - hx).floor() as isize).clamp(0, max_c) as usize,
            ((sx.max(ex) + hx).floor() as isize).clamp(0, max_c) as usize,
        )
    } else {
        (
            ((x0 - hx).floor() as isize).clamp(0, max_c) as usize,
            ((x0 + hx).floor() as isize).clamp(0, max_c) as usize,
        )
    };
    let (init_r0, init_r1) = if vy.abs() <= 1e-12 {
        (
            ((sy.min(ey) - hy).floor() as isize).clamp(0, max_r) as usize,
            ((sy.max(ey) + hy).floor() as isize).clamp(0, max_r) as usize,
        )
    } else {
        (
            ((y0 - hy).floor() as isize).clamp(0, max_r) as usize,
            ((y0 + hy).floor() as isize).clamp(0, max_r) as usize,
        )
    };

    for r in init_r0..=init_r1 {
        for c in init_c0..=init_c1 {
            best_frac = visit(c, r);
            if best_frac < 0.0 {
                return;
            }
        }
    }

    if vx.abs() <= 1e-12 && vy.abs() <= 1e-12 {
        return;
    }

    // Set up leading-edge DDA state along X and Y.
    let (step_x, mut c_lead, inv_vx, x_lead0, mut t_next_x) = if vx > 1e-12 {
        let lead = init_c1 as isize;
        let inv = 1.0 / vx;
        let lead0 = sx + hx;
        let t_next = if lead < max_c {
            ((lead + 1) as f64 - lead0) * inv
        } else {
            f64::INFINITY
        };
        (1_isize, lead, inv, lead0, t_next)
    } else if vx < -1e-12 {
        let lead = init_c0 as isize;
        let inv = 1.0 / vx;
        let lead0 = sx - hx;
        let t_next = if lead > 0 {
            (lead as f64 - lead0) * inv
        } else {
            f64::INFINITY
        };
        (-1_isize, lead, inv, lead0, t_next)
    } else {
        (0_isize, init_c0 as isize, 0.0, sx, f64::INFINITY)
    };

    let (step_y, mut r_lead, inv_vy, y_lead0, mut t_next_y) = if vy > 1e-12 {
        let lead = init_r1 as isize;
        let inv = 1.0 / vy;
        let lead0 = sy + hy;
        let t_next = if lead < max_r {
            ((lead + 1) as f64 - lead0) * inv
        } else {
            f64::INFINITY
        };
        (1_isize, lead, inv, lead0, t_next)
    } else if vy < -1e-12 {
        let lead = init_r0 as isize;
        let inv = 1.0 / vy;
        let lead0 = sy - hy;
        let t_next = if lead > 0 {
            (lead as f64 - lead0) * inv
        } else {
            f64::INFINITY
        };
        (-1_isize, lead, inv, lead0, t_next)
    } else {
        (0_isize, init_r0 as isize, 0.0, sy, f64::INFINITY)
    };

    let max_steps = cols.saturating_add(rows).saturating_add(4);
    for _ in 0..max_steps {
        let next_t = t_next_x.min(t_next_y);
        if !next_t.is_finite() || next_t > t_exit + 1e-9 || next_t > f64::from(best_frac) + 1e-9 {
            break;
        }

        if t_next_x <= t_next_y {
            let next_c = c_lead + step_x;
            if !(0..=max_c).contains(&next_c) {
                t_next_x = f64::INFINITY;
                continue;
            }
            let t_step = t_next_x;
            c_lead = next_c;
            t_next_x = if step_x > 0 {
                if c_lead < max_c {
                    ((c_lead + 1) as f64 - x_lead0) * inv_vx
                } else {
                    f64::INFINITY
                }
            } else if c_lead > 0 {
                (c_lead as f64 - x_lead0) * inv_vx
            } else {
                f64::INFINITY
            };

            let y_at = sy + t_step * vy;
            let (r0, r1) = if step_y > 0 {
                let trail = ((y_at - hy - 1e-6).floor() as isize).clamp(0, r_lead);
                (trail as usize, r_lead as usize)
            } else if step_y < 0 {
                let trail = ((y_at + hy + 1e-6).floor() as isize).clamp(r_lead, max_r);
                (r_lead as usize, trail as usize)
            } else {
                (init_r0, init_r1)
            };
            let c = c_lead as usize;
            for r in r0..=r1 {
                best_frac = visit(c, r);
                if best_frac < 0.0 {
                    return;
                }
            }
        } else {
            let next_r = r_lead + step_y;
            if !(0..=max_r).contains(&next_r) {
                t_next_y = f64::INFINITY;
                continue;
            }
            let t_step = t_next_y;
            r_lead = next_r;
            t_next_y = if step_y > 0 {
                if r_lead < max_r {
                    ((r_lead + 1) as f64 - y_lead0) * inv_vy
                } else {
                    f64::INFINITY
                }
            } else if r_lead > 0 {
                (r_lead as f64 - y_lead0) * inv_vy
            } else {
                f64::INFINITY
            };

            let x_at = sx + t_step * vx;
            let (c0, c1) = if step_x > 0 {
                let trail = ((x_at - hx - 1e-6).floor() as isize).clamp(0, c_lead);
                (trail as usize, c_lead as usize)
            } else if step_x < 0 {
                let trail = ((x_at + hx + 1e-6).floor() as isize).clamp(c_lead, max_c);
                (c_lead as usize, trail as usize)
            } else {
                (init_c0, init_c1)
            };
            let r = r_lead as usize;
            for c in c0..=c1 {
                best_frac = visit(c, r);
                if best_frac < 0.0 {
                    return;
                }
            }
        }
    }
}

#[inline]
fn world_to_entity_cell(coord: f32) -> Option<i64> {
    if !coord.is_finite() {
        return None;
    }
    let scaled = (coord * ENTITY_GRID_INV_CELL_SIZE).floor();
    if !scaled.is_finite() || !(-MAX_ENTITY_GRID_COORD..=MAX_ENTITY_GRID_COORD).contains(&scaled) {
        return None;
    }
    Some(scaled as i64)
}

#[inline]
fn entity_grid_bucket(cx: i64, cy: i64) -> usize {
    let bx = (cx & ENTITY_GRID_MASK) as usize;
    let by = (cy & ENTITY_GRID_MASK) as usize;
    by * ENTITY_GRID_DIM + bx
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntityCellRect {
    Grid {
        cx0: i64,
        cx1: i64,
        cy0: i64,
        cy1: i64,
    },
    Large,
}

#[inline]
fn compute_entity_cell_rect(abs_mins: Vec3, abs_maxs: Vec3) -> EntityCellRect {
    let lo = abs_mins.min(abs_maxs);
    let hi = abs_mins.max(abs_maxs);
    let (Some(cx0), Some(cx1), Some(cy0), Some(cy1)) = (
        world_to_entity_cell(lo.x),
        world_to_entity_cell(hi.x),
        world_to_entity_cell(lo.y),
        world_to_entity_cell(hi.y),
    ) else {
        return EntityCellRect::Large;
    };
    if cx1 - cx0 >= MAX_ENTITY_CELL_SPAN || cy1 - cy0 >= MAX_ENTITY_CELL_SPAN {
        EntityCellRect::Large
    } else {
        EntityCellRect::Grid { cx0, cx1, cy0, cy1 }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LinkedEntityEntry {
    pub(crate) entity: LinkedEntity,
    rect: EntityCellRect,
    pub(crate) cached_obb: Option<NonZeroU32>,
    pub(crate) cached_basis: Option<[Vec3; 3]>,
}

#[inline]
fn vec3_bits_eq(a: Vec3, b: Vec3) -> bool {
    a.x.to_bits() == b.x.to_bits()
        && a.y.to_bits() == b.y.to_bits()
        && a.z.to_bits() == b.z.to_bits()
}

thread_local! {
    static ENTITY_QUERY_MARKS: RefCell<crate::spatial_util::QueryMarks> =
        const { RefCell::new(crate::spatial_util::QueryMarks::new()) };
}

/// Dense `O(1)` linked-entity table paired with an incrementally maintained 2D loose spatial grid.
///
/// Shared by both [`crate::collision_world::IbspCollisionWorld`] and
/// [`crate::egw_collision::EgwCollisionWorld`].
#[derive(Debug, Clone, Default)]
pub(crate) struct LinkedEntityIndex {
    slots: Vec<Option<LinkedEntityEntry>>,
    obbs: Vec<OrientedBox>,
    free_obbs: Vec<u32>,
    cells: Vec<Vec<u16>>,
    large_entities: Vec<u16>,
    linked_count: usize,
}

impl LinkedEntityIndex {
    #[inline]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.linked_count == 0
    }

    #[inline]
    pub(crate) fn get(&self, entity_num: i32) -> Option<&LinkedEntity> {
        let idx = usize::try_from(entity_num).ok()?;
        self.slots.get(idx)?.as_ref().map(|entry| &entry.entity)
    }

    #[inline]
    pub(crate) fn obb(&self, handle: Option<NonZeroU32>) -> Option<&OrientedBox> {
        let idx = (handle?.get() - 1) as usize;
        self.obbs.get(idx)
    }

    #[inline]
    fn alloc_obb(&mut self, obb: OrientedBox) -> Option<NonZeroU32> {
        if let Some(free_idx) = self.free_obbs.pop() {
            self.obbs[free_idx as usize] = obb;
            return NonZeroU32::new(free_idx + 1);
        }
        let idx = u32::try_from(self.obbs.len()).ok()?;
        let handle = NonZeroU32::new(idx.checked_add(1)?)?;
        self.obbs.push(obb);
        Some(handle)
    }

    #[inline]
    fn free_obb(&mut self, handle: Option<NonZeroU32>) {
        if let Some(h) = handle {
            let idx = h.get() - 1;
            if (idx as usize) < self.obbs.len() {
                self.free_obbs.push(idx);
            }
        }
    }

    pub(crate) fn link(&mut self, mut entity: LinkedEntity) {
        let Ok(idx) = usize::try_from(entity.entity_num) else {
            return;
        };
        if idx >= MAX_LINKED_ENTITY_INDEX {
            return;
        }
        entity.linked = true;
        let rect = compute_entity_cell_rect(entity.abs_mins, entity.abs_maxs);
        if idx >= self.slots.len() {
            self.slots.resize(idx + 1, None);
        }
        if let Some(existing) = self.slots[idx] {
            let (cached_obb, cached_basis) = if is_oriented_hull_entity(&entity) {
                let same_shape = is_oriented_hull_entity(&existing.entity)
                    && vec3_bits_eq(existing.entity.angles_deg, entity.angles_deg)
                    && vec3_bits_eq(existing.entity.mins, entity.mins)
                    && vec3_bits_eq(existing.entity.maxs, entity.maxs);
                if same_shape && let Some(handle) = existing.cached_obb {
                    if entity.origin.is_finite() {
                        self.obbs[(handle.get() - 1) as usize].update_origin(entity.origin);
                        (Some(handle), None)
                    } else {
                        self.free_obb(Some(handle));
                        (None, None)
                    }
                } else if let Some(obb) = OrientedBox::new(
                    entity.origin,
                    entity.angles_deg,
                    entity.mins,
                    entity.maxs,
                ) {
                    if let Some(handle) = existing.cached_obb {
                        self.obbs[(handle.get() - 1) as usize] = obb;
                        (Some(handle), None)
                    } else {
                        (self.alloc_obb(obb), None)
                    }
                } else {
                    self.free_obb(existing.cached_obb);
                    (None, None)
                }
            } else if entity.inline_model.is_some() {
                self.free_obb(existing.cached_obb);
                let basis = if existing.entity.inline_model.is_some()
                    && vec3_bits_eq(existing.entity.angles_deg, entity.angles_deg)
                {
                    existing.cached_basis
                } else {
                    rotation_basis_for_angles(entity.angles_deg)
                };
                (None, basis)
            } else {
                self.free_obb(existing.cached_obb);
                (None, None)
            };

            let old_rect = existing.rect;
            self.slots[idx] = Some(LinkedEntityEntry {
                entity,
                rect,
                cached_obb,
                cached_basis,
            });
            if old_rect != rect {
                self.remove_from_rect(idx as u16, old_rect);
                self.insert_into_rect(idx as u16, rect);
            }
        } else {
            let (cached_obb, cached_basis) = if is_oriented_hull_entity(&entity) {
                let handle = OrientedBox::new(
                    entity.origin,
                    entity.angles_deg,
                    entity.mins,
                    entity.maxs,
                )
                .and_then(|obb| self.alloc_obb(obb));
                (handle, None)
            } else if entity.inline_model.is_some() {
                (None, rotation_basis_for_angles(entity.angles_deg))
            } else {
                (None, None)
            };

            self.slots[idx] = Some(LinkedEntityEntry {
                entity,
                rect,
                cached_obb,
                cached_basis,
            });
            self.linked_count += 1;
            self.insert_into_rect(idx as u16, rect);
        }
    }

    pub(crate) fn unlink(&mut self, entity_num: i32) {
        let Ok(idx) = usize::try_from(entity_num) else {
            return;
        };
        let Some(slot) = self.slots.get_mut(idx) else {
            return;
        };
        let Some(entry) = slot.take() else {
            return;
        };
        self.free_obb(entry.cached_obb);
        self.linked_count = self.linked_count.saturating_sub(1);
        self.remove_from_rect(idx as u16, entry.rect);
    }

    fn insert_into_rect(&mut self, id: u16, rect: EntityCellRect) {
        match rect {
            EntityCellRect::Large => self.large_entities.push(id),
            EntityCellRect::Grid { cx0, cx1, cy0, cy1 } => {
                if self.cells.is_empty() {
                    self.cells.resize_with(ENTITY_GRID_BUCKETS, Vec::new);
                }
                for cy in cy0..=cy1 {
                    for cx in cx0..=cx1 {
                        self.cells[entity_grid_bucket(cx, cy)].push(id);
                    }
                }
            }
        }
    }

    fn remove_from_rect(&mut self, id: u16, rect: EntityCellRect) {
        match rect {
            EntityCellRect::Large => {
                if let Some(pos) = self.large_entities.iter().position(|&e| e == id) {
                    self.large_entities.swap_remove(pos);
                }
            }
            EntityCellRect::Grid { cx0, cx1, cy0, cy1 } => {
                if self.cells.is_empty() {
                    return;
                }
                for cy in cy0..=cy1 {
                    for cx in cx0..=cx1 {
                        let bucket = &mut self.cells[entity_grid_bucket(cx, cy)];
                        if let Some(pos) = bucket.iter().position(|&e| e == id) {
                            bucket.swap_remove(pos);
                        }
                    }
                }
            }
        }
    }

    /// Populate `out` with entity numbers overlapping `[mins, maxs]` in deterministic ascending
    /// order, capped at `max_count`.
    pub(crate) fn query_box_into(
        &self,
        mins: Vec3,
        maxs: Vec3,
        out: &mut Vec<i32>,
        max_count: usize,
    ) {
        out.clear();
        if max_count == 0 || self.linked_count == 0 {
            return;
        }
        let lo = mins.min(maxs);
        let hi = mins.max(maxs);

        if let (Some(cx0), Some(cx1), Some(cy0), Some(cy1)) = (
            world_to_entity_cell(lo.x),
            world_to_entity_cell(hi.x),
            world_to_entity_cell(lo.y),
            world_to_entity_cell(hi.y),
        ) && (cx1 - cx0) < ENTITY_GRID_DIM as i64
            && (cy1 - cy0) < ENTITY_GRID_DIM as i64
        {
            ENTITY_QUERY_MARKS.with_borrow_mut(|marks| {
                let stamp = marks.begin(self.slots.len());
                for &raw_id in &self.large_entities {
                    let idx = usize::from(raw_id);
                    if !marks.mark(idx, stamp) {
                        continue;
                    }
                    if let Some(entry) = self.slots.get(idx).and_then(Option::as_ref) {
                        let ent = &entry.entity;
                        if ent.linked && aabb_overlaps(ent.abs_mins, ent.abs_maxs, lo, hi) {
                            out.push(ent.entity_num);
                        }
                    }
                }
                if !self.cells.is_empty() {
                    for cy in cy0..=cy1 {
                        for cx in cx0..=cx1 {
                            for &raw_id in &self.cells[entity_grid_bucket(cx, cy)] {
                                let idx = usize::from(raw_id);
                                if !marks.mark(idx, stamp) {
                                    continue;
                                }
                                if let Some(entry) = self.slots.get(idx).and_then(Option::as_ref) {
                                    let ent = &entry.entity;
                                    if ent.linked
                                        && aabb_overlaps(ent.abs_mins, ent.abs_maxs, lo, hi)
                                    {
                                        out.push(ent.entity_num);
                                    }
                                }
                            }
                        }
                    }
                }
            });
            out.sort_unstable();
            out.truncate(max_count);
            return;
        }

        // Fallback for huge or non-finite query boxes: dense slot scan is already sorted ascending.
        for entry in self.slots.iter().flatten() {
            let ent = &entry.entity;
            if !ent.linked || !aabb_overlaps(ent.abs_mins, ent.abs_maxs, lo, hi) {
                continue;
            }
            out.push(ent.entity_num);
            if out.len() >= max_count {
                break;
            }
        }
    }

    /// Invoke `visit` for every linked entity whose `abs_mins..=abs_maxs` contains `point`.
    pub(crate) fn for_each_at_point(&self, point: Vec3, mut visit: impl FnMut(&LinkedEntityEntry)) {
        if self.linked_count == 0 {
            return;
        }
        for &raw_id in &self.large_entities {
            if let Some(entry) = self.slots.get(usize::from(raw_id)).and_then(Option::as_ref) {
                let ent = &entry.entity;
                if ent.linked && point_in_aabb(point, ent.abs_mins, ent.abs_maxs) {
                    visit(entry);
                }
            }
        }
        if !self.cells.is_empty()
            && let (Some(cx), Some(cy)) =
                (world_to_entity_cell(point.x), world_to_entity_cell(point.y))
        {
            for &raw_id in &self.cells[entity_grid_bucket(cx, cy)] {
                if let Some(entry) = self.slots.get(usize::from(raw_id)).and_then(Option::as_ref) {
                    let ent = &entry.entity;
                    if ent.linked && point_in_aabb(point, ent.abs_mins, ent.abs_maxs) {
                        visit(entry);
                    }
                }
            }
        }
    }

    /// Visit candidate linked entities along the swept box `[p(t) - half_ext, p(t) + half_ext]`
    /// using 2D Amanatides-Woo DDA with early exit as `best_frac` shrinks.
    ///
    /// `visit` returns the updated `best_frac` (or a negative value to abort immediately).
    pub(crate) fn for_each_in_sweep(
        &self,
        start_c: Vec3,
        end_c: Vec3,
        half_ext: Vec3,
        initial_frac: f32,
        mut visit: impl FnMut(&LinkedEntityEntry) -> f32,
    ) {
        if self.linked_count == 0 || initial_frac < 0.0 {
            return;
        }
        let mut best_frac = initial_frac;

        for &raw_id in &self.large_entities {
            if let Some(entry) = self.slots.get(usize::from(raw_id)).and_then(Option::as_ref)
                && entry.entity.linked
            {
                best_frac = visit(entry);
                if best_frac < 0.0 {
                    return;
                }
            }
        }

        if self.cells.is_empty() {
            return;
        }

        let clamped_frac = best_frac.clamp(0.0, 1.0);
        let eff_end = start_c + (end_c - start_c) * clamped_frac;
        let sweep_mins = start_c.min(eff_end) - half_ext;
        let sweep_maxs = start_c.max(eff_end) + half_ext;

        if let (Some(cx0), Some(cx1), Some(cy0), Some(cy1)) = (
            world_to_entity_cell(sweep_mins.x),
            world_to_entity_cell(sweep_maxs.x),
            world_to_entity_cell(sweep_mins.y),
            world_to_entity_cell(sweep_maxs.y),
        ) && (cx1 - cx0) <= MAX_ENTITY_DDA_SPAN
            && (cy1 - cy0) <= MAX_ENTITY_DDA_SPAN
        {
            if cx0 == cx1 && cy0 == cy1 {
                let bucket = entity_grid_bucket(cx0, cy0);
                for &raw_id in &self.cells[bucket] {
                    if let Some(entry) = self
                        .slots
                        .get(usize::from(raw_id))
                        .and_then(Option::as_ref)
                        && entry.entity.linked
                    {
                        best_frac = visit(entry);
                        if best_frac < 0.0 {
                            return;
                        }
                    }
                }
                return;
            }

            let cols = (cx1 - cx0 + 1) as usize;
            let rows = (cy1 - cy0 + 1) as usize;
            let origin_x = (cx0 as f32) * ENTITY_GRID_CELL_SIZE;
            let origin_y = (cy0 as f32) * ENTITY_GRID_CELL_SIZE;

            ENTITY_QUERY_MARKS.with_borrow_mut(|marks| {
                let stamp = marks.begin(self.slots.len());
                dda_traverse_2d(
                    origin_x,
                    origin_y,
                    ENTITY_GRID_INV_CELL_SIZE,
                    ENTITY_GRID_INV_CELL_SIZE,
                    cols,
                    rows,
                    start_c.x,
                    start_c.y,
                    end_c.x,
                    end_c.y,
                    half_ext.x,
                    half_ext.y,
                    best_frac,
                    |lc, lr| {
                        let bucket = entity_grid_bucket(cx0 + lc as i64, cy0 + lr as i64);
                        for &raw_id in &self.cells[bucket] {
                            let idx = usize::from(raw_id);
                            if !marks.mark(idx, stamp) {
                                continue;
                            }
                            if let Some(entry) = self.slots.get(idx).and_then(Option::as_ref)
                                && entry.entity.linked
                            {
                                best_frac = visit(entry);
                                if best_frac < 0.0 {
                                    return -1.0;
                                }
                            }
                        }
                        best_frac
                    },
                );
            });
            return;
        }

        // Fallback for astronomical or non-finite sweeps: scan grid-resident slots once.
        for entry in self.slots.iter().flatten() {
            if entry.rect == EntityCellRect::Large || !entry.entity.linked {
                continue;
            }
            best_frac = visit(entry);
            if best_frac < 0.0 {
                return;
            }
        }
    }
}

#[inline]
fn aabb_overlaps(a_mins: Vec3, a_maxs: Vec3, b_mins: Vec3, b_maxs: Vec3) -> bool {
    !(a_mins.x > b_maxs.x
        || a_mins.y > b_maxs.y
        || a_mins.z > b_maxs.z
        || a_maxs.x < b_mins.x
        || a_maxs.y < b_mins.y
        || a_maxs.z < b_mins.z)
}

#[inline]
fn point_in_aabb(point: Vec3, mins: Vec3, maxs: Vec3) -> bool {
    (mins.x..=maxs.x).contains(&point.x)
        && (mins.y..=maxs.y).contains(&point.y)
        && (mins.z..=maxs.z).contains(&point.z)
}
