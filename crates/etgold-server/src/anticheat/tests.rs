use std::sync::Arc;

use etgold_net::{EntityState, PlayerState};
use glam::Vec3;

use super::suspicion::angular_delta_degrees;
use super::*;
use crate::game_abi::HostCombatEvent;

#[test]
fn seeded_cheating_bot_is_flagged_with_clip_while_honest_player_is_not() {
    let mut tracker = SuspicionTracker::default();
    let mut demo = RollingDemoBuffer::new(200);
    let mut admin = AdminReviewState::new();

    for tick in 0..30 {
        demo.push_frame(ServerDemoFrame {
            server_time_ms: tick * 50,
            is_keyframe: tick % 20 == 0,
            players: Vec::new(),
            removed_players: Vec::new(),
            entities: Vec::new(),
            removed_entities: Vec::new(),
        });
    }

    tracker.update_visible_enemies(1, &[10], 100);
    for i in 0..20 {
        let t = 400 + i * 100;
        let newly_flagged = tracker.record_command(
            1,
            t,
            Vec3::new(0.0, (i as f32) * 4.0, 0.0),
            i % 2 == 0,
            (i % 4 == 0).then_some((10, false)),
            None,
        );
        assert!(!newly_flagged);
    }
    assert!(tracker.flagged_clients().is_empty());

    tracker.update_visible_enemies(2, &[10], 1000);
    let mut flagged_triggered = false;
    let _ = tracker.record_command(2, 1000, Vec3::ZERO, false, None, Some(11));
    for step in 0..3 {
        let t = 1025 + step * 50;
        let yaw = if step % 2 == 0 { 90.0 } else { 0.0 };
        if tracker.record_command(
            2,
            t,
            Vec3::new(0.0, yaw, 0.0),
            true,
            Some((10, true)),
            Some(12),
        ) {
            flagged_triggered = true;
            let clip = demo.capture_clip(2, "iron_valley", "suspicion threshold", 1000);
            assert!(!clip.frames.is_empty());
            admin.record_flag_with_clip(
                2,
                "CheaterBot",
                tracker.profile(2).unwrap().score,
                "automated suspicion flag",
                clip,
            );
        }
    }

    assert!(flagged_triggered);
    assert_eq!(tracker.flagged_clients().len(), 1);
    assert_eq!(tracker.flagged_clients()[0].0, 2);
    assert_eq!(admin.flagged_players().len(), 1);
    let clip_id = admin.flagged_players()[0].clip_ids[0];
    assert!(admin.clip(clip_id).is_some());
}

#[test]
fn angular_delta_handles_nan_inf_huge_and_wraparound_values() {
    assert_eq!(
        angular_delta_degrees(Vec3::new(f32::NAN, 0.0, 0.0), Vec3::ZERO),
        0.0
    );
    assert_eq!(
        angular_delta_degrees(Vec3::ZERO, Vec3::new(0.0, f32::INFINITY, 0.0)),
        0.0
    );
    assert_eq!(
        angular_delta_degrees(Vec3::ZERO, Vec3::new(0.0, f32::NEG_INFINITY, 0.0)),
        0.0
    );
    let huge = angular_delta_degrees(Vec3::ZERO, Vec3::new(0.0, 1.0e12, 0.0));
    assert!(huge.is_finite() && (0.0..=180.0).contains(&huge));
    let max_val = angular_delta_degrees(Vec3::ZERO, Vec3::new(0.0, f32::MAX, 0.0));
    assert!(max_val.is_finite() && (0.0..=180.0).contains(&max_val));
    assert!((angular_delta_degrees(Vec3::ZERO, Vec3::new(0.0, 190.0, 0.0)) - 170.0).abs() < 1e-4);
    assert!((angular_delta_degrees(Vec3::ZERO, Vec3::new(0.0, -190.0, 0.0)) - 170.0).abs() < 1e-4);
    assert!((angular_delta_degrees(Vec3::ZERO, Vec3::new(0.0, 180.0, 0.0)) - 180.0).abs() < 1e-4);
    assert!((angular_delta_degrees(Vec3::ZERO, Vec3::new(0.0, -180.0, 0.0)) - 180.0).abs() < 1e-4);
}

