use std::collections::{BTreeSet, HashMap, VecDeque};

use etgold_bsp::EGW_HARD_COORD_BOUND;
use etgold_bsp::navmesh::{
    EgwNavMesh, MAX_NAV_LINKS_PER_TILE, MAX_NAV_POLYS_PER_TILE, MAX_NAV_VERTS_PER_TILE,
    NAV_AREA_CROUCH, NAV_AREA_DOORWAY, NAV_AREA_DROP, NAV_AREA_DYNAMIC_GATE, NAV_AREA_JUMP_PAD,
    NAV_AREA_LADDER, NAV_AREA_MINEABLE, NAV_AREA_OUTDOOR, NAV_AREA_PRONE, NAV_AREA_ROAD_VEHICLE,
    NAV_AREA_STAIR, NAV_AREA_TELEPORT, NAV_AREA_WATER, NavLink, NavPoly, NavPolyRef, NavPolyVerts,
    NavTile,
};
use glam::Vec3;

use crate::config::{
    BakeDeadline, CellSpan, DIR_OFFSETS, MAX_CLEARANCE_RADIUS, NavBakeConfig, NavBakeError,
    PolyRect, SpanColumns, TileGridSpec, VERT_QUANT_SCALE,
};

/// Detailed polygon and off-mesh link diagnostics computed from a baked [`EgwNavMesh`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NavMeshStats {
    pub tile_count: usize,
    pub poly_count: usize,
    pub link_count: usize,
    pub cross_tile_link_count: usize,
    pub offmesh_link_count: usize,
    pub crouch_polys: usize,
    pub prone_polys: usize,
    pub water_polys: usize,
    pub stair_polys: usize,
    pub doorway_polys: usize,
    pub outdoor_polys: usize,
    pub mineable_polys: usize,
    pub vehicle_polys: usize,
    pub dynamic_gate_polys: usize,
    pub distinct_dynamic_gates: usize,
    pub ladder_links: usize,
    pub stair_links: usize,
    pub drop_links: usize,
    pub jump_pad_links: usize,
    pub teleport_links: usize,
    pub doorway_links: usize,
}

impl NavMeshStats {
    /// Collect polygon, portal, area-flag, gate, and off-mesh statistics from `mesh`.
    #[must_use]
    pub fn from_mesh(mesh: &EgwNavMesh) -> Self {
        let mut stats = Self {
            tile_count: mesh.tiles.len(),
            offmesh_link_count: mesh.offmesh_links.len(),
            ..Self::default()
        };
        let mut gate_ids = BTreeSet::new();
        for (tile_idx, tile) in mesh.tiles.iter().enumerate() {
            stats.poly_count += tile.polys.len();
            stats.link_count += tile.links.len();
            for link in &tile.links {
                if usize::from(link.target.tile_idx) != tile_idx {
                    stats.cross_tile_link_count += 1;
                }
            }
            for poly in &tile.polys {
                let f = poly.area_flags;
                if (f & NAV_AREA_CROUCH) != 0 {
                    stats.crouch_polys += 1;
                }
                if (f & NAV_AREA_PRONE) != 0 {
                    stats.prone_polys += 1;
                }
                if (f & NAV_AREA_WATER) != 0 {
                    stats.water_polys += 1;
                }
                if (f & NAV_AREA_STAIR) != 0 {
                    stats.stair_polys += 1;
                }
                if (f & NAV_AREA_DOORWAY) != 0 {
                    stats.doorway_polys += 1;
                }
                if (f & NAV_AREA_OUTDOOR) != 0 {
                    stats.outdoor_polys += 1;
                }
                if (f & NAV_AREA_MINEABLE) != 0 {
                    stats.mineable_polys += 1;
                }
                if (f & NAV_AREA_ROAD_VEHICLE) != 0 {
                    stats.vehicle_polys += 1;
                }
                if (f & NAV_AREA_DYNAMIC_GATE) != 0 {
                    stats.dynamic_gate_polys += 1;
                    if let Some(gate_id) = poly.dynamic_gate_id() {
                        gate_ids.insert(gate_id);
                    }
                }
            }
        }
        stats.distinct_dynamic_gates = gate_ids.len();
        for link in &mesh.offmesh_links {
            let f = link.area_flags;
            if (f & NAV_AREA_LADDER) != 0 {
                stats.ladder_links += 1;
            }
            if (f & NAV_AREA_STAIR) != 0 {
                stats.stair_links += 1;
            }
            if (f & NAV_AREA_DROP) != 0 {
                stats.drop_links += 1;
            }
            if (f & NAV_AREA_JUMP_PAD) != 0 {
                stats.jump_pad_links += 1;
            }
            if (f & NAV_AREA_TELEPORT) != 0 {
                stats.teleport_links += 1;
            }
            if (f & NAV_AREA_DOORWAY) != 0 {
                stats.doorway_links += 1;
            }
        }
        stats
    }
}

