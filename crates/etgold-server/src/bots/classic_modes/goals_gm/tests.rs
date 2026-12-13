use super::*;
use crate::bots::classic_modes::types::{ClassicGoalKind, ClassicMapGoals};
use crate::bots::path::BotTeam;

const SAMPLE_OASIS_GOALS_GM: &str = r#"
// Sample Omni-Bot _goals.gm covering all standard tactical MapGoal tables and MapRoutes
global _params =
{
    Version = 1,
    MapName = "oasis",

    CAMP_axis_wall_1 =
    {
        GoalType = "CAMP",
        TagName = "Axis Wall Overwatch",
        Position = Vec3(1200.0, -400.0, 128.0),
        Radius = 48.0,
        Stance = "crouch",
        MinCampTime = 12.0,
        MaxCampTime = 24.0,
        RolePriorityBonus = 0.35,
        Roles = { ROLE.DEFENDER1, ROLE.SNIPER },
        AimVectors = { Vec3(1.0, 0.0, 0.0), Vec3(0.0, 1.0, 0.0) },
    },
    DEFEND_south_pak_1 =
    {
        GoalType = "DEFEND",
        Team = TEAM.AXIS,
        Position = Vector3(2100.0, 400.0, 64.0),
        AimVectors = { Vector3(-1.0, 0.0, 0.0) },
    },
    ATTACK_allies_old_wall =
    {
        GoalType = "ATTACK",
        Position = Vec3(800.0, -200.0, 32.0),
    },
    SNIPE_tower_1 =
    {
        GoalType = "SNIPE",
        Position = Vec3(400.0, 900.0, 320.0),
        Stance = "prone",
        AimVectors = { Vec3(0.0, -1.0, 0.0) },
    },
    MOBILEMG42_garrison =
    {
        GoalType = "MOBILEMG42",
        Position = Vec3(1500.0, 100.0, 64.0),
        AimVectors = { Vec3(-1.0, 0.0, 0.0) },
    },
    MOBILEMORTAR_allies_1 =
    {
        GoalType = "MOBILEMORTAR",
        Position = Vec3(-600.0, -800.0, 48.0),
        AimVectors = { Vec3(0.5, 0.5, 0.7), Vec3(0.6, 0.4, 0.7) },
    },
    CALLARTILLERY_allies_courtyard =
    {
        GoalType = "CALLARTILLERY",
        Position = Vec3(950.0, -100.0, 128.0),
        AimVectors = { Vec3(1.0, 0.0, 0.0) },
    },
    ARTILLERY_S_allies_wall =
    {
        GoalType = "ARTILLERY_S",
        Position = Vec3(1400.0, -100.0, 64.0),
    },
    ARTILLERY_D_allies_tank =
    {
        GoalType = "ARTILLERY_D",
        Position = Vec3(1600.0, 0.0, 64.0),
    },
    AIRSTRIKE_axis_ramp =
    {
        GoalType = "AIRSTRIKE",
        Position = Vec3(1100.0, 200.0, 96.0),
        AimVectors = { Vec3(0.0, 1.0, 0.0) },
    },
    SMOKEBOMB_allies_mg =
    {
        GoalType = "SMOKEBOMB",
        Position = Vec3(1050.0, 50.0, 64.0),
    },
    GRENADE_bunker_window =
    {
        GoalType = "GRENADE",
        Position = Vec3(1300.0, 300.0, 64.0),
        Target = Vec3(1450.0, 300.0, 80.0),
        PrimeGrenade = 1.5,
    },
    PLANTMINE_axis_north_road =
    {
        GoalType = "PLANTMINE",
        Position = Vec3(1700.0, 500.0, 32.0),
        Radius = 128.0,
        MaxMines = 4,
    },
    SWITCH_main_gate =
    {
        GoalType = "SWITCH",
        Position = Vec3(1800.0, -50.0, 64.0),
        TagName = "Main Gate Switch",
    },
    MOVER_tram =
    {
        GoalType = "MOVER",
        Position = Vec3(200.0, 200.0, 32.0),
        BoardPosition = Vec3(200.0, 140.0, 32.0),
        ExitPosition = Vec3(2200.0, 200.0, 32.0),
    },
    PATROL_courtyard =
    {
        GoalType = "PATROL",
        Position = Vec3(500.0, 500.0, 32.0),
        Waypoints = { Vec3(500.0, 500.0, 32.0), Vec3(700.0, 500.0, 32.0) },
    },
    ROUTE_west_flank =
    {
        GoalType = "ROUTE",
        Position = Vec3(-300.0, 200.0, 32.0),
        Radius = 96.0,
    },
    ROUTE_tunnel =
    {
        GoalType = "ROUTE",
        Position = Vec3(-100.0, 350.0, 32.0),
        Radius = 64.0,
    },
};

