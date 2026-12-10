//! IBSP v47 (`.bsp`) tiled `ENAV1` navigation mesh baker over [`IbspCollisionWorld`].
//!
//! Rasterizes worldspawn brushes, static clipped models, Bezier patch colliders, and constructible
//! inline brush decks using exact id Tech 3 / W:ET hull dimensions (`radius = 18`, `STEPSIZE = 18`,
//! standing `72`, crouched `48`, prone `40`), tagging full W:ET surface metadata and dynamic inline
//! brush model gate IDs (`*N`) under strict column/span/polygon/wall-clock caps.

mod geometry;
mod offmesh;

use etgold_bsp::navmesh::{
    ENAV_FORMAT_VERSION, EgwNavMesh, MAX_NAV_OFFMESH_LINKS, NAV_AREA_CROUCH, NAV_AREA_DOORWAY,
    NAV_AREA_LADDER, NAV_AREA_MINEABLE, NAV_AREA_OUTDOOR, NAV_AREA_PRONE, NAV_AREA_STAIR,
    NAV_AREA_WALKABLE, NAV_AREA_WATER, nav_area_with_gate_id,
};
use etgold_bsp::{BspMap, EGW_HARD_COORD_BOUND};
use etgold_physics::{
    CONTENTS_DONOTENTER, CONTENTS_WATER, CollisionWorld, IbspCollisionWorld, SURF_LADDER, SURF_SKY,
};
use glam::Vec3;

use crate::config::{
    BakeDeadline, CellSpan, DEFAULT_NAV_TILE_SIZE, DIR_OFFSETS, DIR_OPPOSITE, MASK_HAZARD_CONTENTS,
    MASK_WALKABLE_SOLID, MAX_BSP_LAYERS_PER_COLUMN, NavBakeConfig, NavBakeError, TileGridSpec,
};
use crate::egw::{horizontal_step_clear, spans_vertically_connectable};
use crate::offmesh::collect_step_and_drop_offmesh_links;
use crate::poly_builder::{
    build_portal_links, build_tiles_from_spans, compute_clearance_and_vehicle_flags,
    compute_nav_world_bounds_from_tiles,
};

use geometry::{
    CoarseBspIndex, DynamicGateKindBsp, DynamicGateVolume, collect_dynamic_gate_volumes,
    collect_open_leaves, collect_solid_hints, compute_bsp_tile_grid, is_mineable_surface,
    is_outdoor_sky_above, should_prune_with_open_leaves,
};
use offmesh::{
    collect_bsp_doorway_offmesh_links, collect_bsp_ladder_offmesh_links,
    collect_bsp_trigger_offmesh_links,
};

/// Compute the deterministic CRC32 checksum of raw IBSP v47 `.bsp` bytes (used as the cache key
/// suffix in `<fs_homepath>/navcache/<map>_<bsp_crc>.egwnav`).
#[inline]
#[must_use]
pub fn bsp_cache_crc(bsp_bytes: &[u8]) -> u32 {
    crc32fast::hash(bsp_bytes)
}

/// Extract the raw Lump 0 entity definition string from `raw_bytes` using `bsp.header.lumps[0]`,
/// safely handling truncated or non-UTF-8 slices without panicking.
#[must_use]
pub fn extract_bsp_entity_lump(raw_bytes: &[u8], bsp: &BspMap) -> String {
    let entry = bsp.header.lumps[0];
    if let (Ok(off), Ok(len)) = (usize::try_from(entry.offset), usize::try_from(entry.length))
        && let Some(end) = off.checked_add(len)
        && let Some(slice) = raw_bytes.get(off..end)
    {
        return String::from_utf8_lossy(slice)
            .trim_end_matches('\0')
            .to_owned();
    }
    String::new()
}

/// Parse raw IBSP v47 `.bsp` bytes and bake a bounded `ENAV1` [`EgwNavMesh`].
///
/// # Errors
/// Returns [`NavBakeError`] if parsing, configuration validation, budget enforcement, or navmesh
/// validation fails.
pub fn bake_bsp_navmesh_bytes(
    bsp_bytes: &[u8],
    config: &NavBakeConfig,
) -> Result<EgwNavMesh, NavBakeError> {
    config.validate()?;
    let bsp = BspMap::parse(bsp_bytes)
        .map_err(|err| NavBakeError::InvalidInput(format!("parse IBSP v47: {err}")))?;
    let raw_entities = extract_bsp_entity_lump(bsp_bytes, &bsp);
    bake_bsp_navmesh(&bsp, &raw_entities, config)
}

