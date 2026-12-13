use etgold_physics::bg_classes::{
    WP_GPG40, WP_KAR98, WP_KNIFE, WP_LUGER, WP_MP40, WP_PANZERFAUST, WP_STEN,
};
use glam::Vec3;

use super::*;
use crate::bots::locomotion::{BotDifficulty, BotMoveSkill};
use crate::bots::perception::{BotPosture, PerceivedTarget};

fn sample_target(dist: f32, visible: bool) -> PerceivedTarget {
    PerceivedTarget {
        entity_id: 4,
        last_known_pos: Vec3::new(dist, 0.0, 0.0),
        velocity: Vec3::ZERO,
        posture: BotPosture::Standing,
        is_vehicle: false,
        is_shielded: false,
        currently_visible: visible,
        last_seen_ms: 2_000,
        first_seen_ms: 1_000,
        distance: dist,
        threat_score: 1.0,
    }
}

#[test]
fn difficulty_scales_aim_slew_reaction_and_never_snaps_instantaneously() {
    let easy_p = DifficultyCombatProfile::for_difficulty(BotDifficulty::Easy);
    let insane_p = DifficultyCombatProfile::for_difficulty(BotDifficulty::Insane);
    assert!(insane_p.reaction_delay_ms < easy_p.reaction_delay_ms);
    assert!(insane_p.max_slew_deg_per_sec > easy_p.max_slew_deg_per_sec);
    assert!(insane_p.tracking_error_deg < easy_p.tracking_error_deg);

    // Target is 90 degrees to the left (+Y); a single 50ms tick must NOT snap immediately.
    let mut aim = BotAimController::new();
    let target = PerceivedTarget {
        last_known_pos: Vec3::new(0.0, 400.0, 0.0),
        ..sample_target(400.0, true)
    };
    let step = aim.update(
        2_000,
        50,
        Vec3::new(0.0, 0.0, 48.0),
        Vec3::ZERO,
        Vec3::ZERO,
        WP_MP40 as u8,
        0.0,
        0,
        &target,
        BotDifficulty::Hard,
        &[],
        false,
    );
    assert!(
        step.aim_angles.y > 0.0 && step.aim_angles.y < 30.0,
        "aim must slew smoothly without snapping: yaw={}",
        step.aim_angles.y
    );
}

#[test]
fn heat_feathering_splash_ff_waterproof_and_engineer_charge_conservation() {
    // 1. Heat feathering on Sten (`WP_STEN`) pauses at >= 0.80 and resumes at <= 0.45.
    let mut aim = BotAimController::new();
    let target = sample_target(400.0, true);
    let hot = aim.update(
        2_000,
        50,
        Vec3::new(0.0, 0.0, 48.0),
        Vec3::ZERO,
        Vec3::ZERO,
        WP_STEN as u8,
        0.85,
        0,
        &target,
        BotDifficulty::Insane,
        &[],
        false,
    );
    assert!(aim.is_overheat_cooling());
    assert!(!hot.fired);

    let cooled = aim.update(
        2_050,
        50,
        Vec3::new(0.0, 0.0, 48.0),
        Vec3::ZERO,
        Vec3::ZERO,
        WP_STEN as u8,
        0.40,
        0,
        &target,
        BotDifficulty::Insane,
        &[],
        false,
    );
    assert!(!aim.is_overheat_cooling());
    assert!(cooled.fired);

    // 2. Friendly-fire blocks shot when ally stands in line of fire and g_friendlyfire = 1.
    let blocked_ff = aim.update(
        2_100,
        50,
        Vec3::new(0.0, 0.0, 48.0),
        Vec3::ZERO,
        Vec3::ZERO,
        WP_MP40 as u8,
        0.0,
        0,
        &target,
        BotDifficulty::Insane,
        &[Vec3::new(200.0, 0.0, 0.0)],
        true,
    );
    assert!(!blocked_ff.fired);

    // 3. Weapon selection: self-splash safety, spawn-shield safety, waterproof switch,
    //    Engineer charge conservation, and empty-clip pistol switch.
    let inv = [
        OwnedWeaponAmmo {
            weapon_id: WP_PANZERFAUST as u8,
            clip: 1,
            reserve: 3,
        },
        OwnedWeaponAmmo {
            weapon_id: WP_GPG40 as u8,
            clip: 1,
            reserve: 4,
        },
        OwnedWeaponAmmo {
            weapon_id: WP_MP40 as u8,
            clip: 0,
            reserve: 60,
        },
        OwnedWeaponAmmo {
            weapon_id: WP_LUGER as u8,
            clip: 8,
            reserve: 24,
        },
        OwnedWeaponAmmo {
            weapon_id: WP_KNIFE as u8,
            clip: 1,
            reserve: 0,
        },
    ];

    // Close range (< 256u) mid-duel with empty MP40 clip: avoids Panzer/GPG40 splash and
    // switches to loaded Luger sidearm.
    let pick_close = select_best_weapon(
        &inv,
        &WeaponSelectContext {
            target_distance: 180.0,
            target_is_vehicle: false,
            target_is_shielded: false,
            water_level: 0,
            current_weapon: WP_MP40 as u8,
            in_mid_duel: true,
            disable_rifle_nade: false,
            is_deployed_heavy: false,
        },
    );
    assert_eq!(pick_close, Some(WP_LUGER as u8));

    // Shielded target at 600u: refuses to waste Panzerfaust/GPG40.
    let pick_shielded = select_best_weapon(
        &inv,
        &WeaponSelectContext {
            target_distance: 600.0,
            target_is_vehicle: false,
            target_is_shielded: true,
            water_level: 0,
            current_weapon: WP_LUGER as u8,
            in_mid_duel: false,
            disable_rifle_nade: false,
            is_deployed_heavy: false,
        },
    );
    assert_ne!(pick_shielded, Some(WP_PANZERFAUST as u8));
    assert_ne!(pick_shielded, Some(WP_GPG40 as u8));

    // Engineer conserving charge suppresses GPG40 rifle grenade.
    let eng_inv = [
        OwnedWeaponAmmo {
            weapon_id: WP_GPG40 as u8,
            clip: 1,
            reserve: 4,
        },
        OwnedWeaponAmmo {
            weapon_id: WP_KAR98 as u8,
            clip: 10,
            reserve: 40,
        },
    ];
    let pick_eng = select_best_weapon(
        &eng_inv,
        &WeaponSelectContext {
            target_distance: 800.0,
            target_is_vehicle: false,
            target_is_shielded: false,
            water_level: 0,
            current_weapon: WP_KAR98 as u8,
            in_mid_duel: false,
            disable_rifle_nade: true,
            is_deployed_heavy: false,
        },
    );
    assert_eq!(pick_eng, Some(WP_KAR98 as u8));

    // Fully submerged (`water_level == 3`): switches to waterproof knife.
    let pick_underwater = select_best_weapon(
        &inv,
        &WeaponSelectContext {
            target_distance: 80.0,
            target_is_vehicle: false,
            target_is_shielded: false,
            water_level: 3,
            current_weapon: WP_MP40 as u8,
            in_mid_duel: true,
            disable_rifle_nade: false,
            is_deployed_heavy: false,
        },
    );
    assert_eq!(pick_underwater, Some(WP_KNIFE as u8));
}

