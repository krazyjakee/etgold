use std::time::{SystemTime, UNIX_EPOCH};

use etgold_net::PlayerState;
use etgold_physics::bg_classes::{WP_DYNAMITE, WP_MP40, WP_PLIERS, WP_THOMPSON};
use etgold_physics::{EgwCollisionWorld, PERS_TEAM, PmType, STAT_HEALTH, STAT_PLAYER_CLASS};
use etgold_vfs::{Vfs, VfsConfig};

use super::*;
use crate::bots::classic_modes::{BotHintSpotKind, ClassicBotHints};
use crate::bots::runtime::{BotPlayerObservation, BotRuntime, BotWorldContext};

fn give_weapon_bit(weapons: &mut [i32; 2], weapon: i32) {
    if (0..64).contains(&weapon) {
        weapons[(weapon >> 5) as usize] |= 1 << (weapon & 31);
    }
}

fn make_player_obs(
    slot_idx: usize,
    team: BotTeam,
    class: BotClass,
    origin: Vec3,
    world: &EgwCollisionWorld,
) -> BotPlayerObservation {
    let mut ps = PlayerState {
        pm_type: PmType::Normal as i32,
        origin,
        weapon: if team == BotTeam::Axis {
            WP_MP40
        } else {
            WP_THOMPSON
        },
        class_weapon_time: -60_000,
        ..PlayerState::default()
    };
    ps.stats[STAT_HEALTH] = 100;
    ps.stats[STAT_PLAYER_CLASS] = match class {
        BotClass::Soldier => 0,
        BotClass::Medic => 1,
        BotClass::Engineer => 2,
        BotClass::FieldOps => 3,
        BotClass::CovertOps => 4,
    };
    ps.persistant[PERS_TEAM] = match team {
        BotTeam::Axis => 1,
        BotTeam::Allies => 2,
        BotTeam::Spectator => 3,
    };
    give_weapon_bit(&mut ps.weapons, ps.weapon);
    if class == BotClass::Engineer {
        give_weapon_bit(&mut ps.weapons, WP_DYNAMITE);
        give_weapon_bit(&mut ps.weapons, WP_PLIERS);
    }
    BotPlayerObservation::from_player_state(slot_idx, true, ps, None, world)
}

