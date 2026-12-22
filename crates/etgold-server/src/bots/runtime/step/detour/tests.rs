use super::*;

fn solid_box(mins: Vec3, maxs: Vec3) -> etgold_bsp::EgwCollisionBrush {
    let planes = [Vec3::X, Vec3::Y, Vec3::Z]
        .into_iter()
        .flat_map(|axis| [(axis, maxs), (-axis, mins)])
        .map(|(normal, corner)| etgold_bsp::EgwBrushPlane {
            normal: normal.to_array(),
            dist: normal.dot(corner),
            surface_flags: 0,
        })
        .collect();
    etgold_bsp::EgwCollisionBrush {
        mins: mins.to_array(),
        maxs: maxs.to_array(),
        contents: etgold_physics::CONTENTS_SOLID,
        planes,
    }
}

fn test_map() -> etgold_bsp::EgwManifest {
    etgold_bsp::EgwManifest::parse(
        r#"version = 1
        name = "detour"
        world_mins = [-512.0, -512.0, -128.0]
        world_maxs = [512.0, 512.0, 256.0]"#,
    )
    .unwrap()
}

#[test]
fn squad_posts_need_a_walkable_approach_even_with_a_wall_in_reach() {
    let mut map = test_map();
    map.collision_brushes = vec![
        solid_box(Vec3::new(-256., -256., -64.), Vec3::new(48., 256., 0.)),
        solid_box(Vec3::new(160., -256., 0.), Vec3::new(176., 256., 112.)),
    ];
    let world = etgold_physics::EgwCollisionWorld::from_manifest(&map, vec![]);
    let anchor = Vec3::new(0., 0., 24.);
    assert!(squad_stand_point(&world, anchor, Vec2::X).is_none());
    assert!(squad_stand_point(&world, anchor, -Vec2::X).is_some());
}

#[test]
fn squad_spreads_out_holds_through_leader_turns_and_follows_again() {
    use crate::bots::BotTeam;
    use crate::bots::runtime::tests::{auto_soldiers, bot_tick};
    use crate::interest::EntityTeam;
    use crate::territory::ExpandedFireteamManager;

    let mut map = test_map();
    map.collision_brushes = vec![
        solid_box(Vec3::new(-512., -512., -64.), Vec3::new(512., 512., 0.)),
        solid_box(Vec3::new(-512., -192., 0.), Vec3::new(512., -176., 112.)),
    ];
    let world = etgold_physics::EgwCollisionWorld::from_manifest(&map, vec![]);
    let (mut runtime, mut players) = auto_soldiers(&world, 3);
    let anchor = Vec3::new(0., 0., 24.);
    let mut leader = players[0].clone();
    leader.slot_idx = 3;
    leader.is_bot = false;
    leader.origin = anchor;
    players.push(leader);
    let mut teams = ExpandedFireteamManager::new();
    let id = teams.create_fireteam(EntityTeam::Allies, 3, false).unwrap();
    for (slot, p) in players[..3].iter_mut().enumerate() {
        p.origin = Vec3::new(-336., slot as f32 * 80. - 80., 24.);
        teams
            .join_fireteam(id, slot as i32, EntityTeam::Allies)
            .unwrap();
        runtime.on_bot_joined_fireteam(slot, id, 3, 1_000);
    }
    runtime.on_human_team_message(
        true,
        3,
        BotTeam::Allies,
        anchor,
        "FollowMe",
        1_000,
        Some(&teams),
    );
    let _ = runtime.step_tick(&bot_tick(&world, &players, 0), None, Some(&mut teams));
    assert!(
        runtime
            .brains
            .values()
            .all(|b| b.pending_human_assist.is_none())
    );
    let _ = runtime.step_tick(&bot_tick(&world, &players, 15), None, Some(&mut teams));
    let posts = [0, 1, 2].map(|slot| runtime.manager.agent(slot).unwrap().goal.unwrap());
    assert!(
        (-160.0..-132.0).contains(&posts[0].y),
        "right wall: {posts:?}"
    );
    assert!(posts[1].y > 96.0 && posts[2].x < -96.0);
    for (i, post) in posts.iter().enumerate() {
        assert!(posts[..i].iter().all(|p| p.distance(*post) >= 88.0));
        players[i].origin = *post;
    }
    for tick in 16..40 {
        players[3].view_angles.y += 30.0;
        players[3].origin.x = (tick % 2) as f32 * 10.0;
        let batch = runtime.step_tick(&bot_tick(&world, &players, tick), None, Some(&mut teams));
        assert_eq!(batch.actions.len(), 3);
        for action in batch.actions {
            assert_eq!((action.cmd.forward_move, action.cmd.right_move), (0, 0));
            assert!(!action.client_commands.iter().any(|cmd| cmd == "kill"));
        }
    }
    players[3].origin.x = 320.0;
    players[3].velocity.x = 160.0;
    players[3].view_angles.y = 0.0;
    let _ = runtime.step_tick(&bot_tick(&world, &players, 40), None, Some(&mut teams));
    assert!(
        runtime
            .manager
            .agents()
            .all(|a| a.goal.is_some_and(|g| g.x > 100.0))
    );

    // An explicit hold uses the ordered position even after the leader moves on.
    players[3].origin = anchor;
    runtime.on_human_team_message(
        false,
        3,
        BotTeam::Allies,
        anchor,
        "hold",
        3_000,
        Some(&teams),
    );
    players[3].origin.x = 320.0;
    let held = runtime.step_tick(&bot_tick(&world, &players, 41), None, Some(&mut teams));
    assert!(
        held.actions
            .iter()
            .all(|a| a.cmd.forward_move == 0 && a.cmd.right_move == 0)
    );
}

