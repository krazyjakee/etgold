//! Riding lifts, spline trains and rotating platforms with zero prediction error.

use super::*;

/// Snapshot entity for a lift (`ET_MOVER`, inline model `*1`) rising at 40 units/s from `T0`.
fn lift_entity(model: usize) -> EntityState {
    EntityState {
        number: 100,
        e_type: ET_MOVER,
        solid: SOLID_BMODEL,
        modelindex: model as i32,
        pos: Trajectory {
            tr_type: TrajectoryType::Linear,
            tr_type_raw: TrajectoryType::Linear.as_i32(),
            tr_time: T0,
            tr_duration: 0,
            tr_base: Vec3::ZERO,
            tr_delta: Vec3::new(0.0, 0.0, 40.0),
        },
        ..EntityState::default()
    }
}

fn lift_collider(lift: &EntityState, model: usize, time: i32) -> DynamicEntityCollider {
    DynamicEntityCollider::InlineModel {
        entity_num: lift.number,
        model_idx: model,
        origin: bg_evaluate_trajectory(&lift.pos, time),
        angles_deg: Vec3::ZERO,
    }
}

#[test]
fn riding_a_moving_lift_has_zero_prediction_error() {
    let mut b = TestMapBuilder::new();
    let solid = b.add_shader("textures/common/stone", 0, CONTENTS_SOLID);
    b.add_box(
        Vec3::new(-1024.0, -1024.0, -64.0),
        Vec3::new(1024.0, 1024.0, -32.0),
        solid,
    );
    let model = b.add_inline_box(
        Vec3::new(-64.0, -64.0, 0.0),
        Vec3::new(64.0, 64.0, 16.0),
        solid,
    );
    let cm = b.build();
    let lift = lift_entity(model);
    let entities = vec![lift];
    let config = fixed_config();
    let latency_ticks = 12; // 96ms

    // Server: the mover pushes its rider (`G_MoverPush`), then the command runs against the
    // lift at its new position.
    let mut initial = make_initial_player_state(Vec3::new(0.0, 0.0, 16.0 + 24.125));
    initial.ground_entity_num = lift.number;
    let mut server_pm = player_state_to_pmove(&initial);
    let mut server_ps = initial.clone();
    let mut pipe: VecDeque<PlayerState> = VecDeque::new();
    let mut acked = initial.clone();

    let mut predictor = PredictionState::new(config);
    let mut naive = PredictionState::new(config);
    let mut naive_max_error = 0.0_f32;
    let frame = |physics_time, cg_time| PredictionFrame {
        physics_time,
        cg_time,
        entities: &entities,
    };
    predictor.predict(&acked, &frame(T0, T0), &cm, &[]);
    naive.predict_player_state(&acked, T0, &cm, &[lift_collider(&lift, model, T0)]);

    for tick in 1..=200 {
        let cmd = cmd_at(tick, PmoveInput::default(), 0);
        let now = cmd.server_time;

        let push =
            bg_evaluate_trajectory(&lift.pos, now) - bg_evaluate_trajectory(&lift.pos, now - 8);
        if server_pm.ground_entity_num == lift.number {
            server_pm.origin += push;
        }
        let colliders = [lift_collider(&lift, model, now)];
        let world = CompositeWorld {
            clipmap: &cm,
            entities: &colliders,
        };
        pmove(
            &mut server_pm,
            &usercmd_to_pmove_input(&cmd),
            &world,
            &config,
        );
        apply_pmove_to_player_state(&server_pm, &mut server_ps);
        pipe.push_back(server_ps.clone());
        if pipe.len() > latency_ticks
            && let Some(arrived) = pipe.pop_front()
        {
            acked = arrived;
        }

        predictor.record_usercmd(cmd);
        let predicted = predictor
            .predict(&acked, &frame(acked.command_time, now), &cm, &[])
            .clone();
        let err = (predicted.origin - server_ps.origin).length();
        assert!(
            err < MAX_DIFF_ERROR_UNITS,
            "tick {tick}: predicted {:?} vs server {:?}",
            predicted.origin,
            server_ps.origin
        );
        assert!(
            predictor.last_prediction_error < MAX_DIFF_ERROR_UNITS,
            "tick {tick}: prediction error {}",
            predictor.last_prediction_error
        );
        assert_eq!(predicted.ground_entity_num, lift.number);

        // Without mover adjustment the prediction lags the lift by the latency.
        naive.record_usercmd(cmd);
        let colliders = [lift_collider(&lift, model, acked.command_time)];
        let naive_ps = naive.predict_player_state(&acked, now, &cm, &colliders);
        naive_max_error = naive_max_error.max((naive_ps.origin - server_ps.origin).length());
    }
    assert!(
        server_ps.origin.z > 40.0 + 24.125,
        "the lift carried the player up"
    );
    assert!(
        naive_max_error > 1.0,
        "control: unadjusted prediction lags ({naive_max_error})"
    );
}