#[test]
fn combat_movement_sprint_strafes_and_suppresses_when_reviving_or_deployed() {
    let active = compute_combat_movement(
        1_000,
        100,
        false,
        12_000,
        450.0,
        BotDifficulty::Hard,
        CombatMovementSuppress::default(),
    );
    assert_ne!(active.right_move, 0);
    assert!(active.sprint);

    // Suppressed while reviving, zoomed, deployed on MG42/mortar, on ladder, or swimming.
    let suppressed = compute_combat_movement(
        1_000,
        100,
        false,
        12_000,
        450.0,
        BotDifficulty::Insane,
        CombatMovementSuppress {
            reviving: true,
            ..Default::default()
        },
    );
    assert_eq!(suppressed.right_move, 0);
    assert!(!suppressed.sprint);

    // Low health triggers cover retreat.
    let hurt = compute_combat_movement(
        1_000,
        25,
        false,
        12_000,
        450.0,
        BotDifficulty::Hard,
        CombatMovementSuppress::default(),
    );
    assert!(hurt.retreat_to_cover);
    assert!(hurt.forward_move < 0);
}

#[test]
fn all_seven_difficulty_tiers_form_smooth_monotonic_combat_curves() {
    let profiles: Vec<DifficultyCombatProfile> = BotDifficulty::ALL
        .iter()
        .map(|&d| DifficultyCombatProfile::for_difficulty(d))
        .collect();
    assert_eq!(profiles.len(), 7);
    for pair in profiles.windows(2) {
        assert!(pair[1].reaction_delay_ms < pair[0].reaction_delay_ms);
        assert!(pair[1].max_slew_deg_per_sec > pair[0].max_slew_deg_per_sec);
        assert!(pair[1].spring_stiffness > pair[0].spring_stiffness);
        assert!(pair[1].damping_ratio < pair[0].damping_ratio);
        assert!(pair[1].tracking_error_deg < pair[0].tracking_error_deg);
        assert!(pair[1].spread_error_deg < pair[0].spread_error_deg);
        assert!(pair[1].headshot_bias > pair[0].headshot_bias);
        assert!(pair[1].ballistic_lead_accuracy > pair[0].ballistic_lead_accuracy);
        assert!(pair[1].burst_fire_ms > pair[0].burst_fire_ms);
        assert!(pair[1].burst_pause_ms < pair[0].burst_pause_ms);
        assert!(pair[1].snipe_delay_ms < pair[0].snipe_delay_ms);
    }
}