#[test]
fn walking_detours_allow_shallows_but_do_not_sink_to_the_riverbed() {
    let mut map = test_map();
    let mut water = solid_box(
        Vec3::new(-256.0, -256.0, -120.0),
        Vec3::new(256.0, 256.0, 0.0),
    );
    water.contents = etgold_physics::CONTENTS_WATER;
    map.collision_brushes = vec![
        water,
        solid_box(
            Vec3::new(-256.0, -256.0, -120.0),
            Vec3::new(256.0, 256.0, -56.0),
        ),
        solid_box(
            Vec3::new(48.0, -256.0, -56.0),
            Vec3::new(256.0, 256.0, -16.0),
        ),
    ];
    let world = etgold_physics::EgwCollisionWorld::from_manifest(&map, vec![]);
    let surface = Vec3::new(0.0, 0.0, -8.0);
    assert!(walk(&world, surface, -Vec2::X, 32.0).is_none());
    let shore = Vec3::new(64.0, 0.0, 8.0);
    assert!(walk(&world, shore, Vec2::X, 32.0).is_some());
}

#[test]
fn swimmer_finds_a_low_landing_beside_a_high_bank() {
    let mut map = test_map();
    let mut water = solid_box(
        Vec3::new(-512.0, -512.0, -120.0),
        Vec3::new(512.0, 512.0, 12.0),
    );
    water.contents = etgold_physics::CONTENTS_WATER;
    map.collision_brushes = vec![
        water,
        solid_box(Vec3::new(48.0, -80.0, -64.0), Vec3::new(256.0, 80.0, 112.0)),
        solid_box(Vec3::new(-40.0, 96.0, -64.0), Vec3::new(40.0, 256.0, 16.0)),
    ];
    let world = etgold_physics::EgwCollisionWorld::from_manifest(&map, vec![]);
    let exit = find_bank_exit(&world, Vec3::ZERO, Vec3::X * 400.0).expect("low bank");
    assert!(exit.y > 80.0 && exit.z > 12.0);
}

#[test]
fn detour_turns_squarely_for_a_patient_flush_against_the_far_side() {
    let mut map = test_map();
    map.collision_brushes = vec![
        solid_box(Vec3::new(-512., -512., -64.), Vec3::new(512., 512., 0.)),
        solid_box(Vec3::new(20., -90., 0.), Vec3::new(28., 90., 112.)),
    ];
    let world = etgold_physics::EgwCollisionWorld::from_manifest(&map, vec![]);
    let medic = Vec3::new(0., 0., 24.);
    let patient = Vec3::new(48., 0., 24.);
    assert!(!direct_walk_clear(&world, medic, patient));
    let path = find_wall_detour(&world, medic, patient).expect("route around wall");
    assert!(path[0].y.abs() > 107.);
    assert!(direct_walk_clear(&world, *path.last().unwrap(), patient));
}

