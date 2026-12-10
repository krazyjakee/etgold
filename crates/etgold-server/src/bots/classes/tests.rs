use etgold_physics::bg_classes::{
    WP_AKIMBO_SILENCEDCOLT, WP_DYNAMITE, WP_GARAND, WP_KNIFE, WP_MEDIC_SYRINGE, WP_MEDKIT,
    WP_MOBILE_MG42_SET, WP_MP40, WP_PLIERS, WP_SATCHEL_DET, WP_SMOKE_MARKER,
};
use glam::Vec3;

use super::*;
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;

use super::medic::{
    MEDIC_HEAL_STANDOFF, MEDIC_REVIVE_SEARCH_RADIUS, MEDIC_REVIVE_STANDOFF, medic_standoff_point,
};

#[test]
fn team_class_and_heavy_weapon_balancer_respects_humans_caps_and_lv4_unlocks() {
    let mut roster = TeamRosterCounts::default();
    assert_eq!(choose_balanced_class(&roster), BotClass::Medic);
    roster.record(BotClass::Medic);
    assert_eq!(choose_balanced_class(&roster), BotClass::Engineer);
    roster.record(BotClass::Engineer);

    for _ in 0..10 {
        let next = choose_balanced_class(&roster);
        roster.record(next);
    }
    assert_eq!(roster.total(), 12);
    assert!(roster.medic >= 3);
    assert!(roster.engineer >= 2);
    assert!(roster.field_ops >= 2);
    assert!(roster.soldier >= 1);
    assert!(roster.covert_ops >= 1);

    let limits = TeamWeaponLimits::for_team_size(6);
    let maxed = ActiveHeavyCounts {
        panzer_bazooka: limits.max_panzer_bazooka,
        mobile_mg: limits.max_mobile_mg,
        mortar: limits.max_mortar,
        flamethrower: limits.max_flamethrower,
        scoped_sniper: limits.max_scoped_sniper,
    };
    let sold = select_bot_loadout(
        BotTeam::Axis,
        BotClass::Soldier,
        &maxed,
        6,
        true,
        true,
        true,
        false,
    );
    assert_eq!(
        sold.primary_weapon, WP_MP40 as u8,
        "capped heavy falls back to SMG"
    );
    assert_eq!(
        sold.secondary_weapon, WP_MP40 as u8,
        "Lv4 Heavy Weapons grants SMG secondary"
    );

    let cov = select_bot_loadout(
        BotTeam::Allies,
        BotClass::CovertOps,
        &ActiveHeavyCounts::default(),
        6,
        true,
        false,
        false,
        false,
    );
    assert_eq!(cov.primary_weapon, WP_GARAND as u8);
    assert_eq!(cov.secondary_weapon, WP_AKIMBO_SILENCEDCOLT as u8);
}

