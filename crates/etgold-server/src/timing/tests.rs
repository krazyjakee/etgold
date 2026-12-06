use etgold_net::UserCmd;

use super::{
    ClientTimingGuard, CommandTimingVerdict, MAX_ANTILAG_REWIND_MS, MAX_COMMANDS_PER_SECOND,
    MAX_SINGLE_CMD_MSEC, NATIVE_PMOVE_MSEC, NATIVE_SV_FPS,
};

fn cmd_at(server_time: i32) -> UserCmd {
    UserCmd {
        server_time,
        ..UserCmd::default()
    }
}

#[test]
fn native_pmove_config_forces_125hz_fixed_physics() {
    let cfg = ClientTimingGuard::native_pmove_config();
    assert_eq!(NATIVE_SV_FPS, 20);
    assert!(cfg.pmove_fixed);
    assert_eq!(cfg.pmove_msec, NATIVE_PMOVE_MSEC);
    assert_eq!(cfg.pmove_msec, 8);
}

#[test]
fn honest_125hz_client_is_accepted_smoothly() {
    let mut guard = ClientTimingGuard::new(1_000);
    let mut last_effective = 1_000;

    // Simulate 2 seconds of honest 125 Hz input (250 commands, 8 ms apart) delivered on 20 Hz
    // (50 ms) server frames.
    for i in 1..=250_i32 {
        let cmd_time = 1_000 + i * NATIVE_PMOVE_MSEC;
        // Quantize server receipt time to 50 ms (20 Hz) server frames.
        let frame_server_time = 1_000 + ((cmd_time - 1_000 + 49) / 50) * 50;
        let verdict = guard.validate_usercmd(&cmd_at(cmd_time), frame_server_time);
        match verdict {
            CommandTimingVerdict::Accept {
                effective_server_time,
                clamped_delta_ms,
            } => {
                assert!(effective_server_time >= last_effective);
                if i > 1 {
                    assert_eq!(clamped_delta_ms, NATIVE_PMOVE_MSEC);
                }
                last_effective = effective_server_time;
            }
            other => panic!("honest 125 Hz command {i} rejected: {other:?}"),
        }
    }
}

#[test]
fn speedhack_running_2x_real_time_triggers_drop_violation() {
    let mut guard = ClientTimingGuard::new(1_000);
    let mut dropped_reason: Option<String> = None;

    // Client claims 16 ms per 8 ms of real server time (2x speedhack) at a normal 125 cmds/s.
    for i in 1..=100_i32 {
        let real_server_time = 1_000 + i * 8;
        let claimed_cmd_time = 1_000 + i * 16;
        if let CommandTimingVerdict::DropViolation(reason) =
            guard.validate_usercmd(&cmd_at(claimed_cmd_time), real_server_time)
        {
            dropped_reason = Some(reason);
            break;
        }
    }

    let reason = dropped_reason.expect("2x speedhack must trigger DropViolation");
    assert!(
        reason.contains("speedhack"),
        "unexpected drop reason: {reason}"
    );
}

#[test]
fn post_stall_burst_is_smoothed_by_antiwarp() {
    let mut guard = ClientTimingGuard::new(1_000);

    // Normal warmup up to t = 1200 ms.
    for i in 1..=25_i32 {
        let t = 1_000 + i * 8;
        let v = guard.validate_usercmd(&cmd_at(t), t);
        assert!(matches!(v, CommandTimingVerdict::Accept { .. }));
    }

    // Client stalls for 600 ms (no commands until server_time = 1800), then dumps a burst of
    // 30 buffered commands (20 ms each = 600 ms total) in a single server frame.
    let mut total_accepted_delta = 0_i32;
    let mut throttled_count = 0_usize;
    for step in 1..=30_i32 {
        let cmd_time = 1_200 + step * 20;
        match guard.validate_usercmd(&cmd_at(cmd_time), 1_800) {
            CommandTimingVerdict::Accept {
                clamped_delta_ms, ..
            } => {
                assert!(clamped_delta_ms <= MAX_SINGLE_CMD_MSEC);
                total_accepted_delta += clamped_delta_ms;
            }
            CommandTimingVerdict::RateLimited => {
                throttled_count += 1;
            }
            CommandTimingVerdict::DropViolation(reason) => {
                panic!("honest post-stall burst should be smoothed, not dropped: {reason}");
            }
        }
    }

    // Antiwarp must smooth the 600 ms stall burst to a bounded frame budget rather than
    // allowing an instant 600 ms warp.
    assert!(
        total_accepted_delta > 0 && total_accepted_delta <= 100,
        "total_accepted_delta was {total_accepted_delta}"
    );
    assert!(
        throttled_count > 0,
        "excess post-stall commands must be throttled"
    );
}

