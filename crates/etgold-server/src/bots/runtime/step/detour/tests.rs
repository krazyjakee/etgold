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