/// Construct an [`IbspCollisionWorld`] from `bsp` and bake a bounded `ENAV1` [`EgwNavMesh`].
///
/// # Errors
/// Returns [`NavBakeError`] if configuration validation, budget enforcement, or navmesh validation
/// fails.
pub fn bake_bsp_navmesh(
    bsp: &BspMap,
    raw_entities: &str,
    config: &NavBakeConfig,
) -> Result<EgwNavMesh, NavBakeError> {
    config.validate()?;
    let world = IbspCollisionWorld::from_bsp(bsp, raw_entities);
    bake_bsp_navmesh_from_world(bsp, &world, config)
}

/// Deterministically bake a tiled [`EgwNavMesh`] (`ENAV1`) directly over an already-constructed
/// [`IbspCollisionWorld`] and its parsed [`BspMap`].
///
/// # Errors
/// Returns [`NavBakeError`] if configuration validation, budget enforcement, or navmesh validation
/// fails.
pub fn bake_bsp_navmesh_from_world(
    bsp: &BspMap,
    world: &IbspCollisionWorld,
    config: &NavBakeConfig,
) -> Result<EgwNavMesh, NavBakeError> {
    config.validate()?;
    let deadline = BakeDeadline::start(config.budget.max_bake_time_ms);

    let open_leaves = collect_open_leaves(bsp);
    let use_open_leaf_pruning = should_prune_with_open_leaves(bsp, &open_leaves);
    let solid_hints = collect_solid_hints(bsp);
    let gates = collect_dynamic_gate_volumes(bsp, world);

    let fallback_mins = bsp
        .models
        .first()
        .map(|m| m.mins)
        .filter(|v| v.is_finite())
        .unwrap_or(Vec3::ZERO)
        .clamp(
            Vec3::splat(-EGW_HARD_COORD_BOUND),
            Vec3::splat(EGW_HARD_COORD_BOUND),
        );
    let fallback_maxs = bsp
        .models
        .first()
        .map(|m| m.maxs)
        .filter(|v| v.is_finite())
        .unwrap_or(Vec3::ZERO)
        .clamp(
            Vec3::splat(-EGW_HARD_COORD_BOUND),
            Vec3::splat(EGW_HARD_COORD_BOUND),
        )
        .max(fallback_mins);

    let Some(grid) = compute_bsp_tile_grid(
        bsp,
        &open_leaves,
        &solid_hints,
        &gates,
        use_open_leaf_pruning,
        config,
    ) else {
        let empty = EgwNavMesh {
            version: ENAV_FORMAT_VERSION,
            origin_xy: [fallback_mins.x, fallback_mins.y],
            tile_size: config.tile_size.unwrap_or(DEFAULT_NAV_TILE_SIZE),
            grid_dims: [0, 0],
            agent_radius: config.agent_radius,
            agent_height: config.agent_height,
            agent_crouch_height: config.agent_crouch_height,
            max_step_height: config.max_step_height,
            world_mins: fallback_mins,
            world_maxs: fallback_maxs,
            tiles: Vec::new(),
            offmesh_links: Vec::new(),
        };
        empty.validate()?;
        return Ok(empty);
    };

    let global_cols = grid.cols * grid.cells_per_tile;
    let global_rows = grid.rows * grid.cells_per_tile;
    let total_cells = global_cols * global_rows;

    let spatial = CoarseBspIndex::build(
        &grid,
        open_leaves,
        solid_hints,
        gates,
        use_open_leaf_pruning,
        config.agent_radius + grid.cell_size,
    );

    let mut columns: Vec<Vec<CellSpan>> = Vec::with_capacity(total_cells);
    let mut total_spans = 0usize;
    let mut col_idx = 0usize;
    let mut probe_scratch: Vec<f32> = Vec::with_capacity(32);

    for gy in 0..global_rows {
        let wy = grid.origin_xy[1] + (gy as f32 + 0.5) * grid.cell_size;
        for gx in 0..global_cols {
            if (col_idx & 255) == 0 {
                deadline.check()?;
            }
            col_idx += 1;
            let wx = grid.origin_xy[0] + (gx as f32 + 0.5) * grid.cell_size;
            let mut spans = if total_spans >= config.budget.max_total_spans {
                Vec::new()
            } else {
                sample_bsp_column(world, &spatial, &grid, wx, wy, config, &mut probe_scratch)
            };
            let room = config.budget.max_total_spans.saturating_sub(total_spans);
            spans.truncate(room);
            total_spans += spans.len();
            columns.push(spans);
        }
    }

    deadline.check()?;
    connect_bsp_span_neighbors(
        world,
        &grid,
        global_cols,
        global_rows,
        config,
        deadline,
        &mut columns,
    )?;

    deadline.check()?;
    compute_clearance_and_vehicle_flags(
        &grid,
        global_cols,
        global_rows,
        config,
        None,
        &mut columns,
    );

    let (mut tiles, poly_rects, rect_spans) =
        build_tiles_from_spans(&grid, global_cols, config, deadline, &mut columns)?;

    deadline.check()?;
    build_portal_links(
        &grid,
        global_cols,
        &columns,
        &poly_rects,
        &rect_spans,
        &mut tiles,
    );

    let (world_mins, world_maxs) =
        compute_nav_world_bounds_from_tiles(fallback_mins, fallback_maxs, &tiles);

    let mut mesh = EgwNavMesh {
        version: ENAV_FORMAT_VERSION,
        origin_xy: grid.origin_xy,
        tile_size: grid.tile_size,
        grid_dims: [grid.cols as u16, grid.rows as u16],
        agent_radius: config.agent_radius,
        agent_height: config.agent_height,
        agent_crouch_height: config.agent_crouch_height,
        max_step_height: config.max_step_height,
        world_mins,
        world_maxs,
        tiles,
        offmesh_links: Vec::new(),
    };

    deadline.check()?;
    let mut offmesh_links = Vec::new();
    collect_bsp_ladder_offmesh_links(
        bsp,
        world,
        &mesh,
        grid.cell_size,
        config,
        &mut offmesh_links,
    );
    collect_bsp_trigger_offmesh_links(
        bsp,
        world,
        &mesh,
        grid.cell_size,
        config,
        &mut offmesh_links,
    );
    collect_bsp_doorway_offmesh_links(
        &spatial.gates,
        &mesh,
        grid.cell_size,
        config,
        &mut offmesh_links,
    );
    collect_step_and_drop_offmesh_links(
        world,
        &grid,
        global_cols,
        global_rows,
        &columns,
        config,
        &mut offmesh_links,
    );
    offmesh_links.truncate(MAX_NAV_OFFMESH_LINKS);
    mesh.offmesh_links = offmesh_links;

    mesh.validate()?;
    Ok(mesh)
}

