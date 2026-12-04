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
