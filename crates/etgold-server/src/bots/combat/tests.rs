use super::*;
use crate::bots::perception::BotPosture;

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
