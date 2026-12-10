use etgold_bsp::navmesh::MAX_NAV_TILES;
use etgold_bsp::{BspMap, EGW_HARD_COORD_BOUND, FaceType};
use etgold_physics::{
    CONTENTS_SOLID, CollisionWorld, IbspCollisionWorld, SURF_CARPET, SURF_GLASS, SURF_GRASS,
    SURF_GRAVEL, SURF_LANDMINE, SURF_METAL, SURF_ROOF, SURF_SKY, SURF_SNOW, SURF_WOOD,
    angle_vectors,
};
use glam::Vec3;

use crate::config::{MASK_WALKABLE_SOLID, NavBakeConfig, TileGridSpec};

/// Classification of a dynamic inline brush model (`*N`) in an IBSP v47 map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DynamicGateKindBsp {
    Door,
    Constructible,
    ExplosiveOrBreakable,
    BrushModel,
}

/// World-space bounding volume and transform of a dynamic inline brush model (`*1`, `*2`, ...).
#[derive(Debug, Clone, Copy)]
pub(super) struct DynamicGateVolume {
    pub(super) model_idx: u16,
    pub(super) kind: DynamicGateKindBsp,
    pub(super) origin: Vec3,
    pub(super) angles_deg: Vec3,
    pub(super) mins: Vec3,
    pub(super) maxs: Vec3,
}

/// Axis-aligned bounding box of a navigable open BSP leaf (`cluster >= 0`).
#[derive(Debug, Clone, Copy)]
pub(super) struct OpenLeafAabb {
    pub(super) mins: Vec3,
    pub(super) maxs: Vec3,
}

/// Axis-aligned bounding box of a static solid brush or Bezier patch used for multi-layer Z hints.
#[derive(Debug, Clone, Copy)]
pub(super) struct SolidHintAabb {
    pub(super) mins: Vec3,
    pub(super) maxs: Vec3,
}

/// Coarse 2D spatial grid indexing open BSP leaves, solid brush/patch underside hints, and
/// dynamic inline brush model volumes so column voxelization stays O(1) per column.
pub(super) struct CoarseBspIndex {
    origin_xy: [f32; 2],
    bin_size: f32,
    cols: usize,
    rows: usize,
    pub(super) open_leaves: Vec<OpenLeafAabb>,
    pub(super) solid_hints: Vec<SolidHintAabb>,
    pub(super) gates: Vec<DynamicGateVolume>,
    open_leaves_by_bin: Vec<Vec<usize>>,
    solid_hints_by_bin: Vec<Vec<usize>>,
    gates_by_bin: Vec<Vec<usize>>,
    pub(super) use_open_leaf_pruning: bool,
}

impl CoarseBspIndex {
    pub(super) fn build(
        grid: &TileGridSpec,
        open_leaves: Vec<OpenLeafAabb>,
        solid_hints: Vec<SolidHintAabb>,
        gates: Vec<DynamicGateVolume>,
        use_open_leaf_pruning: bool,
        pad: f32,
    ) -> Self {
        let bin_size = (grid.tile_size * 0.25).clamp(128.0, 512.0);
        let world_w = grid.cols as f32 * grid.tile_size;
        let world_h = grid.rows as f32 * grid.tile_size;
        let cols = ((world_w / bin_size).ceil().max(1.0) as usize).min(256);
        let rows = ((world_h / bin_size).ceil().max(1.0) as usize).min(256);
        let actual_bin_size = (world_w / cols as f32).max(world_h / rows as f32).max(64.0);
        let total_bins = cols * rows;

        let mut open_leaves_by_bin = vec![Vec::new(); total_bins];
        for (idx, leaf) in open_leaves.iter().enumerate() {
            insert_aabb_into_bins(
                &mut open_leaves_by_bin,
                grid.origin_xy,
                actual_bin_size,
                cols,
                rows,
                leaf.mins - Vec3::splat(pad),
                leaf.maxs + Vec3::splat(pad),
                idx,
            );
        }

        let mut solid_hints_by_bin = vec![Vec::new(); total_bins];
        for (idx, hint) in solid_hints.iter().enumerate() {
            insert_aabb_into_bins(
                &mut solid_hints_by_bin,
                grid.origin_xy,
                actual_bin_size,
                cols,
                rows,
                hint.mins - Vec3::splat(pad),
                hint.maxs + Vec3::splat(pad),
                idx,
            );
        }

        let mut gates_by_bin = vec![Vec::new(); total_bins];
        for (idx, gate) in gates.iter().enumerate() {
            insert_aabb_into_bins(
                &mut gates_by_bin,
                grid.origin_xy,
                actual_bin_size,
                cols,
                rows,
                gate.mins - Vec3::splat(pad),
                gate.maxs + Vec3::splat(pad),
                idx,
            );
        }

        Self {
            origin_xy: grid.origin_xy,
            bin_size: actual_bin_size,
            cols,
            rows,
            open_leaves,
            solid_hints,
            gates,
            open_leaves_by_bin,
            solid_hints_by_bin,
            gates_by_bin,
            use_open_leaf_pruning,
        }
    }

