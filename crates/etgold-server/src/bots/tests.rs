use etgold_bsp::{
    ENAV_FORMAT_VERSION, EgwNavMesh, NAV_AREA_CROUCH, NAV_AREA_DOORWAY, NAV_AREA_LADDER,
    NAV_AREA_ROAD_VEHICLE, NAV_AREA_WALKABLE, NAV_AREA_WATER, NavLink, NavOffMeshLink, NavPoly,
    NavPolyRef, NavPolyVerts, NavTile,
};
use etgold_cvar::CvarRegistry;
use etgold_net::{buttons, short2angle};
use glam::Vec3;

use super::*;

/// Build a CCW Z-up axis-aligned quad polygon in `tile` and return its [`NavPolyRef`].
#[allow(clippy::too_many_arguments)]
pub(super) fn push_quad_poly(
    tile: &mut NavTile,
    tile_idx: u16,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    z: f32,
    area_flags: u32,
    clearance_radius: f32,
) -> NavPolyRef {
    let base = tile.verts.len() as u16;
    // CCW when viewed from +Z: BL, BR, TR, TL.
    tile.verts.extend_from_slice(&[
        Vec3::new(x0, y0, z),
        Vec3::new(x1, y0, z),
        Vec3::new(x1, y1, z),
        Vec3::new(x0, y1, z),
    ]);
    let poly_idx = tile.polys.len() as u16;
    tile.polys.push(NavPoly {
        verts: NavPolyVerts::from([base, base + 1, base + 2, base + 3]),
        mins: Vec3::new(x0, y0, z),
        maxs: Vec3::new(x1, y1, z),
        center: Vec3::new((x0 + x1) * 0.5, (y0 + y1) * 0.5, z),
        normal: Vec3::Z,
        area_flags,
        clearance_radius,
        first_link: 0,
        link_count: 0,
    });
    tile.mins = tile.mins.min(Vec3::new(x0, y0, z));
    tile.maxs = tile.maxs.max(Vec3::new(x1, y1, z));
    NavPolyRef::new(tile_idx, poly_idx)
}

/// Finalize per-polygon CSR `links` slices on `tile` from `(poly_idx, link)` pairs.
fn install_tile_links(tile: &mut NavTile, entries: &[(u16, NavLink)]) {
    tile.links.clear();
    for (p_idx, poly) in tile.polys.iter_mut().enumerate() {
        poly.first_link = tile.links.len() as u32;
        let mut count = 0u16;
        for &(src, link) in entries {
            if usize::from(src) == p_idx {
                tile.links.push(link);
                count += 1;
            }
        }
        poly.link_count = count;
    }
}

pub(super) fn empty_tile(tx: u16, ty: u16) -> NavTile {
    NavTile {
        tx,
        ty,
        mins: Vec3::splat(f32::INFINITY),
        maxs: Vec3::splat(f32::NEG_INFINITY),
        verts: Vec::new(),
        polys: Vec::new(),
        links: Vec::new(),
    }
}

pub(super) fn make_navmesh(
    tiles: Vec<NavTile>,
    grid_dims: [u16; 2],
    offmesh_links: Vec<NavOffMeshLink>,
) -> EgwNavMesh {
    let mut world_mins = Vec3::splat(f32::INFINITY);
    let mut world_maxs = Vec3::splat(f32::NEG_INFINITY);
    for t in &tiles {
        world_mins = world_mins.min(t.mins);
        world_maxs = world_maxs.max(t.maxs);
    }
    if !world_mins.is_finite() {
        world_mins = Vec3::ZERO;
        world_maxs = Vec3::ZERO;
    }
    EgwNavMesh {
        version: ENAV_FORMAT_VERSION,
        origin_xy: [0.0, 0.0],
        tile_size: 256.0,
        grid_dims,
        agent_radius: 18.0,
        agent_height: 72.0,
        agent_crouch_height: 48.0,
        max_step_height: 18.0,
        world_mins,
        world_maxs,
        tiles,
        offmesh_links,
    }
}

#[test]
fn infantry_cannot_climb_a_cliff_through_an_ordinary_portal() {
    let mut tile = empty_tile(0, 0);
    let _base = push_quad_poly(
        &mut tile,
        0,
        0.0,
        0.0,
        64.0,
        64.0,
        0.0,
        NAV_AREA_WALKABLE,
        32.0,
    );
    let top = push_quad_poly(
        &mut tile,
        0,
        64.0,
        0.0,
        128.0,
        64.0,
        160.0,
        NAV_AREA_WALKABLE,
        32.0,
    );
    install_tile_links(
        &mut tile,
        &[(
            0,
            NavLink {
                target: top,
                edge: 1,
                portal_left: Vec3::new(64.0, 64.0, 80.0),
                portal_right: Vec3::new(64.0, 0.0, 80.0),
            },
        )],
    );
    let nav = make_navmesh(vec![tile], [1, 1], Vec::new());
    let path = find_path(
        &nav,
        Vec3::new(32.0, 32.0, 0.0),
        Vec3::new(96.0, 32.0, 160.0),
        &PathFilter::infantry(BotTeam::Axis, false),
        &DynamicNavState::new(),
    );
    assert!(path.is_none());
}