#[allow(clippy::too_many_arguments)]
fn sample_bsp_column(
    world: &IbspCollisionWorld,
    spatial: &CoarseBspIndex,
    grid: &TileGridSpec,
    wx: f32,
    wy: f32,
    config: &NavBakeConfig,
    probe_zs: &mut Vec<f32>,
) -> Vec<CellSpan> {
    let bin = spatial.bin_index(wx, wy);
    probe_zs.clear();

    let bot_z = (grid.min_z - 32.0).max(-EGW_HARD_COORD_BOUND);
    let top_z = (grid.max_z + config.agent_height + 32.0).min(EGW_HARD_COORD_BOUND);

    if spatial.use_open_leaf_pruning {
        let mut covered = false;
        for &leaf_idx in spatial.bin_open_leaves(bin) {
            let leaf = &spatial.open_leaves[leaf_idx];
            if wx >= leaf.mins.x - 1.0
                && wx <= leaf.maxs.x + 1.0
                && wy >= leaf.mins.y - 1.0
                && wy <= leaf.maxs.y + 1.0
            {
                covered = true;
                let hi = (leaf.maxs.z - 2.0).max(leaf.mins.z + 1.0);
                probe_zs.push(hi);
                if leaf.maxs.z - leaf.mins.z > config.agent_height {
                    probe_zs.push((leaf.mins.z + leaf.maxs.z) * 0.5);
                }
            }
        }
        if !covered {
            return Vec::new();
        }
    } else {
        probe_zs.push(top_z);
    }

    // Add underside Z hints for static solid brushes and Bezier patches overlapping `(wx, wy)` so
    // detail bridges, catwalks, and archways inside tall leaves still discover floors underneath.
    for &hint_idx in spatial.bin_solid_hints(bin) {
        let hint = &spatial.solid_hints[hint_idx];
        if wx >= hint.mins.x - 1.0
            && wx <= hint.maxs.x + 1.0
            && wy >= hint.mins.y - 1.0
            && wy <= hint.maxs.y + 1.0
        {
            if !spatial.use_open_leaf_pruning {
                probe_zs.push((hint.maxs.z + config.agent_crouch_height + 2.0).min(top_z));
            }
            let under = hint.mins.z - 2.0;
            if under > bot_z + 1.0 {
                probe_zs.push(under);
            }
        }
    }

    probe_zs.sort_by(|a, b| b.total_cmp(a));
    probe_zs.dedup_by(|a, b| (*a - *b).abs() < 2.0);

    let bin_gates = spatial.bin_gates(bin);
    let mut spans: Vec<CellSpan> = Vec::new();

    // Walk descending air candidate heights to discover all stacked walkable stories/tunnels.
    let mut next_probe_idx = 0usize;
    let mut min_next_z = f32::INFINITY;
    let mut layers_tested = 0usize;

    while next_probe_idx < probe_zs.len() && layers_tested < MAX_BSP_LAYERS_PER_COLUMN {
        let cand_z = probe_zs[next_probe_idx];
        next_probe_idx += 1;
        if cand_z >= min_next_z - 1.0 || cand_z <= bot_z + 1.0 {
            continue;
        }
        // Only start downward floor rays from non-solid space.
        let start_contents = world.point_contents(Vec3::new(wx, wy, cand_z), 0);
        if (start_contents & MASK_WALKABLE_SOLID) != 0 {
            continue;
        }
        layers_tested += 1;

        let ray = world.box_trace(
            Vec3::new(wx, wy, cand_z),
            Vec3::new(wx, wy, bot_z),
            Vec3::ZERO,
            Vec3::ZERO,
            0,
            MASK_WALKABLE_SOLID,
        );
        if ray.start_solid || ray.all_solid {
            continue;
        }
        if ray.fraction >= 1.0 {
            // Unobstructed all the way down to `bot_z` — no lower surfaces in this column.
            break;
        }

        let floor_z = ray.end_pos.z;
        min_next_z = floor_z - 1.0;

        let normal = ray.plane_normal.normalize_or_zero();
        let walkable_surface = normal.z >= config.min_walk_normal
            && (ray.surface_flags & SURF_SKY) == 0
            && (ray.contents & CONTENTS_DONOTENTER) == 0;
        let dup = spans
            .iter()
            .any(|s| (s.z - floor_z).abs() < config.agent_prone_height * 0.5);

        if walkable_surface
            && !dup
            && let Some(span) = evaluate_bsp_floor_span(
                world,
                spatial,
                bin_gates,
                grid,
                wx,
                wy,
                floor_z,
                normal,
                ray.surface_flags,
                None,
                config,
            )
        {
            spans.push(span);
        }
    }

    // Also probe walkable top decks of constructible inline brush models (`func_constructible`)
    // overlapping `(wx, wy)` so constructible bridges/ramps bake walkable polygons tagged with
    // their `*N` dynamic gate ID.
    for &gate_idx in bin_gates {
        let gate = &spatial.gates[gate_idx];
        if gate.kind != DynamicGateKindBsp::Constructible {
            continue;
        }
        if wx < gate.mins.x - 1.0
            || wx > gate.maxs.x + 1.0
            || wy < gate.mins.y - 1.0
            || wy > gate.maxs.y + 1.0
        {
            continue;
        }
        let start_z = (gate.maxs.z + config.max_step_height + 4.0).min(top_z);
        let end_z = (gate.mins.z - 4.0).max(bot_z);
        let tr = world.transformed_box_trace(
            Vec3::new(wx, wy, start_z),
            Vec3::new(wx, wy, end_z),
            Vec3::ZERO,
            Vec3::ZERO,
            usize::from(gate.model_idx),
            MASK_WALKABLE_SOLID,
            gate.origin,
            gate.angles_deg,
        );
        if tr.start_solid || tr.all_solid || tr.fraction >= 1.0 {
            continue;
        }
        let floor_z = tr.end_pos.z;
        let normal = tr.plane_normal.normalize_or_zero();
        if normal.z < config.min_walk_normal || (tr.surface_flags & SURF_SKY) != 0 {
            continue;
        }
        if spans
            .iter()
            .any(|s| (s.z - floor_z).abs() < config.agent_prone_height * 0.5)
        {
            continue;
        }
        if let Some(span) = evaluate_bsp_floor_span(
            world,
            spatial,
            bin_gates,
            grid,
            wx,
            wy,
            floor_z,
            normal,
            tr.surface_flags,
            Some(gate),
            config,
        ) {
            spans.push(span);
        }
    }

    spans.sort_by(|a, b| a.z.total_cmp(&b.z));
    spans
}