    #[inline]
    pub(super) fn bin_index(&self, wx: f32, wy: f32) -> usize {
        let bx = (((wx - self.origin_xy[0]) / self.bin_size).floor() as isize)
            .clamp(0, self.cols as isize - 1) as usize;
        let by = (((wy - self.origin_xy[1]) / self.bin_size).floor() as isize)
            .clamp(0, self.rows as isize - 1) as usize;
        by * self.cols + bx
    }

    #[inline]
    pub(super) fn bin_open_leaves(&self, bin: usize) -> &[usize] {
        &self.open_leaves_by_bin[bin]
    }

    #[inline]
    pub(super) fn bin_solid_hints(&self, bin: usize) -> &[usize] {
        &self.solid_hints_by_bin[bin]
    }

    #[inline]
    pub(super) fn bin_gates(&self, bin: usize) -> &[usize] {
        &self.gates_by_bin[bin]
    }
}

#[allow(clippy::too_many_arguments)]
fn insert_aabb_into_bins(
    bins: &mut [Vec<usize>],
    origin_xy: [f32; 2],
    bin_size: f32,
    cols: usize,
    rows: usize,
    mins: Vec3,
    maxs: Vec3,
    item_idx: usize,
) {
    let world_max_x = origin_xy[0] + cols as f32 * bin_size;
    let world_max_y = origin_xy[1] + rows as f32 * bin_size;
    if maxs.x < origin_xy[0]
        || mins.x > world_max_x
        || maxs.y < origin_xy[1]
        || mins.y > world_max_y
    {
        return;
    }
    let bx0 = (((mins.x - origin_xy[0]) / bin_size).floor() as isize).clamp(0, cols as isize - 1)
        as usize;
    let bx1 = (((maxs.x - origin_xy[0]) / bin_size).floor() as isize).clamp(0, cols as isize - 1)
        as usize;
    let by0 = (((mins.y - origin_xy[1]) / bin_size).floor() as isize).clamp(0, rows as isize - 1)
        as usize;
    let by1 = (((maxs.y - origin_xy[1]) / bin_size).floor() as isize).clamp(0, rows as isize - 1)
        as usize;

    for by in by0..=by1 {
        let row_base = by * cols;
        for bx in bx0..=bx1 {
            bins[row_base + bx].push(item_idx);
        }
    }
}

pub(super) fn collect_open_leaves(bsp: &BspMap) -> Vec<OpenLeafAabb> {
    let bound = Vec3::splat(EGW_HARD_COORD_BOUND);
    let mut out = Vec::new();
    for leaf in &bsp.leaves {
        if leaf.cluster < 0 {
            continue;
        }
        let lo = Vec3::new(
            leaf.mins[0] as f32,
            leaf.mins[1] as f32,
            leaf.mins[2] as f32,
        );
        let hi = Vec3::new(
            leaf.maxs[0] as f32,
            leaf.maxs[1] as f32,
            leaf.maxs[2] as f32,
        );
        let mins = lo.min(hi).clamp(-bound, bound);
        let maxs = lo.max(hi).clamp(-bound, bound);
        if (maxs.x - mins.x) < 1.0 || (maxs.y - mins.y) < 1.0 || (maxs.z - mins.z) < 1.0 {
            continue;
        }
        out.push(OpenLeafAabb { mins, maxs });
    }
    out
}