#[test]
fn multi_tile_astar_and_funnel_string_pulling_hugs_corners() {
    // Two tiles forming an L-shaped corridor around inner corner (128, 128):
    // Tile 0 (tx=0, ty=0):
    //   P0: [0..128, 0..128]   (south-west arm)
    //   P1: [128..256, 0..128] (south-east corner)
    // Tile 1 (tx=0, ty=1):
    //   P2: [128..256, 128..256] (north-east arm)
    let mut t0 = empty_tile(0, 0);
    let p0 = push_quad_poly(
        &mut t0,
        0,
        0.0,
        0.0,
        128.0,
        128.0,
        0.0,
        NAV_AREA_WALKABLE,
        48.0,
    );
    let p1 = push_quad_poly(
        &mut t0,
        0,
        128.0,
        0.0,
        256.0,
        128.0,
        0.0,
        NAV_AREA_WALKABLE,
        48.0,
    );

    let mut t1 = empty_tile(0, 1);
    let p2 = push_quad_poly(
        &mut t1,
        1,
        128.0,
        128.0,
        256.0,
        256.0,
        0.0,
        NAV_AREA_WALKABLE,
        48.0,
    );

    install_tile_links(
        &mut t0,
        &[
            (
                0,
                NavLink {
                    target: p1,
                    edge: 1,
                    portal_left: Vec3::new(128.0, 128.0, 0.0),
                    portal_right: Vec3::new(128.0, 0.0, 0.0),
                },
            ),
            (
                1,
                NavLink {
                    target: p0,
                    edge: 3,
                    portal_left: Vec3::new(128.0, 0.0, 0.0),
                    portal_right: Vec3::new(128.0, 128.0, 0.0),
                },
            ),
            (
                1,
                NavLink {
                    target: p2,
                    edge: 2,
                    portal_left: Vec3::new(128.0, 128.0, 0.0),
                    portal_right: Vec3::new(256.0, 128.0, 0.0),
                },
            ),
        ],
    );
    install_tile_links(
        &mut t1,
        &[(
            0,
            NavLink {
                target: p1,
                edge: 0,
                portal_left: Vec3::new(256.0, 128.0, 0.0),
                portal_right: Vec3::new(128.0, 128.0, 0.0),
            },
        )],
    );

    let nav = make_navmesh(vec![t0, t1], [1, 2], Vec::new());
    nav.validate().expect("synthetic multi-tile navmesh valid");

    let start = Vec3::new(16.0, 112.0, 0.0);
    let goal = Vec3::new(144.0, 240.0, 0.0);
    let filter = PathFilter::infantry(BotTeam::Axis, false);
    let dynamic = DynamicNavState::new();

    let path = find_path(&nav, start, goal, &filter, &dynamic).expect("complete L-corridor path");
    assert!(!path.partial);
    assert_eq!(path.corridor, vec![p0, p1, p2]);

    // Funnel string-pulling must hug the inner corner at (128, 128) directly (3 waypoints:
    // start -> corner -> goal) rather than zig-zagging through polygon centroids.
    assert_eq!(path.waypoints.len(), 3, "waypoints: {:?}", path.waypoints);
    assert!((path.waypoints[0].pos - start).length() < 1e-3);
    assert!(
        (path.waypoints[1].pos - Vec3::new(128.0, 128.0, 0.0)).length() < 1e-3,
        "funnel should pull tightly onto inner corner (128, 128), got {:?}",
        path.waypoints[1].pos
    );
    assert!((path.waypoints[2].pos - goal).length() < 1e-3);

    let funnel_len: f32 = path
        .waypoints
        .windows(2)
        .map(|w| w[0].pos.distance(w[1].pos))
        .sum();
    let centroid_len =
        start.distance(Vec3::new(192.0, 64.0, 0.0)) + Vec3::new(192.0, 64.0, 0.0).distance(goal);
    assert!(
        funnel_len + 40.0 < centroid_len,
        "funnel path ({funnel_len}) must be much tighter than centroid path ({centroid_len})"
    );

    // Hard expansion cap (1 expansion cannot finish a 2-hop path across 3 polygons).
    let mut capped = filter;
    capped.max_expansions = 1;
    assert!(find_path(&nav, start, goal, &capped, &dynamic).is_none());
}

