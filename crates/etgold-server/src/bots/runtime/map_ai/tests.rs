use std::path::PathBuf;

use etgold_vfs::VfsConfig;

use super::super::script_probe::stock_hints;
use super::*;
use crate::bots::classic_modes::parse_goals_gm;

fn observe(rt: &mut BotRuntime, now: i32) {
    rt.observe_classic_world(now, &[], &[], &[], None);
}

fn available(rt: &BotRuntime, name: &str) -> bool {
    rt.classic_goals.as_ref().unwrap().goals.iter().any(|g| {
        g.name.eq_ignore_ascii_case(name) && g.active && g.props.is_available_for(BotTeam::Allies)
    })
}

#[test]
fn routed_mesh_dead_end_uses_complete_waypoints_within_budget() {
    use etgold_nav::{WayConnection, WayWaypoint};

    let start = Vec3::ZERO;
    let goal = Vec3::X * 600.0;
    let node = |uid, position, connections| WayWaypoint {
        uid,
        position,
        radius: 32.0,
        facing: Vec3::ZERO,
        flags: 0,
        name: String::new(),
        properties: Default::default(),
        connections,
    };
    let mut runtime = BotRuntime::new();
    runtime.map_ai.way = Some(WayGraph {
        version: 9,
        comments: String::new(),
        waypoints: vec![
            node(
                1,
                start,
                vec![WayConnection {
                    target_index: 1,
                    flags: 0,
                }],
            ),
            node(2, goal, vec![]),
        ],
    });
    let filter = PathFilter::infantry(BotTeam::Allies, false);
    let mut mesh = vfs_load::direct_fallback_path(start, goal, 5);
    let scheduler = &mut runtime.scheduler;
    scheduler.begin_tick(1, 1, &[0]);
    let mut route = |mesh| {
        runtime
            .map_ai
            .infantry_path(scheduler, start, goal, &filter, 5, Some(mesh))
            .unwrap()
    };
    assert_eq!(route(mesh.clone()), mesh);
    mesh.partial = true;
    mesh.waypoints.last_mut().unwrap().pos = Vec3::X * 100.0;
    let alternative = route(mesh.clone());
    assert!(!alternative.partial);
    assert_eq!(alternative.waypoints.last().unwrap().pos, goal);
    assert_eq!(alternative.nav_generation, 5);
    assert_eq!(scheduler.telemetry().path_queries_executed, 1);

    // A blocked crossing must leave the partial mesh path available for continuation.
    runtime.map_ai.way.as_mut().unwrap().waypoints[1].flags = way_flags::CLOSED;
    assert_eq!(
        runtime
            .map_ai
            .infantry_path(scheduler, start, goal, &filter, 5, Some(mesh.clone())),
        Some(mesh)
    );
}

#[test]
fn map_callback_unlocks_next_goal_and_restart_restores_initial_state() {
    let root = std::env::temp_dir().join(format!("etgold-stages-{}", std::process::id()));
    let base = root.join("base");
    let home = root.join("home");
    let data = base.join("legacy/omni-bot/et/nav");
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(base.join("etmain")).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(
        data.join("test_goals.gm"),
        r#"global _MG = {
        BUILD_Pump = { Position = Vec3(100,0,0), TeamAvailability = 4 },
        BUILD_Plane = { Position = Vec3(200,0,0), TeamAvailability = 4 },
        CHECKPOINT_Camp = { Position = Vec3(0,20,0), TeamAvailability = 6 },
    };"#,
    )
    .unwrap();
    fs::write(
        data.join("test.gm"),
        r#"
        global Map = {
            Mask = (1 << TEAM.ALLIES),
            Ready = function(t) {
                SetAvailableMapGoals(TEAM.ALLIES, true, "BUILD_Plane");
                SetAvailableMapGoals(TEAM.ALLIES, false, "BUILD_Pump");
            },
        };
        global OnMapLoad = function() {
            switch(Map.Mask) {
                case 4: { SetAvailableMapGoals(TEAM.ALLIES, false, "BUILD_Plane"); }
                default: { SetAvailableMapGoals(TEAM.ALLIES, false, "BUILD_Pump"); }
            }
            OnTrigger("^3Pump ready!", Map.Ready);
        };
    "#,
    )
    .unwrap();
    let vfs = Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap();
    let mut rt = BotRuntime::new();
    rt.on_map_change("test", "", 2, false, &vfs);
    observe(&mut rt, 100);
    assert!(rt.active_script_summary.gm_running);
    assert_eq!(rt.active_script_summary.gm_triggers, 1);
    assert!(available(&rt, "BUILD_Pump"));
    assert!(!available(&rt, "BUILD_Plane"));
    assert!(available(&rt, "CHECKPOINT_Camp"));
    rt.ingest_classic_server_command("cp \"^2Pump ready!\"", 150);
    observe(&mut rt, 150);
    assert!(available(&rt, "BUILD_Plane"));
    assert!(!available(&rt, "BUILD_Pump"));
    rt.on_map_restart();
    observe(&mut rt, 200);
    assert!(!available(&rt, "BUILD_Plane"));
    assert!(available(&rt, "BUILD_Pump"));
    rt.on_map_change("another", "", 2, false, &vfs);
    observe(&mut rt, 250);
    assert!(!rt.active_script_summary.gm_running);
    assert!(!available(&rt, "BUILD_Pump"));
    fs::remove_dir_all(root).unwrap();
}

