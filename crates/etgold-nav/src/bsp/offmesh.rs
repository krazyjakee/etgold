use std::collections::BTreeMap;

use etgold_bsp::navmesh::{
    EgwNavMesh, MAX_NAV_OFFMESH_LINKS, NAV_AREA_DOORWAY, NAV_AREA_JUMP_PAD, NAV_AREA_TELEPORT,
    NavOffMeshLink, nav_area_with_gate_id,
};
use etgold_bsp::{BspMap, EGW_HARD_COORD_BOUND};
use etgold_physics::{CollisionWorld, IbspCollisionWorld, SURF_LADDER};
use glam::Vec3;

use super::geometry::{
    DynamicGateKindBsp, DynamicGateVolume, compute_bsp_brush_axial_bounds, transformed_aabb,
};
use crate::config::{MASK_WALKABLE_SOLID, NavBakeConfig};
use crate::offmesh::{
    clip_planes_face, emit_ladder_face_link, find_poly_near_z, snap_endpoint_near_z,
};

/// Emit bidirectional `NAV_AREA_LADDER` off-mesh links from vertical `SURF_LADDER` brush faces
/// in the IBSP v47 worldspawn geometry.
pub(super) fn collect_bsp_ladder_offmesh_links(
    bsp: &BspMap,
    world: &IbspCollisionWorld,
    mesh: &EgwNavMesh,
    cell_size: f32,
    config: &NavBakeConfig,
    out: &mut Vec<NavOffMeshLink>,
) {
    let attach_dist = (cell_size * 2.5 + config.agent_radius).max(64.0);
    let stand_offset = config.agent_radius + 8.0;

    let brush_range = bsp
        .models
        .first()
        .and_then(|m| {
            let start = usize::try_from(m.first_brush).ok()?.min(bsp.brushes.len());
            let count = usize::try_from(m.num_brushes).ok()?;
            Some(start..start.saturating_add(count).min(bsp.brushes.len()))
        })
        .unwrap_or(0..bsp.brushes.len());

    let mut planes: Vec<(Vec3, f32)> = Vec::new();
    let mut ladder_side_indices: Vec<usize> = Vec::new();

    for brush in &bsp.brushes[brush_range] {
        if out.len() >= MAX_NAV_OFFMESH_LINKS {
            break;
        }
        let (Ok(first), Ok(count)) = (
            usize::try_from(brush.first_side),
            usize::try_from(brush.num_sides),
        ) else {
            continue;
        };
        let end = first.saturating_add(count).min(bsp.brush_sides.len());
        let sides = &bsp.brush_sides[first..end];

        ladder_side_indices.clear();
        for (local_idx, side) in sides.iter().enumerate() {
            let surf = usize::try_from(side.shader_num)
                .ok()
                .and_then(|idx| bsp.shaders.get(idx))
                .map_or(0, |s| s.surface_flags as u32);
            if (surf & SURF_LADDER) != 0 {
                ladder_side_indices.push(local_idx);
            }
        }
        if ladder_side_indices.is_empty() {
            continue;
        }

        planes.clear();
        let mut valid_planes = true;
        for side in sides {
            let Some(plane) = usize::try_from(side.plane_num)
                .ok()
                .and_then(|idx| bsp.planes.get(idx))
            else {
                valid_planes = false;
                break;
            };
            planes.push((plane.normal, plane.dist));
        }
        if !valid_planes || planes.len() < 4 {
            continue;
        }

        let axial_bounds = compute_bsp_brush_axial_bounds(bsp, sides);
        for &side_local_idx in &ladder_side_indices {
            let normal = planes[side_local_idx].0.normalize_or_zero();
            if normal == Vec3::ZERO || normal.z.abs() >= 0.35 {
                continue;
            }
            let face_verts = clip_planes_face(&planes, side_local_idx, axial_bounds);
            if !ladder_face_is_climbable_side(&face_verts, normal, world, stand_offset) {
                continue;
            }
            emit_ladder_face_link(
                &face_verts,
                normal,
                mesh,
                attach_dist,
                stand_offset,
                config,
                out,
            );
        }
    }
}