#[test]
fn offmesh_ladder_clearance_filter_disconnected_and_nan_safety() {
    let mut t0 = empty_tile(0, 0);
    // Ground room (wide clearance)
    let p_ground = push_quad_poly(
        &mut t0,
        0,
        0.0,
        0.0,
        128.0,
        128.0,
        0.0,
        NAV_AREA_WALKABLE | NAV_AREA_ROAD_VEHICLE,
        80.0,
    );
    // Narrow infantry-only alley (clearance 20 < vehicle 64)
    let p_narrow = push_quad_poly(
        &mut t0,
        0,
        128.0,
        0.0,
        256.0,
        128.0,
        0.0,
        NAV_AREA_WALKABLE,
        20.0,
    );
    // Elevated roof reached via off-mesh ladder
    let p_roof = push_quad_poly(
        &mut t0,
        0,
        0.0,
        0.0,
        128.0,
        128.0,
        128.0,
        NAV_AREA_WALKABLE,
        48.0,
    );
    // Disconnected island
    let _p_island = push_quad_poly(
        &mut t0,
        0,
        400.0,
        400.0,
        512.0,
        512.0,
        0.0,
        NAV_AREA_WALKABLE,
        48.0,
    );

    install_tile_links(
        &mut t0,
        &[
            (
                0,
                NavLink {
                    target: p_narrow,
                    edge: 1,
                    portal_left: Vec3::new(128.0, 128.0, 0.0),
                    portal_right: Vec3::new(128.0, 0.0, 0.0),
                },
            ),
            (
                1,
                NavLink {
                    target: p_ground,
                    edge: 3,
                    portal_left: Vec3::new(128.0, 0.0, 0.0),
                    portal_right: Vec3::new(128.0, 128.0, 0.0),
                },
            ),
        ],
    );

    let ladder = NavOffMeshLink {
        start: Vec3::new(64.0, 120.0, 0.0),
        end: Vec3::new(64.0, 120.0, 128.0),
        radius: 24.0,
        area_flags: NAV_AREA_LADDER,
        bidirectional: true,
        start_poly: Some(p_ground),
        end_poly: Some(p_roof),
    };
    let nav = make_navmesh(vec![t0], [1, 1], vec![ladder]);
    nav.validate().expect("offmesh navmesh valid");

    let dynamic = DynamicNavState::new();
    let inf = PathFilter::infantry(BotTeam::Allies, false);
    let veh = PathFilter::vehicle(BotTeam::Allies, DEFAULT_VEHICLE_CLEARANCE);

    // Infantry traverses the off-mesh ladder to the roof, preserving entry & exit markers.
    let roof_path = find_path(
        &nav,
        Vec3::new(32.0, 32.0, 0.0),
        Vec3::new(32.0, 32.0, 128.0),
        &inf,
        &dynamic,
    )
    .expect("infantry ladder path");
    assert_eq!(roof_path.corridor, vec![p_ground, p_roof]);
    assert!(
        roof_path.waypoints.iter().any(|w| {
            w.offmesh_link == Some(0) && !w.is_offmesh_exit && (w.area_flags & NAV_AREA_LADDER) != 0
        }),
        "ladder entry waypoint must be tagged"
    );
    assert!(
        roof_path
            .waypoints
            .iter()
            .any(|w| w.offmesh_link == Some(0) && w.is_offmesh_exit),
        "ladder exit waypoint must be tagged"
    );

    // On the reverse route the bot has to step into the hatch even while
    // facing away from it. Both endpoints are on the floor of their polygon.
    let down = find_path(
        &nav,
        Vec3::new(32.0, 32.0, 128.0),
        Vec3::new(32.0, 32.0, 0.0),
        &inf,
        &dynamic,
    )
    .expect("route down the ladder");
    let mut loco = BotLocomotionState::new();
    loco.set_path(down);
    let mut obs = BotLocomotionObservation {
        origin: Vec3::new(64.0, 48.0, 152.0),
        view_angles: Vec3::Y * -90.0,
        ..Default::default()
    };
    let approach = loco.step(&obs, BotDifficulty::Normal, &[], false);
    assert_eq!(loco.traversal().ladder.phase(), LadderPhase::Inactive);
    assert!(approach.cmd.forward_move < 0);
    obs.origin.y = 104.0;
    let enter = loco.step(&obs, BotDifficulty::Normal, &[], false);
    let exit = loco.current_waypoint().unwrap();
    assert!(exit.is_offmesh_exit && exit.area_flags & NAV_AREA_LADDER != 0);
    assert_eq!(loco.traversal().ladder.phase(), LadderPhase::Aligning);
    assert!(enter.cmd.forward_move < 0);
    obs.on_ladder = true;
    obs.origin = Vec3::new(64.0, 120.0, 96.0);
    let descend = loco.step(&obs, BotDifficulty::Normal, &[], false);
    assert_eq!(loco.traversal().ladder.phase(), LadderPhase::Descending);
    assert_eq!(descend.cmd.forward_move, 127);
    assert_eq!(descend.cmd.up_move, 0);

    // Clearance filtering: infantry enters narrow alley, vehicle is rejected.
    assert!(
        find_path(
            &nav,
            Vec3::new(64.0, 64.0, 0.0),
            Vec3::new(192.0, 64.0, 0.0),
            &inf,
            &dynamic,
        )
        .is_some()
    );
    assert!(
        find_path(
            &nav,
            Vec3::new(64.0, 64.0, 0.0),
            Vec3::new(192.0, 64.0, 0.0),
            &veh,
            &dynamic,
        )
        .is_none()
    );

    // Disconnected goal returns None for complete search, partial=true for partial search.
    assert!(
        find_path(
            &nav,
            Vec3::new(64.0, 64.0, 0.0),
            Vec3::new(450.0, 450.0, 0.0),
            &inf,
            &dynamic,
        )
        .is_none()
    );
    let partial = find_path_allowing_partial(
        &nav,
        Vec3::new(64.0, 64.0, 0.0),
        Vec3::new(450.0, 450.0, 0.0),
        &inf,
        &dynamic,
    )
    .expect("partial path toward disconnected island");
    assert!(partial.partial);

    // NaN/Inf/empty inputs never panic.
    assert!(find_path(&nav, Vec3::NAN, Vec3::ZERO, &inf, &dynamic).is_none());
    assert!(find_path(&nav, Vec3::ZERO, Vec3::INFINITY, &inf, &dynamic).is_none());
    let empty = make_navmesh(Vec::new(), [0, 0], Vec::new());
    assert!(find_path(&empty, Vec3::ZERO, Vec3::X * 64.0, &inf, &dynamic).is_none());
}