#[test]
fn engineer_crosses_blast_radius_and_works_on_the_charge_while_time_allows() {
    use crate::bots::{HazardKind, WorldHazard};
    use etgold_net::buttons::BUTTON_ATTACK;

    let gate = Vec3::new(5200.0, -5400.0, 64.0);
    let entities = assault_map_entities(gate, false);
    let objectives = MapObjectives::from_entity_string(&entities).bot_targets();
    let world = EgwCollisionWorld::empty();
    let mut runtime = BotRuntime::new();
    runtime.egw_objective_map = Some(EgwObjectiveMap::from_entity_string(&entities));
    runtime
        .manager
        .register_bot_slot(0, BotTeam::Axis, Some(BotClass::Engineer), None, true)
        .unwrap();
    runtime.on_bot_added(0);

    // The host reports the same charge as both a job and a hazard.
    let pos = gate - Vec3::X * 64.0;
    let mut step = |tick: u64, distance: f32, fuse: u32, extra: Option<WorldHazard>| {
        let origin = pos - Vec3::X * distance + Vec3::Z * 24.0;
        let mut eng = make_player_obs(0, BotTeam::Axis, BotClass::Engineer, origin, &world);
        let eye = origin + Vec3::Z * eng.posture.eye_height();
        let (pitch, yaw) = crate::bots::locomotion::look_angles_to(eye, pos + Vec3::Z * 4.0);
        eng.view_angles = Vec3::new(pitch, yaw, 0.0);
        eng.weapon = WP_PLIERS as u8;
        let mut hazards = vec![WorldHazard {
            kind: HazardKind::ArmedDynamite,
            origin: pos,
            radius: 384.0,
            fuse_remaining_ms: Some(fuse),
        }];
        hazards.extend(extra);
        let ctx = BotWorldContext {
            tick,
            level_time_ms: 1_000 + tick as i32 * 50,
            dt_ms: 50,
            sv_fps: 20,
            human_count: 1,
            friendly_fire: false,
            world: &world,
            navmesh: None,
            players: &[eng],
            vehicles: &[],
            smoke_clouds: &[],
            hazards: &hazards,
            pickups: &[],
            armed_dynamite: &[ArmedDynamite {
                goal_id: 1,
                planter_team: BotTeam::Allies,
                pos,
                fuse_remaining_ms: fuse,
            }],
            unarmed_dynamite: &[],
            team_landmines: (0, 0),
            map_objectives: &objectives,
            capture_flags: &[],
            carryable_tasks: &[],
            mg42_emplacements: &[],
        };
        let batch = runtime.step_tick(&ctx, None, None);
        let goal = runtime.manager.agent(0).unwrap().goal.unwrap();
        (goal, batch.actions.into_iter().next().unwrap().cmd)
    };

    for (tick, distance) in [(0, 480.0), (1, 240.0), (2, 80.0)] {
        let (goal, cmd) = step(tick, distance, 20_000, None);
        assert_eq!(goal, pos);
        assert_eq!(cmd.buttons & BUTTON_ATTACK, 0);
    }
    let (goal, cmd) = step(3, 40.0, 19_000, None);
    assert_eq!(goal, pos);
    assert_eq!(cmd.weapon, WP_PLIERS as u8);
    assert_ne!(cmd.buttons & BUTTON_ATTACK, 0);
    assert_eq!((cmd.forward_move, cmd.right_move), (0, 0));

    let grenade = WorldHazard {
        kind: HazardKind::LiveGrenade,
        origin: pos,
        radius: 256.0,
        fuse_remaining_ms: Some(400),
    };
    let (escape, _) = step(4, 40.0, 18_950, Some(grenade));
    assert!(escape.x < pos.x - 256.0);
    let second_charge = WorldHazard {
        kind: HazardKind::ArmedDynamite,
        ..grenade
    };
    let (escape, _) = step(5, 40.0, 18_900, Some(second_charge));
    assert!(escape.x < pos.x - 256.0);
    let (escape, _) = step(6, 40.0, 1_000, None);
    assert!(escape.x < pos.x - 384.0);
}

