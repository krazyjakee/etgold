//! Shared navmesh tile-grid budgeting and 4-neighbor span linking helpers used by both the
//! `.egw` ([`crate::egw`]) and `.bsp` ([`crate::bsp`]) navmesh bakers.

use etgold_bsp::navmesh::{MAX_NAV_TILES, NAV_AREA_PRONE, NAV_AREA_STAIR};
use etgold_physics::CollisionWorld;
use glam::Vec3;

use crate::config::{
    BakeDeadline, CellSpan, DIR_OFFSETS, DIR_OPPOSITE, MASK_WALKABLE_SOLID, NavBakeConfig,
    NavBakeError, TileGridSpec,
};

/// Fit a navmesh tile grid covering `(span_x, span_y)` anchored at `origin_xy` within
/// [`MAX_NAV_TILES`] and [`NavBakeConfig::budget`]'s `max_total_columns` cap.
#[must_use]
pub(crate) fn fit_tile_grid_to_budget(
    origin_xy: [f32; 2],
    span_x: f32,
    span_y: f32,
    initial_tile_size: f32,
    min_z: f32,
    max_z: f32,
    config: &NavBakeConfig,
) -> TileGridSpec {
    let mut tile_size = initial_tile_size;
    let mut cols = ((span_x / tile_size) - 1e-4).ceil().max(1.0) as usize;
    let mut rows = ((span_y / tile_size) - 1e-4).ceil().max(1.0) as usize;
    while cols.saturating_mul(rows) > MAX_NAV_TILES {
        tile_size *= 2.0;
        cols = ((span_x / tile_size) - 1e-4).ceil().max(1.0) as usize;
        rows = ((span_y / tile_size) - 1e-4).ceil().max(1.0) as usize;
    }

    let mut cells_per_tile = (tile_size / config.cell_size)
        .round()
        .clamp(4.0, config.max_cells_per_tile_axis as f32) as usize;
    while cols
        .saturating_mul(cells_per_tile)
        .saturating_mul(rows.saturating_mul(cells_per_tile))
        > config.budget.max_total_columns
    {
        if cells_per_tile > 4 {
            cells_per_tile = (cells_per_tile / 2).max(4);
        } else {
            tile_size *= 2.0;
            cols = ((span_x / tile_size) - 1e-4).ceil().max(1.0) as usize;
            rows = ((span_y / tile_size) - 1e-4).ceil().max(1.0) as usize;
            if cols == 1 && rows == 1 {
                break;
            }
        }
    }
    let cell_size = tile_size / cells_per_tile as f32;

    TileGridSpec {
        origin_xy,
        tile_size,
        cols,
        rows,
        cells_per_tile,
        cell_size,
        min_z,
        max_z,
    }
}

/// Strategy controlling horizontal clearance shortcuts and stair-bridge fallback during
/// [`connect_span_neighbors`].
pub(crate) enum SpanLinkMode<'a> {
    /// Direct vertical links only, skipping [`horizontal_step_clear`] whenever
    /// `pair_needs_clearance` returns `false` (used by `.egw` open terrain).
    DirectOnly {
        pair_needs_clearance: &'a dyn Fn(usize, usize, usize, usize, f32, f32, f32, f32) -> bool,
    },
    /// Direct links (tagging `NAV_AREA_STAIR` on flat steps `>= 6` units) plus a midpoint
    /// staircase tread bridge for narrow multi-step staircases (used by `.bsp`).
    WithStairBridge,
}