/// Filter out thin side-edge faces (`width < 12u`) and back faces embedded inside solid walls on
/// brushes where all 6 sides carry `textures/common/ladder`.
fn ladder_face_is_climbable_side(
    face_verts: &[Vec3],
    normal: Vec3,
    world: &IbspCollisionWorld,
    stand_offset: f32,
) -> bool {
    if face_verts.len() < 3 {
        return false;
    }
    let n_xy = Vec3::new(normal.x, normal.y, 0.0).normalize_or_zero();
    if n_xy == Vec3::ZERO {
        return false;
    }
    let tangent = Vec3::new(-n_xy.y, n_xy.x, 0.0);
    let mut min_t = f32::INFINITY;
    let mut max_t = f32::NEG_INFINITY;
    let mut z_bot = f32::INFINITY;
    let mut z_top = f32::NEG_INFINITY;
    let mut sum_xy = Vec3::ZERO;
    for &v in face_verts {
        if !v.is_finite() {
            return false;
        }
        let proj = v.dot(tangent);
        min_t = min_t.min(proj);
        max_t = max_t.max(proj);
        z_bot = z_bot.min(v.z);
        z_top = z_top.max(v.z);
        sum_xy += Vec3::new(v.x, v.y, 0.0);
    }
    if (max_t - min_t) < 12.0 {
        return false;
    }
    let center_xy = sum_xy / face_verts.len() as f32;
    let mid_z = (z_bot + z_top) * 0.5;
    let probe = Vec3::new(
        center_xy.x + n_xy.x * stand_offset,
        center_xy.y + n_xy.y * stand_offset,
        mid_z,
    );
    (world.point_contents(probe, 0) & MASK_WALKABLE_SOLID) == 0
}

/// Emit one-way off-mesh links for `trigger_push` jump pads (`NAV_AREA_JUMP_PAD`) and
/// `trigger_teleport` teleporters (`NAV_AREA_TELEPORT`) by resolving each trigger's `"target"`
/// against entity `"targetname"` origins.
pub(super) fn collect_bsp_trigger_offmesh_links(
    bsp: &BspMap,
    world: &IbspCollisionWorld,
    mesh: &EgwNavMesh,
    cell_size: f32,
    config: &NavBakeConfig,
    out: &mut Vec<NavOffMeshLink>,
) {
    if out.len() >= MAX_NAV_OFFMESH_LINKS {
        return;
    }

    let mut targets: BTreeMap<String, Vec3> = BTreeMap::new();
    for ent in &bsp.entities {
        let Some(name) = ent
            .get("targetname")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if let Some(origin) = ent.origin().filter(|v| v.is_finite()) {
            targets.entry(name.to_ascii_lowercase()).or_insert(origin);
        }
    }
    if targets.is_empty() {
        return;
    }

    let attach_dist = (cell_size * 3.0 + config.agent_radius).max(96.0);
    let bound = Vec3::splat(EGW_HARD_COORD_BOUND);

    for ent in &bsp.entities {
        if out.len() >= MAX_NAV_OFFMESH_LINKS {
            break;
        }
        let Some(classname) = ent.classname() else {
            continue;
        };
        let area_flags = if classname.eq_ignore_ascii_case("trigger_push") {
            NAV_AREA_JUMP_PAD
        } else if classname.eq_ignore_ascii_case("trigger_teleport") {
            NAV_AREA_TELEPORT
        } else {
            continue;
        };

        let Some(target_name) = ent.get("target").map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(&target_origin) = targets.get(&target_name.to_ascii_lowercase()) else {
            continue;
        };

        let start_probe = if let Some(model_idx) = ent.inline_model_index().filter(|&m| m > 0)
            && let Some((lmin, lmax)) = world
                .inline_model_bounds(model_idx)
                .or_else(|| bsp.models.get(model_idx).map(|m| (m.mins, m.maxs)))
        {
            let origin = ent.origin().filter(|v| v.is_finite()).unwrap_or(Vec3::ZERO);
            let angles = ent.angles().filter(|v| v.is_finite()).unwrap_or(Vec3::ZERO);
            let (wmin, wmax) = transformed_aabb(lmin, lmax, origin, angles);
            Vec3::new((wmin.x + wmax.x) * 0.5, (wmin.y + wmax.y) * 0.5, wmin.z)
        } else if let Some(origin) = ent.origin().filter(|v| v.is_finite()) {
            origin
        } else {
            continue;
        };

        let start_probe = start_probe.clamp(-bound, bound);
        let end_probe = target_origin.clamp(-bound, bound);

        let (start, start_poly) =
            snap_endpoint_near_z(mesh, start_probe, start_probe.z, attach_dist, 128.0);
        let (end, end_poly) =
            snap_endpoint_near_z(mesh, end_probe, end_probe.z, attach_dist, 192.0);
        if start.distance(end) < 8.0 {
            continue;
        }

        let duplicate = out.iter().any(|existing| {
            existing.area_flags == area_flags
                && existing.start.distance(start) < config.agent_radius
                && existing.end.distance(end) < config.agent_radius
        });
        if !duplicate {
            out.push(NavOffMeshLink {
                start: start.clamp(-bound, bound),
                end: end.clamp(-bound, bound),
                radius: config.agent_radius,
                area_flags,
                bidirectional: false,
                start_poly,
                end_poly,
            });
        }
    }
}