/// Stand still on `mover` (inline model `model`) for 200 ticks under 96 ms latency. The server
/// pushes the rider like `G_MoverPush` (the mover's translation, and its yaw onto
/// `delta_angles`); the client predicts with movers at the snapshot time and carries the result
/// to `cg.time` (`CG_AdjustPositionForMover`). Returns the last server playerstate.
fn ride_mover(
    label: &str,
    cm: &ClipMap,
    mover: &EntityState,
    model: usize,
    splines: &Arc<SplinePaths>,
    start: Vec3,
) -> PlayerState {
    let config = fixed_config();
    let latency_ticks = 12;
    let pose = |t: i32| {
        (
            entity_origin_at(mover, t, splines),
            entity_angles_at(mover, t, splines),
        )
    };
    let mut initial = make_initial_player_state(start);
    initial.ground_entity_num = mover.number;
    let mut server_pm = player_state_to_pmove(&initial);
    let mut server_ps = initial.clone();
    let mut acked = initial;
    let mut pipe: VecDeque<PlayerState> = VecDeque::new();
    let entities = vec![*mover];
    let frame = |physics_time, cg_time| PredictionFrame {
        physics_time,
        cg_time,
        entities: &entities,
    };
    let mut predictor = PredictionState::new(config);
    predictor.splines = Arc::clone(splines);
    predictor.predict(&acked, &frame(T0, T0), cm, &[]);

    for tick in 1..=200 {
        let cmd = cmd_at(tick, PmoveInput::default(), 0);
        let now = cmd.server_time;
        let (old_origin, old_angles) = pose(now - 8);
        let (origin, angles) = pose(now);
        if server_pm.ground_entity_num == mover.number {
            server_pm.origin += origin - old_origin;
            server_pm.delta_angles.y += angles.y - old_angles.y;
        }
        let colliders = [DynamicEntityCollider::InlineModel {
            entity_num: mover.number,
            model_idx: model,
            origin,
            angles_deg: angles,
        }];
        let world = CompositeWorld {
            clipmap: cm,
            entities: &colliders,
        };
        pmove(
            &mut server_pm,
            &usercmd_to_pmove_input(&cmd),
            &world,
            &config,
        );
        apply_pmove_to_player_state(&server_pm, &mut server_ps);
        pipe.push_back(server_ps.clone());
        if pipe.len() > latency_ticks
            && let Some(arrived) = pipe.pop_front()
        {
            acked = arrived;
        }

        predictor.record_usercmd(cmd);
        let predicted = predictor
            .predict(&acked, &frame(acked.command_time, now), cm, &[])
            .clone();
        let err = (predicted.origin - server_ps.origin).length();
        assert!(
            err < MAX_DIFF_ERROR_UNITS,
            "[{label}] tick {tick}: predicted {:?} vs server {:?}",
            predicted.origin,
            server_ps.origin
        );
        let yaw_err = shortest_angle_delta(server_ps.viewangles.y, predicted.viewangles.y).abs();
        assert!(
            yaw_err < 0.05,
            "[{label}] tick {tick}: view yaw {} vs server {}",
            predicted.viewangles.y,
            server_ps.viewangles.y
        );
        assert!(
            predictor.last_prediction_error < MAX_DIFF_ERROR_UNITS,
            "[{label}] tick {tick}: prediction error {}",
            predictor.last_prediction_error
        );
        assert_eq!(
            predicted.ground_entity_num, mover.number,
            "[{label}] tick {tick}"
        );
    }
    server_ps
}