#[test]
fn grounded_probes_climb_a_step_and_detour_around_a_rock() {
    let mut map = test_map();
    map.collision_brushes = vec![
        solid_box(
            Vec3::new(-512.0, -512.0, -64.0),
            Vec3::new(512.0, 512.0, 0.0),
        ),
        solid_box(Vec3::new(64.0, -512.0, 0.0), Vec3::new(512.0, 512.0, 12.0)),
    ];
    let origin = Vec3::new(0.0, 0.0, 24.0);
    let goal = Vec3::new(300.0, 0.0, 36.0);
    let world = etgold_physics::EgwCollisionWorld::from_manifest(&map, vec![]);
    assert!(direct_walk_clear(&world, origin, goal));
    assert!(!direct_walk_clear(&world, origin, goal + Vec3::Z * 180.0));

    map.collision_brushes.push(solid_box(
        Vec3::new(90.0, -40.0, 12.0),
        Vec3::new(130.0, 40.0, 108.0),
    ));
    let world = etgold_physics::EgwCollisionWorld::from_manifest(&map, vec![]);
    assert!(!direct_walk_clear(&world, origin, goal));
    // A forward sweep, one backoff step, and one 64-unit tangent consume
    // seven traces. A second tangent or forward search must wait.
    let mut budget = 7;
    assert!(find_wall_detour_budgeted(&world, origin, goal, Some(&mut budget)).is_none());
    assert_eq!(budget, 0);
    let points = find_wall_detour(&world, origin, goal).expect("route around rock");
    assert!(points[0].y.abs() > 40.0);
    assert!(points.last().unwrap().x > 130.0);
}

#[test]
fn pacing_across_a_route_repaths_but_advancing_and_combat_strafing_do_not() {
    use crate::bots::runtime::vfs_load::direct_fallback_path;
    use crate::bots::{
        BotDifficulty, BotLocomotionObservation, BotLocomotionState, StuckRecoveryAction,
    };

    let mut loco = BotLocomotionState::new();
    loco.set_path(direct_fallback_path(Vec3::ZERO, Vec3::X * 512.0, 0));
    let mut obs = BotLocomotionObservation {
        dt_ms: 100,
        ..Default::default()
    };
    let mut repaths = 0;
    for tick in 0..21 {
        obs.server_time_ms = tick * 100;
        obs.origin.y = if tick % 2 == 0 { 0.0 } else { 32.0 };
        let step = loco.step(&obs, BotDifficulty::Normal, &[], false);
        repaths += i32::from(step.repath_requested);
    }
    assert_eq!(repaths, 1);
    obs.origin.x = 32.0;
    let step = loco.step(&obs, BotDifficulty::Normal, &[], false);
    assert_eq!(step.stuck_action, StuckRecoveryAction::None);
    assert!(!loco.is_stalled());

    obs.in_combat = true;
    for tick in 1..21 {
        obs.server_time_ms += 100;
        obs.origin.y = if tick % 2 == 0 { 0.0 } else { 32.0 };
        let step = loco.step(&obs, BotDifficulty::Normal, &[], false);
        assert_eq!(step.stuck_action, StuckRecoveryAction::None);
    }
}

#[test]
fn detour_around_the_rotated_seawall_only_while_intact() {
    use crate::interest::EntityTeam;
    use crate::objectives::MapObjectives;

    // Dublon Harbor translated onto a flat patch of test terrain.
    let mut objectives = MapObjectives::from_entity_string(
        r#"{ "classname" "egw_objective" "objective_id" "seawall_breach"
            "origin" "0 0 0" "angle" "90" "kind" "destructible" "team" "axis"
            "rebuildable" "0" "solid_boxes" "-128 -32 0 128 32 128" }"#,
    );
    let mut map = test_map();
    map.collision_brushes = vec![solid_box(
        Vec3::new(-512.0, -512.0, -64.0),
        Vec3::new(512.0, 512.0, 0.0),
    )];
    let world = etgold_physics::EgwCollisionWorld::from_manifest(&map, vec![]);
    let start = Vec3::new(-180.0, 0.0, 24.0);
    let goal = Vec3::new(255.0, 0.0, 24.0);
    let mut hulls = Vec::new();
    add_objective_hulls(&mut hulls, &objectives.bot_targets(), start, 384.0);
    assert_eq!(hulls.len(), 1);
    let points = find_hull_detour(&world, &hulls, start, goal).expect("gate detour");
    assert!(points.iter().any(|p| p.y.abs() > 128.0 + 18.0));
    let mut from = start;
    for to in points.into_iter().chain([goal]) {
        assert!(!hulls[0].blocks_segment(from, to));
        from = to;
    }

    assert!(objectives.destroy(0, EntityTeam::Allies));
    hulls.clear();
    add_objective_hulls(&mut hulls, &objectives.bot_targets(), start, 384.0);
    assert!(hulls.is_empty());
    assert!(find_hull_detour(&world, &hulls, start, goal).is_none());
}