/// Decide whether open-leaf pruning is safe: disable pruning if the map has no open leaves or if
/// spawn entities exist yet none lie inside an open leaf (e.g. a leaked or unvised community map).
pub(super) fn should_prune_with_open_leaves(bsp: &BspMap, open_leaves: &[OpenLeafAabb]) -> bool {
    if open_leaves.is_empty() {
        return false;
    }
    let mut spawn_count = 0usize;
    for ent in &bsp.entities {
        let Some(class) = ent.classname() else {
            continue;
        };
        let is_spawn = class.eq_ignore_ascii_case("info_player_deathmatch")
            || class.eq_ignore_ascii_case("info_player_start")
            || class.eq_ignore_ascii_case("team_CTF_redspawn")
            || class.eq_ignore_ascii_case("team_CTF_bluespawn")
            || class.eq_ignore_ascii_case("team_CTF_redplayer")
            || class.eq_ignore_ascii_case("team_CTF_blueplayer");
        if !is_spawn {
            continue;
        }
        let Some(origin) = ent.origin() else {
            continue;
        };
        spawn_count += 1;
        if open_leaves.iter().any(|l| {
            origin.x >= l.mins.x - 16.0
                && origin.x <= l.maxs.x + 16.0
                && origin.y >= l.mins.y - 16.0
                && origin.y <= l.maxs.y + 16.0
                && origin.z >= l.mins.z - 32.0
                && origin.z <= l.maxs.z + 32.0
        }) {
            return true;
        }
    }
    spawn_count == 0
}

/// Collect axial bounds for worldspawn solid brushes and solid Bezier patches (`FaceType::Patch`)
/// so multi-story detail bridges, catwalks, and curved patch arches get underside Z-resume hints.
pub(super) fn collect_solid_hints(bsp: &BspMap) -> Vec<SolidHintAabb> {
    let bound = Vec3::splat(EGW_HARD_COORD_BOUND);
    let mut out = Vec::new();

    // Worldspawn brushes (model 0, or all brushes if models lump is empty).
    let brush_range = bsp
        .models
        .first()
        .and_then(|m| {
            let start = usize::try_from(m.first_brush).ok()?.min(bsp.brushes.len());
            let count = usize::try_from(m.num_brushes).ok()?;
            Some(start..start.saturating_add(count).min(bsp.brushes.len()))
        })
        .unwrap_or(0..bsp.brushes.len());

    for brush in &bsp.brushes[brush_range] {
        let contents = usize::try_from(brush.shader_num)
            .ok()
            .and_then(|idx| bsp.shaders.get(idx))
            .map_or(0, |s| s.content_flags as u32);
        if (contents & MASK_WALKABLE_SOLID) == 0 {
            continue;
        }
        let Ok(first) = usize::try_from(brush.first_side) else {
            continue;
        };
        let Ok(count) = usize::try_from(brush.num_sides) else {
            continue;
        };
        let end = first.saturating_add(count).min(bsp.brush_sides.len());
        let Some((mins, maxs)) = compute_bsp_brush_axial_bounds(bsp, &bsp.brush_sides[first..end])
        else {
            continue;
        };
        let lo = mins.clamp(-bound, bound);
        let hi = maxs.clamp(-bound, bound);
        if lo.x <= hi.x && lo.y <= hi.y && lo.z <= hi.z {
            out.push(SolidHintAabb { mins: lo, maxs: hi });
        }
    }

    // Worldspawn Bezier patch colliders.
    let face_range = bsp
        .models
        .first()
        .and_then(|m| {
            let start = usize::try_from(m.first_face).ok()?.min(bsp.faces.len());
            let count = usize::try_from(m.num_faces).ok()?;
            Some(start..start.saturating_add(count).min(bsp.faces.len()))
        })
        .unwrap_or(0..bsp.faces.len());

    for face in &bsp.faces[face_range] {
        if face.face_type != FaceType::Patch {
            continue;
        }
        let contents = usize::try_from(face.shader_num)
            .ok()
            .and_then(|idx| bsp.shaders.get(idx))
            .map_or(0, |s| s.content_flags as u32);
        if (contents & MASK_WALKABLE_SOLID) == 0 {
            continue;
        }
        let (Ok(first), Ok(count)) = (
            usize::try_from(face.first_vert),
            usize::try_from(face.num_verts),
        ) else {
            continue;
        };
        let Some(verts) = first
            .checked_add(count)
            .and_then(|end| bsp.draw_verts.get(first..end))
        else {
            continue;
        };
        if verts.is_empty() {
            continue;
        }
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for v in verts {
            if v.position.is_finite() {
                lo = lo.min(v.position);
                hi = hi.max(v.position);
            }
        }
        if lo.is_finite() && hi.is_finite() {
            out.push(SolidHintAabb {
                mins: lo.clamp(-bound, bound),
                maxs: hi.clamp(-bound, bound),
            });
        }
    }

    out
}

