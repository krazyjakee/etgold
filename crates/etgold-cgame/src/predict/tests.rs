use etgold_net::{Trajectory, TrajectoryType};
use etgold_physics::{ENTITYNUM_NONE, MAX_SPRINT_TIME};

use super::convert::DEFAULT_CROUCH_MAX_Z;
use super::prediction_ok::prediction_ok;
use super::*;
use crate::interp::normalize_angle_360;

fn standing_player_state(origin: Vec3, command_time: i32) -> PlayerState {
    let mut ps = PlayerState {
        origin,
        command_time,
        mins: STAND_MINS,
        maxs: STAND_MAXS,
        viewheight: STAND_VIEWHEIGHT,
        speed: 320,
        gravity: 800,
        ground_entity_num: ENTITYNUM_NONE,
        ..PlayerState::default()
    };
    ps.stats[STAT_SPRINTTIME] = MAX_SPRINT_TIME as i16;
    // A living player: the engine locks view angles and movement at `health <= 0`.
    ps.stats[STAT_HEALTH] = 100;
    ps
}

#[test]
fn prediction_replays_64_slot_ring_and_matches_exact_server_state() {
    let cm = ClipMap::empty();
    let cfg = PmoveConfig {
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    };

    let initial_ps = standing_player_state(Vec3::new(0.0, 0.0, 1000.0), 0);
    let mut server_pm = player_state_to_pmove(&initial_ps);
    let mut predictor = PredictionState::new(cfg);

    // Push 70 commands (wrapping the 64-slot ring buffer!) while stepping an identical server.
    let mut all_cmds = Vec::with_capacity(70);
    for tick in 1..=70 {
        let input = PmoveInput {
            server_time: tick * 8,
            forward_move: 127,
            right_move: 64,
            angles: Vec3::new(0.0, 15.0, 0.0),
            ..PmoveInput::default()
        };
        let cmd = pmove_input_to_usercmd(&input, 3);
        all_cmds.push(cmd);
        predictor.record_usercmd(cmd);
        // Server uses the exact same quantized wire cmd!
        let server_input = usercmd_to_pmove_input(&cmd);
        pmove(&mut server_pm, &server_input, &cm, &cfg);

        // Feed initial snapshot at tick 1.
        if tick == 1 {
            predictor.predict_player_state(&initial_ps, tick * 8, &cm, &[]);
        }
    }

    // Now deliver an authoritative snapshot at tick 40 (30 unacked commands remain in buffer).
    let mut mid_pm = player_state_to_pmove(&initial_ps);
    for cmd in &all_cmds[..40] {
        let input = usercmd_to_pmove_input(cmd);
        pmove(&mut mid_pm, &input, &cm, &cfg);
    }
    let mut mid_ps = initial_ps.clone();
    apply_pmove_to_player_state(&mid_pm, &mut mid_ps);

    let predicted_origin = predictor
        .predict_player_state(&mid_ps, 70 * 8, &cm, &[])
        .origin;
    assert_eq!(predictor.last_replayed_count(), 30);
    assert!(
        (predicted_origin - server_pm.origin).length() < 1e-4,
        "predicted={:?} server={:?}",
        predicted_origin,
        server_pm.origin
    );
}

#[test]
fn error_decay_smooths_over_100ms_and_snaps_on_teleport_or_large_error() {
    let cm = ClipMap::empty();
    let mut predictor = PredictionState::new(PmoveConfig::default());

    let base_ps = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
    predictor.predict_player_state(&base_ps, 1000, &cm, &[]);

    // Push command at 1050ms and predict locally.
    let mut cmd = UserCmd {
        server_time: 1050,
        forward_move: 127,
        ..UserCmd::default()
    };
    cmd.set_view_angles(0.0, 0.0, 0.0);
    predictor.record_usercmd(cmd);
    let local_origin = predictor
        .predict_player_state(&base_ps, 1050, &cm, &[])
        .origin;

    // Server acknowledges 1050ms but nudged player by +20 units on X.
    let mut nudged_ps = predictor.predicted_player_state().clone();
    nudged_ps.origin.x += 20.0;
    predictor.predict_player_state(&nudged_ps, 1050, &cm, &[]);

    assert!((predictor.last_prediction_error - 20.0).abs() < 1e-3);
    // At t=1050 (0ms elapsed), smoothed origin equals previous local_origin.
    assert!((predictor.smoothed_origin(1050).x - local_origin.x).abs() < 1e-3);
    // At t=1100 (50ms elapsed = half of 100ms decay), error is halved (-10 units).
    assert!((predictor.decayed_error_offset(1100).x - (-10.0)).abs() < 1e-3);
    // At t=1150 (100ms elapsed), error is completely decayed to 0.
    assert_eq!(predictor.decayed_error_offset(1150), Vec3::ZERO);

    // Large error (> 128 units) snaps immediately without smoothing.
    let mut cmd = UserCmd {
        server_time: 1200,
        ..UserCmd::default()
    };
    cmd.set_view_angles(0.0, 0.0, 0.0);
    predictor.record_usercmd(cmd);
    predictor.predict_player_state(&nudged_ps, 1200, &cm, &[]);
    let mut warped_ps = predictor.predicted_player_state().clone();
    warped_ps.origin.x += 250.0;
    predictor.predict_player_state(&warped_ps, 1200, &cm, &[]);
    assert!(predictor.last_prediction_error > 128.0);
    assert_eq!(predictor.decayed_error_offset(1200), Vec3::ZERO);

    // EF_TELEPORT_BIT flip also snaps immediately even for small displacement.
    let mut tp_ps = warped_ps.clone();
    tp_ps.command_time = 1250;
    tp_ps.origin.x += 12.0;
    tp_ps.e_flags ^= EF_TELEPORT_BIT;
    predictor.predict_player_state(&tp_ps, 1250, &cm, &[]);
    assert_eq!(predictor.last_prediction_error, 0.0);
    assert_eq!(predictor.decayed_error_offset(1250), Vec3::ZERO);
}

#[test]
fn prediction_ok_reports_reference_codes() {
    let a = standing_player_state(Vec3::ZERO, 100);
    assert_eq!(prediction_ok(&a, &a.clone()), 0);

    let mut b = a.clone();
    b.origin.x += 0.2;
    assert_eq!(prediction_ok(&a, &b), 2);

    let mut c = a.clone();
    c.weapon_time = 50;
    assert_eq!(prediction_ok(&a, &c), 5);

    let mut d = a.clone();
    d.event_sequence += 1;
    assert_eq!(prediction_ok(&a, &d), 11);

    let mut e = a.clone();
    e.stats[STAT_ANTIWARP_DELAY] = 5;
    assert_eq!(prediction_ok(&a, &e), 0, "STAT_ANTIWARP_DELAY is ignored");

    let mut f = a.clone();
    f.ammoclip[1] = 3; // WP_KNIFE is melee and not predicted.
    assert_eq!(prediction_ok(&a, &f), 0);
    f.ammoclip[3] = 3; // WP_MP40.
    assert_eq!(prediction_ok(&a, &f), 22);
}