#[test]
fn dynamic_nav_gates_bridges_barricades_and_disguised_covert_doors() {
    // 3-polygon straight bridge/doorway chain: P0 -> P1 (dynamic gate) -> P2.
    let mut t0 = empty_tile(0, 0);
    let p0 = push_quad_poly(
        &mut t0,
        0,
        0.0,
        0.0,
        100.0,
        100.0,
        0.0,
        NAV_AREA_WALKABLE,
        36.0,
    );
    let p1 = push_quad_poly(
        &mut t0,
        0,
        100.0,
        0.0,
        200.0,
        100.0,
        0.0,
        NAV_AREA_WALKABLE | NAV_AREA_DOORWAY,
        36.0,
    );
    let p2 = push_quad_poly(
        &mut t0,
        0,
        200.0,
        0.0,
        300.0,
        100.0,
        0.0,
        NAV_AREA_WALKABLE,
        36.0,
    );

    install_tile_links(
        &mut t0,
        &[
            (
                0,
                NavLink {
                    target: p1,
                    edge: 1,
                    portal_left: Vec3::new(100.0, 100.0, 0.0),
                    portal_right: Vec3::new(100.0, 0.0, 0.0),
                },
            ),
            (
                1,
                NavLink {
                    target: p0,
                    edge: 3,
                    portal_left: Vec3::new(100.0, 0.0, 0.0),
                    portal_right: Vec3::new(100.0, 100.0, 0.0),
                },
            ),
            (
                1,
                NavLink {
                    target: p2,
                    edge: 1,
                    portal_left: Vec3::new(200.0, 100.0, 0.0),
                    portal_right: Vec3::new(200.0, 0.0, 0.0),
                },
            ),
            (
                2,
                NavLink {
                    target: p1,
                    edge: 3,
                    portal_left: Vec3::new(200.0, 0.0, 0.0),
                    portal_right: Vec3::new(200.0, 100.0, 0.0),
                },
            ),
        ],
    );
    let nav = make_navmesh(vec![t0], [1, 1], Vec::new());
    nav.validate().expect("dynamic gate navmesh valid");

    let start = Vec3::new(50.0, 50.0, 0.0);
    let goal = Vec3::new(250.0, 50.0, 0.0);
    let mut dynamic = DynamicNavState::new();
    let axis_filter = PathFilter::infantry(BotTeam::Axis, false);
    let allies_filter = PathFilter::infantry(BotTeam::Allies, false);
    let allies_disguised = PathFilter::infantry(BotTeam::Allies, true);

    // 1. Unbuilt constructible bridge blocks route; building it opens route immediately.
    dynamic.set_bridge_built(p1, false);
    assert!(find_path(&nav, start, goal, &axis_filter, &dynamic).is_none());
    dynamic.set_bridge_built(p1, true);
    let bridge_path = find_path(&nav, start, goal, &axis_filter, &dynamic).expect("built bridge");
    assert_eq!(bridge_path.corridor, vec![p0, p1, p2]);

    // 2. Intact explosive barricade blocks route; destroying it opens route.
    dynamic.set_barricade_destroyed(p1, false);
    assert!(find_path(&nav, start, goal, &allies_filter, &dynamic).is_none());
    dynamic.set_barricade_destroyed(p1, true);
    assert!(find_path(&nav, start, goal, &allies_filter, &dynamic).is_some());

    // 3. Axis team door blocks normal Allies but permits Axis and disguised Allied Covert Ops.
    dynamic.set_team_door(p1, BotTeam::Axis, true);
    assert!(find_path(&nav, start, goal, &axis_filter, &dynamic).is_some());
    assert!(find_path(&nav, start, goal, &allies_filter, &dynamic).is_none());
    assert!(find_path(&nav, start, goal, &allies_disguised, &dynamic).is_some());

    // 4. BotManager automatically detects dynamic_nav generation bump and replans on tick.
    let mut mgr = BotManager::new(BotConfig::default());
    mgr.register_bot_slot(0, BotTeam::Allies, Some(BotClass::CovertOps), None, true)
        .expect("register covert ops");
    mgr.dynamic_nav.set_team_door(p1, BotTeam::Axis, true);
    let input_undisguised = BotTickInput {
        locomotion: BotLocomotionObservation {
            origin: start,
            ..Default::default()
        },
        vital: BotVitalInput::default(),
        obstacles: &[],
        disguised_covert: false,
        goal_override: Some(goal),
    };
    let _ = mgr.tick_bot(0, Some(&nav), &input_undisguised);
    assert!(mgr.agent(0).unwrap().locomotion.path().is_none());

    // Open the door dynamically -> next tick replans automatically.
    mgr.dynamic_nav.clear_poly_gate(p1);
    let _ = mgr.tick_bot(0, Some(&nav), &input_undisguised);
    assert!(mgr.agent(0).unwrap().locomotion.path().is_some());
}

