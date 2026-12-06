use super::*;

#[test]
fn timescale_is_clamped() {
    assert_eq!(clamp_timescale(1.0), 1.0);
    assert_eq!(clamp_timescale(-3.0), 0.0);
    assert_eq!(clamp_timescale(1e9), MAX_TIMESCALE);
    assert_eq!(clamp_timescale(f32::NAN), 1.0);
    assert_eq!(clamp_timescale(f32::INFINITY), 1.0);
}

#[test]
fn clock_carries_fractions_and_scales() {
    let mut clock = DemoClock::default();
    clock.set(1000);
    // 60 frames of 16.666 ms at timescale 1 add up to one second.
    let total: i32 = (0..60).map(|_| clock.advance(1000.0 / 60.0, 1.0)).sum();
    assert!((999..=1000).contains(&total), "{total}");
    assert_eq!(clock.server_time(), 1000 + total);
    // Half speed, paused, and negative timescale.
    let t = clock.server_time();
    assert_eq!(clock.advance(100.0, 0.5), 50);
    assert_eq!(clock.advance(100.0, 0.0), 0);
    assert_eq!(clock.advance(100.0, -2.0), 0);
    assert_eq!(clock.server_time(), t + 50);
    clock.step(17);
    assert_eq!(clock.server_time(), t + 67);
}

#[test]
fn fixed_steps_and_pause_drive_the_clock() {
    let mut demo = DemoPlayback::default();
    demo.clock.set(5000);
    demo.fixed_step_ms = Some(17);
    assert_eq!(
        demo.advance_clock(1000.0, 1.0),
        17,
        "video steps ignore real time"
    );
    assert_eq!(demo.fixed_step_ms, None);
    demo.paused = true;
    assert_eq!(demo.advance_clock(1000.0, 1.0), 0);
    demo.paused = false;
    assert_eq!(demo.advance_clock(10.0, 2.0), 20);
    assert_eq!(demo.clock.server_time(), 5037);
}

#[test]
fn timedemo_stats_computes_avg_min_p1_low_and_p99_percentiles() {
    let mut stats = TimedemoStats::new(Instant::now());
    assert_eq!(stats.percentiles(), None);

    // Non-finite and non-positive timings increment frame count but never corrupt percentiles.
    stats.record_frame(0.0);
    stats.record_frame(-5.0);
    stats.record_frame(f64::NAN);
    stats.record_frame(f64::INFINITY);
    assert_eq!(stats.frames, 4);
    assert_eq!(stats.percentiles(), None);

    // 100-frame benchmark: 98 frames at 10.0 ms (100 FPS), 1 at 20.0 ms, 1 spike at 25.0 ms.
    let mut bench = TimedemoStats::new(Instant::now());
    for _ in 0..98 {
        bench.record_frame(10.0);
    }
    bench.record_frame(20.0);
    bench.record_frame(25.0);

    let p = bench.percentiles().expect("percentiles");
    // Mean frame time: (980 + 20 + 25) / 100 = 10.25 ms -> avg_fps = 1000 / 10.25.
    assert!((p.avg_frame_ms - 10.25).abs() < 1e-9);
    assert!((p.avg_fps - (1000.0 / 10.25)).abs() < 1e-6);
    // Worst frame = 25.0 ms -> min_fps = 40.0 FPS.
    assert!((p.max_frame_ms - 25.0).abs() < 1e-9);
    assert!((p.min_fps - 40.0).abs() < 1e-6);
    // Slowest 1% of 100 frames is the single 25.0 ms frame -> p1_low_fps = 40.0 FPS.
    assert!((p.p1_low_fps - 40.0).abs() < 1e-6);
    // Nearest-rank p99 of 100 frames is index 98 (0-based) = 20.0 ms.
    assert!((p.p99_frame_ms - 20.0).abs() < 1e-9);
    assert!(p.min_fps <= p.p1_low_fps && p.p1_low_fps <= p.avg_fps);

    // Direct accessors and summary line include percentile metrics.
    assert_eq!(bench.min_fps(), Some(p.min_fps));
    assert_eq!(bench.avg_fps(), Some(p.avg_fps));
    assert_eq!(bench.p1_low_fps(), Some(p.p1_low_fps));
    assert_eq!(bench.p99_frame_ms(), Some(p.p99_frame_ms));
    let summary = bench.summary();
    assert!(summary.contains("1% low 40.0"), "{summary}");
    assert!(summary.contains("min 40.0"), "{summary}");
    assert!(summary.contains("p99 20.00 ms"), "{summary}");

    // 200 frames: slowest 1% averages the slowest 2 frames (20.0 ms and 40.0 ms -> 30.0 ms).
    let mut bench200 = TimedemoStats::new(Instant::now());
    for _ in 0..198 {
        bench200.record_frame(10.0);
    }
    bench200.record_frame(20.0);
    bench200.record_frame(40.0);
    let p2 = bench200.percentiles().expect("percentiles");
    assert!((p2.min_fps - 25.0).abs() < 1e-6);
    assert!((p2.p1_low_fps - (1000.0 / 30.0)).abs() < 1e-6);
    assert!(p2.min_fps < p2.p1_low_fps && p2.p1_low_fps < p2.avg_fps);

    // `DemoPlayback::advance_clock` records real_ms when timedemo is active.
    let mut demo = DemoPlayback {
        timedemo: Some(TimedemoStats::new(Instant::now())),
        ..DemoPlayback::default()
    };
    demo.advance_clock(16.0, 1.0);
    demo.advance_clock(20.0, 1.0);
    let td = demo.timedemo.as_ref().expect("timedemo");
    assert_eq!(td.frames, 2);
    assert_eq!(td.frame_times_ms, vec![16.0, 20.0]);
}