/// Optional operator-owned data. No game files are copied into the source tree.
#[test]
#[ignore = "requires ETGOLD_PROBE_ROOT containing a Legacy Omni-Bot installation"]
fn installed_map_compatibility() {
    let root = PathBuf::from(std::env::var_os("ETGOLD_PROBE_ROOT").unwrap());
    let home = std::env::temp_dir().join(format!("etgold-map-data-{}", std::process::id()));
    fs::create_dir_all(&home).unwrap();
    let vfs = Vfs::mount(VfsConfig::new(&root, &home, "etmain")).unwrap();
    let mut rt = BotRuntime::new();
    let mut failures = Vec::new();
    for map in [
        "glider",
        "oasis",
        "goldrush",
        "radar",
        "railgun",
        "battery",
        "fueldump",
        "supply",
        "adlernest",
        "frostbite",
        "braundorf_final",
    ] {
        let path = root.join("legacy/omni-bot/et/nav");
        let way = WayGraph::decode(&fs::read(path.join(format!("{map}.way"))).unwrap());
        if let Err(e) = way {
            failures.push(format!("{map} way: {e}"));
        }
        let gm = fs::read(path.join(format!("{map}.gm"))).unwrap();
        match crate::bots::GmRuntime::load_script(&etgold_vfs::decode_et_text(&gm)) {
            Ok(mut script) => {
                if let Err(e) = script.run_on_map_load(0) {
                    failures.push(format!("{map} init: {e}"));
                }
            }
            Err(e) => failures.push(format!("{map} gm: {e}")),
        }
        rt.on_map_change(map, "", 2, false, &vfs);
        observe(&mut rt, 100);
        let s = &rt.active_script_summary;
        if !s.gm_running || s.gm_triggers == 0 || s.waypoint_count == 0 || s.goals_gm_imported == 0
        {
            failures.push(format!(
                "{map} running={} callbacks={} points={} goals={}",
                s.gm_running, s.gm_triggers, s.waypoint_count, s.goals_gm_imported
            ));
        }
        if map == "glider" {
            let route = rt
                .map_ai
                .path(
                    Vec3::new(2240., 3760., -792.),
                    Vec3::new(1115., 1010., 175.),
                    BotTeam::Allies,
                    false,
                    1,
                    2000,
                )
                .expect("pump to glider");
            assert!(
                route
                    .waypoints
                    .iter()
                    .any(|w| w.area_flags & NAV_AREA_LADDER != 0)
            );
            if !available(&rt, "BUILD_Hopper_Pump") || available(&rt, "BUILD_Glider_crates") {
                failures.push("Glider initial goals".to_string());
            }
            rt.ingest_classic_server_command(
                "cp \"^3The Allies have repaired the Hopper Pump!\"",
                150,
            );
            observe(&mut rt, 150);
            if !available(&rt, "BUILD_Glider_crates") {
                failures.push("Glider pump transition".to_string());
            }
        }
    }
    let old = root.join("etmain/glider.way");
    if old.is_file() {
        WayGraph::decode(&fs::read(old).unwrap()).unwrap();
    }
    fs::remove_dir_all(home).unwrap();
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn stock_defaults_have_valid_stages_and_guards() {
    for map in [
        "oasis", "battery", "fueldump", "goldrush", "railgun", "radar",
    ] {
        let (_, hints) =
            stock_hints(map).unwrap_or_else(|| panic!("invalid stock hints for {map}"));
        assert_eq!(hints.stages.len(), 2);
        assert!(!hints.triggers.is_empty());
        assert_eq!(hints.spots.len(), 2);
        let mut goals = ClassicMapGoals::default();
        goals.apply_hints(&hints);
        assert!(goals.routes.node("front_guard").is_some());
    }
    assert!(stock_hints("custom").is_none());
}

#[test]
fn malformed_map_inputs_are_bounded() {
    use crate::bots::GmRuntime;
    let mut seed = 227_u32;
    let mut data = vec![0; 512];
    for i in 0..256 {
        for byte in &mut data {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *byte = (seed >> 24) as u8;
        }
        data[..5].copy_from_slice(b"ENAV1");
        let _ = EgwNavMesh::decode(&data[..i * 2]);
        data[..293].fill(0);
        data[0] = 7 + (i % 3) as u8;
        data[1] = 1;
        let _ = WayGraph::decode(&data);
        let text = String::from_utf8_lossy(&data[293..]);
        let _ = GmRuntime::load_script(&format!("global Map = {{ {text} }};"));
        let _ = parse_goals_gm(&format!("global _MG = {{ {text} }};"));
        let _ = ClassicBotHints::parse_toml(&format!("[[stage]]\nset_priority = [{text}]"));
    }
    for expr in ["!".repeat(4096), "1+".repeat(4096), "a.".repeat(4096)] {
        assert!(GmRuntime::load_script(&format!("global A = {expr}1;")).is_err());
    }
}
