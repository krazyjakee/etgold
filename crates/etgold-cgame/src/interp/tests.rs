use std::f32::consts::FRAC_PI_2;

use super::movers::adjust_position_for_mover;
use super::trajectory::bg_evaluate_trajectory_with_gravity_sub_ms;
use super::*;
use crate::bg_public::ET_BEAM;

fn make_tr(
    tr_type: TrajectoryType,
    tr_time: i32,
    tr_duration: i32,
    tr_base: Vec3,
    tr_delta: Vec3,
) -> Trajectory {
    Trajectory {
        tr_type,
        tr_type_raw: tr_type.as_i32(),
        tr_time,
        tr_duration,
        tr_base,
        tr_delta,
    }
}

#[test]
fn evaluate_all_required_trajectory_types_and_deltas() {
    // TR_STATIONARY & TR_INTERPOLATE
    let st = make_tr(
        TrajectoryType::Stationary,
        1000,
        0,
        Vec3::new(10.0, 20.0, 30.0),
        Vec3::new(100.0, 0.0, 0.0),
    );
    assert_eq!(
        bg_evaluate_trajectory(&st, 2500),
        Vec3::new(10.0, 20.0, 30.0)
    );
    assert_eq!(bg_evaluate_trajectory_delta(&st, 2500), Vec3::ZERO);

    let interp = make_tr(
        TrajectoryType::Interpolate,
        1000,
        0,
        Vec3::new(5.0, 6.0, 7.0),
        Vec3::X,
    );
    assert_eq!(
        bg_evaluate_trajectory(&interp, 2500),
        Vec3::new(5.0, 6.0, 7.0)
    );
    assert_eq!(bg_evaluate_trajectory_delta(&interp, 2500), Vec3::ZERO);

    // TR_LINEAR
    let lin = make_tr(
        TrajectoryType::Linear,
        1000,
        0,
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(200.0, -100.0, 50.0),
    );
    assert!((bg_evaluate_trajectory(&lin, 1500) - Vec3::new(100.0, -50.0, 25.0)).length() < 1e-4);
    assert_eq!(
        bg_evaluate_trajectory_delta(&lin, 1500),
        Vec3::new(200.0, -100.0, 50.0)
    );

    // TR_LINEAR_STOP (clamps at tr_time + tr_duration)
    let stop = make_tr(
        TrajectoryType::LinearStop,
        1000,
        500,
        Vec3::ZERO,
        Vec3::new(100.0, 0.0, 0.0),
    );
    assert!((bg_evaluate_trajectory(&stop, 1250).x - 25.0).abs() < 1e-4);
    assert!((bg_evaluate_trajectory(&stop, 3000).x - 50.0).abs() < 1e-4);
    assert_eq!(bg_evaluate_trajectory_delta(&stop, 3000), Vec3::ZERO);
    assert_eq!(
        bg_evaluate_trajectory_delta(&stop, 1250),
        Vec3::new(100.0, 0.0, 0.0)
    );

    // TR_LINEAR_STOP with `trDuration = 0` (idle `misc_mg42` / `ET_AAGUN` `apos`, whose
    // `trDelta` holds the spawn angles) never moves off `trBase`.
    let idle_gun = make_tr(
        TrajectoryType::LinearStop,
        0,
        0,
        Vec3::new(0.0, 90.0, 0.0),
        Vec3::new(0.0, 90.0, 0.0),
    );
    assert_eq!(
        bg_evaluate_trajectory(&idle_gun, 0),
        Vec3::new(0.0, 90.0, 0.0)
    );
    assert_eq!(
        bg_evaluate_trajectory(&idle_gun, 600_000),
        Vec3::new(0.0, 90.0, 0.0)
    );
    assert_eq!(bg_evaluate_trajectory_delta(&idle_gun, 600_000), Vec3::ZERO);

    // TR_SINE (quarter period -> sin(pi/2) = 1.0, cos(pi/2) = 0.0)
    let sine = make_tr(
        TrajectoryType::Sine,
        1000,
        2000,
        Vec3::new(0.0, 0.0, 10.0),
        Vec3::new(0.0, 0.0, 32.0),
    );
    let sine_pos = bg_evaluate_trajectory(&sine, 1500);
    assert!((sine_pos.z - (10.0 + 32.0 * FRAC_PI_2.sin())).abs() < 1e-4);
    let sine_vel = bg_evaluate_trajectory_delta(&sine, 1500);
    assert!(sine_vel.z.abs() < 1e-3);

    // TR_GRAVITY (t = 1.0s => z = z0 + vz*1 - 0.5*800*1 = z0 + vz - 400)
    let grav = make_tr(
        TrajectoryType::Gravity,
        1000,
        0,
        Vec3::new(0.0, 0.0, 500.0),
        Vec3::new(100.0, 0.0, 200.0),
    );
    let gpos = bg_evaluate_trajectory(&grav, 2000);
    assert!((gpos - Vec3::new(100.0, 0.0, 300.0)).length() < 1e-4);
    let gvel = bg_evaluate_trajectory_delta(&grav, 2000);
    assert!((gvel - Vec3::new(100.0, 0.0, -600.0)).length() < 1e-4);

    // TR_GRAVITY_LOW (30% of 800 = 240 => -0.5 * 240 * 1 = -120)
    let grav_low = make_tr(
        TrajectoryType::GravityLow,
        1000,
        0,
        Vec3::new(0.0, 0.0, 500.0),
        Vec3::ZERO,
    );
    assert!((bg_evaluate_trajectory(&grav_low, 2000).z - 380.0).abs() < 1e-4);
    assert!((bg_evaluate_trajectory_delta(&grav_low, 2000).z - (-240.0)).abs() < 1e-4);

    // TR_GRAVITY_PAUSED
    let paused = make_tr(
        TrajectoryType::GravityPaused,
        1000,
        0,
        Vec3::new(1.0, 2.0, 3.0),
        Vec3::new(50.0, 0.0, 100.0),
    );
    assert_eq!(
        bg_evaluate_trajectory(&paused, 3000),
        Vec3::new(1.0, 2.0, 3.0)
    );
    assert_eq!(bg_evaluate_trajectory_delta(&paused, 3000), Vec3::ZERO);

    // TR_ACCELERATE (duration 2.0s, target vel 200 -> a = 100 -> at t = 1s, p = 50, v = 100)
    let acc = make_tr(
        TrajectoryType::Accelerate,
        1000,
        2000,
        Vec3::ZERO,
        Vec3::new(200.0, 0.0, 0.0),
    );
    assert!((bg_evaluate_trajectory(&acc, 2000).x - 50.0).abs() < 1e-4);
    assert!((bg_evaluate_trajectory_delta(&acc, 2000).x - 100.0).abs() < 1e-4);

    // TR_DECCELERATE (duration 2.0s, initial vel 200 -> at t = 1s, p = 150, v = 100; at t = 2s, p = 200, v = 0)
    let dec = make_tr(
        TrajectoryType::Decelerate,
        1000,
        2000,
        Vec3::ZERO,
        Vec3::new(200.0, 0.0, 0.0),
    );
    assert!((bg_evaluate_trajectory(&dec, 2000).x - 150.0).abs() < 1e-4);
    assert!((bg_evaluate_trajectory_delta(&dec, 2000).x - 100.0).abs() < 1e-4);
    assert!((bg_evaluate_trajectory(&dec, 3000).x - 200.0).abs() < 1e-4);
    assert_eq!(bg_evaluate_trajectory_delta(&dec, 3000), Vec3::ZERO);
}