/// Tank-sized hull at the origin facing +X: inflated footprint spans x ±183, y ±107.
fn tank() -> HullFootprint {
    HullFootprint::new(
        Vec3::ZERO,
        0.0,
        Vec3::new(-146.0, -70.0, 0.0),
        Vec3::new(146.0, 70.0, 104.0),
    )
    .expect("finite hull")
}

#[test]
fn segment_through_hull_is_blocked_and_beside_it_is_not() {
    let hull = tank();
    let z = 24.0;
    assert!(hull.blocks_segment(Vec3::new(-300.0, 0.0, z), Vec3::new(300.0, 0.0, z)));
    assert!(!hull.blocks_segment(Vec3::new(-300.0, 150.0, z), Vec3::new(300.0, 150.0, z)));
    // Pressed against the side: inside the inflated footprint even when walking away.
    assert!(hull.blocks_segment(Vec3::new(0.0, 90.0, z), Vec3::new(0.0, 400.0, z)));
    // Far above the deck (e.g. on a bridge) the hull is irrelevant.
    assert!(!hull.blocks_segment(Vec3::new(-300.0, 0.0, 400.0), Vec3::new(300.0, 0.0, 400.0)));
}

#[test]
fn yawed_hull_footprint_rotates() {
    let hull = HullFootprint::new(
        Vec3::ZERO,
        90.0,
        Vec3::new(-146.0, -70.0, 0.0),
        Vec3::new(146.0, 70.0, 104.0),
    )
    .expect("finite hull");
    // Long axis now runs along Y.
    assert!(hull.blocks_point(Vec3::new(0.0, 170.0, 24.0)));
    assert!(!hull.blocks_point(Vec3::new(170.0, 0.0, 24.0)));
}

#[test]
fn push_out_reaches_nearest_edge() {
    let hull = tank();
    let out = hull.push_out(Vec2::new(10.0, 90.0));
    assert!((out - Vec2::new(10.0, 107.0)).length() < 1e-3);
    assert!(!hull.contains(out));
}

#[test]
fn corner_legs_run_along_the_edge_not_through_it() {
    let hull = tank();
    let c = hull.corners();
    for (i, &corner) in c.iter().enumerate() {
        assert!(!hull.segment_hits(corner, c[(i + 1) % c.len()]));
    }
    assert!(hull.segment_hits(c[0], c[2]));
}

#[test]
fn lateral_detour_survives_corner_overshoot_and_partial_path_continuation() {
    use crate::bots::runtime::vfs_load::direct_fallback_path;
    use crate::bots::{BotDifficulty, BotLocomotionObservation, BotLocomotionState};

    let mut path = direct_fallback_path(Vec3::ZERO, Vec3::X * 320., 0);
    path.partial = true;
    let mut loco = BotLocomotionState::new();
    loco.set_path(path);
    let turn = Vec3::new(-6., 64., 0.);
    let exit = Vec3::new(120., 40., 0.);
    loco.insert_detour(&[turn, exit]);
    let mut obs = BotLocomotionObservation::default();
    for (origin, expected) in [(Vec3::ZERO, turn), (turn, exit)] {
        obs.origin = origin;
        let _ = loco.step(&obs, BotDifficulty::Hard, &[], false);
        assert_eq!(loco.current_waypoint().unwrap().pos, expected);
        assert!(!loco.take_partial_continuation(1_000));
    }
    obs.origin = exit;
    let _ = loco.step(&obs, BotDifficulty::Hard, &[], false);
    assert!(loco.take_partial_continuation(1_000));
}

