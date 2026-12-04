use etgold_net::far_noise::{FarNoise, FarNoiseKind};

use super::model::*;
use crate::audio::channels::NO_MUFFLE_CUTOFF_HZ;

#[test]
fn far_gain_is_flat_near_then_rolls_off_to_silence_at_range() {
    let g = |d| far_distance_gain(d, 3_000.0, 16_000.0);
    assert_eq!(g(0.0), 1.0);
    assert_eq!(g(3_000.0), 1.0);
    // Monotonic falloff with a sensible level a few km out.
    let mut prev = 1.0;
    for d in [
        4_000.0, 6_000.0, 8_000.0, 10_000.0, 12_000.0, 14_000.0, 15_900.0,
    ] {
        let cur = g(d);
        assert!(cur < prev, "gain must fall at {d}");
        prev = cur;
    }
    assert!(g(6_000.0) > 0.5);
    assert_eq!(g(16_000.0), 0.0);
    assert_eq!(g(f32::NAN), 0.0);
}

#[test]
fn far_sounds_get_duller_with_distance_and_occlusion() {
    let near = far_cutoff_hz(3_500.0, 3_000.0, 16_000.0, false);
    let far = far_cutoff_hz(15_000.0, 3_000.0, 16_000.0, false);
    assert!(near > 4_000.0 && (120.0..800.0).contains(&far));
    assert!(near < NO_MUFFLE_CUTOFF_HZ);
    let hidden = far_cutoff_hz(500.0, 3_000.0, 16_000.0, true);
    assert!(hidden <= OCCLUDED_CUTOFF_HZ);
}

#[test]
fn sound_arrives_after_its_flight_time() {
    assert_eq!(propagation_delay_secs(0.0), 0.0);
    let d = propagation_delay_secs(SPEED_OF_SOUND_UPS / 2.0);
    assert!((d - 0.5).abs() < 1e-4);
    assert_eq!(propagation_delay_secs(1.0e6), MAX_PROPAGATION_DELAY_SECS);
}

#[test]
fn snapshot_covered_sounds_are_not_doubled() {
    use FarNoiseKind::*;
    // A visible shooter inside the stock echo window is already heard.
    assert!(covered_by_snapshot(Gunfire, 2_000.0, SourceView::Player));
    assert!(!covered_by_snapshot(Gunfire, 5_000.0, SourceView::Player));
    // A hidden (LOS-culled) shooter is only heard through the far layer, even close by.
    assert!(!covered_by_snapshot(Gunfire, 600.0, SourceView::Hidden));
    // Explosion temp events reach the client within the stock far distance.
    assert!(covered_by_snapshot(Explosion, 7_000.0, SourceView::Hidden));
    assert!(!covered_by_snapshot(Explosion, 9_000.0, SourceView::Hidden));
    assert!(covered_by_snapshot(Cannon, 1_000.0, SourceView::Vehicle));
    assert!(!covered_by_snapshot(Cannon, 1_000.0, SourceView::Hidden));
}

#[test]
fn far_engine_hands_over_from_the_near_loop() {
    // In the snapshot: silent where the near loop is loud, rising as it fades out.
    assert_eq!(far_engine_gain(500.0, 15, true), 0.0);
    let mid = far_engine_gain(1_500.0, 15, true);
    let edge = far_engine_gain(ENGINE_HANDOVER_END, 15, true);
    assert!(mid > 0.0 && edge > mid);
    // Hidden behind a hill: the far layer carries it at any distance.
    assert!(far_engine_gain(500.0, 15, false) > edge);
    // Idle engines are quieter than flat-out ones; far beyond range is silent.
    assert!(far_engine_gain(3_000.0, 0, false) < far_engine_gain(3_000.0, 15, false));
    assert_eq!(far_engine_gain(FAR_ENGINE_RANGE, 15, false), 0.0);
    assert!(far_engine_speed(15) > far_engine_speed(0));
    assert!(far_engine_cutoff_hz(500.0, true) <= OCCLUDED_CUTOFF_HZ);
}

#[test]
fn stock_far_samples_by_weapon() {
    assert_eq!(
        far_gunfire_sample(8),
        Some("sound/weapons/thompson/thompson_far.wav")
    );
    assert_eq!(
        far_gunfire_sample(30),
        Some("sound/weapons/mg42/mg42_far.wav")
    );
    assert_eq!(far_gunfire_sample(5), None);
    assert_eq!(
        far_gunfire_sample(99),
        Some("sound/weapons/mp40/mp40_far.wav")
    );
    assert_eq!(
        far_explosion_sample(15, true),
        "sound/weapons/dynamite/dynamite_expl_far.wav"
    );
    assert_eq!(
        far_explosion_sample(0, true),
        "sound/weapons/artillery/artillery_expl_far.wav"
    );
    let cannon = FarNoise {
        kind: FarNoiseKind::Cannon,
        origin: glam::Vec3::ZERO,
        intensity: 1,
        source: Some(640),
        weapon: 0,
        vehicle_def_wire_id: 0,
    };
    assert_eq!(oneshot_sample(&cannon), Some(FAR_CANNON_SAMPLE));
    assert!(oneshot_level(FarNoiseKind::Explosion, 1) > oneshot_level(FarNoiseKind::Gunfire, 3));
}

#[test]
fn bursts_spread_over_the_server_window() {
    assert_eq!(burst_offsets(1), vec![0.0]);
    let four = burst_offsets(4);
    assert_eq!(four.len(), 4);
    assert!((four[1] - GUNFIRE_WINDOW_SECS / 4.0).abs() < 1e-6);
    assert_eq!(burst_offsets(15).len(), usize::from(MAX_SHOTS_PER_CUE));
    assert_eq!(burst_offsets(0).len(), 1);
}

#[test]
fn far_engines_glide_to_sparse_positions_and_snap_on_teleport() {
    let a = glam::Vec3::ZERO;
    let b = glam::Vec3::new(256.0, 0.0, 0.0);
    let step = glide_toward(a, b, 0.1, 1.5);
    assert!(step.x > 0.0 && step.x < 256.0);
    let far = glam::Vec3::new(9_000.0, 0.0, 0.0);
    assert_eq!(glide_toward(a, far, 0.1, 1.5), far);
}