#[test]
fn snapshot_interpolator_wraps_angles_and_handles_inline_brush_movers() {
    let mut interp = SnapshotInterpolator::new();

    // Entity 1: player with TR_INTERPOLATE crossing yaw 350 -> 10 (shortest arc through 0).
    let mut e1_a = EntityState {
        number: 1,
        solid: encode_packed_solid_bounds(
            Vec3::new(-18.0, -18.0, -24.0),
            Vec3::new(18.0, 18.0, 48.0),
        ),
        ..EntityState::default()
    };
    e1_a.pos = make_tr(
        TrajectoryType::Interpolate,
        1000,
        0,
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::ZERO,
    );
    e1_a.apos = make_tr(
        TrajectoryType::Interpolate,
        1000,
        0,
        Vec3::new(0.0, 350.0, 0.0),
        Vec3::ZERO,
    );

    let mut e1_b = e1_a;
    e1_b.pos.tr_base = Vec3::new(100.0, 0.0, 0.0);
    e1_b.apos.tr_base = Vec3::new(0.0, 10.0, 0.0);

    // Entity 20: inline brush mover (*2 sliding door) using TR_LINEAR_STOP.
    let mut door_a = EntityState {
        number: 20,
        solid: SOLID_BMODEL,
        modelindex: 2,
        ..EntityState::default()
    };
    door_a.pos = make_tr(
        TrajectoryType::LinearStop,
        1000,
        1000,
        Vec3::new(100.0, 50.0, 0.0),
        Vec3::new(0.0, 0.0, 64.0),
    );
    let door_b = door_a;

    interp.push_snapshot(Snapshot {
        server_time: 1000,
        message_num: 1,
        valid: true,
        entities: vec![e1_a, door_a],
        ..Snapshot::default()
    });
    interp.push_snapshot(Snapshot {
        server_time: 1100,
        message_num: 2,
        valid: true,
        entities: vec![e1_b, door_b],
        ..Snapshot::default()
    });

    interp.advance_time(1050);
    assert!((interp.frame_interpolation - 0.5).abs() < 1e-6);

    let ents = interp.interpolate_entities();
    assert_eq!(ents.len(), 2);

    // Player lerped halfway to x=50 and yaw wrapped cleanly to 0° (not 180°!).
    assert!((ents[0].origin.x - 50.0).abs() < 1e-4);
    assert!(
        shortest_angle_delta(ents[0].angles.y, 0.0).abs() < 1e-4,
        "expected yaw 0°, got {}",
        ents[0].angles.y
    );

    // Inline brush door *2 evaluated at t=1050ms -> z = 0.05 * 64 = 3.2.
    assert_eq!(ents[1].inline_model_index, Some(2));
    assert!((ents[1].origin.z - 3.2).abs() < 1e-4);

    // Dynamic colliders include TempBox for player 1 and InlineModel for door 20.
    let colliders = interp.build_dynamic_colliders(&ents, 0);
    assert_eq!(colliders.len(), 2);
    assert!(matches!(
        colliders[0],
        DynamicEntityCollider::TempBox { entity_num: 1, .. }
    ));
    assert!(matches!(
        colliders[1],
        DynamicEntityCollider::InlineModel {
            entity_num: 20,
            model_idx: 2,
            ..
        }
    ));
}

#[test]
fn dynamic_colliders_skip_triggers_items_and_nonsolid_bmodels() {
    // `CG_BuildSolidList`: items, teleport / objective triggers, EBS entities and
    // `EF_NONSOLID_BMODEL` brush models never block prediction; everything else solid does.
    let mut interp = SnapshotInterpolator::new();
    let box_solid =
        encode_packed_solid_bounds(Vec3::new(-18.0, -18.0, -24.0), Vec3::new(18.0, 18.0, 48.0));
    let ent = |number: i32, e_type: i32, solid: i32, e_flags: i32| EntityState {
        number,
        e_type,
        solid,
        e_flags,
        modelindex: if solid == SOLID_BMODEL { 3 } else { 0 },
        ..EntityState::default()
    };
    let entities = vec![
        // ET_PLAYER: solid.
        ent(1, 1, box_solid, 0),
        // Item, teleporter, objective info trigger, shoutcast marker: trigger list only.
        ent(2, ET_ITEM, box_solid, 0),
        ent(3, ET_TELEPORT_TRIGGER, SOLID_BMODEL, 0),
        ent(4, ET_OID_TRIGGER, SOLID_BMODEL, 0),
        ent(5, ET_EBS_SHOUTCAST, box_solid, 0),
        // A non-solid door is skipped, a solid one is not.
        ent(6, ET_MOVER, SOLID_BMODEL, EF_NONSOLID_BMODEL),
        ent(7, ET_MOVER, SOLID_BMODEL, 0),
        // ET_CONSTRUCTIBLE goes to both lists and stays solid.
        ent(8, 33, SOLID_BMODEL, 0),
        // Not solid at all.
        ent(9, 0, 0, 0),
    ];
    for (message_num, server_time) in [(1, 1000), (2, 1100)] {
        interp.push_snapshot(Snapshot {
            server_time,
            message_num,
            valid: true,
            entities: entities.clone(),
            ..Snapshot::default()
        });
    }
    interp.advance_time(1050);
    let ents = interp.interpolate_entities();
    let collider_nums = |local: i32| {
        let mut nums: Vec<i32> = interp
            .build_dynamic_colliders(&ents, local)
            .iter()
            .map(|c| match *c {
                DynamicEntityCollider::TempBox { entity_num, .. }
                | DynamicEntityCollider::InlineModel { entity_num, .. }
                | DynamicEntityCollider::OrientedBox { entity_num, .. } => entity_num,
            })
            .collect();
        nums.sort_unstable();
        nums
    };
    assert_eq!(collider_nums(0), vec![1, 7, 8]);
    // The local player's own entity is never a collider.
    assert_eq!(collider_nums(1), vec![7, 8]);
}

