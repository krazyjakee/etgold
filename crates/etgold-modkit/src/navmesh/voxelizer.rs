use std::collections::VecDeque;

use etgold_bsp::navmesh::{
    MAX_NAV_TILES, NAV_AREA_CROUCH, NAV_AREA_DOORWAY, NAV_AREA_ROAD_VEHICLE, NAV_AREA_WALKABLE,
    NAV_AREA_WATER,
};
use etgold_bsp::{
    EgwBrushPlane, EgwCollisionBrush, EgwHeightfieldTileData, EgwManifest, parse_entities,
};
use etgold_physics::{
    CONTENTS_DONOTENTER, CONTENTS_SOLID, CONTENTS_WATER, CollisionWorld, EgwCollisionWorld,
    SURF_SKY,
};
use glam::Vec3;

use super::config::{
    CellSpan, DEFAULT_NAV_TILE_SIZE, DIR_OFFSETS, DIR_OPPOSITE, MASK_HAZARD_CONTENTS,
    MASK_WALKABLE_SOLID, MAX_CLEARANCE_RADIUS, MAX_LAYERS_PER_COLUMN, NavBakeConfig, TileGridSpec,
};

pub(super) fn compute_tile_grid(
    manifest: &EgwManifest,
    config: &NavBakeConfig,
) -> Option<TileGridSpec> {
    if manifest.tiles.is_empty() && manifest.collision_brushes.is_empty() {
        return None;
    }

    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut min_z = f32::INFINITY;
    let mut max_z = f32::NEG_INFINITY;

    let mut tile_origin_anchor: Option<[f32; 2]> = None;
    let mut default_tile_size = DEFAULT_NAV_TILE_SIZE;

    for tile in &manifest.tiles {
        min_x = min_x.min(tile.origin_xy[0]);
        min_y = min_y.min(tile.origin_xy[1]);
        max_x = max_x.max(tile.origin_xy[0] + tile.tile_size);
        max_y = max_y.max(tile.origin_xy[1] + tile.tile_size);
        min_z = min_z.min(tile.min_z);
        max_z = max_z.max(tile.max_z);
        match tile_origin_anchor {
            None => {
                tile_origin_anchor = Some(tile.origin_xy);
                default_tile_size = tile.tile_size;
            }
            Some(ref mut anchor) => {
                anchor[0] = anchor[0].min(tile.origin_xy[0]);
                anchor[1] = anchor[1].min(tile.origin_xy[1]);
                default_tile_size = default_tile_size.min(tile.tile_size);
            }
        }
    }

    for brush in &manifest.collision_brushes {
        if (brush.contents & MASK_WALKABLE_SOLID) == 0 {
            continue;
        }
        min_x = min_x.min(brush.mins[0].min(brush.maxs[0]));
        min_y = min_y.min(brush.mins[1].min(brush.maxs[1]));
        max_x = max_x.max(brush.mins[0].max(brush.maxs[0]));
        max_y = max_y.max(brush.mins[1].max(brush.maxs[1]));
        min_z = min_z.min(brush.mins[2].min(brush.maxs[2]));
        max_z = max_z.max(brush.mins[2].max(brush.maxs[2]));
    }

    if !(min_x.is_finite()
        && min_y.is_finite()
        && max_x.is_finite()
        && max_y.is_finite()
        && min_z.is_finite()
        && max_z.is_finite())
    {
        return None;
    }

    // Split large inherited heightfield tiles evenly (keeping terrain tile boundaries aligned)
    // so the per-axis cell cap still yields fine cells on huge terrain worlds.
    let auto_tile_size = if default_tile_size.is_finite() && default_tile_size > 0.0 {
        let splits = (default_tile_size / config.max_auto_tile_size)
            .ceil()
            .max(1.0);
        default_tile_size / splits
    } else {
        default_tile_size
    };
    let mut tile_size = config.tile_size.unwrap_or(auto_tile_size).max(64.0);

    // Align grid origin to heightfield tile origins so navmesh tile boundaries coincide cleanly
    // with terrain tile boundaries.
    let origin_xy = if let Some(anchor) = tile_origin_anchor {
        let shift_x = ((anchor[0] - min_x) / tile_size).ceil().max(0.0);
        let shift_y = ((anchor[1] - min_y) / tile_size).ceil().max(0.0);
        [
            anchor[0] - shift_x * tile_size,
            anchor[1] - shift_y * tile_size,
        ]
    } else {
        [min_x, min_y]
    };

    let span_x = (max_x - origin_xy[0]).max(tile_size);
    let span_y = (max_y - origin_xy[1]).max(tile_size);
    let mut cols = ((span_x / tile_size) - 1e-4).ceil().max(1.0) as usize;
    let mut rows = ((span_y / tile_size) - 1e-4).ceil().max(1.0) as usize;
    while cols.saturating_mul(rows) > MAX_NAV_TILES {
        tile_size *= 2.0;
        cols = ((span_x / tile_size) - 1e-4).ceil().max(1.0) as usize;
        rows = ((span_y / tile_size) - 1e-4).ceil().max(1.0) as usize;
    }

    let cells_per_tile = (tile_size / config.cell_size)
        .round()
        .clamp(4.0, config.max_cells_per_tile_axis as f32) as usize;
    let cell_size = tile_size / cells_per_tile as f32;

    Some(TileGridSpec {
        origin_xy,
        tile_size,
        cols,
        rows,
        cells_per_tile,
        cell_size,
        min_z,
        max_z,
    })
}

