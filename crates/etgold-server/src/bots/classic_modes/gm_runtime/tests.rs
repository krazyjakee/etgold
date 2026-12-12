use etgold_physics::bg_classes::WP_FLAMETHROWER;

use super::*;

const SAMPLE_OASIS_GM: &str = r#"
// Realistic Omni-Bot ET map script subset (Oasis-like)
global Map =
{
    Debug = 1,
    Wall_Destroyed = false,

    Roles =
    {
        AXIS =
        {
            DEFENDER1 = { numbots = 4, minbots = 1, spawnpt = 3 },
            DEFENDER2 = { numbots = 4, minbots = 1, crucialClass = CLASS.ENGINEER },
        },
    },

    Old_City_Wall_Destroyed = function( trigger )
    {
        this.Wall_Destroyed = true;
        SetAvailableMapGoals( TEAM.ALLIES, false, { "PLANT_Old_City_Wall", "ATTACK_wall_.*" } );
        SetAvailableMapGoals( TEAM.ALLIES, true, { "PLANT_North_Pak", "PLANT_South_Pak" } );
        SetGoalPriority( "PLANT_North_Pak", 0.95, TEAM.ALLIES, CLASS.ENGINEER );
        ClearGoalRole( "DEFEND_wall_.*", ROLE.DEFENDER1 );
        SetGoalRole( "DEFEND_north_.*", ROLE.DEFENDER1 );
        Util.ChangeSpawn( TEAM.ALLIES, 2 );
        Util.EnableGroup( "stage2_defense", TEAM.AXIS );
        Util.DisableGroup( "stage1_defense", TEAM.AXIS );
        Wp.SetWaypointFlag( "old_city_wall_wp", "closed", false );
        DynamicPathsUpdated( TEAM.ALLIES, TEAM.AXIS );
        Server.MinClassCount[TEAM.ALLIES][CLASS.ENGINEER] = 3;
        thread( Map.Delayed_Flank_Shift );
        Util.MapDebugPrint( "Old_City_Wall_Destroyed" );
    },

    Delayed_Flank_Shift = function()
    {
        sleep( 2.0 );
        SetAvailableMapGoals( TEAM.AXIS, true, "SNIPE_garrison_1" );
        Util.MapDebugPrint( "Delayed_Flank_Shift_Done" );
    },

    Tank_Past_Barrier =
    {
        Name = "Tank_Past_Barrier",
        TriggerOnEntity = "tank",
        OnEnter = function( ent )
        {
            SetAvailableMapGoals( TEAM.ALLIES, true, "ATTACK_bank_.*" );
            Util.MapDebugPrint( "Entered:" + GetEntName( ent ) );
        },
    },
};

global OnMapLoad = function()
{
    Util.DisableGoal( ".*", true );
    SetAvailableMapGoals( TEAM.ALLIES, true, { "PLANT_Old_City_Wall", "ATTACK_wall_.*" } );
    SetMapGoalProperties( "DEFEND_.*", { MinCampTime = 15, MaxCampTime = 45, Stance = "crouch" } );
    Util.AddUsePoint( "PLANT_Old_City_Wall", Vec3( 256, -128, 32 ) );
    Util.SetMaxUsers( 2, "PLANT_Old_City_Wall" );
    Util.LimitToClass( "SNIPE_.*", TEAM.AXIS, CLASS.COVERTOPS );
    SetGoalGroup( { "DEFEND_north_1", "DEFEND_north_2" }, "stage2_defense" );
    WeaponTable.SetWeaponAvailability( CLASS.SOLDIER, WEAPON.FLAMETHROWER, false );
    Server.MinClassCount[TEAM.AXIS][CLASS.MEDIC] = 2;

    OnTrigger( "Allies have breached the Old City wall!", Map.Old_City_Wall_Destroyed );
    OnTriggerRegion( AABB( 100, -200, 0, 400, 200, 128 ), Map.Tank_Past_Barrier );

    Util.MapDebugPrint( "OnMapLoad_Complete" );
};