#[test]
fn adjust_position_for_mover_translates_and_rotates_riders() {
    // Lift rising 100 u/s: a rider moves with it between the two times.
    let lift = EntityState {
        number: 50,
        e_type: ET_MOVER,
        pos: make_tr(
            TrajectoryType::Linear,
            1000,
            0,
            Vec3::ZERO,
            Vec3::new(0.0, 0.0, 100.0),
        ),
        ..EntityState::default()
    };
    let none = SplinePaths::default();
    let (out, delta) = adjust_position_for_mover(
        Vec3::new(5.0, 6.0, 40.0),
        &lift,
        1000,
        1100,
        Vec3::ZERO,
        &none,
    );
    assert!((out - Vec3::new(5.0, 6.0, 50.0)).length() < 1e-4);
    assert_eq!(delta, Vec3::ZERO);

    // Turntable yawing 90 deg/s around the origin carries a rider at +X to +Y.
    let turntable = EntityState {
        number: 51,
        e_type: ET_MOVER,
        apos: make_tr(
            TrajectoryType::Linear,
            0,
            0,
            Vec3::ZERO,
            Vec3::new(0.0, 90.0, 0.0),
        ),
        ..EntityState::default()
    };
    let rider = Vec3::new(100.0, 0.0, 0.0);
    let (out, delta) = adjust_position_for_mover(rider, &turntable, 0, 1000, rider, &none);
    assert!((delta.y - 90.0).abs() < 1e-4);
    assert!(
        (out - Vec3::new(0.0, 100.0, 0.0)).length() < 1e-3,
        "{out:?}"
    );

    // Non-movers, the world and out-of-range numbers are left alone.
    let ents = [lift];
    let p = Vec3::new(1.0, 2.0, 3.0);
    assert_eq!(
        adjust_position_for_mover_num(p, 0, &ents, 1000, 1100, p, &none).0,
        p
    );
    assert_eq!(
        adjust_position_for_mover_num(p, 7, &ents, 1000, 1100, p, &none).0,
        p
    );
    assert_eq!(
        adjust_position_for_mover_num(p, ENTITYNUM_MAX_NORMAL, &ents, 1000, 1100, p, &none).0,
        p
    );
}

/// Straight spline node `a` (0,0,0) -> `b` (0,256,0) and its end node.
fn straight_splines() -> Arc<SplinePaths> {
    let entities: [&[(&str, &str)]; 2] = [
        &[
            ("classname", "info_train_spline_main"),
            ("targetname", "a"),
            ("target", "b"),
            ("origin", "0 0 0"),
        ],
        &[
            ("classname", "info_train_spline_main"),
            ("targetname", "b"),
            ("origin", "0 256 0"),
        ],
    ];
    let splines = SplinePaths::from_map_entities(entities.iter().map(|e| e.iter().copied()));
    Arc::new(splines)
}

#[test]
fn spline_movers_follow_cs_splines_paths_for_render_and_rider_carry() {
    let splines = straight_splines();
    // `TR_SPLINE` along node 1 over 1s; the bogus linear trDelta must be ignored.
    let truck = EntityState {
        number: 60,
        e_type: ET_MOVER,
        effect2_time: 1,
        pos: make_tr(
            TrajectoryType::Spline,
            1000,
            1000,
            Vec3::ZERO,
            Vec3::new(999.0, 0.0, 0.0),
        ),
        apos: make_tr(TrajectoryType::Spline, 1000, 1000, Vec3::ZERO, Vec3::ZERO),
        ..EntityState::default()
    };
    let origin = entity_origin_at(&truck, 1500, &splines);
    assert!(
        (origin - Vec3::new(0.0, 128.0, 0.0)).length() < 1e-3,
        "{origin}"
    );
    let angles = entity_angles_at(&truck, 1500, &splines);
    assert!((angles.y - 90.0).abs() < 1e-3, "{angles}");
    // Without spline data the linear fallback is kept.
    let none = SplinePaths::default();
    let fallback = entity_origin_at(&truck, 1500, &none);
    assert!((fallback.x - 499.5).abs() < 1e-3);

    // Rider carry follows the spline (+Y), not the linear trDelta (+X).
    let rider = Vec3::new(0.0, 64.0, 40.0);
    let (carried, _) = adjust_position_for_mover(rider, &truck, 1250, 1500, rider, &splines);
    assert!(
        (carried - Vec3::new(0.0, 128.0, 40.0)).length() < 1e-3,
        "{carried}"
    );

    // The interpolator renders the truck on the path.
    let mut interp = SnapshotInterpolator::new();
    interp.set_splines(Arc::clone(&splines));
    for (message_num, server_time) in [(1, 1000), (2, 2000)] {
        interp.push_snapshot(Snapshot {
            server_time,
            message_num,
            valid: true,
            entities: vec![truck],
            ..Snapshot::default()
        });
    }
    interp.advance_time(1750);
    let ents = interp.interpolate_entities();
    let on_path = ents[0].origin;
    assert!((on_path - Vec3::new(0.0, 192.0, 0.0)).length() < 1e-3);
    assert!((ents[0].angles.y - 90.0).abs() < 1e-3);
}