/// A 128x128 platform brush model plus a floor far below it.
fn platform_map() -> (ClipMap, usize) {
    let mut b = TestMapBuilder::new();
    let solid = b.add_shader("textures/common/stone", 0, CONTENTS_SOLID);
    b.add_box(
        Vec3::new(-2048.0, -2048.0, -96.0),
        Vec3::new(2048.0, 2048.0, -64.0),
        solid,
    );
    let model = b.add_inline_box(
        Vec3::new(-64.0, -64.0, 0.0),
        Vec3::new(64.0, 64.0, 16.0),
        solid,
    );
    (b.build(), model)
}

#[test]
fn riding_a_spline_train_has_zero_prediction_error() {
    let (cm, model) = platform_map();
    let lump: [&[(&str, &str)]; 2] = [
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
    let paths = SplinePaths::from_map_entities(lump.iter().map(|e| e.iter().copied()));
    let splines = Arc::new(paths);
    // `TR_SPLINE` along `a -> b` over 2 s (`effect2Time` selects the path).
    let train = EntityState {
        number: 100,
        e_type: ET_MOVER,
        solid: SOLID_BMODEL,
        modelindex: model as i32,
        effect2_time: 1,
        pos: Trajectory {
            tr_type: TrajectoryType::Spline,
            tr_type_raw: TrajectoryType::Spline.as_i32(),
            tr_time: T0,
            tr_duration: 2000,
            tr_base: Vec3::ZERO,
            tr_delta: Vec3::new(999.0, 0.0, 0.0),
        },
        ..EntityState::default()
    };
    let moved = entity_origin_at(&train, T0 + 1600, &splines);
    assert!(
        moved.y > 100.0,
        "the spline path moves the train: {moved:?}"
    );
    let last = ride_mover(
        "spline",
        &cm,
        &train,
        model,
        &splines,
        Vec3::new(0.0, 0.0, 16.0 + 24.125),
    );
    assert!(
        last.origin.y > 100.0,
        "the train carried the rider: {:?}",
        last.origin
    );
}

#[test]
fn riding_a_rotating_platform_turns_the_view_like_the_server() {
    let (cm, model) = platform_map();
    // `func_rotating`-style platform: 45 degrees a second around its origin.
    let platform = EntityState {
        number: 101,
        e_type: ET_MOVER,
        solid: SOLID_BMODEL,
        modelindex: model as i32,
        apos: Trajectory {
            tr_type: TrajectoryType::Linear,
            tr_type_raw: TrajectoryType::Linear.as_i32(),
            tr_time: T0,
            tr_duration: 0,
            tr_base: Vec3::ZERO,
            tr_delta: Vec3::new(0.0, 45.0, 0.0),
        },
        ..EntityState::default()
    };
    let splines = Arc::new(SplinePaths::default());
    // On the rotation axis the rider only turns (`delta_angles[YAW]`).
    let last = ride_mover(
        "rotating",
        &cm,
        &platform,
        model,
        &splines,
        Vec3::new(0.0, 0.0, 16.0 + 24.125),
    );
    // 1.6 s at 45 degrees a second, but each 8 ms push adds the truncated
    // `ANGLE2SHORT(amove[YAW])` (65 shorts, not 65.536) to `delta_angles[YAW]` (`g_mover.c`
    // `G_TryPushingEntity`): 200 * 65 shorts = 71.41 degrees.
    let expected = 200.0 * (45.0_f32 * 0.008 * 65536.0 / 360.0).trunc() * 360.0 / 65536.0;
    assert!(
        (last.viewangles.y - expected).abs() < 0.05,
        "1.6 s at 45 degrees a second: {} (expected {expected})",
        last.viewangles.y
    );
}