#[test]
fn command_rate_flooding_triggers_drop_violation() {
    let mut guard = ClientTimingGuard::new(5_000);
    let mut saw_rate_limit = false;
    let mut dropped_reason: Option<String> = None;

    // Flood 3000 commands within a 300 ms span (10000 cmds/s >> MAX_COMMANDS_PER_SECOND).
    for i in 1..=3_000_i32 {
        let t = 5_000 + i / 10;
        match guard.validate_usercmd(&cmd_at(t), t) {
            CommandTimingVerdict::Accept { .. } => {}
            CommandTimingVerdict::RateLimited => {
                saw_rate_limit = true;
            }
            CommandTimingVerdict::DropViolation(reason) => {
                dropped_reason = Some(reason);
                break;
            }
        }
    }

    assert!(
        saw_rate_limit,
        "flood should first hit soft RateLimited above {MAX_COMMANDS_PER_SECOND} cmds/s"
    );
    let reason = dropped_reason.expect("sustained command flood must trigger DropViolation");
    assert!(
        reason.contains("flood"),
        "unexpected flood drop reason: {reason}"
    );
}

#[test]
fn high_fps_client_catching_up_after_a_stall_is_not_dropped() {
    // `com_maxfps 333` (3 ms cmds) for 2 s, then a 400 ms stall (map load / hitch) whose
    // cmds all arrive in one server frame, then normal play again.
    let mut guard = ClientTimingGuard::new(1_000);
    let mut t = 1_000;
    let deliver = |guard: &mut ClientTimingGuard, cmd_time: i32, recv: i32| {
        let verdict = guard.validate_usercmd(&cmd_at(cmd_time), recv);
        assert!(
            !matches!(verdict, CommandTimingVerdict::DropViolation(_)),
            "honest cmd at {cmd_time} (received {recv}) dropped: {verdict:?}"
        );
    };
    while t < 3_000 {
        t += 3;
        deliver(&mut guard, t, t - t % 50 + 50);
    }
    let recv = t + 400;
    while t < recv {
        t += 3;
        deliver(&mut guard, t, recv);
    }
    while t < 5_000 {
        t += 3;
        deliver(&mut guard, t, t - t % 50 + 50);
    }
}

#[test]
fn antilag_rewind_is_strictly_capped() {
    assert_eq!(ClientTimingGuard::clamp_antilag_rewind_ms(-50), 0);
    assert_eq!(ClientTimingGuard::clamp_antilag_rewind_ms(0), 0);
    assert_eq!(ClientTimingGuard::clamp_antilag_rewind_ms(120), 120);
    assert_eq!(
        ClientTimingGuard::clamp_antilag_rewind_ms(MAX_ANTILAG_REWIND_MS),
        MAX_ANTILAG_REWIND_MS
    );
    assert_eq!(
        ClientTimingGuard::clamp_antilag_rewind_ms(1_000),
        MAX_ANTILAG_REWIND_MS
    );
    assert_eq!(
        ClientTimingGuard::clamp_antilag_rewind_ms(i32::MAX),
        MAX_ANTILAG_REWIND_MS
    );
}

