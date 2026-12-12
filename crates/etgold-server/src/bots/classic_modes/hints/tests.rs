use super::*;

#[test]
fn bot_toml_v1_remains_100_percent_backwards_compatible() {
    let v1 = r#"
        [objectives]
        defending_team = "axis"
        win_objectives = ["wall", "north_pak", "south_pak"]
        offense_ratio = 0.85
        defense_ratio = 0.80

        [[objective]]
        id = "wall"
        priority = 1.5
        win = true
        order = 0

        [[spot]]
        name = "tower_snipe"
        kind = "snipe"
        team = "axis"
        class = "covertops"
        pos = [100.0, 200.0, 64.0]
        aim = [1.0, 0.0, 0.0]
        priority = 0.9
        max_users = 1
    "#;
    let parsed = ClassicBotHints::parse_toml(v1).expect("parse v1 .bot.toml");
    assert_eq!(parsed.spots.len(), 1);
    assert_eq!(
        parsed.objectives.defending_team,
        Some(DefendingTeamOverride::Axis)
    );
    assert_eq!(parsed.objectives.overrides.len(), 1);
    assert!(parsed.stages.is_empty());
    assert!(parsed.triggers.is_empty());
}

#[test]
fn bot_toml_v2_parses_stages_and_all_trigger_matchers_and_actions() {
    let v2 = r#"
        [[stage]]
        index = 0
        name = "old_city"
        enable_allies = ["PLANT_Old_City_Wall", "ATTACK_wall_.*"]
        disable_allies = ["PLANT_North_Pak"]
        axis_spawn = "Old City"
        allies_spawn = "2"
        min_class = ["allies:engineer=2"]
        set_role_quota = ["axis:DEFENDER1:0.5:min=1:max=4", "axis:DEFENDER2:0.5:min=1"]

        [[trigger]]
        name = "wall_breached"
        on_announce = "Allies have breached the Old City wall"
        once = true
        delay_ms = 500
        set_stage = 1
        disable_allies = ["PLANT_Old_City_Wall"]
        enable_allies = ["PLANT_North_Pak", "PLANT_South_Pak"]
        set_priority = ["allies:engineer:PLANT_North_Pak=1.0", "PLANT_South_Pak=0.95"]
        enable_routes = ["ROUTE_old_city_wall"]
        set_route_weight = ["PLANT_South_Pak:ROUTE_old_city_wall=4.0"]
        nav_gate = ["old_city_wall:barricade_destroyed"]
        set_goal_role = ["DEFEND_north_.*=DEFENDER1", "DEFEND_south_.*=DEFENDER2"]
        clear_goal_role = ["DEFEND_wall_.*=DEFENDER1"]
        set_spawn = ["allies=Old City", "axis:DEFENDER1=3"]
        max_class = ["allies:covertops=1"]
        set_max_users = ["PLANT_North_Pak=2"]
        limit_class = ["SNIPE_tower=axis:covertops"]

        [[trigger]]
        name = "tank_past_barrier"
        on_region_mins = [100.0, -200.0, 0.0]
        on_region_maxs = [400.0, 200.0, 128.0]
        region_entity = "tank"
        once = true
        nav_gate_mins = [300.0, -64.0, 0.0]
        nav_gate_maxs = [364.0, 64.0, 128.0]
        nav_gate_state = "open"
        enable_goals = ["allies:PLANT_Tank_Barrier_2"]

        [[trigger]]
        name = "bank_doors_blown"
        on_entity_state = "bank_doors:destroyed"
        enable_allies = ["FLAG_gold_crate"]
    "#;

    let parsed = ClassicBotHints::parse_toml(v2).expect("parse v2 .bot.toml");
    assert_eq!(parsed.stages.len(), 1);
    assert_eq!(parsed.stages[0].index, 0);
    assert_eq!(parsed.stages[0].name, "old_city");
    assert!(parsed.stages[0].actions.iter().any(|a| matches!(
        a,
        TriggerAction::SetSpawn {
            team: BotTeam::Allies,
            spawn: SpawnTargetSpec::Index(2),
            role: None,
        }
    )));

    assert_eq!(parsed.triggers.len(), 3);
    let wall = &parsed.triggers[0];
    assert_eq!(wall.name, "wall_breached");
    assert!(wall.once);
    assert_eq!(wall.delay_ms, 500);
    assert_eq!(
        wall.matcher,
        TriggerMatcher::Announcement {
            pattern: "Allies have breached the Old City wall".to_owned(),
        }
    );
    assert!(wall.actions.contains(&TriggerAction::SetStage(1)));
    assert!(wall.actions.contains(&TriggerAction::SetRouteWeight {
        goal_pattern: "PLANT_South_Pak".to_owned(),
        route_node: "ROUTE_old_city_wall".to_owned(),
        weight: 4.0,
    }));
    assert!(wall.actions.contains(&TriggerAction::SetNavGate {
        target: NavGateTargetSpec::ByName("old_city_wall".to_owned()),
        gate: DynamicGateKind::ExplosiveBarricade { destroyed: true },
    }));
    assert!(wall.actions.contains(&TriggerAction::SetMaxClass {
        team: BotTeam::Allies,
        class: BotClass::CovertOps,
        max: Some(1),
    }));

    assert!(matches!(
        parsed.triggers[1].matcher,
        TriggerMatcher::RegionEnter {
            entity_pattern: Some(ref e),
            ..
        } if e == "tank"
    ));
    assert!(parsed.triggers[1].actions.iter().any(|a| matches!(
        a,
        TriggerAction::SetNavGate {
            target: NavGateTargetSpec::ByAabb { .. },
            gate: DynamicGateKind::Locked { open: true },
        }
    )));
    assert_eq!(
        parsed.triggers[2].matcher,
        TriggerMatcher::EntityState {
            entity: "bank_doors".to_owned(),
            state: TriggerEntityState::Destroyed,
        }
    );
}
