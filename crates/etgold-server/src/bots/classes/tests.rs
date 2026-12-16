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
fn medic_abandons_an_unreachable_patient_even_while_in_treatment_range() {
    let mut medic = MedicBrain::new();
    let mut input = MedicTickInput {
        origin: Vec3::ZERO,
        health: 100,
        max_health: 100,
        has_adrenaline_unlock: false,
        adrenaline_active: false,
        pack_charge_ready: true,
        under_heavy_fire_or_push: false,
        enemy_nearby: false,
        allies: &[MedicAllyInfo {
            entity_id: 7,
            pos: Vec3::X * 150.0,
            health: 20,
            max_health: 100,
            is_downed: false,
        }],
    };
    assert!(matches!(
        medic.step(&input),
        ClassAction::MoveAndUse { attack: true, .. }
    ));
    assert!(medic.track_patient(input.origin, 0));
    input.origin = Vec3::X * 50.0;
    medic.step(&input);
    assert!(medic.track_patient(input.origin, 4_000));
    // Hopping and strafing around the same rock do not buy another five seconds.
    input.origin += Vec3::new(0.0, 20.0, 20.0);
    medic.step(&input);
    assert!(medic.track_patient(input.origin, 8_900));
    assert!(!medic.track_patient(input.origin, 9_000));
    assert!(!medic.can_assist(7, 9_001));
    assert!(medic.can_assist(8, 9_001));
    assert!(medic.can_assist(7, 24_000));
}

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
fn engineer_keeps_approaching_until_the_vehicle_hull_is_in_reach() {
    let mut eng = EngineerBrain::new();
    // The bot is 60 units from the cover spot but still 96 units from the hull.
    let mut target = RepairTargetInfo {
        pos: Vec3::X * 60.0,
        aim_pos: Vec3::X * 96.0,
        in_reach: false,
        is_vehicle_hull: true,
    };
    let mut input = EngineerTickInput {
        origin: Vec3::ZERO,
        charge_ready: true,
        team_active_mines: 0,
        team_max_landmines: 10,
        enemy_dynamite: None,
        plant_objective: None,
        repair_target: Some(target),
        landmine: None,
    };
    assert!(matches!(
        eng.step(&input),
        ClassAction::MoveAndUse {
            target_pos,
            attack: false,
            aim_override: None,
            ..
        } if target_pos == target.pos
    ));

    input.origin = Vec3::X * 16.0;
    target.in_reach = true;
    input.repair_target = Some(target);
    assert!(matches!(
        eng.step(&input),
        ClassAction::MoveAndUse {
            weapon_id,
            attack: true,
            aim_override: Some(aim),
            ..
        } if weapon_id == WP_PLIERS as u8 && aim == target.aim_pos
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
    let stage1_limits = TeamClassLimits {
        field_ops: ClassQuotaRule::new(0, Some(0)),
        engineer: ClassQuotaRule::new(2, None),
        ..TeamClassLimits::default()
    };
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

#[test]
fn engineer_parity_hitbox_stance_cover_repair_mineable_soil_and_rifle_nade_ballistics() {
    use etgold_bsp::NAV_AREA_MINEABLE;
    use etgold_physics::bg_classes::{WP_GPG40, WP_LANDMINE, WP_M7};

    let mut eng = EngineerBrain::new();

    // 1. Live hitbox work aim clamps squarely inside constructible/explosive bbox and drops prone
    //    when under fire in close reach.
    let hitbox =
        HitboxBounds::from_mins_maxs(Vec3::new(40.0, -30.0, 0.0), Vec3::new(100.0, 30.0, 64.0));
    let exact = compute_hitbox_work_aim(Vec3::ZERO, hitbox);
    assert!((40.0..=100.0).contains(&exact.x));
    assert!((-30.0..=30.0).contains(&exact.y));
    assert!((0.0..=64.0).contains(&exact.z));

    let plant_under_fire = eng.step_full(&EngineerSkillInput {
        base: EngineerTickInput {
            origin: Vec3::new(10.0, 0.0, 0.0),
            charge_ready: true,
            team_active_mines: 0,
            team_max_landmines: 10,
            enemy_dynamite: None,
            plant_objective: Some(PlantObjectiveInfo {
                pos: Vec3::new(50.0, 0.0, 0.0),
                in_reach: true,
                unarmed_charge_pos: None,
                armed_charge_pos: None,
            }),
            repair_target: None,
            landmine: None,
        },
        under_fire: true,
        objective_hitbox: Some(hitbox),
        ..EngineerSkillInput::from_base(EngineerTickInput {
            origin: Vec3::ZERO,
            charge_ready: true,
            team_active_mines: 0,
            team_max_landmines: 10,
            enemy_dynamite: None,
            plant_objective: None,
            repair_target: None,
            landmine: None,
        })
    });
    assert!(matches!(
        plant_under_fire,
        ClassAction::MoveAndUse {
            prone: true,
            attack: true,
            aim_override: Some(pt),
            ..
        } if (40.0..=100.0).contains(&pt.x)
    ));

    // 2. Cover-aware retreat uses safe cover point >= DYNAMITE_SAFE_DISTANCE during fuse.
    let cover = Vec3::new(-450.0, 120.0, 0.0);
    let retreat = eng.step_full(&EngineerSkillInput {
        dynamite_cover_pos: Some(cover),
        ..EngineerSkillInput::from_base(EngineerTickInput {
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
        })
    });
    assert!(matches!(
        retreat,
        ClassAction::RetreatAndGuard { safe_pos, .. } if safe_pos == cover
    ));

    // 3. Cover-aware repair of damaged MG42 nest shelters opposite threat_origin.
    let mg_repair = eng.step_full(&EngineerSkillInput {
        repair_kind: RepairTargetKind::DamagedMg42Nest,
        repair_threat_origin: Some(Vec3::new(400.0, 0.0, 0.0)),
        ..EngineerSkillInput::from_base(EngineerTickInput {
            origin: Vec3::new(-200.0, 0.0, 0.0),
            charge_ready: true,
            team_active_mines: 0,
            team_max_landmines: 10,
            enemy_dynamite: None,
            plant_objective: None,
            repair_target: Some(RepairTargetInfo {
                pos: Vec3::new(100.0, 0.0, 0.0),
                aim_pos: Vec3::new(100.0, 0.0, 24.0),
                in_reach: false,
                is_vehicle_hull: false,
            }),
            landmine: None,
        })
    });
    assert!(matches!(
        mg_repair,
        ClassAction::MoveAndUse {
            target_pos,
            weapon_id,
            ..
        } if weapon_id == WP_PLIERS as u8 && target_pos.x < 100.0
    ));

    // 4. `NAV_AREA_MINEABLE` enables planting on legal soil; non-mineable or capped is refused.
    let mine_base = EngineerTickInput {
        origin: Vec3::ZERO,
        charge_ready: true,
        team_active_mines: 2,
        team_max_landmines: 10,
        enemy_dynamite: None,
        plant_objective: None,
        repair_target: None,
        landmine: Some(LandmineOpportunity {
            pos: Vec3::new(20.0, 0.0, 0.0),
            is_enemy_spotted_mine: false,
            is_mineable_surface: false,
            unarmed_own_mine: false,
        }),
    };
    let rejected_concrete = eng.step_full(&EngineerSkillInput::from_base(mine_base));
    assert_eq!(rejected_concrete, ClassAction::None);

    let planted_soil = eng.step_full(&EngineerSkillInput {
        landmine_nav_area_flags: NAV_AREA_MINEABLE,
        ..EngineerSkillInput::from_base(mine_base)
    });
    assert!(matches!(
        planted_soil,
        ClassAction::MoveAndUse {
            weapon_id,
            attack: true,
            crouch: true,
            ..
        } if weapon_id == WP_LANDMINE as u8
    ));

    // 5. Rifle grenade ballistic arc rejects < 256u self-splash, low ceilings, and FF; fires
    //    WP_GPG40 (Axis) / WP_M7 (Allies) with upward ballistic arc when clear.
    assert!(solve_rifle_grenade_aim(Vec3::ZERO, Vec3::new(150.0, 0.0, 0.0), Vec3::ZERO).is_none());
    let arc_aim = solve_rifle_grenade_aim(Vec3::ZERO, Vec3::new(900.0, 0.0, 0.0), Vec3::ZERO)
        .expect("valid rifle grenade trajectory");
    assert!(arc_aim.z > 42.0, "ballistic arc aims upward to clear drop");

    let empty_base = EngineerTickInput {
        origin: Vec3::ZERO,
        charge_ready: true,
        team_active_mines: 0,
        team_max_landmines: 10,
        enemy_dynamite: None,
        plant_objective: None,
        repair_target: None,
        landmine: None,
    };
    let indoor_rg = eng.step_full(&EngineerSkillInput {
        team: BotTeam::Axis,
        has_rifle_grenade: true,
        rifle_grenade_ammo: 4,
        rifle_grenade_target: Some(RifleGrenadeTarget {
            pos: Vec3::new(800.0, 0.0, 0.0),
            velocity: Vec3::ZERO,
            is_fortified_or_cluster: true,
            has_ceiling_clearance: false,
        }),
        ..EngineerSkillInput::from_base(empty_base)
    });
    assert_eq!(indoor_rg, ClassAction::None);

    let ff_blocked_rg = eng.step_full(&EngineerSkillInput {
        team: BotTeam::Allies,
        has_rifle_grenade: true,
        rifle_grenade_ammo: 4,
        rifle_grenade_target: Some(RifleGrenadeTarget {
            pos: Vec3::new(800.0, 0.0, 0.0),
            velocity: Vec3::ZERO,
            is_fortified_or_cluster: true,
            has_ceiling_clearance: true,
        }),
        friendly_positions: &[Vec3::new(780.0, 20.0, 0.0)],
        friendly_fire_enabled: true,
        ..EngineerSkillInput::from_base(empty_base)
    });
    assert_eq!(ff_blocked_rg, ClassAction::None);

    let fire_axis_rg = eng.step_full(&EngineerSkillInput {
        team: BotTeam::Axis,
        has_rifle_grenade: true,
        rifle_grenade_ammo: 4,
        rifle_grenade_target: Some(RifleGrenadeTarget {
            pos: Vec3::new(800.0, 0.0, 0.0),
            velocity: Vec3::ZERO,
            is_fortified_or_cluster: true,
            has_ceiling_clearance: true,
        }),
        ..EngineerSkillInput::from_base(empty_base)
    });
    assert!(matches!(
        fire_axis_rg,
        ClassAction::MoveAndUse {
            weapon_id,
            attack: true,
            ..
        } if weapon_id == WP_GPG40 as u8
    ));

    let fire_allies_rg = eng.step_full(&EngineerSkillInput {
        team: BotTeam::Allies,
        has_rifle_grenade: true,
        rifle_grenade_ammo: 4,
        rifle_grenade_target: Some(RifleGrenadeTarget {
            pos: Vec3::new(800.0, 0.0, 0.0),
            velocity: Vec3::ZERO,
            is_fortified_or_cluster: true,
            has_ceiling_clearance: true,
        }),
        ..EngineerSkillInput::from_base(empty_base)
    });
    assert!(matches!(
        fire_allies_rg,
        ClassAction::MoveAndUse {
            weapon_id,
            attack: true,
            ..
        } if weapon_id == WP_M7 as u8
    ));
}

#[test]
fn field_ops_parity_callartillery_sky_airstrike_arc_and_class_priority_ammo() {
    use etgold_bsp::NAV_AREA_OUTDOOR;
    use etgold_physics::bg_classes::{WP_AMMO, WP_BINOCULARS};

    let mut fops = FieldOpsBrain::new();
    fops.on_spawn(true);

    let base_clear = FieldOpsTickInput {
        origin: Vec3::ZERO,
        self_ammo_low: false,
        pack_charge_ready: true,
        charge_ready: true,
        allies: &[],
        friendly_positions: &[],
        fire_support_target: None,
    };

    // 1. `CALLARTILLERY` prefers dynamic cluster (`ARTILLERY_D`) over static (`ARTILLERY_S`),
    //    rejecting indoor/no-LOS targets.
    let spots = [
        ArtillerySpot {
            stand_pos: Vec3::new(10.0, 0.0, 0.0),
            target_pos: Vec3::new(1_200.0, 0.0, 0.0),
            kind: ArtilleryTargetKind::StaticSpot,
            has_los: true,
            has_sky_clearance: true,
            target_nav_area_flags: NAV_AREA_OUTDOOR,
            enemy_count: 1,
        },
        ArtillerySpot {
            stand_pos: Vec3::new(20.0, 0.0, 0.0),
            target_pos: Vec3::new(1_500.0, 200.0, 0.0),
            kind: ArtilleryTargetKind::DynamicCluster,
            has_los: true,
            has_sky_clearance: false,
            target_nav_area_flags: NAV_AREA_OUTDOOR,
            enemy_count: 3,
        },
        ArtillerySpot {
            stand_pos: Vec3::ZERO,
            target_pos: Vec3::new(900.0, 0.0, 0.0),
            kind: ArtilleryTargetKind::DynamicCluster,
            has_los: true,
            has_sky_clearance: false,
            target_nav_area_flags: 0,
            enemy_count: 5,
        },
    ];
    let arty = fops.step_full(&FieldOpsSkillInput {
        artillery_spots: &spots,
        ..FieldOpsSkillInput::from_base(base_clear)
    });
    assert!(matches!(
        arty,
        ClassAction::MoveAndUse {
            weapon_id,
            crouch: true,
            attack: true,
            aim_override: Some(tgt),
            ..
        } if weapon_id == WP_BINOCULARS as u8 && tgt == spots[1].target_pos
    ));

    // 2. Indoor airstrike without sky clearance or with low ceiling is refused (no wasted strike);
    //    self-strike distance (< 240u) is refused; outdoor throw computes ballistic arc.
    let indoor_strike = fops.step_full(&FieldOpsSkillInput {
        airstrike_spot: Some(AirstrikeSpot {
            stand_pos: None,
            target_pos: Vec3::new(450.0, 0.0, 0.0),
            has_overhead_sky: false,
            target_nav_area_flags: 0,
            ceiling_clear_for_arc: true,
        }),
        ..FieldOpsSkillInput::from_base(base_clear)
    });
    assert_eq!(indoor_strike, ClassAction::None);

    assert!(solve_airstrike_throw_aim(Vec3::ZERO, Vec3::new(120.0, 0.0, 0.0)).is_none());
    let outdoor_strike = fops.step_full(&FieldOpsSkillInput {
        airstrike_spot: Some(AirstrikeSpot {
            stand_pos: Some(Vec3::new(10.0, 0.0, 0.0)),
            target_pos: Vec3::new(480.0, 0.0, 0.0),
            has_overhead_sky: true,
            target_nav_area_flags: NAV_AREA_OUTDOOR,
            ceiling_clear_for_arc: true,
        }),
        ..FieldOpsSkillInput::from_base(base_clear)
    });
    assert!(matches!(
        outdoor_strike,
        ClassAction::MoveAndUse {
            weapon_id,
            attack: true,
            aim_override: Some(aim),
            ..
        } if weapon_id == WP_SMOKE_MARKER as u8 && aim.z > 44.0
    ));

    // 3. Proactive ammo prioritizes Engineers over FieldOps at equal distance, and `NeedAmmo`
    //    voice macros preempt at extended range (500u).
    let allies = [
        PriorityAmmoAlly {
            entity_id: 1,
            pos: Vec3::new(150.0, 0.0, 0.0),
            class: BotClass::FieldOps,
            ammo_fraction: 0.20,
            needs_ammo: true,
            requested_ammo: false,
        },
        PriorityAmmoAlly {
            entity_id: 2,
            pos: Vec3::new(150.0, 20.0, 0.0),
            class: BotClass::Engineer,
            ammo_fraction: 0.20,
            needs_ammo: true,
            requested_ammo: false,
        },
    ];
    let pick_eng = fops.step_full(&FieldOpsSkillInput {
        priority_allies: &allies,
        ..FieldOpsSkillInput::from_base(base_clear)
    });
    assert!(matches!(
        pick_eng,
        ClassAction::MoveAndUse {
            target_pos,
            weapon_id,
            attack: true,
            ..
        } if weapon_id == WP_AMMO as u8 && target_pos == allies[1].pos
    ));

    let macro_allies = [
        allies[1],
        PriorityAmmoAlly {
            entity_id: 3,
            pos: Vec3::new(460.0, 0.0, 0.0),
            class: BotClass::Soldier,
            ammo_fraction: 0.10,
            needs_ammo: true,
            requested_ammo: true,
        },
    ];
    let respond_macro = fops.step_full(&FieldOpsSkillInput {
        priority_allies: &macro_allies,
        ..FieldOpsSkillInput::from_base(base_clear)
    });
    assert!(matches!(
        respond_macro,
        ClassAction::MoveAndUse {
            target_pos,
            weapon_id,
            ..
        } if weapon_id == WP_AMMO as u8 && target_pos == macro_allies[1].pos
    ));
}

#[test]
fn soldier_parity_mobile_mg_sweep_feather_mortar_mission_and_panzer_flamer_safety() {
    use etgold_bsp::NAV_AREA_OUTDOOR;
    use etgold_physics::bg_classes::{
        WP_FLAMETHROWER, WP_MORTAR_SET, WP_MORTAR2_SET, WP_PANZERFAUST,
    };

    let mut sold = SoldierBrain::new();

    // 1. Mobile MG42 sweeps arc when idle, fires inside arc, and feathers barrel overheat.
    let mg_base = SoldierTickInput {
        team: BotTeam::Axis,
        origin: Vec3::ZERO,
        view_yaw_deg: 0.0,
        water_level: 0,
        primary_weapon: WP_MOBILE_MG42_SET as u8,
        primary_ammo: 150,
        is_deployed: true,
        has_sky_clearance: true,
        nearest_enemy_dist: Some(600.0),
        damage_source_yaw: None,
        enemy_vehicle_pos: None,
        overwatch_pos: None,
        overwatch_aim: None,
        mortar_target_pos: None,
        close_enemy_pos: None,
    };
    let spot = MobileMgSpot {
        pos: Vec3::ZERO,
        center_yaw_deg: 0.0,
        half_arc_deg: 45.0,
        visible_enemy_pos: Some(Vec3::new(500.0, 80.0, 0.0)),
    };
    let hot = sold.step_full(&SoldierSkillInput {
        weapon_heat_frac: 0.85,
        mobile_mg_spot: Some(spot),
        ..SoldierSkillInput::from_base(mg_base)
    });
    assert!(sold.is_mg_cooling());
    assert!(matches!(
        hot,
        ClassAction::MoveAndUse {
            attack: false,
            prone: true,
            ..
        }
    ));

    let cool = sold.step_full(&SoldierSkillInput {
        weapon_heat_frac: 0.35,
        mobile_mg_spot: Some(spot),
        ..SoldierSkillInput::from_base(mg_base)
    });
    assert!(!sold.is_mg_cooling());
    assert!(matches!(
        cool,
        ClassAction::MoveAndUse {
            attack: true,
            prone: true,
            ..
        }
    ));

    // Sweeping without visible enemy shifts aim yaw smoothly across consecutive ticks.
    let sweep1 = sold.sweep_mobile_mg_aim(Vec3::ZERO, 0.0, 45.0, 200);
    let sweep2 = sold.sweep_mobile_mg_aim(Vec3::ZERO, 0.0, 45.0, 200);
    assert!((sweep1.y - sweep2.y).abs() > 1.0);

    // 2. Mobile Mortar refuses indoor fire, skips friendly-occupied targets, and cycles vectors.
    let mortar_targets = [Vec3::new(1_800.0, 0.0, 0.0), Vec3::new(2_200.0, 400.0, 0.0)];
    let mortar_base = SoldierTickInput {
        team: BotTeam::Axis,
        primary_weapon: WP_MORTAR2_SET as u8,
        primary_ammo: 8,
        is_deployed: true,
        has_sky_clearance: false,
        ..mg_base
    };
    let indoor_mortar = sold.step_full(&SoldierSkillInput {
        mortar_mission: Some(MortarFireMission {
            stand_pos: None,
            targets: &mortar_targets,
            origin_nav_area_flags: 0,
        }),
        ..SoldierSkillInput::from_base(mortar_base)
    });
    assert_eq!(indoor_mortar, ClassAction::UndeployAndStand);

    let outdoor_mortar = sold.step_full(&SoldierSkillInput {
        mortar_mission: Some(MortarFireMission {
            stand_pos: None,
            targets: &mortar_targets,
            origin_nav_area_flags: NAV_AREA_OUTDOOR,
        }),
        friendly_positions: &[Vec3::new(1_820.0, 10.0, 0.0)],
        friendly_fire_enabled: true,
        ..SoldierSkillInput::from_base(mortar_base)
    });
    // Target 0 has a friendly -> skipped; fires at target 1 and advances cycle index.
    assert!(matches!(
        outdoor_mortar,
        ClassAction::MoveAndUse {
            weapon_id,
            attack: true,
            ..
        } if weapon_id == WP_MORTAR2_SET as u8 || weapon_id == WP_MORTAR_SET as u8
    ));

    // 3. Panzerfaust pre-charge lead rejects < 280u self-splash & FF splash, leads moving target.
    assert!(
        compute_panzer_precharge_aim(
            Vec3::ZERO,
            PanzerTarget {
                pos: Vec3::new(180.0, 0.0, 0.0),
                velocity: Vec3::ZERO,
                is_vehicle: false,
                is_cluster: true,
            },
        )
        .is_none()
    );
    let led = compute_panzer_precharge_aim(
        Vec3::ZERO,
        PanzerTarget {
            pos: Vec3::new(1_000.0, 0.0, 0.0),
            velocity: Vec3::new(0.0, 200.0, 0.0),
            is_vehicle: true,
            is_cluster: false,
        },
    )
    .expect("valid panzer lead");
    // 0.25s precharge + 0.40s flight = 0.65s * 200 u/s = ~130u lateral lead.
    assert!(led.y > 100.0);

    let panzer_base = SoldierTickInput {
        primary_weapon: WP_PANZERFAUST as u8,
        primary_ammo: 4,
        is_deployed: false,
        ..mg_base
    };
    let panzer_ff_blocked = sold.step_full(&SoldierSkillInput {
        panzer_target: Some(PanzerTarget {
            pos: Vec3::new(800.0, 0.0, 0.0),
            velocity: Vec3::ZERO,
            is_vehicle: false,
            is_cluster: true,
        }),
        friendly_positions: &[Vec3::new(760.0, 20.0, 0.0)],
        friendly_fire_enabled: true,
        ..SoldierSkillInput::from_base(panzer_base)
    });
    assert_eq!(panzer_ff_blocked, ClassAction::None);

    // 4. Flamethrower blocks fire when friendly stands inside flame cone or when in water.
    let flamer_base = SoldierTickInput {
        primary_weapon: WP_FLAMETHROWER as u8,
        primary_ammo: 80,
        is_deployed: false,
        ..mg_base
    };
    let flamer_ff = sold.step_full(&SoldierSkillInput {
        flamer_target: Some(FlamerTarget {
            pos: Vec3::new(300.0, 0.0, 0.0),
            velocity: Vec3::ZERO,
        }),
        friendly_positions: &[Vec3::new(160.0, 10.0, 0.0)],
        friendly_fire_enabled: true,
        ..SoldierSkillInput::from_base(flamer_base)
    });
    assert_eq!(flamer_ff, ClassAction::None);
}

#[test]
fn covert_ops_parity_team_doors_scoped_snipe_satchel_ff_and_contested_smoke() {
    use etgold_physics::bg_classes::{WP_GARAND_SCOPE, WP_K43, WP_K43_SCOPE, WP_SMOKE_BOMB};

    let mut cov = CovertOpsBrain::new();
    let base_idle = CovertOpsTickInput {
        team: BotTeam::Axis,
        origin: Vec3::ZERO,
        is_disguised: true,
        took_damage_recently: false,
        enemy_watching_close: false,
        smoke_charge_ready: true,
        enemy_corpse: None,
        satchel_target_pos: None,
        active_satchel_pos: None,
        smoke_screen_pos: None,
        mine_scan_pos: None,
    };

    // 1. Disguised Covert Ops opens closed enemy-only team door via `+activate` without firing.
    let open_door = cov.step_full(&CovertOpsSkillInput {
        team_door: Some(TeamDoorTarget {
            door_pos: Vec3::new(48.0, 0.0, 32.0),
            stand_pos: Vec3::new(24.0, 0.0, 0.0),
            is_closed: true,
            friendly_waiting_nearby: true,
        }),
        ..CovertOpsSkillInput::from_base(base_idle)
    });
    assert!(matches!(
        open_door,
        ClassAction::MoveAndUse {
            activate: true,
            attack: false,
            ..
        }
    ));

    // 2. Disguised Covert Ops holds fire near enemies unless disguise is blown.
    let stealth = cov.step_full(&CovertOpsSkillInput::from_base(base_idle));
    assert_eq!(stealth, ClassAction::HoldFireStealth);

    let blown = cov.step_full(&CovertOpsSkillInput {
        disguise_blown: true,
        ..CovertOpsSkillInput::from_base(base_idle)
    });
    assert_eq!(blown, ClassAction::None);

    // 3. Scoped sniping from `SNIPE` goal equips scoped rifle variant and aims at head height.
    assert_eq!(
        scoped_variant_for_sniper(WP_GARAND as u8),
        Some(WP_GARAND_SCOPE as u8)
    );
    let snipe = cov.step_full(&CovertOpsSkillInput {
        snipe_spot: Some(SnipeSpot {
            pos: Vec3::new(10.0, 0.0, 0.0),
            watch_pos: Vec3::new(1_500.0, 0.0, 48.0),
            target_pos: Some(Vec3::new(1_400.0, 0.0, 0.0)),
            target_vel: Vec3::ZERO,
            has_clear_los: true,
            sniper_weapon: WP_K43 as u8,
            sniper_ammo: 10,
            stance: SnipeStance::Prone,
        }),
        ..CovertOpsSkillInput::from_base(CovertOpsTickInput {
            is_disguised: false,
            smoke_charge_ready: false,
            ..base_idle
        })
    });
    assert!(matches!(
        snipe,
        ClassAction::MoveAndUse {
            weapon_id,
            prone: true,
            attack: true,
            aim_override: Some(aim),
            ..
        } if weapon_id == WP_K43_SCOPE as u8 && (aim.z - 46.0).abs() < 1.0
    ));

    // 4. Satchel detonation holds off if a friendly stands inside SATCHEL_SAFE_DISTANCE with FF on.
    let ff_hold = cov.step_full(&CovertOpsSkillInput {
        friendly_positions: &[Vec3::new(80.0, 0.0, 0.0)],
        friendly_fire_enabled: true,
        ..CovertOpsSkillInput::from_base(CovertOpsTickInput {
            origin: Vec3::new(SATCHEL_SAFE_DISTANCE + 64.0, 0.0, 0.0),
            is_disguised: false,
            active_satchel_pos: Some(Vec3::ZERO),
            ..base_idle
        })
    });
    assert_eq!(cov.satchel_phase(), SatchelPhase::RetreatingToDetonate);
    assert_ne!(ff_hold, ClassAction::DetonateSatchel);

    // 5. Contested plant/build/escort zone receives ballistic `WP_SMOKE_BOMB` cover throw.
    let smoke = cov.step_full(&CovertOpsSkillInput {
        smoke_zone: Some(SmokeZoneTarget {
            pos: Vec3::new(500.0, 0.0, 0.0),
            is_contested: true,
            is_plant_build_or_escort: true,
        }),
        ..CovertOpsSkillInput::from_base(CovertOpsTickInput {
            is_disguised: false,
            ..base_idle
        })
    });
    assert!(matches!(
        smoke,
        ClassAction::MoveAndUse {
            weapon_id,
            attack: true,
            aim_override: Some(aim),
            ..
        } if weapon_id == WP_SMOKE_BOMB as u8 && aim.z > 44.0
    ));
}

#[test]
fn medic_parity_pocket_heal_carrier_priority_revive_overheal_and_adrenaline() {
    let mut medic = MedicBrain::new();
    let base_ok = MedicTickInput {
        origin: Vec3::ZERO,
        health: 100,
        max_health: 100,
        has_adrenaline_unlock: false,
        adrenaline_active: false,
        pack_charge_ready: true,
        under_heavy_fire_or_push: false,
        enemy_nearby: false,
        allies: &[],
    };

    // 1. Pocket-heals an active ObjectiveCarrier even at 90% HP ahead of a standard ally at 70%.
    let pocket_allies = [
        PocketMedicAllyInfo {
            base: MedicAllyInfo {
                entity_id: 1,
                pos: Vec3::new(120.0, 0.0, 0.0),
                health: 70,
                max_health: 100,
                is_downed: false,
            },
            role: MedicAllyRole::Standard,
        },
        PocketMedicAllyInfo {
            base: MedicAllyInfo {
                entity_id: 2,
                pos: Vec3::new(180.0, 0.0, 0.0),
                health: 90,
                max_health: 100,
                is_downed: false,
            },
            role: MedicAllyRole::ObjectiveCarrier,
        },
    ];
    let pocket = medic.step_full(&MedicSkillInput {
        pocket_allies: &pocket_allies,
        ..MedicSkillInput::from_base(base_ok)
    });
    assert!(matches!(
        pocket,
        ClassAction::MoveAndUse {
            weapon_id,
            attack: true,
            aim_override: Some(aim),
            ..
        } if weapon_id == WP_MEDKIT as u8 && (aim.x - 180.0).abs() < 1.0
    ));

    // 2. Prioritizes downed PlantingOrBuildingEngineer over slightly closer standard downed ally,
    //    then immediately drops a post-revive medpack once stood up.
    let downed_allies = [
        PocketMedicAllyInfo {
            base: MedicAllyInfo {
                entity_id: 10,
                pos: Vec3::new(200.0, 0.0, 0.0),
                health: 0,
                max_health: 100,
                is_downed: true,
            },
            role: MedicAllyRole::Standard,
        },
        PocketMedicAllyInfo {
            base: MedicAllyInfo {
                entity_id: 11,
                pos: Vec3::new(260.0, 0.0, 0.0),
                health: 0,
                max_health: 100,
                is_downed: true,
            },
            role: MedicAllyRole::PlantingOrBuildingEngineer,
        },
    ];
    let rev = medic.step_full(&MedicSkillInput {
        pocket_allies: &downed_allies,
        ..MedicSkillInput::from_base(base_ok)
    });
    assert!(matches!(
        rev,
        ClassAction::MoveAndUse {
            weapon_id,
            aim_override: Some(aim),
            ..
        } if weapon_id == WP_MEDIC_SYRINGE as u8 && (aim.x - 260.0).abs() < 1.0
    ));

    let revived_eng = [PocketMedicAllyInfo {
        base: MedicAllyInfo {
            entity_id: 11,
            pos: Vec3::new(48.0, 0.0, 0.0),
            health: 50,
            max_health: 100,
            is_downed: false,
        },
        role: MedicAllyRole::PlantingOrBuildingEngineer,
    }];
    let post_revive_pack = medic.step_full(&MedicSkillInput {
        pocket_allies: &revived_eng,
        ..MedicSkillInput::from_base(base_ok)
    });
    assert!(matches!(
        post_revive_pack,
        ClassAction::MoveAndUse {
            weapon_id,
            attack: true,
            ..
        } if weapon_id == WP_MEDKIT as u8
    ));

    // 3. Safe self-overheal drops medkit when enabled and below Medic overheal cap (+12.5%).
    let mut fresh_medic = MedicBrain::new();
    let overheal = fresh_medic.step_full(&MedicSkillInput {
        allow_self_overheal: true,
        ..MedicSkillInput::from_base(base_ok)
    });
    assert!(matches!(
        overheal,
        ClassAction::MoveAndUse {
            weapon_id,
            attack: true,
            ..
        } if weapon_id == WP_MEDKIT as u8
    ));

    // 4. Adrenaline activates when unlocked during an objective carrier escort.
    let adren = fresh_medic.step_full(&MedicSkillInput {
        escorting_objective_carrier: true,
        ..MedicSkillInput::from_base(MedicTickInput {
            has_adrenaline_unlock: true,
            ..base_ok
        })
    });
    assert_eq!(adren, ClassAction::ActivateAdrenaline);
}