#[test]
fn allied_bot_recovers_second_cipher_book_on_open_ground_and_between_trunks() {
    use crate::bots::EgwObjectiveMap;
    use crate::bots::runtime::tests::{auto_soldiers, bot_tick};
    use crate::bots::tests::{empty_tile, make_navmesh, push_quad_poly};
    use crate::interest::EntityTeam;
    use crate::objectives::MapObjectives;
    use etgold_physics::{EgwCollisionWorld, PmoveInput, PmovePlayerState, pmove};

    let entities = r#"
        { "classname" "egw_carryable" "objective_id" "cipher_book_1"
          "carryable_id" "books" "team" "allies" "origin" "-320 0 0" "radius" "56" }
        { "classname" "egw_carryable" "objective_id" "cipher_book_2"
          "carryable_id" "books" "team" "allies" "origin" "-240 0 0" "radius" "56" }
        { "classname" "egw_dropoff_zone" "objective_id" "cipher_extraction"
          "carryable_id" "books" "team" "allies" "count_target" "2"
          "origin" "360 300 0" "radius" "96" }
    "#;
    // Both touch points are off the edge of a coarse mesh that misses the trunks.
    let mut tile = empty_tile(0, 0);
    push_quad_poly(
        &mut tile,
        0,
        -400.,
        -400.,
        300.,
        400.,
        0.,
        NAV_AREA_WALKABLE,
        48.,
    );
    let mut nav = make_navmesh(vec![tile], [1, 1], vec![]);
    nav.origin_xy = [-400., -400.];
    nav.tile_size = 1024.;
    for forest in [false, true] {
        let mut map = test_map();
        map.collision_brushes = vec![solid_box(
            Vec3::new(-512., -512., -64.),
            Vec3::new(512., 512., 0.),
        )];
        if forest {
            // Side and rear trunks leave only diagonal gaps around the one ahead.
            for (x, y) in [(108., 0.), (0., -64.), (0., 64.), (-60., 0.)] {
                map.collision_brushes.push(solid_box(
                    Vec3::new(x - 9., y - 9., 0.),
                    Vec3::new(x + 9., y + 9., 144.),
                ));
            }
        }
        let world = EgwCollisionWorld::from_manifest(&map, vec![]);
        let (mut runtime, mut players) = auto_soldiers(&world, 1);
        runtime.egw_objective_map = Some(EgwObjectiveMap::from_entity_string(entities));
        let mut objectives = MapObjectives::from_entity_string(entities);
        let allies = EntityTeam::Allies;
        let _ = objectives.try_touch_carryable(1, allies, Vec3::X * -240., 0);
        assert!(objectives.drop_carryable(1, Vec3::X * 360., 500, Some(1)));
        let mut body = PmovePlayerState {
            origin: Vec3::Z * 24.125,
            command_time: 950,
            ..Default::default()
        };
        for tick in 0..200 {
            players[0].origin = body.origin;
            players[0].velocity = body.velocity;
            players[0].view_angles = body.view_angles;
            let tasks = objectives.bot_carryable_tasks();
            let ctx = BotWorldContext {
                navmesh: Some(&nav),
                carryable_tasks: &tasks,
                ..bot_tick(&world, &players, tick)
            };
            let batch = runtime.step_tick(&ctx, None, None);
            if tick == 0 {
                assert_eq!(runtime.debug_job_label(0), "ObjSteal@cipher_book_2");
            }
            let cmd = &batch.actions[0].cmd;
            let input = PmoveInput {
                server_time: cmd.server_time,
                angles: Vec3::from_array(cmd.angles.map(|a| etgold_net::short2angle(a as i16))),
                forward_move: cmd.forward_move,
                right_move: cmd.right_move,
                up_move: cmd.up_move,
                ..Default::default()
            };
            pmove(&mut body, &input, &world, &Default::default());
            let _ = objectives.try_touch_carryable(0, allies, body.origin, ctx.level_time_ms);
            if objectives
                .try_deliver_carryable(0, allies, body.origin)
                .is_some()
            {
                break;
            }
        }
        assert!(
            objectives.is_objective_complete("cipher_book_2"),
            "forest={forest}, stopped at {:?}, job={}",
            body.origin,
            runtime.debug_job_label(0)
        );
    }
}

#[test]
fn dublon_town_bot_leaves_a_repeated_partial_endpoint_and_reaches_the_flag() {
    run_town_approach(false);
}

#[test]
fn dublon_town_bot_goes_around_a_blocked_exit_from_the_partial_route() {
    run_town_approach(true);
}