pub(crate) fn compute_clearance_and_vehicle_flags(
    grid: &TileGridSpec,
    global_cols: usize,
    global_rows: usize,
    config: &NavBakeConfig,
    road_surface: Option<&dyn Fn(f32, f32, f32) -> bool>,
    columns: &mut SpanColumns,
) {
    let mut dist_steps: Vec<u16> = vec![u16::MAX; columns.total_spans()];
    let mut queue: VecDeque<(usize, usize, usize)> = VecDeque::new();

    for gy in 0..global_rows {
        for gx in 0..global_cols {
            let idx = gy * global_cols + gx;
            let base = columns.col_range(idx).start;
            for (s_idx, span) in columns.col(idx).iter().enumerate() {
                if span.neighbors.iter().any(Option::is_none) {
                    let flat_idx = base + s_idx;
                    dist_steps[flat_idx] = 0;
                    queue.push_back((gx, gy, flat_idx));
                }
            }
        }
    }

    while let Some((gx, gy, flat_idx)) = queue.pop_front() {
        let next = dist_steps[flat_idx].saturating_add(1);
        let neighbors = columns.span(flat_idx).neighbors;
        for (dir, maybe_nb) in neighbors.iter().enumerate() {
            let Some(nb_span) = *maybe_nb else {
                continue;
            };
            let (dx, dy) = DIR_OFFSETS[dir];
            let nx = (gx as isize + dx) as usize;
            let ny = (gy as isize + dy) as usize;
            let n_idx = ny * global_cols + nx;
            let nb_flat = columns.flat_index(n_idx, nb_span);
            if next < dist_steps[nb_flat] {
                dist_steps[nb_flat] = next;
                queue.push_back((nx, ny, nb_flat));
            }
        }
    }

    for gy in 0..global_rows {
        let wy = grid.origin_xy[1] + (gy as f32 + 0.5) * grid.cell_size;
        for gx in 0..global_cols {
            let wx = grid.origin_xy[0] + (gx as f32 + 0.5) * grid.cell_size;
            let idx = gy * global_cols + gx;
            let range = columns.col_range(idx);
            for (span, &steps) in columns
                .col_mut(idx)
                .iter_mut()
                .zip(&dist_steps[range.start..range.end])
            {
                let extra = if steps == u16::MAX {
                    MAX_CLEARANCE_RADIUS
                } else {
                    f32::from(steps) * grid.cell_size
                };
                let clearance = (config.agent_radius + extra).min(MAX_CLEARANCE_RADIUS);
                span.clearance_radius = clearance;

                let on_road = road_surface.is_none_or(|is_road| is_road(wx, wy, span.z));
                let vehicle_ok = on_road
                    && (span.area_flags & (NAV_AREA_CROUCH | NAV_AREA_PRONE | NAV_AREA_WATER)) == 0
                    && span.normal.z >= config.vehicle_min_normal
                    && clearance >= config.vehicle_clearance_radius;
                if vehicle_ok {
                    span.area_flags |= NAV_AREA_ROAD_VEHICLE;
                }
            }
        }
    }
}