pub(super) fn compute_bsp_brush_axial_bounds(
    bsp: &BspMap,
    sides: &[etgold_bsp::BspBrushSide],
) -> Option<(Vec3, Vec3)> {
    let mut mins = [f32::NEG_INFINITY; 3];
    let mut maxs = [f32::INFINITY; 3];
    for side in sides {
        let plane = usize::try_from(side.plane_num)
            .ok()
            .and_then(|idx| bsp.planes.get(idx))?;
        let n = plane.normal;
        if !n.is_finite() || !plane.dist.is_finite() {
            continue;
        }
        if (n.x - 1.0).abs() < 1e-4 && n.y.abs() < 1e-4 && n.z.abs() < 1e-4 {
            maxs[0] = maxs[0].min(plane.dist);
        } else if (n.x + 1.0).abs() < 1e-4 && n.y.abs() < 1e-4 && n.z.abs() < 1e-4 {
            mins[0] = mins[0].max(-plane.dist);
        } else if (n.y - 1.0).abs() < 1e-4 && n.x.abs() < 1e-4 && n.z.abs() < 1e-4 {
            maxs[1] = maxs[1].min(plane.dist);
        } else if (n.y + 1.0).abs() < 1e-4 && n.x.abs() < 1e-4 && n.z.abs() < 1e-4 {
            mins[1] = mins[1].max(-plane.dist);
        } else if (n.z - 1.0).abs() < 1e-4 && n.x.abs() < 1e-4 && n.y.abs() < 1e-4 {
            maxs[2] = maxs[2].min(plane.dist);
        } else if (n.z + 1.0).abs() < 1e-4 && n.x.abs() < 1e-4 && n.y.abs() < 1e-4 {
            mins[2] = mins[2].max(-plane.dist);
        }
    }
    let lo = Vec3::from_array(mins);
    let hi = Vec3::from_array(maxs);
    if lo.is_finite() && hi.is_finite() && lo.x <= hi.x && lo.y <= hi.y && lo.z <= hi.z {
        Some((lo, hi))
    } else {
        None
    }
}

