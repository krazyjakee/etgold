use std::collections::BTreeSet;

use etgold_bsp::navmesh::{
    EgwNavMesh, MAX_NAV_OFFMESH_LINKS, NAV_AREA_DROP, NAV_AREA_LADDER, NAV_AREA_STAIR,
    NavOffMeshLink, NavPolyRef,
};
use etgold_bsp::{EGW_HARD_COORD_BOUND, EgwManifest};
use etgold_physics::{CollisionWorld, SURF_LADDER};
use glam::Vec3;

use crate::config::{DIR_OFFSETS, MASK_WALKABLE_SOLID, NavBakeConfig, SpanColumns, TileGridSpec};

pub(crate) fn collect_egw_ladder_offmesh_links(
    manifest: &EgwManifest,
    mesh: &EgwNavMesh,
    cell_size: f32,
    config: &NavBakeConfig,
    out: &mut Vec<NavOffMeshLink>,
) {
    let attach_dist = (cell_size * 2.5 + config.agent_radius).max(64.0);
    let stand_offset = config.agent_radius + 8.0;

    for brush in &manifest.collision_brushes {
        let planes: Vec<(Vec3, f32)> = brush
            .planes
            .iter()
            .map(|p| (Vec3::from_array(p.normal), p.dist))
            .collect();
        let lo = Vec3::from_array(brush.mins).min(Vec3::from_array(brush.maxs));
        let hi = Vec3::from_array(brush.mins).max(Vec3::from_array(brush.maxs));

        for (p_idx, plane) in brush.planes.iter().enumerate() {
            if (plane.surface_flags & SURF_LADDER) == 0 {
                continue;
            }
            let normal = Vec3::from_array(plane.normal).normalize_or_zero();
            if normal == Vec3::ZERO || normal.z.abs() >= 0.35 {
                continue;
            }
            let face_verts = clip_planes_face(&planes, p_idx, Some((lo, hi)));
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

pub(crate) fn emit_ladder_face_link(
    face_verts: &[Vec3],
    normal: Vec3,
    mesh: &EgwNavMesh,
    attach_dist: f32,
    stand_offset: f32,
    config: &NavBakeConfig,
    out: &mut Vec<NavOffMeshLink>,
) {
    if face_verts.len() < 3 || out.len() >= MAX_NAV_OFFMESH_LINKS {
        return;
    }
    let mut z_bot = f32::INFINITY;
    let mut z_top = f32::NEG_INFINITY;
    let mut sum_xy = Vec3::ZERO;
    for &v in face_verts {
        if !v.is_finite() {
            return;
        }
        z_bot = z_bot.min(v.z);
        z_top = z_top.max(v.z);
        sum_xy += Vec3::new(v.x, v.y, 0.0);
    }
    if z_top - z_bot < config.max_step_height {
        return;
    }
    let center_xy = sum_xy / face_verts.len() as f32;
    let n_xy = Vec3::new(normal.x, normal.y, 0.0).normalize_or_zero();
    if n_xy == Vec3::ZERO {
        return;
    }

    let bound = Vec3::splat(EGW_HARD_COORD_BOUND);
    let bot_probe = Vec3::new(
        center_xy.x + n_xy.x * stand_offset,
        center_xy.y + n_xy.y * stand_offset,
        z_bot,
    )
    .clamp(-bound, bound);
    let (start, start_poly) =
        snap_endpoint_near_z(mesh, bot_probe, z_bot, attach_dist, config.agent_height);

    // Top dismount: prefer stepping onto ledge behind the ladder face, falling back to a landing
    // platform in front of the ladder face.
    let top_behind = Vec3::new(
        center_xy.x - n_xy.x * stand_offset,
        center_xy.y - n_xy.y * stand_offset,
        z_top,
    )
    .clamp(-bound, bound);
    let top_front = Vec3::new(
        center_xy.x + n_xy.x * stand_offset,
        center_xy.y + n_xy.y * stand_offset,
        z_top,
    )
    .clamp(-bound, bound);
    let top_hit = find_poly_near_z(mesh, top_behind, z_top, attach_dist, config.agent_height);
    let (end, end_poly) = if let Some((p_ref, pt)) = top_hit {
        (pt, Some(p_ref))
    } else {
        snap_endpoint_near_z(mesh, top_front, z_top, attach_dist, config.agent_height)
    };

    let duplicate = out.iter().any(|existing| {
        (existing.area_flags & NAV_AREA_LADDER) != 0
            && existing.start.distance(start) < config.agent_radius
            && existing.end.distance(end) < config.agent_radius
    });
    if !duplicate && out.len() < MAX_NAV_OFFMESH_LINKS {
        out.push(NavOffMeshLink {
            start: start.clamp(-bound, bound),
            end: end.clamp(-bound, bound),
            radius: config.agent_radius,
            area_flags: NAV_AREA_LADDER,
            bidirectional: true,
            start_poly,
            end_poly,
        });
    }
}

pub(crate) fn find_poly_near_z(
    mesh: &EgwNavMesh,
    probe: Vec3,
    target_z: f32,
    max_dist: f32,
    max_z_err: f32,
) -> Option<(NavPolyRef, Vec3)> {
    let (p_ref, closest, _) = mesh.find_nearest_poly(probe, max_dist)?;
    if (closest.z - target_z).abs() <= max_z_err {
        Some((p_ref, closest))
    } else {
        None
    }
}

pub(crate) fn snap_endpoint_near_z(
    mesh: &EgwNavMesh,
    probe: Vec3,
    target_z: f32,
    max_dist: f32,
    max_z_err: f32,
) -> (Vec3, Option<NavPolyRef>) {
    match find_poly_near_z(mesh, probe, target_z, max_dist, max_z_err) {
        Some((p_ref, pt)) => (pt, Some(p_ref)),
        None => (probe, None),
    }
}

/// Reconstruct the world-space convex polygon for face `face_idx` from a convex brush's outward
/// plane list `(normal, dist)` and optional axial AABB clamp `(lo, hi)`.
pub(crate) fn clip_planes_face(
    planes: &[(Vec3, f32)],
    face_idx: usize,
    axial_bounds: Option<(Vec3, Vec3)>,
) -> Vec<Vec3> {
    let Some(&(raw_n, raw_d)) = planes.get(face_idx) else {
        return Vec::new();
    };
    let len = raw_n.length();
    if !len.is_finite() || len <= 1e-6 || !raw_d.is_finite() {
        return Vec::new();
    }
    let n = raw_n / len;
    let d = raw_d / len;

    let ref_axis = if n.z.abs() < 0.9 { Vec3::Z } else { Vec3::X };
    let u = ref_axis.cross(n).normalize_or_zero();
    let v = n.cross(u);
    let origin = n * d;
    let extent = EGW_HARD_COORD_BOUND;

    let mut poly = vec![
        origin + (-u - v) * extent,
        origin + (u - v) * extent,
        origin + (u + v) * extent,
        origin + (-u + v) * extent,
    ];

    for (i, &(pn, pd)) in planes.iter().enumerate() {
        if i == face_idx {
            continue;
        }
        let plen = pn.length();
        if !plen.is_finite() || plen <= 1e-6 || !pd.is_finite() {
            continue;
        }
        poly = clip_polygon_halfspace(&poly, pn / plen, pd / plen);
        if poly.len() < 3 {
            return Vec::new();
        }
    }

    if let Some((lo, hi)) = axial_bounds {
        let axial = [
            (Vec3::NEG_X, -lo.x),
            (Vec3::X, hi.x),
            (Vec3::NEG_Y, -lo.y),
            (Vec3::Y, hi.y),
            (Vec3::NEG_Z, -lo.z),
            (Vec3::Z, hi.z),
        ];
        for (an, ad) in axial {
            if an.dot(n).abs() > 0.9999 {
                continue;
            }
            poly = clip_polygon_halfspace(&poly, an, ad);
            if poly.len() < 3 {
                return Vec::new();
            }
        }
    }
    poly
}

pub(crate) fn clip_polygon_halfspace(poly: &[Vec3], normal: Vec3, dist: f32) -> Vec<Vec3> {
    const EPS: f32 = 1e-3;
    if poly.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(poly.len() + 1);
    let count = poly.len();
    for i in 0..count {
        let a = poly[i];
        let b = poly[(i + 1) % count];
        let da = normal.dot(a) - dist;
        let db = normal.dot(b) - dist;
        let a_in = da <= EPS;
        let b_in = db <= EPS;
        if a_in {
            out.push(a);
        }
        if a_in != b_in {
            let denom = da - db;
            if denom.abs() > 1e-12 {
                let t = (da / denom).clamp(0.0, 1.0);
                out.push(a + (b - a) * t);
            }
        }
    }
    out
}

pub(crate) fn collect_step_and_drop_offmesh_links(
    world: &dyn CollisionWorld,
    grid: &TileGridSpec,
    global_cols: usize,
    global_rows: usize,
    columns: &SpanColumns,
    config: &NavBakeConfig,
    out: &mut Vec<NavOffMeshLink>,
) {
    if out.len() >= MAX_NAV_OFFMESH_LINKS {
        tracing::warn!(
            cap = MAX_NAV_OFFMESH_LINKS,
            "navmesh off-mesh link cap reached; no step/drop links baked"
        );
        return;
    }
    let mut emitted_pairs: BTreeSet<(NavPolyRef, NavPolyRef)> = BTreeSet::new();
    let r = (config.agent_radius - 1.0).max(1.0);
    let test_h = (config.agent_crouch_height - 4.0).max(8.0);
    let mins = Vec3::new(-r, -r, 0.0);
    let maxs = Vec3::new(r, r, test_h);
    let bound = Vec3::splat(EGW_HARD_COORD_BOUND);

    for gy in 0..global_rows {
        let wy = grid.origin_xy[1] + (gy as f32 + 0.5) * grid.cell_size;
        for gx in 0..global_cols {
            let wx = grid.origin_xy[0] + (gx as f32 + 0.5) * grid.cell_size;
            let idx = gy * global_cols + gx;
            for span in columns.col(idx) {
                let Some(src_poly) = span.poly else {
                    continue;
                };
                for (dir, &(dx, dy)) in DIR_OFFSETS.iter().enumerate() {
                    if span.neighbors[dir].is_some() {
                        continue;
                    }
                    let nx = gx as isize + dx;
                    let ny = gy as isize + dy;
                    if nx < 0 || ny < 0 || nx >= global_cols as isize || ny >= global_rows as isize
                    {
                        continue;
                    }
                    let n_idx = (ny as usize) * global_cols + (nx as usize);
                    let nwx = grid.origin_xy[0] + (nx as f32 + 0.5) * grid.cell_size;
                    let nwy = grid.origin_xy[1] + (ny as f32 + 0.5) * grid.cell_size;

                    for nb in columns.col(n_idx) {
                        let Some(dst_poly) = nb.poly else {
                            continue;
                        };
                        if dst_poly == src_poly {
                            continue;
                        }
                        let dz = span.z - nb.z;
                        if dz <= config.max_step_height + 0.5 || dz > config.max_drop_height {
                            continue;
                        }
                        if emitted_pairs.contains(&(src_poly, dst_poly)) {
                            continue;
                        }

                        let clear = world.box_trace(
                            Vec3::new(wx, wy, span.rest_z + 2.0),
                            Vec3::new(nwx, nwy, span.rest_z + 2.0),
                            mins,
                            maxs,
                            0,
                            MASK_WALKABLE_SOLID,
                        );
                        if clear.start_solid || clear.all_solid || clear.fraction < 1.0 {
                            continue;
                        }
                        // A neighbouring column may contain both a balcony and the room
                        // beneath it. Check the descent as well as the lip. Leave the
                        // pair available if another point along the edge is open.
                        let descent = world.box_trace(
                            Vec3::new(nwx, nwy, span.rest_z + 2.0),
                            Vec3::new(nwx, nwy, nb.rest_z + 2.0),
                            mins,
                            maxs,
                            0,
                            MASK_WALKABLE_SOLID,
                        );
                        if descent.start_solid || descent.all_solid || descent.fraction < 1.0 {
                            continue;
                        }
                        emitted_pairs.insert((src_poly, dst_poly));

                        let (area_flags, bidirectional) = if dz <= config.max_stair_link_height {
                            (NAV_AREA_STAIR, true)
                        } else {
                            (NAV_AREA_DROP, false)
                        };
                        out.push(NavOffMeshLink {
                            start: Vec3::new(wx, wy, span.z).clamp(-bound, bound),
                            end: Vec3::new(nwx, nwy, nb.z).clamp(-bound, bound),
                            radius: config.agent_radius,
                            area_flags,
                            bidirectional,
                            start_poly: Some(src_poly),
                            end_poly: Some(dst_poly),
                        });
                        if out.len() >= MAX_NAV_OFFMESH_LINKS {
                            tracing::warn!(
                                cap = MAX_NAV_OFFMESH_LINKS,
                                row = gy,
                                rows = global_rows,
                                "navmesh off-mesh link cap reached; remaining step/drop links \
                                 dropped"
                            );
                            return;
                        }
                    }
                }
            }
        }
    }
}