fn can_merge_span(
    seed: &CellSpan,
    cand: &CellSpan,
    dx_world: f32,
    dy_world: f32,
    cell_size: f32,
    config: &NavBakeConfig,
) -> bool {
    if cand.poly.is_some() || cand.area_flags != seed.area_flags {
        return false;
    }
    if cand.normal.dot(seed.normal) < config.merge_min_normal_dot {
        return false;
    }
    let expected_z =
        seed.z - (seed.normal.x * dx_world + seed.normal.y * dy_world) / seed.normal.z.max(0.1);
    if (cand.z - expected_z).abs() > config.merge_max_height_err {
        return false;
    }
    // Preserve exact clearance bands in narrow corridors and bridge lanes (< 160u) so wide
    // vehicle-passable center cells are never merged into wall-adjacent edge cells and crushed
    // down to infantry-only clearance.
    if seed.clearance_radius < 160.0 || cand.clearance_radius < 160.0 {
        (cand.clearance_radius - seed.clearance_radius).abs() <= 1.0
    } else {
        (cand.clearance_radius - seed.clearance_radius).abs() <= cell_size * 2.0
    }
}

pub(crate) type BuiltNavTiles = (Vec<NavTile>, Vec<PolyRect>, Vec<usize>);

pub(crate) fn build_tiles_from_spans(
    grid: &TileGridSpec,
    global_cols: usize,
    config: &NavBakeConfig,
    deadline: BakeDeadline,
    columns: &mut SpanColumns,
) -> Result<BuiltNavTiles, NavBakeError> {
    let mut tiles = Vec::with_capacity(grid.cols * grid.rows);
    let mut poly_rects = Vec::new();
    let mut rect_spans = Vec::new();
    let cpt = grid.cells_per_tile;
    let max_rect = config.max_merged_rect_cells.max(1);
    let max_total_polys = config.budget.max_total_polys;
    let mut total_polys_emitted = 0usize;

    // Reusable scratch buffers hoisted outside the tile/cell/polygon loops.
    let mut rows_spans: Vec<usize> = Vec::with_capacity(max_rect.saturating_mul(max_rect));
    let mut cand_row: Vec<usize> = Vec::with_capacity(max_rect);
    let mut vert_map: HashMap<(i32, i32, i32), u16> = HashMap::new();

    for ty in 0..grid.rows {
        for tx in 0..grid.cols {
            deadline.check()?;
            let tile_idx = tiles.len();
            let tile_ox = grid.origin_xy[0] + tx as f32 * grid.tile_size;
            let tile_oy = grid.origin_xy[1] + ty as f32 * grid.tile_size;

            let mut verts: Vec<Vec3> = Vec::new();
            vert_map.clear();
            let mut polys: Vec<NavPoly> = Vec::new();

            'tile_cells: for ly in 0..cpt {
                let gy = ty * cpt + ly;
                for lx in 0..cpt {
                    let gx = tx * cpt + lx;
                    let cell_idx = gy * global_cols + gx;
                    let span_count = columns.col_len(cell_idx);

                    for seed_s in 0..span_count {
                        let seed_flat = columns.flat_index(cell_idx, seed_s);
                        if columns.span(seed_flat).poly.is_some() {
                            continue;
                        }
                        if total_polys_emitted >= max_total_polys {
                            break 'tile_cells;
                        }
                        if polys.len() >= MAX_NAV_POLYS_PER_TILE
                            || verts.len() + 4 > MAX_NAV_VERTS_PER_TILE
                        {
                            break 'tile_cells;
                        }

                        let seed = columns.span(seed_flat).clone();

                        // Extend right (+X, dir 1) inside this tile into row 0 of `rows_spans`.
                        rows_spans.clear();
                        rows_spans.push(seed_s);
                        while rows_spans.len() < max_rect && lx + rows_spans.len() < cpt {
                            let prev_gx = gx + rows_spans.len() - 1;
                            let prev_s = *rows_spans.last().expect("non-empty row");
                            let prev_col = gy * global_cols + prev_gx;
                            let Some(east_s) = columns.col(prev_col)[prev_s].neighbors[1] else {
                                break;
                            };
                            let cand = &columns.col(gy * global_cols + prev_gx + 1)[east_s];
                            let dx_w = rows_spans.len() as f32 * grid.cell_size;
                            if !can_merge_span(&seed, cand, dx_w, 0.0, grid.cell_size, config) {
                                break;
                            }
                            rows_spans.push(east_s);
                        }
                        let w = rows_spans.len();

                        // Extend up (+Y, dir 2) inside this tile, appending flat `w`-wide rows.
                        let mut h = 1usize;
                        while h < max_rect && ly + h < cpt {
                            let prev_gy = gy + h - 1;
                            let next_gy = prev_gy + 1;
                            let prev_row_start = (h - 1) * w;
                            let dy_w = h as f32 * grid.cell_size;
                            cand_row.clear();
                            let mut row_ok = true;

                            for dx_i in 0..w {
                                let prev_s = rows_spans[prev_row_start + dx_i];
                                let cur_gx = gx + dx_i;
                                let prev_col = prev_gy * global_cols + cur_gx;
                                let Some(north_s) = columns.col(prev_col)[prev_s].neighbors[2]
                                else {
                                    row_ok = false;
                                    break;
                                };
                                if dx_i > 0 {
                                    let left_s = cand_row[dx_i - 1];
                                    let left_col = next_gy * global_cols + cur_gx - 1;
                                    if columns.col(left_col)[left_s].neighbors[1] != Some(north_s) {
                                        row_ok = false;
                                        break;
                                    }
                                }
                                let cand = &columns.col(next_gy * global_cols + cur_gx)[north_s];
                                let dx_w = dx_i as f32 * grid.cell_size;
                                if !can_merge_span(&seed, cand, dx_w, dy_w, grid.cell_size, config)
                                {
                                    row_ok = false;
                                    break;
                                }
                                cand_row.push(north_s);
                            }

                            if !row_ok {
                                break;
                            }
                            rows_spans.extend_from_slice(&cand_row);
                            h += 1;
                        }

                        let poly_idx = polys.len();
                        let poly_ref = NavPolyRef::new(tile_idx as u16, poly_idx as u16);
                        let first_span_offset = rect_spans.len();

                        let mut normal_sum = Vec3::ZERO;
                        let mut min_clearance = f32::INFINITY;
                        for dy_i in 0..h {
                            let cur_gy = gy + dy_i;
                            let row_base = dy_i * w;
                            for dx_i in 0..w {
                                let s_idx = rows_spans[row_base + dx_i];
                                let cur_gx = gx + dx_i;
                                let span =
                                    &mut columns.col_mut(cur_gy * global_cols + cur_gx)[s_idx];
                                span.poly = Some(poly_ref);
                                normal_sum += span.normal;
                                min_clearance = min_clearance.min(span.clearance_radius);
                                rect_spans.push(s_idx);
                            }
                        }

                        // Compute 4 corner vertices (CCW viewed from +Z: SW, SE, NE, NW).
                        let x0 = tile_ox + lx as f32 * grid.cell_size;
                        let x1 = tile_ox + (lx + w) as f32 * grid.cell_size;
                        let y0 = tile_oy + ly as f32 * grid.cell_size;
                        let y1 = tile_oy + (ly + h) as f32 * grid.cell_size;
                        let half = grid.cell_size * 0.5;

                        let ne_col = (gy + h - 1) * global_cols + gx + w - 1;
                        let last_row_base = (h - 1) * w;
                        let s_sw = &columns.col(gy * global_cols + gx)[rows_spans[0]];
                        let s_se = &columns.col(gy * global_cols + gx + w - 1)[rows_spans[w - 1]];
                        let s_ne = &columns.col(ne_col)[rows_spans[last_row_base + w - 1]];
                        let nw_col = (gy + h - 1) * global_cols + gx;
                        let s_nw = &columns.col(nw_col)[rows_spans[last_row_base]];

                        let z00 = extrapolate_corner_z(s_sw, -half, -half, config.max_step_height);
                        let z10 = extrapolate_corner_z(s_se, half, -half, config.max_step_height);
                        let z11 = extrapolate_corner_z(s_ne, half, half, config.max_step_height);
                        let z01 = extrapolate_corner_z(s_nw, -half, half, config.max_step_height);

                        let corners = [
                            Vec3::new(x0, y0, z00),
                            Vec3::new(x1, y0, z10),
                            Vec3::new(x1, y1, z11),
                            Vec3::new(x0, y1, z01),
                        ];
                        let mut poly_verts = NavPolyVerts::new();
                        for c in corners {
                            poly_verts.push(intern_vertex(&mut verts, &mut vert_map, c));
                        }

                        let mins = corners[0].min(corners[1]).min(corners[2]).min(corners[3]);
                        let maxs = corners[0].max(corners[1]).max(corners[2]).max(corners[3]);
                        let center = (corners[0] + corners[1] + corners[2] + corners[3]) * 0.25;
                        let mut normal = normal_sum.normalize_or_zero();
                        if normal.z <= 0.0 {
                            normal = Vec3::Z;
                        }

                        polys.push(NavPoly {
                            verts: poly_verts,
                            mins,
                            maxs,
                            center,
                            normal,
                            area_flags: seed.area_flags,
                            clearance_radius: min_clearance,
                            first_link: 0,
                            link_count: 0,
                        });
                        poly_rects.push(PolyRect {
                            tile_idx,
                            poly_idx,
                            tx,
                            ty,
                            lx,
                            ly,
                            w,
                            h,
                            first_span_offset,
                        });
                        total_polys_emitted += 1;
                    }
                }
            }

            let (tile_mins, tile_maxs) = if polys.is_empty() {
                let tile_mx =
                    (tile_ox + grid.tile_size).clamp(-EGW_HARD_COORD_BOUND, EGW_HARD_COORD_BOUND);
                let tile_my =
                    (tile_oy + grid.tile_size).clamp(-EGW_HARD_COORD_BOUND, EGW_HARD_COORD_BOUND);
                let clamp_ox = tile_ox.clamp(-EGW_HARD_COORD_BOUND, EGW_HARD_COORD_BOUND);
                let clamp_oy = tile_oy.clamp(-EGW_HARD_COORD_BOUND, EGW_HARD_COORD_BOUND);
                let lo_z = grid
                    .min_z
                    .clamp(-EGW_HARD_COORD_BOUND, EGW_HARD_COORD_BOUND);
                let hi_z = grid
                    .max_z
                    .clamp(-EGW_HARD_COORD_BOUND, EGW_HARD_COORD_BOUND)
                    .max(lo_z);
                (
                    Vec3::new(clamp_ox.min(tile_mx), clamp_oy.min(tile_my), lo_z),
                    Vec3::new(clamp_ox.max(tile_mx), clamp_oy.max(tile_my), hi_z),
                )
            } else {
                let mut tmin = Vec3::splat(f32::INFINITY);
                let mut tmax = Vec3::splat(f32::NEG_INFINITY);
                for p in &polys {
                    tmin = tmin.min(p.mins);
                    tmax = tmax.max(p.maxs);
                }
                (tmin, tmax)
            };

            tiles.push(NavTile {
                tx: tx as u16,
                ty: ty as u16,
                mins: tile_mins,
                maxs: tile_maxs,
                verts,
                polys,
                links: Vec::new(),
            });
        }
    }

    Ok((tiles, poly_rects, rect_spans))
}