/// Link walkable spans across East (`dir = 1`) and North (`dir = 2`) neighboring columns,
/// respecting slope continuity, step height, horizontal hull clearance, and bake deadline.
#[allow(clippy::too_many_arguments)]
pub(crate) fn connect_span_neighbors(
    world: &dyn CollisionWorld,
    grid: &TileGridSpec,
    global_cols: usize,
    global_rows: usize,
    config: &NavBakeConfig,
    deadline: BakeDeadline,
    mode: SpanLinkMode<'_>,
    columns: &mut [Vec<CellSpan>],
) -> Result<(), NavBakeError> {
    let sin_max = (1.0 - config.min_walk_normal * config.min_walk_normal)
        .max(0.0)
        .sqrt();
    let max_slope_tan = sin_max / config.min_walk_normal;
    let max_slope_dz = config.max_step_height + grid.cell_size * max_slope_tan + 2.0;

    let mut col_idx = 0usize;
    for gy in 0..global_rows {
        let wy = grid.origin_xy[1] + (gy as f32 + 0.5) * grid.cell_size;
        for gx in 0..global_cols {
            if (col_idx & 255) == 0 {
                deadline.check()?;
            }
            col_idx += 1;
            let wx = grid.origin_xy[0] + (gx as f32 + 0.5) * grid.cell_size;
            let idx_a = gy * global_cols + gx;
            if columns[idx_a].is_empty() {
                continue;
            }
            for dir in [1_usize, 2_usize] {
                let (dx, dy) = DIR_OFFSETS[dir];
                let nx = gx as isize + dx;
                let ny = gy as isize + dy;
                if nx < 0 || ny < 0 || nx >= global_cols as isize || ny >= global_rows as isize {
                    continue;
                }
                let nx = nx as usize;
                let ny = ny as usize;
                let idx_b = ny * global_cols + nx;
                if columns[idx_b].is_empty() {
                    continue;
                }
                let nwx = grid.origin_xy[0] + (nx as f32 + 0.5) * grid.cell_size;
                let nwy = grid.origin_xy[1] + (ny as f32 + 0.5) * grid.cell_size;

                let pair_needs_clearance = match &mode {
                    SpanLinkMode::DirectOnly {
                        pair_needs_clearance,
                    } => pair_needs_clearance(gx, gy, nx, ny, wx, wy, nwx, nwy),
                    SpanLinkMode::WithStairBridge => true,
                };
                let enable_stair_bridge = matches!(mode, SpanLinkMode::WithStairBridge);

                let a_count = columns[idx_a].len();
                let opp = DIR_OPPOSITE[dir];

                for sa in 0..a_count {
                    let span_a = &columns[idx_a][sa];
                    let mut best_direct: Option<(usize, f32)> = None;
                    let mut best_stair: Option<(usize, f32)> = None;

                    for (sb, span_b) in columns[idx_b].iter().enumerate() {
                        if span_b.neighbors[opp].is_some() {
                            continue;
                        }
                        let dz = (span_a.z - span_b.z).abs();
                        if spans_vertically_connectable(
                            span_a,
                            span_b,
                            nwx - wx,
                            nwy - wy,
                            config.max_step_height,
                            max_slope_dz,
                        ) {
                            if best_direct.is_none_or(|(_, best_dz)| dz < best_dz) {
                                best_direct = Some((sb, dz));
                            }
                        } else if enable_stair_bridge
                            && dz <= config.max_stair_link_height
                            && best_stair.is_none_or(|(_, best_dz)| dz < best_dz)
                        {
                            best_stair = Some((sb, dz));
                        }
                    }

                    if let Some((sb, _)) = best_direct {
                        let span_a = &columns[idx_a][sa];
                        let span_b = &columns[idx_b][sb];
                        let passable = !pair_needs_clearance
                            || horizontal_step_clear(
                                world, wx, wy, nwx, nwy, span_a, span_b, config,
                            );
                        if passable {
                            let is_step = enable_stair_bridge
                                && (span_a.z - span_b.z).abs() >= 6.0
                                && span_a.normal.z > 0.98
                                && span_b.normal.z > 0.98;
                            columns[idx_a][sa].neighbors[dir] = Some(sb);
                            columns[idx_b][sb].neighbors[opp] = Some(sa);
                            if is_step {
                                columns[idx_a][sa].area_flags |= NAV_AREA_STAIR;
                                columns[idx_b][sb].area_flags |= NAV_AREA_STAIR;
                            }
                            continue;
                        }
                    }

                    // Multi-step staircase bridge: when a single cell straddles two narrow W:ET
                    // stair treads (`STEPSIZE < |dz| <= max_stair_link_height`), verify an
                    // intermediate walkable tread exists at the midpoint.
                    if let Some((sb, _)) = best_stair {
                        let span_a = &columns[idx_a][sa];
                        let span_b = &columns[idx_b][sb];
                        if midpoint_stair_clear(world, wx, wy, nwx, nwy, span_a, span_b, config) {
                            columns[idx_a][sa].neighbors[dir] = Some(sb);
                            columns[idx_b][sb].neighbors[opp] = Some(sa);
                            columns[idx_a][sa].area_flags |= NAV_AREA_STAIR;
                            columns[idx_b][sb].area_flags |= NAV_AREA_STAIR;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Returns `true` when spans `a` and `b` separated by `(dx, dy)` are vertically reachable within
/// `step_h` directly or along the tangent plane of either span's surface normal.
pub(crate) fn spans_vertically_connectable(
    a: &CellSpan,
    b: &CellSpan,
    dx: f32,
    dy: f32,
    step_h: f32,
    max_slope_dz: f32,
) -> bool {
    let dz = (b.z - a.z).abs();
    if dz <= step_h + 0.5 {
        return true;
    }
    if dz > max_slope_dz {
        return false;
    }
    let pred_b_from_a = a.z - (a.normal.x * dx + a.normal.y * dy) / a.normal.z.max(0.1);
    let pred_a_from_b = b.z + (b.normal.x * dx + b.normal.y * dy) / b.normal.z.max(0.1);
    let err = (b.z - pred_b_from_a).abs().min((a.z - pred_a_from_b).abs());
    err <= step_h + 0.5
}

/// Returns `true` when an agent hull can sweep horizontally (directly or after stepping up) from
/// span `a` at `(wx, wy)` to span `b` at `(nwx, nwy)` without hitting solid geometry.
#[allow(clippy::too_many_arguments)]
pub(crate) fn horizontal_step_clear(
    world: &dyn CollisionWorld,
    wx: f32,
    wy: f32,
    nwx: f32,
    nwy: f32,
    a: &CellSpan,
    b: &CellSpan,
    config: &NavBakeConfig,
) -> bool {
    let r = (config.agent_radius - 1.0).max(1.0);
    let min_h = if ((a.area_flags | b.area_flags) & NAV_AREA_PRONE) != 0 {
        config.agent_prone_height
    } else {
        config.agent_crouch_height
    };
    let test_h = (min_h - 4.0).max(8.0);
    let mins = Vec3::new(-r, -r, 0.0);
    let maxs = Vec3::new(r, r, test_h);

    let direct = world.box_trace(
        Vec3::new(wx, wy, a.rest_z + 1.5),
        Vec3::new(nwx, nwy, b.rest_z + 1.5),
        mins,
        maxs,
        0,
        MASK_WALKABLE_SOLID,
    );
    if !direct.start_solid && !direct.all_solid && direct.fraction >= 1.0 {
        return true;
    }

    if (a.rest_z - b.rest_z).abs() <= config.max_step_height + 2.0 {
        let hi_z = a.rest_z.max(b.rest_z) + 1.5;
        let stepped = world.box_trace(
            Vec3::new(wx, wy, hi_z),
            Vec3::new(nwx, nwy, hi_z),
            mins,
            maxs,
            0,
            MASK_WALKABLE_SOLID,
        );
        if !stepped.start_solid && !stepped.all_solid && stepped.fraction >= 1.0 {
            return true;
        }
    }

    false
}

#[allow(clippy::too_many_arguments)]
fn midpoint_stair_clear(
    world: &dyn CollisionWorld,
    wx: f32,
    wy: f32,
    nwx: f32,
    nwy: f32,
    a: &CellSpan,
    b: &CellSpan,
    config: &NavBakeConfig,
) -> bool {
    let mx = (wx + nwx) * 0.5;
    let my = (wy + nwy) * 0.5;
    let hi_z = a.z.max(b.z);
    let lo_z = a.z.min(b.z);
    let step_h = config.max_step_height;

    let mid_ray = world.box_trace(
        Vec3::new(mx, my, hi_z + step_h + 2.0),
        Vec3::new(mx, my, lo_z - 4.0),
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        MASK_WALKABLE_SOLID,
    );
    if mid_ray.start_solid || mid_ray.all_solid || mid_ray.fraction >= 1.0 {
        return false;
    }
    let mid_normal = mid_ray.plane_normal.normalize_or_zero();
    if mid_normal.z < config.min_walk_normal {
        return false;
    }
    let mid_z = mid_ray.end_pos.z;
    if (mid_z - a.z).abs() > step_h + 1.0 || (mid_z - b.z).abs() > step_h + 1.0 {
        return false;
    }

    let r = (config.agent_radius - 1.0).max(1.0);
    let min_h = if ((a.area_flags | b.area_flags) & NAV_AREA_PRONE) != 0 {
        config.agent_prone_height
    } else {
        config.agent_crouch_height
    };
    let test_h = (min_h - 4.0).max(8.0);
    let mins = Vec3::new(-r, -r, 0.0);
    let maxs = Vec3::new(r, r, test_h);

    let leg1_z = a.rest_z.max(mid_z) + 1.5;
    let leg1 = world.box_trace(
        Vec3::new(wx, wy, leg1_z),
        Vec3::new(mx, my, leg1_z),
        mins,
        maxs,
        0,
        MASK_WALKABLE_SOLID,
    );
    if leg1.start_solid || leg1.all_solid || leg1.fraction < 1.0 {
        return false;
    }
    let leg2_z = mid_z.max(b.rest_z) + 1.5;
    let leg2 = world.box_trace(
        Vec3::new(mx, my, leg2_z),
        Vec3::new(nwx, nwy, leg2_z),
        mins,
        maxs,
        0,
        MASK_WALKABLE_SOLID,
    );
    !leg2.start_solid && !leg2.all_solid && leg2.fraction >= 1.0
}
