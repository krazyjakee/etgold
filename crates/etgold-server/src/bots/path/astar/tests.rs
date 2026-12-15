use etgold_bsp::{
    ENAV_FORMAT_VERSION, NAV_AREA_WALKABLE, NavLink, NavPoly, NavPolyRef, NavPolyVerts, NavTile,
};
use glam::Vec3;

use super::*;
use crate::bots::path::{BotTeam, DynamicGateKind};

/// Build a 2x2 grid of 128x128 walkable quads (`(0,0)`, `(1,0)`, `(0,1)`, `(1,1)`):
/// - Poly 0: `[0..128, 0..128]` (start)
/// - Poly 1: `[128..256, 0..128]` (south direct lane)
/// - Poly 2: `[0..128, 128..256]` (north flank lane)
/// - Poly 3: `[128..256, 128..256]` (north-east goal)
fn build_two_lane_navmesh() -> EgwNavMesh {
    let verts = vec![
        Vec3::new(0.0, 0.0, 0.0),     // 0
        Vec3::new(128.0, 0.0, 0.0),   // 1
        Vec3::new(256.0, 0.0, 0.0),   // 2
        Vec3::new(0.0, 128.0, 0.0),   // 3
        Vec3::new(128.0, 128.0, 0.0), // 4
        Vec3::new(256.0, 128.0, 0.0), // 5
        Vec3::new(0.0, 256.0, 0.0),   // 6
        Vec3::new(128.0, 256.0, 0.0), // 7
        Vec3::new(256.0, 256.0, 0.0), // 8
    ];
    let p0 = NavPolyRef::new(0, 0);
    let p1 = NavPolyRef::new(0, 1);
    let p2 = NavPolyRef::new(0, 2);
    let p3 = NavPolyRef::new(0, 3);
    let links = vec![
        // poly 0 -> 1, 2
        NavLink {
            target: p1,
            edge: 1,
            portal_left: verts[4],
            portal_right: verts[1],
        },
        NavLink {
            target: p2,
            edge: 2,
            portal_left: verts[3],
            portal_right: verts[4],
        },
        // poly 1 -> 0, 3
        NavLink {
            target: p0,
            edge: 3,
            portal_left: verts[1],
            portal_right: verts[4],
        },
        NavLink {
            target: p3,
            edge: 2,
            portal_left: verts[4],
            portal_right: verts[5],
        },
        // poly 2 -> 0, 3
        NavLink {
            target: p0,
            edge: 0,
            portal_left: verts[4],
            portal_right: verts[3],
        },
        NavLink {
            target: p3,
            edge: 1,
            portal_left: verts[7],
            portal_right: verts[4],
        },
        // poly 3 -> 1, 2
        NavLink {
            target: p1,
            edge: 0,
            portal_left: verts[5],
            portal_right: verts[4],
        },
        NavLink {
            target: p2,
            edge: 3,
            portal_left: verts[4],
            portal_right: verts[7],
        },
    ];
    let make_poly = |vs: [u16; 4], mins: Vec3, maxs: Vec3, first_link: u32| NavPoly {
        verts: NavPolyVerts::from(vs),
        mins,
        maxs,
        center: (mins + maxs) * 0.5,
        normal: Vec3::Z,
        area_flags: NAV_AREA_WALKABLE,
        clearance_radius: 48.0,
        first_link,
        link_count: 2,
    };
    let polys = vec![
        make_poly([0, 1, 4, 3], Vec3::ZERO, Vec3::new(128.0, 128.0, 0.0), 0),
        make_poly(
            [1, 2, 5, 4],
            Vec3::new(128.0, 0.0, 0.0),
            Vec3::new(256.0, 128.0, 0.0),
            2,
        ),
        make_poly(
            [3, 4, 7, 6],
            Vec3::new(0.0, 128.0, 0.0),
            Vec3::new(128.0, 256.0, 0.0),
            4,
        ),
        make_poly(
            [4, 5, 8, 7],
            Vec3::new(128.0, 128.0, 0.0),
            Vec3::new(256.0, 256.0, 0.0),
            6,
        ),
    ];
    EgwNavMesh {
        version: ENAV_FORMAT_VERSION,
        origin_xy: [0.0, 0.0],
        tile_size: 256.0,
        grid_dims: [1, 1],
        agent_radius: 18.0,
        agent_height: 72.0,
        agent_crouch_height: 48.0,
        max_step_height: 18.0,
        world_mins: Vec3::ZERO,
        world_maxs: Vec3::new(256.0, 256.0, 64.0),
        tiles: vec![NavTile {
            tx: 0,
            ty: 0,
            mins: Vec3::ZERO,
            maxs: Vec3::new(256.0, 256.0, 64.0),
            verts,
            polys,
            links,
        }],
        offmesh_links: Vec::new(),
    }
}