#[test]
fn nopredict_shows_snapshot_with_latest_command_angles() {
    let cm = ClipMap::empty();
    let mut predictor = PredictionState::new(PmoveConfig::default());
    predictor.config.no_predict = true;
    let base = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
    let mut cmd = UserCmd {
        server_time: 1050,
        forward_move: 127,
        ..UserCmd::default()
    };
    cmd.set_view_angles(0.0, 90.0, 0.0);
    predictor.record_usercmd(cmd);
    let ps = predictor
        .predict_player_state(&base, 1050, &cm, &[])
        .clone();
    assert_eq!(ps.origin, base.origin, "no movement is predicted");
    assert!((ps.viewangles.y - 90.0).abs() < 0.01);
    assert_eq!(predictor.last_replayed_count(), 0);
}

#[test]
fn demo_playback_copies_snapshot_moves_without_command_angles() {
    let cm = ClipMap::empty();
    let mut predictor = PredictionState::new(PmoveConfig::default());
    predictor.config.demo_playback = true;
    let base = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
    let mut cmd = UserCmd {
        server_time: 1050,
        forward_move: 127,
        ..UserCmd::default()
    };
    cmd.set_view_angles(0.0, 90.0, 0.0);
    predictor.record_usercmd(cmd);
    let ps = predictor
        .predict_player_state(&base, 1050, &cm, &[])
        .clone();
    assert_eq!(ps.origin, base.origin, "no movement is predicted");
    assert_eq!(
        ps.viewangles, base.viewangles,
        "demo keeps the recorded view"
    );
    assert_eq!(predictor.last_replayed_count(), 0);
}

#[test]
fn showmiss_reports_prediction_misses() {
    let cm = ClipMap::empty();
    let mut predictor = PredictionState::new(PmoveConfig::default());
    predictor.config.show_miss = SHOWMISS_ERRORS | SHOWMISS_COUNTS;
    let base = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
    predictor.predict_player_state(&base, 1000, &cm, &[]);
    let mut cmd = UserCmd {
        server_time: 1050,
        ..UserCmd::default()
    };
    cmd.set_view_angles(0.0, 0.0, 0.0);
    predictor.record_usercmd(cmd);
    predictor.predict_player_state(&base, 1050, &cm, &[]);
    let mut nudged = predictor.predicted_player_state().clone();
    nudged.origin.y += 5.0;
    predictor.predict_player_state(&nudged, 1050, &cm, &[]);
    assert!(
        predictor
            .stats
            .messages
            .iter()
            .any(|m| m.starts_with("Prediction miss")),
        "{:?}",
        predictor.stats.messages
    );
    assert!(
        predictor
            .stats
            .messages
            .iter()
            .any(|m| m.contains("numPredicted"))
    );
}

#[test]
fn objective_trigger_volumes_are_expanded_and_gated_by_player_state() {
    let mut ps = standing_player_state(Vec3::new(0.0, 0.0, 24.0), 0);
    ps.stats[STAT_HEALTH] = 100;
    let near = TriggerVolume {
        entity_num: 70,
        e_type: ET_OID_TRIGGER,
        mins: Vec3::new(60.0, -8.0, 0.0),
        maxs: Vec3::new(80.0, 8.0, 64.0),
        constructed: false,
    };
    let far = TriggerVolume {
        entity_num: 71,
        mins: Vec3::new(200.0, -8.0, 0.0),
        maxs: Vec3::new(220.0, 8.0, 64.0),
        ..near
    };
    let built = TriggerVolume {
        entity_num: 72,
        e_type: ET_CONSTRUCTIBLE,
        constructed: true,
        ..near
    };
    let touched = |ps: &PlayerState, triggers: &[TriggerVolume]| -> Vec<i32> {
        if !can_touch_triggers(ps) {
            return Vec::new();
        }
        let (pmins, pmaxs) = (ps.origin + ps.mins, ps.origin + ps.maxs);
        triggers
            .iter()
            .filter(|t| trigger_volume_touched(pmins, pmaxs, t))
            .map(|t| t.entity_num)
            .collect()
    };
    assert_eq!(touched(&ps, &[near, far, built]), vec![70]);
    ps.stats[STAT_HEALTH] = 0;
    assert!(touched(&ps, &[near]).is_empty());
}

/// a followed playerstate is blended inside the snapshot pair, never extrapolated
/// when `cg.time` falls outside `[snap, nextSnap]`.
#[test]
fn followed_playerstate_lerp_is_clamped_to_the_snapshot_pair() {
    let clipmap = ClipMap::empty();
    let mut prev = standing_player_state(Vec3::ZERO, 1000);
    prev.pm_flags = PmFlags::FOLLOW.bits() as i32;
    let mut next = prev.clone();
    next.origin = Vec3::new(100.0, 0.0, 0.0);
    let mut predictor = PredictionState::new(PmoveConfig::default());
    for (cg_time, x) in [(1025, 50.0), (1100, 100.0), (900, 0.0)] {
        let frame = PredictionFrame {
            physics_time: 1000,
            cg_time,
            entities: &[],
        };
        let ps = predictor.predict_interpolated(&prev, Some((&next, 1050)), &frame, &clipmap, &[]);
        assert!(
            (ps.origin.x - x).abs() < 1e-3,
            "cg_time {cg_time}: {:?}",
            ps.origin
        );
    }
}

/// Hold fire with the mobile MG42 (`WP_MOBILE_MG42 = 30`) at `tick * 8` ms.
fn mg42_fire(tick: i32) -> UserCmd {
    let input = PmoveInput {
        server_time: tick * 8,
        buttons: Buttons::ATTACK,
        weapon: 30,
        ..PmoveInput::default()
    };
    pmove_input_to_usercmd(&input, 30)
}

#[test]
fn replay_carries_pmove_ext_after_bursts_and_snapshot_corrections() {
    let cm = ClipMap::empty();
    let cfg = PmoveConfig {
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    };
    let mut initial = standing_player_state(Vec3::new(0.0, 0.0, 1000.0), 0);
    initial.weapon = 30;
    initial.weapons[0] = 1 << 30;
    initial.ammoclip[30] = 150;
    initial.ammo[30] = 300;
    let cmds: Vec<UserCmd> = (1..=12).map(mg42_fire).collect();

    // The server runs every command once; the MG42 heat lives only in `pmoveExt_t`.
    let mut server = player_state_to_pmove(&initial);
    let mut server_after = Vec::new();
    for cmd in &cmds {
        pmove(&mut server, &usercmd_to_pmove_input(cmd), &cm, &cfg);
        server_after.push(server.clone());
    }
    let snapshot = |pm: &PmovePlayerState| {
        let mut ps = initial.clone();
        apply_pmove_to_player_state(pm, &mut ps);
        ps
    };
    let heat = |p: &PredictionState| p.predicted_pmove_state().ext.weap_heat[30];

    let mut predictor = PredictionState::new(cfg);
    for cmd in &cmds[..4] {
        predictor.record_usercmd(*cmd);
    }
    predictor.predict_player_state(&initial, 4 * 8, &cm, &[]);
    let expected = server_after[3].ext.weap_heat[30];
    assert!((heat(&predictor) - expected).abs() < 1e-3);

    // A burst of eight commands before the next prediction, which acknowledges command 4:
    // every new command starts from the ext the last prediction ended with.
    for cmd in &cmds[4..] {
        predictor.record_usercmd(*cmd);
    }
    predictor.predict_player_state(&snapshot(&server_after[3]), 12 * 8, &cm, &[]);
    let expected = server_after[11].ext.weap_heat[30];
    assert!(expected > 60.0, "two MG42 shots: {expected}");
    let predicted = heat(&predictor);
    assert!((predicted - expected).abs() < 1e-3, "{predicted}");

    // The server corrects command 8 (the gun is ready 40ms earlier, so command 9 fires):
    // commands 9..=12 replay from the corrected state and carry the new heat forward.
    let mut corrected = server_after[7].clone();
    corrected.weapon_time -= 40;
    let mut resim = corrected.clone();
    for cmd in &cmds[8..] {
        pmove(&mut resim, &usercmd_to_pmove_input(cmd), &cm, &cfg);
    }
    predictor.predict_player_state(&snapshot(&corrected), 12 * 8, &cm, &[]);
    let expected = resim.ext.weap_heat[30];
    assert!(expected > server_after[11].ext.weap_heat[30] + 40.0);
    let predicted = heat(&predictor);
    assert!((predicted - expected).abs() < 1e-3, "{predicted}");
}