#[test]
fn angular_delta_applies_cos_pitch_spherical_scaling() {
    let flat = angular_delta_degrees(Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.0, 90.0, 0.0));
    assert!((flat - 90.0).abs() < 1e-3);

    let pitched = angular_delta_degrees(Vec3::new(60.0, 0.0, 0.0), Vec3::new(60.0, 90.0, 0.0));
    assert!((pitched - 45.0).abs() < 1e-3);

    let zenith = angular_delta_degrees(Vec3::new(85.0, 0.0, 0.0), Vec3::new(85.0, 90.0, 0.0));
    assert!(zenith < 10.0);

    assert_eq!(
        angular_delta_degrees(Vec3::new(f32::NAN, 0.0, 0.0), Vec3::ZERO),
        0.0
    );
}

#[test]
fn suspicion_decays_over_time_and_rate_limits_statistical_anomalies() {
    let mut tracker = SuspicionTracker::with_decay_rate(95.0, 1.0);
    tracker.update_visible_enemies(1, &[2], 0);
    let _ = tracker.record_command(1, 500, Vec3::ZERO, false, None, None);
    let _ = tracker.record_command(
        1,
        1000,
        Vec3::new(0.0, 90.0, 0.0),
        true,
        Some((2, false)),
        None,
    );
    let after_snap = tracker.score(1);
    assert!((after_snap - 14.0).abs() < 0.01);

    let _ = tracker.record_command(1, 11_000, Vec3::new(0.0, 92.0, 0.0), false, None, None);
    let after_decay = tracker.score(1);
    assert!((after_decay - 4.0).abs() < 0.05);

    let mut stat_tracker = SuspicionTracker::with_decay_rate(100.0, 0.0);
    stat_tracker.update_visible_enemies(3, &[4], 0);
    for i in 0..30 {
        let t = 2000 + i * 200;
        let _ = stat_tracker.record_command(3, t, Vec3::ZERO, true, Some((4, true)), None);
    }
    let stat_events_first: usize = stat_tracker
        .profile(3)
        .unwrap()
        .events
        .iter()
        .filter(|e| e.kind == SuspicionSignalKind::StatisticalAnomaly)
        .count();
    assert_eq!(stat_events_first, 1);

    let _ = stat_tracker.record_command(
        3,
        2000 + 30 * 200 + STAT_ANOMALY_COOLDOWN_MS + 1000,
        Vec3::ZERO,
        true,
        Some((4, false)),
        None,
    );
    let stat_events_after_body: usize = stat_tracker
        .profile(3)
        .unwrap()
        .events
        .iter()
        .filter(|e| e.kind == SuspicionSignalKind::StatisticalAnomaly)
        .count();
    assert_eq!(stat_events_after_body, 1);
}

#[test]
fn indirect_explosive_combat_events_do_not_trigger_reaction_or_snap_penalties() {
    let mut tracker = SuspicionTracker::default();
    tracker.update_visible_enemies(1, &[5, 2], 1000);
    let _ = tracker.record_command(1, 1000, Vec3::ZERO, false, None, None);

    let indirect_event = HostCombatEvent {
        attacker: 1,
        victim: 2,
        hit: true,
        headshot: false,
        indirect: true,
        damage: 120,
        time_ms: 1010,
    };
    let flagged =
        tracker.record_combat_event(&indirect_event, Some(Vec3::new(0.0, 90.0, 0.0)), None);
    assert!(!flagged);
    assert_eq!(tracker.score(1), 0.0);
    assert_eq!(tracker.profile(1).unwrap().shots_hit, 0);
}