fn run_town_approach(blocked: bool) {
    use crate::bots::tests::{empty_tile, make_navmesh, push_quad_poly};
    use crate::bots::{BotClass, BotTeam, EgwObjectiveMap};
    use crate::objectives::MapObjectives;
    use etgold_physics::{
        EgwCollisionWorld, PERS_TEAM, PmType, PmoveInput, PmovePlayerState, STAT_HEALTH, pmove,
    };

    // Dublon Town Square with a synthetic gap in the mesh over a walkable floor.
    // A* can only return the spawn polygon's centre until the bot leaves it.
    let entities = r#"
        { "classname" "worldspawn" "egw_defending_team" "axis" }
        { "classname" "egw_objective" "objective_id" "seawall_breach"
          "origin" "5200 -5400 64" "kind" "destructible" "team" "axis" }
        { "classname" "egw_capture_flag" "flag_id" "flag_dublon_town"
          "initial_team" "axis" "origin" "1400 -4800 96.01" "radius" "112" }
    "#;
    let objectives = MapObjectives::from_entity_string(entities);
    let flags = objectives.bot_capture_flags();
    let targets = objectives.bot_targets();
    let mut map = test_map();
    map.world_mins = [800., -5000., 0.];
    map.world_maxs = [1600., -4600., 256.];
    map.collision_brushes = vec![solid_box(
        Vec3::from_array(map.world_mins),
        Vec3::new(1600., -4600., 96.),
    )];
    if blocked {
        map.collision_brushes.push(solid_box(
            Vec3::new(1070., -4812., 96.),
            Vec3::new(1090., -4788., 208.),
        ));
    }
    let world = EgwCollisionWorld::from_manifest(&map, vec![]);
    let mut tile = empty_tile(0, 0);
    for (left, right) in [(936., 1064.), (1110., 1500.)] {
        push_quad_poly(
            &mut tile,
            0,
            left,
            -4960.,
            right,
            -4640.,
            96.,
            NAV_AREA_WALKABLE,
            48.,
        );
    }
    let mut nav = make_navmesh(vec![tile], [1, 1], vec![]);
    nav.origin_xy = [800., -5000.];
    nav.tile_size = 800.;

    let mut runtime = BotRuntime::new();
    runtime.egw_objective_map = Some(EgwObjectiveMap::from_entity_string(entities));
    runtime
        .manager
        .register_bot_slot(0, BotTeam::Allies, Some(BotClass::Soldier), None, true)
        .unwrap();
    runtime.on_bot_added(0);
    let mut body = PmovePlayerState {
        origin: Vec3::new(1000., -4800., 120.125),
        ..Default::default()
    };
    let mut saw_partial = false;
    let mut sidestepped = false;
    for tick in 0..140 {
        let mut ps = etgold_net::PlayerState {
            origin: body.origin,
            velocity: body.velocity,
            viewangles: body.view_angles,
            pm_type: PmType::Normal as i32,
            ..Default::default()
        };
        ps.persistant[PERS_TEAM] = 2;
        ps.stats[STAT_HEALTH] = 100;
        let players = [BotPlayerObservation::from_player_state(
            0, true, ps, None, &world,
        )];
        let ctx = BotWorldContext {
            tick,
            level_time_ms: (tick as i32 + 1) * 50,
            dt_ms: 50,
            sv_fps: 20,
            human_count: 1,
            friendly_fire: false,
            world: &world,
            navmesh: Some(&nav),
            players: &players,
            vehicles: &[],
            smoke_clouds: &[],
            hazards: &[],
            pickups: &[],
            armed_dynamite: &[],
            unarmed_dynamite: &[],
            team_landmines: (0, 0),
            map_objectives: &targets,
            capture_flags: &flags,
            carryable_tasks: &[],
            mg42_emplacements: &[],
        };
        let batch = runtime.step_tick(&ctx, None, None);
        let agent = runtime.manager.agent(0).unwrap();
        saw_partial |= agent.locomotion.path().is_some_and(|p| p.partial);
        let action = &batch.actions[0];
        assert!(!action.client_commands.iter().any(|c| c == "kill"));
        let cmd = &action.cmd;
        let input = PmoveInput {
            server_time: cmd.server_time,
            angles: Vec3::from_array(cmd.angles.map(|a| etgold_net::short2angle(a as i16))),
            forward_move: cmd.forward_move,
            right_move: cmd.right_move,
            up_move: cmd.up_move,
            ..Default::default()
        };
        pmove(&mut body, &input, &world, &Default::default());
        sidestepped |= (body.origin.y - flags[0].pos.y).abs() > 48.;
    }
    assert!(saw_partial);
    if blocked {
        assert!(sidestepped, "bot must move around the obstruction");
    }
    assert_eq!(runtime.debug_job_label(0), "ObjFlag@flag_dublon_town");
    assert!(
        body.origin.distance(flags[0].pos) < flags[0].radius,
        "bot stopped at {:?} en route to {:?}",
        body.origin,
        flags[0].pos
    );
}