fn aim(server_time: i32, pitch: f32, yaw: f32) -> UserCmd {
    let input = PmoveInput {
        server_time,
        angles: Vec3::new(pitch, yaw, 0.0),
        ..PmoveInput::default()
    };
    pmove_input_to_usercmd(&input, 0)
}

fn mounted(flags: EntityFlags, view: Vec3) -> PlayerState {
    let mut ps = standing_player_state(Vec3::new(0.0, 0.0, 1000.0), 1000);
    ps.e_flags = flags.bits() as i32;
    ps.viewangles = view;
    ps
}

#[test]
fn mounted_mg42_and_tank_mg_view_limits_come_from_the_mounted_entity() {
    let cm = ClipMap::empty();
    let cfg = PmoveConfig {
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    };

    // Fixed MG42 (entity 80): `origin2 = (harc 30, varc 20)`, centred on yaw 200.
    let gun = EntityState {
        number: 80,
        origin2: Vec3::new(30.0, 20.0, 0.0),
        angles2: Vec3::new(0.0, 200.0, 0.0),
        ..EntityState::default()
    };
    let entities = [gun];
    let frame = PredictionFrame {
        physics_time: 1000,
        cg_time: 1160,
        entities: &entities,
    };
    let mut ps = mounted(EntityFlags::MG42_ACTIVE, Vec3::new(0.0, 200.0, 0.0));
    ps.viewlocked_ent_num = 80;
    let mut predictor = PredictionState::new(cfg);
    // The mouse keeps turning right 5 degrees a command: a held `cmd.angles` does not keep
    // turning the gun, since each clamp folds the rest into `delta_angles` (`bg_pmove.c`
    // `PM_UpdateViewAngles`).
    for tick in 1..=20 {
        predictor.record_usercmd(aim(1000 + tick * 8, 0.0, 200.0 + tick as f32 * 5.0));
    }
    // Turning at `MG42_YAWSPEED` (2.4 degrees per 8 ms) until the 30-degree arc stops it
    // at 230.
    let yaw = predictor.predict(&ps, &frame, &cm, &[]).viewangles.y;
    assert!((normalize_angle_360(yaw) - 230.0).abs() < 0.1, "{yaw}");

    // `cg_nopredict`: the latest command turns the gun as far as the time it covers allows
    // (50ms at 300 deg/s), inside the gun's arc.
    let mut predictor = PredictionState::new(cfg);
    predictor.config.no_predict = true;
    predictor.record_usercmd(aim(1050, 0.0, 210.0));
    let yaw = predictor.predict(&ps, &frame, &cm, &[]).viewangles.y;
    assert!((normalize_angle_360(yaw) - 210.0).abs() < 0.1, "{yaw}");

    // Tank MG on a tank pitched 10 degrees, aiming 60 degrees off its yaw: the pitch limit is
    // `14 + cos(60) * 10 = 19` on every command (re-seeded, no decay toward 14).
    let tank = EntityState {
        number: 70,
        apos: Trajectory {
            tr_base: Vec3::new(10.0, 45.0, 0.0),
            ..Trajectory::default()
        },
        ..EntityState::default()
    };
    let entities = [tank];
    let frame = PredictionFrame {
        physics_time: 1000,
        cg_time: 1080,
        entities: &entities,
    };
    let ps = mounted(EntityFlags::MOUNTEDTANK, Vec3::new(0.0, 105.0, 0.0));
    let mut predictor = PredictionState::new(cfg);
    predictor.local_tag_parent = Some(70);
    for tick in 1..=10 {
        predictor.record_usercmd(aim(1000 + tick * 8, 40.0, 105.0));
    }
    let pitch = predictor.predict(&ps, &frame, &cm, &[]).viewangles.x;
    assert!((pitch - 19.0).abs() < 0.1, "{pitch}");
}

#[test]
fn spline_movers_collide_where_their_path_puts_them() {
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
    let splines = SplinePaths::from_map_entities(lump.iter().map(|e| e.iter().copied()));
    let truck = EntityState {
        number: 60,
        e_type: ET_MOVER,
        solid: SOLID_BMODEL,
        modelindex: 3,
        effect2_time: 1,
        pos: Trajectory {
            tr_type: TrajectoryType::Spline,
            tr_type_raw: TrajectoryType::Spline.as_i32(),
            tr_time: 1000,
            tr_duration: 1000,
            tr_base: Vec3::ZERO,
            tr_delta: Vec3::new(999.0, 0.0, 0.0),
        },
        ..EntityState::default()
    };
    let (mut indices, mut out) = (Vec::new(), Vec::new());
    let entities = [truck];
    assert!(fill_colliders_with_movers_at(
        &[],
        &entities,
        1500,
        0,
        &splines,
        &mut indices,
        &mut out,
    ));
    let DynamicEntityCollider::InlineModel { origin, .. } = out[0] else {
        panic!("expected an inline model collider, got {:?}", out[0]);
    };
    assert!((origin - Vec3::new(0.0, 128.0, 0.0)).length() < 1e-3);
}

