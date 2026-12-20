//! Gameplay checks for locally supplied BSPs. These never open a public port
//! or load a third-party game module.
mod activity;

use super::*;
use crate::bots::BotTeam;

#[test]
#[ignore = "requires ETGOLD_PROBE_ROOT with Glider 3.0.2 and its Omni-Bot files"]
fn hosted_glider_repairs_pump_and_builds_glider() {
    let fps = if std::env::var("ETGOLD_PROBE_FPS").as_deref() == Ok("40") {
        40
    } else {
        20
    };
    let frame_ms = 1000 / fps;
    let (mut server, home) = open_match("glider", fps);
    server.load_map_by_name("glider").unwrap();
    let mut now = Instant::now();
    let mut unlocked = None;
    let mut built = None;
    let available = |s: &DedicatedServer, name: &str| {
        s.bot_runtime()
            .classic_goals
            .as_ref()
            .unwrap()
            .goals
            .iter()
            .find(|g| {
                g.name.eq_ignore_ascii_case(name)
                    && g.active
                    && g.props.is_available_for(BotTeam::Allies)
            })
            .map(|g| g.pos)
    };
    for tick in 1..=300 * fps {
        now += Duration::from_millis(u64::from(frame_ms));
        server.tick(frame_ms as i32, now).unwrap();
        if tick == 1 {
            assert!(server.bot_runtime().active_script_summary.gm_running);
            assert!(available(&server, "BUILD_Hopper_Pump").is_some());
            assert!(available(&server, "BUILD_Glider_crates").is_none());
        }
        if let Some(pos) = available(&server, "BUILD_Glider_crates") {
            let objectives = server.hosts.active().bot_map_objectives();
            if unlocked.is_none() {
                let goals = &server.bot_runtime().classic_goals.as_ref().unwrap().goals;
                let pump = goals
                    .iter()
                    .find(|g| g.name == "BUILD_Hopper_Pump")
                    .unwrap();
                assert!(
                    objectives
                        .iter()
                        .any(|o| o.in_reach(pump.pos) && o.destroyable_by[0])
                );
                unlocked = Some(tick);
            }
            if objectives
                .iter()
                .any(|o| o.in_reach(pos) && o.destroyable_by[0])
            {
                built = Some(tick);
                break;
            }
        }
    }
    let count = server.bot_count();
    let scripts = server.execute_console_command("bot show_scripts", now);
    server.shutdown(now);
    fs::remove_dir_all(home).unwrap();
    assert_eq!(count, 7);
    assert!(
        unlocked.is_some() && built > unlocked,
        "pump={unlocked:?} glider={built:?} {scripts}"
    );
    tracing::info!(fps, ?unlocked, ?built, "Glider transition ticks");
}

fn open_match(name: &str, sv_fps: u32) -> (DedicatedServer, std::path::PathBuf) {
    open_with_bots(name, sv_fps, 7, None)
}

fn open_with_bots(
    name: &str,
    sv_fps: u32,
    bots: usize,
    timelimit: Option<u32>,
) -> (DedicatedServer, std::path::PathBuf) {
    let root = std::path::PathBuf::from(std::env::var_os("ETGOLD_PROBE_ROOT").unwrap());
    let home = std::env::temp_dir().join(format!("etgold-{name}-{}", std::process::id()));
    fs::create_dir(&home).unwrap();
    let mut config = ServerConfig {
        fs_basepath: root,
        fs_homepath: home.clone(),
        fs_game: "etmain".into(),
        max_clients: bots.max(16),
        gametype: 2,
        sv_fps,
        ..test_server_config()
    };
    let count = bots.to_string();
    for (name, value) in [
        ("bot_enable", "1"),
        ("bot_minplayers", count.as_str()),
        ("bot_maxbots", count.as_str()),
        ("bot_fill_mode", "fixed"),
        ("bot_sleep_when_empty", "0"),
        ("g_doWarmup", "0"),
        ("g_warmup", "0"),
        ("match_minplayers", "1"),
    ] {
        config.set_initial_cvar(name, value, 0);
    }
    if let Some(minutes) = timelimit {
        config.set_initial_cvar("timelimit", minutes.to_string(), 0);
    }
    (DedicatedServer::bind_hosted(config).unwrap(), home)
}

