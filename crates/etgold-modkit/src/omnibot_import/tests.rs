use std::collections::BTreeMap;

use etgold_nav::way::{WayConnection, WayWaypoint};
use glam::Vec3;

use super::*;

fn sample_way_for_import() -> WayGraph {
    let mut props = BTreeMap::new();
    props.insert("paththrough".to_owned(), "Navigation_PT:lift".to_owned());
    WayGraph {
        version: 9,
        comments: "Oasis 0.85".to_owned(),
        waypoints: vec![
            WayWaypoint {
                uid: 1,
                position: Vec3::new(100.0, 200.0, 32.0),
                radius: 35.0,
                facing: Vec3::X,
                flags: way_flags::TEAM1 | way_flags::DOOR | way_flags::INFILTRATOR,
                name: "axis_door".to_owned(),
                properties: BTreeMap::new(),
                connections: vec![WayConnection {
                    target_index: 1,
                    flags: way_flags::JUMP as u32,
                }],
            },
            WayWaypoint {
                uid: 2,
                position: Vec3::new(220.0, 200.0, 96.0),
                radius: 35.0,
                facing: Vec3::Y,
                flags: way_flags::BLOCKABLE | way_flags::PATHTHROUGH,
                name: "lift_top".to_owned(),
                properties: props,
                connections: vec![],
            },
        ],
    }
}

const SAMPLE_GOALS_GM: &str = r#"
global _params =
{
    MapName = "oasis",
    CAMP_axis_wall =
    {
        GoalType = "CAMP",
        TagName = "Wall \"Overwatch\"",
        Position = Vec3(1200.0, -400.0, 128.0),
        Radius = 48.0,
        Stance = "crouch",
        MinCampTime = 10.0,
        MaxCampTime = 20.0,
        RolePriorityBonus = 0.30,
        AimVectors = { Vec3(1.0, 0.0, 0.0) },
    },
    SNIPE_allies_tower =
    {
        GoalType = "SNIPE",
        Position = Vec3(300.0, 500.0, 256.0),
        Stance = "prone",
        AimVectors = { Vec3(0.0, -1.0, 0.0) },
    },
    MOBILEMORTAR_allies_1 =
    {
        GoalType = "MOBILEMORTAR",
        Position = Vec3(-600.0, -800.0, 48.0),
        AimVectors = { Vec3(0.5, 0.5, 0.7) },
    },
    PLANTMINE_axis_road =
    {
        GoalType = "PLANTMINE",
        Position = Vec3(1600.0, 100.0, 32.0),
        Radius = 96.0,
    },
    ROUTE_west_flank =
    {
        GoalType = "ROUTE",
        Position = Vec3(-300.0, 200.0, 32.0),
        Radius = 80.0,
    },
};
"#;

#[test]
fn converts_way_and_goals_gm_to_valid_bot_toml() {
    let way = sample_way_for_import();
    let (toml_text, report) =
        convert_omnibot_to_bot_toml("oasis", Some(&way), Some(SAMPLE_GOALS_GM))
            .expect("convert omnibot");

    assert_eq!(report.map_name, "oasis");
    assert_eq!(report.spot_count, 4);
    assert_eq!(report.route_count, 1);
    assert_eq!(report.way_waypoint_count, 2);
    assert_eq!(report.way_link_count, 1);
    assert_eq!(report.way_gate_count, 2);

    // Verify output is 100% valid TOML with all expected sections.
    let value: toml::Value = toml::from_str(&toml_text).expect("valid TOML output");
    let spots = value
        .get("spot")
        .and_then(toml::Value::as_array)
        .expect("[[spot]] array");
    assert_eq!(spots.len(), 4);
    let routes = value
        .get("route")
        .and_then(toml::Value::as_array)
        .expect("[[route]] array");
    assert_eq!(routes.len(), 1);
    let way_links = value
        .get("way_link")
        .and_then(toml::Value::as_array)
        .expect("[[way_link]] array");
    assert_eq!(way_links.len(), 1);
    let way_gates = value
        .get("way_gate")
        .and_then(toml::Value::as_array)
        .expect("[[way_gate]] array");
    assert_eq!(way_gates.len(), 2);
}

#[test]
fn import_omnibot_files_writes_bot_toml_and_derives_default_output_name() {
    let tmp_dir = std::env::temp_dir().join(format!(
        "etgold_modkit_import_omnibot_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir).expect("create temp dir");

    let way_path = tmp_dir.join("oasis.way");
    let goals_path = tmp_dir.join("oasis_goals.gm");
    let way_bytes = sample_way_for_import().encode().expect("encode way");
    fs::write(&way_path, &way_bytes).expect("write .way");
    fs::write(&goals_path, SAMPLE_GOALS_GM).expect("write _goals.gm");

    let report =
        import_omnibot_files(Some(&way_path), Some(&goals_path), None).expect("import files");
    assert_eq!(report.map_name, "oasis");
    assert_eq!(report.out_path, tmp_dir.join("oasis.bot.toml"));
    let written = fs::read_to_string(&report.out_path).expect("read written .bot.toml");
    let parsed: toml::Value = toml::from_str(&written).expect("written TOML parses");
    assert!(parsed.get("spot").is_some());

    let _ = fs::remove_dir_all(&tmp_dir);
}