#[test]
fn cross_map_win_objectives_beyond_6000u_assigned_for_engineers_and_non_engineers() {
    let far_win_pos = Vec3::new(14_000.0, 0.0, 0.0);
    let ent_str = assault_map_entities(far_win_pos, true);
    let obj_map = EgwObjectiveMap::from_entity_string(&ent_str);
    let live_objs = MapObjectives::from_entity_string(&ent_str).bot_targets();

    // 1. Direct director check: > 6000u away, Engineer, CovertOps (satchel), Medic, and Soldier
    //    all target the cross-map win objective cleanly.
    let bots = vec![
        mk_profile(0, BotTeam::Allies, BotClass::Engineer, Vec3::ZERO),
        mk_profile(
            1,
            BotTeam::Allies,
            BotClass::Medic,
            Vec3::new(60.0, 0.0, 0.0),
        ),
        mk_profile(
            2,
            BotTeam::Allies,
            BotClass::Soldier,
            Vec3::new(120.0, 0.0, 0.0),
        ),
        mk_profile(
            3,
            BotTeam::Allies,
            BotClass::CovertOps,
            Vec3::new(180.0, 0.0, 0.0),
        ),
    ];
    let plan =
        EgwObjectiveDirector.plan_team(&obj_map, BotTeam::Allies, &bots, &live_objs, &[], &[]);
    assert_eq!(plan.len(), 4);

    let eng = plan.iter().find(|a| a.client_num == 0).unwrap();
    assert!(matches!(
        &eng.directive,
        EgwObjectiveDirective::DestroyObjective {
            objective_id,
            is_win_objective: true,
            ..
        } if objective_id == "primary_target"
    ));
    assert!(eng.directive.target_pos().distance(far_win_pos) <= 1.0);

    let cov = plan.iter().find(|a| a.client_num == 3).unwrap();
    assert!(matches!(
        &cov.directive,
        EgwObjectiveDirective::DestroyObjective {
            objective_id,
            satchel_ok: true,
            is_win_objective: true,
            ..
        } if objective_id == "primary_target"
    ));

    let soldier = plan.iter().find(|a| a.client_num == 2).unwrap();
    assert!(soldier.directive.target_pos().distance(far_win_pos) <= 600.0);

    // 2. End-to-end BotRuntime check: Engineer & Soldier at origin navigate cross-map (>6000u)
    //    toward the 14,000u win objective with `territory_engine = None`.
    let world = EgwCollisionWorld::empty();
    let vfs = Vfs::mount(VfsConfig::new(
        std::env::temp_dir(),
        std::env::temp_dir(),
        "etgold_test_nonexistent_game",
    ))
    .expect("mount empty vfs");

    let mut runtime = BotRuntime::new();
    runtime.scheduler.config.sleep_when_empty = false;
    runtime
        .manager
        .register_bot_slot(0, BotTeam::Allies, Some(BotClass::Engineer), None, true)
        .expect("register eng");
    runtime.on_bot_added(0);
    runtime
        .manager
        .register_bot_slot(1, BotTeam::Allies, Some(BotClass::Medic), None, true)
        .expect("register medic");
    runtime.on_bot_added(1);
    runtime
        .manager
        .register_bot_slot(2, BotTeam::Allies, Some(BotClass::Soldier), None, true)
        .expect("register soldier");
    runtime.on_bot_added(2);
    runtime.on_map_change("custom_crossmap", &ent_str, 2, false, &vfs);
    assert!(runtime.egw_objective_map.is_some());

    let players = vec![
        make_player_obs(0, BotTeam::Allies, BotClass::Engineer, Vec3::ZERO, &world),
        make_player_obs(
            1,
            BotTeam::Allies,
            BotClass::Medic,
            Vec3::new(32.0, 0.0, 0.0),
            &world,
        ),
        make_player_obs(
            2,
            BotTeam::Allies,
            BotClass::Soldier,
            Vec3::new(64.0, 0.0, 0.0),
            &world,
        ),
    ];
    let ctx = BotWorldContext {
        tick: 0,
        level_time_ms: 1_000,
        dt_ms: 50,
        sv_fps: 20,
        human_count: 1,
        friendly_fire: false,
        world: &world,
        navmesh: None,
        players: &players,
        vehicles: &[],
        smoke_clouds: &[],
        hazards: &[],
        pickups: &[],
        armed_dynamite: &[],
        unarmed_dynamite: &[],
        team_landmines: (0, 0),
        map_objectives: &live_objs,
        capture_flags: &[],
        carryable_tasks: &[],
        mg42_emplacements: &[],
    };
    let batch = runtime.step_tick(&ctx, None, None);
    assert!(!batch.hibernating);
    assert_eq!(batch.actions.len(), 3);

    let eng_goal = runtime
        .manager
        .agent(0)
        .and_then(|a| a.goal)
        .expect("eng goal");
    assert!(
        eng_goal.distance(far_win_pos) <= 16.0,
        "engineer must navigate cross-map >6000u to win objective, got {eng_goal:?}"
    );
    assert!(
        runtime
            .debug_job_label(0)
            .starts_with("ObjDestroy@primary_target"),
        "unexpected eng job label: {}",
        runtime.debug_job_label(0)
    );
    assert!(
        runtime
            .debug_job_label(1)
            .starts_with("ObjEscort@primary_target"),
        "medic should escort attacking engineer, got {}",
        runtime.debug_job_label(1)
    );

    let sol_goal = runtime
        .manager
        .agent(2)
        .and_then(|a| a.goal)
        .expect("soldier goal");
    assert!(
        sol_goal.distance(far_win_pos) <= 600.0,
        "non-engineer must push cross-map >6000u win objective, got {sol_goal:?}"
    );

    // 3. Once the Engineer arrives within close work range, `EngineerBrain` selects `WP_DYNAMITE`.
    let mut close_players = vec![
        make_player_obs(
            0,
            BotTeam::Allies,
            BotClass::Engineer,
            far_win_pos - Vec3::new(60.0, 0.0, 0.0),
            &world,
        ),
        make_player_obs(
            1,
            BotTeam::Allies,
            BotClass::Medic,
            far_win_pos - Vec3::new(140.0, 0.0, 0.0),
            &world,
        ),
        make_player_obs(
            2,
            BotTeam::Allies,
            BotClass::Soldier,
            far_win_pos - Vec3::new(200.0, 0.0, 0.0),
            &world,
        ),
    ];
    // Start aligned so the motion controller doesn't suppress the interaction during a turn.
    let engineer = &mut close_players[0];
    let eye = engineer.origin + Vec3::Z * engineer.posture.eye_height();
    let (pitch, yaw) = crate::bots::locomotion::look_angles_to(eye, far_win_pos);
    engineer.view_angles = Vec3::new(pitch, yaw, 0.0);
    engineer.weapon = WP_DYNAMITE as u8;
    let close_ctx = BotWorldContext {
        tick: 1,
        level_time_ms: 1_050,
        players: &close_players,
        ..ctx
    };
    let close_batch = runtime.step_tick(&close_ctx, None, None);
    let eng_action = close_batch
        .actions
        .iter()
        .find(|a| a.slot_idx == 0)
        .expect("eng action");
    assert_eq!(
        eng_action.cmd.weapon, WP_DYNAMITE as u8,
        "engineer should plant dynamite once within reach of the cross-map win objective"
    );

    assert_ne!(
        eng_action.cmd.buttons & etgold_net::buttons::BUTTON_ATTACK,
        0
    );

    // The player state confirms the press. A held input would freeze the pmove delay.
    let mut active = close_players.clone();
    active[0].weaponstate = etgold_physics::WeaponState::Firing as i32;
    active[0].weapon_delay = 200;
    let pending_ctx = BotWorldContext {
        tick: 2,
        level_time_ms: 1_100,
        players: &active,
        ..close_ctx
    };
    let batch = runtime.step_tick(&pending_ctx, None, None);
    let cmd = &batch.actions.iter().find(|a| a.slot_idx == 0).unwrap().cmd;
    assert_eq!(cmd.weapon, WP_DYNAMITE as u8);
    assert_eq!(cmd.buttons & etgold_net::buttons::BUTTON_ATTACK, 0);

    // Ignore a closer enemy placement. Follow the friendly entity while recharging.
    let mut placed = close_players.clone();
    placed[0].class_weapon_time = 1_300;
    let unarmed = [
        (BotTeam::Axis, placed[0].origin),
        (BotTeam::Allies, far_win_pos - Vec3::X * 30.0),
    ];
    let placed_ctx = BotWorldContext {
        tick: 3,
        level_time_ms: 1_350,
        players: &placed,
        unarmed_dynamite: &unarmed,
        ..pending_ctx
    };
    let batch = runtime.step_tick(&placed_ctx, None, None);
    let cmd = &batch.actions.iter().find(|a| a.slot_idx == 0).unwrap().cmd;
    assert_eq!(cmd.weapon, WP_PLIERS as u8);
}

