use std::collections::HashMap;

use etgold_bsp::BspEntity;
use glam::Vec3;

use super::*;
use crate::bots::lifecycle::BotClass;
use crate::bots::path::BotTeam;
use crate::bots::scheduler::TeamBlackboard;

fn ent(pairs: &[(&str, &str)]) -> BspEntity {
    let mut properties = HashMap::new();
    for &(k, v) in pairs {
        properties.insert(k.to_owned(), v.to_owned());
    }
    BspEntity { properties }
}

fn base_ctx(team: BotTeam, class: BotClass) -> ClassicBotContext {
    ClassicBotContext {
        client_num: 1,
        team,
        class,
        origin: Vec3::ZERO,
        health: 100,
        max_health: 100,
        ammo_fraction: 1.0,
        carrying_goal_id: None,
        has_dynamite: true,
        has_satchel: true,
        squad_anchor: None,
        now_ms: 10_000,
    }
}

#[test]
fn zero_script_discovery_synthesizes_goldrush_and_radar_style_entities() {
    let entities = vec![
        ent(&[
            ("classname", "trigger_objective_info"),
            ("target", "tank_body"),
            ("track", "Allied Tank"),
            ("spawnflags", "18"),
            ("origin", "200 0 0"),
        ]),
        ent(&[
            ("classname", "script_mover"),
            ("targetname", "tank_body"),
            ("scriptname", "tank"),
        ]),
        ent(&[
            ("classname", "trigger_objective_info"),
            ("target", "allied_cp"),
            ("track", "Command Post"),
            ("spawnflags", "4"),
            ("origin", "400 100 0"),
        ]),
        ent(&[
            ("classname", "func_constructible"),
            ("targetname", "allied_cp"),
        ]),
        ent(&[
            ("classname", "trigger_objective_info"),
            ("target", "main_radar"),
            ("track", "West Radar"),
            ("spawnflags", "1"),
            ("origin", "900 300 0"),
        ]),
        ent(&[
            ("classname", "func_explosive"),
            ("targetname", "main_radar"),
            ("spawnflags", "16"),
        ]),
        ent(&[
            ("classname", "team_WOLF_checkpoint"),
            ("targetname", "forward_flag"),
            ("spawnflags", "1"),
            ("origin", "500 -200 0"),
        ]),
        ent(&[
            ("classname", "team_WOLF_objective"),
            ("description", "Allied Base"),
            ("spawnflags", "2"),
            ("origin", "-1000 0 0"),
        ]),
        ent(&[
            ("classname", "team_WOLF_objective"),
            ("description", "Forward Bunker"),
            ("spawnflags", "2"),
            ("origin", "480 -180 0"),
        ]),
        ent(&[
            ("classname", "team_CTF_redflag"),
            ("message", "Gold Crate"),
            ("origin", "1200 0 0"),
        ]),
        ent(&[
            ("classname", "trigger_flagonly_multiple"),
            ("targetname", "truck_dropoff"),
            ("spawnflags", "2"),
            ("origin", "1500 0 0"),
        ]),
        ent(&[
            ("classname", "misc_mg42"),
            ("targetname", "axis_mg42"),
            ("origin", "700 400 64"),
            ("angle", "180"),
            ("harc", "60"),
        ]),
        ent(&[
            ("classname", "trigger_heal"),
            ("targetname", "health_cab"),
            ("origin", "100 100 0"),
            ("healthtotal", "25"),
        ]),
        ent(&[
            ("classname", "trigger_ammo"),
            ("targetname", "ammo_cab"),
            ("origin", "140 100 0"),
            ("ammototal", "25"),
        ]),
        ent(&[
            ("classname", "func_button"),
            ("target", "depot_gate"),
            ("origin", "300 -100 32"),
        ]),
    ];

    let map_goals = discover_classic_goals(&entities);
    assert_eq!(map_goals.spawns.len(), 2);
    assert!(
        map_goals
            .goals
            .iter()
            .any(|g| matches!(g.kind, ClassicGoalKind::EscortVehicle { .. }))
    );
    assert!(map_goals.goals.iter().any(|g| matches!(
        g.kind,
        ClassicGoalKind::BuildConstructible {
            is_command_post: true,
            ..
        }
    )));
    assert!(map_goals.goals.iter().any(|g| matches!(
        g.kind,
        ClassicGoalKind::PlantExplosive {
            covert_satchel_ok: true,
            ..
        }
    )));
    assert!(map_goals.goals.iter().any(|g| matches!(
        g.kind,
        ClassicGoalKind::CarryableFlag {
            paired_dropoff_id: Some(_),
            ..
        }
    )));
    assert!(
        map_goals
            .goals
            .iter()
            .any(|g| matches!(g.kind, ClassicGoalKind::StaticEmplacement { .. }))
    );
    assert!(map_goals.goals.iter().any(|g| matches!(
        g.kind,
        ClassicGoalKind::Cabinet {
            kind: CabinetKind::Health,
            ..
        }
    )));
    assert!(
        map_goals
            .goals
            .iter()
            .any(|g| matches!(g.kind, ClassicGoalKind::InteractiveSwitch { .. }))
    );

    let spawn = map_goals
        .select_optimal_spawn(BotTeam::Allies)
        .expect("allied spawn");
    assert_eq!(spawn.name, "Forward Bunker");
}