#[test]
fn rolling_demo_buffer_enforces_byte_budget_delta_compression_and_arc_sharing() {
    let mut demo = RollingDemoBuffer::with_limits(500, 32 * 1024);
    let mut ps = PlayerState {
        client_num: 1,
        origin: Vec3::new(10.0, 20.0, 30.0),
        viewangles: Vec3::new(0.0, 45.0, 0.0),
        ..PlayerState::default()
    };
    let static_entities: Vec<EntityState> = (0..32)
        .map(|i| EntityState {
            number: i + 10,
            e_type: 1,
            ..EntityState::default()
        })
        .collect();

    for tick in 0..80 {
        ps.origin.x += 1.0;
        demo.record_snapshot(tick * 50, &[ps.clone()], &static_entities);
        assert!(
            demo.current_bytes() <= demo.max_bytes(),
            "buffer exceeded byte budget: {} > {}",
            demo.current_bytes(),
            demo.max_bytes()
        );
    }

    let clip = demo.capture_clip(1, "oasis", "test", 2000);
    assert!(!clip.frames.is_empty());
    assert!(clip.frames[0].is_keyframe);
    let delta_frame = clip
        .frames
        .iter()
        .find(|f| !f.is_keyframe)
        .expect("delta frame");
    assert!(delta_frame.entities.is_empty());
    assert_eq!(delta_frame.players.len(), 1);

    let delta_idx = clip.frames.iter().position(|f| !f.is_keyframe).unwrap();
    let (reconstructed_players, reconstructed_entities) =
        clip.reconstruct_frame_at(delta_idx).unwrap();
    assert_eq!(reconstructed_players.len(), 1);
    assert_eq!(reconstructed_entities.len(), 32);

    let clip2 = demo.capture_clip(1, "oasis", "second", 2000);
    assert!(Arc::ptr_eq(&clip.frames[0], &clip2.frames[0]));

    demo.set_enabled(false);
    let count_before = demo.len();
    demo.record_snapshot(99_000, &[ps], &static_entities);
    assert_eq!(demo.len(), count_before);
    demo.clear();
    assert!(demo.is_empty());
    assert_eq!(demo.current_bytes(), 0);
}

#[test]
fn admin_review_prunes_evicted_clip_ids_and_cleans_disconnecting_clients() {
    let mut demo = RollingDemoBuffer::new(16);
    demo.push_frame(ServerDemoFrame {
        server_time_ms: 100,
        is_keyframe: true,
        players: Vec::new(),
        removed_players: Vec::new(),
        entities: Vec::new(),
        removed_entities: Vec::new(),
    });

    let mut admin = AdminReviewState::new();
    let first_clip = demo.capture_clip(1, "oasis", "first", 1000);
    let first_id = admin.record_flag_with_clip(1, "Alpha", 50.0, "r0", first_clip);
    assert!(admin.clip(first_id).is_some());

    for i in 0..MAX_ADMIN_CLIPS {
        let clip = demo.capture_clip(2, "oasis", format!("clip {i}"), 1000);
        admin.record_flag_with_clip(2, "Bravo", 60.0, "report", clip);
    }
    assert!(admin.clip(first_id).is_none());
    let alpha = admin
        .flagged_players()
        .into_iter()
        .find(|e| e.client_num == 1)
        .expect("alpha still flagged");
    assert!(
        !alpha.clip_ids.contains(&first_id),
        "evicted clip_id must be pruned from FlaggedPlayerEntry"
    );

    admin.set_first_person_spectate(10, Some(1));
    admin.set_first_person_spectate(1, Some(2));
    admin.remove_client(1);
    assert!(admin.flagged_players().iter().all(|e| e.client_num != 1));
    assert_eq!(admin.spectate_target(10), None);
    assert_eq!(admin.spectate_target(1), None);
}

#[test]
fn scaled_votekick_threshold_scales_from_small_to_128_players() {
    assert_eq!(scaled_votekick_threshold(8), 5);
    assert_eq!(scaled_votekick_threshold(32), 18);
    assert_eq!(scaled_votekick_threshold(64), 23);
    assert_eq!(scaled_votekick_threshold(128), 40);

    assert_eq!(suspicion_scaled_votekick_threshold(64, 20.0), 23);
    assert!(suspicion_scaled_votekick_threshold(64, 90.0) < 23);
    assert!(suspicion_scaled_votekick_threshold(64, 100.0) >= 17);
    assert_eq!(suspicion_scaled_votekick_threshold(128, 100.0), 30);
}

#[test]
fn admin_spectate_assignment_prevents_self_spectate() {
    let mut admin = AdminReviewState::new();
    admin.set_first_person_spectate(0, Some(0));
    assert_eq!(admin.spectate_target(0), None);
    admin.set_first_person_spectate(0, Some(5));
    assert_eq!(admin.spectate_target(0), Some(5));
    admin.set_first_person_spectate(0, None);
    assert_eq!(admin.spectate_target(0), None);
}