#[test]
fn wounded_limbo_reinforce_state_machine_and_post_revive_grace() {
    let mut state = BotVitalState::Alive;

    // Wounded with a nearby friendly Medic: wait for revive even when reinforce wave is < 1s.
    let d1 = state.step(BotVitalInput {
        is_wounded: true,
        is_in_limbo: false,
        nearest_friendly_medic_dist: Some(300.0),
        friendly_medic_approaching: true,
        reinforce_remaining_ms: 400,
        dt_ms: 50,
    });
    assert!(matches!(d1.state, BotVitalState::Wounded { .. }));
    assert!(!d1.tap_out_to_limbo);
    assert!(d1.suppress_stuck_detection);
    state = d1.state;

    // Wounded alone while reinforce wave is far away (5s): still wait for a Medic.
    let d2 = state.step(BotVitalInput {
        is_wounded: true,
        is_in_limbo: false,
        nearest_friendly_medic_dist: Some(1800.0),
        friendly_medic_approaching: false,
        reinforce_remaining_ms: 5_000,
        dt_ms: 50,
    });
    assert!(!d2.tap_out_to_limbo);
    state = d2.state;

    // Wounded alone with < 1s left before reinforce wave: tap out (`limbo`) to catch the wave.
    let d3 = state.step(BotVitalInput {
        is_wounded: true,
        is_in_limbo: false,
        nearest_friendly_medic_dist: None,
        friendly_medic_approaching: false,
        reinforce_remaining_ms: 800,
        dt_ms: 50,
    });
    assert!(d3.tap_out_to_limbo);
    state = d3.state;

    // Medic revives the bot before limbo completes -> enters post-revive stand-up grace window.
    let d4 = state.step(BotVitalInput {
        is_wounded: false,
        is_in_limbo: false,
        nearest_friendly_medic_dist: Some(48.0),
        friendly_medic_approaching: false,
        reinforce_remaining_ms: 800,
        dt_ms: 50,
    });
    assert_eq!(
        d4.state,
        BotVitalState::PostReviveStandUp {
            remaining_grace_ms: POST_REVIVE_GRACE_MS,
        }
    );
    assert!(d4.suppress_stuck_detection);
    state = d4.state;

    // Stuck detection stays suppressed while standing up, then re-enables once grace finishes.
    let d5 = state.step(BotVitalInput {
        dt_ms: 500,
        ..Default::default()
    });
    assert!(d5.suppress_stuck_detection);
    assert_eq!(d5.state.post_revive_grace_ms(), POST_REVIVE_GRACE_MS - 500);
    state = d5.state;

    let d6 = state.step(BotVitalInput {
        dt_ms: 1_200,
        ..Default::default()
    });
    assert_eq!(d6.state, BotVitalState::Alive);
    assert!(!d6.suppress_stuck_detection);
}

#[test]
fn river_crossing_follows_surface_and_advances_past_submerged_portal() {
    let mut loco = BotLocomotionState::new();
    let waypoint = |pos, area_flags| NavWaypoint {
        pos,
        area_flags,
        poly: None,
        offmesh_link: None,
        is_offmesh_exit: false,
    };
    let bank = Vec3::new(250.0, 0.0, 72.0);
    loco.set_path(NavPath {
        waypoints: vec![
            waypoint(Vec3::ZERO, NAV_AREA_WALKABLE),
            waypoint(Vec3::new(120.0, 0.0, -120.0), NAV_AREA_WATER),
            waypoint(bank, NAV_AREA_WALKABLE),
        ],
        corridor: Vec::new(),
        total_cost: 250.0,
        partial: false,
        expansions: 1,
        nav_generation: 0,
    });
    let mut obs = BotLocomotionObservation {
        origin: Vec3::ZERO,
        water_level: 3,
        air_left_ms: 11_000,
        dt_ms: 50,
        ..Default::default()
    };
    let swim = loco.step(&obs, BotDifficulty::Hard, &[], false);
    assert_eq!(swim.cmd.up_move, 127);
    obs.origin = Vec3::new(120.0, 0.0, 64.0);
    obs.water_level = 2;
    let exit = loco.step(&obs, BotDifficulty::Hard, &[], false);
    assert_eq!(loco.current_waypoint().unwrap().pos, bank);
    assert_eq!(exit.cmd.forward_move, 127);
    assert_eq!(exit.cmd.up_move, 127);
}