#[test]
fn medic_preempts_for_closer_downed_ally_and_heals_after_revive() {
    let mut medic = MedicBrain::new();
    medic.on_spawn();

    let far_downed = MedicAllyInfo {
        entity_id: 1,
        pos: Vec3::new(300.0, 0.0, 0.0),
        health: 0,
        max_health: 100,
        is_downed: true,
    };
    let near_downed = MedicAllyInfo {
        entity_id: 2,
        pos: Vec3::new(48.0, 0.0, 0.0),
        health: 0,
        max_health: 100,
        is_downed: true,
    };

    let act = medic.step(&MedicTickInput {
        origin: Vec3::ZERO,
        health: 100,
        max_health: 100,
        has_adrenaline_unlock: false,
        adrenaline_active: false,
        pack_charge_ready: true,
        under_heavy_fire_or_push: false,
        enemy_nearby: false,
        allies: &[far_downed, near_downed],
    });
    assert!(matches!(
        act,
        ClassAction::MoveAndUse {
            weapon_id,
            attack: true,
            ..
        } if weapon_id == WP_MEDIC_SYRINGE as u8
    ));

    let revived = MedicAllyInfo {
        entity_id: 2,
        pos: Vec3::new(48.0, 0.0, 0.0),
        health: 50,
        max_health: 100,
        is_downed: false,
    };
    let heal = medic.step(&MedicTickInput {
        origin: Vec3::ZERO,
        health: 100,
        max_health: 100,
        has_adrenaline_unlock: false,
        adrenaline_active: false,
        pack_charge_ready: true,
        under_heavy_fire_or_push: false,
        enemy_nearby: false,
        allies: &[revived],
    });
    assert!(matches!(
        heal,
        ClassAction::MoveAndUse {
            weapon_id,
            attack: true,
            ..
        } if weapon_id == WP_MEDKIT as u8
    ));

    // Downed allies beyond `MEDIC_REVIVE_SEARCH_RADIUS` must not pull Medics off objectives.
    let cross_map_downed = MedicAllyInfo {
        entity_id: 9,
        pos: Vec3::new(MEDIC_REVIVE_SEARCH_RADIUS + 400.0, 0.0, 0.0),
        health: 0,
        max_health: 100,
        is_downed: true,
    };
    let mut far_medic = MedicBrain::new();
    let far_act = far_medic.step(&MedicTickInput {
        origin: Vec3::ZERO,
        health: 100,
        max_health: 100,
        has_adrenaline_unlock: false,
        adrenaline_active: false,
        pack_charge_ready: true,
        under_heavy_fire_or_push: false,
        enemy_nearby: false,
        allies: &[cross_map_downed],
    });
    assert_eq!(far_act, ClassAction::None);
}

/// #176: a medic paths to a standoff point beside the patient (one player width plus a margin,
/// on its own side), never onto the patient's origin, and still aims at the patient.
#[test]
fn medic_approaches_a_standoff_point_beside_the_patient() {
    // Player boxes are 30 units wide: closer centres than this overlap.
    const PLAYER_WIDTH: f32 = 30.0;
    let medic_origin = Vec3::new(-400.0, 300.0, 0.0);
    let horizontal = |a: Vec3, b: Vec3| (a - b).truncate().length();

    let downed = MedicAllyInfo {
        entity_id: 5,
        pos: Vec3::new(0.0, 0.0, -8.0),
        health: 0,
        max_health: 100,
        is_downed: true,
    };
    let mut medic = MedicBrain::new();
    let act = medic.step(&MedicTickInput {
        origin: medic_origin,
        health: 100,
        max_health: 100,
        has_adrenaline_unlock: false,
        adrenaline_active: false,
        pack_charge_ready: true,
        under_heavy_fire_or_push: false,
        enemy_nearby: false,
        allies: &[downed],
    });
    let ClassAction::MoveAndUse {
        target_pos,
        weapon_id,
        attack,
        aim_override,
        ..
    } = act
    else {
        panic!("medic must go for the downed teammate, got {act:?}");
    };
    assert_eq!(weapon_id, WP_MEDIC_SYRINGE as u8);
    assert!(!attack, "too far away to revive yet");
    let gap = horizontal(target_pos, downed.pos);
    assert!(
        (gap - MEDIC_REVIVE_STANDOFF).abs() < 0.01 && gap > PLAYER_WIDTH,
        "revive approach point must stand off the body, gap={gap}"
    );
    // On the medic's side of the patient, so the bot never walks over or through them.
    assert!(horizontal(target_pos, medic_origin) < horizontal(downed.pos, medic_origin));
    assert_eq!(target_pos.z, downed.pos.z);
    assert!(aim_override.is_some_and(|aim| horizontal(aim, downed.pos) < 0.01));

    // Once stopped at the standoff (plus the path arrival slack) it revives from there.
    let standing_off = medic_standoff_point(medic_origin, downed.pos, MEDIC_REVIVE_STANDOFF)
        + (medic_origin - downed.pos)
            .truncate()
            .normalize()
            .extend(0.0)
            * 20.0;
    let act = medic.step(&MedicTickInput {
        origin: standing_off,
        health: 100,
        max_health: 100,
        has_adrenaline_unlock: false,
        adrenaline_active: false,
        pack_charge_ready: true,
        under_heavy_fire_or_push: false,
        enemy_nearby: false,
        allies: &[downed],
    });
    assert!(matches!(
        act,
        ClassAction::MoveAndUse {
            attack: true,
            crouch: true,
            ..
        }
    ));

    // Healing a hurt (living) teammate stands off a little farther, still on the medic's side.
    let hurt = MedicAllyInfo {
        entity_id: 6,
        pos: Vec3::new(100.0, 0.0, 0.0),
        health: 40,
        max_health: 100,
        is_downed: false,
    };
    let mut medic = MedicBrain::new();
    let act = medic.step(&MedicTickInput {
        origin: Vec3::new(300.0, 0.0, 0.0),
        health: 100,
        max_health: 100,
        has_adrenaline_unlock: false,
        adrenaline_active: false,
        pack_charge_ready: true,
        under_heavy_fire_or_push: false,
        enemy_nearby: false,
        allies: &[hurt],
    });
    let ClassAction::MoveAndUse {
        target_pos,
        weapon_id,
        ..
    } = act
    else {
        panic!("medic must go heal the hurt teammate, got {act:?}");
    };
    assert_eq!(weapon_id, WP_MEDKIT as u8);
    assert!((target_pos - Vec3::new(100.0 + MEDIC_HEAL_STANDOFF, 0.0, 0.0)).length() < 0.01);

    // A medic standing right on top of the patient still gets a point a body-width away.
    let stacked = medic_standoff_point(hurt.pos, hurt.pos, MEDIC_HEAL_STANDOFF);
    assert!((horizontal(stacked, hurt.pos) - MEDIC_HEAL_STANDOFF).abs() < 0.01);
}