#[test]
fn moveskill_0_to_4_independently_controls_strafing_crouch_dodge_and_sprint_jump() {
    let sup = CombatMovementSuppress::default();

    // Moveskill 0: stationary, no strafing.
    let m0 =
        compute_combat_movement_with_skill(100, 100, false, 12_000, 450.0, BotMoveSkill::None, sup);
    assert_eq!(m0.right_move, 0);
    assert!(!m0.sprint);

    // Moveskill 1: basic strafing at reduced speed, no crouch-dodge or sprint.
    let m1 = compute_combat_movement_with_skill(
        100,
        100,
        false,
        12_000,
        450.0,
        BotMoveSkill::Basic,
        sup,
    );
    assert!(m1.right_move.abs() > 0 && m1.right_move.abs() < 127);
    assert_eq!(m1.up_move, 0);
    assert!(!m1.sprint);

    // Moveskill 2: tactical strafing + crouch-dodge during dodge phase (t % 1400 < 280).
    let m2 = compute_combat_movement_with_skill(
        100,
        100,
        false,
        12_000,
        450.0,
        BotMoveSkill::Tactical,
        sup,
    );
    assert!(m2.right_move.abs() > m1.right_move.abs());
    assert_eq!(
        m2.up_move, -127,
        "moveskill 2 crouch-dodges in mid-range duel"
    );
    assert!(!m2.sprint);

    // Moveskill 3: sprint-strafing + periodic sprint-jumping (t % 2200 < 120).
    let m3 =
        compute_combat_movement_with_skill(50, 100, false, 12_000, 450.0, BotMoveSkill::Agile, sup);
    assert_eq!(m3.right_move.abs(), 127);
    assert!(m3.sprint);
    assert_eq!(
        m3.up_move, 127,
        "moveskill 3 sprint-jumps in close/mid duel"
    );

    // Moveskill 4: proactive cover retreat at <= 50 HP where moveskill 1 stays put.
    let m1_hp48 =
        compute_combat_movement_with_skill(500, 48, false, 12_000, 450.0, BotMoveSkill::Basic, sup);
    let m4_hp48 = compute_combat_movement_with_skill(
        500,
        48,
        false,
        12_000,
        450.0,
        BotMoveSkill::Evasive,
        sup,
    );
    assert!(!m1_hp48.retreat_to_cover);
    assert!(m4_hp48.retreat_to_cover);
    assert_eq!(m4_hp48.forward_move, -127);
}

#[test]
fn adjust_aim_dynamically_scales_combat_profile_within_bounds() {
    let base = DifficultyCombatProfile::for_difficulty(BotDifficulty::Hard);

    // Disabled AdjustAim leaves profile completely untouched.
    let mut disabled = AdjustAimState::new(false);
    disabled.record_death();
    disabled.record_death();
    assert_eq!(disabled.apply_to_profile(base), base);

    // Enabled AdjustAim sharpens after repeated deaths and softens after dominating kills.
    let mut state = AdjustAimState::new(true);
    for _ in 0..4 {
        state.record_death();
    }
    let sharpened = state.apply_to_profile(base);
    assert!(sharpened.reaction_delay_ms < base.reaction_delay_ms);
    assert!(sharpened.tracking_error_deg < base.tracking_error_deg);
    assert!(sharpened.max_slew_deg_per_sec > base.max_slew_deg_per_sec);

    for _ in 0..20 {
        state.record_kill();
    }
    assert!(state.offset_tiers() >= -ADJUST_AIM_MAX_OFFSET);
    let softened = state.apply_to_profile(base);
    assert!(softened.reaction_delay_ms > base.reaction_delay_ms);
    assert!(softened.tracking_error_deg > base.tracking_error_deg);

    // Integration with BotAimController toggle.
    let mut aim = BotAimController::new();
    aim.set_adjust_aim(true);
    aim.adjust_aim_mut().record_death();
    assert!(aim.adjust_aim().enabled);
    assert!(aim.adjust_aim().offset_tiers() > 0.0);
}

#[test]
fn aim_controller_resyncs_to_live_view_angles_after_idle_gap() {
    let mut aim = BotAimController::new();
    let east_target = sample_target(400.0, true);
    let _ = aim.update(
        1_000,
        50,
        Vec3::new(0.0, 0.0, 48.0),
        Vec3::ZERO,
        Vec3::ZERO,
        WP_MP40 as u8,
        0.0,
        0,
        &east_target,
        BotDifficulty::Hard,
        &[],
        false,
    );

    // 5 seconds later, the bot is walking west (yaw = 180 deg) and spots a target directly ahead
    // (-X). Aim must start from live view_angles (180 deg), not drag from the stale 0 deg combat.
    let west_target = PerceivedTarget {
        last_known_pos: Vec3::new(-400.0, 0.0, 0.0),
        first_seen_ms: 5_000,
        last_seen_ms: 6_000,
        ..sample_target(400.0, true)
    };
    let step = aim.update(
        6_000,
        50,
        Vec3::new(0.0, 0.0, 48.0),
        Vec3::new(0.0, 180.0, 0.0),
        Vec3::ZERO,
        WP_MP40 as u8,
        0.0,
        0,
        &west_target,
        BotDifficulty::Hard,
        &[],
        false,
    );
    assert!(
        etgold_physics::shortest_deg_delta(180.0, step.aim_angles.y).abs() < 15.0,
        "aim must start near live 180 deg view after idle gap, got yaw={}",
        step.aim_angles.y
    );
}
