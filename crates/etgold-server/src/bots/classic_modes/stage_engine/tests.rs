use etgold_physics::bg_classes::WP_FLAMETHROWER;

use super::*;
use crate::bots::classic_modes::configstrings::{CS_MAIN_ALLIES_OBJECTIVE, CS_OID_TRIGGERS};
use crate::bots::classic_modes::events::ServerCommandChannel;
use crate::bots::classic_modes::routes::{RouteBranch, RouteNode};
use crate::bots::classic_modes::types::{
    ClassicGoal, ClassicGoalKind, ClassicSpawnPoint, GoalTeamMask,
};
use crate::bots::scheduler::{GoalSlotCaps, blackboard_goal_id};

fn make_oasis_test_goals() -> ClassicMapGoals {
    let mut mg = ClassicMapGoals::default();
    mg.add_goal(ClassicGoal::new(
        blackboard_goal_id("PLANT_Old_City_Wall"),
        "PLANT_Old_City_Wall",
        Vec3::new(200.0, 0.0, 0.0),
        0.85,
        GoalSlotCaps::new(2, 1),
        ClassicGoalKind::PlantExplosive {
            attacker_team: GoalTeamMask::AlliesOnly,
            covert_satchel_ok: false,
            destroyed: false,
        },
    ));
    mg.add_goal(ClassicGoal::new(
        blackboard_goal_id("PLANT_North_Pak"),
        "PLANT_North_Pak",
        Vec3::new(900.0, 200.0, 0.0),
        0.80,
        GoalSlotCaps::new(2, 1),
        ClassicGoalKind::PlantExplosive {
            attacker_team: GoalTeamMask::AlliesOnly,
            covert_satchel_ok: false,
            destroyed: false,
        },
    ));
    mg.add_goal(ClassicGoal::new(
        blackboard_goal_id("PLANT_South_Pak"),
        "PLANT_South_Pak",
        Vec3::new(900.0, -200.0, 0.0),
        0.80,
        GoalSlotCaps::new(2, 1),
        ClassicGoalKind::PlantExplosive {
            attacker_team: GoalTeamMask::AlliesOnly,
            covert_satchel_ok: false,
            destroyed: false,
        },
    ));
    mg.add_goal(ClassicGoal::new(
        blackboard_goal_id("DEFEND_north_1"),
        "DEFEND_north_1",
        Vec3::new(850.0, 180.0, 0.0),
        0.60,
        GoalSlotCaps::new(2, 1),
        ClassicGoalKind::Defend {
            team_mask: GoalTeamMask::AxisOnly,
        },
    ));
    mg.add_goal(ClassicGoal::new(
        blackboard_goal_id("DEFEND_south_1"),
        "DEFEND_south_1",
        Vec3::new(850.0, -180.0, 0.0),
        0.60,
        GoalSlotCaps::new(2, 1),
        ClassicGoalKind::Defend {
            team_mask: GoalTeamMask::AxisOnly,
        },
    ));
    mg.spawns.push(ClassicSpawnPoint {
        id: blackboard_goal_id("sp_allied_camp"),
        entity_index: 1,
        name: "Allied Camp".to_owned(),
        origin: Vec3::new(-500.0, 0.0, 0.0),
        owner: BotTeam::Allies,
        active: true,
    });
    mg.spawns.push(ClassicSpawnPoint {
        id: blackboard_goal_id("sp_old_city"),
        entity_index: 2,
        name: "Old City".to_owned(),
        origin: Vec3::new(300.0, 0.0, 0.0),
        owner: BotTeam::Allies,
        active: false,
    });
    mg.spawns.push(ClassicSpawnPoint {
        id: blackboard_goal_id("sp_garrison"),
        entity_index: 3,
        name: "Garrison".to_owned(),
        origin: Vec3::new(1_200.0, 0.0, 0.0),
        owner: BotTeam::Axis,
        active: true,
    });
    mg.routes.add_node(
        RouteNode::new("ROUTE_old_city_wall", Vec3::new(350.0, 0.0, 0.0)).with_enabled(false),
    );
    mg.routes.add_node(RouteNode::new(
        "ROUTE_tunnel",
        Vec3::new(350.0, -400.0, 0.0),
    ));
    mg.routes.add_goal_route(
        "PLANT_South_Pak",
        vec![
            RouteBranch::new("ROUTE_old_city_wall", 1.0),
            RouteBranch::new("ROUTE_tunnel", 1.0),
        ],
    );
    mg
}