#[test]
fn field_ops_skips_spawn_dispense_after_revive_and_checks_sky_and_ff_for_fire_support() {
    let mut fops = FieldOpsBrain::new();
    fops.on_spawn(true);
    let ally = AmmoAllyInfo {
        entity_id: 3,
        pos: Vec3::new(64.0, 0.0, 0.0),
        needs_ammo: false,
        requested_ammo: false,
    };
    let after_revive = fops.step(&FieldOpsTickInput {
        origin: Vec3::ZERO,
        self_ammo_low: false,
        pack_charge_ready: true,
        charge_ready: true,
        allies: &[ally],
        friendly_positions: &[],
        fire_support_target: None,
    });
    assert_eq!(after_revive, ClassAction::None);

    let tgt = FireSupportTarget {
        pos: Vec3::new(400.0, 0.0, 0.0),
        has_sky_clearance: true,
        prefer_artillery: false,
    };
    let blocked_ff = fops.step(&FieldOpsTickInput {
        origin: Vec3::ZERO,
        self_ammo_low: false,
        pack_charge_ready: true,
        charge_ready: true,
        allies: &[],
        friendly_positions: &[Vec3::new(350.0, 0.0, 0.0)],
        fire_support_target: Some(tgt),
    });
    assert_eq!(blocked_ff, ClassAction::None);

    let clear = fops.step(&FieldOpsTickInput {
        origin: Vec3::ZERO,
        self_ammo_low: false,
        pack_charge_ready: true,
        charge_ready: true,
        allies: &[],
        friendly_positions: &[Vec3::new(-400.0, 0.0, 0.0)],
        fire_support_target: Some(tgt),
    });
    assert!(matches!(
        clear,
        ClassAction::MoveAndUse { weapon_id, attack: true, .. }
            if weapon_id == WP_SMOKE_MARKER as u8
    ));
}