#[test]
fn every_solid_brush_model_collides_at_physics_time() {
    // `CG_ClipMoveToEntities` evaluates every `SOLID_BMODEL` (not just `ET_MOVER`) at
    // `cg.physicsTime`, and never collides with what `CG_BuildSolidList` left out.
    let none = SplinePaths::default();
    let pos = Trajectory {
        tr_type: TrajectoryType::Linear,
        tr_type_raw: TrajectoryType::Linear.as_i32(),
        tr_time: 1000,
        tr_duration: 0,
        tr_base: Vec3::ZERO,
        tr_delta: Vec3::new(100.0, 0.0, 0.0),
    };
    let bmodel = |number: i32, e_type: i32, e_flags: i32| EntityState {
        number,
        e_type,
        e_flags,
        solid: SOLID_BMODEL,
        modelindex: 2,
        pos,
        ..EntityState::default()
    };
    let entities = [
        // An `ET_GENERAL` brush (func_static style), solid.
        bmodel(70, 0, 0),
        // An objective info trigger and a not-yet-built (`EF_NONSOLID_BMODEL`) constructible.
        bmodel(71, ET_OID_TRIGGER, 0),
        bmodel(72, ET_CONSTRUCTIBLE, 0x2),
    ];
    // The interpolated (`cg.time`) collider for entity 70.
    let base = [DynamicEntityCollider::InlineModel {
        entity_num: 70,
        model_idx: 2,
        origin: Vec3::new(55.0, 0.0, 0.0),
        angles_deg: Vec3::ZERO,
    }];
    let (mut indices, mut out) = (Vec::new(), Vec::new());
    assert!(fill_colliders_with_movers_at(
        &base,
        &entities,
        1500,
        0,
        &none,
        &mut indices,
        &mut out,
    ));
    assert_eq!(out.len(), 1, "{out:?}");
    let DynamicEntityCollider::InlineModel {
        entity_num, origin, ..
    } = out[0]
    else {
        panic!("expected an inline model collider, got {:?}", out[0]);
    };
    assert_eq!(entity_num, 70);
    assert!((origin - Vec3::new(50.0, 0.0, 0.0)).length() < 1e-3);
}

fn idle_cmd(server_time: i32) -> UserCmd {
    let mut cmd = UserCmd {
        server_time,
        ..UserCmd::default()
    };
    cmd.set_view_angles(0.0, 0.0, 0.0);
    cmd
}

#[test]
fn etmain_stamina_is_predicted_from_pmext_history_not_the_stat_slot() {
    // vanilla never networks stamina; its `stats[8]` is `STAT_XP`. Prediction keeps
    // `pmext->sprintTime` per command and replays from it.
    let clipmap = ClipMap::empty();
    let cfg = PmoveConfig {
        game: GameProfile::Etmain,
        ..PmoveConfig::default()
    };
    let mut pred = PredictionState::new(cfg);
    let mut ps = standing_player_state(Vec3::new(0.0, 0.0, 24.0), 1000);
    ps.stats[STAT_SPRINTTIME] = 0;
    let sprint = |t: i32| UserCmd {
        server_time: t,
        buttons: Buttons::SPRINT.bits() as u8,
        forward_move: 127,
        ..UserCmd::default()
    };
    for t in (1008..=1400).step_by(8) {
        pred.record_usercmd(sprint(t));
    }
    let first = pred.predict_player_state(&ps, 1400, &clipmap, &[]).stats[STAT_SPRINTTIME];
    assert!((17_900..20_000).contains(&first), "{first}");
    // The same snapshot again with more commands: replayed from the history, not reset.
    for t in (1408..=1600).step_by(8) {
        pred.record_usercmd(sprint(t));
    }
    let second = pred.predict_player_state(&ps, 1600, &clipmap, &[]).stats[STAT_SPRINTTIME];
    assert!(second < first, "{second} vs {first}");

    // ET:Legacy re-seeds from the server's stat.
    let mut pred = PredictionState::default();
    for t in (1008..=1400).step_by(8) {
        pred.record_usercmd(sprint(t));
    }
    let legacy = pred.predict_player_state(&ps, 1400, &clipmap, &[]).stats[STAT_SPRINTTIME];
    assert!(legacy < first, "{legacy}");
}

/// vanilla `ClientSpawn` zeroes the server's `pmext`, so after a (re)spawn, e.g. a
/// `map_restart`, the predicted jump delay starts over too (ET:Legacy keeps its rules).
#[test]
fn etmain_respawn_clears_the_predicted_jump_delay() {
    let clipmap = ClipMap::empty();
    for (game, cleared) in [(GameProfile::Etmain, true), (GameProfile::Legacy, false)] {
        let mut pred = PredictionState::new(PmoveConfig {
            game,
            ..PmoveConfig::default()
        });
        let ps = standing_player_state(Vec3::new(0.0, 0.0, 24.0), 1000);
        pred.predict_player_state(&ps, 1000, &clipmap, &[]);
        pred.latest_ext.jump_time = 990;
        pred.ext_history.iter_mut().for_each(|e| e.jump_time = 990);

        // Same life: the delay is kept.
        let ps = standing_player_state(Vec3::new(0.0, 0.0, 24.0), 1050);
        pred.predict_player_state(&ps, 1050, &clipmap, &[]);
        assert_eq!(pred.latest_ext.jump_time, 990, "{game:?}");

        let mut spawn = standing_player_state(Vec3::new(0.0, 0.0, 24.0), 1100);
        spawn.pm_flags = PmFlags::RESPAWNED.bits() as i32;
        pred.predict_player_state(&spawn, 1100, &clipmap, &[]);
        let expected = if cleared { 0 } else { 990 };
        assert_eq!(pred.latest_ext.jump_time, expected, "{game:?}");
        assert!(pred.ext_history.iter().all(|e| e.jump_time == expected));
    }
}

/// with more than `CMD_BACKUP` usercmds after the snapshot (snapshots stalled by a
/// slow map load), the commands right after its `commandTime` are gone. Vanilla 2.60b and
/// ET:Legacy `cg_predict.c` only report "exceeded PACKET_BACKUP on commands" and predict on;
/// the pass is flagged so the live oracles can tell it apart from a real miss.
#[test]
fn exceeding_the_command_backup_is_reported() {
    let clipmap = ClipMap::empty();
    let mut pred = PredictionState::default();
    pred.config.show_miss = SHOWMISS_ERRORS;
    let ps = standing_player_state(Vec3::new(0.0, 0.0, 24.0), 1000);
    let walk = |t: i32| UserCmd {
        server_time: t,
        forward_move: 127,
        ..UserCmd::default()
    };
    // `cmdNum = current - CMD_BACKUP + 1` must still be at or before the snapshot.
    let mut t = 1000;
    pred.record_usercmd(walk(t));
    for _ in 1..CMD_BACKUP {
        t += 8;
        pred.record_usercmd(walk(t));
    }
    pred.predict_player_state(&ps, t, &clipmap, &[]);
    assert!(!pred.stats.exceeded_cmd_backup, "{:?}", pred.stats.messages);

    t += 8;
    pred.record_usercmd(walk(t));
    pred.predict_player_state(&ps, t, &clipmap, &[]);
    assert!(pred.stats.exceeded_cmd_backup);
    assert!(
        pred.stats
            .messages
            .iter()
            .any(|m| m.contains("exceeded PACKET_BACKUP on commands")),
        "{:?}",
        pred.stats.messages
    );
    // Still predicted from the oldest buffered command, not frozen at the snapshot.
    assert_eq!(pred.predicted_player_state().command_time, t);

    // A newer snapshot brings the commands back into the ring.
    let ps = standing_player_state(Vec3::new(0.0, 0.0, 24.0), t - 80);
    pred.predict_player_state(&ps, t, &clipmap, &[]);
    assert!(!pred.stats.exceeded_cmd_backup);
}