/// Emit bidirectional doorway threshold off-mesh links (`NAV_AREA_DOORWAY | gate_id`) across
/// dynamic door inline models (`func_door`, `func_door_rotating`, `func_door_secret`).
pub(super) fn collect_bsp_doorway_offmesh_links(
    gates: &[DynamicGateVolume],
    mesh: &EgwNavMesh,
    cell_size: f32,
    config: &NavBakeConfig,
    out: &mut Vec<NavOffMeshLink>,
) {
    if out.len() >= MAX_NAV_OFFMESH_LINKS {
        return;
    }
    let attach_dist = (cell_size * 2.5 + config.agent_radius).max(64.0);
    let bound = Vec3::splat(EGW_HARD_COORD_BOUND);

    for gate in gates {
        if out.len() >= MAX_NAV_OFFMESH_LINKS {
            break;
        }
        if gate.kind != DynamicGateKindBsp::Door {
            continue;
        }
        let size = gate.maxs - gate.mins;
        let center_xy = (gate.mins + gate.maxs) * 0.5;
        let floor_z = gate.mins.z;

        // Traverse perpendicular to the door's thinner horizontal face.
        let (axis, half_thin) = if size.x <= size.y {
            (Vec3::X, size.x * 0.5)
        } else {
            (Vec3::Y, size.y * 0.5)
        };
        let offset = half_thin + config.agent_radius + 12.0;
        let probe_a = Vec3::new(
            center_xy.x - axis.x * offset,
            center_xy.y - axis.y * offset,
            floor_z,
        )
        .clamp(-bound, bound);
        let probe_b = Vec3::new(
            center_xy.x + axis.x * offset,
            center_xy.y + axis.y * offset,
            floor_z,
        )
        .clamp(-bound, bound);

        let hit_a = find_poly_near_z(mesh, probe_a, floor_z, attach_dist, config.agent_height);
        let hit_b = find_poly_near_z(mesh, probe_b, floor_z, attach_dist, config.agent_height);
        if hit_a.is_none() && hit_b.is_none() {
            continue;
        }
        let (start, start_poly) = match hit_a {
            Some((r, pt)) => (pt, Some(r)),
            None => (probe_a, None),
        };
        let (end, end_poly) = match hit_b {
            Some((r, pt)) => (pt, Some(r)),
            None => (probe_b, None),
        };
        if start.distance(end) < 8.0 {
            continue;
        }

        let area_flags = nav_area_with_gate_id(NAV_AREA_DOORWAY, gate.model_idx);
        let duplicate = out.iter().any(|existing| {
            existing.area_flags == area_flags
                && existing.start.distance(start) < config.agent_radius
                && existing.end.distance(end) < config.agent_radius
        });
        if !duplicate {
            out.push(NavOffMeshLink {
                start: start.clamp(-bound, bound),
                end: end.clamp(-bound, bound),
                radius: config.agent_radius,
                area_flags,
                bidirectional: true,
                start_poly,
                end_poly,
            });
        }
    }
}