#[test]
#[ignore = "requires operator-supplied ETGOLD_PROBE_ROOT with stock maps"]
fn hosted_bsp_openings() {
    let maps = std::env::var("ETGOLD_PROBE_MAPS")
        .unwrap_or_else(|_| "oasis,goldrush,radar,fueldump,railgun,battery".into());
    let (mut server, home) = open_match("openings", 20);
    let mut now = Instant::now();
    let mut failures = Vec::new();
    for map in maps.split(',') {
        server.load_map_by_name(map).unwrap();
        let mut seen = [false; 2];
        for _ in 0..120 {
            now += Duration::from_millis(50);
            server.tick(50, now).unwrap();
            for a in server.bot_runtime().manager.agents() {
                if a.goal.is_some() && a.locomotion.current_waypoint().is_some() {
                    seen[usize::from(a.team == BotTeam::Allies)] = true;
                }
            }
        }
        if matches!(map, "goldrush" | "radar") {
            assert_eq!(
                server.hosts.active().bot_carryable_tasks().len(),
                2,
                "{map}"
            );
        }
        if map.eq_ignore_ascii_case("battery") {
            let states = server.hosts.active().snapshot_entities();
            let flags = server.hosts.active().bot_capture_flags();
            let pole = flags.iter().any(|flag| {
                flag.id.eq_ignore_ascii_case("westbunker_flag")
                    && states.iter().any(|es| {
                        es.e_type == 18
                            && es.team_num == 1
                            && es.origin == flag.pos
                            && matches!(es.frame, 3 | 4)
                            && es.modelindex > 0
                            && server.state.get_configstring(64 + es.modelindex as u16)
                                == "models/multiplayer/flagpole/flagpole.md3"
                    })
            });
            let supports =
                crate::world::parse_entity_blocks(server.state.world.collision().entity_string())
                    .into_iter()
                    .filter(|e| {
                        e.get("targetname")
                            .is_some_and(|s| s.starts_with("westbunker_mg42_mount_"))
                            && states.iter().any(|es| {
                                es.e_type == 4
                                    && e.get("model") == Some(&format!("*{}", es.modelindex))
                            })
                    })
                    .count();
            if !pole || supports != 2 {
                failures.push(format!(
                    "{map} West Bunker pole={pole} supports={supports}/2"
                ));
            }
        }
        let scripts = &server.bot_runtime().active_script_summary;
        if !seen.iter().all(|s| *s)
            || server.bot_count() != 7
            || server.hosts.active().bot_map_objectives().is_empty()
            || (scripts.waypoint_count == 0 && server.state.world.navmesh().is_none())
        {
            failures.push(format!(
                "{map} navigation={seen:?} bots={} objectives={} nav={} scripts={scripts:?}",
                server.bot_count(),
                server.hosts.active().bot_map_objectives().len(),
                server.state.world.navmesh().is_some()
            ));
        }
    }
    server.shutdown(now);
    fs::remove_dir_all(home).unwrap();
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
#[ignore = "requires operator-supplied ETGOLD_PROBE_ROOT with stock maps"]
fn hosted_stock_construction_sites_have_skinned_markers_and_engineer_targets() {
    let (mut server, home) = open_with_bots("construction", 20, 0, None);
    let mut failures = Vec::new();
    for map in [
        "railgun", "goldrush", "battery", "oasis", "radar", "fueldump",
    ] {
        server.load_map_by_name(map).unwrap();
        let states = server.hosts.active().snapshot_entities();
        let work = server.hosts.active().bot_map_objectives();
        let blocks =
            crate::world::parse_entity_blocks(server.state.world.collision().entity_string());
        let mut flags = 0;
        for ent in blocks {
            let Some(path) = ent
                .get("model")
                .filter(|p| p.starts_with("models/mapobjects/cmarker/"))
            else {
                continue;
            };
            let target = &ent["targetname"];
            // Railgun firing controls and Battery generator start built.
            if target.starts_with("panel3_") || target.starts_with("doorcontrols_") {
                continue;
            }
            let pos = etgold_bsp::parse_vec3(&ent["origin"]).unwrap();
            let matches = states
                .iter()
                .filter(|es| {
                    es.e_type == 19
                        && es.pos.tr_base == pos
                        && es.modelindex2 > 0
                        && server.state.get_configstring(64 + es.modelindex as u16) == *path
                        && server.state.get_configstring(609 + es.modelindex2 as u16) == ent["skin"]
                })
                .count();
            if matches != 1 {
                failures.push(format!("{map} {target}: {matches} copies of {path}"));
            }
            if path.ends_with("_flag.md3") {
                flags += 1;
                if !work
                    .iter()
                    .any(|o| o.buildable_by != EntityTeam::Neutral && o.in_reach(pos))
                {
                    failures.push(format!("{map} {target}: no build target"));
                }
            }
        }
        assert!(flags > 0, "{map}");
        if map == "railgun" {
            for pos in [Vec3::new(1146., 1695., 380.), Vec3::new(3023., 2707., 152.)] {
                for team in [EntityTeam::Axis, EntityTeam::Allies] {
                    if !work
                        .iter()
                        .any(|o| o.buildable_by == team && o.in_reach(pos))
                    {
                        failures.push(format!("{map} {pos:?}: missing {team:?}"));
                    }
                }
            }
            if !states.iter().any(|es| {
                es.e_type == 19
                    && es.modelindex2 > 0
                    && server
                        .state
                        .get_configstring(64 + es.modelindex as u16)
                        .ends_with("/compostneutralclosed.md3")
            }) {
                failures.push("railgun: missing closed command post".to_owned());
            }
        }
    }
    server.shutdown(Instant::now());
    fs::remove_dir_all(home).unwrap();
    assert!(failures.is_empty(), "{failures:#?}");
}
