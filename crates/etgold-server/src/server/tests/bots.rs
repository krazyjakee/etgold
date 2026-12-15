use super::*;

#[test]
fn bots_addbot_kickbots_status_debug_and_oob_reporting() {
    let mut server = DedicatedServer::bind(test_server_config()).expect("bind server");
    let desc = MapDescriptor::native_world("bot_oasis");
    server
        .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
        .expect("load map");

    // All core bot_* cvars are registered on startup.
    for name in [
        "bot_enable",
        "bot_minplayers",
        "bot_maxbots",
        "bot_difficulty",
        "bot_skill",
        "bot_fill_mode",
        "bot_sleep_when_empty",
        "bot_debug",
    ] {
        assert!(
            server.cvars().get(name).is_some(),
            "expected cvar '{name}' to be registered"
        );
    }

    let now = Instant::now();
    let add1 = server.execute_console_command("addbot axis medic Hans", now);
    assert!(add1.contains("Added bot 'Hans'"), "unexpected add1: {add1}");
    let add2 = server.execute_console_command("addbot allies engineer", now);
    assert!(add2.contains("Added bot"), "unexpected add2: {add2}");

    assert_eq!(server.bot_count(), 2);
    assert_eq!(server.human_client_count(), 0);
    assert_eq!(server.active_client_count(), 2);

    // OOB getinfo distinguishes total clients, humans (0), and bots (2).
    let info = server.state.build_info_response_info(Some("chal123"));
    assert_eq!(info.get("clients"), Some("2"));
    assert_eq!(info.get("humans"), Some("0"));
    assert_eq!(info.get("bots"), Some("2"));

    // Console `status`, `bot_status`, and `bot_debug` report bots with ping 0 / BOT address.
    let status_out = server.execute_console_command("status", now);
    assert!(status_out.contains("Hans"));
    assert!(status_out.contains("BOT"));

    let bot_status = server.execute_console_command("bot_status", now);
    assert!(bot_status.contains("total=2"));
    assert!(bot_status.contains("Hans"));

    let debug_out = server.execute_console_command("bot_debug budgets|goals", now);
    assert!(debug_out.contains("bot_debug set to 0x3"));

    // Team-scoped and global `kickbots` cleanly remove bot slots.
    let kick_axis = server.execute_console_command("kickbots axis", now);
    assert!(kick_axis.contains("Kicked 1 bot(s)"));
    assert_eq!(server.bot_count(), 1);
    let kick_rest = server.execute_console_command("kickbots", now);
    assert!(kick_rest.contains("Kicked 1 bot(s)"));
    assert_eq!(server.bot_count(), 0);
    assert_eq!(server.active_client_count(), 0);
}