pub(super) fn index_brushes_by_tile(
    manifest: &EgwManifest,
    grid: &TileGridSpec,
    pad: f32,
) -> Vec<Vec<usize>> {
    let mut out = vec![Vec::new(); grid.cols * grid.rows];
    for (idx, brush) in manifest.collision_brushes.iter().enumerate() {
        if (brush.contents & MASK_WALKABLE_SOLID) == 0 {
            continue;
        }
        let bmin_x = brush.mins[0].min(brush.maxs[0]) - pad;
        let bmax_x = brush.mins[0].max(brush.maxs[0]) + pad;
        let bmin_y = brush.mins[1].min(brush.maxs[1]) - pad;
        let bmax_y = brush.mins[1].max(brush.maxs[1]) + pad;

        let tx0 = (((bmin_x - grid.origin_xy[0]) / grid.tile_size).floor() as isize)
            .clamp(0, grid.cols as isize - 1) as usize;
        let tx1 = (((bmax_x - grid.origin_xy[0]) / grid.tile_size).floor() as isize)
            .clamp(0, grid.cols as isize - 1) as usize;
        let ty0 = (((bmin_y - grid.origin_xy[1]) / grid.tile_size).floor() as isize)
            .clamp(0, grid.rows as isize - 1) as usize;
        let ty1 = (((bmax_y - grid.origin_xy[1]) / grid.tile_size).floor() as isize)
            .clamp(0, grid.rows as isize - 1) as usize;

        if bmax_x < grid.origin_xy[0]
            || bmin_x > grid.origin_xy[0] + grid.cols as f32 * grid.tile_size
            || bmax_y < grid.origin_xy[1]
            || bmin_y > grid.origin_xy[1] + grid.rows as f32 * grid.tile_size
        {
            continue;
        }
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                out[ty * grid.cols + tx].push(idx);
            }
        }
    }
    out
}

pub(super) fn collect_doorway_volumes(manifest: &EgwManifest) -> Vec<(Vec3, Vec3)> {
    let Ok(entities) = parse_entities(&manifest.entity_string) else {
        return Vec::new();
    };
    let mut volumes = Vec::new();
    for ent in &entities {
        let Some(classname) = ent.classname() else {
            continue;
        };
        if !classname.eq_ignore_ascii_case("func_door")
            && !classname.eq_ignore_ascii_case("func_door_rotating")
        {
            continue;
        }
        let Some(model_idx) = ent.inline_model_index() else {
            continue;
        };
        if model_idx == 0 {
            continue;
        }
        let Some(inline) = manifest.inline_models.get(model_idx - 1) else {
            continue;
        };
        let origin = ent.origin().unwrap_or(Vec3::ZERO);
        let lo = Vec3::from_array(inline.mins).min(Vec3::from_array(inline.maxs)) + origin;
        let hi = Vec3::from_array(inline.mins).max(Vec3::from_array(inline.maxs)) + origin;
        volumes.push((lo, hi));
    }
    volumes
}