pub(super) fn collect_dynamic_gate_volumes(
    bsp: &BspMap,
    world: &IbspCollisionWorld,
) -> Vec<DynamicGateVolume> {
    let bound = Vec3::splat(EGW_HARD_COORD_BOUND);
    let mut volumes = Vec::new();
    for ent in &bsp.entities {
        let Some(classname) = ent.classname() else {
            continue;
        };
        let kind = if classname.eq_ignore_ascii_case("func_door")
            || classname.eq_ignore_ascii_case("func_door_rotating")
            || classname.eq_ignore_ascii_case("func_door_secret")
        {
            DynamicGateKindBsp::Door
        } else if classname.eq_ignore_ascii_case("func_constructible") {
            DynamicGateKindBsp::Constructible
        } else if classname.eq_ignore_ascii_case("func_explosive")
            || classname.eq_ignore_ascii_case("func_breakable")
        {
            DynamicGateKindBsp::ExplosiveOrBreakable
        } else if classname.eq_ignore_ascii_case("func_brushmodel") {
            DynamicGateKindBsp::BrushModel
        } else {
            continue;
        };

        let Some(model_idx_usize) = ent.inline_model_index() else {
            continue;
        };
        if model_idx_usize == 0 {
            continue;
        }
        let Ok(model_idx) = u16::try_from(model_idx_usize) else {
            continue;
        };
        let Some((local_mins, local_maxs)) = world
            .inline_model_bounds(model_idx_usize)
            .or_else(|| bsp.models.get(model_idx_usize).map(|m| (m.mins, m.maxs)))
        else {
            continue;
        };
        if !local_mins.is_finite() || !local_maxs.is_finite() {
            continue;
        }

        let origin = ent.origin().filter(|v| v.is_finite()).unwrap_or(Vec3::ZERO);
        let angles_deg = ent.angles().filter(|v| v.is_finite()).unwrap_or(Vec3::ZERO);
        let (wmins, wmaxs) = transformed_aabb(local_mins, local_maxs, origin, angles_deg);
        let mins = wmins.clamp(-bound, bound);
        let maxs = wmaxs.clamp(-bound, bound);
        if mins.x <= maxs.x && mins.y <= maxs.y && mins.z <= maxs.z {
            volumes.push(DynamicGateVolume {
                model_idx,
                kind,
                origin: origin.clamp(-bound, bound),
                angles_deg,
                mins,
                maxs,
            });
        }
    }

    volumes.sort_by(|a, b| {
        a.model_idx
            .cmp(&b.model_idx)
            .then_with(|| a.mins.x.total_cmp(&b.mins.x))
            .then_with(|| a.mins.y.total_cmp(&b.mins.y))
            .then_with(|| a.mins.z.total_cmp(&b.mins.z))
    });
    volumes.dedup_by_key(|v| v.model_idx);
    volumes
}

/// Transform a local-space AABB `[local_mins, local_maxs]` by id Tech 3 Euler `angles_deg` and
/// world `origin`, returning its tight world-space AABB.
pub(super) fn transformed_aabb(
    local_mins: Vec3,
    local_maxs: Vec3,
    origin: Vec3,
    angles_deg: Vec3,
) -> (Vec3, Vec3) {
    let lo = local_mins.min(local_maxs);
    let hi = local_mins.max(local_maxs);
    if angles_deg == Vec3::ZERO {
        return (origin + lo, origin + hi);
    }
    let (forward, right, up) = angle_vectors(angles_deg);
    let left = -right;
    let mut wmins = Vec3::splat(f32::INFINITY);
    let mut wmaxs = Vec3::splat(f32::NEG_INFINITY);
    for corner in 0..8 {
        let lx = if corner & 1 == 0 { lo.x } else { hi.x };
        let ly = if corner & 2 == 0 { lo.y } else { hi.y };
        let lz = if corner & 4 == 0 { lo.z } else { hi.z };
        let world_pt = origin + forward * lx + left * ly + up * lz;
        wmins = wmins.min(world_pt);
        wmaxs = wmaxs.max(world_pt);
    }
    (wmins, wmaxs)
}