#[test]
fn bots_sleep_when_empty_and_tick_usercmds_on_native_objective_map() {
    use etgold_bsp::EGW_FORMAT_VERSION;

    let entity_lump = concat!(
        "{\n\"classname\" \"worldspawn\"\n}\n",
        "{\n\"classname\" \"team_CTF_redspawn\"\n\"origin\" \"-512 0 64\"\n}\n",
        "{\n\"classname\" \"team_CTF_bluespawn\"\n\"origin\" \"512 0 64\"\n}\n",
        "{\n\"classname\" \"team_WOLF_checkpoint\"\n\"targetname\" \"flag_mid\"\n",
        "\"origin\" \"0 0 64\"\n}\n",
    );
    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "native_objective_bot_arena".to_owned(),
        world_mins: [-2048.0, -2048.0, -64.0],
        world_maxs: [2048.0, 2048.0, 512.0],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: entity_lump.to_owned(),
        territory_links: Vec::new(),
        interior_lightmaps: Vec::new(),
        sun: Default::default(),
        probe_volume: None,
        command_map: None,
        tiles: Vec::new(),
        instances: Vec::new(),
        collision_brushes: Vec::new(),
        inline_models: Vec::new(),
        portal_areas: Vec::new(),
        bsp_prefabs: Vec::new(),
        territories: Vec::new(),
        materials: Vec::new(),
        grass_layers: Vec::new(),
    };
    let world = EgwCollisionWorld::from_manifest(&manifest, Vec::new());

    let mut server = DedicatedServer::bind(test_server_config()).expect("bind server");
    let desc = MapDescriptor::native_world("native_objective_bot_arena");
    server
        .load_map_with_world(&desc, Box::new(world))
        .expect("load native objective map");

    // Non-Territory Native objective maps still hook into goal auto-discovery.
    let goals = server
        .bot_runtime()
        .classic_goals
        .as_ref()
        .expect("objective goals discovered on non-territory Native map");
    assert!(
        !goals.goals.is_empty(),
        "expected discovered objective goals"
    );

    let mut now = Instant::now();
    let _ = server.execute_console_command("addbot axis soldier", now);
    let _ = server.execute_console_command("addbot allies medic", now);
    assert_eq!(server.bot_count(), 2);

    // Default `bot_sleep_when_empty 1` idles cleanly with 0 humans connected.
    now += Duration::from_millis(50);
    server.tick(50, now).expect("hibernating tick");
    assert!(server.bot_runtime().scheduler.telemetry().hibernating);
    assert!(
        server
            .bot_runtime()
            .scheduler
            .telemetry()
            .total_hibernated_ticks
            >= 1
    );

    // Disabling `bot_sleep_when_empty` wakes bots and feeds synthesized UserCmds into pmove.
    let _ = server.execute_console_command("bot_sleep_when_empty 0", now);
    let initial_origin = server.hosts.active().client_player_state(0).origin;
    for _ in 0..20 {
        now += Duration::from_millis(50);
        server.tick(50, now).expect("active bot tick");
    }
    assert!(!server.bot_runtime().scheduler.telemetry().hibernating);
    let bot0 = server.state.clients[0].as_ref().expect("bot 0 slot");
    assert!(bot0.is_bot);
    assert!(bot0.last_raw_usercmd_time > 0, "bot UserCmd should tick");
    let final_origin = server.hosts.active().client_player_state(0).origin;
    assert!(
        final_origin.distance(initial_origin) > 1.0,
        "bot should move via bg_pmove (start={initial_origin:?}, end={final_origin:?})"
    );
}

#[test]
fn bots_yield_slot_for_joining_human_when_server_is_full() {
    let mut cfg = test_server_config();
    cfg.max_clients = 2;
    let mut server = DedicatedServer::bind(cfg).expect("bind server");
    let mut desc = MapDescriptor::native_world("full_bot_yield");
    desc.max_clients = 2;
    server
        .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
        .expect("load map");

    let mut now = Instant::now();
    let _ = server.execute_console_command("addbot axis", now);
    let _ = server.execute_console_command("addbot allies", now);
    assert_eq!(server.bot_count(), 2);
    assert_eq!(server.active_client_count(), 2);

    // Connecting human on a full bot server evicts a bot instead of being rejected.
    let mut client_cfg = NetClientConfig::default();
    client_cfg
        .userinfo
        .set(ETGOLD_USERINFO_KEY, &native_etgold_userinfo())
        .unwrap();
    client_cfg.userinfo.set("name", "HumanHero").unwrap();
    let mut client = NetClient::bind_ephemeral(client_cfg).expect("client");
    client.connect(server.local_addr()).expect("connect");

    for _ in 0..25 {
        now += Duration::from_millis(50);
        server.tick(50, now).expect("server tick");
        let _ = client.poll().expect("client poll");
        if server.human_client_count() == 1 {
            break;
        }
    }
    assert_eq!(server.human_client_count(), 1);
    assert_eq!(server.bot_count(), 1);
    assert_eq!(server.active_client_count(), 2);
}