#[test]
fn path_linked_train_cars_render_and_carry_riders_behind_their_head() {
    // `EF_PATH_LINK`: a `TR_LINEAR_PATH` engine on node 1 (+Y, 256 units over 1 s)
    // pulling one car that spans 64 units backwards (`attachtotrain engine -64`).
    let splines = straight_splines();
    let engine = EntityState {
        number: 70,
        e_type: ET_MOVER,
        effect2_time: 1,
        pos: make_tr(
            TrajectoryType::LinearPath,
            1000,
            1000,
            Vec3::ZERO,
            Vec3::ZERO,
        ),
        ..EntityState::default()
    };
    let car = EntityState {
        number: 71,
        e_type: ET_MOVER,
        e_flags: EF_PATH_LINK,
        torso_anim: 70,
        angles2: Vec3::new(-64.0, 0.0, 0.0),
        // Bogus own trajectory: a linked car must ignore it while the train moves.
        pos: make_tr(
            TrajectoryType::Linear,
            1000,
            0,
            Vec3::ZERO,
            Vec3::new(500.0, 0.0, 0.0),
        ),
        ..EntityState::default()
    };
    let ents = [engine, car];

    let (origin, angles) = entity_transform_at(&car, 1500, &ents, &splines);
    assert!(
        (origin - Vec3::new(0.0, 128.0, 0.0)).length() < 1e-3,
        "{origin}"
    );
    // A negative span faces `vectoangles(back - front)`: -Y, yaw 270.
    assert!((angles.y - 270.0).abs() < 1e-3, "{angles}");
    // Unlinked movers keep their trajectories.
    assert_eq!(
        entity_transform_at(&engine, 1500, &ents, &splines).0,
        entity_origin_at(&engine, 1500, &splines)
    );

    // A rider on the car is carried along the path, not along the car's own trDelta.
    let rider = Vec3::new(0.0, 64.0, 40.0);
    let (carried, delta_angles) =
        adjust_position_for_mover_num(rider, 71, &ents, 1250, 1500, rider, &splines);
    assert!(
        (carried - Vec3::new(0.0, 128.0, 40.0)).length() < 1e-3,
        "{carried}"
    );
    assert!(delta_angles.length() < 1e-3);

    let mut interp = SnapshotInterpolator::new();
    interp.set_splines(Arc::clone(&splines));
    for (message_num, server_time) in [(1, 1000), (2, 2000)] {
        interp.push_snapshot(Snapshot {
            server_time,
            message_num,
            valid: true,
            entities: ents.to_vec(),
            ..Snapshot::default()
        });
    }
    interp.advance_time(1750);
    let rendered = interp.interpolate_entities();
    let car_out = rendered.iter().find(|e| e.number == 71).unwrap();
    assert!(
        (car_out.origin - Vec3::new(0.0, 192.0, 0.0)).length() < 1e-3,
        "{}",
        car_out.origin
    );
    assert!(
        (car_out.angles.y - 270.0).abs() < 1e-3,
        "{}",
        car_out.angles
    );
}

#[test]
fn interpolated_entities_ride_movers_between_snapshot_and_cg_time() {
    let mut interp = SnapshotInterpolator::new();
    let lift = EntityState {
        number: 50,
        e_type: ET_MOVER,
        solid: SOLID_BMODEL,
        modelindex: 1,
        pos: make_tr(
            TrajectoryType::Linear,
            1000,
            0,
            Vec3::ZERO,
            Vec3::new(0.0, 0.0, 100.0),
        ),
        ..EntityState::default()
    };
    let rider = EntityState {
        number: 5,
        ground_entity_num: 50,
        pos: make_tr(
            TrajectoryType::Stationary,
            1000,
            0,
            Vec3::new(0.0, 0.0, 40.0),
            Vec3::ZERO,
        ),
        ..EntityState::default()
    };
    interp.push_snapshot(Snapshot {
        server_time: 1000,
        message_num: 1,
        valid: true,
        entities: vec![lift, rider],
        ..Snapshot::default()
    });
    interp.advance_time(1100);
    let ents = interp.interpolate_entities();
    let rider = ents.iter().find(|e| e.number == 5).expect("rider");
    assert!((rider.origin.z - 50.0).abs() < 1e-4, "{:?}", rider.origin);
}

fn ps_snapshot(server_time: i32, client_num: i32, x: f32, flags: u8) -> Snapshot {
    Snapshot {
        server_time,
        message_num: server_time / 50,
        snap_flags: flags,
        valid: true,
        player_state: PlayerState {
            client_num,
            origin: Vec3::new(x, 0.0, 0.0),
            ..PlayerState::default()
        },
        entities: vec![EntityState {
            number: 3,
            pos: make_tr(
                TrajectoryType::Interpolate,
                0,
                0,
                Vec3::new(x, 0.0, 0.0),
                Vec3::ZERO,
            ),
            ..EntityState::default()
        }],
        ..Snapshot::default()
    }
}

#[test]
fn interpolate_player_state_lerps_origin_angles_bob_and_lean() {
    let prev = PlayerState {
        origin: Vec3::new(0.0, 0.0, 10.0),
        velocity: Vec3::new(100.0, 0.0, 0.0),
        viewangles: Vec3::new(0.0, 350.0, 0.0),
        bob_cycle: 250,
        leanf: 0.0,
        weapon: 3,
        ..PlayerState::default()
    };
    let next = PlayerState {
        origin: Vec3::new(40.0, 0.0, 10.0),
        velocity: Vec3::new(200.0, 0.0, 0.0),
        viewangles: Vec3::new(10.0, 10.0, 0.0),
        bob_cycle: 6,
        leanf: 1.0,
        weapon: 8,
        ..PlayerState::default()
    };
    let out = interpolate_player_state(&prev, &next, 0.25, false);
    assert!((out.origin.x - 10.0).abs() < 1e-5);
    assert!((out.velocity.x - 125.0).abs() < 1e-4);
    assert!((out.viewangles.x - 2.5).abs() < 1e-5);
    // Shortest arc 350 -> 10 (+20 degrees), not -340.
    assert!(
        (out.viewangles.y - 355.0).abs() < 1e-4,
        "{}",
        out.viewangles.y
    );
    // bobCycle 250 -> 6 wraps through 256: 250 + 0.25 * 12 = 253.
    assert_eq!(out.bob_cycle, 253);
    assert!((out.leanf - 0.25).abs() < 1e-6);
    assert_eq!(out.weapon, 3, "non-lerped fields come from prev");

    let grabbed = interpolate_player_state(&prev, &next, 0.5, true);
    assert_eq!(grabbed.viewangles, prev.viewangles);
}

