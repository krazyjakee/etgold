//! Server-side and generic collision world abstraction ([`CollisionWorld`]) plus the IBSP v47
//! implementation ([`IbspCollisionWorld`]).
//!
//! All spatial coordinates remain in native id Tech 3 **right-handed Z-up `f32`** (`glam::Vec3`).

use std::cell::RefCell;

use etgold_bsp::{BspMap, BspPlane};
use glam::Vec3;

use crate::clipmap::{ClipMap, TraceResult};
use crate::contents::ENTITYNUM_NONE;
use crate::pmove::PmoveWorld;

/// Maximum byte length of the area visibility bitmask (`MAX_MAP_AREA_BYTES` in id Tech 3).
pub const MAX_MAP_AREA_BYTES: usize = 32;

/// Maximum number of distinct BSP areas supported for area-portal flood fill
/// (`MAX_MAP_AREA_BYTES * 8 = 256`).
pub const MAX_AREA_PORTALS: usize = 256;

/// Maximum entity slot index accepted by [`IbspCollisionWorld`] and [`EgwCollisionWorld`].
///
/// Covers vanilla W:ET (`MAX_GENTITIES = 1024`), large-scale Native matches (`4096` entities),
/// and vehicle/prefab slots while bounding dense slot storage against untrusted entity numbers.
pub const MAX_LINKED_ENTITY_INDEX: usize = 8192;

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

/// Dynamic entity collider registered in a [`CollisionWorld`] (`svEntity_t` / `entityShared_t`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LinkedEntity {
    /// Entity slot number (`0..MAX_GENTITIES`).
    pub entity_num: i32,
    /// Current world-space origin in native Z-up Quake units.
    pub origin: Vec3,
    /// Current Euler angles `[pitch, yaw, roll]` in degrees.
    pub angles_deg: Vec3,
    /// Local bounding box minimum relative to `origin`.
    pub mins: Vec3,
    /// Local bounding box maximum relative to `origin`.
    pub maxs: Vec3,
    /// Conservative world-space AABB minimum (`r.absmin`).
    pub abs_mins: Vec3,
    /// Conservative world-space AABB maximum (`r.absmax`).
    pub abs_maxs: Vec3,
    /// Combined `CONTENTS_*` flags for this entity (`r.contents`).
    pub contents: u32,
    /// Inline BSP brush submodel index (`*1`, `*2`, ...), or `None` for an axial temp box.
    pub inline_model: Option<usize>,
    /// Owning entity number for projectile/owner trace filtering, or [`ENTITYNUM_NONE`].
    pub owner_num: i32,
    /// Whether this entity is currently linked into spatial queries.
    pub linked: bool,
}

impl LinkedEntity {
    /// Construct a linked entity and compute conservative world-space bounds (`abs_mins`,
    /// `abs_maxs`) from `origin`, `angles_deg`, `mins`, and `maxs`.
    ///
    /// Matches id Tech 3 `SV_LinkEntity`: expands to the bounding-sphere radius
    /// (`RadiusFromBounds`) when `angles_deg` is non-zero, and adds a `1.0`-unit pad on all sides
    /// so epsilon-clipped traces never miss an adjacent entity.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn with_world_bounds(
        entity_num: i32,
        origin: Vec3,
        angles_deg: Vec3,
        mins: Vec3,
        maxs: Vec3,
        contents: u32,
        inline_model: Option<usize>,
        owner_num: i32,
    ) -> Self {
        let (abs_mins, abs_maxs) = compute_world_bounds(origin, angles_deg, mins, maxs);
        Self {
            entity_num,
            origin,
            angles_deg,
            mins,
            maxs,
            abs_mins,
            abs_maxs,
            contents,
            inline_model,
            owner_num,
            linked: true,
        }
    }
}

/// Compute conservative world-space AABB `(abs_mins, abs_maxs)` matching `SV_LinkEntity`.
fn compute_world_bounds(origin: Vec3, angles_deg: Vec3, mins: Vec3, maxs: Vec3) -> (Vec3, Vec3) {
    let lo = mins.min(maxs);
    let hi = mins.max(maxs);
    let (base_min, base_max) = if angles_deg != Vec3::ZERO {
        let radius = lo.abs().max(hi.abs()).length();
        let ext = Vec3::splat(radius);
        (origin - ext, origin + ext)
    } else {
        (origin + lo, origin + hi)
    };
    (base_min - Vec3::ONE, base_max + Vec3::ONE)
}