#[test]
fn etmain_usercmd_weapons_are_recorded_in_the_internal_numbering() {
    let cfg = PmoveConfig {
        game: GameProfile::Etmain,
        ..PmoveConfig::default()
    };
    let mut pred = PredictionState::new(cfg);
    let n = pred.record_usercmd(UserCmd {
        server_time: 1008,
        weapon: 31, // vanilla WP_MOBILE_MG42
        ..UserCmd::default()
    });
    assert_eq!(pred.cmd_buffer[(n as usize) & CMD_MASK].weapon, 30);
}

#[test]
fn delta_angles_are_written_as_unsigned_wire_shorts() {
    let snap = standing_player_state(Vec3::ZERO, 1000);
    let mut pm = player_state_to_pmove(&snap);
    // Recoil / pitch clamp / mover yaw pushed `delta_angles` into 180..360 degrees.
    pm.delta_angles = Vec3::new(-10.0, -90.0, 0.0);
    let mut predicted = snap.clone();
    apply_pmove_to_player_state(&pm, &mut predicted);
    assert_eq!(predicted.delta_angles, [63716, 49152, 0]);
    let wire = 0..=0xffff;
    assert!(predicted.delta_angles.iter().all(|v| wire.contains(v)));
    // The round trip reads the same angles back.
    let back = player_state_to_pmove(&predicted);
    assert!((back.delta_angles - pm.delta_angles).abs().max_element() < 0.01);

    // The server sends the same unsigned 16-bit values: `CG_PredictionOk` passes.
    let mut server = snap;
    server.delta_angles = [63716, 49152, 0];
    assert_eq!(prediction_ok(&server, &predicted), 0);
}

#[test]
fn zero_speed_zero_gravity_and_standing_maxs_survive_the_round_trip() {
    let mut ps = standing_player_state(Vec3::ZERO, 1000);
    ps.speed = 0; // immobilized
    ps.gravity = 0; // `g_gravity 0`
    ps.pm_flags = PmFlags::DUCKED.bits() as i32;
    let pm = player_state_to_pmove(&ps);
    assert_eq!((pm.speed, pm.gravity), (0, 0));
    assert_eq!(
        pm.maxs.z, DEFAULT_CROUCH_MAX_Z,
        "the active box follows the stance"
    );
    let mut back = ps.clone();
    apply_pmove_to_player_state(&pm, &mut back);
    assert_eq!((back.speed, back.gravity), (0, 0));
    assert_eq!(back.maxs, STAND_MAXS, "`ps.maxs` keeps the standing box");
    assert_eq!(prediction_ok(&ps, &back), 0);
    assert_eq!(player_state_to_pmove(&back).stand_maxs_z, STAND_MAXS.z);

    // Synthetic states without a player box still get spawn defaults.
    let pm = player_state_to_pmove(&PlayerState::default());
    assert_eq!((pm.speed, pm.gravity), (320, 800));
}

/// vanilla 2.60b `cg_predict.c` never calls `CG_PredictionOk`: every frame replays
/// from the snapshot, so a server state within the 0.1-unit tolerance still replaces the
/// client's own instead of letting tiny differences pile up. ET:Legacy keeps the saved one.
#[test]
fn etmain_always_replays_from_the_snapshot() {
    let cm = ClipMap::empty();
    let frame = |physics_time, cg_time| PredictionFrame {
        physics_time,
        cg_time,
        entities: &[],
    };
    for (game, reused) in [(GameProfile::Legacy, true), (GameProfile::Etmain, false)] {
        let mut predictor = PredictionState::new(PmoveConfig {
            game,
            ..PmoveConfig::default()
        });
        predictor.config.optimize_prediction = true;
        let snap = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
        predictor.predict(&snap, &frame(1000, 1000), &cm, &[]);
        predictor.record_usercmd(idle_cmd(1008));
        let saved = predictor
            .predict(&snap, &frame(1000, 1008), &cm, &[])
            .clone();

        // The server acknowledges 1008 0.05 units away from the prediction.
        let mut next = saved.clone();
        next.origin.x += 0.05;
        predictor.record_usercmd(idle_cmd(1016));
        let ps = predictor
            .predict(&next, &frame(1050, 1016), &cm, &[])
            .clone();
        let from_server = ps.origin.x - saved.origin.x > 0.04;
        assert_eq!(from_server, !reused, "{game:?}: {:?}", ps.origin);
    }
}

#[test]
fn etmain_incremental_prediction_replays_only_new_cmds_between_snapshots() {
    let cm = ClipMap::empty();
    let cfg = PmoveConfig {
        game: GameProfile::Etmain,
        pmove_fixed: true,
        pmove_msec: 8,
        ..PmoveConfig::default()
    };
    let frame = |physics_time, cg_time| PredictionFrame {
        physics_time,
        cg_time,
        entities: &[],
    };
    let move_cmd = |tick: i32| {
        let mut cmd = UserCmd {
            server_time: 1000 + tick * 8,
            forward_move: 127,
            right_move: if tick <= 3 { 64 } else { -64 },
            buttons: Buttons::SPRINT.bits() as u8,
            ..UserCmd::default()
        };
        cmd.set_view_angles(0.0, tick as f32 * 3.0, 0.0);
        cmd
    };

    let mut opt = PredictionState::new(cfg);
    opt.config.optimize_prediction = true;
    let mut full = PredictionState::new(cfg);
    full.config.optimize_prediction = false;

    let snap0 = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
    for tick in 1..=5 {
        let cmd = move_cmd(tick);
        opt.record_usercmd(cmd);
        full.record_usercmd(cmd);
    }

    // First pass on snap0: full replay of all 5 commands.
    let ps_opt = opt.predict(&snap0, &frame(1000, 1040), &cm, &[]).clone();
    let ps_full = full.predict(&snap0, &frame(1000, 1040), &cm, &[]).clone();
    assert_eq!(opt.stats.num_predicted, 5);
    assert_eq!(opt.stats.num_played_back, 0);
    assert_eq!(ps_opt, ps_full);

    // Same snapshot, intermediate render frame with 0 new commands: 0 pmove calls.
    let ps_opt = opt.predict(&snap0, &frame(1000, 1044), &cm, &[]).clone();
    let ps_full = full.predict(&snap0, &frame(1000, 1044), &cm, &[]).clone();
    assert_eq!(opt.stats.num_predicted, 0);
    assert_eq!(opt.stats.num_played_back, 5);
    assert_eq!(full.stats.num_predicted, 5);
    assert_eq!(ps_opt, ps_full);
    assert_eq!(
        opt.predicted_pmove_state().ext.sprint_time,
        full.predicted_pmove_state().ext.sprint_time
    );

    // Same snapshot, 2 new commands added: replays only the 2 new commands.
    for tick in 6..=7 {
        let cmd = move_cmd(tick);
        opt.record_usercmd(cmd);
        full.record_usercmd(cmd);
    }
    let ps_opt = opt.predict(&snap0, &frame(1000, 1056), &cm, &[]).clone();
    let ps_full = full.predict(&snap0, &frame(1000, 1056), &cm, &[]).clone();
    assert_eq!(opt.stats.num_predicted, 2);
    assert_eq!(opt.stats.num_played_back, 5);
    assert_eq!(ps_opt, ps_full);

    // New authoritative snapshot acknowledging t = 1024 (tick 3) with a 0.05-unit server nudge:
    // etmain always replays from the new snapshot (4 remaining commands), never masking it.
    let mut server_pm = player_state_to_pmove(&snap0);
    for tick in 1..=3 {
        pmove(
            &mut server_pm,
            &usercmd_to_pmove_input(&move_cmd(tick)),
            &cm,
            &cfg,
        );
    }
    let mut snap1 = snap0;
    apply_pmove_to_player_state(&server_pm, &mut snap1);
    snap1.origin.x += 0.05;

    let ps_opt = opt.predict(&snap1, &frame(1050, 1060), &cm, &[]).clone();
    let ps_full = full.predict(&snap1, &frame(1050, 1060), &cm, &[]).clone();
    assert_eq!(opt.stats.num_predicted, 4);
    assert_eq!(opt.stats.num_played_back, 0);
    assert_eq!(ps_opt, ps_full);

    // Subsequent render frame on snap1 hits the incremental cache again.
    let ps_opt = opt.predict(&snap1, &frame(1050, 1064), &cm, &[]).clone();
    let ps_full = full.predict(&snap1, &frame(1050, 1064), &cm, &[]).clone();
    assert_eq!(opt.stats.num_predicted, 0);
    assert_eq!(opt.stats.num_played_back, 4);
    assert_eq!(ps_opt, ps_full);

    // `cg_optimizePrediction 0` disables incremental replay immediately.
    opt.config.optimize_prediction = false;
    let ps_opt = opt.predict(&snap1, &frame(1050, 1068), &cm, &[]).clone();
    assert_eq!(opt.stats.num_predicted, 4);
    assert_eq!(opt.stats.num_played_back, 0);
    assert_eq!(ps_opt, ps_full);

    // Re-enabling rebuilds cleanly on the first pass and caches on the next.
    opt.config.optimize_prediction = true;
    opt.predict(&snap1, &frame(1050, 1072), &cm, &[]);
    assert_eq!(opt.stats.num_predicted, 4);
    opt.predict(&snap1, &frame(1050, 1076), &cm, &[]);
    assert_eq!(opt.stats.num_predicted, 0);
    assert_eq!(opt.stats.num_played_back, 4);
}