#[inline]
fn extrapolate_corner_z(span: &CellSpan, dx: f32, dy: f32, max_delta: f32) -> f32 {
    let dz = -(span.normal.x * dx + span.normal.y * dy) / span.normal.z.max(0.1);
    let clamped = dz.clamp(-max_delta, max_delta);
    (span.z + clamped).clamp(-EGW_HARD_COORD_BOUND, EGW_HARD_COORD_BOUND)
}

fn intern_vertex(
    verts: &mut Vec<Vec3>,
    map: &mut HashMap<(i32, i32, i32), u16>,
    pos: Vec3,
) -> u16 {
    let clamped = pos.clamp(
        Vec3::splat(-EGW_HARD_COORD_BOUND),
        Vec3::splat(EGW_HARD_COORD_BOUND),
    );
    let key = (
        (clamped.x * VERT_QUANT_SCALE).round() as i32,
        (clamped.y * VERT_QUANT_SCALE).round() as i32,
        (clamped.z * VERT_QUANT_SCALE).round() as i32,
    );
    if let Some(&idx) = map.get(&key) {
        return idx;
    }
    let idx = verts.len() as u16;
    verts.push(Vec3::new(
        (key.0 as f32 / VERT_QUANT_SCALE).clamp(-EGW_HARD_COORD_BOUND, EGW_HARD_COORD_BOUND),
        (key.1 as f32 / VERT_QUANT_SCALE).clamp(-EGW_HARD_COORD_BOUND, EGW_HARD_COORD_BOUND),
        (key.2 as f32 / VERT_QUANT_SCALE).clamp(-EGW_HARD_COORD_BOUND, EGW_HARD_COORD_BOUND),
    ));
    map.insert(key, idx);
    idx
}