#[test]
fn infantry_prefers_a_longer_flat_route_to_a_steep_hillside() {
    let mut nav = build_two_lane_navmesh();
    nav.tiles[0].polys[1].normal = Vec3::new(-0.6, 0.0, 0.8);
    let path = find_path(
        &nav,
        Vec3::new(96.0, 32.0, 0.0),
        Vec3::new(224.0, 160.0, 0.0),
        &PathFilter::infantry(BotTeam::Allies, false),
        &DynamicNavState::new(),
    )
    .expect("flat detour");
    assert!(path.corridor.contains(&NavPolyRef::new(0, 2)));
    assert!(!path.corridor.contains(&NavPolyRef::new(0, 1)));
}

#[test]
fn routed_astar_follows_flank_waypoints_and_falls_back_when_gate_closes() {
    let nav = build_two_lane_navmesh();
    let filter = PathFilter::infantry(BotTeam::Allies, false);
    let mut dyn_nav = DynamicNavState::new();

    let start = Vec3::new(32.0, 32.0, 0.0);
    let goal = Vec3::new(224.0, 224.0, 0.0);
    let south_flank = Vec3::new(224.0, 32.0, 0.0);
    let north_flank = Vec3::new(32.0, 224.0, 0.0);

    let via_south = find_routed_path(&nav, start, &[south_flank], goal, &filter, &dyn_nav, false)
        .expect("south routed path");
    assert!(via_south.corridor.contains(&NavPolyRef::new(0, 1)));
    assert!(!via_south.corridor.contains(&NavPolyRef::new(0, 2)));

    let via_north = find_routed_path(&nav, start, &[north_flank], goal, &filter, &dyn_nav, false)
        .expect("north routed path");
    assert!(via_north.corridor.contains(&NavPolyRef::new(0, 2)));
    assert!(!via_north.corridor.contains(&NavPolyRef::new(0, 1)));

    // Close dynamic gate on north flank (poly 2): routed A* falls back cleanly via poly 1.
    dyn_nav.set_poly_gate(
        NavPolyRef::new(0, 2),
        DynamicGateKind::ExplosiveBarricade { destroyed: false },
    );
    let fallback = find_routed_path(&nav, start, &[north_flank], goal, &filter, &dyn_nav, false)
        .expect("fallback direct path");
    assert!(!fallback.partial);
    assert!(fallback.corridor.contains(&NavPolyRef::new(0, 1)));
    assert!(!fallback.corridor.contains(&NavPolyRef::new(0, 2)));
}

#[test]
fn failed_route_legs_and_direct_fallback_share_the_scheduler_budget() {
    use crate::bots::scheduler::{BotScheduler, PathQueryRequest};

    let mut nav = build_two_lane_navmesh();
    // The via polygon still snaps, but the start polygon has no exit. Each
    // failed search must charge its single expansion to the same query.
    nav.tiles[0].polys[0].link_count = 0;
    let dynamic = DynamicNavState::new();
    let mut scheduler = BotScheduler::default();
    scheduler.config.max_astar_expansions_per_tick = 3;
    scheduler.config.max_expansions_per_query = 3;
    let req = PathQueryRequest {
        client_num: 0,
        start: Vec3::new(32.0, 32.0, 0.0),
        goal: Vec3::new(80.0, 80.0, 0.0),
        filter: PathFilter::infantry(BotTeam::Allies, false),
        goal_id: None,
    };
    let via = Vec3::new(224.0, 32.0, 0.0);
    scheduler.enqueue_routed_path_query(req, vec![via; 2]);
    scheduler.enqueue_routed_path_query(
        PathQueryRequest {
            client_num: 1,
            ..req
        },
        vec![via; 4],
    );
    let _ = scheduler.begin_tick(0, 1, &[0, 1]);
    let first = scheduler.process_path_queue(&nav, &dynamic, None);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].path.as_ref().unwrap().expansions, 3);
    assert_eq!(scheduler.telemetry().astar_expansions_used, 3);
    assert_eq!(scheduler.pending_path_queries(), 1);

    let _ = scheduler.begin_tick(1, 1, &[0, 1]);
    let second = scheduler.process_path_queue(&nav, &dynamic, None);
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].client_num, 1);
    assert!(second[0].path.is_none());
    assert_eq!(scheduler.telemetry().astar_expansions_used, 3);
    assert_eq!(scheduler.telemetry().path_queries_executed, 1);
}

#[test]
fn exhausted_route_returns_the_completed_prefix_only_when_partial_is_allowed() {
    let nav = build_two_lane_navmesh();
    let mut filter = PathFilter::infantry(BotTeam::Allies, false);
    filter.max_expansions = 1;
    let route = |partial| {
        find_routed_path(
            &nav,
            Vec3::new(32.0, 32.0, 0.0),
            &[Vec3::new(224.0, 32.0, 0.0)],
            Vec3::new(224.0, 224.0, 0.0),
            &filter,
            &DynamicNavState::new(),
            partial,
        )
    };
    assert!(route(false).is_none());
    let prefix = route(true).unwrap();
    assert!(prefix.partial);
    assert_eq!(prefix.expansions, 1);
    assert_eq!(prefix.corridor.last(), Some(&NavPolyRef::new(0, 1)));
}