/// Abstract collision, visibility (PVS), area-portal, and linked-entity spatial query world
/// matching the id Tech 3 / W:ET `CM_*` and `SV_*` collision surface.
pub trait CollisionWorld: Send + Sync {
    /// Sweep an axial bounding box `[mins, maxs]` from `start` to `end` against `model_idx`
    /// (`0` = worldspawn, `1..` = inline brush submodels) filtering by `content_mask`.
    fn box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
    ) -> TraceResult;

    /// Sweep the upright capsule fitted to `[mins, maxs]` from `start` to `end` against
    /// `model_idx` filtering by `content_mask`.
    fn capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
    ) -> TraceResult;

    /// Sweep an axial bounding box `[mins, maxs]` against a translated and rotated model.
    #[allow(clippy::too_many_arguments)]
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
    ) -> TraceResult;

    /// Sweep the capsule fitted to `[mins, maxs]` against a translated and rotated model.
    #[allow(clippy::too_many_arguments)]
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
    ) -> TraceResult;

    /// Return the combined `CONTENTS_*` flags at `point` inside `model_idx`.
    fn point_contents(&self, point: Vec3, model_idx: usize) -> u32;

    /// Return the combined `CONTENTS_*` flags at `point` inside a translated & rotated model.
    fn transformed_point_contents(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> u32;

    /// Total number of BSP models (`*0` worldspawn plus `*1`, `*2`, ... inline submodels).
    fn num_inline_models(&self) -> usize;

    /// Local-space AABB `(mins, maxs)` for `model_idx`, if present.
    fn inline_model_bounds(&self, model_idx: usize) -> Option<(Vec3, Vec3)>;

    /// Raw BSP entity definition text (Lump 0).
    fn entity_string(&self) -> &str;

    /// BSP leaf index containing `point` (`CM_PointLeafnum`).
    fn point_leafnum(&self, point: Vec3) -> usize;

    /// BSP leaf indices overlapped by `[mins, maxs]`, capped at `max_leaves` (`CM_BoxLeafnums`).
    fn box_leafnums(&self, mins: Vec3, maxs: Vec3, max_leaves: usize) -> Vec<usize>;

    /// PVS visibility cluster index for `leaf_num`, or `-1` if solid / out of bounds.
    fn leaf_cluster(&self, leaf_num: usize) -> i32;

    /// Area-portal area index for `leaf_num`, or `-1` if unassigned / out of bounds.
    fn leaf_area(&self, leaf_num: usize) -> i32;

    /// Number of PVS clusters stored in the map (`0` when unvised).
    fn num_clusters(&self) -> usize;

    /// Returns `true` if `p2` is potentially visible from `p1`, respecting both PVS and open
    /// area portals (`SV_inPVS`).
    fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool;

    /// Returns `true` if `p2` is potentially visible from `p1` according to PVS alone, ignoring
    /// closed area portals (`SV_inPVSIgnorePortals`).
    fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool;

    /// Raw PVS bitvector slice for `cluster`, or `None` if unvised or out of bounds.
    fn cluster_pvs(&self, cluster: i32) -> Option<&[u8]>;

    /// Open or close an area portal connecting `area1` and `area2` (reference-counted) and
    /// recompute connected area components (`CM_AdjustAreaPortalState`).
    fn adjust_area_portal_state(&mut self, area1: i32, area2: i32, open: bool);

    /// Returns `true` if `area1` and `area2` are valid and currently connected through open
    /// area portals (`CM_AreasConnected`).
    fn areas_connected(&self, area1: i32, area2: i32) -> bool;

    /// Write the area visibility bitmask for `area` into `out` and return the number of bytes
    /// written (`<= MAX_MAP_AREA_BYTES`).
    ///
    /// Uses the inverted id Tech 3 wire `areamask` convention: bit `i` is `0` when area `i` is
    /// connected (visible) and `1` when area `i` is NOT connected (occluded). Negative or
    /// out-of-range `area` values fill the output with `0x00` (all areas visible).
    fn write_area_bits(&self, area: i32, out: &mut [u8]) -> usize;

    /// Insert or update a dynamic entity in the spatial query table (`SV_LinkEntity`).
    fn link_entity(&mut self, entity: LinkedEntity);

    /// Remove a dynamic entity from the spatial query table (`SV_UnlinkEntity`).
    fn unlink_entity(&mut self, entity_num: i32);

    /// Return entity numbers (in deterministic ascending order) whose `abs_mins..=abs_maxs`
    /// overlap `[mins, maxs]`, capped at `max_count` (`SV_AreaEntities`).
    fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32>;

    /// Populate `out` with entity numbers (in deterministic ascending order) whose
    /// `abs_mins..=abs_maxs` overlap `[mins, maxs]`, capped at `max_count` (`SV_AreaEntities`).
    ///
    /// Clears `out` before writing so callers can reuse a scratch buffer across queries without
    /// per-call heap allocations.
    fn entities_in_box_into(&self, mins: Vec3, maxs: Vec3, out: &mut Vec<i32>, max_count: usize) {
        out.clear();
        if max_count == 0 {
            return;
        }
        out.extend(self.entities_in_box(mins, maxs, max_count));
    }

    /// Sweep a box or capsule against the static world (`*0`) and all matching linked entities,
    /// honoring `pass_entity_num` and `owner_num` exclusions (`SV_Trace`).
    #[allow(clippy::too_many_arguments)]
    fn trace_world_and_entities(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        pass_entity_num: i32,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult;

    /// Return combined `CONTENTS_*` flags at `point` from the static world and all linked
    /// entities except `pass_entity_num` (`SV_PointContents`).
    fn point_contents_world_and_entities(&self, point: Vec3, pass_entity_num: i32) -> u32;
}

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
struct LinkedEntityEntry {
    entity: LinkedEntity,
    rect: EntityCellRect,
}

/// Thread-local generation-stamped dedup table for [`LinkedEntityIndex`] spatial queries.
struct EntityQueryMarks {
    marks: Vec<u32>,
    stamp: u32,
}

impl EntityQueryMarks {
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

thread_local! {
    static ENTITY_QUERY_MARKS: RefCell<EntityQueryMarks> =
        const { RefCell::new(EntityQueryMarks::new()) };
}

/// Dense `O(1)` linked-entity table paired with an incrementally maintained 2D loose spatial grid.
///
/// Shared by both [`IbspCollisionWorld`] and [`crate::egw_collision::EgwCollisionWorld`].
#[derive(Debug, Clone, Default)]
pub(crate) struct LinkedEntityIndex {
    slots: Vec<Option<LinkedEntityEntry>>,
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
        if let Some(existing) = &mut self.slots[idx] {
            if existing.rect == rect {
                existing.entity = entity;
                return;
            }
            let old_rect = existing.rect;
            existing.entity = entity;
            existing.rect = rect;
            self.remove_from_rect(idx as u16, old_rect);
            self.insert_into_rect(idx as u16, rect);
        } else {
            self.slots[idx] = Some(LinkedEntityEntry { entity, rect });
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
    pub(crate) fn for_each_at_point(&self, point: Vec3, mut visit: impl FnMut(&LinkedEntity)) {
        if self.linked_count == 0 {
            return;
        }
        for &raw_id in &self.large_entities {
            if let Some(entry) = self.slots.get(usize::from(raw_id)).and_then(Option::as_ref) {
                let ent = &entry.entity;
                if ent.linked && point_in_aabb(point, ent.abs_mins, ent.abs_maxs) {
                    visit(ent);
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
                        visit(ent);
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
        mut visit: impl FnMut(&LinkedEntity) -> f32,
    ) {
        if self.linked_count == 0 || initial_frac < 0.0 {
            return;
        }
        let mut best_frac = initial_frac;

        for &raw_id in &self.large_entities {
            if let Some(entry) = self.slots.get(usize::from(raw_id)).and_then(Option::as_ref) {
                let ent = &entry.entity;
                if ent.linked {
                    best_frac = visit(ent);
                    if best_frac < 0.0 {
                        return;
                    }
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
                            if let Some(entry) = self.slots.get(idx).and_then(Option::as_ref) {
                                let ent = &entry.entity;
                                if ent.linked {
                                    best_frac = visit(ent);
                                    if best_frac < 0.0 {
                                        return -1.0;
                                    }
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
            best_frac = visit(&entry.entity);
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

/// Internal BSP node for leaf and box-leaf traversal.
#[derive(Debug, Clone, Copy)]
struct VisNode {
    plane_num: Option<usize>,
    children: [i32; 2],
}

/// Leaf visibility and area metadata (`cLeaf_t` cluster/area fields).
#[derive(Debug, Clone, Copy, Default)]
struct VisLeaf {
    cluster: i32,
    area: i32,
}

/// Concrete IBSP v47 [`CollisionWorld`] combining a static [`ClipMap`], BSP leaf/PVS tables,
/// reference-counted area-portal connectivity, raw entity string, and linked dynamic entities.
#[derive(Debug, Clone)]
pub struct IbspCollisionWorld {
    clipmap: ClipMap,
    planes: Vec<BspPlane>,
    nodes: Vec<VisNode>,
    leaves: Vec<VisLeaf>,
    num_clusters: usize,
    cluster_bytes: usize,
    vis_bytes: Option<Vec<u8>>,
    num_areas: usize,
    area_portals: Vec<i32>,
    area_flood_num: Vec<i32>,
    entity_string: String,
    entities: LinkedEntityIndex,
}

impl IbspCollisionWorld {
    /// Construct an empty [`IbspCollisionWorld`] with no geometry, leaves, PVS, or entities.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            clipmap: ClipMap::empty(),
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            num_clusters: 0,
            cluster_bytes: 0,
            vis_bytes: None,
            num_areas: 0,
            area_portals: Vec::new(),
            area_flood_num: Vec::new(),
            entity_string: String::new(),
            entities: LinkedEntityIndex::new(),
        }
    }

    /// Build an [`IbspCollisionWorld`] from a parsed IBSP v47 [`BspMap`] and its raw Lump 0
    /// entity text using standard ET:Legacy patch-plane deduplication.
    #[must_use]
    pub fn from_bsp(bsp: &BspMap, entity_string: impl Into<String>) -> Self {
        Self::from_bsp_with_patch_mode(bsp, entity_string, false)
    }

    /// Build an [`IbspCollisionWorld`] from a parsed IBSP v47 [`BspMap`], raw Lump 0 entity text,
    /// and explicit `vanilla_patch_planes` mode (matching `cm_optimizePatchPlanes`).
    #[must_use]
    pub fn from_bsp_with_patch_mode(
        bsp: &BspMap,
        entity_string: impl Into<String>,
        vanilla_patch_planes: bool,
    ) -> Self {
        let clipmap = ClipMap::from_bsp_for_server(bsp, vanilla_patch_planes);
        let planes = bsp.planes.clone();
        let nodes = bsp
            .nodes
            .iter()
            .map(|n| VisNode {
                plane_num: usize::try_from(n.plane).ok(),
                children: n.children,
            })
            .collect();
        let leaves: Vec<VisLeaf> = bsp
            .leaves
            .iter()
            .map(|l| VisLeaf {
                cluster: l.cluster,
                area: l.area,
            })
            .collect();

        let (num_clusters, cluster_bytes, vis_bytes) = if !bsp.vis_data.is_empty() {
            let nv = usize::try_from(bsp.vis_data.num_vecs).unwrap_or(0);
            let vs = usize::try_from(bsp.vis_data.vec_size).unwrap_or(0);
            if let Some(required) = nv.checked_mul(vs)
                && required <= bsp.vis_data.vecs.len()
            {
                (nv, vs, Some(bsp.vis_data.vecs[..required].to_vec()))
            } else if let Some(safe_rows) = bsp.vis_data.vecs.len().checked_div(vs) {
                let safe_len = safe_rows.saturating_mul(vs);
                if safe_rows > 0 && safe_len > 0 {
                    (safe_rows, vs, Some(bsp.vis_data.vecs[..safe_len].to_vec()))
                } else {
                    (0, 0, None)
                }
            } else {
                (0, 0, None)
            }
        } else {
            (0, 0, None)
        };

        // Clamp area count to `MAX_AREA_PORTALS` so corrupt/untrusted BSPs cannot OOM.
        let num_areas = leaves
            .iter()
            .filter_map(|l| usize::try_from(l.area).ok())
            .map(|a| a.saturating_add(1))
            .max()
            .unwrap_or(0)
            .min(MAX_AREA_PORTALS);

        let mut world = Self {
            clipmap,
            planes,
            nodes,
            leaves,
            num_clusters,
            cluster_bytes,
            vis_bytes,
            num_areas,
            area_portals: vec![0; num_areas * num_areas],
            area_flood_num: vec![0; num_areas],
            entity_string: entity_string.into(),
            entities: LinkedEntityIndex::new(),
        };
        world.flood_area_connections();
        world
    }

    /// Borrow the underlying static [`ClipMap`].
    #[must_use]
    pub fn clipmap(&self) -> &ClipMap {
        &self.clipmap
    }

    /// Look up a currently linked dynamic entity by entity number.
    #[must_use]
    pub fn linked_entity(&self, entity_num: i32) -> Option<&LinkedEntity> {
        self.entities.get(entity_num)
    }

    /// Recompute connected area component IDs via iterative flood fill (`CM_FloodAreaConnections`).
    fn flood_area_connections(&mut self) {
        self.area_flood_num.fill(0);
        let mut flood_num = 0_i32;
        let mut stack: Vec<usize> = Vec::with_capacity(self.num_areas.min(64));

        for start in 0..self.num_areas {
            if self.area_flood_num[start] != 0 {
                continue;
            }
            flood_num += 1;
            self.area_flood_num[start] = flood_num;
            stack.clear();
            stack.push(start);

            while let Some(area) = stack.pop() {
                let row_start = area * self.num_areas;
                let row = &self.area_portals[row_start..row_start + self.num_areas];
                for (neighbor, &portal_count) in row.iter().enumerate() {
                    if portal_count > 0 && self.area_flood_num[neighbor] == 0 {
                        self.area_flood_num[neighbor] = flood_num;
                        stack.push(neighbor);
                    }
                }
            }
        }
    }

    /// Test whether `cluster2` is visible from `cluster1` according to PVS alone.
    fn clusters_in_pvs(&self, cluster1: i32, cluster2: i32) -> bool {
        if self.vis_bytes.is_none() {
            return true;
        }
        let Some(mask) = self.cluster_pvs(cluster1) else {
            return false;
        };
        let Ok(c2) = usize::try_from(cluster2) else {
            return false;
        };
        mask.get(c2 >> 3)
            .is_some_and(|&byte| (byte & (1_u8 << (c2 & 7))) != 0)
    }
}

impl CollisionWorld for IbspCollisionWorld {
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

    #[allow(clippy::too_many_arguments)]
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

    #[allow(clippy::too_many_arguments)]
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
        &self.entity_string
    }

    fn point_leafnum(&self, point: Vec3) -> usize {
        if self.nodes.is_empty() || self.leaves.is_empty() {
            return 0;
        }

        let mut index: i32 = 0;
        for _ in 0..=self.nodes.len() {
            if index < 0 {
                let leaf_idx = (!index) as usize;
                return if leaf_idx < self.leaves.len() {
                    leaf_idx
                } else {
                    0
                };
            }

            let Some(node) = self.nodes.get(index as usize) else {
                return 0;
            };
            let Some(plane) = node.plane_num.and_then(|p| self.planes.get(p)) else {
                return 0;
            };

            let dist = plane.signed_distance(point);
            index = if dist >= 0.0 {
                node.children[0]
            } else {
                node.children[1]
            };
        }

        0
    }

    fn box_leafnums(&self, mins: Vec3, maxs: Vec3, max_leaves: usize) -> Vec<usize> {
        if max_leaves == 0 || self.nodes.is_empty() || self.leaves.is_empty() {
            return Vec::new();
        }
        let lo = mins.min(maxs);
        let hi = mins.max(maxs);
        let mut out = Vec::with_capacity(max_leaves.min(self.leaves.len()).min(256));

        let mut stack_buf = [0_i32; 64];
        let mut stack_len = 1_usize;
        let mut overflow: Vec<i32> = Vec::new();
        let mut budget = (self.nodes.len() + self.leaves.len()).saturating_mul(2);

        while let Some(index) = overflow.pop().or_else(|| {
            if stack_len > 0 {
                stack_len -= 1;
                Some(stack_buf[stack_len])
            } else {
                None
            }
        }) {
            if budget == 0 || out.len() >= max_leaves {
                break;
            }
            budget -= 1;

            if index < 0 {
                let leaf_idx = (!index) as usize;
                if leaf_idx < self.leaves.len() {
                    out.push(leaf_idx);
                }
                continue;
            }

            let Some(node) = self.nodes.get(index as usize) else {
                continue;
            };
            let Some(plane) = node.plane_num.and_then(|p| self.planes.get(p)) else {
                continue;
            };

            let pos = plane.normal.cmpge(Vec3::ZERO);
            let far = Vec3::select(pos, hi, lo);
            let near = Vec3::select(pos, lo, hi);

            // Push back child first so front child is popped first (matching `CM_BoxLeafnums_r`).
            if plane.signed_distance(near) < 0.0 {
                if overflow.is_empty() && stack_len < stack_buf.len() {
                    stack_buf[stack_len] = node.children[1];
                    stack_len += 1;
                } else {
                    overflow.push(node.children[1]);
                }
            }
            if plane.signed_distance(far) >= 0.0 {
                if overflow.is_empty() && stack_len < stack_buf.len() {
                    stack_buf[stack_len] = node.children[0];
                    stack_len += 1;
                } else {
                    overflow.push(node.children[0]);
                }
            }
        }

        out
    }

    fn leaf_cluster(&self, leaf_num: usize) -> i32 {
        self.leaves.get(leaf_num).map_or(-1, |leaf| leaf.cluster)
    }

    fn leaf_area(&self, leaf_num: usize) -> i32 {
        self.leaves.get(leaf_num).map_or(-1, |leaf| leaf.area)
    }

    fn num_clusters(&self) -> usize {
        self.num_clusters
    }

    fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool {
        let leaf1 = self.point_leafnum(p1);
        let leaf2 = self.point_leafnum(p2);
        let c1 = self.leaf_cluster(leaf1);
        let c2 = self.leaf_cluster(leaf2);
        if !self.clusters_in_pvs(c1, c2) {
            return false;
        }
        let area1 = self.leaf_area(leaf1);
        let area2 = self.leaf_area(leaf2);
        self.areas_connected(area1, area2)
    }

    fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool {
        let c1 = self.leaf_cluster(self.point_leafnum(p1));
        let c2 = self.leaf_cluster(self.point_leafnum(p2));
        self.clusters_in_pvs(c1, c2)
    }

    fn cluster_pvs(&self, cluster: i32) -> Option<&[u8]> {
        let vis = self.vis_bytes.as_deref()?;
        let c = usize::try_from(cluster).ok()?;
        if c >= self.num_clusters || self.cluster_bytes == 0 {
            return None;
        }
        let start = c.checked_mul(self.cluster_bytes)?;
        let end = start.checked_add(self.cluster_bytes)?;
        vis.get(start..end)
    }

    fn adjust_area_portal_state(&mut self, area1: i32, area2: i32, open: bool) {
        let (Ok(a1), Ok(a2)) = (usize::try_from(area1), usize::try_from(area2)) else {
            return;
        };
        if a1 >= self.num_areas || a2 >= self.num_areas || a1 == a2 {
            return;
        }

        let idx12 = a1 * self.num_areas + a2;
        let idx21 = a2 * self.num_areas + a1;
        if open {
            self.area_portals[idx12] = self.area_portals[idx12].saturating_add(1);
            self.area_portals[idx21] = self.area_portals[idx21].saturating_add(1);
        } else {
            self.area_portals[idx12] = self.area_portals[idx12].saturating_sub(1).max(0);
            self.area_portals[idx21] = self.area_portals[idx21].saturating_sub(1).max(0);
        }
        self.flood_area_connections();
    }

    fn areas_connected(&self, area1: i32, area2: i32) -> bool {
        let (Ok(a1), Ok(a2)) = (usize::try_from(area1), usize::try_from(area2)) else {
            return false;
        };
        if a1 >= self.num_areas || a2 >= self.num_areas {
            return false;
        }
        self.area_flood_num[a1] == self.area_flood_num[a2]
    }

    fn write_area_bits(&self, area: i32, out: &mut [u8]) -> usize {
        let bytes = self
            .num_areas
            .div_ceil(8)
            .min(MAX_MAP_AREA_BYTES)
            .min(out.len());
        if bytes == 0 {
            return 0;
        }

        let Ok(area_idx) = usize::try_from(area) else {
            out[..bytes].fill(0x00);
            return bytes;
        };
        if area_idx >= self.num_areas {
            out[..bytes].fill(0x00);
            return bytes;
        }

        // Inverted id Tech 3 `areamask`: bit `i` is `1` when NOT connected, `0` when visible.
        out[..bytes].fill(0xFF);
        let flood_num = self.area_flood_num[area_idx];
        let max_area = (bytes * 8).min(self.num_areas);
        for (i, &other_flood) in self.area_flood_num[..max_area].iter().enumerate() {
            if other_flood == flood_num {
                out[i >> 3] &= !(1_u8 << (i & 7));
            }
        }
        bytes
    }

    fn link_entity(&mut self, entity: LinkedEntity) {
        self.entities.link(entity);
    }

    fn unlink_entity(&mut self, entity_num: i32) {
        self.entities.unlink(entity_num);
    }

    fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32> {
        let mut out = Vec::new();
        self.entities_in_box_into(mins, maxs, &mut out, max_count);
        out
    }

    fn entities_in_box_into(&self, mins: Vec3, maxs: Vec3, out: &mut Vec<i32>, max_count: usize) {
        self.entities.query_box_into(mins, maxs, out, max_count);
    }

    #[allow(clippy::too_many_arguments)]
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
        let mut best = if capsule {
            self.clipmap
                .capsule_trace(start, end, mins, maxs, 0, content_mask)
        } else {
            self.clipmap
                .box_trace(start, end, mins, maxs, 0, content_mask)
        };
        if best.all_solid || best.fraction == 0.0 || self.entities.is_empty() || content_mask == 0 {
            return best;
        }

        let pass_owner_num = if pass_entity_num != ENTITYNUM_NONE {
            self.entities
                .get(pass_entity_num)
                .map_or(ENTITYNUM_NONE, |e| e.owner_num)
        } else {
            ENTITYNUM_NONE
        };

        // Conservative world-space sweep AABB enclosing the traced box/capsule plus padding.
        let offset = (mins + maxs) * 0.5;
        let sym_mins = mins - offset;
        let sym_maxs = maxs - offset;
        let radius = sym_maxs.x.min(sym_maxs.z);
        let half_ext = sym_mins
            .abs()
            .max(sym_maxs.abs())
            .max(Vec3::new(radius, radius, sym_maxs.z))
            + Vec3::splat(2.0);
        let start_c = start + offset;
        let end_c = end + offset;
        let trace_mins = start_c.min(end_c) - half_ext;
        let trace_maxs = start_c.max(end_c) + half_ext;

        self.entities
            .for_each_in_sweep(start_c, end_c, half_ext, best.fraction, |ent| {
                if (ent.contents & content_mask) == 0 {
                    return best.fraction;
                }
                if pass_entity_num != ENTITYNUM_NONE {
                    if ent.entity_num == pass_entity_num || ent.owner_num == pass_entity_num {
                        return best.fraction;
                    }
                    if pass_owner_num != ENTITYNUM_NONE
                        && (ent.entity_num == pass_owner_num || ent.owner_num == pass_owner_num)
                    {
                        return best.fraction;
                    }
                }

                if trace_maxs.x < ent.abs_mins.x
                    || trace_mins.x > ent.abs_maxs.x
                    || trace_maxs.y < ent.abs_mins.y
                    || trace_mins.y > ent.abs_maxs.y
                    || trace_maxs.z < ent.abs_mins.z
                    || trace_mins.z > ent.abs_maxs.z
                {
                    return best.fraction;
                }

                let mut candidate = if let Some(model_idx) = ent.inline_model {
                    // When an inline bmodel's `contents` was overridden by game logic (e.g.
                    // `CONTENTS_TRIGGER` on a `textures/common/trigger` brush whose BSP shader
                    // only has `CONTENTS_SOLID | CONTENTS_TRANSLUCENT`), trace with `u32::MAX`
                    // after the entity-level `(ent.contents & content_mask)` gate.
                    let bmodel_mask = if ent.contents == u32::MAX {
                        content_mask
                    } else {
                        u32::MAX
                    };
                    let mut tr = if capsule {
                        self.clipmap.transformed_capsule_trace(
                            start,
                            end,
                            mins,
                            maxs,
                            model_idx,
                            bmodel_mask,
                            ent.origin,
                            ent.angles_deg,
                        )
                    } else {
                        self.clipmap.transformed_box_trace(
                            start,
                            end,
                            mins,
                            maxs,
                            model_idx,
                            bmodel_mask,
                            ent.origin,
                            ent.angles_deg,
                        )
                    };
                    if ent.contents != u32::MAX && (tr.fraction < 1.0 || tr.all_solid) {
                        tr.contents = ent.contents;
                    }
                    tr
                } else if capsule {
                    ClipMap::trace_temp_box_capsule(
                        start,
                        end,
                        mins,
                        maxs,
                        ent.origin,
                        ent.mins,
                        ent.maxs,
                        ent.contents,
                    )
                } else {
                    ClipMap::trace_temp_box(
                        start,
                        end,
                        mins,
                        maxs,
                        ent.origin,
                        ent.mins,
                        ent.maxs,
                        ent.contents,
                    )
                };

                if candidate.all_solid {
                    candidate.start_solid = true;
                    candidate.entity_num = ent.entity_num;
                    best = candidate;
                    return -1.0;
                }
                if candidate.start_solid {
                    best.start_solid = true;
                }
                if candidate.fraction < best.fraction {
                    let old_start_solid = best.start_solid;
                    candidate.entity_num = ent.entity_num;
                    best = candidate;
                    best.start_solid |= old_start_solid;
                }
                best.fraction
            });

        best
    }

    fn point_contents_world_and_entities(&self, point: Vec3, pass_entity_num: i32) -> u32 {
        let mut contents = self.clipmap.point_contents(point, 0);
        if self.entities.is_empty() {
            return contents;
        }

        self.entities.for_each_at_point(point, |ent| {
            if pass_entity_num != ENTITYNUM_NONE && ent.entity_num == pass_entity_num {
                return;
            }
            if let Some(model_idx) = ent.inline_model {
                contents |= self.clipmap.transformed_point_contents(
                    point,
                    model_idx,
                    ent.origin,
                    ent.angles_deg,
                );
            } else if ent.contents != 0 {
                let wmin = ent.origin + ent.mins;
                let wmax = ent.origin + ent.maxs;
                if point.x >= wmin.x
                    && point.x <= wmax.x
                    && point.y >= wmin.y
                    && point.y <= wmax.y
                    && point.z >= wmin.z
                    && point.z <= wmax.z
                {
                    contents |= ent.contents;
                }
            }
        });

        contents
    }
}

impl PmoveWorld for IbspCollisionWorld {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.clipmap
            .capsule_trace(start, end, mins, maxs, 0, content_mask)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        self.clipmap.point_contents(point, 0)
    }
}

#[cfg(test)]
mod tests {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspMap, BspModel,
        BspNode, BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };
    use glam::Vec3;

    use super::{
        CollisionWorld, IbspCollisionWorld, LinkedEntity, MAX_AREA_PORTALS, MAX_MAP_AREA_BYTES,
    };
    use crate::contents::{
        CONTENTS_BODY, CONTENTS_SOLID, CONTENTS_WATER, ENTITYNUM_NONE, ENTITYNUM_WORLD, MASK_SHOT,
        MASK_SOLID,
    };
    use crate::pmove::PmoveWorld;

    fn make_axial_box_brush(
        planes: &mut Vec<BspPlane>,
        brush_sides: &mut Vec<BspBrushSide>,
        brushes: &mut Vec<BspBrush>,
        mins: Vec3,
        maxs: Vec3,
        shader_num: i32,
    ) -> i32 {
        let first_side = brush_sides.len() as i32;
        let faces = [
            (Vec3::X, maxs.x),
            (-Vec3::X, -mins.x),
            (Vec3::Y, maxs.y),
            (-Vec3::Y, -mins.y),
            (Vec3::Z, maxs.z),
            (-Vec3::Z, -mins.z),
        ];
        for (normal, dist) in faces {
            let plane_num = planes.len() as i32;
            planes.push(BspPlane { normal, dist });
            brush_sides.push(BspBrushSide {
                plane_num,
                shader_num,
            });
        }
        let brush_idx = brushes.len() as i32;
        brushes.push(BspBrush {
            first_side,
            num_sides: 6,
            shader_num,
        });
        brush_idx
    }

    /// Build a synthetic 3-leaf BSP split by `x = 0` and `x = 100`:
    /// - Leaf 0 (`x < 0`): cluster 0, area 0
    /// - Leaf 1 (`0 <= x < 100`): cluster 1, area 1
    /// - Leaf 2 (`x >= 100`): cluster 2, area 2
    ///
    /// Includes a solid world floor brush (`z in [-64, 0]`) and inline model `*1` (`[-16, -8, -8]`
    /// to `[16, 8, 8]`, solid) plus inline model `*2` (`[-10, -10, -10]` to `[10, 10, 10]`, water).
    fn make_three_area_bsp(vis_data: BspVisData) -> BspMap {
        let shaders = vec![
            BspShader {
                name: "textures/test/solid".to_owned(),
                surface_flags: 0,
                content_flags: CONTENTS_SOLID as i32,
            },
            BspShader {
                name: "textures/test/water".to_owned(),
                surface_flags: 0,
                content_flags: CONTENTS_WATER as i32,
            },
        ];

        // Plane 0: x = 0, Plane 1: x = 100
        let mut planes = vec![
            BspPlane {
                normal: Vec3::X,
                dist: 0.0,
            },
            BspPlane {
                normal: Vec3::X,
                dist: 100.0,
            },
        ];
        let mut brush_sides = Vec::new();
        let mut brushes = Vec::new();

        // World brush 0: solid floor z in [-64, 0].
        let floor_brush = make_axial_box_brush(
            &mut planes,
            &mut brush_sides,
            &mut brushes,
            Vec3::new(-512.0, -512.0, -64.0),
            Vec3::new(512.0, 512.0, 0.0),
            0,
        );

        // Inline model *1: asymmetric box (32x16x16) to make 90-degree rotation observable.
        let door_mins = Vec3::new(-16.0, -8.0, -8.0);
        let door_maxs = Vec3::new(16.0, 8.0, 8.0);
        let door_brush = make_axial_box_brush(
            &mut planes,
            &mut brush_sides,
            &mut brushes,
            door_mins,
            door_maxs,
            0,
        );

        // Inline model *2: water volume.
        let water_mins = Vec3::new(-10.0, -10.0, -10.0);
        let water_maxs = Vec3::new(10.0, 10.0, 10.0);
        let water_brush = make_axial_box_brush(
            &mut planes,
            &mut brush_sides,
            &mut brushes,
            water_mins,
            water_maxs,
            1,
        );

        // Node 0: x >= 0 -> Node 1, x < 0 -> Leaf 0 (!0 = -1)
        // Node 1: x >= 100 -> Leaf 2 (!2 = -3), x < 100 -> Leaf 1 (!1 = -2)
        let nodes = vec![
            BspNode {
                plane: 0,
                children: [1, -1],
                mins: [-512, -512, -512],
                maxs: [512, 512, 512],
            },
            BspNode {
                plane: 1,
                children: [-3, -2],
                mins: [0, -512, -512],
                maxs: [512, 512, 512],
            },
        ];

        let leaf_brushes = vec![floor_brush];
        let leaves = vec![
            BspLeaf {
                cluster: 0,
                area: 0,
                mins: [-512, -512, -512],
                maxs: [0, 512, 512],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: 1,
            },
            BspLeaf {
                cluster: 1,
                area: 1,
                mins: [0, -512, -512],
                maxs: [100, 512, 512],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: 1,
            },
            BspLeaf {
                cluster: 2,
                area: 2,
                mins: [100, -512, -512],
                maxs: [512, 512, 512],
                first_leaf_face: 0,
                num_leaf_faces: 0,
                first_leaf_brush: 0,
                num_leaf_brushes: 1,
            },
        ];

        let models = vec![
            BspModel {
                mins: Vec3::new(-512.0, -512.0, -64.0),
                maxs: Vec3::new(512.0, 512.0, 512.0),
                first_face: 0,
                num_faces: 0,
                first_brush: floor_brush,
                num_brushes: 1,
            },
            BspModel {
                mins: door_mins,
                maxs: door_maxs,
                first_face: 0,
                num_faces: 0,
                first_brush: door_brush,
                num_brushes: 1,
            },
            BspModel {
                mins: water_mins,
                maxs: water_maxs,
                first_face: 0,
                num_faces: 0,
                first_brush: water_brush,
                num_brushes: 1,
            },
        ];

        BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders,
            planes,
            nodes,
            leaves,
            leaf_faces: Vec::new(),
            leaf_brushes,
            models,
            brushes,
            brush_sides,
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data,
        }
    }

    #[test]
    fn empty_world_is_safe() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<IbspCollisionWorld>();

        let mut world = IbspCollisionWorld::empty();
        let dyn_world: &dyn CollisionWorld = &world;
        assert_eq!(dyn_world.entity_string(), "");
        assert_eq!(dyn_world.num_inline_models(), 0);
        assert_eq!(dyn_world.inline_model_bounds(0), None);
        assert_eq!(dyn_world.point_leafnum(Vec3::ZERO), 0);
        assert!(
            dyn_world
                .box_leafnums(Vec3::splat(-10.0), Vec3::splat(10.0), 16)
                .is_empty()
        );
        assert_eq!(dyn_world.leaf_cluster(0), -1);
        assert_eq!(dyn_world.leaf_area(0), -1);
        assert_eq!(dyn_world.num_clusters(), 0);
        assert_eq!(dyn_world.cluster_pvs(0), None);
        assert_eq!(dyn_world.cluster_pvs(-1), None);
        assert!(!dyn_world.areas_connected(0, 0));
        assert!(!dyn_world.areas_connected(-1, -1));
        assert!(!dyn_world.in_pvs(Vec3::ZERO, Vec3::X));
        assert!(dyn_world.in_pvs_ignore_portals(Vec3::ZERO, Vec3::X));

        let mut area_bits = [0xAA_u8; MAX_MAP_AREA_BYTES];
        assert_eq!(dyn_world.write_area_bits(0, &mut area_bits), 0);

        let tr = dyn_world.box_trace(
            Vec3::ZERO,
            Vec3::X * 64.0,
            Vec3::ZERO,
            Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        assert_eq!(tr.fraction, 1.0);
        assert_eq!(tr.entity_num, ENTITYNUM_NONE);
        assert_eq!(dyn_world.point_contents(Vec3::ZERO, 0), 0);
        assert_eq!(
            dyn_world.point_contents_world_and_entities(Vec3::ZERO, ENTITYNUM_NONE),
            0
        );
        assert!(
            dyn_world
                .entities_in_box(Vec3::splat(-100.0), Vec3::splat(100.0), usize::MAX)
                .is_empty()
        );

        // Mutating area portals on an empty world must be a safe no-op.
        world.adjust_area_portal_state(0, 1, true);
        world.adjust_area_portal_state(-1, 2, false);
        world.adjust_area_portal_state(0, MAX_AREA_PORTALS as i32, true);
    }

    #[test]
    fn entity_linking_box_query_and_traces_with_owner_filtering() {
        let bsp = make_three_area_bsp(BspVisData::default());
        let mut world = IbspCollisionWorld::from_bsp(&bsp, "{\"classname\" \"worldspawn\"}");
        assert_eq!(world.entity_string(), "{\"classname\" \"worldspawn\"}");

        let player1 = LinkedEntity::with_world_bounds(
            1,
            Vec3::new(0.0, 0.0, 32.0),
            Vec3::ZERO,
            Vec3::new(-18.0, -18.0, -24.0),
            Vec3::new(18.0, 18.0, 48.0),
            CONTENTS_BODY,
            None,
            ENTITYNUM_NONE,
        );
        let player2 = LinkedEntity::with_world_bounds(
            2,
            Vec3::new(120.0, 0.0, 32.0),
            Vec3::ZERO,
            Vec3::new(-18.0, -18.0, -24.0),
            Vec3::new(18.0, 18.0, 48.0),
            CONTENTS_BODY,
            None,
            ENTITYNUM_NONE,
        );
        let rocket_a = LinkedEntity::with_world_bounds(
            10,
            Vec3::new(60.0, 0.0, 32.0),
            Vec3::ZERO,
            Vec3::splat(-4.0),
            Vec3::splat(4.0),
            CONTENTS_BODY,
            None,
            1, // owned by player 1
        );
        let rocket_b = LinkedEntity::with_world_bounds(
            11,
            Vec3::new(90.0, 0.0, 32.0),
            Vec3::ZERO,
            Vec3::splat(-4.0),
            Vec3::splat(4.0),
            CONTENTS_BODY,
            None,
            1, // also owned by player 1
        );

        world.link_entity(player2);
        world.link_entity(rocket_b);
        world.link_entity(player1);
        world.link_entity(rocket_a);
        assert_eq!(world.linked_entity(1), Some(&player1));

        // `entities_in_box` returns deterministic ascending order and respects `max_count`.
        let q_min = Vec3::new(-50.0, -50.0, 0.0);
        let q_max = Vec3::new(200.0, 50.0, 90.0);
        assert_eq!(world.entities_in_box(q_min, q_max, 16), vec![1, 2, 10, 11]);
        assert_eq!(world.entities_in_box(q_min, q_max, 2), vec![1, 2]);

        // Unfiltered box trace from x = -50 to x = 200 hits player 1 first.
        let hit_p1 = world.trace_world_and_entities(
            Vec3::new(-50.0, 0.0, 32.0),
            Vec3::new(200.0, 0.0, 32.0),
            Vec3::ZERO,
            Vec3::ZERO,
            ENTITYNUM_NONE,
            MASK_SHOT,
            false,
        );
        assert_eq!(hit_p1.entity_num, 1);
        assert!(hit_p1.fraction < 1.0);

        // Pass player 1 -> skips player 1 and both rockets owned by player 1, hitting player 2.
        for capsule in [false, true] {
            let hit_p2 = world.trace_world_and_entities(
                Vec3::new(-50.0, 0.0, 32.0),
                Vec3::new(200.0, 0.0, 32.0),
                Vec3::splat(-4.0),
                Vec3::splat(4.0),
                1,
                MASK_SHOT,
                capsule,
            );
            assert_eq!(hit_p2.entity_num, 2);
            assert!(hit_p2.fraction < 1.0);
        }

        // Pass rocket_a (owner = 1) -> skips rocket_a, player 1, and sibling rocket_b.
        let rocket_tr = world.trace_world_and_entities(
            Vec3::new(-50.0, 0.0, 32.0),
            Vec3::new(200.0, 0.0, 32.0),
            Vec3::splat(-2.0),
            Vec3::splat(2.0),
            10,
            MASK_SHOT,
            true,
        );
        assert_eq!(rocket_tr.entity_num, 2);

        // Unlinking player 2 lets the trace pass straight through to the end.
        world.unlink_entity(2);
        assert_eq!(world.linked_entity(2), None);
        let clear = world.trace_world_and_entities(
            Vec3::new(-50.0, 0.0, 32.0),
            Vec3::new(200.0, 0.0, 32.0),
            Vec3::ZERO,
            Vec3::ZERO,
            1,
            MASK_SHOT,
            false,
        );
        assert_eq!(clear.fraction, 1.0);
        assert_eq!(clear.entity_num, ENTITYNUM_NONE);

        // Point contents includes linked temp-box entities unless excluded by `pass_entity_num`.
        assert_eq!(
            world.point_contents_world_and_entities(Vec3::new(0.0, 0.0, 32.0), ENTITYNUM_NONE),
            CONTENTS_BODY
        );
        assert_eq!(
            world.point_contents_world_and_entities(Vec3::new(0.0, 0.0, 32.0), 1),
            0
        );
        // World floor solid check + PmoveWorld delegation.
        let floor_hit = PmoveWorld::trace(
            &world,
            Vec3::new(0.0, 0.0, 64.0),
            Vec3::new(0.0, 0.0, -32.0),
            Vec3::new(-18.0, -18.0, -24.0),
            Vec3::new(18.0, 18.0, 48.0),
            MASK_SOLID,
        );
        assert_eq!(floor_hit.entity_num, ENTITYNUM_WORLD);
        assert!(floor_hit.fraction < 1.0);
        assert_eq!(
            PmoveWorld::point_contents(&world, Vec3::new(0.0, 0.0, -10.0)),
            CONTENTS_SOLID
        );
    }

    #[test]
    fn area_portals_pvs_and_write_area_bits() {
        // 3 clusters, 1 byte per row:
        // cluster 0 sees {0, 1} (NOT 2)
        // cluster 1 sees {0, 1, 2}
        // cluster 2 sees {1, 2} (NOT 0)
        let vis = BspVisData {
            num_vecs: 3,
            vec_size: 1,
            vecs: vec![0b0000_0011, 0b0000_0111, 0b0000_0110],
        };
        let bsp = make_three_area_bsp(vis);
        let mut world = IbspCollisionWorld::from_bsp(&bsp, "");

        let p_area0 = Vec3::new(-50.0, 0.0, 32.0);
        let p_area1 = Vec3::new(50.0, 0.0, 32.0);
        let p_area2 = Vec3::new(150.0, 0.0, 32.0);

        assert_eq!(world.num_clusters(), 3);
        assert_eq!(world.point_leafnum(p_area0), 0);
        assert_eq!(world.point_leafnum(p_area1), 1);
        assert_eq!(world.point_leafnum(p_area2), 2);
        assert_eq!(world.leaf_cluster(0), 0);
        assert_eq!(world.leaf_area(0), 0);
        assert_eq!(world.leaf_cluster(2), 2);
        assert_eq!(world.leaf_area(2), 2);
        assert_eq!(world.cluster_pvs(0), Some(&[0b0000_0011_u8][..]));
        assert_eq!(world.cluster_pvs(3), None);

        let leaves = world.box_leafnums(
            Vec3::new(-10.0, -10.0, 0.0),
            Vec3::new(120.0, 10.0, 64.0),
            16,
        );
        assert_eq!(leaves.len(), 3);
        assert!(leaves.contains(&0) && leaves.contains(&1) && leaves.contains(&2));

        // Initially all portals are closed: each area is connected only to itself.
        assert!(world.areas_connected(0, 0));
        assert!(!world.areas_connected(0, 1));
        assert!(!world.areas_connected(1, 2));
        assert!(!world.in_pvs(p_area0, p_area1));
        assert!(world.in_pvs_ignore_portals(p_area0, p_area1));
        assert!(!world.in_pvs_ignore_portals(p_area0, p_area2));

        // `write_area_bits`: bit i is 0 when connected (visible), 1 when occluded.
        let mut bits = [0_u8; MAX_MAP_AREA_BYTES];
        assert_eq!(world.write_area_bits(0, &mut bits), 1);
        assert_eq!(bits[0] & 0b0000_0111, 0b0000_0110); // area 0 visible; areas 1 & 2 occluded.

        // Open portal (0, 1) twice (reference counted).
        world.adjust_area_portal_state(0, 1, true);
        world.adjust_area_portal_state(0, 1, true);
        assert!(world.areas_connected(0, 1));
        assert!(world.in_pvs(p_area0, p_area1));
        assert_eq!(world.write_area_bits(0, &mut bits), 1);
        assert_eq!(bits[0] & 0b0000_0111, 0b0000_0100); // areas 0 & 1 visible; area 2 occluded.

        // Open portal (1, 2) -> transitive area connection 0 <-> 1 <-> 2,
        // yet `in_pvs(p_area0, p_area2)` remains false because cluster 2 is not in cluster 0's PVS.
        world.adjust_area_portal_state(1, 2, true);
        assert!(world.areas_connected(0, 2));
        assert!(!world.in_pvs(p_area0, p_area2));
        assert!(world.in_pvs(p_area1, p_area2));
        assert_eq!(world.write_area_bits(0, &mut bits), 1);
        assert_eq!(bits[0] & 0b0000_0111, 0b0000_0000);

        // Close portal (0, 1) once -> still open due to reference count 2 -> 1.
        world.adjust_area_portal_state(0, 1, false);
        assert!(world.areas_connected(0, 1));

        // Second close drops refcount to 0 -> disconnected; extra close saturates safely.
        world.adjust_area_portal_state(0, 1, false);
        world.adjust_area_portal_state(0, 1, false);
        assert!(!world.areas_connected(0, 1));
        assert!(!world.areas_connected(0, 2));
        assert!(!world.in_pvs(p_area0, p_area1));
        assert!(world.in_pvs_ignore_portals(p_area0, p_area1));

        // Negative area writes all-zeroes (all visible).
        assert_eq!(world.write_area_bits(-1, &mut bits), 1);
        assert_eq!(bits[0], 0x00);
    }

    #[test]
    fn inline_models_and_transformed_queries() {
        let bsp = make_three_area_bsp(BspVisData::default());
        let mut world = IbspCollisionWorld::from_bsp(&bsp, "");

        assert_eq!(world.num_inline_models(), 3);
        let (mins, maxs) = world.inline_model_bounds(1).expect("inline model *1");
        assert_eq!(mins, Vec3::new(-16.0, -8.0, -8.0));
        assert_eq!(maxs, Vec3::new(16.0, 8.0, 8.0));
        assert_eq!(world.inline_model_bounds(99), None);

        // Rotate inline model *1 by 90 deg yaw at origin (200, 0, 40):
        // local X [-16, 16] maps to world Y [-16, 16]; local Y [-8, 8] maps to world X [-8, 8].
        let origin = Vec3::new(200.0, 0.0, 40.0);
        let angles = Vec3::new(0.0, 90.0, 0.0);

        // Point at (200, 12, 40) is inside the rotated box (outside if unrotated).
        assert_eq!(
            world.transformed_point_contents(Vec3::new(200.0, 12.0, 40.0), 1, origin, angles),
            CONTENTS_SOLID
        );
        assert_eq!(
            world.transformed_point_contents(Vec3::new(212.0, 0.0, 40.0), 1, origin, angles),
            0
        );

        // Transformed box & capsule traces along +X hit the rotated face at x = 192 (origin.x - 8).
        let box_hit = world.transformed_box_trace(
            Vec3::new(150.0, 12.0, 40.0),
            Vec3::new(250.0, 12.0, 40.0),
            Vec3::ZERO,
            Vec3::ZERO,
            1,
            MASK_SOLID,
            origin,
            angles,
        );
        assert!(box_hit.fraction < 1.0);
        assert!((box_hit.end_pos.x - 192.0).abs() < 0.25);

        let cap_hit = world.transformed_capsule_trace(
            Vec3::new(150.0, 12.0, 40.0),
            Vec3::new(250.0, 12.0, 40.0),
            Vec3::new(-4.0, -4.0, -8.0),
            Vec3::new(4.0, 4.0, 8.0),
            1,
            MASK_SOLID,
            origin,
            angles,
        );
        assert!(cap_hit.fraction < 1.0);
        assert!((cap_hit.end_pos.x - 188.0).abs() < 0.25);

        // Link the rotated inline model and verify `with_world_bounds` + `trace_world_and_entities`.
        let door = LinkedEntity::with_world_bounds(
            42,
            origin,
            angles,
            mins,
            maxs,
            CONTENTS_SOLID,
            Some(1),
            ENTITYNUM_NONE,
        );
        let radius = mins.abs().max(maxs.abs()).length();
        assert!((door.abs_maxs.x - (origin.x + radius + 1.0)).abs() < 1e-4);
        assert!((door.abs_mins.x - (origin.x - radius - 1.0)).abs() < 1e-4);

        world.link_entity(door);
        let ent_hit = world.trace_world_and_entities(
            Vec3::new(150.0, 12.0, 40.0),
            Vec3::new(250.0, 12.0, 40.0),
            Vec3::ZERO,
            Vec3::ZERO,
            ENTITYNUM_NONE,
            MASK_SOLID,
            false,
        );
        assert_eq!(ent_hit.entity_num, 42);
        assert!((ent_hit.end_pos.x - 192.0).abs() < 0.25);

        // Linked water inline model *2 contributes to `point_contents_world_and_entities`.
        let (wmins, wmaxs) = world.inline_model_bounds(2).expect("inline model *2");
        let water_ent = LinkedEntity::with_world_bounds(
            43,
            Vec3::new(-200.0, 0.0, 40.0),
            Vec3::ZERO,
            wmins,
            wmaxs,
            CONTENTS_WATER,
            Some(2),
            ENTITYNUM_NONE,
        );
        world.link_entity(water_ent);
        assert_eq!(
            world.point_contents_world_and_entities(Vec3::new(-200.0, 0.0, 40.0), ENTITYNUM_NONE),
            CONTENTS_WATER
        );
        assert_eq!(
            world.point_contents_world_and_entities(Vec3::new(-200.0, 0.0, 40.0), 43),
            0
        );
    }

    #[test]
    fn corrupt_bsp_tree_and_vis_data_never_panic_or_oom() {
        let mut bsp = make_three_area_bsp(BspVisData {
            num_vecs: 100_000,
            vec_size: 16,
            vecs: vec![0xFF; 10], // truncated shorter than even 1 row
        });
        // Introduce cyclic node references and an extreme area index.
        bsp.nodes = vec![BspNode {
            plane: 0,
            children: [0, 0],
            mins: [-100, -100, -100],
            maxs: [100, 100, 100],
        }];
        bsp.leaves[0].area = i32::MAX;

        let world = IbspCollisionWorld::from_bsp(&bsp, "");
        assert_eq!(world.num_clusters(), 0);
        assert_eq!(world.cluster_pvs(0), None);
        assert_eq!(world.point_leafnum(Vec3::ZERO), 0);
        assert!(
            world
                .box_leafnums(Vec3::splat(-50.0), Vec3::splat(50.0), usize::MAX)
                .is_empty()
        );

        let mut bits = [0_u8; MAX_MAP_AREA_BYTES];
        let written = world.write_area_bits(0, &mut bits);
        assert!(written <= MAX_MAP_AREA_BYTES);
    }

    #[test]
    fn spatial_entity_index_relink_dedup_bounds_and_scratch_buffer() {
        let mut world = IbspCollisionWorld::empty();

        // Out-of-bounds and negative entity numbers must be ignored safely without panic or OOM.
        for bad_id in [
            -1,
            i32::MIN,
            super::MAX_LINKED_ENTITY_INDEX as i32,
            i32::MAX,
        ] {
            world.link_entity(LinkedEntity::with_world_bounds(
                bad_id,
                Vec3::ZERO,
                Vec3::ZERO,
                Vec3::splat(-16.0),
                Vec3::splat(16.0),
                CONTENTS_BODY,
                None,
                ENTITYNUM_NONE,
            ));
            assert_eq!(world.linked_entity(bad_id), None);
            world.unlink_entity(bad_id);
        }

        // Entity spanning a 512-unit cell boundary (multi-cell dedup test).
        let border_ent = LinkedEntity::with_world_bounds(
            20,
            Vec3::new(512.0, 512.0, 32.0),
            Vec3::ZERO,
            Vec3::splat(-64.0),
            Vec3::splat(64.0),
            CONTENTS_BODY,
            None,
            ENTITYNUM_NONE,
        );
        // Entity in a distant cell (wrapped negative coordinates).
        let neg_ent = LinkedEntity::with_world_bounds(
            5,
            Vec3::new(-16_000.0, -16_000.0, 32.0),
            Vec3::ZERO,
            Vec3::splat(-16.0),
            Vec3::splat(16.0),
            CONTENTS_BODY,
            None,
            ENTITYNUM_NONE,
        );
        // Oversized entity routed to the `large_entities` bucket (> 16 cells across).
        let huge_ent = LinkedEntity::with_world_bounds(
            3,
            Vec3::new(0.0, 0.0, 32.0),
            Vec3::ZERO,
            Vec3::new(-5000.0, -5000.0, -16.0),
            Vec3::new(5000.0, 5000.0, 16.0),
            CONTENTS_BODY,
            None,
            ENTITYNUM_NONE,
        );
        world.link_entity(border_ent);
        world.link_entity(neg_ent);
        world.link_entity(huge_ent);

        // Reuse a scratch Vec with pre-existing garbage; verify clear + ascending order + dedup.
        let mut scratch = vec![999, 888, 777];
        world.entities_in_box_into(
            Vec3::new(400.0, 400.0, 0.0),
            Vec3::new(620.0, 620.0, 64.0),
            &mut scratch,
            16,
        );
        assert_eq!(scratch, vec![3, 20]);

        // Cap at max_count = 1 must still return the smallest entity_num.
        world.entities_in_box_into(
            Vec3::new(400.0, 400.0, 0.0),
            Vec3::new(620.0, 620.0, 64.0),
            &mut scratch,
            1,
        );
        assert_eq!(scratch, vec![3]);

        // Huge/extreme query box safely falls back without overflow or OOM.
        world.entities_in_box_into(Vec3::splat(-1e12), Vec3::splat(1e12), &mut scratch, 16);
        assert_eq!(scratch, vec![3, 5, 20]);

        // Re-link border_ent in-place (same cell rect fast path) then move across cells.
        let mut moved = border_ent;
        moved.origin.z = 40.0;
        moved = LinkedEntity::with_world_bounds(
            20,
            moved.origin,
            Vec3::ZERO,
            Vec3::splat(-64.0),
            Vec3::splat(64.0),
            CONTENTS_BODY,
            None,
            ENTITYNUM_NONE,
        );
        world.link_entity(moved);
        assert_eq!(world.linked_entity(20), Some(&moved));

        let relocated = LinkedEntity::with_world_bounds(
            20,
            Vec3::new(2500.0, 2500.0, 32.0),
            Vec3::ZERO,
            Vec3::splat(-32.0),
            Vec3::splat(32.0),
            CONTENTS_BODY,
            None,
            ENTITYNUM_NONE,
        );
        world.link_entity(relocated);

        // Old location no longer returns entity 20; new location does.
        world.entities_in_box_into(
            Vec3::new(400.0, 400.0, 0.0),
            Vec3::new(620.0, 620.0, 64.0),
            &mut scratch,
            16,
        );
        assert_eq!(scratch, vec![3]);

        // Swept diagonal trace hits relocated entity at (2500, 2500, 32) and skips unrelated ones.
        world.unlink_entity(3);
        let hit = world.trace_world_and_entities(
            Vec3::new(2000.0, 2000.0, 32.0),
            Vec3::new(3000.0, 3000.0, 32.0),
            Vec3::splat(-8.0),
            Vec3::splat(8.0),
            ENTITYNUM_NONE,
            MASK_SHOT,
            false,
        );
        assert_eq!(hit.entity_num, 20);
        assert!(hit.fraction < 1.0);
    }

    #[test]
    fn dda_traverse_2d_handles_swept_boxes_early_exit_and_degenerate_inputs() {
        // 1. Diagonal ray across 8x8 grid with early exit at column 3.
        let mut visited = Vec::new();
        super::dda_traverse_2d(
            0.0,
            0.0,
            1.0 / 10.0,
            1.0 / 10.0,
            8,
            8,
            5.0,
            5.0,
            75.0,
            75.0,
            0.0,
            0.0,
            1.0,
            |c, r| {
                visited.push((c, r));
                if c >= 3 && r >= 3 { 0.4 } else { 1.0 }
            },
        );
        assert!(visited.contains(&(0, 0)));
        assert!(visited.contains(&(3, 3)));
        assert!(
            !visited.contains(&(7, 7)),
            "early exit should stop before reaching far corner"
        );

        // 2. Degenerate vertical / zero-length and non-finite inputs must never panic or hang.
        let mut zero_len = Vec::new();
        super::dda_traverse_2d(
            0.0,
            0.0,
            0.1,
            0.1,
            8,
            8,
            25.0,
            35.0,
            25.0,
            35.0,
            2.0,
            2.0,
            1.0,
            |c, r| {
                zero_len.push((c, r));
                1.0
            },
        );
        assert_eq!(zero_len, vec![(2, 3)]);

        let mut bad_visits = 0usize;
        for (sx, sy, ex, ey) in [
            (f32::NAN, 0.0, 10.0, 10.0),
            (0.0, f32::INFINITY, 10.0, 10.0),
            (0.0, 0.0, f32::NEG_INFINITY, 10.0),
        ] {
            super::dda_traverse_2d(
                0.0,
                0.0,
                0.1,
                0.1,
                8,
                8,
                sx,
                sy,
                ex,
                ey,
                1.0,
                1.0,
                1.0,
                |_, _| {
                    bad_visits += 1;
                    1.0
                },
            );
        }
        assert_eq!(bad_visits, 0);
    }
}