#[test]
fn unacked_cmds_into_preserves_order_and_handles_ring_wrap() {
    let mut pred = PredictionState::default();
    let mut buf = [UserCmd::default(); CMD_BACKUP];
    assert!(pred.unacked_cmds_into(1000, &mut buf).is_empty());

    // Push 80 commands (wrapping the 64-slot ring buffer).
    for tick in 1..=80 {
        pred.record_usercmd(UserCmd {
            server_time: 1000 + tick * 8,
            ..UserCmd::default()
        });
    }

    // All 64 buffered commands are newer than 1000 -> returns oldest-first 17..=80.
    let all = pred.unacked_cmds_into(1000, &mut buf);
    assert_eq!(all.len(), CMD_BACKUP);
    assert_eq!(all.first().expect("first").server_time, 1000 + 17 * 8);
    assert_eq!(all.last().expect("last").server_time, 1000 + 80 * 8);

    // Filtering after tick 70 returns only ticks 71..=80.
    let tail = pred.unacked_cmds_into(1000 + 70 * 8, &mut buf);
    assert_eq!(tail.len(), 10);
    assert_eq!(tail[0].server_time, 1000 + 71 * 8);
    assert_eq!(tail[9].server_time, 1000 + 80 * 8);
}

#[test]
fn optimize_prediction_reuses_saved_states_across_animation_changes() {
    let cm = ClipMap::empty();
    let mut predictor = PredictionState::new(PmoveConfig::default());
    predictor.config.optimize_prediction = true;
    let mut snap = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
    snap.legs_anim = 1;
    snap.torso_anim = 2;
    let frame = |physics_time, cg_time| PredictionFrame {
        physics_time,
        cg_time,
        entities: &[],
    };
    predictor.predict(&snap, &frame(1000, 1000), &cm, &[]);
    predictor.record_usercmd(idle_cmd(1008));
    let saved = predictor
        .predict(&snap, &frame(1000, 1008), &cm, &[])
        .clone();

    // The next snapshot acknowledges 1008 exactly as predicted, but the server's animation
    // scripts moved on: the saved state is still reusable.
    let mut next = saved;
    next.legs_anim = 7;
    next.legs_timer = 250;
    next.torso_anim = 9;
    next.torso_timer = 100;
    predictor.record_usercmd(idle_cmd(1016));
    let ps = predictor
        .predict(&next, &frame(1050, 1016), &cm, &[])
        .clone();
    assert_eq!(
        predictor.stats.last_mismatch, 0,
        "no code 9 on anim changes"
    );
    assert_eq!(predictor.stats.num_predicted, 1, "only the new command ran");
    assert_eq!(
        (ps.legs_anim, ps.torso_anim),
        (7, 9),
        "anims follow the snapshot"
    );
}

#[test]
fn teleport_bit_on_a_repeated_command_time_still_snaps() {
    let cm = ClipMap::empty();
    let mut predictor = PredictionState::new(PmoveConfig::default());
    predictor.config.optimize_prediction = true;
    predictor.config.show_miss = SHOWMISS_ERRORS;
    let snap = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
    predictor.record_usercmd(idle_cmd(1008));
    let frame = |physics_time, cg_time| PredictionFrame {
        physics_time,
        cg_time,
        entities: &[],
    };
    predictor.predict(&snap, &frame(1000, 1008), &cm, &[]);

    // Respawn / `setviewpos` on a snapshot that repeats `ps.commandTime`.
    let mut tp = snap;
    tp.origin.x += 60.0;
    tp.e_flags ^= EF_TELEPORT_BIT;
    predictor.predict(&tp, &frame(1050, 1016), &cm, &[]);
    let ps = predictor.predicted_player_state().clone();
    assert_eq!(predictor.last_prediction_error, 0.0);
    assert_eq!(predictor.predicted_error, Vec3::ZERO);
    assert_eq!(predictor.smoothed_origin(1016), ps.origin);
    assert!((ps.origin.x - 60.0).abs() < 1e-3);
    assert_eq!(
        predictor.stats.num_predicted, 1,
        "saved states were flushed"
    );
    let teleport_reported = |p: &PredictionState| {
        p.stats
            .messages
            .iter()
            .any(|m| m.contains("PredictionTeleport"))
    };
    assert!(teleport_reported(&predictor));

    // The same snapshot on the next frame is not a second teleport.
    predictor.predict(&tp, &frame(1050, 1020), &cm, &[]);
    assert!(!teleport_reported(&predictor));
}

#[test]
fn snapshot_ahead_of_the_prediction_is_not_a_prediction_error() {
    let cm = ClipMap::empty();
    let mut predictor = PredictionState::new(PmoveConfig::default());
    let snap = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
    predictor.record_usercmd(idle_cmd(1008));
    predictor.predict_player_state(&snap, 1008, &cm, &[]);

    // A stall: the server acknowledges commands beyond everything predicted, after real
    // travel. No state exists at a common time, so nothing is smoothed.
    let mut ahead = snap;
    ahead.command_time = 1100;
    ahead.origin.x += 60.0;
    predictor.predict_player_state(&ahead, 1100, &cm, &[]);
    assert_eq!(predictor.predicted_error, Vec3::ZERO);
    assert_eq!(predictor.smoothed_origin(1100), ahead.origin);
}