#[test]
fn follow_switch_hard_cuts_the_playerstate() {
    let mut interp = SnapshotInterpolator::new();
    interp.push_snapshot(ps_snapshot(1000, 4, 0.0, 0));
    interp.push_snapshot(ps_snapshot(1050, 4, 100.0, 0));
    interp.advance_time(1025);
    assert!(!interp.next_frame_teleport());
    let ps = interp.interpolated_player_state(false).expect("ps");
    assert!((ps.origin.x - 50.0).abs() < 1e-4, "same target lerps");

    // Follow target changes from client 4 to client 9 on the other side of the map.
    interp.push_snapshot(ps_snapshot(1100, 9, 5000.0, 0));
    interp.advance_time(1075);
    assert!(interp.next_frame_teleport());
    let ps = interp.interpolated_player_state(false).expect("ps");
    assert_eq!(
        ps.origin.x, 100.0,
        "no lerp across the map before the switch"
    );
    interp.advance_time(1100);
    let ps = interp.interpolated_player_state(false).expect("ps");
    assert_eq!((ps.client_num, ps.origin.x), (9, 5000.0));
}

#[test]
fn playerstate_teleport_bit_hard_cuts() {
    let mut interp = SnapshotInterpolator::new();
    interp.push_snapshot(ps_snapshot(1000, 1, 0.0, 0));
    let mut next = ps_snapshot(1050, 1, 800.0, 0);
    next.player_state.e_flags ^= EF_TELEPORT_BIT;
    interp.push_snapshot(next);
    interp.advance_time(1025);
    assert!(interp.next_frame_teleport());
    let ps = interp.interpolated_player_state(false).expect("ps");
    assert_eq!(ps.origin.x, 0.0);
}

#[test]
fn servercount_flip_resets_interpolation() {
    let mut interp = SnapshotInterpolator::new();
    interp.push_snapshot(ps_snapshot(1000, 1, 0.0, 0));
    interp.push_snapshot(ps_snapshot(1050, 1, 100.0, SNAPFLAG_SERVERCOUNT));
    interp.advance_time(1025);
    assert!(interp.next_frame_teleport());
    // Neither the playerstate nor the entities blend across the restart.
    let ps = interp.interpolated_player_state(false).expect("ps");
    assert_eq!(ps.origin.x, 0.0);
    let ents = interp.interpolate_entities();
    assert_eq!(ents[0].origin.x, 0.0);

    // Once past the flip, snapshots with the same server count interpolate again.
    interp.push_snapshot(ps_snapshot(1100, 1, 200.0, SNAPFLAG_SERVERCOUNT));
    interp.advance_time(1075);
    assert!(!interp.next_frame_teleport());
    assert!((interp.interpolate_entities()[0].origin.x - 150.0).abs() < 1e-4);

    // A restart whose clock went backwards restarts the buffer instead of being dropped.
    interp.push_snapshot(ps_snapshot(500, 1, -10.0, 0));
    assert_eq!(interp.snap().map(|s| s.server_time), Some(500));
    assert!(interp.next_snap().is_none());
}

#[test]
fn not_active_snapshots_are_dropped() {
    let mut interp = SnapshotInterpolator::new();
    interp.push_snapshot(ps_snapshot(1000, 1, 0.0, SNAPFLAG_NOT_ACTIVE));
    assert!(interp.snap().is_none());
    interp.push_snapshot(ps_snapshot(1050, 1, 0.0, 0));
    interp.push_snapshot(ps_snapshot(1100, 1, 0.0, SNAPFLAG_NOT_ACTIVE));
    assert_eq!(interp.snap().map(|s| s.server_time), Some(1050));
    assert!(interp.next_snap().is_none());
}

#[test]
fn linear_stop_clients_lerp_between_snapshots_and_new_entities_do_not() {
    let mut interp = SnapshotInterpolator::new();
    let client = |x: f32, t: i32| EntityState {
        number: 2,
        pos: make_tr(
            TrajectoryType::LinearStop,
            t,
            50,
            Vec3::new(x, 0.0, 0.0),
            Vec3::new(1000.0, 0.0, 0.0),
        ),
        ..EntityState::default()
    };
    let mut a = ps_snapshot(1000, 0, 0.0, 0);
    a.entities = vec![client(0.0, 1000)];
    let mut b = ps_snapshot(1050, 0, 0.0, 0);
    // Server corrected the client back to x=20 in the next snapshot.
    b.entities = vec![
        client(20.0, 1050),
        EntityState {
            number: 7,
            ..EntityState::default()
        },
    ];
    interp.push_snapshot(a);
    interp.push_snapshot(b);
    interp.advance_time(1025);
    let ents = interp.interpolate_entities();
    // Lerp between eval(a, 1000) = 0 and eval(b, 1050) = 20, not extrapolation (25).
    assert!(
        (ents[0].origin.x - 10.0).abs() < 1e-4,
        "{:?}",
        ents[0].origin
    );
    // Entity 7 only exists in the next snapshot: not interpolated until it is current.
    assert_eq!(ents.len(), 1);
}

#[test]
fn axis_to_angles_inverts_angles_to_axis() {
    for angles in [
        Vec3::new(20.0, -70.0, 35.0),
        Vec3::new(-45.0, 170.0, -10.0),
        Vec3::new(0.0, 90.0, 0.0),
    ] {
        let back = axis_to_angles(angles_to_axis(angles));
        assert!(
            (back - angles).abs().max_element() < 1e-3,
            "{angles:?} -> {back:?}"
        );
    }
}