#[test]
fn classic_maps_disable_native_bots_and_delegate_to_omnibot() {
    let mut server = DedicatedServer::bind(test_server_config()).expect("bind server");
    let classic = MapDescriptor::classic("oasis");
    server
        .load_map_with_world(&classic, Box::new(IbspCollisionWorld::empty()))
        .expect("load classic map");
    assert_eq!(server.mode(), EtGoldServerMode::Classic);

    // Native bot runtime stays completely inactive on Classic maps: no goals, no navmesh, and
    // `bot_minplayers` / `bot_enable` never spawn ETGold's native bots (Omni-Bot owns them).
    assert!(server.bot_runtime().classic_goals.is_none());
    assert!(server.navmesh().is_none());

    let mut now = Instant::now();
    let _ = server.execute_console_command("set bot_enable 1", now);
    let _ = server.execute_console_command("set bot_minplayers 8", now);
    let _ = server.execute_console_command("set bot_sleep_when_empty 0", now);
    for _ in 0..25 {
        now += Duration::from_millis(50);
        server.tick(50, now).expect("classic tick");
    }
    assert_eq!(server.bot_count(), 0);
    assert_eq!(server.bot_runtime().manager.bot_count(), 0);
    assert_eq!(server.bot_runtime().scheduler.telemetry().total_ticks, 0);

    // Native `addbot` / `kickbots` / `bot_debug` do not run native bot logic on Classic maps.
    let add_out = server.execute_console_command("addbot axis medic Hans", now);
    assert!(
        add_out.contains("Omni-Bot"),
        "expected Omni-Bot guidance on Classic addbot: {add_out}"
    );
    assert_eq!(server.bot_count(), 0);
    let debug_out = server.execute_console_command("bot_debug", now);
    assert!(debug_out.contains("Omni-Bot"));
    let status_out = server.execute_console_command("bot_status", now);
    assert!(status_out.contains("native_ai=disabled"));

    // Classic `CS_SERVERINFO` omits inactive native bot cvars.
    let serverinfo = server.state.build_serverinfo();
    assert!(serverinfo.get("bot_enable").is_none());
    assert!(serverinfo.get("bot_minplayers").is_none());
    assert!(serverinfo.get("bot_difficulty").is_none());

    // `qagame` Omni-Bot can allocate, name, and free bot slots via `G_BOT_ALLOCATE_CLIENT` /
    // `G_BOT_FREE_CLIENT`, and OOB/status report them accurately without waking `bot_runtime`.
    let omni_slot = server.state.bot_allocate_client(-1);
    assert!(omni_slot >= 0, "expected free Omni-Bot slot");
    server
        .state
        .set_userinfo(omni_slot, r"\name\^2OmniBot\team\r");
    assert_eq!(server.bot_count(), 1);
    assert_eq!(server.bot_runtime().manager.bot_count(), 0);
    let info = server.state.build_info_response_info(Some("chal"));
    assert_eq!(info.get("clients"), Some("1"));
    assert_eq!(info.get("bots"), Some("1"));
    assert_eq!(info.get("humans"), Some("0"));
    let console_status = server.execute_console_command("status", now);
    assert!(console_status.contains("OmniBot"));
    assert!(console_status.contains("BOT"));

    now += Duration::from_millis(50);
    server.tick(50, now).expect("tick with omnibot slot");
    assert_eq!(server.bot_runtime().scheduler.telemetry().total_ticks, 0);

    server.state.bot_free_client(omni_slot);
    assert_eq!(server.bot_count(), 0);

    // Transitioning from Native (with active native bots) to Classic drops all native bots.
    let native = MapDescriptor::native_world("ironvalley");
    server
        .load_map_with_world(&native, Box::new(IbspCollisionWorld::empty()))
        .expect("load native map");
    assert_eq!(server.mode(), EtGoldServerMode::Native);
    let _ = server.execute_console_command("set bot_minplayers 0", now);
    let _ = server.execute_console_command("addbot axis soldier", now);
    let _ = server.execute_console_command("addbot allies medic", now);
    assert_eq!(server.bot_count(), 2);
    assert_eq!(server.bot_runtime().manager.bot_count(), 2);

    server
        .load_map_with_world(&classic, Box::new(IbspCollisionWorld::empty()))
        .expect("switch back to classic map");
    assert_eq!(server.mode(), EtGoldServerMode::Classic);
    assert_eq!(server.bot_count(), 0);
    assert_eq!(server.bot_runtime().manager.bot_count(), 0);
}