#[test]
fn locomotion_usercmd_steering_crouch_ladder_water_stamina_and_obstacles() {
    let mut loco = BotLocomotionState::new();
    let open_path = NavPath {
        waypoints: vec![
            NavWaypoint {
                pos: Vec3::ZERO,
                area_flags: NAV_AREA_WALKABLE,
                poly: None,
                offmesh_link: None,
                is_offmesh_exit: false,
            },
            NavWaypoint {
                pos: Vec3::new(600.0, 0.0, 0.0),
                area_flags: NAV_AREA_WALKABLE,
                poly: None,
                offmesh_link: None,
                is_offmesh_exit: false,
            },
        ],
        corridor: Vec::new(),
        total_cost: 600.0,
        partial: false,
        expansions: 1,
        nav_generation: 0,
    };
    loco.set_path(open_path);

    // 1. Open ground forward steering + sprint with full stamina.
    let obs_open = BotLocomotionObservation {
        server_time_ms: 1000,
        dt_ms: 50,
        origin: Vec3::ZERO,
        view_angles: Vec3::ZERO,
        sprint_time_ms: 15_000,
        ..Default::default()
    };
    let r1 = loco.step(&obs_open, BotDifficulty::Hard, &[], false);
    assert_eq!(r1.cmd.server_time, 1000);
    assert_eq!(r1.cmd.forward_move, 127);
    assert_ne!(r1.cmd.buttons & buttons::BUTTON_SPRINT, 0);
    let yaw_deg = short2angle(r1.cmd.angles[1] as i16);
    assert!(yaw_deg.abs() < 0.2, "expected ~0 deg yaw, got {yaw_deg}");

    // Stamina conservation: drops sprint below SPRINT_STOP_STAMINA_MS when non-urgent.
    let obs_low_stam = BotLocomotionObservation {
        sprint_time_ms: SPRINT_STOP_STAMINA_MS - 500,
        ..obs_open
    };
    let r_low = loco.step(&obs_low_stam, BotDifficulty::Hard, &[], false);
    assert_eq!(r_low.cmd.buttons & buttons::BUTTON_SPRINT, 0);

    // 2. Local obstacle avoidance: prone player -> jump; blocking teammate -> lateral sidestep.
    let r_prone = loco.step(
        &obs_open,
        BotDifficulty::Hard,
        &[LocalObstacle::PronePlayer {
            pos: Vec3::new(32.0, 0.0, 0.0),
            radius: 24.0,
        }],
        false,
    );
    assert_eq!(r_prone.cmd.up_move, 127);

    let r_mate = loco.step(
        &obs_open,
        BotDifficulty::Hard,
        &[LocalObstacle::BlockingTeammate {
            pos: Vec3::new(36.0, 4.0, 0.0),
            radius: 18.0,
        }],
        false,
    );
    assert_ne!(r_mate.cmd.right_move, 0);

    // 3. Crouch area sets up_move = -127 and disables sprint.
    let crouch_path = NavPath {
        waypoints: vec![NavWaypoint {
            pos: Vec3::new(200.0, 0.0, 0.0),
            area_flags: NAV_AREA_CROUCH,
            poly: None,
            offmesh_link: None,
            is_offmesh_exit: false,
        }],
        corridor: Vec::new(),
        total_cost: 200.0,
        partial: false,
        expansions: 1,
        nav_generation: 0,
    };
    loco.set_path(crouch_path);
    let r_crouch = loco.step(&obs_open, BotDifficulty::Hard, &[], false);
    assert_eq!(r_crouch.cmd.up_move, -127);
    assert_eq!(r_crouch.cmd.buttons & buttons::BUTTON_SPRINT, 0);

    // 4. Ladder climbing pitches up (negative pitch in id Tech 3) and holds forward_move = 127.
    let ladder_path = NavPath {
        waypoints: vec![NavWaypoint {
            pos: Vec3::new(24.0, 0.0, 140.0),
            area_flags: NAV_AREA_LADDER,
            poly: None,
            offmesh_link: Some(0),
            is_offmesh_exit: false,
        }],
        corridor: Vec::new(),
        total_cost: 140.0,
        partial: false,
        expansions: 1,
        nav_generation: 0,
    };
    loco.set_path(ladder_path);
    let obs_ladder = BotLocomotionObservation {
        on_ladder: true,
        dt_ms: 200,
        ..obs_open
    };
    let r_ladder = loco.step(&obs_ladder, BotDifficulty::Insane, &[], false);
    assert_eq!(r_ladder.cmd.forward_move, 127);
    let ladder_pitch = short2angle(r_ladder.cmd.angles[0] as i16);
    assert!(
        ladder_pitch < -20.0,
        "ascending ladder must pitch upward (< -20 deg), got {ladder_pitch}"
    );

    // 5. Submerged water surfacing + underwater non-waterproof weapon suppression.
    let water_path = NavPath {
        waypoints: vec![NavWaypoint {
            pos: Vec3::new(200.0, 0.0, 48.0),
            area_flags: NAV_AREA_WATER,
            poly: None,
            offmesh_link: None,
            is_offmesh_exit: false,
        }],
        corridor: Vec::new(),
        total_cost: 200.0,
        partial: false,
        expansions: 1,
        nav_generation: 0,
    };
    loco.set_path(water_path);
    let breakable = [LocalObstacle::BreakableBarrier {
        pos: Vec3::new(80.0, 0.0, 0.0),
        aim_point: Vec3::new(80.0, 0.0, 0.0),
    }];
    let obs_submerged_mp40 = BotLocomotionObservation {
        water_level: 3,
        air_left_ms: 3_000,
        weapon: 3, // WP_MP40 (not waterproof)
        ..obs_open
    };
    let r_water_mp40 = loco.step(&obs_submerged_mp40, BotDifficulty::Hard, &breakable, false);
    assert_eq!(r_water_mp40.cmd.up_move, 127, "low breath must surface");
    assert_eq!(
        r_water_mp40.cmd.buttons & buttons::BUTTON_ATTACK,
        0,
        "non-waterproof weapon must not fire while submerged"
    );

    // Waterproof melee weapon (WP_KNIFE = 1) may still attack breakables underwater.
    assert!(weapon_can_fire_underwater(1));
    assert!(!weapon_can_fire_underwater(3));
    let obs_submerged_knife = BotLocomotionObservation {
        weapon: 1,
        ..obs_submerged_mp40
    };
    let r_water_knife = loco.step(&obs_submerged_knife, BotDifficulty::Hard, &breakable, false);
    assert_ne!(r_water_knife.cmd.buttons & buttons::BUTTON_ATTACK, 0);

    // 6. Doorway activation pulses BUTTON_ACTIVATE.
    let door_path = NavPath {
        waypoints: vec![NavWaypoint {
            pos: Vec3::new(48.0, 0.0, 0.0),
            area_flags: NAV_AREA_DOORWAY,
            poly: None,
            offmesh_link: None,
            is_offmesh_exit: false,
        }],
        corridor: Vec::new(),
        total_cost: 48.0,
        partial: false,
        expansions: 1,
        nav_generation: 0,
    };
    loco.set_path(door_path);
    let r_door = loco.step(&obs_open, BotDifficulty::Hard, &[], false);
    assert_ne!(r_door.cmd.buttons & buttons::BUTTON_ACTIVATE, 0);
}