#[test]
fn layer1_zero_script_map_progresses_stages_goals_and_spawns_automatically() {
    let script = r#"
game_manager
{
    spawn
    {
        wm_set_defending_team 0
        wm_number_of_objectives 2
        wm_set_main_objective 1 0
        wm_set_main_objective 1 1
        setautospawn "Allied Camp" 1
        setstate north_pak_toi invisible
        setstate south_pak_toi invisible
    }
}
old_city_wall
{
    death
    {
        wm_announce "Allies have breached the Old City wall!"
        wm_set_main_objective 2 0
        wm_set_main_objective 2 1
        setautospawn "Old City" 1
        setstate old_city_wall_toi invisible
        setstate north_pak_toi default
        setstate south_pak_toi default
    }
}
"#;
    let mut goals = make_oasis_test_goals();
    let mut engine = StageProgressionEngine::new().with_map_script(script);

    let mut targets = StageApplyTargets {
        goals: &mut goals,
        class_manager: None,
        weapon_restrictions: None,
        dynamic_nav: None,
        navmesh: None,
        observer: None,
    };
    engine.on_map_load(0, &mut targets);

    // On load: stage 0, North/South Pak locked invisible, Allies spawn at Allied Camp (1).
    assert_eq!(engine.current_stage(), 0);
    assert!(
        !targets
            .goals
            .goal(blackboard_goal_id("PLANT_North_Pak"))
            .unwrap()
            .active
    );
    assert!(
        targets
            .goals
            .goal(blackboard_goal_id("PLANT_Old_City_Wall"))
            .unwrap()
            .active
    );
    assert_eq!(
        engine.resolve_spawn_command(BotTeam::Allies, BotRoleMask::NONE, targets.goals),
        Some("setspawnpt 1".to_owned())
    );

    // Wall blows -> Layer 1 unlocks North/South Pak, disables Wall, shifts Allies to Old City!
    let mut cs = ClassicConfigstringState::new();
    cs.apply(CS_OID_TRIGGERS + 1, "North Pak");
    cs.apply(CS_MAIN_ALLIES_OBJECTIVE, "2");
    let ev = BotTriggerEvent::ObjectiveAnnouncement {
        channel: ServerCommandChannel::WmAnnounce,
        raw_text: "Allies have breached the Old City wall!".to_owned(),
        clean_text: "Allies have breached the Old City wall!".to_owned(),
        level_time_ms: 20_000,
    };
    let fx = engine.step(20_000, &[ev], Some(&cs), &[], &mut targets);
    assert!(fx.stage_changed);
    assert_eq!(fx.stage_index, 1);
    assert!(
        !targets
            .goals
            .goal(blackboard_goal_id("PLANT_Old_City_Wall"))
            .unwrap()
            .active
    );
    assert!(
        targets
            .goals
            .goal(blackboard_goal_id("PLANT_North_Pak"))
            .unwrap()
            .active
    );
    assert!(
        targets
            .goals
            .goal(blackboard_goal_id("PLANT_South_Pak"))
            .unwrap()
            .active
    );
    assert_eq!(
        engine.resolve_spawn_command(BotTeam::Allies, BotRoleMask::NONE, targets.goals),
        Some("setspawnpt 2".to_owned())
    );
}