#[test]
fn bot_toml_overrides_and_hint_spots_apply_consistently_for_egw_objective_maps() {
    let ent_str = r#"
{
"classname" "worldspawn"
"egw_defending_team" "axis"
"egw_win_objectives" "gate;radar"
}
{
"classname" "egw_objective"
"objective_id" "gate"
"origin" "2000 0 0"
"kind" "destructible"
"team" "axis"
"radius" "160"
}
{
"classname" "egw_objective"
"objective_id" "radar"
"origin" "6000 0 0"
"kind" "destructible"
"team" "axis"
"radius" "160"
}
{
"classname" "egw_objective"
"objective_id" "side_depot"
"origin" "9000 0 0"
"kind" "destructible"
"team" "axis"
"radius" "160"
}
"#;
    let toml = r#"
[objectives]
defending_team = "axis"
win_objectives = ["side_depot", "radar"]
offense_ratio = 0.90
defense_ratio = 0.90

[[objective]]
id = "gate"
enabled = false

[[objective]]
id = "side_depot"
win = true
order = 0
priority = 2.5
perimeter_radius = 480.0

[[spot]]
name = "ridge_sniper"
kind = "snipe"
team = "axis"
class = "covertops"
pos = [8600.0, 320.0, 128.0]
aim = [-1.0, 0.0, 0.0]
priority = 1.0
max_users = 1
"#;

    let hints = ClassicBotHints::parse_toml(toml).expect("parse objective .bot.toml");
    assert_eq!(hints.spots.len(), 1);
    assert_eq!(hints.objectives.overrides.len(), 2);
    assert_eq!(
        hints.objectives.win_objectives.as_deref(),
        Some(&["side_depot".to_owned(), "radar".to_owned()][..])
    );

    // Verify end-to-end VFS loading via `BotRuntime::on_map_change` using an isolated temp dir.
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let temp_root = std::env::temp_dir().join(format!("etgold_bot_toml_test_{unique}"));
    let maps_dir = temp_root.join("etmain").join("maps");
    std::fs::create_dir_all(&maps_dir).expect("create temp maps dir");
    std::fs::write(maps_dir.join("custom_assault.bot.toml"), toml).expect("write .bot.toml");

    let vfs = Vfs::mount(VfsConfig::new(&temp_root, &temp_root, "etmain")).expect("mount vfs");
    let mut runtime = BotRuntime::new();
    runtime.on_map_change("custom_assault", ent_str, 2, false, &vfs);
    let _ = std::fs::remove_dir_all(&temp_root);

    let obj_map = runtime
        .egw_objective_map
        .as_ref()
        .expect("egw_objective_map populated");
    assert!(!obj_map.objective_by_id("gate").unwrap().enabled);
    let depot = obj_map.objective_by_id("side_depot").unwrap();
    assert!(depot.is_win_objective);
    assert_eq!(depot.order, 0);
    assert!((depot.perimeter_radius - 480.0).abs() < 1e-3);
    assert_eq!(obj_map.hint_spots.len(), 1);

    let live_objs = MapObjectives::from_entity_string(ent_str).bot_targets();
    let bots = vec![
        mk_profile(1, BotTeam::Allies, BotClass::Engineer, Vec3::ZERO),
        mk_profile(
            2,
            BotTeam::Axis,
            BotClass::CovertOps,
            Vec3::new(8500.0, 200.0, 128.0),
        ),
        mk_profile(
            3,
            BotTeam::Axis,
            BotClass::Soldier,
            Vec3::new(8900.0, 0.0, 0.0),
        ),
        mk_profile(
            4,
            BotTeam::Axis,
            BotClass::Medic,
            Vec3::new(8950.0, 50.0, 0.0),
        ),
    ];

    let allies_plan =
        EgwObjectiveDirector.plan_team(obj_map, BotTeam::Allies, &bots, &live_objs, &[], &[]);
    let eng = allies_plan.iter().find(|a| a.client_num == 1).unwrap();
    assert!(matches!(
        &eng.directive,
        EgwObjectiveDirective::DestroyObjective {
            objective_id,
            is_win_objective: true,
            ..
        } if objective_id == "side_depot"
    ));

    let axis_plan =
        EgwObjectiveDirector.plan_team(obj_map, BotTeam::Axis, &bots, &live_objs, &[], &[]);
    let cov = axis_plan.iter().find(|a| a.client_num == 2).unwrap();
    assert!(matches!(
        &cov.directive,
        EgwObjectiveDirective::HoldHintSpot {
            spot_name,
            kind: BotHintSpotKind::Snipe,
            ..
        } if spot_name == "ridge_sniper"
    ));
    // Disabled `gate` is never targeted, and the top-priority `side_depot` receives a defender
    // positioned on its overridden 480u perimeter ring.
    assert!(
        axis_plan
            .iter()
            .all(|a| a.directive.target_label() != "gate")
    );
    let depot_defender = axis_plan
        .iter()
        .find(|a| a.directive.target_label() == "side_depot")
        .expect("defender assigned to side_depot");
    let depot_dist = depot_defender
        .directive
        .target_pos()
        .distance(Vec3::new(9000.0, 0.0, 0.0));
    assert!(
        (300.0..=485.0).contains(&depot_dist),
        "expected custom 480u perimeter ring, got dist {depot_dist}"
    );
}