#[test]
fn error_is_measured_when_the_last_command_reaches_the_previous_prediction() {
    let cm = ClipMap::empty();
    let mut predictor = PredictionState::new(PmoveConfig::default());
    let snap = standing_player_state(Vec3::new(0.0, 0.0, 500.0), 1000);
    predictor.record_usercmd(idle_cmd(1008));
    predictor.predict_player_state(&snap, 1008, &cm, &[]);
    let old = predictor.predicted_player_state().origin;

    // No new command this frame, but a corrected snapshot at the same command time.
    let mut nudged = snap;
    nudged.origin.y += 3.0;
    predictor.predict_player_state(&nudged, 1012, &cm, &[]);
    let new = predictor.predicted_player_state().origin;
    assert!((predictor.last_prediction_error - 3.0).abs() < 1e-3);
    assert!((predictor.predicted_error - (old - new)).length() < 1e-3);
}

#[test]
fn caught_up_frames_keep_riding_the_ground_mover() {
    let cm = ClipMap::empty();
    let lift = EntityState {
        number: 60,
        e_type: ET_MOVER,
        pos: Trajectory {
            tr_type: TrajectoryType::Linear,
            tr_type_raw: TrajectoryType::Linear.as_i32(),
            tr_time: 1000,
            tr_duration: 0,
            tr_base: Vec3::ZERO,
            tr_delta: Vec3::new(100.0, 0.0, 0.0),
        },
        ..EntityState::default()
    };
    let entities = [lift];
    let mut snap = standing_player_state(Vec3::new(0.0, 0.0, 24.0), 1000);
    snap.ground_entity_num = 60;
    let mut predictor = PredictionState::new(PmoveConfig::default());
    predictor.record_usercmd(idle_cmd(1000));
    let frame = PredictionFrame {
        physics_time: 1000,
        cg_time: 1050,
        entities: &entities,
    };
    // Every command is acknowledged (`!moved`): the rider is still carried to `cg.time`.
    let ps = predictor.predict(&snap, &frame, &cm, &[]).clone();
    assert_eq!(predictor.last_replayed_count(), 0);
    assert!(
        (ps.origin - Vec3::new(5.0, 0.0, 24.0)).length() < 1e-3,
        "{:?}",
        ps.origin
    );
}

#[test]
fn mounted_tank_gunner_rides_tank_mover_without_turning_view_yaw() {
    let cm = ClipMap::empty();
    let tank = EntityState {
        number: 70,
        e_type: ET_MOVER,
        pos: Trajectory {
            tr_type: TrajectoryType::Linear,
            tr_type_raw: TrajectoryType::Linear.as_i32(),
            tr_time: 1000,
            tr_duration: 0,
            tr_base: Vec3::ZERO,
            tr_delta: Vec3::new(100.0, 0.0, 0.0),
        },
        apos: Trajectory {
            tr_type: TrajectoryType::Linear,
            tr_type_raw: TrajectoryType::Linear.as_i32(),
            tr_time: 1000,
            tr_duration: 0,
            tr_base: Vec3::ZERO,
            tr_delta: Vec3::new(0.0, 90.0, 0.0),
        },
        ..EntityState::default()
    };
    let entities = [tank];
    let mut snap = mounted(EntityFlags::MOUNTEDTANK, Vec3::new(0.0, 45.0, 0.0));
    snap.origin = Vec3::new(0.0, 0.0, 64.0);
    snap.ground_entity_num = ENTITYNUM_NONE;
    let mut predictor = PredictionState::new(PmoveConfig::default());
    predictor.local_tag_parent = Some(70);
    predictor.record_usercmd(aim(1008, 0.0, 45.0));

    let frame = PredictionFrame {
        physics_time: 1000,
        cg_time: 1050,
        entities: &entities,
    };
    let ps = predictor.predict(&snap, &frame, &cm, &[]).clone();
    // Carried +5 units along +X with the tank despite `ground_entity_num == ENTITYNUM_NONE`,
    // while keeping the gunner's world aim yaw (not spun by the hull's yaw).
    assert!(
        (ps.origin - Vec3::new(5.0, 0.0, 64.0)).length() < 1e-3,
        "{:?}",
        ps.origin
    );
    assert!(
        (normalize_angle_360(ps.viewangles.y) - 45.0).abs() < 0.1,
        "{:?}",
        ps.viewangles
    );
}

#[test]
fn mover_carry_uses_rendered_pose_across_spline_node_transition() {
    // When `pred_snap == next_snap` (`physics_time = 1050`) starts a new `TR_LINEAR_STOP` /
    // spline node at `tr_time = 1050`, evaluating `next_snap` backwards to `cg_time = 1020`
    // would clamp at `t = 1050` and freeze the rider. Using the rendered entity pose from
    // `snap` carries smoothly and measures zero phantom error across the boundary.
    let cm = ClipMap::empty();
    let next_tank = EntityState {
        number: 60,
        e_type: ET_MOVER,
        pos: Trajectory {
            tr_type: TrajectoryType::LinearStop,
            tr_type_raw: TrajectoryType::LinearStop.as_i32(),
            tr_time: 1050,
            tr_duration: 1000,
            tr_base: Vec3::new(105.0, 0.0, 0.0),
            tr_delta: Vec3::new(100.0, 0.0, 0.0),
        },
        ..EntityState::default()
    };
    let entities = [next_tank];
    let mut next_ps = standing_player_state(Vec3::new(105.0, 0.0, 24.0), 1000);
    next_ps.ground_entity_num = 60;
    let rendered_at = |x: f32| {
        [InterpolatedEntity {
            number: 60,
            e_type: ET_MOVER,
            e_flags: 0,
            origin: Vec3::new(x, 0.0, 0.0),
            angles: Vec3::ZERO,
            velocity: Vec3::new(100.0, 0.0, 0.0),
            inline_model_index: None,
            model_index: 0,
            weapon: 0,
            client_num: 0,
            team_num: 0,
            teleported: false,
            state: next_tank,
        }]
    };
    let mut predictor = PredictionState::new(PmoveConfig::default());
    predictor.record_usercmd(idle_cmd(1000));

    let frame1 = PredictionFrame {
        physics_time: 1050,
        cg_time: 1020,
        entities: &entities,
    };
    let ps1 = predictor
        .predict_interpolated_with_rendered(&next_ps, None, &frame1, &rendered_at(102.0), &cm, &[])
        .clone();
    assert!(
        (ps1.origin - Vec3::new(102.0, 0.0, 24.0)).length() < 1e-3,
        "{:?}",
        ps1.origin
    );

    let frame2 = PredictionFrame {
        physics_time: 1050,
        cg_time: 1030,
        entities: &entities,
    };
    let ps2 = predictor
        .predict_interpolated_with_rendered(&next_ps, None, &frame2, &rendered_at(103.0), &cm, &[])
        .clone();
    assert!(
        (ps2.origin - Vec3::new(103.0, 0.0, 24.0)).length() < 1e-3,
        "{:?}",
        ps2.origin
    );
    assert!(
        predictor.last_prediction_error < 1e-3,
        "err={}",
        predictor.last_prediction_error
    );
    let step = predictor
        .take_frame_mover_step()
        .expect("frame mover step recorded");
    assert!(((step.1.0 - step.0.0) - Vec3::new(1.0, 0.0, 0.0)).length() < 1e-3);
}