#[test]
fn invalid_usercmd_fields_trigger_drop_violation() {
    let mut guard = ClientTimingGuard::new(1_000);

    assert!(matches!(
        guard.validate_usercmd(&cmd_at(-1), 1_000),
        CommandTimingVerdict::DropViolation(_)
    ));

    let mut bad_angles = cmd_at(1_008);
    bad_angles.angles = [100_000, 0, 0];
    assert!(matches!(
        guard.validate_usercmd(&bad_angles, 1_008),
        CommandTimingVerdict::DropViolation(_)
    ));

    let mut bad_dt = cmd_at(1_016);
    bad_dt.double_tap = 9;
    assert!(matches!(
        guard.validate_usercmd(&bad_dt, 1_016),
        CommandTimingVerdict::DropViolation(_)
    ));
}

#[test]
fn late_joiner_on_running_map_with_near_zero_cmd_is_not_kicked() {
    // Server has been running for 60 seconds (> MAX_INITIAL_CLOCK_SKEW_MS = 5 s).
    let mut guard = ClientTimingGuard::new(0);
    guard.reset_for_active(60_000);

    // Pre-snapshot usercmd arrives near 0 while level_time_ms is 60_000.
    let v1 = guard.validate_usercmd(&cmd_at(16), 60_000);
    assert!(
        matches!(v1, CommandTimingVerdict::Accept { .. }),
        "late-joiner near-zero pre-snapshot cmd must not be kicked: {v1:?}"
    );
    let v2 = guard.validate_usercmd(&cmd_at(24), 60_008);
    assert!(matches!(v2, CommandTimingVerdict::Accept { .. }));

    // Client receives its first snapshot and snaps usercmd.server_time to level_time_ms.
    let v3 = guard.validate_usercmd(&cmd_at(60_050), 60_050);
    assert!(
        matches!(
            v3,
            CommandTimingVerdict::Accept {
                effective_server_time: 60_050,
                ..
            }
        ),
        "late-joiner first-snapshot resync must succeed: {v3:?}"
    );

    // Subsequent normal 8 ms commands run cleanly without drift errors.
    for i in 1..=20_i32 {
        let t = 60_050 + i * 8;
        assert!(matches!(
            guard.validate_usercmd(&cmd_at(t), t),
            CommandTimingVerdict::Accept { .. }
        ));
    }

    // Far-future initial timestamp still triggers DropViolation.
    let mut future_guard = ClientTimingGuard::new(0);
    future_guard.calibrate(60_000);
    assert!(matches!(
        future_guard.validate_usercmd(&cmd_at(80_000), 60_000),
        CommandTimingVerdict::DropViolation(_)
    ));
}

#[test]
fn post_load_client_converging_from_behind_is_not_kicked() {
    // Replays a real drop (2026-12-04): the client received the gamestate 25.6 s into the
    // map, then spent ~14 s downloading the pack and loading. Its primed usercmds carry the
    // frozen gamestate time, so the guard calibrates ~13.65 s behind at level time 39,250.
    let mut guard = ClientTimingGuard::new(0);
    guard.reset_for_active(39_250);
    assert!(matches!(
        guard.validate_usercmd(&cmd_at(25_600), 39_250),
        CommandTimingVerdict::Accept { .. }
    ));

    // 700 ms later its first active snapshot is still ~7 s stale: measured -6,950 ms, which
    // the old one-shot resync (needs |offset| <= 500) judged "6,700 ms ahead" and kicked.
    let v = guard.validate_usercmd(&cmd_at(33_000), 39_950);
    assert!(
        matches!(v, CommandTimingVerdict::Accept { .. }),
        "stale-but-converging post-load client kicked: {v:?}"
    );

    // The next snapshots reset its clock to ~600 ms behind, then it converges.
    let mut t_server = 40_000;
    let mut lag = 600;
    while lag > 40 {
        let v = guard.validate_usercmd(&cmd_at(t_server - lag), t_server);
        assert!(
            !matches!(v, CommandTimingVerdict::DropViolation(_)),
            "converging post-load client kicked at lag {lag}: {v:?}"
        );
        t_server += 16;
        lag -= 20;
    }
    for i in 1..=50_i32 {
        let t = t_server + i * 8;
        assert!(!matches!(
            guard.validate_usercmd(&cmd_at(t - 40), t),
            CommandTimingVerdict::DropViolation(_)
        ));
    }

    // A settled client that then runs far ahead of the server clock is still caught.
    let t = t_server + 1_000;
    assert!(matches!(
        guard.validate_usercmd(&cmd_at(t + 2_000), t),
        CommandTimingVerdict::DropViolation(_)
    ));
}