#[test]
fn bot_toml_hints_augment_zero_script_goals_cleanly() {
    let toml = r#"
        # Custom hints for a community map
        [[spot]]
        name = "church_snipe"
        kind = "snipe"
        team = "axis"
        class = "covertops"
        pos = [128.0, 256.0, 96.0]
        aim = [1.0, 0.0, 0.0]
        priority = 0.95
        max_users = 1

        [[spot]]
        name = "bridge_mortar"
        kind = "mortar"
        team = "allies"
        class = "soldier"
        pos = [-512.0, 64.0, 32.0]
        priority = 0.80
    "#;
    let hints = ClassicBotHints::parse_toml(toml).expect("parse .bot.toml");
    assert_eq!(hints.spots.len(), 2);
    assert_eq!(hints.spots[0].kind, BotHintSpotKind::Snipe);
    assert_eq!(hints.spots[0].preferred_class, Some(BotClass::CovertOps));

    let mut map_goals = ClassicMapGoals::default();
    map_goals.apply_hints(&hints);
    let mut bb = TeamBlackboard::new();
    map_goals.configure_blackboard_caps(&mut bb);

    let ctx = base_ctx(BotTeam::Axis, BotClass::CovertOps);
    let decision = map_goals
        .select_goal(&ctx, &bb, ClassicGameMode::Objective)
        .expect("snipe spot decision");
    assert_eq!(decision.action, ClassicActionKind::HoldTacticalSpot);
    assert_eq!(decision.target_pos, Vec3::new(128.0, 256.0, 96.0));
}

#[test]
fn carryable_lifecycle_pickup_deliver_escort_and_return() {
    let entities = vec![
        ent(&[
            ("classname", "team_CTF_redflag"),
            ("message", "Secret Docs"),
            ("origin", "100 0 0"),
        ]),
        ent(&[
            ("classname", "trigger_flagonly_multiple"),
            ("targetname", "transmitter"),
            ("spawnflags", "2"),
            ("origin", "800 0 0"),
        ]),
    ];
    let mut map_goals = discover_classic_goals(&entities);
    let bb = TeamBlackboard::new();

    let allied_ctx = base_ctx(BotTeam::Allies, BotClass::Medic);
    let pick = map_goals
        .select_goal(&allied_ctx, &bb, ClassicGameMode::Objective)
        .expect("pickup");
    assert_eq!(pick.action, ClassicActionKind::PickupCarryable);

    let mut carrier_ctx = allied_ctx;
    carrier_ctx.carrying_goal_id = Some(pick.goal_id);
    let deliver = map_goals
        .select_goal(&carrier_ctx, &bb, ClassicGameMode::Objective)
        .expect("deliver");
    assert_eq!(deliver.action, ClassicActionKind::DeliverCarryable);
    assert_eq!(deliver.target_pos, Vec3::new(800.0, 0.0, 0.0));

    if let Some(goal) = map_goals.goal_mut(pick.goal_id)
        && let ClassicGoalKind::CarryableFlag { state, .. } = &mut goal.kind
    {
        *state = CarryableState::Carried {
            carrier_slot: 1,
            carrier_team: BotTeam::Allies,
            pos: Vec3::new(400.0, 0.0, 0.0),
        };
    }
    let mut teammate_ctx = base_ctx(BotTeam::Allies, BotClass::Soldier);
    teammate_ctx.client_num = 2;
    let escort = map_goals
        .select_goal(&teammate_ctx, &bb, ClassicGameMode::Objective)
        .expect("escort");
    assert_eq!(escort.action, ClassicActionKind::EscortCarrier);

    let mut axis_ctx = base_ctx(BotTeam::Axis, BotClass::Soldier);
    axis_ctx.client_num = 3;
    let chase = map_goals
        .select_goal(&axis_ctx, &bb, ClassicGameMode::Objective)
        .expect("chase");
    assert_eq!(chase.action, ClassicActionKind::ReturnDroppedCarryable);
}