global InitializeRoutes = function()
{
    MapRoutes =
    {
        PLANT_South_Pak =
        {
            ROUTE_AlliedSpawn =
            {
                ROUTE_old_city_wall = { Weight = 4 },
                ROUTE_tunnel = { Weight = 1 },
            },
        },
    };
    Util.Routes( MapRoutes );
};
"#;

#[test]
fn executes_realistic_omnibot_gm_script_goals_routes_roles_spawns_regions_and_sleep_threads() {
    let mut rt = GmRuntime::load_script(SAMPLE_OASIS_GM).expect("load sample .gm");
    let load_cmds = rt.run_on_map_load(1_000).expect("OnMapLoad");
    assert!(rt.is_map_loaded());
    assert_eq!(rt.trigger_count(), 1);
    assert_eq!(rt.region_count(), 1);

    // Verify OnMapLoad emitted properties, use point, max users, class limit, weapon toggle,
    // Server.MinClassCount, roles, and InitializeRoutes branches.
    assert!(load_cmds.iter().any(|c| matches!(
        c,
        GmCommand::AddUsePoint { pattern, point }
            if pattern == "PLANT_Old_City_Wall" && *point == Vec3::new(256.0, -128.0, 32.0)
    )));
    assert!(load_cmds.iter().any(|c| matches!(
        c,
        GmCommand::SetMaxUsers { pattern, count: 2, mode: GmMaxUsersMode::Both }
            if pattern == "PLANT_Old_City_Wall"
    )));
    assert!(load_cmds.iter().any(|c| matches!(
        c,
        GmCommand::SetWeaponAvailability {
            class: Some(BotClass::Soldier),
            weapon_id,
            available: false,
            ..
        } if *weapon_id == WP_FLAMETHROWER as u8
    )));
    assert!(load_cmds.iter().any(|c| matches!(
        c,
        GmCommand::SetMinClassCount {
            team: BotTeam::Axis,
            class: BotClass::Medic,
            min: 2,
        }
    )));
    assert!(load_cmds.iter().any(|c| matches!(
        c,
        GmCommand::RegisterRouteBranch {
            goal_pattern,
            parent_node: Some(parent),
            target_node,
            weight,
        } if goal_pattern == "PLANT_South_Pak"
            && parent == "ROUTE_AlliedSpawn"
            && target_node == "ROUTE_old_city_wall"
            && (*weight - 4.0).abs() < 1e-4
    )));
    assert!(load_cmds.iter().any(|c| matches!(
        c,
        GmCommand::SetRoleQuotas { team: BotTeam::Axis, quotas } if quotas.len() == 2
    )));

    // Dispatch wall breach trigger: spawns a delayed `sleep(2.0)` thread!
    let trig_cmds = rt
        .dispatch_trigger("Allies have breached the Old City wall!", None, 10_000)
        .expect("dispatch trigger");
    assert!(trig_cmds.iter().any(|c| matches!(
        c,
        GmCommand::ChangeSpawn {
            team: BotTeam::Allies,
            spawn_index: 2,
            role: None,
        }
    )));
    assert!(trig_cmds.iter().any(|c| matches!(
        c,
        GmCommand::SetMinClassCount {
            team: BotTeam::Allies,
            class: BotClass::Engineer,
            min: 3,
        }
    )));
    assert!(trig_cmds.iter().any(|c| matches!(
        c,
        GmCommand::SetNavGate { name, open: true } if name == "old_city_wall_wp"
    )));
    assert_eq!(rt.active_thread_count(), 1);

    // Before 2 seconds elapse, thread stays asleep.
    let early = rt.tick(11_500).expect("early tick");
    assert!(early.is_empty());
    assert_eq!(rt.active_thread_count(), 1);

    // At t = 12_000ms, `sleep(2.0)` wakes and enables SNIPE_garrison_1!
    let woken = rt.tick(12_000).expect("wake tick");
    assert!(woken.iter().any(|c| matches!(
        c,
        GmCommand::SetAvailableMapGoals {
            team: GoalTeamMask::AxisOnly,
            available: true,
            pattern,
        } if pattern == "SNIPE_garrison_1"
    )));
    assert_eq!(rt.active_thread_count(), 0);

    // Trigger region entry fires `OnEnter` with entity metadata.
    let tank_ent = GmRegionEntity {
        entity_num: 42,
        name: "tank_mover".to_owned(),
        team: BotTeam::Allies,
        class: None,
        pos: Vec3::new(250.0, 0.0, 32.0),
    };
    let reg_cmds = rt
        .observe_region_entity(&tank_ent, 13_000)
        .expect("region enter");
    assert!(reg_cmds.iter().any(|c| matches!(
        c,
        GmCommand::SetAvailableMapGoals {
            team: GoalTeamMask::AlliesOnly,
            available: true,
            pattern,
        } if pattern == "ATTACK_bank_.*"
    )));
    assert!(
        rt.debug_messages()
            .iter()
            .any(|m| m == "Entered:tank_mover")
    );
}