#[test]
fn stuck_detector_tiered_recovery_and_warmup_or_revive_pause() {
    let mut stuck = BotStuckDetector::new();

    // Paused (warmup or post-revive stand-up): never accumulates stuck time.
    for _ in 0..30 {
        let act = stuck.update(Vec3::ZERO, 100, true, true, true, false);
        assert_eq!(act, StuckRecoveryAction::None);
    }
    assert_eq!(stuck.stalled_ms(), 0);

    // Active play without progress: None -> Tier 1 JumpAndStrafe -> Tier 2 Repath -> Tier 3 Kill.
    assert_eq!(
        stuck.update(Vec3::ZERO, 50, true, false, true, false),
        StuckRecoveryAction::None
    );
    assert_eq!(
        stuck.update(Vec3::ZERO, 500, true, false, true, false),
        StuckRecoveryAction::None
    );
    let tier1 = stuck.update(Vec3::ZERO, 300, true, false, true, false);
    assert!(matches!(tier1, StuckRecoveryAction::JumpAndStrafe { .. }));

    let tier2 = stuck.update(Vec3::ZERO, 1_100, true, false, true, false);
    assert_eq!(tier2, StuckRecoveryAction::Repath);

    let tier3 = stuck.update(Vec3::ZERO, 4_500, true, false, true, false);
    assert_eq!(tier3, StuckRecoveryAction::KillFallback);

    // Moving >= 12 Quake units clears stuck state immediately.
    assert_eq!(
        stuck.update(Vec3::new(32.0, 0.0, 0.0), 50, true, false, true, false),
        StuckRecoveryAction::None
    );
    assert_eq!(stuck.stalled_ms(), 0);
}

#[test]
fn recovery_jump_requires_leaving_the_obstacle_even_after_replanning() {
    let mut loco = BotLocomotionState::new();
    let path = NavPath {
        waypoints: vec![NavWaypoint {
            pos: Vec3::X * 512.0,
            area_flags: NAV_AREA_WALKABLE,
            poly: None,
            offmesh_link: None,
            is_offmesh_exit: false,
        }],
        corridor: Vec::new(),
        total_cost: 512.0,
        partial: false,
        expansions: 1,
        nav_generation: 0,
    };
    loco.set_path(path.clone());
    let mut obs = BotLocomotionObservation {
        dt_ms: 100,
        ..Default::default()
    };
    let mut hops = 0;
    let mut repaths = 0;
    for tick in 0..45 {
        obs.server_time_ms = tick * 100;
        // Hopping and lateral shuffling against the same wall.
        obs.origin.z = if (8..12).contains(&tick) { 40.0 } else { 0.0 };
        if tick == 22 {
            obs.origin.y = 16.0;
            loco.set_path(path.clone());
        }
        let step = loco.step(&obs, BotDifficulty::Normal, &[], false);
        hops += i32::from(step.cmd.up_move > 0);
        if step.repath_requested {
            repaths += 1;
            loco.set_path_keeping_stuck(path.clone());
        }
    }
    assert_eq!((hops, repaths), (1, 2));

    // A new obstacle farther along the route can still trigger recovery.
    obs.origin = Vec3::X * 128.0;
    for _ in 0..8 {
        obs.server_time_ms += 100;
        let step = loco.step(&obs, BotDifficulty::Normal, &[], false);
        hops += i32::from(step.cmd.up_move > 0);
    }
    assert_eq!(hops, 2);
}