#[test]
fn layer2a_bot_toml_v2_drives_full_multi_stage_progression_without_gm() {
    let toml = r#"
[[stage]]
index = 0
name = "wall"
enable_allies = ["PLANT_Old_City_Wall"]
disable_allies = ["PLANT_North_Pak", "PLANT_South_Pak"]
allies_spawn = "Allied Camp"
min_class = ["allies:engineer=2"]

[[trigger]]
name = "wall_blown"
on_announce = "Allies have breached the Old City wall"
once = true
set_stage = 1
disable_allies = ["PLANT_Old_City_Wall"]
enable_allies = ["PLANT_North_Pak", "PLANT_South_Pak"]
set_priority = ["allies:engineer:PLANT_North_Pak=1.0"]
enable_routes = ["ROUTE_old_city_wall"]
set_route_weight = ["PLANT_South_Pak:ROUTE_old_city_wall=5.0"]
set_goal_role = ["DEFEND_north_.*=DEFENDER1", "DEFEND_south_.*=DEFENDER2"]
set_role_quota = ["axis:DEFENDER1:0.5:min=1", "axis:DEFENDER2:0.5:min=1"]
allies_spawn = "2"
min_class = ["allies:engineer=3"]
max_class = ["allies:covertops=1"]
"#;
    let hints = ClassicBotHints::parse_toml(toml).expect("parse v2 toml");
    let mut goals = make_oasis_test_goals();
    let mut class_mgr = ClassManager::new();
    let mut engine = StageProgressionEngine::new().with_hints(hints);

    let mut targets = StageApplyTargets {
        goals: &mut goals,
        class_manager: Some(&mut class_mgr),
        weapon_restrictions: None,
        dynamic_nav: None,
        navmesh: None,
        observer: None,
    };
    engine.on_map_load(0, &mut targets);
    assert_eq!(
        targets
            .class_manager
            .as_ref()
            .unwrap()
            .allies_limits
            .engineer
            .min,
        2
    );
    assert!(
        !targets
            .goals
            .goal(blackboard_goal_id("PLANT_North_Pak"))
            .unwrap()
            .props
            .is_available_for(BotTeam::Allies)
    );

    let ev = BotTriggerEvent::ObjectiveAnnouncement {
        channel: ServerCommandChannel::WmAnnounce,
        raw_text: "Allies have breached the Old City wall!".to_owned(),
        clean_text: "Allies have breached the Old City wall!".to_owned(),
        level_time_ms: 15_000,
    };
    let fx = engine.step(15_000, &[ev], None, &[], &mut targets);
    assert!(fx.stage_changed);
    assert_eq!(fx.stage_index, 1);
    assert!(fx.roles_dirty);
    assert!(
        targets
            .goals
            .goal(blackboard_goal_id("PLANT_North_Pak"))
            .unwrap()
            .props
            .is_available_for(BotTeam::Allies)
    );
    assert_eq!(
        targets
            .goals
            .goal(blackboard_goal_id("DEFEND_north_1"))
            .unwrap()
            .props
            .role_mask,
        BotRoleMask::DEFENDER1
    );
    assert!(
        targets
            .goals
            .routes
            .node("ROUTE_old_city_wall")
            .unwrap()
            .enabled
    );
    assert_eq!(
        targets
            .class_manager
            .as_ref()
            .unwrap()
            .allies_limits
            .engineer
            .min,
        3
    );
    assert_eq!(
        targets
            .class_manager
            .as_ref()
            .unwrap()
            .allies_limits
            .covert_ops
            .max,
        Some(1)
    );
    assert_eq!(
        engine.resolve_spawn_command(BotTeam::Allies, BotRoleMask::NONE, targets.goals),
        Some("setspawnpt 2".to_owned())
    );
}

