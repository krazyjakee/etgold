use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, LUMP_COUNT, LumpKind, NAV_AREA_JUMP_PAD, NAV_AREA_LADDER,
};
use etgold_cvar::CmdArgs;
use etgold_nav::bsp_cache_crc;
use etgold_physics::bg_classes::{WP_LANDMINE, WP_MORTAR, WP_MORTAR2, WP_PANZERFAUST};
use etgold_physics::{CONTENTS_SOLID, IbspCollisionWorld, SURF_SKY};
use glam::Vec3;

use super::authoring::{parse_navlinks_toml, sanitize_authoring_map_stem};
use super::commands::BotCommandCaller;
use crate::bots::classes::{StageObjectiveDemand, TeamRosterCounts};
use crate::bots::runtime::{BotDebugFlags, BotWorldContext, navcache_path_for_map};
use crate::bots::{BotClass, BotMoveSkill, BotRoleMask, BotTeam, ClassicBotHints, GoalStance};
use crate::config::{MapDescriptor, ServerConfig};
use crate::game_abi::BuiltinClassicGameHost;
use crate::server::DedicatedServer;
use crate::vehicles::NativeVehicleGameHost;

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

fn isolated_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "etgold_bot_cmds_{label}_{}_{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("etmain").join("maps")).expect("create temp homepath");
    dir
}

fn new_native_bot_server(home_dir: &Path, map_name: &str) -> DedicatedServer {
    let cfg = ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        hostname: "ETGold Bot Command Test".to_owned(),
        sv_pure: false,
        fs_homepath: home_dir.to_path_buf(),
        fs_basepath: home_dir.to_path_buf(),
        fs_game: "etmain".to_owned(),
        max_clients: 32,
        ..ServerConfig::default()
    };
    let mut server = DedicatedServer::bind_with_hosts(
        cfg,
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
        Box::new(NativeVehicleGameHost::new()),
    )
    .expect("bind test server");
    let now = Instant::now();
    let _ = server.execute_console_command("set bot_engine native", now);
    let _ = server.execute_console_command("set bot_enable 1", now);
    let desc = MapDescriptor::classic(map_name);
    server
        .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
        .expect("load test map");
    server
}

fn minimal_synthetic_bsp() -> Vec<u8> {
    let mut lumps: [Vec<u8>; LUMP_COUNT] = std::array::from_fn(|_| Vec::new());
    lumps[LumpKind::Entities.index()] = b"{\"classname\" \"worldspawn\"}\0".to_vec();

    let mut shaders = Vec::new();
    for (name, surf, cont) in [
        ("textures/test/floor", 0_i32, CONTENTS_SOLID as i32),
        ("textures/test/sky", SURF_SKY as i32, CONTENTS_SOLID as i32),
    ] {
        let b = name.as_bytes();
        shaders.extend_from_slice(b);
        shaders.resize(shaders.len() + (64 - b.len()), 0);
        shaders.extend_from_slice(&surf.to_le_bytes());
        shaders.extend_from_slice(&cont.to_le_bytes());
    }
    lumps[LumpKind::Shaders.index()] = shaders;

    let mut planes = Vec::new();
    let mut sides = Vec::new();
    let mut brushes = Vec::new();
    let mut push_box = |mins: Vec3, maxs: Vec3, shader: i32| {
        let first_side = (sides.len() / 8) as i32;
        for (n, d) in [
            (Vec3::NEG_X, -mins.x),
            (Vec3::X, maxs.x),
            (Vec3::NEG_Y, -mins.y),
            (Vec3::Y, maxs.y),
            (Vec3::NEG_Z, -mins.z),
            (Vec3::Z, maxs.z),
        ] {
            let p_idx = (planes.len() / 16) as i32;
            planes.extend_from_slice(&n.x.to_le_bytes());
            planes.extend_from_slice(&n.y.to_le_bytes());
            planes.extend_from_slice(&n.z.to_le_bytes());
            planes.extend_from_slice(&d.to_le_bytes());
            sides.extend_from_slice(&p_idx.to_le_bytes());
            sides.extend_from_slice(&shader.to_le_bytes());
        }
        brushes.extend_from_slice(&first_side.to_le_bytes());
        brushes.extend_from_slice(&6_i32.to_le_bytes());
        brushes.extend_from_slice(&shader.to_le_bytes());
    };
    push_box(Vec3::new(0.0, 0.0, -32.0), Vec3::new(256.0, 256.0, 0.0), 0);
    push_box(
        Vec3::new(0.0, 0.0, 192.0),
        Vec3::new(256.0, 256.0, 224.0),
        1,
    );
    lumps[LumpKind::Planes.index()] = planes;
    lumps[LumpKind::BrushSides.index()] = sides;
    lumps[LumpKind::Brushes.index()] = brushes;

    let mut models = Vec::new();
    for v in [0.0_f32, 0.0, -32.0, 256.0, 256.0, 224.0] {
        models.extend_from_slice(&v.to_le_bytes());
    }
    for v in [0_i32, 0, 0, 2] {
        models.extend_from_slice(&v.to_le_bytes());
    }
    lumps[LumpKind::Models.index()] = models;

    let mut raw = Vec::new();
    raw.extend_from_slice(&BSP_MAGIC);
    raw.extend_from_slice(&BSP_VERSION.to_le_bytes());
    let dir_start = raw.len();
    raw.resize(dir_start + LUMP_COUNT * 8, 0);
    for kind in LumpKind::ALL {
        let payload = &lumps[kind.index()];
        let off = raw.len() as i32;
        let len = payload.len() as i32;
        let pos = dir_start + kind.index() * 8;
        raw[pos..pos + 4].copy_from_slice(&off.to_le_bytes());
        raw[pos + 4..pos + 8].copy_from_slice(&len.to_le_bytes());
        raw.extend_from_slice(payload);
    }
    raw
}