#[test]
fn post_stall_antiwarp_reconverges_without_permanent_lag_offset() {
    let mut guard = ClientTimingGuard::new(1_000);
    for i in 1..=25_i32 {
        let t = 1_000 + i * 8;
        assert!(matches!(
            guard.validate_usercmd(&cmd_at(t), t),
            CommandTimingVerdict::Accept { .. }
        ));
    }

    // 600 ms stall followed by 30 buffered 20 ms commands in one frame -> exhausts budget.
    let mut saw_rate_limited = false;
    for step in 1..=30_i32 {
        if matches!(
            guard.validate_usercmd(&cmd_at(1_200 + step * 20), 1_800),
            CommandTimingVerdict::RateLimited
        ) {
            saw_rate_limited = true;
        }
    }
    assert!(saw_rate_limited);
    let lagged = guard.last_effective_server_time().unwrap_or(0);
    assert!(
        lagged < 1_800,
        "antiwarp should lag immediately after stall"
    );

    // Resume normal 20 Hz (50 ms) commands; effective_server_time must smoothly re-converge
    // to level_time_ms without locking in a permanent 500 ms lag offset.
    let mut last_eff = lagged;
    for frame in 1..=40_i32 {
        let t = 1_800 + frame * 50;
        match guard.validate_usercmd(&cmd_at(t), t) {
            CommandTimingVerdict::Accept {
                effective_server_time,
                clamped_delta_ms,
            } => {
                assert!(clamped_delta_ms <= MAX_SINGLE_CMD_MSEC);
                assert!(effective_server_time > last_eff);
                last_eff = effective_server_time;
            }
            other => panic!("post-stall recovery frame {frame} failed: {other:?}"),
        }
    }
    assert_eq!(
        last_eff,
        1_800 + 40 * 50,
        "effective_server_time must fully re-converge to server time"
    );
}

#[test]
fn single_post_hitch_command_stays_synced_to_client_clock_while_clamping_delta() {
    let mut guard = ClientTimingGuard::new(1_000);
    for i in 1..=25_i32 {
        let t = 1_000 + i * 8;
        assert!(matches!(
            guard.validate_usercmd(&cmd_at(t), t),
            CommandTimingVerdict::Accept { .. }
        ));
    }

    // Client freezes for 900 ms and resumes with one up-to-date command at t = 2100.
    match guard.validate_usercmd(&cmd_at(2_100), 2_100) {
        CommandTimingVerdict::Accept {
            effective_server_time,
            clamped_delta_ms,
        } => {
            assert_eq!(effective_server_time, 2_100);
            assert!(
                clamped_delta_ms > 0 && clamped_delta_ms <= 100,
                "clamped_delta_ms was {clamped_delta_ms}"
            );
        }
        other => panic!("single post-hitch command should be accepted: {other:?}"),
    }
}