/// Synthesize temporary `CONTENTS_SOLID` collision brushes for every `egw_objective` with
/// `"effect" "bridge"` and `"solid_boxes"` (e.g. destructible highway spans and constructible
/// assault footbridges) so the offline navmesh bakes walkable/vehicle bridge decks over water.
/// Runtime dynamic bridge gating (`DynamicNavState::set_bridge_built`) toggles these polygons
/// when bridges are built or destroyed.
pub(super) fn collect_bridge_objective_brushes(manifest: &EgwManifest) -> Vec<EgwCollisionBrush> {
    let Ok(entities) = parse_entities(&manifest.entity_string) else {
        return Vec::new();
    };
    let mut brushes = Vec::new();
    for ent in &entities {
        let Some(classname) = ent.classname() else {
            continue;
        };
        if !classname.eq_ignore_ascii_case("egw_objective") {
            continue;
        }
        let is_bridge = ent
            .get("effect")
            .is_some_and(|e| e.trim().eq_ignore_ascii_case("bridge"));
        if !is_bridge {
            continue;
        }
        let Some(raw_boxes) = ent.get("solid_boxes") else {
            continue;
        };
        let origin = ent.origin().unwrap_or(Vec3::ZERO);
        let yaw_deg = ent
            .get("angle")
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        for part in raw_boxes.split(';') {
            let nums: Vec<f32> = part
                .split_whitespace()
                .filter_map(|t| t.parse::<f32>().ok())
                .filter(|v| v.is_finite())
                .collect();
            if nums.len() != 6 {
                continue;
            }
            let a = Vec3::new(nums[0], nums[1], nums[2]);
            let b = Vec3::new(nums[3], nums[4], nums[5]);
            let local_mins = a.min(b);
            let local_maxs = a.max(b);
            if (local_maxs - local_mins).min_element() <= 0.1 {
                continue;
            }
            brushes.push(oriented_box_brush(origin, yaw_deg, local_mins, local_maxs));
        }
    }
    brushes
}

fn oriented_box_brush(
    origin: Vec3,
    yaw_deg: f32,
    local_mins: Vec3,
    local_maxs: Vec3,
) -> EgwCollisionBrush {
    let (s, c) = yaw_deg.to_radians().sin_cos();
    let u = Vec3::new(c, s, 0.0);
    let v = Vec3::new(-s, c, 0.0);
    let local_center = (local_mins + local_maxs) * 0.5;
    let half = (local_maxs - local_mins) * 0.5;
    let center = origin + u * local_center.x + v * local_center.y + Vec3::Z * local_center.z;

    let mut wmins = Vec3::splat(f32::INFINITY);
    let mut wmaxs = Vec3::splat(f32::NEG_INFINITY);
    for corner in 0..8 {
        let p = Vec3::new(
            if corner & 1 == 0 {
                local_mins.x
            } else {
                local_maxs.x
            },
            if corner & 2 == 0 {
                local_mins.y
            } else {
                local_maxs.y
            },
            if corner & 4 == 0 {
                local_mins.z
            } else {
                local_maxs.z
            },
        );
        let w = origin + u * p.x + v * p.y + Vec3::Z * p.z;
        wmins = wmins.min(w);
        wmaxs = wmaxs.max(w);
    }

    let mut planes = vec![
        EgwBrushPlane {
            normal: u.to_array(),
            dist: u.dot(center) + half.x,
            surface_flags: 0,
        },
        EgwBrushPlane {
            normal: (-u).to_array(),
            dist: (-u).dot(center) + half.x,
            surface_flags: 0,
        },
        EgwBrushPlane {
            normal: v.to_array(),
            dist: v.dot(center) + half.y,
            surface_flags: 0,
        },
        EgwBrushPlane {
            normal: (-v).to_array(),
            dist: (-v).dot(center) + half.y,
            surface_flags: 0,
        },
        EgwBrushPlane {
            normal: [0.0, 0.0, 1.0],
            dist: wmaxs.z,
            surface_flags: 0,
        },
        EgwBrushPlane {
            normal: [0.0, 0.0, -1.0],
            dist: -wmins.z,
            surface_flags: 0,
        },
    ];
    // Add axial XY bevel planes for non-axis-aligned yaws so Q3 box traces stay exact.
    if s.abs() > 1e-4 && c.abs() > 1e-4 {
        planes.extend([
            EgwBrushPlane {
                normal: [1.0, 0.0, 0.0],
                dist: wmaxs.x,
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [-1.0, 0.0, 0.0],
                dist: -wmins.x,
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 1.0, 0.0],
                dist: wmaxs.y,
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, -1.0, 0.0],
                dist: -wmins.y,
                surface_flags: 0,
            },
        ]);
    }
    EgwCollisionBrush {
        mins: wmins.to_array(),
        maxs: wmaxs.to_array(),
        contents: CONTENTS_SOLID,
        planes,
    }
}