pub(super) fn compute_bsp_tile_grid(
    bsp: &BspMap,
    open_leaves: &[OpenLeafAabb],
    solid_hints: &[SolidHintAabb],
    gates: &[DynamicGateVolume],
    use_open_leaf_pruning: bool,
    config: &NavBakeConfig,
) -> Option<TileGridSpec> {
    let bound = Vec3::splat(EGW_HARD_COORD_BOUND);
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);

    if use_open_leaf_pruning {
        for leaf in open_leaves {
            lo = lo.min(leaf.mins);
            hi = hi.max(leaf.maxs);
        }
    }

    if !lo.is_finite() || !hi.is_finite() {
        if let Some(m0) = bsp.models.first()
            && m0.mins.is_finite()
            && m0.maxs.is_finite()
        {
            lo = m0.mins.min(m0.maxs);
            hi = m0.mins.max(m0.maxs);
        }
        if !lo.is_finite() || !hi.is_finite() || (hi - lo).max_element() <= 0.1 {
            lo = Vec3::splat(f32::INFINITY);
            hi = Vec3::splat(f32::NEG_INFINITY);
            for h in solid_hints {
                lo = lo.min(h.mins);
                hi = hi.max(h.maxs);
            }
            for g in gates {
                lo = lo.min(g.mins);
                hi = hi.max(g.maxs);
            }
        }
    }

    if !lo.is_finite() || !hi.is_finite() {
        return None;
    }

    // Clamp to worldspawn model bounds when available and overlapping so out-of-range leaves can't
    // inflate bounds without inverting disjoint synthetic inputs.
    if let Some(m0) = bsp.models.first()
        && m0.mins.is_finite()
        && m0.maxs.is_finite()
    {
        let m_lo = m0.mins.min(m0.maxs).clamp(-bound, bound);
        let m_hi = m0.mins.max(m0.maxs).clamp(-bound, bound);
        if (m_hi.x - m_lo.x) >= 16.0
            && (m_hi.y - m_lo.y) >= 16.0
            && lo.x < m_hi.x
            && hi.x > m_lo.x
            && lo.y < m_hi.y
            && hi.y > m_lo.y
        {
            lo = lo.max(m_lo);
            hi = hi.min(m_hi);
        }
    }

    lo = lo.clamp(-bound, bound);
    hi = hi.clamp(-bound, bound);
    if lo.x > hi.x || lo.y > hi.y || lo.z > hi.z {
        return None;
    }

    let mut tile_size = config
        .tile_size
        .unwrap_or_else(|| config.max_auto_tile_size.min(1024.0))
        .max(64.0);

    let origin_xy = [lo.x, lo.y];
    let span_x = (hi.x - lo.x).max(tile_size.min(64.0));
    let span_y = (hi.y - lo.y).max(tile_size.min(64.0));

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

    Some(TileGridSpec {
        origin_xy,
        tile_size,
        cols,
        rows,
        cells_per_tile,
        cell_size,
        min_z: lo.z,
        max_z: hi.z,
    })
}

/// Returns `true` when `surface_flags` represent a soft ground surface suitable for Engineer
/// landmines (`SURF_LANDMINE` or soft grass/gravel/snow without rigid metal/wood/glass flags).
#[inline]
pub(super) fn is_mineable_surface(surface_flags: u32, in_water: bool) -> bool {
    if in_water {
        return false;
    }
    if (surface_flags & SURF_LANDMINE) != 0 {
        return true;
    }
    const SOFT_FLAGS: u32 = SURF_GRASS | SURF_GRAVEL | SURF_SNOW;
    const HARD_FLAGS: u32 = SURF_METAL | SURF_WOOD | SURF_GLASS | SURF_ROOF | SURF_CARPET;
    (surface_flags & SOFT_FLAGS) != 0 && (surface_flags & HARD_FLAGS) == 0
}

/// Cast a ray straight upward from `(wx, wy, floor_z + 16)` to check whether open sky (`SURF_SKY`)
/// is directly overhead (eligible for Field Ops airstrikes/artillery and Soldier mortars).
#[inline]
pub(super) fn is_outdoor_sky_above(
    world: &IbspCollisionWorld,
    wx: f32,
    wy: f32,
    floor_z: f32,
    world_max_z: f32,
) -> bool {
    let start_z = (floor_z + 16.0).clamp(-EGW_HARD_COORD_BOUND, EGW_HARD_COORD_BOUND);
    let end_z = (world_max_z + 512.0).clamp(start_z + 32.0, EGW_HARD_COORD_BOUND);
    let tr = world.box_trace(
        Vec3::new(wx, wy, start_z),
        Vec3::new(wx, wy, end_z),
        Vec3::ZERO,
        Vec3::ZERO,
        0,
        CONTENTS_SOLID,
    );
    !tr.start_solid && !tr.all_solid && ((tr.surface_flags & SURF_SKY) != 0 || tr.fraction >= 1.0)
}
