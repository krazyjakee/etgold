use std::collections::{BTreeMap, BTreeSet};

use etgold_bsp::EGW_HARD_COORD_BOUND;
use etgold_bsp::navmesh::{
    EgwNavMesh, MAX_NAV_OFFMESH_LINKS, NAV_AREA_CROUCH, NAV_AREA_DOORWAY, NAV_AREA_DROP,
    NAV_AREA_DYNAMIC_GATE, NAV_AREA_JUMP_PAD, NAV_AREA_LADDER, NAV_AREA_PRONE, NAV_AREA_STAIR,
    NAV_AREA_TELEPORT, NAV_AREA_WATER, NavOffMeshLink, NavPolyRef, NavTile, NavTileWindow,
    aabb_distance_squared, nav_area_with_gate_id,
};
use glam::Vec3;

use super::{WayGraph, way_flags};

/// Configuration controlling how [`WayGraph`] links and dynamic gates project onto [`EgwNavMesh`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WayEnrichConfig {
    /// Maximum Euclidean snap distance (Quake units) when attaching `.way` endpoints to `ENAV1`
    /// polygons.
    pub snap_radius: f32,
    /// Endpoints closer than this to an already-present off-mesh link with matching primary area
    /// flag are skipped as duplicates.
    pub dedup_radius: f32,
    /// Starting 16-bit gate ID allocated to `.way` dynamic gates when an overlapped polygon does
    /// not already carry a BSP `*N` inline model gate ID.
    pub base_gate_id: u16,
}

impl Default for WayEnrichConfig {
    fn default() -> Self {
        Self {
            snap_radius: 128.0,
            dedup_radius: 28.0,
            base_gate_id: 10_000,
        }
    }
}

/// Semantic dynamic gate type extracted from Omni-Bot `.way` flags for runtime `DynamicNavState`
/// synchronization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WayGateKind {
    /// `BLOCKABLE` path (constructible bridge or explosive barricade).
    Blockable {
        /// `true` unless the waypoint/edge also carries `CLOSED`.
        initially_open: bool,
    },
    /// `TEAM1` (Axis) or `TEAM2` (Allies) restricted door.
    TeamDoor {
        /// `1` = Axis (`TEAM1`), `2` = Allies (`TEAM2`).
        owner_team: u8,
        /// `true` when disguised Covert Ops (`INFILTRATOR`) may bypass this door.
        allow_infiltrator: bool,
    },
    /// Explicitly `CLOSED` gate without `BLOCKABLE` or team restriction.
    Closed,
    /// `PATHTHROUGH` transit link (lift, tram, elevator, switch-controlled barrier).
    Paththrough,
}

/// Dynamic gate extracted from `.way` flags and projected onto `ENAV1` polygons/off-mesh links.
#[derive(Debug, Clone, PartialEq)]
pub struct WayDynamicGate {
    /// Assigned 16-bit gate ID packed into overlapped `ENAV1` polygons/off-mesh links.
    pub gate_id: u16,
    /// Source Omni-Bot waypoint UID.
    pub waypoint_uid: u32,
    /// Optional waypoint name or paththrough descriptor.
    pub name: String,
    /// Gate world position in Z-up Quake units.
    pub pos: Vec3,
    /// Semantic gate kind.
    pub kind: WayGateKind,
    /// Navmesh polygons overlapped and tagged by this gate.
    pub polys: Vec<NavPolyRef>,
    /// Indices into [`EgwNavMesh::offmesh_links`] associated with this gate.
    pub offmesh_links: Vec<usize>,
}

/// Summary report returned by [`enrich_navmesh_with_way`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WayEnrichReport {
    /// Total new off-mesh links appended to the navmesh.
    pub added_offmesh_links: usize,
    /// Breakdown of added off-mesh links by traversal category.
    pub added_jumps: usize,
    pub added_ladders: usize,
    pub added_teleports: usize,
    pub added_paththroughs: usize,
    pub added_doorways: usize,
    /// Dynamic gates extracted from `BLOCKABLE`, `CLOSED`, `TEAM1`/`TEAM2`, and `PATHTHROUGH`.
    pub dynamic_gates: Vec<WayDynamicGate>,
}