global MapRoutes =
{
    ATTACK_allies_old_wall =
    {
        ROUTE_west_flank =
        {
            Weight = 3,
            ROUTE_tunnel = {},
        },
    },
};
"#;

#[test]
fn parses_all_standard_omnibot_goals_gm_tables_into_classic_map_goals_and_routes() {
    let parsed = parse_goals_gm(SAMPLE_OASIS_GOALS_GM).expect("parse _goals.gm");
    assert_eq!(parsed.map_name.as_deref(), Some("oasis"));
    assert_eq!(parsed.routes.len(), 2);
    assert_eq!(parsed.goals.len(), 16);

    let mut map_goals = ClassicMapGoals::default();
    let report = apply_goals_gm(&mut map_goals, &parsed);
    assert_eq!(report.imported_goals, 16);
    assert_eq!(report.imported_route_nodes, 2);
    assert_eq!(report.imported_route_branches, 2);

    // Verify CAMP metadata (`AimVectors`, `Stance`, `MinCampTime`/`MaxCampTime`, roles).
    let camp = map_goals
        .goals
        .iter()
        .find(|g| g.name == "CAMP_axis_wall_1")
        .expect("CAMP goal");
    assert!(matches!(
        camp.kind,
        ClassicGoalKind::Camp {
            team_mask: GoalTeamMask::AxisOnly
        }
    ));
    assert_eq!(camp.props.stance, GoalStance::Crouch);
    assert_eq!(camp.props.min_camp_time_ms, 12_000);
    assert_eq!(camp.props.max_camp_time_ms, 24_000);
    assert_eq!(camp.props.aim_vectors.len(), 2);
    assert!((camp.props.role_priority_bonus - 0.35).abs() < 1e-4);
    assert!(camp.props.role_mask.contains(BotRoleMask::DEFENDER1));
    assert!(camp.props.role_mask.contains(BotRoleMask::SNIPER));

    // Verify CALLARTILLERY automatically linked both ARTILLERY_S and ARTILLERY_D targets.
    let call_arty = map_goals
        .goals
        .iter()
        .find(|g| g.name == "CALLARTILLERY_allies_courtyard")
        .expect("CALLARTILLERY goal");
    match &call_arty.kind {
        ClassicGoalKind::CallArtillery {
            team_mask,
            target_goal_ids,
        } => {
            assert_eq!(*team_mask, GoalTeamMask::AlliesOnly);
            assert_eq!(target_goal_ids.len(), 2);
        }
        other => panic!("unexpected kind {other:?}"),
    }

    // Verify PLANTMINE radius and max_mines.
    let mine = map_goals
        .goals
        .iter()
        .find(|g| g.name == "PLANTMINE_axis_north_road")
        .expect("PLANTMINE goal");
    assert!(matches!(
        mine.kind,
        ClassicGoalKind::PlantMine {
            team_mask: GoalTeamMask::AxisOnly,
            max_mines: 4,
            ..
        }
    ));

    // Verify GRENADE target_pos & prime_ms.
    let nade = map_goals
        .goals
        .iter()
        .find(|g| g.name == "GRENADE_bunker_window")
        .expect("GRENADE goal");
    assert!(matches!(
        nade.kind,
        ClassicGoalKind::Grenade { prime_ms: 1500, .. }
    ));

    // Verify RouteTable populated with hierarchical ROUTE_west_flank -> ROUTE_tunnel.
    let route = map_goals.routes.select_route(
        "ATTACK_allies_old_wall",
        BotTeam::Allies,
        BotRoleMask::NONE,
        7,
    );
    assert_eq!(route.len(), 2);
    assert_eq!(route[0].0, "ROUTE_west_flank");
    assert_eq!(route[1].0, "ROUTE_tunnel");
}

#[test]
fn rejects_deeply_nested_and_handles_truncated_or_corrupt_goals_gm_without_panicking() {
    let deep = "{".repeat(MAX_GM_NESTING_DEPTH + 4);
    assert!(matches!(
        parse_goals_gm(&deep),
        Err(GoalsGmError::NestingTooDeep)
    ));

    // Truncated / malformed inputs must never panic.
    for bad in [
        "",
        "global _params = {",
        "global _params = { CAMP_a = { Position = Vec3(1, 2",
        "/* unterminated comment",
        "CAMP_x = { TagName = \"unterminated",
    ] {
        let _ = parse_goals_gm(bad);
    }
}