#[test]
fn engineer_full_dynamite_cycle_defuse_interrupt_and_landmine_cap() {
    let mut eng = EngineerBrain::new();

    let throw_act = eng.step(&EngineerTickInput {
        origin: Vec3::new(20.0, 0.0, 0.0),
        charge_ready: true,
        team_active_mines: 0,
        team_max_landmines: 10,
        enemy_dynamite: None,
        plant_objective: Some(PlantObjectiveInfo {
            pos: Vec3::new(50.0, 0.0, 0.0),
            in_reach: false,
            unarmed_charge_pos: None,
            armed_charge_pos: None,
        }),
        repair_target: None,
        landmine: None,
    });
    assert_eq!(eng.dynamite_phase(), DynamitePhase::ThrowingCharge);
    assert!(matches!(
        throw_act,
        ClassAction::MoveAndUse {
            weapon_id,
            disable_rifle_nade: true,
            ..
        } if weapon_id == WP_DYNAMITE as u8
    ));

    let arm_act = eng.step(&EngineerTickInput {
        origin: Vec3::new(20.0, 0.0, 0.0),
        charge_ready: true,
        team_active_mines: 0,
        team_max_landmines: 10,
        enemy_dynamite: None,
        plant_objective: Some(PlantObjectiveInfo {
            pos: Vec3::new(50.0, 0.0, 0.0),
            in_reach: false,
            unarmed_charge_pos: Some(Vec3::new(50.0, 0.0, 0.0)),
            armed_charge_pos: None,
        }),
        repair_target: None,
        landmine: None,
    });
    assert_eq!(eng.dynamite_phase(), DynamitePhase::ArmingPliers);
    assert!(matches!(
        arm_act,
        ClassAction::MoveAndUse {
            weapon_id,
            crouch: true,
            attack: true,
            ..
        } if weapon_id == WP_PLIERS as u8
    ));

    let guard_act = eng.step(&EngineerTickInput {
        origin: Vec3::new(20.0, 0.0, 0.0),
        charge_ready: true,
        team_active_mines: 0,
        team_max_landmines: 10,
        enemy_dynamite: None,
        plant_objective: Some(PlantObjectiveInfo {
            pos: Vec3::new(50.0, 0.0, 0.0),
            in_reach: false,
            unarmed_charge_pos: None,
            armed_charge_pos: Some(Vec3::new(50.0, 0.0, 0.0)),
        }),
        repair_target: None,
        landmine: None,
    });
    assert_eq!(eng.dynamite_phase(), DynamitePhase::RetreatingAndGuarding);
    assert!(matches!(guard_act, ClassAction::RetreatAndGuard { .. }));

    let defuse_act = eng.step(&EngineerTickInput {
        origin: Vec3::ZERO,
        charge_ready: true,
        team_active_mines: 10,
        team_max_landmines: 10,
        enemy_dynamite: Some(EnemyDynamiteInfo {
            pos: Vec3::new(40.0, 0.0, 0.0),
            fuse_remaining_ms: 12_000,
        }),
        plant_objective: None,
        repair_target: None,
        landmine: Some(LandmineOpportunity {
            pos: Vec3::new(10.0, 0.0, 0.0),
            is_enemy_spotted_mine: false,
            is_mineable_surface: true,
            unarmed_own_mine: false,
        }),
    });
    assert!(matches!(
        defuse_act,
        ClassAction::MoveAndUse { weapon_id, attack: true, .. }
            if weapon_id == WP_PLIERS as u8
    ));
}

#[test]
fn soldier_mg_undeploys_on_flank_damage_and_mortar_solves_ballistics() {
    let mut sold = SoldierBrain::new();
    let undeploy = sold.step(&SoldierTickInput {
        team: BotTeam::Axis,
        origin: Vec3::ZERO,
        view_yaw_deg: 0.0,
        water_level: 0,
        primary_weapon: WP_MOBILE_MG42_SET as u8,
        primary_ammo: 150,
        is_deployed: true,
        has_sky_clearance: true,
        nearest_enemy_dist: Some(600.0),
        damage_source_yaw: Some(150.0),
        enemy_vehicle_pos: None,
        overwatch_pos: Some(Vec3::ZERO),
        overwatch_aim: Some(Vec3::new(500.0, 0.0, 0.0)),
        mortar_target_pos: None,
        close_enemy_pos: None,
    });
    assert_eq!(undeploy, ClassAction::UndeployAndStand);

    let (pitch, yaw) = sold
        .solve_mortar_angles(Vec3::ZERO, Vec3::new(2_000.0, 0.0, 0.0))
        .expect("valid mortar solution");
    assert!((-85.0..-25.0).contains(&pitch));
    assert!(yaw.abs() < 1.0);
}