/// Project Omni-Bot `.way` trick-jumps, ladders, teleporters, lift/tram paththroughs, and
/// blockable/team-door connections onto `mesh` as annotated [`NavOffMeshLink`]s and dynamic gates.
///
/// Preserves existing `ENAV1` polygons, portal links, and BSP `*N` gate IDs; never panics or
/// exceeds [`MAX_NAV_OFFMESH_LINKS`].
pub fn enrich_navmesh_with_way(
    mesh: &mut EgwNavMesh,
    way: &WayGraph,
    config: &WayEnrichConfig,
) -> WayEnrichReport {
    let mut report = WayEnrichReport::default();
    if way.waypoints.is_empty() {
        return report;
    }

    let bound = Vec3::splat(EGW_HARD_COORD_BOUND);
    let mut next_gate_id = config.base_gate_id.max(1);
    let mut visited_bidir: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut wp_gate_index: BTreeMap<usize, usize> = BTreeMap::new();

    let dense_row_major = {
        let cols = usize::from(mesh.grid_dims[0]);
        let rows = usize::from(mesh.grid_dims[1]);
        cols > 0
            && rows > 0
            && cols.checked_mul(rows) == Some(mesh.tiles.len())
            && mesh
                .tiles
                .iter()
                .enumerate()
                .all(|(idx, t)| usize::from(t.ty) * cols + usize::from(t.tx) == idx)
    };

    // Pass 1: Extract dynamic gate records for blockable, closed, team-restricted, and
    // paththrough waypoints and tag overlapped navmesh polygons.
    for (wp_idx, wp) in way.waypoints.iter().enumerate() {
        let Some(gate_kind) = classify_way_gate(wp.flags, &wp.properties) else {
            continue;
        };
        let gate_id = next_gate_id;
        next_gate_id = next_gate_id.saturating_add(1).max(1);

        let search_r = wp.radius.clamp(24.0, 128.0);
        let search_r_sq = search_r * search_r;
        let is_door_gate =
            matches!(gate_kind, WayGateKind::TeamDoor { .. }) || (wp.flags & way_flags::DOOR) != 0;
        let mut tagged_polys = Vec::new();

        match mesh.tile_window_for_xy(
            wp.position.x - search_r,
            wp.position.x + search_r,
            wp.position.y - search_r,
            wp.position.y + search_r,
        ) {
            NavTileWindow::Empty => {}
            NavTileWindow::Grid {
                cols,
                tx_lo,
                tx_hi,
                ty_lo,
                ty_hi,
            } if dense_row_major => {
                for ty in ty_lo..=ty_hi {
                    for tx in tx_lo..=tx_hi {
                        let tile_idx = ty * cols + tx;
                        tag_gate_polys_in_tile(
                            tile_idx,
                            &mut mesh.tiles[tile_idx],
                            wp.position,
                            search_r_sq,
                            is_door_gate,
                            gate_id,
                            &mut tagged_polys,
                        );
                    }
                }
            }
            _ => {
                for (tile_idx, tile) in mesh.tiles.iter_mut().enumerate() {
                    tag_gate_polys_in_tile(
                        tile_idx,
                        tile,
                        wp.position,
                        search_r_sq,
                        is_door_gate,
                        gate_id,
                        &mut tagged_polys,
                    );
                }
            }
        }

        let gate_name = if !wp.name.is_empty() {
            wp.name.clone()
        } else if let Some(pt) = wp.properties.get("paththrough") {
            pt.clone()
        } else {
            format!("way_gate_{}", wp.uid)
        };
        let idx = report.dynamic_gates.len();
        report.dynamic_gates.push(WayDynamicGate {
            gate_id,
            waypoint_uid: wp.uid,
            name: gate_name,
            pos: wp.position.clamp(-bound, bound),
            kind: gate_kind,
            polys: tagged_polys,
            offmesh_links: Vec::new(),
        });
        wp_gate_index.insert(wp_idx, idx);
    }

    // Only links change in this pass, so each waypoint needs at most one polygon search.
    let mut endpoints = vec![None; way.waypoints.len()];
    let mut snap = |index: usize, pos: Vec3, mesh: &EgwNavMesh| {
        *endpoints[index].get_or_insert_with(|| {
            match mesh.find_nearest_poly(pos, config.snap_radius) {
                Some((poly, point, _)) => (point, Some(poly)),
                None => (pos, None),
            }
        })
    };

    for (src_idx, src) in way.waypoints.iter().enumerate() {
        for conn in &src.connections {
            if mesh.offmesh_links.len() >= MAX_NAV_OFFMESH_LINKS {
                return report;
            }
            let dst_idx = conn.target_index as usize;
            let Some(dst) = way.waypoints.get(dst_idx) else {
                continue;
            };
            if dst_idx == src_idx {
                continue;
            }

            let combined = src.flags | dst.flags | u64::from(conn.flags);
            let has_pt_prop = src.properties.contains_key("paththrough")
                || dst.properties.contains_key("paththrough");
            let Some((primary_flag, is_one_way_kind)) =
                classify_offmesh_edge(combined, has_pt_prop)
            else {
                continue;
            };

            let reverse_exists = dst
                .connections
                .iter()
                .any(|c| c.target_index as usize == src_idx);
            let bidirectional = !is_one_way_kind && reverse_exists;
            if bidirectional {
                let pair = if src_idx < dst_idx {
                    (src_idx, dst_idx)
                } else {
                    (dst_idx, src_idx)
                };
                if !visited_bidir.insert(pair) {
                    continue;
                }
            }

            let mut area_flags = primary_flag;
            if (combined & way_flags::CROUCH) != 0 {
                area_flags |= NAV_AREA_CROUCH;
            }
            if (combined & way_flags::PRONE) != 0 {
                area_flags |= NAV_AREA_PRONE;
            }
            if (combined & way_flags::WATER) != 0 {
                area_flags |= NAV_AREA_WATER;
            }

            let attached_gate_idx = wp_gate_index
                .get(&src_idx)
                .or_else(|| wp_gate_index.get(&dst_idx))
                .copied();
            if let Some(g_idx) = attached_gate_idx {
                let gid = report.dynamic_gates[g_idx].gate_id;
                area_flags = nav_area_with_gate_id(area_flags, gid);
            }

            let start_pos = src.position.clamp(-bound, bound);
            let end_pos = dst.position.clamp(-bound, bound);
            if start_pos.distance_squared(end_pos) < 16.0 {
                continue;
            }

            let (start, start_poly) = snap(src_idx, start_pos, mesh);
            let (end, end_poly) = snap(dst_idx, end_pos, mesh);

            let dedup_r_sq = if config.dedup_radius > 0.0 {
                config.dedup_radius * config.dedup_radius
            } else {
                0.0
            };
            let duplicate = dedup_r_sq > 0.0
                && mesh.offmesh_links.iter().any(|existing| {
                    (existing.area_flags & primary_flag) != 0
                        && ((existing.start.distance_squared(start) < dedup_r_sq
                            && existing.end.distance_squared(end) < dedup_r_sq)
                            || (existing.bidirectional
                                && existing.start.distance_squared(end) < dedup_r_sq
                                && existing.end.distance_squared(start) < dedup_r_sq))
                });
            if duplicate {
                continue;
            }

            let link_idx = mesh.offmesh_links.len();
            let radius = src.radius.min(dst.radius).clamp(16.0, 96.0);
            mesh.offmesh_links.push(NavOffMeshLink {
                start: start.clamp(-bound, bound),
                end: end.clamp(-bound, bound),
                radius,
                area_flags,
                bidirectional,
                start_poly,
                end_poly,
            });
            if let Some(g_idx) = attached_gate_idx {
                report.dynamic_gates[g_idx].offmesh_links.push(link_idx);
            }
            report.added_offmesh_links += 1;
            if primary_flag == NAV_AREA_LADDER {
                report.added_ladders += 1;
            } else if primary_flag == NAV_AREA_TELEPORT {
                report.added_teleports += 1;
            } else if primary_flag == NAV_AREA_JUMP_PAD
                || primary_flag == NAV_AREA_STAIR
                || primary_flag == NAV_AREA_DROP
            {
                report.added_jumps += 1;
            } else if (combined & way_flags::PATHTHROUGH) != 0 || has_pt_prop {
                report.added_paththroughs += 1;
            } else {
                report.added_doorways += 1;
            }
        }
    }

    report
}