#[test]
fn engineer_defuses_hostile_dynamite_repairs_tank_and_uses_cabinets() {
    let entities = vec![
        ent(&[
            ("classname", "trigger_objective_info"),
            ("target", "tank_body"),
            ("track", "Allied Tank"),
            ("spawnflags", "18"),
            ("origin", "200 0 0"),
        ]),
        ent(&[
            ("classname", "script_mover"),
            ("targetname", "tank_body"),
            ("scriptname", "tank"),
        ]),
        ent(&[
            ("classname", "trigger_heal"),
            ("origin", "50 0 0"),
            ("healthtotal", "20"),
        ]),
    ];
    let mut map_goals = discover_classic_goals(&entities);
    let bb = TeamBlackboard::new();

    let tank_id = map_goals
        .goals
        .iter_mut()
        .find_map(|g| {
            if let ClassicGoalKind::EscortVehicle { damaged, .. } = &mut g.kind {
                *damaged = true;
                Some(g.id)
            } else {
                None
            }
        })
        .expect("tank");
    let eng_ctx = base_ctx(BotTeam::Allies, BotClass::Engineer);
    let repair = map_goals
        .select_goal(&eng_ctx, &bb, ClassicGameMode::Stopwatch)
        .expect("repair");
    assert_eq!(repair.action, ClassicActionKind::RepairVehicle);

    map_goals.armed_dynamite.push(ArmedDynamite {
        goal_id: tank_id,
        planter_team: BotTeam::Axis,
        pos: Vec3::new(150.0, 0.0, 0.0),
        fuse_remaining_ms: 8_000,
    });
    let defuse = map_goals
        .select_goal(&eng_ctx, &bb, ClassicGameMode::Stopwatch)
        .expect("defuse");
    assert_eq!(defuse.action, ClassicActionKind::DefuseHostileDynamite);

    map_goals.armed_dynamite.clear();
    let mut hurt_axis = base_ctx(BotTeam::Axis, BotClass::Medic);
    hurt_axis.health = 25;
    let cab = map_goals
        .select_goal(&hurt_axis, &bb, ClassicGameMode::Campaign)
        .expect("health cabinet");
    assert_eq!(cab.action, ClassicActionKind::UseHealthCabinet);
}

#[test]
fn mg42_controller_scans_arc_manages_heat_and_dismounts_when_flanked() {
    let mut ctrl = EmplacementController::new(EmplacementArcParams {
        center_yaw_deg: 0.0,
        half_h_arc_deg: 55.0,
        min_pitch_deg: -30.0,
        max_pitch_deg: 30.0,
    });

    let idle = ctrl.step(&EmplacementStepInput {
        gunner_pos: Vec3::ZERO,
        dt_ms: 500,
        barrel_heat: 0.0,
        intact: true,
        health_fraction: 1.0,
        visible_enemies: &[],
        incoming_damage_dir: None,
    });
    assert!(!idle.fire);
    assert!(!idle.dismount);
    assert!(
        ctrl.arc
            .contains_angles(idle.aim_angles_deg[0], idle.aim_angles_deg[1])
    );

    let engage = ctrl.step(&EmplacementStepInput {
        gunner_pos: Vec3::ZERO,
        dt_ms: 50,
        barrel_heat: 0.4,
        intact: true,
        health_fraction: 1.0,
        visible_enemies: &[Vec3::new(400.0, 50.0, 0.0)],
        incoming_damage_dir: None,
    });
    assert!(engage.fire);
    assert!(!engage.dismount);

    let hot = ctrl.step(&EmplacementStepInput {
        gunner_pos: Vec3::ZERO,
        dt_ms: 50,
        barrel_heat: 0.90,
        intact: true,
        health_fraction: 1.0,
        visible_enemies: &[Vec3::new(400.0, 50.0, 0.0)],
        incoming_damage_dir: None,
    });
    assert!(!hot.fire);
    assert!(!hot.dismount);

    let flanked = ctrl.step(&EmplacementStepInput {
        gunner_pos: Vec3::ZERO,
        dt_ms: 50,
        barrel_heat: 0.2,
        intact: true,
        health_fraction: 0.8,
        visible_enemies: &[],
        incoming_damage_dir: Some(Vec3::new(-1.0, 0.0, 0.0)),
    });
    assert!(flanked.dismount);
    assert_eq!(
        flanked.dismount_reason,
        Some(EmplacementDismountReason::FlankedOutsideArc)
    );
}

#[test]
fn lms_mode_uses_cohesive_squad_roaming() {
    let map_goals = ClassicMapGoals {
        roam_anchors: vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1024.0, 0.0, 0.0),
            Vec3::new(1024.0, 1024.0, 0.0),
        ],
        ..ClassicMapGoals::default()
    };
    let bb = TeamBlackboard::new();
    let mut ctx = base_ctx(BotTeam::Axis, BotClass::Soldier);
    ctx.squad_anchor = Some(Vec3::new(900.0, 0.0, 0.0));

    let regroup = map_goals
        .select_goal(&ctx, &bb, ClassicGameMode::LastManStanding)
        .expect("lms regroup");
    assert_eq!(regroup.action, ClassicActionKind::LmsSquadRoam);
    assert_eq!(regroup.target_pos, Vec3::new(900.0, 0.0, 0.0));

    ctx.origin = Vec3::new(850.0, 0.0, 0.0);
    let roam = map_goals
        .select_goal(&ctx, &bb, ClassicGameMode::LastManStanding)
        .expect("lms roam");
    assert_eq!(roam.action, ClassicActionKind::LmsSquadRoam);
    assert!(map_goals.roam_anchors.contains(&roam.target_pos));
}