pub(crate) fn build_portal_links(
    grid: &TileGridSpec,
    global_cols: usize,
    columns: &SpanColumns,
    poly_rects: &[PolyRect],
    rect_spans: &[usize],
    tiles: &mut [NavTile],
) {
    let cpt = grid.cells_per_tile;
    for rect in poly_rects {
        let tile = &mut tiles[rect.tile_idx];
        let self_ref = NavPolyRef::new(rect.tile_idx as u16, rect.poly_idx as u16);
        let first_link = tile.links.len() as u32;
        let gx0 = rect.tx * cpt + rect.lx;
        let gy0 = rect.ty * cpt + rect.ly;
        let base = rect.first_span_offset;

        // Edge 0: South (-Y, dir = 0); Left is +X, Right is -X.
        emit_edge_portals(
            0,
            rect.w,
            |i| {
                let s_idx = rect_spans[base + i];
                neighbor_poly_and_z(columns, global_cols, gx0 + i, gy0, s_idx, 0)
            },
            |run_lo, run_hi, z_lo, z_hi| {
                let y = grid.origin_xy[1] + gy0 as f32 * grid.cell_size;
                let x_lo = grid.origin_xy[0] + (gx0 + run_lo) as f32 * grid.cell_size;
                let x_hi = grid.origin_xy[0] + (gx0 + run_hi) as f32 * grid.cell_size;
                (Vec3::new(x_hi, y, z_hi), Vec3::new(x_lo, y, z_lo))
            },
            self_ref,
            &mut tile.links,
        );

        // Edge 1: East (+X, dir = 1); Left is +Y, Right is -Y.
        emit_edge_portals(
            1,
            rect.h,
            |i| {
                let s_idx = rect_spans[base + i * rect.w + (rect.w - 1)];
                neighbor_poly_and_z(columns, global_cols, gx0 + rect.w - 1, gy0 + i, s_idx, 1)
            },
            |run_lo, run_hi, z_lo, z_hi| {
                let x = grid.origin_xy[0] + (gx0 + rect.w) as f32 * grid.cell_size;
                let y_lo = grid.origin_xy[1] + (gy0 + run_lo) as f32 * grid.cell_size;
                let y_hi = grid.origin_xy[1] + (gy0 + run_hi) as f32 * grid.cell_size;
                (Vec3::new(x, y_hi, z_hi), Vec3::new(x, y_lo, z_lo))
            },
            self_ref,
            &mut tile.links,
        );

        // Edge 2: North (+Y, dir = 2); Left is -X, Right is +X.
        emit_edge_portals(
            2,
            rect.w,
            |i| {
                let s_idx = rect_spans[base + (rect.h - 1) * rect.w + i];
                neighbor_poly_and_z(columns, global_cols, gx0 + i, gy0 + rect.h - 1, s_idx, 2)
            },
            |run_lo, run_hi, z_lo, z_hi| {
                let y = grid.origin_xy[1] + (gy0 + rect.h) as f32 * grid.cell_size;
                let x_lo = grid.origin_xy[0] + (gx0 + run_lo) as f32 * grid.cell_size;
                let x_hi = grid.origin_xy[0] + (gx0 + run_hi) as f32 * grid.cell_size;
                (Vec3::new(x_lo, y, z_lo), Vec3::new(x_hi, y, z_hi))
            },
            self_ref,
            &mut tile.links,
        );

        // Edge 3: West (-X, dir = 3); Left is -Y, Right is +Y.
        emit_edge_portals(
            3,
            rect.h,
            |i| {
                let s_idx = rect_spans[base + i * rect.w];
                neighbor_poly_and_z(columns, global_cols, gx0, gy0 + i, s_idx, 3)
            },
            |run_lo, run_hi, z_lo, z_hi| {
                let x = grid.origin_xy[0] + gx0 as f32 * grid.cell_size;
                let y_lo = grid.origin_xy[1] + (gy0 + run_lo) as f32 * grid.cell_size;
                let y_hi = grid.origin_xy[1] + (gy0 + run_hi) as f32 * grid.cell_size;
                (Vec3::new(x, y_lo, z_lo), Vec3::new(x, y_hi, z_hi))
            },
            self_ref,
            &mut tile.links,
        );

        let added = tile.links.len() - first_link as usize;
        let poly = &mut tile.polys[rect.poly_idx];
        poly.first_link = first_link;
        poly.link_count = u16::try_from(added).unwrap_or(u16::MAX);
    }
}