#[test]
fn entities_ride_their_parent_tag() {
    // A tank at (100, 0, 0) facing +Y; its turret tag sits 10 forward, 20 up, turned 30.
    let parent_origin = Vec3::new(100.0, 0.0, 0.0);
    let parent_axis = angles_to_axis(Vec3::new(0.0, 90.0, 0.0));
    let tag = (
        Vec3::new(10.0, 0.0, 20.0),
        angles_to_axis(Vec3::new(0.0, 30.0, 0.0)),
    );
    let own = Vec3::new(0.0, 15.0, 0.0);
    let attach = |tag, own_angles, player| {
        attach_to_tag(parent_origin, parent_axis, tag, own, own_angles, player)
    };

    // `density == 0`: the child's angles turn about the tag axis.
    let (origin, angles) = attach(Some(tag), false, false);
    assert!(
        (origin - Vec3::new(100.0, 10.0, 20.0)).length() < 1e-3,
        "{origin:?}"
    );
    assert!((angles - Vec3::new(0.0, 135.0, 0.0)).abs().max_element() < 1e-3);

    // `density != 0` keeps its own world angles; players keep theirs too.
    assert_eq!(attach(Some(tag), true, false).1, own);
    assert_eq!(attach(Some(tag), false, true).1, own);

    // A missing tag (`trap_R_LerpTag` fails) leaves the child on the parent origin and axis.
    let (origin, angles) = attach(None, false, false);
    assert_eq!(origin, parent_origin);
    assert!((angles.y - 105.0).abs() < 1e-3, "{angles:?}");
}

#[test]
fn gravity_float_matches_bg_misc_scale_and_linear_time() {
    // `BG_EvaluateTrajectory` uses `0.5 * (gravity * 0.2) * delta_time` (linear in dt),
    // and `BG_EvaluateTrajectoryDelta` uses `(gravity * 0.2) * delta_time`.
    let tr = Trajectory {
        tr_type: TrajectoryType::GravityFloat,
        tr_type_raw: TrajectoryType::GravityFloat.as_i32(),
        tr_time: 1_000,
        tr_duration: 0,
        tr_base: Vec3::new(10.0, 20.0, 100.0),
        tr_delta: Vec3::new(5.0, -2.0, 40.0),
    };
    // At dt = 2.0 s with gravity = 800:
    // pos.z = 100 + 40*2 - 0.5*(800*0.2)*2 = 100 + 80 - 160 = 20.0
    // (quadratic would have subtracted 320 instead of 160).
    let pos = bg_evaluate_trajectory_with_gravity(&tr, 3_000, DEFAULT_GRAVITY);
    assert!(
        (pos - Vec3::new(20.0, 16.0, 20.0)).length() < 1e-4,
        "{pos:?}"
    );
    // vel.z = 40 - (800*0.2)*2 = 40 - 320 = -280.0
    let vel = bg_evaluate_trajectory_delta_with_gravity(&tr, 3_000, DEFAULT_GRAVITY);
    assert!(
        (vel - Vec3::new(5.0, -2.0, -280.0)).length() < 1e-4,
        "{vel:?}"
    );
}

#[test]
fn beam_endpoints_match_cg_beam_and_cg_beam_2() {
    let splines = SplinePaths::default();

    // `ET_BEAM_2` (`misc_beam`, e.g. `railgun` crane cable): start = `pos`, end = `apos`
    // (both evaluated as world positions, ignoring `origin2`).
    let beam2 = EntityState {
        number: 90,
        e_type: ET_BEAM_2,
        pos: Trajectory {
            tr_type: TrajectoryType::LinearStop,
            tr_type_raw: TrajectoryType::LinearStop.as_i32(),
            tr_time: 1_000,
            tr_duration: 2_000,
            tr_base: Vec3::new(100.0, 200.0, 50.0),
            tr_delta: Vec3::new(0.0, 0.0, 20.0),
        },
        apos: Trajectory {
            tr_type: TrajectoryType::Stationary,
            tr_type_raw: TrajectoryType::Stationary.as_i32(),
            tr_time: 0,
            tr_duration: 0,
            tr_base: Vec3::new(100.0, 200.0, 350.0),
            tr_delta: Vec3::ZERO,
        },
        origin2: Vec3::ZERO,
        ..EntityState::default()
    };
    let (start, end) = beam_endpoints_at(&beam2, 2_000, &splines);
    assert!((start - Vec3::new(100.0, 200.0, 70.0)).length() < 1e-4);
    assert!((end - Vec3::new(100.0, 200.0, 350.0)).length() < 1e-4);

    // `ET_BEAM` (`CG_Beam`): `pos.trBase` -> `origin2`.
    let beam = EntityState {
        number: 91,
        e_type: ET_BEAM,
        pos: Trajectory {
            tr_type: TrajectoryType::Stationary,
            tr_type_raw: TrajectoryType::Stationary.as_i32(),
            tr_base: Vec3::new(10.0, 20.0, 30.0),
            ..Trajectory::default()
        },
        origin2: Vec3::new(40.0, 50.0, 60.0),
        ..EntityState::default()
    };
    assert_eq!(
        beam_endpoints_at(&beam, 2_000, &splines),
        (Vec3::new(10.0, 20.0, 30.0), Vec3::new(40.0, 50.0, 60.0))
    );
}