#[test]
fn crystal_drift_200ppm_over_45_min_tolerated_while_speedhack_caught() {
    // 45 minutes = 2,700,000 ms; +200 ppm crystal drift accumulates +540 ms (> 500 ms static
    // limit), which must NOT kick thanks to the bounded ±500 ppm low-pass filter.
    let mut honest = ClientTimingGuard::new(1_000);
    let total_frames = 45 * 60 * 20; // 54,000 frames at 20 Hz (50 ms/frame).
    for frame in 1..=total_frames {
        let real_t = 1_000 + frame * 50;
        // +200 ppm => +1 ms every 5,000 ms (100 frames).
        let drift_ms = (frame * 50) / 5_000;
        let cmd_t = real_t + drift_ms;
        let verdict = honest.validate_usercmd(&cmd_at(cmd_t), real_t);
        assert!(
            !matches!(verdict, CommandTimingVerdict::DropViolation(_)),
            "legitimate +200 ppm crystal drift kicked at frame {frame}: {verdict:?}"
        );
    }

    // Sustained +2000 ppm (+0.2%, well above ±500 ppm filter clamp) speedhack MUST still drop.
    let mut cheater = ClientTimingGuard::new(1_000);
    let mut kicked = false;
    for frame in 1..=12_000_i32 {
        let real_t = 1_000 + frame * 50;
        // +2000 ppm => +1 ms every 500 ms (10 frames).
        let cheat_ms = (frame * 50) / 500;
        let cmd_t = real_t + cheat_ms;
        if let CommandTimingVerdict::DropViolation(reason) =
            cheater.validate_usercmd(&cmd_at(cmd_t), real_t)
        {
            assert!(reason.contains("speedhack"), "unexpected reason: {reason}");
            kicked = true;
            break;
        }
    }
    assert!(kicked, "sustained >500 ppm speedhack must be caught");
}

#[test]
fn i32_wraparound_in_rate_window_and_deltas_stays_safe() {
    let start = i32::MAX - 500;
    let mut guard = ClientTimingGuard::new(start);

    // Advance 200 frames of 10 ms crossing i32::MAX -> i32::MIN smoothly.
    for step in 1..=200_i32 {
        let t = start.wrapping_add(step * 10);
        let verdict = guard.validate_usercmd(&cmd_at(t), t);
        assert!(
            matches!(verdict, CommandTimingVerdict::Accept { .. }),
            "wraparound step {step} (t={t}) rejected: {verdict:?}"
        );
    }
    // Sliding 1-second window must have pruned entries across the wrap boundary.
    assert!(
        guard.commands_in_window() <= 105,
        "stale pre-wrap entries were not pruned: {}",
        guard.commands_in_window()
    );
}

#[test]
fn classic_mode_enforces_fields_and_flood_without_rewriting_clock() {
    let mut guard = ClientTimingGuard::new(50_000);

    // Valid command with Classic-controlled timestamp far from level_time is accepted verbatim.
    let verdict = guard.validate_usercmd_classic(&cmd_at(123), 50_000);
    assert_eq!(
        verdict,
        CommandTimingVerdict::Accept {
            effective_server_time: 123,
            clamped_delta_ms: 0,
        }
    );

    // Out-of-range wire fields are rejected in Classic mode.
    let mut bad_angles = cmd_at(130);
    bad_angles.angles = [0, 99_999, 0];
    assert!(matches!(
        guard.validate_usercmd_classic(&bad_angles, 50_010),
        CommandTimingVerdict::DropViolation(_)
    ));
    let mut bad_dt = cmd_at(140);
    bad_dt.double_tap = 8;
    assert!(matches!(
        guard.validate_usercmd_classic(&bad_dt, 50_020),
        CommandTimingVerdict::DropViolation(_)
    ));

    // Command flood in Classic mode hits RateLimited then DropViolation.
    let mut saw_rate_limit = false;
    let mut saw_drop = false;
    for i in 0..2_000_i32 {
        let t = 60_000 + i / 20;
        match guard.validate_usercmd_classic(&cmd_at(t), t) {
            CommandTimingVerdict::Accept { .. } => {}
            CommandTimingVerdict::RateLimited => saw_rate_limit = true,
            CommandTimingVerdict::DropViolation(reason) => {
                assert!(reason.contains("flood"));
                saw_drop = true;
                break;
            }
        }
    }
    assert!(saw_rate_limit && saw_drop);
}