fn neighbor_poly_and_z(
    columns: &SpanColumns,
    global_cols: usize,
    gx: usize,
    gy: usize,
    s_idx: usize,
    dir: usize,
) -> Option<(NavPolyRef, f32)> {
    let span = &columns.col(gy * global_cols + gx)[s_idx];
    let nb_s = span.neighbors[dir]?;
    let (dx, dy) = DIR_OFFSETS[dir];
    let nx = (gx as isize + dx) as usize;
    let ny = (gy as isize + dy) as usize;
    let nb = &columns.col(ny * global_cols + nx)[nb_s];
    let target = nb.poly?;
    Some((target, (span.z + nb.z) * 0.5))
}

fn emit_edge_portals(
    edge: u8,
    len: usize,
    mut sample: impl FnMut(usize) -> Option<(NavPolyRef, f32)>,
    mut make_endpoints: impl FnMut(usize, usize, f32, f32) -> (Vec3, Vec3),
    self_ref: NavPolyRef,
    links: &mut Vec<NavLink>,
) {
    let mut i = 0;
    while i < len {
        let Some((target, z_start)) = sample(i) else {
            i += 1;
            continue;
        };
        if target == self_ref {
            i += 1;
            continue;
        }
        let run_lo = i;
        let mut z_end = z_start;
        i += 1;
        while i < len {
            let Some((next_target, next_z)) = sample(i) else {
                break;
            };
            if next_target != target {
                break;
            }
            z_end = next_z;
            i += 1;
        }
        if links.len() >= MAX_NAV_LINKS_PER_TILE {
            return;
        }
        let (portal_left, portal_right) = make_endpoints(run_lo, i, z_start, z_end);
        let bound = Vec3::splat(EGW_HARD_COORD_BOUND);
        links.push(NavLink {
            target,
            edge,
            portal_left: portal_left.clamp(-bound, bound),
            portal_right: portal_right.clamp(-bound, bound),
        });
    }
}

pub(crate) fn compute_nav_world_bounds_from_tiles(
    fallback_mins: Vec3,
    fallback_maxs: Vec3,
    tiles: &[NavTile],
) -> (Vec3, Vec3) {
    let mut mins = Vec3::splat(f32::INFINITY);
    let mut maxs = Vec3::splat(f32::NEG_INFINITY);
    for tile in tiles {
        mins = mins.min(tile.mins);
        maxs = maxs.max(tile.maxs);
    }
    let bound = Vec3::splat(EGW_HARD_COORD_BOUND);
    if mins.is_finite() && maxs.is_finite() {
        (mins.clamp(-bound, bound), maxs.clamp(-bound, bound))
    } else {
        let lo = fallback_mins.clamp(-bound, bound);
        let hi = fallback_maxs.clamp(-bound, bound).max(lo);
        (lo, hi)
    }
}
