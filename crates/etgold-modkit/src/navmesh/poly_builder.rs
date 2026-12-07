use std::collections::BTreeMap;

use etgold_bsp::navmesh::{
    MAX_NAV_LINKS_PER_TILE, MAX_NAV_POLYS_PER_TILE, MAX_NAV_VERTS_PER_TILE, NavLink, NavPoly,
    NavPolyRef, NavTile,
};
use etgold_bsp::{EGW_HARD_COORD_BOUND, EgwManifest};
use glam::Vec3;

use super::config::{
    CellSpan, DIR_OFFSETS, NavBakeConfig, PolyRect, TileGridSpec, VERT_QUANT_SCALE,
};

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

pub(super) fn build_tiles_from_spans(
    grid: &TileGridSpec,
    global_cols: usize,
    config: &NavBakeConfig,
    columns: &mut [Vec<CellSpan>],
) -> (Vec<NavTile>, Vec<PolyRect>, Vec<usize>) {
    let mut tiles = Vec::with_capacity(grid.cols * grid.rows);
    let mut poly_rects = Vec::new();
    let mut rect_spans = Vec::new();
    let cpt = grid.cells_per_tile;
    let max_rect = config.max_merged_rect_cells.max(1);

    for ty in 0..grid.rows {
        for tx in 0..grid.cols {
            let tile_idx = tiles.len();
            let tile_ox = grid.origin_xy[0] + tx as f32 * grid.tile_size;
            let tile_oy = grid.origin_xy[1] + ty as f32 * grid.tile_size;

            let mut verts: Vec<Vec3> = Vec::new();
            let mut vert_map: BTreeMap<(i32, i32, i32), u16> = BTreeMap::new();
            let mut polys: Vec<NavPoly> = Vec::new();

            for ly in 0..cpt {
                let gy = ty * cpt + ly;
                for lx in 0..cpt {
                    let gx = tx * cpt + lx;
                    let cell_idx = gy * global_cols + gx;
                    let span_count = columns[cell_idx].len();

                    for seed_s in 0..span_count {
                        if columns[cell_idx][seed_s].poly.is_some() {
                            continue;
                        }
                        if polys.len() >= MAX_NAV_POLYS_PER_TILE
                            || verts.len() + 4 > MAX_NAV_VERTS_PER_TILE
                        {
                            break;
                        }

                        let seed = columns[cell_idx][seed_s].clone();

                        // Extend right (+X, dir 1) inside this tile.
                        let mut first_row = vec![seed_s];
                        while first_row.len() < max_rect && lx + first_row.len() < cpt {
                            let prev_gx = gx + first_row.len() - 1;
                            let prev_s = *first_row.last().expect("non-empty row");
                            let prev_col = gy * global_cols + prev_gx;
                            let Some(east_s) = columns[prev_col][prev_s].neighbors[1] else {
                                break;
                            };
                            let cand = &columns[gy * global_cols + prev_gx + 1][east_s];
                            let dx_w = first_row.len() as f32 * grid.cell_size;
                            if !can_merge_span(&seed, cand, dx_w, 0.0, grid.cell_size, config) {
                                break;
                            }
                            first_row.push(east_s);
                        }
                        let w = first_row.len();

                        // Extend up (+Y, dir 2) inside this tile.
                        let mut rows_spans: Vec<Vec<usize>> = vec![first_row];
                        while rows_spans.len() < max_rect && ly + rows_spans.len() < cpt {
                            let prev_gy = gy + rows_spans.len() - 1;
                            let next_gy = prev_gy + 1;
                            let prev_row = rows_spans.last().expect("non-empty rows");
                            let dy_w = rows_spans.len() as f32 * grid.cell_size;
                            let mut cand_row: Vec<usize> = Vec::with_capacity(w);
                            let mut row_ok = true;

                            for (dx_i, &prev_s) in prev_row.iter().enumerate() {
                                let cur_gx = gx + dx_i;
                                let prev_col = prev_gy * global_cols + cur_gx;
                                let Some(north_s) = columns[prev_col][prev_s].neighbors[2] else {
                                    row_ok = false;
                                    break;
                                };
                                if dx_i > 0 {
                                    let left_s = cand_row[dx_i - 1];
                                    let left_col = next_gy * global_cols + cur_gx - 1;
                                    if columns[left_col][left_s].neighbors[1] != Some(north_s) {
                                        row_ok = false;
                                        break;
                                    }
                                }
                                let cand = &columns[next_gy * global_cols + cur_gx][north_s];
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
                            rows_spans.push(cand_row);
                        }
                        let h = rows_spans.len();

                        let poly_idx = polys.len();
                        let poly_ref = NavPolyRef::new(tile_idx as u16, poly_idx as u16);
                        let first_span_offset = rect_spans.len();

                        let mut normal_sum = Vec3::ZERO;
                        let mut min_clearance = f32::INFINITY;
                        for (dy_i, row) in rows_spans.iter().enumerate() {
                            let cur_gy = gy + dy_i;
                            for (dx_i, &s_idx) in row.iter().enumerate() {
                                let cur_gx = gx + dx_i;
                                let span = &mut columns[cur_gy * global_cols + cur_gx][s_idx];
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
                        let s_sw = &columns[gy * global_cols + gx][rows_spans[0][0]];
                        let s_se = &columns[gy * global_cols + gx + w - 1][rows_spans[0][w - 1]];
                        let s_ne = &columns[ne_col][rows_spans[h - 1][w - 1]];
                        let s_nw = &columns[(gy + h - 1) * global_cols + gx][rows_spans[h - 1][0]];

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
                        let mut poly_verts = Vec::with_capacity(4);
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
                    }
                }
            }

            let (tile_mins, tile_maxs) = if polys.is_empty() {
                let tile_mx = tile_ox + grid.tile_size;
                let tile_my = tile_oy + grid.tile_size;
                (
                    Vec3::new(tile_ox, tile_oy, grid.min_z),
                    Vec3::new(tile_mx, tile_my, grid.max_z),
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

    (tiles, poly_rects, rect_spans)
}

#[inline]
fn extrapolate_corner_z(span: &CellSpan, dx: f32, dy: f32, max_delta: f32) -> f32 {
    let dz = -(span.normal.x * dx + span.normal.y * dy) / span.normal.z.max(0.1);
    let clamped = dz.clamp(-max_delta, max_delta);
    (span.z + clamped).clamp(-EGW_HARD_COORD_BOUND, EGW_HARD_COORD_BOUND)
}

fn intern_vertex(
    verts: &mut Vec<Vec3>,
    map: &mut BTreeMap<(i32, i32, i32), u16>,
    pos: Vec3,
) -> u16 {
    let key = (
        (pos.x * VERT_QUANT_SCALE).round() as i32,
        (pos.y * VERT_QUANT_SCALE).round() as i32,
        (pos.z * VERT_QUANT_SCALE).round() as i32,
    );
    if let Some(&idx) = map.get(&key) {
        return idx;
    }
    let idx = verts.len() as u16;
    verts.push(Vec3::new(
        key.0 as f32 / VERT_QUANT_SCALE,
        key.1 as f32 / VERT_QUANT_SCALE,
        key.2 as f32 / VERT_QUANT_SCALE,
    ));
    map.insert(key, idx);
    idx
}

pub(super) fn build_portal_links(
    grid: &TileGridSpec,
    global_cols: usize,
    columns: &[Vec<CellSpan>],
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
    columns: &[Vec<CellSpan>],
    global_cols: usize,
    gx: usize,
    gy: usize,
    s_idx: usize,
    dir: usize,
) -> Option<(NavPolyRef, f32)> {
    let span = &columns[gy * global_cols + gx][s_idx];
    let nb_s = span.neighbors[dir]?;
    let (dx, dy) = DIR_OFFSETS[dir];
    let nx = (gx as isize + dx) as usize;
    let ny = (gy as isize + dy) as usize;
    let nb = &columns[ny * global_cols + nx][nb_s];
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
        links.push(NavLink {
            target,
            edge,
            portal_left,
            portal_right,
        });
    }
}

pub(super) fn compute_nav_world_bounds(manifest: &EgwManifest, tiles: &[NavTile]) -> (Vec3, Vec3) {
    let mut mins = Vec3::splat(f32::INFINITY);
    let mut maxs = Vec3::splat(f32::NEG_INFINITY);
    for tile in tiles {
        mins = mins.min(tile.mins);
        maxs = maxs.max(tile.maxs);
    }
    if mins.is_finite() && maxs.is_finite() {
        (mins, maxs)
    } else {
        (
            Vec3::from_array(manifest.world_mins),
            Vec3::from_array(manifest.world_maxs),
        )
    }
}