#[test]
fn covert_ops_steals_uniform_holds_fire_disguised_and_detonates_satchel_safely() {
    let mut cov = CovertOpsBrain::new();

    let gib = cov.step(&CovertOpsTickInput {
        team: BotTeam::Axis,
        origin: Vec3::ZERO,
        is_disguised: false,
        took_damage_recently: false,
        enemy_watching_close: false,
        smoke_charge_ready: false,
        enemy_corpse: Some(EnemyCorpseInfo {
            pos: Vec3::new(32.0, 0.0, 0.0),
            is_gibbed: false,
        }),
        satchel_target_pos: None,
        active_satchel_pos: None,
        smoke_screen_pos: None,
        mine_scan_pos: None,
    });
    assert!(matches!(
        gib,
        ClassAction::MoveAndUse {
            weapon_id,
            attack: true,
            activate: false,
            ..
        } if weapon_id == WP_KNIFE as u8
    ));

    let steal = cov.step(&CovertOpsTickInput {
        team: BotTeam::Axis,
        origin: Vec3::ZERO,
        is_disguised: false,
        took_damage_recently: false,
        enemy_watching_close: false,
        smoke_charge_ready: false,
        enemy_corpse: Some(EnemyCorpseInfo {
            pos: Vec3::new(32.0, 0.0, 0.0),
            is_gibbed: true,
        }),
        satchel_target_pos: None,
        active_satchel_pos: None,
        smoke_screen_pos: None,
        mine_scan_pos: None,
    });
    assert!(matches!(
        steal,
        ClassAction::MoveAndUse {
            crouch: true,
            activate: true,
            ..
        }
    ));

    let stealth = cov.step(&CovertOpsTickInput {
        team: BotTeam::Axis,
        origin: Vec3::ZERO,
        is_disguised: true,
        took_damage_recently: false,
        enemy_watching_close: false,
        smoke_charge_ready: false,
        enemy_corpse: None,
        satchel_target_pos: None,
        active_satchel_pos: None,
        smoke_screen_pos: None,
        mine_scan_pos: None,
    });
    assert_eq!(stealth, ClassAction::HoldFireStealth);

    let retreat = cov.step(&CovertOpsTickInput {
        team: BotTeam::Axis,
        origin: Vec3::new(64.0, 0.0, 0.0),
        is_disguised: false,
        took_damage_recently: false,
        enemy_watching_close: false,
        smoke_charge_ready: false,
        enemy_corpse: None,
        satchel_target_pos: None,
        active_satchel_pos: Some(Vec3::ZERO),
        smoke_screen_pos: None,
        mine_scan_pos: None,
    });
    assert!(matches!(
        retreat,
        ClassAction::MoveAndUse { weapon_id, attack: false, .. }
            if weapon_id == WP_SATCHEL_DET as u8
    ));

    let det = cov.step(&CovertOpsTickInput {
        team: BotTeam::Axis,
        origin: Vec3::new(SATCHEL_SAFE_DISTANCE + 32.0, 0.0, 0.0),
        is_disguised: false,
        took_damage_recently: false,
        enemy_watching_close: false,
        smoke_charge_ready: false,
        enemy_corpse: None,
        satchel_target_pos: None,
        active_satchel_pos: Some(Vec3::ZERO),
        smoke_screen_pos: None,
        mine_scan_pos: None,
    });
    assert_eq!(det, ClassAction::DetonateSatchel);
}