#[test]
fn sub_ms_mover_trajectories_and_wrapped_carry_stay_smooth() {
    let splines = straight_splines();
    let tank = EntityState {
        number: 60,
        e_type: ET_MOVER,
        effect2_time: 1,
        pos: make_tr(
            TrajectoryType::LinearPath,
            1_000,
            1_000,
            Vec3::ZERO,
            Vec3::ZERO,
        ),
        apos: make_tr(
            TrajectoryType::Interpolate,
            1_000,
            0,
            Vec3::new(0.0, 350.0, 0.0),
            Vec3::ZERO,
        ),
        ..EntityState::default()
    };
    let mut tank_next = tank;
    tank_next.apos.tr_base = Vec3::new(0.0, 10.0, 0.0);

    let mut interp = SnapshotInterpolator::new();
    interp.set_splines(Arc::clone(&splines));
    interp.push_snapshot(Snapshot {
        server_time: 1_000,
        message_num: 1,
        valid: true,
        entities: vec![tank],
        ..Snapshot::default()
    });
    interp.push_snapshot(Snapshot {
        server_time: 1_100,
        message_num: 2,
        valid: true,
        entities: vec![tank_next],
        ..Snapshot::default()
    });

    // At 1050.5 ms: 256 u/s along +Y => y = 0.0505 * 256 = 12.928, yaw halfway across 350->10.
    interp.advance_time_sub_ms(1_050, 0.5);
    let ents = interp.interpolate_entities();
    assert!(
        (ents[0].origin.y - 12.928).abs() < 1e-3,
        "{:?}",
        ents[0].origin
    );
    assert!(
        shortest_angle_delta(ents[0].angles.y, 0.1).abs() < 1e-2,
        "{:?}",
        ents[0].angles
    );

    // Crossing the 359 -> 1 yaw seam yields a +2 deg delta (never -358 deg).
    let (carried, delta) = carry_point_with_mover(
        Vec3::new(10.0, 0.0, 0.0),
        (Vec3::ZERO, Vec3::new(0.0, 359.0, 0.0)),
        (Vec3::new(5.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0)),
    );
    assert!((delta.y - 2.0).abs() < 1e-4, "{delta:?}");
    assert!(carried.x > 14.9 && carried.y > 0.3, "{carried:?}");
}

#[test]
fn extreme_trajectory_timestamps_do_not_overflow() {
    let base = Vec3::new(10.0, 20.0, 30.0);
    let delta = Vec3::new(1.0, 2.0, 3.0);
    let cases = [
        (i32::MIN, i32::MAX, 1_000),
        (i32::MAX, i32::MIN, i32::MAX),
        (-2_000_000_000, 1_500_000_000, i32::MAX),
    ];
    let types = [
        TrajectoryType::Stationary,
        TrajectoryType::Interpolate,
        TrajectoryType::GravityPaused,
        TrajectoryType::Linear,
        TrajectoryType::LinearStop,
        TrajectoryType::LinearStopBack,
        TrajectoryType::Sine,
        TrajectoryType::Gravity,
        TrajectoryType::GravityLow,
        TrajectoryType::GravityFloat,
        TrajectoryType::Accelerate,
        TrajectoryType::Decelerate,
        TrajectoryType::Spline,
        TrajectoryType::LinearPath,
    ];
    for (tr_time, at_time, tr_duration) in cases {
        for tr_type in types {
            let tr = make_tr(tr_type, tr_time, tr_duration, base, delta);
            let pos =
                bg_evaluate_trajectory_with_gravity_sub_ms(&tr, at_time, 0.5, DEFAULT_GRAVITY);
            let vel = bg_evaluate_trajectory_delta_with_gravity(&tr, at_time, DEFAULT_GRAVITY);
            assert!(pos.is_finite(), "{tr_type:?} pos={pos:?}");
            assert!(vel.is_finite(), "{tr_type:?} vel={vel:?}");
            if matches!(
                tr_type,
                TrajectoryType::Stationary
                    | TrajectoryType::Interpolate
                    | TrajectoryType::GravityPaused
            ) {
                assert_eq!(pos, base);
                assert_eq!(vel, Vec3::ZERO);
            }
        }
    }
}

#[test]
fn vehicles_predict_as_oriented_hulls_not_packed_squares() {
    let spec = etgold_physics::vehicle_spec(etgold_physics::VehicleType::TransportTruck);
    let state = EntityState {
        number: 520,
        e_type: ET_VEHICLE,
        modelindex: i32::from(etgold_physics::VehicleType::TransportTruck.to_wire_u8()),
        // The packed square only flags the hull as solid.
        solid: encode_packed_solid_bounds(spec.hull_mins, spec.hull_maxs),
        ..Default::default()
    };
    let vehicle = InterpolatedEntity {
        number: 520,
        e_type: ET_VEHICLE,
        e_flags: 0,
        origin: Vec3::new(64.0, 32.0, 8.0),
        angles: Vec3::new(2.0, 90.0, -1.0),
        velocity: Vec3::ZERO,
        inline_model_index: None,
        model_index: state.modelindex,
        weapon: 0,
        client_num: 0,
        team_num: 0,
        teleported: false,
        state,
    };
    let interp = SnapshotInterpolator::new();
    let colliders = interp.build_dynamic_colliders(std::slice::from_ref(&vehicle), 0);
    assert_eq!(
        colliders,
        vec![DynamicEntityCollider::OrientedBox {
            entity_num: 520,
            origin: vehicle.origin,
            angles_deg: vehicle.angles,
            mins: spec.hull_mins,
            maxs: spec.hull_maxs,
            contents: CONTENTS_SOLID,
        }]
    );

    // Unknown archetypes and corrupt poses fall back to the packed box instead of panicking.
    let mut bogus = vehicle.clone();
    bogus.state.modelindex = 99;
    assert!(vehicle_hull_collider(&bogus).is_none());
    let mut nan = vehicle;
    nan.angles = Vec3::splat(f32::NAN);
    assert!(vehicle_hull_collider(&nan).is_none());
    assert!(matches!(
        SnapshotInterpolator::new().build_dynamic_colliders(&[nan], 0)[..],
        [DynamicEntityCollider::TempBox {
            entity_num: 520,
            ..
        }]
    ));
}

/// Remote `ET_PLAYER` at `x` running along +X at `vx` (`TR_INTERPOLATE`, `trDelta` = velocity).
fn remote_player(number: i32, x: f32, vx: f32) -> EntityState {
    EntityState {
        number,
        e_type: ET_PLAYER,
        pos: make_tr(
            TrajectoryType::Interpolate,
            0,
            0,
            Vec3::new(x, 0.0, 0.0),
            Vec3::new(vx, 0.0, 0.0),
        ),
        ..EntityState::default()
    }
}

/// A player body in a Native-only client slot (`64..128`): marks the stream as Native.
fn native_marker() -> EntityState {
    EntityState {
        number: 70,
        e_type: ET_PLAYER,
        ..EntityState::default()
    }
}