#[test]
fn layer2b_gm_script_drives_goals_routes_roles_spawns_weapons_and_classes_end_to_end() {
    let gm = r#"
global Map =
{
    Roles =
    {
        AXIS =
        {
            DEFENDER1 = { numbots = 3, minbots = 1, spawnpt = 3 },
            DEFENDER2 = { numbots = 3, minbots = 1 },
        },
    },

    Wall_Destroyed = function( trigger )
    {
        SetAvailableMapGoals( TEAM.ALLIES, false, "PLANT_Old_City_Wall" );
        SetAvailableMapGoals( TEAM.ALLIES, true, { "PLANT_North_Pak", "PLANT_South_Pak" } );
        SetGoalRole( "DEFEND_north_.*", ROLE.DEFENDER1 );
        SetGoalRole( "DEFEND_south_.*", ROLE.DEFENDER2 );
        Util.ChangeSpawn( TEAM.ALLIES, 2 );
        Server.MinClassCount[TEAM.ALLIES][CLASS.ENGINEER] = 3;
        thread( Map.Delayed_Defense );
    },

    Delayed_Defense = function()
    {
        sleep( 1.5 );
        SetGoalPriority( "DEFEND_north_1", 0.92, TEAM.AXIS );
    },
};

global OnMapLoad = function()
{
    SetAvailableMapGoals( TEAM.ALLIES, false, { "PLANT_North_Pak", "PLANT_South_Pak" } );
    WeaponTable.SetWeaponAvailability( CLASS.SOLDIER, WEAPON.FLAMETHROWER, false );
    OnTrigger( "Allies have breached the Old City wall!", Map.Wall_Destroyed );
};

global InitializeRoutes = function()
{
    MapRoutes =
    {
        PLANT_South_Pak =
        {
            ROUTE_AlliedSpawn =
            {
                ROUTE_old_city_wall = { Weight = 6 },
                ROUTE_tunnel = { Weight = 1 },
            },
        },
    };
    Util.Routes( MapRoutes );
};
"#;
    let mut goals = make_oasis_test_goals();
    goals.routes.set_node_enabled("ROUTE_old_city_wall", true);
    let mut class_mgr = ClassManager::new();
    let mut wep_res = WeaponRestrictions::new();
    let mut engine = StageProgressionEngine::new();
    engine.load_gm_script(gm).expect("load gm");

    let mut targets = StageApplyTargets {
        goals: &mut goals,
        class_manager: Some(&mut class_mgr),
        weapon_restrictions: Some(&mut wep_res),
        dynamic_nav: None,
        navmesh: None,
        observer: None,
    };
    let load_fx = engine.on_map_load(1_000, &mut targets);
    assert!(load_fx.warnings.is_empty());
    assert!(load_fx.roles_dirty);
    assert!(
        !targets
            .weapon_restrictions
            .as_ref()
            .unwrap()
            .is_weapon_allowed(BotTeam::Axis, BotClass::Soldier, WP_FLAMETHROWER as u8)
    );
    assert_eq!(
        engine.resolve_spawn_command(BotTeam::Axis, BotRoleMask::DEFENDER1, targets.goals),
        Some("setspawnpt 3".to_owned())
    );

    let ev = BotTriggerEvent::ObjectiveAnnouncement {
        channel: ServerCommandChannel::WmAnnounce,
        raw_text: "Allies have breached the Old City wall!".to_owned(),
        clean_text: "Allies have breached the Old City wall!".to_owned(),
        level_time_ms: 5_000,
    };
    let fx = engine.step(5_000, &[ev], None, &[], &mut targets);
    assert!(fx.warnings.is_empty());
    assert!(
        targets
            .goals
            .goal(blackboard_goal_id("PLANT_North_Pak"))
            .unwrap()
            .props
            .is_available_for(BotTeam::Allies)
    );
    assert_eq!(
        targets
            .class_manager
            .as_ref()
            .unwrap()
            .allies_limits
            .engineer
            .min,
        3
    );

    // Advance past `sleep(1.5)` timer -> priority override executes!
    let _ = engine.step(6_600, &[], None, &[], &mut targets);
    let north_def = targets
        .goals
        .goal(blackboard_goal_id("DEFEND_north_1"))
        .unwrap();
    let eff_prio =
        north_def
            .props
            .priority_for(BotTeam::Axis, BotClass::Soldier, north_def.base_priority);
    assert!((eff_prio - 0.92).abs() < 1e-4);
}