#[test]
fn admin_commands_cover_moveskill_maxbotsperteam_balanceteams_kickbots_sleepbots_pause_and_help() {
    let tmp = isolated_temp_dir("admin");
    let mut server = new_native_bot_server(&tmp, "test_admin");
    let now = Instant::now();

    // moveskill 0..4 + validation
    let out = server.execute_console_command("bot moveskill 4", now);
    assert!(out.contains("MoveSkill set to 4"), "{out}");
    assert_eq!(server.bot_runtime.move_skill(), BotMoveSkill::Evasive);
    assert_eq!(server.cvars().get_i32("bot_moveskill"), Some(4));
    let bad = server.execute_console_command("bot moveskill 9", now);
    assert!(bad.contains("Usage: bot moveskill <0..4>"), "{bad}");

    // Add 3 Axis + 1 Allies bots
    let _ = server.execute_console_command("bot addbot axis soldier Ax1", now);
    let _ = server.execute_console_command("bot addbot axis medic Ax2", now);
    let _ = server.execute_console_command("bot addbot axis engineer Ax3", now);
    let _ = server.execute_console_command("bot addbot allies medic Al1", now);
    assert_eq!(server.bot_runtime.manager.team_counts(), (3, 1));

    // balanceteams 0-arg immediate balance -> 2 vs 2
    let bal = server.execute_console_command("bot balanceteams", now);
    assert!(bal.contains("rebalanced 1 bot(s)"), "{bal}");
    assert_eq!(server.bot_runtime.manager.team_counts(), (2, 2));

    // balanceteams 0|1 toggle
    let off = server.execute_console_command("bot balanceteams 0", now);
    assert!(off.contains("BalanceTeams set to 0"), "{off}");
    assert!(!server.bot_runtime.balance_teams);
    let on = server.execute_console_command("bot balanceteams 1", now);
    assert!(on.contains("BalanceTeams set to 1"), "{on}");
    assert!(server.bot_runtime.balance_teams);

    // maxbotsperteam 1 trims teams down to 1 each and blocks adding over cap
    let cap = server.execute_console_command("bot maxbotsperteam 1", now);
    assert!(cap.contains("MaxBotsPerTeam set to 1"), "{cap}");
    assert_eq!(server.bot_runtime.max_bots_per_team, Some(1));
    assert_eq!(server.bot_runtime.manager.team_counts(), (1, 1));
    let blocked = server.execute_console_command("bot addbot axis soldier AxExtra", now);
    assert!(blocked.contains("MaxBotsPerTeam"), "{blocked}");

    // maxbotsperteam -1 removes per-team cap
    let uncap = server.execute_console_command("bot maxbotsperteam -1", now);
    assert!(uncap.contains("-1 (unlimited)"), "{uncap}");
    assert_eq!(server.bot_runtime.max_bots_per_team, None);

    // sleepbots 0|1
    let sl0 = server.execute_console_command("bot sleepbots 0", now);
    assert!(sl0.contains("SleepBots set to 0"), "{sl0}");
    assert!(!server.bot_runtime.scheduler.config.sleep_when_empty);
    let sl1 = server.execute_console_command("bot sleepbots 1", now);
    assert!(sl1.contains("SleepBots set to 1"), "{sl1}");
    assert!(server.bot_runtime.scheduler.config.sleep_when_empty);

    // pause 1 keeps bots connected while suppressing AI ticks
    let p1 = server.execute_console_command("bot pause 1", now);
    assert!(p1.contains("BotsPaused set to 1"), "{p1}");
    assert!(server.bot_runtime.bots_paused);
    assert_eq!(server.bot_count(), 2);
    {
        let empty_world = IbspCollisionWorld::empty();
        let ctx = BotWorldContext {
            tick: 1,
            level_time_ms: 1_000,
            dt_ms: 50,
            sv_fps: 20,
            human_count: 1,
            friendly_fire: true,
            world: &empty_world,
            navmesh: None,
            players: &[],
            vehicles: &[],
            smoke_clouds: &[],
            hazards: &[],
            pickups: &[],
            armed_dynamite: &[],
            unarmed_dynamite: &[],
            team_landmines: (0, 0),
            map_objectives: &[],
            capture_flags: &[],
            carryable_tasks: &[],
            mg42_emplacements: &[],
        };
        let batch = server.bot_runtime.step_tick(&ctx, None, None);
        assert!(batch.actions.is_empty());
    }
    let p0 = server.execute_console_command("bot pause 0", now);
    assert!(p0.contains("BotsPaused set to 0"), "{p0}");
    assert!(!server.bot_runtime.bots_paused);

    // kickbots [team] kicks only Axis, leaving Allies connected
    let k_ax = server.execute_console_command("bot kickbots axis", now);
    assert!(k_ax.contains("Kicked 1 bot(s)"), "{k_ax}");
    assert_eq!(server.bot_runtime.manager.team_counts(), (0, 1));
    let k_all = server.execute_console_command("bot kickbots", now);
    assert!(k_all.contains("Kicked 1 bot(s)"), "{k_all}");
    assert_eq!(server.bot_count(), 0);

    // bot help documents every command category
    let help = server.execute_console_command("bot help", now);
    for expected in [
        "moveskill",
        "maxbotsperteam",
        "balanceteams",
        "kickbots",
        "minclass",
        "maxclass",
        "weapon_restrict",
        "sleepbots",
        "pause",
        "debugbot",
        "show_goals",
        "show_routes",
        "show_scripts",
        "reload_scripts",
        "goal_create",
        "goal_edit",
        "goal_addaim",
        "goal_delete",
        "goal_list",
        "goal_save",
        "nav_rebake",
        "nav_link_add",
        "nav_link_remove",
    ] {
        assert!(help.contains(expected), "bot help missing '{expected}'");
    }

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn minclass_maxclass_and_weapon_restrict_drive_class_manager_and_weapon_restrictions() {
    let tmp = isolated_temp_dir("classes_weapons");
    let mut server = new_native_bot_server(&tmp, "test_classes");
    let now = Instant::now();

    let out_min = server.execute_console_command("bot minclass axis engineer 2", now);
    assert!(
        out_min.contains("MinClass Axis Engineer set to 2"),
        "{out_min}"
    );
    let out_max = server.execute_console_command("bot maxclass axis soldier 0", now);
    assert!(
        out_max.contains("MaxClass Axis Soldier set to 0"),
        "{out_max}"
    );
    assert_eq!(server.bot_runtime.class_manager.axis_limits.engineer.min, 2);
    assert_eq!(
        server.bot_runtime.class_manager.axis_limits.soldier.max,
        Some(0)
    );

    let chosen = server.bot_runtime.class_manager.choose_class(
        BotTeam::Axis,
        &TeamRosterCounts {
            medic: 1,
            engineer: 1,
            ..TeamRosterCounts::default()
        },
        &StageObjectiveDemand::default(),
        Some(BotClass::Soldier),
    );
    assert_eq!(chosen, BotClass::Engineer);

    // Unlimited maxclass via -1
    let uncap = server.execute_console_command("bot maxclass axis soldier -1", now);
    assert!(uncap.contains("set to -1"), "{uncap}");
    assert_eq!(
        server.bot_runtime.class_manager.axis_limits.soldier.max,
        None
    );

    // weapon_restrict blocks panzer for Axis, mortar for both, landmine for Axis
    let r_pz = server.execute_console_command("bot weapon_restrict axis panzer 1", now);
    assert!(r_pz.contains("restricted for Axis"), "{r_pz}");
    assert!(!server.bot_runtime.weapon_restrictions.is_weapon_allowed(
        BotTeam::Axis,
        BotClass::Soldier,
        WP_PANZERFAUST as u8,
    ));
    assert!(server.bot_runtime.weapon_restrictions.is_weapon_allowed(
        BotTeam::Allies,
        BotClass::Soldier,
        WP_PANZERFAUST as u8,
    ));

    let r_mt = server.execute_console_command("bot weapon_restrict both mortar 1", now);
    assert!(r_mt.contains("restricted for Both"), "{r_mt}");
    assert!(!server.bot_runtime.weapon_restrictions.is_weapon_allowed(
        BotTeam::Axis,
        BotClass::Soldier,
        WP_MORTAR2 as u8,
    ));
    assert!(!server.bot_runtime.weapon_restrictions.is_weapon_allowed(
        BotTeam::Allies,
        BotClass::Soldier,
        WP_MORTAR as u8,
    ));

    let r_lm = server.execute_console_command("bot weapon_restrict axis landmine 1", now);
    assert!(r_lm.contains("restricted for Axis"), "{r_lm}");
    assert!(!server.bot_runtime.weapon_restrictions.is_weapon_allowed(
        BotTeam::Axis,
        BotClass::Engineer,
        WP_LANDMINE as u8,
    ));
    assert!(
        !server
            .bot_runtime
            .weapon_restrictions
            .can_place_landmine(BotTeam::Axis, 0, 8)
    );

    // Re-allow panzer for Axis
    let u_pz = server.execute_console_command("bot weapon_restrict axis panzer 0", now);
    assert!(u_pz.contains("allowed for Axis"), "{u_pz}");
    assert!(server.bot_runtime.weapon_restrictions.is_weapon_allowed(
        BotTeam::Axis,
        BotClass::Soldier,
        WP_PANZERFAUST as u8,
    ));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn debugbot_reports_structured_introspection_and_clears_flags() {
    let tmp = isolated_temp_dir("debugbot");
    let mut server = new_native_bot_server(&tmp, "test_debug");
    let now = Instant::now();

    let _ = server.execute_console_command("bot addbot axis medic Alpha", now);
    let _ = server.execute_console_command("bot addbot allies engineer Beta", now);
    let _ = server.execute_console_command("bot goal_create DEFEND DEFEND_gate 100 200 16", now);

    let info = server.execute_console_command("bot debugbot 0 info", now);
    assert!(info.contains("[debugbot slot=0"), "{info}");
    assert!(info.contains("info:"), "{info}");
    assert!(info.contains("goal:"), "{info}");
    assert!(info.contains("class_brain:"), "{info}");
    assert!(info.contains("blackboard:"), "{info}");
    assert!(info.contains("aim:"), "{info}");
    assert!(
        server
            .bot_runtime
            .debug_bot_flags
            .get(&0)
            .is_some_and(|f| f.contains(BotDebugFlags::INFO))
    );

    let path = server.execute_console_command("bot debugbot Alpha path", now);
    assert!(path.contains("path:"), "{path}");
    let goals = server.execute_console_command("bot debugbot Alpha goals", now);
    assert!(goals.contains("active_goal:"), "{goals}");
    assert!(goals.contains("DEFEND_gate"), "{goals}");

    let fp = server.execute_console_command("bot debugbot all fpinfo", now);
    assert!(fp.contains("Alpha"), "{fp}");
    assert!(fp.contains("Beta"), "{fp}");
    assert!(fp.contains("fpinfo:"), "{fp}");

    let cleared = server.execute_console_command("bot debugbot all off", now);
    assert!(
        cleared.contains("Cleared debugbot flags for 2 bot(s)"),
        "{cleared}"
    );
    assert!(server.bot_runtime.debug_bot_flags.is_empty());

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn show_goals_show_routes_show_scripts_and_reload_scripts_hot_reload_live() {
    let tmp = isolated_temp_dir("scripts");
    let maps_dir = tmp.join("etmain").join("maps");
    let bot_toml_path = maps_dir.join("test_oasis.bot.toml");
    let goals_gm_path = maps_dir.join("test_oasis_goals.gm");
    let script_path = maps_dir.join("test_oasis.script");

    fs::write(
        &bot_toml_path,
        r#"
[[spot]]
name = "SNIPE_wall_tower"
kind = "snipe"
team = "axis"
pos = [120.0, -40.0, 64.0]
aim = [1.0, 0.0, 0.0]
priority = 0.80
max_users = 1
"#,
    )
    .expect("write .bot.toml");

    fs::write(
        &goals_gm_path,
        r#"
global Goals = {
    ATTACK_south_gate = {
        GoalType = "ATTACK",
        Position = Vector3(400, 120, 16),
        Radius = 72,
        Team = TEAM.ALLIES,
        Priority = 0.85,
    },
    ROUTE_west_tunnel = {
        GoalType = "ROUTE",
        Position = Vector3(200, -180, 0),
        Radius = 64,
    },
    MapRoutes = {
        ATTACK_south_gate = {
            ROUTE_west_tunnel = { Weight = 3.0, },
        },
    },
};
"#,
    )
    .expect("write _goals.gm");
    fs::write(&script_path, "game_manager { spawn {} }\n").expect("write .script");

    let mut server = new_native_bot_server(&tmp, "test_oasis");
    let now = Instant::now();
    let _ = server.execute_console_command("bot addbot allies engineer Sapper", now);
    assert_eq!(server.bot_count(), 1);

    let reloaded = server.execute_console_command("bot reload_scripts", now);
    assert!(
        reloaded.contains("Reloaded bot scripts for 'test_oasis'"),
        "{reloaded}"
    );
    assert!(reloaded.contains(".bot.toml spots=1"), "{reloaded}");
    assert!(reloaded.contains("_goals.gm imported=1"), "{reloaded}");
    assert_eq!(
        server.bot_count(),
        1,
        "reload_scripts must keep bots connected"
    );

    let filtered = server.execute_console_command("bot show_goals ATTACK_*", now);
    assert!(filtered.contains("ATTACK_south_gate"), "{filtered}");
    assert!(!filtered.contains("SNIPE_wall_tower"), "{filtered}");

    let routes = server.execute_console_command("bot show_routes", now);
    assert!(routes.contains("ROUTE_west_tunnel"), "{routes}");
    assert!(routes.contains("ATTACK_south_gate"), "{routes}");

    let scripts = server.execute_console_command("bot show_scripts", now);
    assert!(scripts.contains("test_oasis.bot.toml"), "{scripts}");
    assert!(scripts.contains("test_oasis_goals.gm"), "{scripts}");
    assert!(scripts.contains("test_oasis.script"), "{scripts}");

    // Modify .bot.toml on disk and hot-reload without restarting
    fs::write(
        &bot_toml_path,
        r#"
[[spot]]
name = "SNIPE_wall_tower"
kind = "snipe"
team = "axis"
pos = [120.0, -40.0, 64.0]
priority = 0.80

[[spot]]
name = "DEFEND_pump_room"
kind = "defense"
team = "axis"
pos = [-64.0, 320.0, 24.0]
priority = 0.90
"#,
    )
    .expect("update .bot.toml");
    let reloaded2 = server.execute_console_command("bot reload_scripts", now);
    assert!(reloaded2.contains(".bot.toml spots=2"), "{reloaded2}");
    let all_goals = server.execute_console_command("bot show_goals", now);
    assert!(all_goals.contains("DEFEND_pump_room"), "{all_goals}");

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn goal_authoring_create_edit_addaim_list_delete_and_save_roundtrip() {
    let tmp = isolated_temp_dir("goal_author");
    let mut server = new_native_bot_server(&tmp, "test_author");
    let now = Instant::now();

    // Create goals covering multiple #220 MapGoal types + ROUTE
    let c1 =
        server.execute_console_command("bot goal_create DEFEND DEFEND_bridge 512 -256 32", now);
    assert!(c1.contains("Created goal 'DEFEND_bridge' (DEFEND)"), "{c1}");
    let c2 = server.execute_console_command("bot goal_create SNIPE SNIPE_hill -128 640 128", now);
    assert!(c2.contains("Created goal 'SNIPE_hill' (SNIPE)"), "{c2}");
    let c3 =
        server.execute_console_command("bot goal_create ROUTE ROUTE_flank_east 300 400 16", now);
    assert!(c3.contains("Created ROUTE node 'ROUTE_flank_east'"), "{c3}");

    // Edit every supported property on DEFEND_bridge
    assert!(
        server
            .execute_console_command("bot goal_edit DEFEND_bridge priority 0.95", now)
            .contains("0.95")
    );
    assert!(
        server
            .execute_console_command("bot goal_edit DEFEND_bridge radius 96", now)
            .contains("96.0")
    );
    assert!(
        server
            .execute_console_command("bot goal_edit DEFEND_bridge stance crouch", now)
            .contains("crouch")
    );
    assert!(
        server
            .execute_console_command("bot goal_edit DEFEND_bridge team axis", now)
            .contains("axis")
    );
    assert!(
        server
            .execute_console_command("bot goal_edit DEFEND_bridge mincamptime 3.5", now)
            .contains("3.50s")
    );
    assert!(
        server
            .execute_console_command("bot goal_edit DEFEND_bridge maxcamptime 8.0", now)
            .contains("8.00s")
    );
    assert!(
        server
            .execute_console_command("bot goal_edit DEFEND_bridge role DEFENDER1|SNIPER", now)
            .contains("DEFENDER1|SNIPER")
    );
    assert!(
        server
            .execute_console_command("bot goal_edit DEFEND_bridge maxusers 3", now)
            .contains("3")
    );
    assert!(
        server
            .execute_console_command("bot goal_edit DEFEND_bridge enabled 1", now)
            .contains("1")
    );
    assert!(
        server
            .execute_console_command("bot goal_edit DEFEND_bridge tag DEFEND_main_bridge", now)
            .contains("DEFEND_main_bridge")
    );

    // Add aim vector
    let aim = server.execute_console_command("bot goal_addaim DEFEND_main_bridge 0 10 0", now);
    assert!(
        aim.contains("Added aim vector #1 (0.000, 1.000, 0.000)"),
        "{aim}"
    );

    // Verify in-memory properties
    {
        let goals = server.bot_runtime.classic_goals.as_ref().expect("goals");
        let g = goals
            .goals
            .iter()
            .find(|g| g.name == "DEFEND_main_bridge")
            .expect("renamed goal");
        assert!((g.base_priority - 0.95).abs() < 1e-4);
        assert!((g.props.radius - 96.0).abs() < 1e-4);
        assert_eq!(g.props.stance, GoalStance::Crouch);
        assert!(g.props.is_available_for(BotTeam::Axis));
        assert!(!g.props.is_available_for(BotTeam::Allies));
        assert_eq!(g.props.min_camp_time_ms, 3_500);
        assert_eq!(g.props.max_camp_time_ms, 8_000);
        assert_eq!(
            g.props.role_mask,
            BotRoleMask::DEFENDER1 | BotRoleMask::SNIPER
        );
        assert_eq!(g.slot_caps.max_in_use, 3);
        assert_eq!(g.props.aim_vectors.len(), 1);
    }

    // List and save round-trip via ClassicBotHints::parse_toml
    let list = server.execute_console_command("bot goal_list DEFEND_*", now);
    assert!(list.contains("DEFEND_main_bridge"), "{list}");
    assert!(!list.contains("SNIPE_hill"), "{list}");

    let save = server.execute_console_command("bot goal_save", now);
    assert!(save.contains("Saved 2 authored goal(s)"), "{save}");
    let saved_path = tmp.join("etmain").join("maps").join("test_author.bot.toml");
    assert!(saved_path.is_file(), "saved .bot.toml must exist");
    let raw = fs::read_to_string(&saved_path).expect("read saved .bot.toml");
    let parsed = ClassicBotHints::parse_toml(&raw).expect("saved .bot.toml must parse cleanly");
    assert_eq!(parsed.spots.len(), 2);
    assert_eq!(parsed.spots[0].name, "DEFEND_main_bridge");
    assert!((parsed.spots[0].pos - Vec3::new(512.0, -256.0, 32.0)).length() < 0.1);
    assert_eq!(parsed.spots[0].max_users, 3);
    assert!(parsed.spots[0].aim_dir.is_some());

    // Delete goal
    let del = server.execute_console_command("bot goal_delete SNIPE_hill", now);
    assert!(del.contains("Deleted goal 'SNIPE_hill'"), "{del}");
    let remaining = server.execute_console_command("bot goal_list", now);
    assert!(!remaining.contains("SNIPE_hill"), "{remaining}");
    assert!(remaining.contains("DEFEND_main_bridge"), "{remaining}");

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn nav_rebake_and_nav_link_add_remove_refresh_navmesh_and_persist_overrides() {
    let tmp = isolated_temp_dir("nav_author");
    let bsp_bytes = minimal_synthetic_bsp();
    let bsp_path = tmp.join("etmain").join("maps").join("test_arena.bsp");
    fs::write(&bsp_path, &bsp_bytes).expect("write synthetic .bsp");

    let mut server = new_native_bot_server(&tmp, "test_arena");
    let now = Instant::now();

    // Rebake navmesh from synthetic BSP and verify navcache updated
    let rebake = server.execute_console_command("bot nav_rebake", now);
    assert!(
        rebake.contains("Re-baked navmesh for 'test_arena'"),
        "{rebake}"
    );
    let nav = server.navmesh().expect("active navmesh after rebake");
    assert!(nav.total_polys() > 0);
    let initial_links = nav.offmesh_links.len();
    let crc = bsp_cache_crc(&bsp_bytes);
    let cache_path = navcache_path_for_map(&tmp, "test_arena", crc).expect("cache path");
    assert!(
        cache_path.is_file(),
        "navcache file must exist after rebake"
    );

    // Add ladder + jump off-mesh links
    let add_lad =
        server.execute_console_command("bot nav_link_add ladder 32 32 0 32 32 128 1", now);
    assert!(add_lad.contains("Added off-mesh ladder link"), "{add_lad}");
    let add_jmp = server.execute_console_command("bot nav_link_add jump 64 64 0 160 64 64 0", now);
    assert!(add_jmp.contains("Added off-mesh jump link"), "{add_jmp}");

    {
        let nav = server.navmesh().expect("navmesh");
        assert_eq!(nav.offmesh_links.len(), initial_links + 2);
        let lad = nav.offmesh_links[initial_links];
        assert_eq!(lad.area_flags, NAV_AREA_LADDER);
        assert!(lad.bidirectional);
        let jmp = nav.offmesh_links[initial_links + 1];
        assert_eq!(jmp.area_flags, NAV_AREA_JUMP_PAD);
        assert!(!jmp.bidirectional);
    }

    // Verify persisted .navlinks.toml parses cleanly
    let navlinks_path = tmp
        .join("etmain")
        .join("maps")
        .join("test_arena.navlinks.toml");
    assert!(navlinks_path.is_file(), ".navlinks.toml must be written");
    let parsed_links =
        parse_navlinks_toml(&fs::read_to_string(&navlinks_path).expect("read .navlinks.toml"))
            .expect("parse .navlinks.toml");
    assert!(parsed_links.len() >= 2);

    // Remove the ladder link
    let rem = server.execute_console_command(&format!("bot nav_link_remove {initial_links}"), now);
    assert!(rem.contains("Removed off-mesh link"), "{rem}");
    assert_eq!(
        server.navmesh().expect("navmesh").offmesh_links.len(),
        initial_links + 1
    );

    // Re-bake again and confirm surviving custom jump link override is re-applied
    let rebake2 = server.execute_console_command("bot nav_rebake", now);
    assert!(rebake2.contains("custom override(s)"), "{rebake2}");
    let nav_after = server.navmesh().expect("navmesh after second rebake");
    assert!(nav_after.offmesh_links.iter().any(|l| {
        l.area_flags == NAV_AREA_JUMP_PAD && (l.start - Vec3::new(64.0, 64.0, 0.0)).length() < 1.0
    }));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn authoring_rejects_path_traversal_and_unauthorized_clients() {
    let tmp = isolated_temp_dir("security");
    let mut server = new_native_bot_server(&tmp, "test_sec");
    let now = Instant::now();

    // Path traversal rejection on sanitize_authoring_map_stem & bot goal_save
    for hostile in [
        "",
        ".",
        "..",
        "../evil",
        "../../etc/passwd",
        "sub/map",
        "foo\\bar",
        "C:evil",
        "bad\0name",
        "map with space",
    ] {
        assert!(
            sanitize_authoring_map_stem(hostile).is_err(),
            "hostile stem '{hostile:?}' must be rejected"
        );
        let args = CmdArgs::tokenize(&format!("bot goal_save \"{hostile}\""));
        let res = server.execute_omnibot_console_command(&args, now);
        assert!(
            res.contains("Failed to save goals"),
            "goal_save must reject hostile arg '{hostile:?}', got: {res}"
        );
    }
    assert!(!tmp.join("evil.bot.toml").exists());
    assert!(!tmp.join("etmain").join("evil.bot.toml").exists());

    // Unauthorized client (sv_cheats 0, is_admin false) rejected for authoring & admin commands
    let unauth_client = BotCommandCaller::Client {
        slot_idx: 3,
        origin: Vec3::new(100.0, 200.0, 32.0),
        view_angles: Vec3::new(0.0, 90.0, 0.0),
        is_admin: false,
    };
    for cmd_str in [
        "bot goal_create CAMP sneak 0 0 0",
        "bot goal_edit sneak priority 1.0",
        "bot goal_addaim sneak 1 0 0",
        "bot goal_delete sneak",
        "bot goal_list",
        "bot goal_save test_sec",
        "bot nav_rebake",
        "bot nav_link_add ladder 0 0 0 0 0 64",
        "bot nav_link_remove 0",
        "bot reload_scripts",
        "bot debugbot 0 info",
        "bot moveskill 0",
        "bot pause 1",
    ] {
        let args = CmdArgs::tokenize(cmd_str);
        let out = server.execute_omnibot_command_with_caller(&args, unauth_client, now);
        assert!(
            out.contains("Permission denied"),
            "unauthorized client must be denied '{cmd_str}', got: {out}"
        );
    }

    // Enabling sv_cheats 1 allows client authoring using caller's live origin & view_angles
    let _ = server.state.cvars.force_set("sv_cheats", "1");
    let create_args = CmdArgs::tokenize("bot goal_create CAMP client_spot");
    let create_out = server.execute_omnibot_command_with_caller(&create_args, unauth_client, now);
    assert!(
        create_out.contains("Created goal 'client_spot' (CAMP) at (100.0, 200.0, 32.0)"),
        "{create_out}"
    );
    let aim_args = CmdArgs::tokenize("bot goal_addaim client_spot");
    let aim_out = server.execute_omnibot_command_with_caller(&aim_args, unauth_client, now);
    assert!(
        aim_out.contains("Added aim vector #1 (0.000, 1.000, 0.000)"),
        "{aim_out}"
    );

    // Server-admin commands remain blocked for non-admin clients even with sv_cheats 1
    let admin_args = CmdArgs::tokenize("bot pause 1");
    let admin_out = server.execute_omnibot_command_with_caller(&admin_args, unauth_client, now);
    assert!(admin_out.contains("Permission denied"), "{admin_out}");

    let _ = fs::remove_dir_all(&tmp);
}