/// 20 Hz snapshots of a player running at 320 u/s that the server refreshes only every third
/// snapshot (carried forward unchanged in between).
fn throttled_runner_snapshots(native: bool) -> Vec<Snapshot> {
    let mut fresh = remote_player(3, 0.0, 320.0);
    (0..12)
        .map(|i| {
            let t = 1000 + i * 50;
            if i % 3 == 0 {
                fresh = remote_player(3, 0.32 * (t - 1000) as f32, 320.0);
            }
            let mut snap = ps_snapshot(t, 0, 0.0, 0);
            snap.entities = if native {
                vec![fresh, native_marker()]
            } else {
                vec![fresh]
            };
            snap
        })
        .collect()
}

fn entity_x(interp: &SnapshotInterpolator, number: i32) -> f32 {
    interp
        .interpolate_entities()
        .iter()
        .find(|e| e.number == number)
        .expect("entity")
        .origin
        .x
}

#[test]
fn stock_streams_keep_snapshot_pair_lerp_for_carried_players() {
    let mut interp = SnapshotInterpolator::new();
    for snap in throttled_runner_snapshots(false) {
        interp.push_snapshot(snap);
    }
    // Between two snapshots holding the same state the classic lerp holds still.
    interp.advance_time(1075);
    assert!(entity_x(&interp, 3).abs() < 1e-6);
}

#[test]
fn native_throttled_players_move_smoothly_between_their_updates() {
    let mut interp = SnapshotInterpolator::new();
    for snap in throttled_runner_snapshots(true) {
        interp.push_snapshot(snap);
    }
    let mut prev = None;
    for t in (1200..=1500).step_by(10) {
        interp.advance_time(t);
        let x = entity_x(&interp, 3);
        if let Some(prev) = prev {
            let step = x - prev;
            assert!(
                (2.0..4.5).contains(&step),
                "t={t}: step {step} ({prev} -> {x})"
            );
        }
        prev = Some(x);
    }
}

#[test]
fn native_tracks_ease_into_a_stop_without_snapping() {
    let mut interp = SnapshotInterpolator::new();
    // Refreshed every 150 ms; runs at 320 u/s until server time 1600, then stands still.
    let state_at = |t: i32| {
        let x = 0.32 * (t.min(1600) - 1000) as f32;
        remote_player(3, x, if t < 1600 { 320.0 } else { 0.0 })
    };
    let mut fresh = state_at(1000);
    let mut next_snap_time = 1000;
    let mut last_x = None;
    let mut max_step = 0.0f32;
    for frame in 0..150 {
        let t = 1000 + frame * 10;
        // Each snapshot arrives 40 ms before the client renders its time.
        while next_snap_time <= t + 40 {
            if (next_snap_time - 1000) % 150 == 0 {
                fresh = state_at(next_snap_time);
            }
            let mut snap = ps_snapshot(next_snap_time, 0, 0.0, 0);
            snap.entities = vec![fresh, native_marker()];
            interp.push_snapshot(snap);
            next_snap_time += 50;
        }
        interp.advance_time(t);
        let x = entity_x(&interp, 3);
        if let Some(prev) = last_x {
            let step: f32 = x - prev;
            max_step = max_step.max(step.abs());
            assert!(step > -0.5, "t={t}: moved backwards {prev} -> {x}");
        }
        last_x = Some(x);
    }
    assert!(max_step < 8.0, "largest per-frame jump {max_step}");
    let settled = last_x.expect("frames ran");
    assert!((settled - 192.0).abs() < 0.5, "settled at {settled}");
}

#[test]
fn native_tracks_late_snapshot_does_not_snap_when_next_snapshot_arrives() {
    let mut interp = SnapshotInterpolator::new();
    let vehicle_snap = |t: i32, origin: Vec3, velocity: Vec3, yaw: f32| {
        let mut snap = ps_snapshot(t, 0, 0.0, 0);
        snap.entities = vec![EntityState {
            number: 80,
            e_type: ET_VEHICLE,
            modelindex: 1,
            pos: make_tr(TrajectoryType::Interpolate, t, 0, origin, velocity),
            apos: make_tr(
                TrajectoryType::Interpolate,
                t,
                0,
                Vec3::new(0.0, yaw, 0.0),
                Vec3::ZERO,
            ),
            ..EntityState::default()
        }];
        snap
    };

    interp.push_snapshot(vehicle_snap(
        1000,
        Vec3::ZERO,
        Vec3::new(400.0, 0.0, 0.0),
        0.0,
    ));
    interp.push_snapshot(vehicle_snap(
        1050,
        Vec3::new(20.0, 0.0, 0.0),
        Vec3::new(400.0, 0.0, 0.0),
        0.0,
    ));

    // Extrapolate 5 ms past 1050, then deliver a turning snapshot 1100 late.
    interp.advance_time(1055);
    interp.push_snapshot(vehicle_snap(
        1100,
        Vec3::new(35.0, 15.0, 0.0),
        Vec3::new(200.0, 400.0, 0.0),
        45.0,
    ));

    // Near the end of the 1050..1100 window (still inside the 150 ms correction blend),
    // receiving 1150 on time must not snap the pose back onto the unblended curve.
    interp.advance_time(1099);
    let before = interp
        .interpolate_entities()
        .into_iter()
        .find(|e| e.number == 80)
        .expect("vehicle before 1150");
    assert!(
        before.state.pos.tr_delta.x < 220.0 && before.state.pos.tr_delta.y > 380.0,
        "vehicle tr_delta should interpolate toward 1100 velocity: {:?}",
        before.state.pos.tr_delta
    );

    interp.push_snapshot(vehicle_snap(
        1150,
        Vec3::new(45.0, 35.0, 0.0),
        Vec3::new(200.0, 400.0, 0.0),
        45.0,
    ));
    let after = interp
        .interpolate_entities()
        .into_iter()
        .find(|e| e.number == 80)
        .expect("vehicle after 1150");
    assert!(
        (after.origin - before.origin).length() < 1e-4,
        "origin snapped when next snapshot arrived: {:?} -> {:?}",
        before.origin,
        after.origin
    );
    assert!(
        shortest_angle_delta(before.angles.y, after.angles.y).abs() < 1e-4,
        "yaw snapped when next snapshot arrived: {} -> {}",
        before.angles.y,
        after.angles.y
    );
}