fn sample_terrain_height_at(
    manifest: &EgwManifest,
    heightfields: &[EgwHeightfieldTileData],
    wx: f32,
    wy: f32,
) -> Option<f32> {
    for (tile, data) in manifest.tiles.iter().zip(heightfields) {
        let min_x = tile.origin_xy[0];
        let min_y = tile.origin_xy[1];
        let max_x = min_x + tile.tile_size;
        let max_y = min_y + tile.tile_size;
        if wx >= min_x && wx <= max_x && wy >= min_y && wy <= max_y {
            let u = (wx - min_x) / tile.tile_size;
            let v = (wy - min_y) / tile.tile_size;
            return Some(data.sample_height_at_uv(u, v));
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub(super) fn sample_column(
    world: &EgwCollisionWorld,
    manifest: &EgwManifest,
    heightfields: &[EgwHeightfieldTileData],
    tile_brush_indices: &[usize],
    door_volumes: &[(Vec3, Vec3)],
    wx: f32,
    wy: f32,
    min_world_z: f32,
    max_world_z: f32,
    config: &NavBakeConfig,
) -> Vec<CellSpan> {
    let mut spans: Vec<CellSpan> = Vec::new();
    let hull_r = config.agent_radius;
    let step_h = config.max_step_height;
    let top_z = max_world_z + config.agent_height + 32.0;
    let bot_z = min_world_z - 32.0;

    let mut has_column_brush = false;
    let mut resume_zs: Vec<f32> = Vec::new();
    for &b_idx in tile_brush_indices {
        let b = &manifest.collision_brushes[b_idx];
        let bx0 = b.mins[0].min(b.maxs[0]);
        let bx1 = b.mins[0].max(b.maxs[0]);
        let by0 = b.mins[1].min(b.maxs[1]);
        let by1 = b.mins[1].max(b.maxs[1]);
        if wx >= bx0 - 1.0 && wx <= bx1 + 1.0 && wy >= by0 - 1.0 && wy <= by1 + 1.0 {
            has_column_brush = true;
            let bz0 = b.mins[2].min(b.maxs[2]);
            resume_zs.push(bz0 - 1.0);
        }
    }

    if has_column_brush && let Some(tz) = sample_terrain_height_at(manifest, heightfields, wx, wy) {
        resume_zs.push(tz + config.agent_crouch_height + 2.0);
    }
    resume_zs.sort_by(|a, b| b.total_cmp(a));
    resume_zs.dedup_by(|a, b| (*a - *b).abs() < 1.0);

    let foot_mins = Vec3::new(-hull_r, -hull_r, 0.0);
    let foot_maxs = Vec3::new(hull_r, hull_r, 2.0);

    let mut probe_z = top_z;
    for _ in 0..MAX_LAYERS_PER_COLUMN {
        if probe_z <= bot_z + 1.0 {
            break;
        }
        let ray = world.box_trace(
            Vec3::new(wx, wy, probe_z),
            Vec3::new(wx, wy, bot_z),
            Vec3::ZERO,
            Vec3::ZERO,
            0,
            MASK_WALKABLE_SOLID,
        );

        let hit_z = if ray.start_solid || ray.all_solid || ray.fraction >= 1.0 {
            None
        } else {
            Some(ray.end_pos.z)
        };

        if let Some(floor_z) = hit_z {
            let normal = ray.plane_normal.normalize_or_zero();
            let walkable_surface = normal.z >= config.min_walk_normal
                && (ray.surface_flags & SURF_SKY) == 0
                && (ray.contents & CONTENTS_DONOTENTER) == 0;
            let dup = spans
                .iter()
                .any(|s| (s.z - floor_z).abs() < config.agent_crouch_height * 0.5);

            if walkable_surface && !dup {
                let foot = world.box_trace(
                    Vec3::new(wx, wy, floor_z + step_h + 2.0),
                    Vec3::new(wx, wy, floor_z - 2.0),
                    foot_mins,
                    foot_maxs,
                    0,
                    MASK_WALKABLE_SOLID,
                );
                if !foot.start_solid
                    && !foot.all_solid
                    && foot.fraction < 1.0
                    && foot.end_pos.z <= floor_z + step_h + 1.0
                {
                    let rest_z = foot.end_pos.z;
                    let up_end_z = rest_z + (config.agent_height - 2.0).max(2.0);
                    let up = world.box_trace(
                        Vec3::new(wx, wy, rest_z + 0.5),
                        Vec3::new(wx, wy, up_end_z),
                        foot_mins,
                        foot_maxs,
                        0,
                        MASK_WALKABLE_SOLID,
                    );
                    if !up.start_solid && !up.all_solid {
                        let ceiling_z = up.end_pos.z + 2.0;
                        let headroom = ceiling_z - rest_z;
                        let mut area_flags = if headroom >= config.agent_height - 1.0 {
                            NAV_AREA_WALKABLE
                        } else if headroom >= config.agent_crouch_height - 1.0 {
                            NAV_AREA_WALKABLE | NAV_AREA_CROUCH
                        } else {
                            0
                        };

                        if area_flags != 0 {
                            let sample_pt = Vec3::new(wx, wy, floor_z + 4.0);
                            let contents = world.point_contents(sample_pt, 0);
                            if (contents & MASK_HAZARD_CONTENTS) == 0 {
                                if (contents & CONTENTS_WATER) != 0 {
                                    area_flags |= NAV_AREA_WATER;
                                }
                                if in_any_door_volume(door_volumes, wx, wy, floor_z, config) {
                                    area_flags |= NAV_AREA_DOORWAY;
                                }
                                spans.push(CellSpan {
                                    z: floor_z,
                                    rest_z,
                                    normal,
                                    area_flags,
                                    clearance_radius: config.agent_radius,
                                    neighbors: [None; 4],
                                    poly: None,
                                });
                            }
                        }
                    }
                }
            }

            if !has_column_brush {
                break;
            }
            if let Some(next_z) = find_next_air_z(world, wx, wy, floor_z, bot_z, &resume_zs, config)
            {
                probe_z = next_z;
            } else {
                break;
            }
        } else {
            if !has_column_brush {
                break;
            }
            if let Some(next_z) = find_next_air_z(world, wx, wy, probe_z, bot_z, &resume_zs, config)
            {
                probe_z = next_z;
            } else {
                break;
            }
        }
    }

    spans.sort_by(|a, b| a.z.total_cmp(&b.z));
    spans
}

fn find_next_air_z(
    world: &EgwCollisionWorld,
    wx: f32,
    wy: f32,
    below_z: f32,
    bot_z: f32,
    resume_zs: &[f32],
    config: &NavBakeConfig,
) -> Option<f32> {
    for &cand in resume_zs {
        if cand < below_z - 1.0 && cand > bot_z + 1.0 {
            let contents = world.point_contents(Vec3::new(wx, wy, cand), 0);
            if (contents & MASK_WALKABLE_SOLID) == 0 {
                return Some(cand);
            }
        }
    }
    let fallback = below_z - config.agent_crouch_height * 0.5;
    if fallback > bot_z + 1.0 {
        let contents = world.point_contents(Vec3::new(wx, wy, fallback), 0);
        if (contents & MASK_WALKABLE_SOLID) == 0 {
            return Some(fallback);
        }
    }
    None
}

fn in_any_door_volume(
    door_volumes: &[(Vec3, Vec3)],
    wx: f32,
    wy: f32,
    floor_z: f32,
    config: &NavBakeConfig,
) -> bool {
    let pad = config.agent_radius * 0.5;
    for &(lo, hi) in door_volumes {
        if wx >= lo.x - pad
            && wx <= hi.x + pad
            && wy >= lo.y - pad
            && wy <= hi.y + pad
            && floor_z <= hi.z
            && floor_z + config.agent_height >= lo.z
        {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
pub(super) fn connect_span_neighbors(
    world: &EgwCollisionWorld,
    manifest: &EgwManifest,
    tile_brushes: &[Vec<usize>],
    grid: &TileGridSpec,
    global_cols: usize,
    global_rows: usize,
    config: &NavBakeConfig,
    columns: &mut [Vec<CellSpan>],
) {
    let sin_max = (1.0 - config.min_walk_normal * config.min_walk_normal)
        .max(0.0)
        .sqrt();
    let max_slope_tan = sin_max / config.min_walk_normal;
    let max_slope_dz = config.max_step_height + grid.cell_size * max_slope_tan + 2.0;

    // Check only East (+X, dir 1) and North (+Y, dir 2) pairs and wire links symmetrically.
    for gy in 0..global_rows {
        let wy = grid.origin_xy[1] + (gy as f32 + 0.5) * grid.cell_size;
        for gx in 0..global_cols {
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
                let pair_has_brush = pair_overlaps_any_brush(
                    manifest,
                    tile_brushes,
                    grid,
                    gx,
                    gy,
                    nx,
                    ny,
                    wx,
                    wy,
                    nwx,
                    nwy,
                    config.agent_radius,
                );

                let a_count = columns[idx_a].len();
                let opp = DIR_OPPOSITE[dir];

                for sa in 0..a_count {
                    let span_a = &columns[idx_a][sa];
                    let mut best_sb: Option<(usize, f32)> = None;
                    for (sb, span_b) in columns[idx_b].iter().enumerate() {
                        if span_b.neighbors[opp].is_some() {
                            continue;
                        }
                        if !spans_vertically_connectable(
                            span_a,
                            span_b,
                            nwx - wx,
                            nwy - wy,
                            config.max_step_height,
                            max_slope_dz,
                        ) {
                            continue;
                        }
                        let dz = (span_a.z - span_b.z).abs();
                        if best_sb.is_none_or(|(_, best_dz)| dz < best_dz) {
                            best_sb = Some((sb, dz));
                        }
                    }

                    if let Some((sb, _)) = best_sb {
                        let span_a = &columns[idx_a][sa];
                        let span_b = &columns[idx_b][sb];
                        let passable = !pair_has_brush
                            || horizontal_step_clear(
                                world, wx, wy, nwx, nwy, span_a, span_b, config,
                            );
                        if passable {
                            columns[idx_a][sa].neighbors[dir] = Some(sb);
                            columns[idx_b][sb].neighbors[opp] = Some(sa);
                        }
                    }
                }
            }
        }
    }
}

fn spans_vertically_connectable(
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
    // Extrapolate each surface plane across (dx, dy) to distinguish smooth walkable ramps
    // from vertical ledges taller than STEPSIZE.
    let pred_b_from_a = a.z - (a.normal.x * dx + a.normal.y * dy) / a.normal.z.max(0.1);
    let pred_a_from_b = b.z + (b.normal.x * dx + b.normal.y * dy) / b.normal.z.max(0.1);
    let err = (b.z - pred_b_from_a).abs().min((a.z - pred_a_from_b).abs());
    err <= step_h + 0.5
}

#[allow(clippy::too_many_arguments)]
fn pair_overlaps_any_brush(
    manifest: &EgwManifest,
    tile_brushes: &[Vec<usize>],
    grid: &TileGridSpec,
    gx: usize,
    gy: usize,
    nx: usize,
    ny: usize,
    wx: f32,
    wy: f32,
    nwx: f32,
    nwy: f32,
    hull_r: f32,
) -> bool {
    let min_x = wx.min(nwx) - hull_r;
    let max_x = wx.max(nwx) + hull_r;
    let min_y = wy.min(nwy) - hull_r;
    let max_y = wy.max(nwy) + hull_r;

    let t_a = (gy / grid.cells_per_tile) * grid.cols + (gx / grid.cells_per_tile);
    let t_b = (ny / grid.cells_per_tile) * grid.cols + (nx / grid.cells_per_tile);

    for &b_idx in &tile_brushes[t_a] {
        let b = &manifest.collision_brushes[b_idx];
        if b.maxs[0].max(b.mins[0]) >= min_x
            && b.mins[0].min(b.maxs[0]) <= max_x
            && b.maxs[1].max(b.mins[1]) >= min_y
            && b.mins[1].min(b.maxs[1]) <= max_y
        {
            return true;
        }
    }
    if t_b != t_a {
        for &b_idx in &tile_brushes[t_b] {
            let b = &manifest.collision_brushes[b_idx];
            if b.maxs[0].max(b.mins[0]) >= min_x
                && b.mins[0].min(b.maxs[0]) <= max_x
                && b.maxs[1].max(b.mins[1]) >= min_y
                && b.mins[1].min(b.maxs[1]) <= max_y
            {
                return true;
            }
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn horizontal_step_clear(
    world: &EgwCollisionWorld,
    wx: f32,
    wy: f32,
    nwx: f32,
    nwy: f32,
    a: &CellSpan,
    b: &CellSpan,
    config: &NavBakeConfig,
) -> bool {
    let r = (config.agent_radius - 1.0).max(1.0);
    let test_h = (config.agent_crouch_height - 4.0).max(8.0);
    let mins = Vec3::new(-r, -r, 0.0);
    let maxs = Vec3::new(r, r, test_h);

    // Direct slope-aligned sweep between resting heights.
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

    // Step-up horizontal sweep (id Tech 3 STEPSIZE stair/curb climb).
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

pub(super) fn compute_clearance_and_vehicle_flags(
    grid: &TileGridSpec,
    global_cols: usize,
    global_rows: usize,
    config: &NavBakeConfig,
    road_surface: Option<&dyn Fn(f32, f32, f32) -> bool>,
    columns: &mut [Vec<CellSpan>],
) {
    let mut dist_steps: Vec<Vec<u16>> = columns
        .iter()
        .map(|col| vec![u16::MAX; col.len()])
        .collect();
    let mut queue: VecDeque<(usize, usize, usize)> = VecDeque::new();

    for gy in 0..global_rows {
        for gx in 0..global_cols {
            let idx = gy * global_cols + gx;
            for (s_idx, span) in columns[idx].iter().enumerate() {
                if span.neighbors.iter().any(Option::is_none) {
                    dist_steps[idx][s_idx] = 0;
                    queue.push_back((gx, gy, s_idx));
                }
            }
        }
    }

    while let Some((gx, gy, s_idx)) = queue.pop_front() {
        let idx = gy * global_cols + gx;
        let next = dist_steps[idx][s_idx].saturating_add(1);
        let neighbors = columns[idx][s_idx].neighbors;
        for (dir, maybe_nb) in neighbors.iter().enumerate() {
            let Some(nb_span) = *maybe_nb else {
                continue;
            };
            let (dx, dy) = DIR_OFFSETS[dir];
            let nx = (gx as isize + dx) as usize;
            let ny = (gy as isize + dy) as usize;
            let n_idx = ny * global_cols + nx;
            if next < dist_steps[n_idx][nb_span] {
                dist_steps[n_idx][nb_span] = next;
                queue.push_back((nx, ny, nb_span));
            }
        }
    }

    for gy in 0..global_rows {
        let wy = grid.origin_xy[1] + (gy as f32 + 0.5) * grid.cell_size;
        for gx in 0..global_cols {
            let wx = grid.origin_xy[0] + (gx as f32 + 0.5) * grid.cell_size;
            let idx = gy * global_cols + gx;
            for (span, &steps) in columns[idx].iter_mut().zip(&dist_steps[idx]) {
                let extra = if steps == u16::MAX {
                    MAX_CLEARANCE_RADIUS
                } else {
                    f32::from(steps) * grid.cell_size
                };
                let clearance = (config.agent_radius + extra).min(MAX_CLEARANCE_RADIUS);
                span.clearance_radius = clearance;

                let on_road = road_surface.is_none_or(|is_road| is_road(wx, wy, span.z));
                let vehicle_ok = on_road
                    && (span.area_flags & (NAV_AREA_CROUCH | NAV_AREA_WATER)) == 0
                    && span.normal.z >= config.vehicle_min_normal
                    && clearance >= config.vehicle_clearance_radius;
                if vehicle_ok {
                    span.area_flags |= NAV_AREA_ROAD_VEHICLE;
                }
            }
        }
    }
}