fn tag_gate_polys_in_tile(
    tile_idx: usize,
    tile: &mut NavTile,
    wp_pos: Vec3,
    search_r_sq: f32,
    is_door_gate: bool,
    gate_id: u16,
    tagged_polys: &mut Vec<NavPolyRef>,
) {
    if tile.polys.is_empty() || aabb_distance_squared(wp_pos, tile.mins, tile.maxs) > search_r_sq {
        return;
    }
    let Ok(tile_u16) = u16::try_from(tile_idx) else {
        return;
    };
    for (poly_idx, poly) in tile.polys.iter_mut().enumerate() {
        if aabb_distance_squared(wp_pos, poly.mins, poly.maxs) > search_r_sq {
            continue;
        }
        if is_door_gate {
            poly.area_flags |= NAV_AREA_DOORWAY;
        }
        if poly.dynamic_gate_id().is_none() {
            poly.area_flags = nav_area_with_gate_id(poly.area_flags, gate_id);
        } else {
            poly.area_flags |= NAV_AREA_DYNAMIC_GATE;
        }
        if let Ok(poly_u16) = u16::try_from(poly_idx) {
            tagged_polys.push(NavPolyRef::new(tile_u16, poly_u16));
        }
    }
}

fn classify_way_gate(flags: u64, properties: &BTreeMap<String, String>) -> Option<WayGateKind> {
    if (flags & (way_flags::TEAM1 | way_flags::TEAM2)) != 0 {
        let team1 = (flags & way_flags::TEAM1) != 0;
        let team2 = (flags & way_flags::TEAM2) != 0;
        if team1 ^ team2 {
            return Some(WayGateKind::TeamDoor {
                owner_team: if team1 { 1 } else { 2 },
                allow_infiltrator: (flags & way_flags::INFILTRATOR) != 0,
            });
        }
    }
    if (flags & way_flags::BLOCKABLE) != 0 {
        return Some(WayGateKind::Blockable {
            initially_open: (flags & way_flags::CLOSED) == 0,
        });
    }
    if (flags & way_flags::CLOSED) != 0 {
        return Some(WayGateKind::Closed);
    }
    if (flags & way_flags::PATHTHROUGH) != 0 || properties.contains_key("paththrough") {
        return Some(WayGateKind::Paththrough);
    }
    None
}

/// Classify a `.way` connection as a special off-mesh traversal link (`(primary_area_flag,
/// forced_one_way)`), returning `None` for ordinary ground walking connections.
fn classify_offmesh_edge(combined: u64, has_pt_prop: bool) -> Option<(u32, bool)> {
    if (combined & way_flags::TELEPORT) != 0 {
        return Some((NAV_AREA_TELEPORT, true));
    }
    if (combined & way_flags::CLIMB) != 0 {
        return Some((NAV_AREA_LADDER, false));
    }
    if (combined & (way_flags::JUMP | way_flags::DOUBLEJUMP)) != 0 {
        return Some((NAV_AREA_JUMP_PAD, true));
    }
    if (combined & way_flags::JUMP_LOW) != 0 {
        return Some((NAV_AREA_DROP, true));
    }
    if (combined & way_flags::PATHTHROUGH) != 0 || has_pt_prop {
        return Some((NAV_AREA_DOORWAY | NAV_AREA_DYNAMIC_GATE, false));
    }
    if (combined & (way_flags::DOOR | way_flags::BLOCKABLE | way_flags::TEAM1 | way_flags::TEAM2))
        != 0
    {
        return Some((NAV_AREA_DOORWAY, false));
    }
    None
}