#[test]
fn bots_territory_director_navmesh_loading_and_vehicle_ai_hook() {
    use etgold_bsp::{
        EGW_FORMAT_VERSION, ENAV_FORMAT_VERSION, EgwTerritoryRegion, NAV_AREA_WALKABLE, NavPoly,
        NavPolyVerts, NavTile,
    };

    let root = std::env::temp_dir().join(format!(
        "etgold-server-bots-territory-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let maps_dir = root.join("etmain/maps");
    fs::create_dir_all(&maps_dir).unwrap();

    let entity_lump = concat!(
        "{\n\"classname\" \"worldspawn\"\n}\n",
        "{\n\"classname\" \"team_CTF_redspawn\"\n\"origin\" \"-1800 0 64\"\n}\n",
        "{\n\"classname\" \"team_CTF_bluespawn\"\n\"origin\" \"1800 0 64\"\n}\n",
        "{\n\"classname\" \"territory_capture_point\"\n\"region_id\" \"mid\"\n",
        "\"point_name\" \"Bridge\"\n\"origin\" \"0 0 64\"\n\"radius\" \"256\"\n}\n",
        "{\n\"classname\" \"vehicle_spawn\"\n\"vehicle_type\" \"tank\"\n\"team\" \"axis\"\n",
        "\"origin\" \"-1600 0 32\"\n\"angle\" \"0\"\n}\n",
    );
    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "bot_territory_valley".to_owned(),
        world_mins: [-4096.0, -4096.0, -256.0],
        world_maxs: [4096.0, 4096.0, 1024.0],
        navmesh_path: Some("maps/bot_territory_valley.egwnav".to_owned()),
        grass_mask_path: None,
        entity_string: entity_lump.to_owned(),
        territory_links: vec![
            ("axis_hq".to_owned(), "mid".to_owned()),
            ("mid".to_owned(), "allies_hq".to_owned()),
        ],
        interior_lightmaps: Vec::new(),
        sun: Default::default(),
        probe_volume: None,
        command_map: None,
        tiles: Vec::new(),
        instances: Vec::new(),
        collision_brushes: Vec::new(),
        inline_models: Vec::new(),
        portal_areas: Vec::new(),
        bsp_prefabs: Vec::new(),
        territories: vec![
            EgwTerritoryRegion {
                id: "axis_hq".to_owned(),
                name: "Axis HQ".to_owned(),
                mins: [-3000.0, -512.0, -64.0],
                maxs: [-1200.0, 512.0, 512.0],
                is_hq_team: Some("axis".to_owned()),
            },
            EgwTerritoryRegion {
                id: "mid".to_owned(),
                name: "Mid Bridge".to_owned(),
                mins: [-512.0, -512.0, -64.0],
                maxs: [512.0, 512.0, 512.0],
                is_hq_team: None,
            },
            EgwTerritoryRegion {
                id: "allies_hq".to_owned(),
                name: "Allies HQ".to_owned(),
                mins: [1200.0, -512.0, -64.0],
                maxs: [3000.0, 512.0, 512.0],
                is_hq_team: Some("allies".to_owned()),
            },
        ],
        materials: Vec::new(),
        grass_layers: Vec::new(),
    };
    fs::write(
        maps_dir.join("bot_territory_valley.egw"),
        manifest.to_manifest_string().expect("serialize egw"),
    )
    .unwrap();

    let nav = EgwNavMesh {
        version: ENAV_FORMAT_VERSION,
        origin_xy: [-4096.0, -4096.0],
        tile_size: 8192.0,
        grid_dims: [1, 1],
        agent_radius: 18.0,
        agent_height: 72.0,
        agent_crouch_height: 48.0,
        max_step_height: 18.0,
        world_mins: Vec3::new(-4096.0, -4096.0, -64.0),
        world_maxs: Vec3::new(4096.0, 4096.0, 512.0),
        tiles: vec![NavTile {
            tx: 0,
            ty: 0,
            mins: Vec3::new(-2500.0, -512.0, 0.0),
            maxs: Vec3::new(2500.0, 512.0, 64.0),
            verts: vec![
                Vec3::new(-2500.0, -512.0, 0.0),
                Vec3::new(2500.0, -512.0, 0.0),
                Vec3::new(2500.0, 512.0, 0.0),
                Vec3::new(-2500.0, 512.0, 0.0),
            ],
            polys: vec![NavPoly {
                verts: NavPolyVerts::from([0, 1, 2, 3]),
                mins: Vec3::new(-2500.0, -512.0, 0.0),
                maxs: Vec3::new(2500.0, 512.0, 0.0),
                center: Vec3::ZERO,
                normal: Vec3::Z,
                area_flags: NAV_AREA_WALKABLE,
                clearance_radius: 128.0,
                first_link: 0,
                link_count: 0,
            }],
            links: Vec::new(),
        }],
        offmesh_links: Vec::new(),
    };
    fs::write(
        maps_dir.join("bot_territory_valley.egwnav"),
        nav.encode().expect("encode ENAV1"),
    )
    .unwrap();

    let mut cfg = test_server_config();
    cfg.fs_basepath = root.clone();
    cfg.fs_homepath = root.clone();
    let mut server = DedicatedServer::bind_with_hosts(
        cfg,
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
        Box::new(NativeVehicleGameHost::new()),
    )
    .expect("bind server");
    server
        .load_map_by_name("bot_territory_valley")
        .expect("load territory map");

    // Territory engine, ENAV1 navmesh, and NativeVehicleGameHost tank snapshot all wired.
    assert!(server.territory_engine.is_some());
    assert!(server.bot_runtime().classic_goals.is_none());
    assert_eq!(server.navmesh().map(EgwNavMesh::total_polys), Some(1));
    assert_eq!(
        server
            .hosts
            .active()
            .bot_vehicle_snapshots(&|_| false)
            .len(),
        1
    );

    let mut now = Instant::now();
    let _ = server.execute_console_command("bot_sleep_when_empty 0", now);
    let _ = server.execute_console_command("addbot axis engineer", now);
    let _ = server.execute_console_command("addbot allies medic", now);

    for _ in 0..25 {
        now += Duration::from_millis(50);
        server.tick(50, now).expect("territory bot tick");
    }
    assert!(server.bot_runtime().scheduler.telemetry().total_ticks >= 25);
    assert!(
        server.state.clients[0]
            .as_ref()
            .unwrap()
            .last_raw_usercmd_time
            > 0
    );
    assert!(
        server.state.clients[1]
            .as_ref()
            .unwrap()
            .last_raw_usercmd_time
            > 0
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn omnibot_cfg_drives_native_bots_and_respects_explicit_overrides() {
    let root = std::env::temp_dir().join(format!(
        "etgold-server-omnibot-compat-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let omni_user = root.join("legacy/omni-bot/et/user");
    fs::create_dir_all(&omni_user).unwrap();
    fs::write(
        omni_user.join("omni-bot.cfg"),
        "[ServerManager]\nMinBots = -1\nMaxBots = 6\nBalanceTeams = 1\nSleepBots = 0\n\n\
         [Difficulty]\nCurrentDifficulty = 4\n",
    )
    .unwrap();

    let mut cfg = test_server_config();
    cfg.fs_basepath = root.clone();
    cfg.fs_homepath = root.clone();
    cfg.fs_game = "legacy".to_owned();
    cfg.max_clients = 16;

    let mut server = DedicatedServer::bind_with_hosts(
        cfg,
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
        Box::new(NativeVehicleGameHost::new()),
    )
    .expect("bind");

    let now = Instant::now();
    // Standard ET:Legacy `legacy.cfg` settings — no ETGold-specific `bot_*` cvars needed.
    let _ = server.execute_console_command("set omnibot_enable 1", now);
    let _ = server.execute_console_command("set omnibot_path \"./legacy/omni-bot\"", now);

    // Load a Classic map first (simulating stale Classic `omnibot_playing` & `P` cvars).
    let classic = MapDescriptor::classic("oasis");
    server
        .load_map_with_world(&classic, Box::new(IbspCollisionWorld::empty()))
        .expect("load classic");
    server.state.cvar_register(
        "omnibot_playing",
        "5",
        (CvarFlags::SERVERINFO_NOUPDATE | CvarFlags::ROM).bits(),
    );
    server.state.cvar_register(
        "P",
        "----12121-2",
        (CvarFlags::SERVERINFO_NOUPDATE | CvarFlags::ROM).bits(),
    );
    server
        .state
        .cvar_register("sv_mapname", "oasis", CvarFlags::SERVERINFO.bits());

    // Switch to a Native `.egw` map: `omni-bot.cfg` automatically populates 6 (3v3) native bots
    // and updates stale Classic serverinfo cvars (`omnibot_playing`, `P`, `sv_mapname`).
    let native = MapDescriptor::native_world("ironvalley");
    server
        .load_map_with_world(&native, Box::new(IbspCollisionWorld::empty()))
        .expect("load native");
    assert_eq!(server.mode(), EtGoldServerMode::Native);
    assert_eq!(server.bot_runtime.manager.config.min_players, 6);
    assert_eq!(
        server.bot_runtime.manager.config.difficulty,
        crate::bots::BotDifficulty::Expert
    );
    assert!(!server.bot_runtime.scheduler.config.sleep_when_empty);

    server.tick(50, now).expect("tick native");
    assert_eq!(server.bot_count(), 6);
    server.sync_native_serverinfo_status();

    let info = server.state.build_serverinfo();
    assert_eq!(info.get("omnibot_playing"), Some("6"));
    assert_eq!(info.get("sv_mapname"), Some("ironvalley"));
    let team_map = info.get("P").expect("P key in serverinfo");
    assert_eq!(team_map.len(), 6);
    assert_eq!(team_map.matches('1').count(), 3);
    assert_eq!(team_map.matches('2').count(), 3);

    // Explicit `bot_minplayers` override takes precedence over `omni-bot.cfg` across map reloads.
    let _ = server.execute_console_command("set bot_minplayers 2", now);
    server
        .load_map_with_world(&native, Box::new(IbspCollisionWorld::empty()))
        .expect("reload native");
    assert_eq!(server.bot_runtime.manager.config.min_players, 2);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn omnibot_console_commands_work_in_native_mode() {
    let mut cfg = test_server_config();
    cfg.max_clients = 16;
    let mut server = DedicatedServer::bind_with_hosts(
        cfg,
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
        Box::new(NativeVehicleGameHost::new()),
    )
    .expect("bind");
    let native = MapDescriptor::native_world("ironvalley");
    server
        .load_map_with_world(&native, Box::new(IbspCollisionWorld::empty()))
        .expect("load native");

    let now = Instant::now();
    let out = server.execute_console_command("bot maxbots 4", now);
    assert!(out.contains("MaxBots set to 4"), "got: {out}");
    assert_eq!(server.bot_count(), 4);

    let out = server.execute_console_command("bot difficulty 6", now);
    assert!(out.contains("Insane"), "got: {out}");
    assert_eq!(
        server.bot_runtime.manager.config.difficulty,
        crate::bots::BotDifficulty::Insane
    );

    let out = server.execute_console_command("bot addbot 1 2 FieldMedic", now);
    assert!(out.contains("Added bot"), "got: {out}");
    assert_eq!(server.bot_count(), 5);

    let out = server.execute_console_command("bot kickbot FieldMedic", now);
    assert!(out.contains("Kicked bot"), "got: {out}");
    assert_eq!(server.bot_count(), 4);

    let out = server.execute_console_command("bot kickall", now);
    assert!(out.contains("Kicked 4 bot(s)"), "got: {out}");
    assert_eq!(server.bot_count(), 0);
    assert_eq!(server.bot_runtime.manager.config.min_players, 0);
}