#[test]
fn native_egw_demo_starts_and_propagates_native_profile_to_cgame() {
    use std::collections::BTreeMap;

    use etgold_net::{
        DEFAULT_MAX_REWIND_BACKUPS, DemoWriter, EntityState, InlineAreaMask, MAX_MSGLEN, MsgWriter,
        NATIVE_ENTITYNUM_NONE, PlayerState, ProtocolProfile, Snapshot, SvcOp, read_demo_messages,
        write_snapshot,
    };

    let native = ProtocolProfile::EtGoldNative;
    let mut configstrings = BTreeMap::new();
    configstrings.insert(
        0,
        r"\mapname\maps/ironvalley.egw\version\ETGold 0.1.0".to_owned(),
    );
    configstrings.insert(
        1,
        r"\sv_serverid\42\sv_fps\20\etgold_profile\native".to_owned(),
    );
    let mut baselines = BTreeMap::new();
    baselines.insert(
        5000,
        EntityState {
            number: 5000,
            e_type: 1,
            ..EntityState::default()
        },
    );
    let gs = Gamestate {
        server_command_sequence: 1,
        configstrings,
        baselines: baselines.clone(),
        client_num: 100,
        checksum_feed: 7,
    };

    let snap = Snapshot {
        server_time: 1000,
        message_num: 10,
        delta_num: -1,
        area_mask: InlineAreaMask::from_slice(&[0xff]),
        player_state: PlayerState {
            command_time: 1000,
            client_num: 100,
            ground_entity_num: NATIVE_ENTITYNUM_NONE,
            ..PlayerState::default()
        },
        entities: vec![EntityState {
            number: 5000,
            e_type: 1,
            ..EntityState::default()
        }],
        valid: true,
        ..Snapshot::default()
    };

    let mut w = MsgWriter::new(MAX_MSGLEN);
    w.set_bitstream();
    w.write_long(0).unwrap();
    write_snapshot(&mut w, &snap, None, &baselines, native).unwrap();
    w.write_byte(SvcOp::Eof as u8).unwrap();

    let mut writer = DemoWriter::new(Vec::new());
    writer.write_header(&gs, 0, 10, native).unwrap();
    writer.write_message(10, &w.into_bytes()).unwrap();
    let bytes = writer.finish().unwrap();

    let records = read_demo_messages(&bytes);
    let detected = DemoReader::detect_profile(&records);
    assert_eq!(detected, native);
    let reader = DemoReader::from_records(records, detected, DEFAULT_MAX_REWIND_BACKUPS).unwrap();

    let mut demo = DemoPlayback::default();
    let mut session = ClientGameSession::default();
    let cvars = CvarRegistry::new();
    let effects = demo
        .start(&mut session, &cvars, reader, "ironvalley_test", 1.0)
        .expect("start native demo");

    assert_eq!(
        demo.phase,
        DemoPhase::Loading {
            map: "ironvalley".to_owned(),
        }
    );
    assert_eq!(effects.load_map.as_deref(), Some("ironvalley"));
    assert!(session.cgame.state.server_etgold_native);
    assert_eq!(demo.reader.as_ref().unwrap().profile(), native);
}