#[test]
fn stuck_detector_ignores_tier1_jump_height_but_counts_ladder_climbs() {
    let mut stuck = BotStuckDetector::new();
    let _ = stuck.update(Vec3::ZERO, 50, true, false, true, false);
    let _ = stuck.update(Vec3::ZERO, 800, true, false, true, false);
    // A wall-pinned bot hopping in place (Tier-1 jump) must keep escalating to a repath.
    let hop = stuck.update(Vec3::new(2.0, 0.0, 40.0), 1_100, true, false, true, false);
    assert_eq!(hop, StuckRecoveryAction::Repath);

    // On a ladder vertical travel is real progress.
    let mut climber = BotStuckDetector::new();
    let _ = climber.update(Vec3::ZERO, 50, true, false, true, true);
    let _ = climber.update(Vec3::ZERO, 800, true, false, true, true);
    let up = climber.update(Vec3::new(0.0, 0.0, 40.0), 100, true, false, true, true);
    assert_eq!(up, StuckRecoveryAction::None);
    assert_eq!(climber.stalled_ms(), 0);
}

#[test]
fn quota_256_slots_team_balance_human_yield_commands_and_map_change() {
    // 1. Cvar registration & sync round-trip.
    let mut cvars = CvarRegistry::new();
    let mut cfg = BotConfig::default();
    cfg.register_cvars(&mut cvars);
    cvars.set_bool("bot_enable", true).unwrap();
    cvars.set_i32("bot_minplayers", 256).unwrap();
    cvars.set_i32("bot_maxbots", 256).unwrap();
    cvars.set_i32("bot_difficulty", 6).unwrap();
    cfg.sync_from_cvars(&cvars);
    assert!(cfg.enable);
    assert_eq!(cfg.min_players, 256);
    assert_eq!(cfg.max_bots, 256);
    assert_eq!(cfg.difficulty, BotDifficulty::Insane);

    // 2. Command parsing (`addbot` / `kickbots`).
    assert_eq!(
        parse_bot_command("addbot axis medic Hans").unwrap(),
        BotCommand::AddBot {
            team: Some(BotTeam::Axis),
            class: Some(BotClass::Medic),
            name: Some("Hans".to_owned()),
        }
    );
    assert_eq!(
        parse_bot_command("kickbots allies").unwrap(),
        BotCommand::KickBots {
            team: Some(BotTeam::Allies),
        }
    );
    assert!(parse_bot_command("addbot spectator").is_err());

    // 3. Scale cleanly to 256 slots with unique names, bot userinfo flag, and 128/128 balance.
    let mut mgr = BotManager::new(cfg);
    let occupied = vec![false; MAX_BOT_SLOTS];
    let applied = mgr.reconcile_quota(MAX_BOT_SLOTS, 0, 0, &occupied, false);
    assert_eq!(applied.added.len(), 256);
    assert_eq!(mgr.bot_count(), 256);
    assert_eq!(mgr.team_counts(), (128, 128));
    let unique_names: std::collections::HashSet<&str> =
        applied.added.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(unique_names.len(), 256);
    assert!(applied.added.iter().all(|s| is_bot_userinfo(&s.userinfo)));

    // 4. Incoming human on full 256-slot server vacates 1 bot immediately so humans are never
    //    blocked.
    let full = vec![true; MAX_BOT_SLOTS];
    let yield_res = mgr.reconcile_quota(MAX_BOT_SLOTS, 0, 0, &full, true);
    assert_eq!(yield_res.kicked.len(), 1);
    assert_eq!(mgr.bot_count(), 255);

    // 5. Warmup auto-ready + map change persistence.
    mgr.set_match_phase(BotMatchPhase::Warmup);
    let slot0 = mgr.agents().next().unwrap().client_num;
    let tick_in = BotTickInput {
        locomotion: BotLocomotionObservation::default(),
        vital: BotVitalInput::default(),
        obstacles: &[],
        disguised_covert: false,
        goal_override: None,
    };
    let out_warmup_1 = mgr.tick_bot(slot0, None, &tick_in).expect("warmup tick 1");
    assert!(out_warmup_1.client_commands.iter().any(|c| c == "ready"));
    let out_warmup_2 = mgr.tick_bot(slot0, None, &tick_in).expect("warmup tick 2");
    assert!(!out_warmup_2.client_commands.iter().any(|c| c == "ready"));

    // Map change keeps all 255 bots, clears dynamic nav gates, and resets warmup ready state.
    mgr.dynamic_nav
        .set_bridge_built(NavPolyRef::new(0, 0), false);
    mgr.on_map_change();
    assert_eq!(mgr.bot_count(), 255);
    assert!(
        mgr.dynamic_nav
            .is_poly_passable(NavPolyRef::new(0, 0), BotTeam::Axis, false)
    );
    assert!(!mgr.agent(slot0).unwrap().ready_sent);
}