#[test]
fn sandbox_rejects_infinite_loops_deep_recursion_and_memory_bombs() {
    // 1. Infinite loop must terminate with StepLimitExceeded.
    let inf_loop = "global OnMapLoad = function() { while (true) { x = 1; } };";
    let mut rt_loop = GmRuntime::load_script(inf_loop).expect("parse infinite loop");
    assert_eq!(rt_loop.run_on_map_load(0), Err(GmError::StepLimitExceeded));

    // 2. Infinite recursion must terminate with StackOverflow.
    let rec = "global boom = function() { boom(); }; \
                   global OnMapLoad = function() { boom(); };";
    let mut rt_rec = GmRuntime::load_script(rec).expect("parse recursion");
    assert_eq!(rt_rec.run_on_map_load(0), Err(GmError::StackOverflow));

    // 3. String doubling bomb must terminate with MemoryLimitExceeded in < 20 iterations.
    let str_bomb = r#"
            global OnMapLoad = function() {
                local s = "aaaaaaaaaaaaaaaa";
                for (local i = 0; i < 30; i += 1) {
                    s = s + s;
                }
            };
        "#;
    let mut rt_str = GmRuntime::load_script(str_bomb).expect("parse str bomb");
    assert_eq!(rt_str.run_on_map_load(0), Err(GmError::MemoryLimitExceeded));

    // 4. Table allocation bomb must terminate with MemoryLimitExceeded.
    let tbl_bomb = r#"
            global OnMapLoad = function() {
                local big = {};
                for (local i = 0; i < 30000; i += 1) {
                    big[i] = {};
                }
            };
        "#;
    let mut rt_tbl = GmRuntime::load_script(tbl_bomb).expect("parse tbl bomb");
    let tbl_res = rt_tbl.run_on_map_load(0);
    assert!(matches!(
        tbl_res,
        Err(GmError::MemoryLimitExceeded | GmError::StepLimitExceeded)
    ));

    // 5. Deeply nested parens must fail parsing with AstDepthExceeded (no Rust stack overflow).
    let deep = format!("{}{}{}", "(".repeat(120), "1", ")".repeat(120));
    assert!(matches!(
        GmRuntime::load_script(&deep),
        Err(GmError::AstDepthExceeded)
    ));
}

#[test]
fn binary_operators_preserve_precedence_associativity_and_depth_limits() {
    let rt = GmRuntime::load_script(
        "global value = 20 - 3 - 2 * 4; global bits = 1 | 2 ^ 3 & 1 << 1 + 1; \
             global logic = true or false and false; global compare = 2 < 3 == true;",
    )
    .unwrap();
    assert!(matches!(rt.globals.get("value"), Some(GmValue::Int(9))));
    assert_eq!(rt.globals["bits"].as_i64(), Some(3));
    assert!(rt.globals["logic"].is_truthy());
    assert!(rt.globals["compare"].is_truthy());
    let chain = " + 1".repeat(MAX_GM_AST_DEPTH);
    assert!(matches!(
        GmRuntime::load_script(&format!("global x = 1{chain} - 1;")),
        Err(GmError::AstDepthExceeded)
    ));
    assert!(GmRuntime::load_script(&format!("global x = 1{chain} * 1;")).is_ok());
}