#[test]
fn class_manager_enforces_min_max_quotas_objective_priority_and_stage_limbo_rebalance() {
    use etgold_cvar::CvarRegistry;

    use super::balancer::{ClassManager, ClassQuotaRule, StageObjectiveDemand, TeamClassLimits};

    // 1. `bot_min_*` / `bot_max_*` and `team_max*` percentage cvars.
    let mut cvars = CvarRegistry::new();
    let mut limits = TeamClassLimits::default();
    limits.register_cvars(&mut cvars);
    cvars.set_i32("bot_min_engineer", 2).unwrap();
    cvars.set_i32("bot_max_soldier", 1).unwrap();
    cvars.set_i32("bot_max_covertops", 0).unwrap();
    limits.sync_from_cvars(&cvars);
    assert_eq!(limits.engineer.min, 2);
    assert_eq!(limits.soldier.max, Some(1));
    assert_eq!(limits.covert_ops.max, Some(0));

    let _ = cvars.register("team_maxMedics", "25%", etgold_cvar::CvarFlags::empty());
    limits.apply_server_team_max_cvars(&cvars, 8);
    assert_eq!(limits.medic.max, Some(2));

    // 2. ClassManager enforces `Server.MinClassCount` and caps (`max = 0` disables class).
    let mut mgr = ClassManager::new();
    mgr.set_min_class_count(BotTeam::Allies, BotClass::Engineer, 2);
    mgr.set_min_class_count(BotTeam::Allies, BotClass::Medic, 1);
    mgr.set_max_class_count(BotTeam::Allies, BotClass::CovertOps, Some(0));
    mgr.set_max_class_count(BotTeam::Allies, BotClass::Soldier, Some(1));

    let mut roster = TeamRosterCounts::default();
    let build_demand = StageObjectiveDemand {
        stage_index: 0,
        needs_build_or_repair: true,
        needs_plant_or_defuse: false,
        needs_covert_satchel: false,
        needs_anti_vehicle: false,
        high_casualties: false,
    };

    // Build objective prioritizes Engineer first even before Medic.
    let c1 = mgr.choose_class(BotTeam::Allies, &roster, &build_demand, None);
    assert_eq!(c1, BotClass::Engineer);
    roster.record(c1);

    // Next still fills Engineer minimum (2) or Medic minimum (1).
    let c2 = mgr.choose_class(BotTeam::Allies, &roster, &build_demand, None);
    assert_eq!(c2, BotClass::Engineer);
    roster.record(c2);

    let c3 = mgr.choose_class(BotTeam::Allies, &roster, &build_demand, None);
    assert_eq!(c3, BotClass::Medic);
    roster.record(c3);

    // Preferred CovertOps is rejected when `max == Some(0)`.
    let c4 = mgr.choose_class(
        BotTeam::Allies,
        &roster,
        &build_demand,
        Some(BotClass::CovertOps),
    );
    assert_ne!(c4, BotClass::CovertOps);

    // 3. Stage-driven rebalancing on Limbo respawn:
    // Stage 1 caps FieldOps to 0 (indoor bunker) and requires >= 2 Engineers.
    let mut stage1_limits = TeamClassLimits::default();
    stage1_limits.field_ops = ClassQuotaRule::new(0, Some(0));
    stage1_limits.engineer = ClassQuotaRule::new(2, None);
    mgr.set_stage_limits(1, BotTeam::Axis, stage1_limits);

    let axis_roster = TeamRosterCounts {
        soldier: 1,
        medic: 2,
        engineer: 1,
        field_ops: 1,
        covert_ops: 0,
    };
    let stage1_demand = StageObjectiveDemand {
        stage_index: 1,
        needs_plant_or_defuse: true,
        ..Default::default()
    };

    // FieldOps exceeds stage 1 cap (`max = 0`) -> forced to switch to needed Engineer in Limbo.
    let switch_fops = mgr.evaluate_limbo_rebalance(
        BotTeam::Axis,
        BotClass::FieldOps,
        &axis_roster,
        &stage1_demand,
        None,
    );
    assert_eq!(switch_fops, Some(BotClass::Engineer));

    // Sole Engineer must NOT leave Engineer while stage 1 needs Engineers.
    let keep_eng = mgr.evaluate_limbo_rebalance(
        BotTeam::Axis,
        BotClass::Engineer,
        &axis_roster,
        &stage1_demand,
        None,
    );
    assert_eq!(keep_eng, None);
}