#[test]
fn cached_mover_mask_tracks_native_bmodel_entities_at_or_above_1024() {
    let cm = ClipMap::empty();
    let bmodel = |number: i32| EntityState {
        number,
        e_type: ET_MOVER,
        solid: SOLID_BMODEL,
        modelindex: 2,
        ..EntityState::default()
    };
    let entities = [bmodel(1024), bmodel(4095), bmodel(8191)];
    let mut predictor = PredictionState::default();
    assert!(predictor.update_mover_cache(&entities, 1000, 0));
    assert!(!predictor.cached_mover_has_extra);
    for num in [1024_usize, 4095, 8191] {
        assert_ne!(
            predictor.cached_mover_mask[num >> 6] & (1u64 << (num & 63)),
            0,
            "mover {num} must be indexed directly in cached_mover_mask"
        );
    }

    // Running prediction with overlapping dynamic colliders >= 1024 shadows them via the bitmask.
    let ps = standing_player_state(Vec3::new(0.0, 0.0, 24.0), 1000);
    predictor.record_usercmd(idle_cmd(1008));
    let frame = PredictionFrame {
        physics_time: 1000,
        cg_time: 1008,
        entities: &entities,
    };
    let dynamic = [
        DynamicEntityCollider::TempBox {
            entity_num: 4095,
            origin: Vec3::ZERO,
            mins: Vec3::splat(-16.0),
            maxs: Vec3::splat(16.0),
            contents: 1,
        },
        DynamicEntityCollider::TempBox {
            entity_num: 4096,
            origin: Vec3::ZERO,
            mins: Vec3::splat(-16.0),
            maxs: Vec3::splat(16.0),
            contents: 1,
        },
    ];
    let _ = predictor.predict(&ps, &frame, &cm, &dynamic);
    // Out-of-range entity numbers still fall back safely to `cached_mover_has_extra`.
    let extra_entities = [bmodel(NATIVE_MAX_GENTITIES as i32)];
    assert!(predictor.update_mover_cache(&extra_entities, 1050, 0));
    assert!(predictor.cached_mover_has_extra);
}

/// Replace / add colliders for solid brush-model entities (`SOLID_BMODEL`, any `eType`)
/// positioned at `time`: `CG_ClipMoveToEntities` evaluates their `currentState` trajectories at
/// `cg.physicsTime`, while boxes keep their interpolated origin. Entities `CG_BuildSolidList`
/// leaves out ([`is_prediction_solid`]) are never added. Reuses scratch buffers; returns
/// `false` if `entities` contains no such brush model (allowing the caller to borrow `base`
/// directly with zero copies).
fn fill_colliders_with_movers_at(
    base: &[DynamicEntityCollider],
    entities: &[EntityState],
    time: i32,
    local_client: i32,
    splines: &SplinePaths,
    mover_indices: &mut Vec<usize>,
    out: &mut Vec<DynamicEntityCollider>,
) -> bool {
    mover_indices.clear();
    for (idx, e) in entities.iter().enumerate() {
        if e.solid == SOLID_BMODEL
            && e.modelindex > 0
            && e.number != local_client
            && is_prediction_solid(e)
        {
            mover_indices.push(idx);
        }
    }
    if mover_indices.is_empty() {
        return false;
    }

    // Ensure mover indices are ordered by ascending `entity.number` for O(log M) binary search.
    if mover_indices
        .windows(2)
        .any(|w| entities[w[0]].number > entities[w[1]].number)
    {
        mover_indices.sort_unstable_by_key(|&idx| entities[idx].number);
    }

    out.clear();
    out.reserve(base.len() + mover_indices.len());
    for &c in base {
        let num = match c {
            DynamicEntityCollider::TempBox { entity_num, .. }
            | DynamicEntityCollider::InlineModel { entity_num, .. }
            | DynamicEntityCollider::OrientedBox { entity_num, .. } => entity_num,
        };
        if mover_indices
            .binary_search_by_key(&num, |&idx| entities[idx].number)
            .is_err()
        {
            out.push(c);
        }
    }
    for &idx in &*mover_indices {
        let m = &entities[idx];
        // `EF_PATH_LINK` train cars sit behind their parents.
        let (origin, angles_deg) = entity_transform_at(m, time, entities, splines);
        out.push(DynamicEntityCollider::InlineModel {
            entity_num: m.number,
            model_idx: m.modelindex as usize,
            origin,
            angles_deg,
        });
    }
    true
}

#[test]
fn seated_view_pitch_clamps_and_rebases_instead_of_wrapping() {
    use super::convert::seated_view_angles;

    // Inside the limit: plain `cmd + delta`, delta untouched (yaw wraps as an `i16`).
    let mut delta = [0, i32::from(angle2short(90.0) as u16), 0];
    let angles = seated_view_angles([i32::from(angle2short(10.0)), 0, 0], &mut delta);
    assert!((angles.x - 10.0).abs() < 0.01, "{angles:?}");
    assert!((angles.y - 90.0).abs() < 0.01, "{angles:?}");
    assert_eq!(delta, [0, i32::from(angle2short(90.0) as u16), 0]);

    // Mouse pitch accumulated to 179 degrees: held at the `PM_UpdateViewAngles` limit, with
    // `delta[PITCH]` rebased so `cmd + delta` sits on it.
    let mut delta = [0; 3];
    let cmd = [i32::from(angle2short(179.0) as u16), 0, 0];
    let angles = seated_view_angles(cmd, &mut delta);
    assert!((angles.x - short2angle(16000)).abs() < 1e-4, "{angles:?}");
    assert_eq!((cmd[0] + delta[0]) as i16, 16000);
    assert!((0..=0xffff).contains(&delta[0]), "unsigned wire value");

    // Pulling down further (past the old `±180°` wrap point) stays clamped downwards instead
    // of flipping to looking straight up.
    for pitch in [181.0f32, 200.0, 270.0] {
        let cmd = [i32::from(angle2short(pitch) as u16), 0, 0];
        let angles = seated_view_angles(cmd, &mut delta);
        assert!(
            (angles.x - short2angle(16000)).abs() < 1e-4,
            "{pitch}: {angles:?}"
        );
    }

    // Moving the mouse back up from the rebased delta leaves the limit right away.
    let up = [i32::from(angle2short(260.0) as u16), 0, 0];
    let angles = seated_view_angles(up, &mut delta);
    assert!(
        (angles.x - (short2angle(16000) - 10.0)).abs() < 0.01,
        "{angles:?}"
    );

    // Looking up past the top limit rebases the other way.
    let mut delta = [0; 3];
    let angles = seated_view_angles([i32::from(angle2short(-120.0) as u16), 0, 0], &mut delta);
    assert!((angles.x - short2angle(-16000)).abs() < 1e-4, "{angles:?}");
}