#[allow(clippy::too_many_arguments)]
fn evaluate_bsp_floor_span(
    world: &IbspCollisionWorld,
    spatial: &CoarseBspIndex,
    bin_gates: &[usize],
    grid: &TileGridSpec,
    wx: f32,
    wy: f32,
    floor_z: f32,
    normal: Vec3,
    surface_flags: u32,
    constructible_floor: Option<&DynamicGateVolume>,
    config: &NavBakeConfig,
) -> Option<CellSpan> {
    let hull_r = config.agent_radius;
    let step_h = config.max_step_height;
    let foot_mins = Vec3::new(-hull_r, -hull_r, 0.0);
    let foot_maxs = Vec3::new(hull_r, hull_r, 2.0);
    let nudge = (grid.cell_size * 0.25).min(8.0);
    let offsets = [
        (0.0_f32, 0.0_f32),
        (nudge, 0.0),
        (-nudge, 0.0),
        (0.0, nudge),
        (0.0, -nudge),
    ];

    // Verify a full W:ET `±18u` hull can stand on this floor (trying small lateral sub-cell nudges
    // if the exact cell center clips a narrow 48u doorway or crouch vent wall).
    let mut fitted: Option<(f32, f32, f32)> = None;
    for (ox, oy) in offsets {
        let px = wx + ox;
        let py = wy + oy;
        let rest_z = if let Some(gate) = constructible_floor {
            let foot = world.transformed_box_trace(
                Vec3::new(px, py, floor_z + step_h + 2.0),
                Vec3::new(px, py, floor_z - 2.0),
                foot_mins,
                foot_maxs,
                usize::from(gate.model_idx),
                MASK_WALKABLE_SOLID,
                gate.origin,
                gate.angles_deg,
            );
            if foot.start_solid || foot.all_solid || foot.fraction >= 1.0 {
                continue;
            }
            // Ensure worldspawn solid geometry does not block the hull standing on the deck.
            let world_chk = world.box_trace(
                Vec3::new(px, py, foot.end_pos.z + 1.0),
                Vec3::new(px, py, foot.end_pos.z + 1.0),
                foot_mins,
                foot_maxs,
                0,
                MASK_WALKABLE_SOLID,
            );
            if world_chk.start_solid || world_chk.all_solid {
                continue;
            }
            foot.end_pos.z
        } else {
            let foot = world.box_trace(
                Vec3::new(px, py, floor_z + step_h + 2.0),
                Vec3::new(px, py, floor_z - 2.0),
                foot_mins,
                foot_maxs,
                0,
                MASK_WALKABLE_SOLID,
            );
            if foot.start_solid
                || foot.all_solid
                || foot.fraction >= 1.0
                || foot.end_pos.z > floor_z + step_h + 1.0
            {
                continue;
            }
            foot.end_pos.z
        };
        fitted = Some((px, py, rest_z));
        break;
    }

    let (px, py, rest_z) = fitted?;

    // Measure vertical headroom for exact W:ET standing (72u) / crouch (48u) / prone (40u) stances.
    let up_end_z = rest_z + (config.agent_height - 2.0).max(2.0);
    let mut up = world.box_trace(
        Vec3::new(px, py, rest_z + 0.5),
        Vec3::new(px, py, up_end_z),
        foot_mins,
        foot_maxs,
        0,
        MASK_WALKABLE_SOLID,
    );
    if up.start_solid || up.all_solid {
        up = world.box_trace(
            Vec3::new(px, py, rest_z + 2.0),
            Vec3::new(px, py, up_end_z),
            foot_mins,
            foot_maxs,
            0,
            MASK_WALKABLE_SOLID,
        );
        if up.start_solid || up.all_solid {
            return None;
        }
    }

    let ceiling_z = up.end_pos.z + 2.0;
    let headroom = ceiling_z - rest_z;
    let mut area_flags = if headroom >= config.agent_height - 1.0 {
        NAV_AREA_WALKABLE
    } else if headroom >= config.agent_crouch_height - 1.0 {
        NAV_AREA_WALKABLE | NAV_AREA_CROUCH
    } else if headroom >= config.agent_prone_height - 1.0 {
        NAV_AREA_WALKABLE | NAV_AREA_PRONE
    } else {
        return None;
    };

    // Check water & hazard volumes at ankle and waist height.
    let contents_low = world.point_contents(Vec3::new(px, py, floor_z + 4.0), 0);
    let contents_mid = world.point_contents(Vec3::new(px, py, floor_z + 16.0), 0);
    let contents = contents_low | contents_mid;
    if (contents & MASK_HAZARD_CONTENTS) != 0 {
        return None;
    }
    let in_water = (contents & CONTENTS_WATER) != 0;
    if in_water {
        area_flags |= NAV_AREA_WATER;
    }
    if (surface_flags & SURF_LADDER) != 0 {
        area_flags |= NAV_AREA_LADDER;
    }
    if is_mineable_surface(surface_flags, in_water) {
        area_flags |= NAV_AREA_MINEABLE;
    }

    // Check open sky (`SURF_SKY`) directly overhead only when standing headroom is unobstructed.
    if (area_flags & (NAV_AREA_CROUCH | NAV_AREA_PRONE)) == 0
        && is_outdoor_sky_above(world, px, py, floor_z, grid.max_z)
    {
        area_flags |= NAV_AREA_OUTDOOR;
    }

    // Tag dynamic inline brush model gate IDs (`*N`) and doorway flags deterministically.
    if let Some(gate) = constructible_floor {
        area_flags = nav_area_with_gate_id(area_flags, gate.model_idx);
    } else {
        let mut matched_gate_id: Option<u16> = None;
        let pad = config.agent_radius * 0.75;
        for &gate_idx in bin_gates {
            let gate = &spatial.gates[gate_idx];
            // Elevated constructible decks (bridges/ramps) tag their own walkable deck surface via
            // `constructible_floor` above; never tag the ground/water floor beneath an elevated
            // bridge so bots can still pass underneath while unbuilt.
            if gate.kind == DynamicGateKindBsp::Constructible
                && gate.mins.z > floor_z + config.max_step_height
            {
                continue;
            }
            if wx >= gate.mins.x - pad
                && wx <= gate.maxs.x + pad
                && wy >= gate.mins.y - pad
                && wy <= gate.maxs.y + pad
                && floor_z <= gate.maxs.z + 8.0
                && floor_z + config.agent_height >= gate.mins.z
            {
                if gate.kind == DynamicGateKindBsp::Door {
                    area_flags |= NAV_AREA_DOORWAY;
                }
                if matched_gate_id.is_none_or(|prev| gate.model_idx < prev) {
                    matched_gate_id = Some(gate.model_idx);
                }
            }
        }
        if let Some(gate_id) = matched_gate_id {
            area_flags = nav_area_with_gate_id(area_flags, gate_id);
        }
    }

    Some(CellSpan {
        z: floor_z,
        rest_z,
        normal,
        area_flags,
        clearance_radius: config.agent_radius,
        neighbors: [None; 4],
        poly: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn connect_bsp_span_neighbors(
    world: &IbspCollisionWorld,
    grid: &TileGridSpec,
    global_cols: usize,
    global_rows: usize,
    config: &NavBakeConfig,
    deadline: BakeDeadline,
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
                        } else if dz <= config.max_stair_link_height
                            && best_stair.is_none_or(|(_, best_dz)| dz < best_dz)
                        {
                            best_stair = Some((sb, dz));
                        }
                    }

                    if let Some((sb, _)) = best_direct {
                        let span_a = &columns[idx_a][sa];
                        let span_b = &columns[idx_b][sb];
                        if horizontal_step_clear(world, wx, wy, nwx, nwy, span_a, span_b, config) {
                            let is_step = (span_a.z - span_b.z).abs() >= 6.0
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

#[allow(clippy::too_many_arguments)]
fn midpoint_stair_clear(
    world: &IbspCollisionWorld,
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
