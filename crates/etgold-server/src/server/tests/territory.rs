use super::*;

#[test]
fn egw_territory_map_initializes_engine_publishes_configstrings_and_ticks_capture() {
    use etgold_bsp::{EGW_FORMAT_VERSION, EgwTerritoryRegion};

    use crate::territory::{
        CS_TERRITORY_CAPPOINTS_BASE, CS_TERRITORY_LINKS_BASE, CS_TERRITORY_META,
        CS_TERRITORY_REGIONS_BASE, TERRITORY_WIRE_VERSION, parse_territory_meta_wire,
    };

    let root = std::env::temp_dir().join(format!(
        "etgold-server-territory-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let maps_dir = root.join("etmain/maps");
    fs::create_dir_all(&maps_dir).unwrap();

    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "valley_front".to_owned(),
        world_mins: [-4096.0, -4096.0, -256.0],
        world_maxs: [4096.0, 4096.0, 1024.0],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: concat!(
            "{\n\"classname\" \"worldspawn\"\n}\n",
            "{\n\"classname\" \"territory_capture_point\"\n\"region_id\" \"mid\"\n",
            "\"point_name\" \"A\"\n\"origin\" \"0 0 64\"\n\"radius\" \"256\"\n}\n",
        )
        .to_owned(),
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
                name: "Axis Base".to_owned(),
                mins: [-3000.0, -512.0, -64.0],
                maxs: [-1500.0, 512.0, 512.0],
                is_hq_team: Some("axis".to_owned()),
            },
            EgwTerritoryRegion {
                id: "mid".to_owned(),
                name: "Central Bridge".to_owned(),
                mins: [-512.0, -512.0, -64.0],
                maxs: [512.0, 512.0, 512.0],
                is_hq_team: None,
            },
            EgwTerritoryRegion {
                id: "allies_hq".to_owned(),
                name: "Allies Base".to_owned(),
                mins: [1500.0, -512.0, -64.0],
                maxs: [3000.0, 512.0, 512.0],
                is_hq_team: Some("allies".to_owned()),
            },
        ],
        materials: Vec::new(),
        grass_layers: Vec::new(),
    };
    let manifest_text = manifest.to_manifest_string().expect("serialize egw");
    fs::write(maps_dir.join("valley_front.egw"), manifest_text).unwrap();

    let mut obs_ps = PlayerState {
        origin: Vec3::new(0.0, 0.0, 64.0),
        pm_type: PmType::Normal as i32,
        ..Default::default()
    };
    obs_ps.stats[STAT_HEALTH] = 100;
    obs_ps.persistant[PERS_TEAM] = 1;

    let host = MockNativeInterestHost {
        tracked: Vec::new(),
        sounds: Vec::new(),
        combat: Vec::new(),
        observer_ps: obs_ps,
    };
    let mut cfg = test_server_config();
    cfg.fs_basepath = root.clone();
    cfg.fs_homepath = root.clone();
    cfg.gametype = GT_WOLF_TERRITORY;
    cfg.max_clients = 128;

    let mut server = DedicatedServer::bind_with_hosts(
        cfg,
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
        Box::new(host),
    )
    .expect("bind");
    assert!(server.territory_engine().is_none());

    let desc = server.map_descriptor("valley_front");
    assert!(desc.is_egw_world);
    assert_eq!(desc.gametype, GT_WOLF_TERRITORY);
    assert_eq!(desc.required_mode(), EtGoldServerMode::Native);

    server
        .load_map_from_vfs(&desc)
        .expect("load egw territory map");
    let engine = server
        .territory_engine()
        .expect("territory engine initialized");
    assert_eq!(engine.mode(), TerritoryMode::Territory);
    assert_eq!(engine.regions().len(), 3);
    assert_eq!(engine.links().len(), 2);

    let meta_raw = server.state.get_configstring(CS_TERRITORY_META);
    let meta = parse_territory_meta_wire(&meta_raw).expect("valid CS_TERRITORY_META");
    assert_eq!(meta.version, TERRITORY_WIRE_VERSION);
    assert_eq!(meta.mode, TerritoryMode::Territory);
    assert_eq!(meta.region_count, 3);
    assert_eq!(meta.link_count, 2);
    assert!(
        server
            .state
            .get_configstring(CS_TERRITORY_REGIONS_BASE)
            .contains("Central Bridge")
    );
    assert_eq!(
        server.state.get_configstring(CS_TERRITORY_LINKS_BASE),
        "0-1,1-2"
    );
    assert!(
        !server
            .state
            .get_configstring(CS_TERRITORY_CAPPOINTS_BASE)
            .is_empty()
    );

    // Place an active living Axis player inside the Mid capture point and tick to capture.
    server.state.cvars.force_set("gamestate", "0").unwrap();
    let now = Instant::now();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 46100);
    let mut uinfo = InfoString::new();
    uinfo.set("name", "AxisCapper").unwrap();
    uinfo
        .set(ETGOLD_USERINFO_KEY, &native_etgold_userinfo())
        .unwrap();
    let mut client = ServerClient::new_connected(0, addr, 6600, 999, uinfo, now);
    client.update_profile_for_mode(EtGoldServerMode::Native);
    client.state = ClientSlotState::Active;
    client.pure_verified = true;
    server.state.set_client_slot(0, client);

    for step in 0u64..12 {
        server
            .tick(1000, now + Duration::from_millis(step * 50))
            .expect("tick territory");
    }
    assert_eq!(
        server.territory_engine().unwrap().regions()[1].owner,
        EntityTeam::Axis
    );
    assert!(
        server
            .state
            .get_configstring(CS_TERRITORY_REGIONS_BASE)
            .contains("mid,Central Bridge,1,1,100,"),
        "updated region ownership must be published via configstring"
    );

    // Switching to a classic map clears the territory engine.
    let classic = MapDescriptor::classic("oasis");
    server
        .load_map_with_world(&classic, Box::new(IbspCollisionWorld::empty()))
        .expect("load classic");
    assert!(server.territory_engine().is_none());

    server.shutdown(now);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn territory_events_match_won_commands_fireteams_and_native_vehicle_spawn_supply() {
    use etgold_bsp::{EGW_FORMAT_VERSION, EgwTerritoryRegion};

    let root = std::env::temp_dir().join(format!(
        "etgold-server-territory-full-{}",
        std::process::id()
    ));
    let maps_dir = root.join("etmain").join("maps");
    fs::create_dir_all(&maps_dir).unwrap();

    let entity_lump = concat!(
        "{\n\"classname\" \"team_CTF_redspawn\"\n",
        "\"origin\" \"-2200 0 48\"\n\"angle\" \"0\"\n}\n",
        "{\n\"classname\" \"team_CTF_redspawn\"\n",
        "\"origin\" \"0 120 48\"\n\"angle\" \"90\"\n}\n",
        "{\n\"classname\" \"team_CTF_redspawn\"\n",
        "\"origin\" \"900 0 48\"\n\"angle\" \"0\"\n}\n",
        "{\n\"classname\" \"team_CTF_bluespawn\"\n",
        "\"origin\" \"2200 0 48\"\n\"angle\" \"180\"\n}\n",
        "{\n\"classname\" \"territory_capture_point\"\n\"region_id\" \"mid\"\n",
        "\"point_name\" \"Bridge\"\n\"origin\" \"0 0 48\"\n\"radius\" \"256\"\n}\n",
        "{\n\"classname\" \"territory_capture_point\"\n\"region_id\" \"allies_hq\"\n",
        "\"point_name\" \"AlliesHQ\"\n\"origin\" \"2200 0 48\"\n\"radius\" \"256\"\n}\n",
    );
    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "frontline_bridge".to_owned(),
        world_mins: [-4096.0, -4096.0, -512.0],
        world_maxs: [4096.0, 4096.0, 2048.0],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: entity_lump.to_owned(),
        territory_links: vec![
            ("axis_hq".to_owned(), "mid".to_owned()),
            ("mid".to_owned(), "east".to_owned()),
            ("east".to_owned(), "allies_hq".to_owned()),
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
                name: "Axis Base".to_owned(),
                mins: [-2600.0, -512.0, -64.0],
                maxs: [-1800.0, 512.0, 512.0],
                is_hq_team: Some("axis".to_owned()),
            },
            EgwTerritoryRegion {
                id: "mid".to_owned(),
                name: "Central Bridge".to_owned(),
                mins: [-512.0, -512.0, -64.0],
                maxs: [512.0, 512.0, 512.0],
                is_hq_team: None,
            },
            EgwTerritoryRegion {
                id: "east".to_owned(),
                name: "East Ridge".to_owned(),
                mins: [700.0, -512.0, -64.0],
                maxs: [1400.0, 512.0, 512.0],
                is_hq_team: None,
            },
            EgwTerritoryRegion {
                id: "allies_hq".to_owned(),
                name: "Allies Base".to_owned(),
                mins: [1800.0, -512.0, -64.0],
                maxs: [2600.0, 512.0, 512.0],
                is_hq_team: Some("allies".to_owned()),
            },
        ],
        materials: Vec::new(),
        grass_layers: Vec::new(),
    };
    fs::write(
        maps_dir.join("frontline_bridge.egw"),
        manifest.to_manifest_string().unwrap(),
    )
    .unwrap();

    let mut cfg = test_server_config();
    cfg.fs_basepath = root.clone();
    cfg.fs_homepath = root.clone();
    cfg.gametype = GT_WOLF_TERRITORY;
    cfg.max_clients = 128;

    let mut server = DedicatedServer::bind_with_hosts(
        cfg,
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
        Box::new(NativeVehicleGameHost::new()),
    )
    .expect("bind");
    let desc = server.map_descriptor("frontline_bridge");
    server
        .load_map_from_vfs(&desc)
        .expect("load egw territory map");

    let now = Instant::now();
    // Connect Axis slots 0, 2, and Native extended slot 70 (even -> Axis).
    for (slot, name, port) in [
        (0usize, "AxisLead", 46300u16),
        (2usize, "AxisEngi", 46302u16),
        (70usize, "AxisNative70", 46370u16),
    ] {
        let client = make_active_native_client(slot, name, port, now);
        server.state.set_client_slot(slot, client);
        server.seed_initial_territory_sync_for_client(slot);
        server
            .hosts
            .active_mut()
            .client_begin(slot as i32, &mut server.state)
            .expect("client_begin");
    }
    // Connect Allies slot 1 (odd -> Allies).
    let allies_c = make_active_native_client(1, "AlliesSaboteur", 46301, now);
    server.state.set_client_slot(1, allies_c);
    server.seed_initial_territory_sync_for_client(1);
    server
        .hosts
        .active_mut()
        .client_begin(1, &mut server.state)
        .expect("allies begin");

    // Expanded Native Fireteam commands: create, invite, apply, kick, promote, leave, disband.
    server.execute_client_command(0, "fireteam create", false, now);
    server.execute_client_command(0, "fireteam invite 2", false, now);
    server.execute_client_command(70, "fireteam apply Anton", false, now);
    {
        let ft = server
            .territory_engine()
            .unwrap()
            .fireteams
            .fireteam_of(0)
            .expect("axis fireteam");
        assert_eq!(ft.name, NATIVE_FIRETEAM_NAMES_AXIS[0]);
        assert_eq!(ft.leader_client_num, 0);
        assert_eq!(ft.members, vec![0, 2, 70]);
    }
    let ft_cs = server.state.get_configstring(CS_FIRETEAMS);
    assert!(ft_cs.contains(r"\n\Anton\"));
    // 32-hex-digit 128-bit mask with bits 0, 2, and 70 set:
    // bit 70 = 1 << 6 in word 2 (`00000040`), bits 0|2 = `00000005` in word 0.
    assert!(
        ft_cs.contains(r"\c\00000000000000400000000000000005"),
        "unexpected 128-bit fireteam mask in {ft_cs}"
    );

    server.execute_client_command(0, "fireteam promote 2", false, now);
    assert_eq!(
        server
            .territory_engine()
            .unwrap()
            .fireteams
            .fireteam_of(0)
            .unwrap()
            .leader_client_num,
        2
    );
    server.execute_client_command(2, "fireteam kick 70", false, now);
    assert!(
        server
            .territory_engine()
            .unwrap()
            .fireteams
            .fireteam_of(70)
            .is_none()
    );
    server.execute_client_command(0, "fireteam leave", false, now);
    assert!(
        server
            .territory_engine()
            .unwrap()
            .fireteams
            .fireteam_of(0)
            .is_none()
    );
    server.execute_client_command(2, "fireteam disband", false, now);
    assert!(server.territory_engine().unwrap().fireteams.is_empty());

    // Recreate fireteam with slot 0 as leader and slot 2 as Engineer.
    server.execute_client_command(0, "fireteam create", false, now);
    server.execute_client_command(0, "fireteam invite 2", false, now);
    server.execute_client_command(2, "class engineer", false, now);

    // Capture Central Bridge (region 1) by Axis -> check RegionOwnerChanged broadcast.
    server
        .territory_engine_mut()
        .unwrap()
        .set_region_owner(2, EntityTeam::Allies)
        .unwrap();
    // Move slot 0 inside Mid capture point and tick to capture.
    server.execute_client_command(0, "setspawnpt axis_hq", false, now);
    // Directly position Axis Lead at Mid via territory_engine test setup + tick:
    server
        .territory_engine_mut()
        .unwrap()
        .set_region_owner(1, EntityTeam::Axis)
        .unwrap();
    // Force an event via capture tick by resetting mid to Neutral and ticking with a player,
    // or test cut-off + reconnect events via set_region_owner transitions.
    // Set `mid` to Neutral, then set `east` to Axis (cut off because `mid` is Neutral!)
    server
        .territory_engine_mut()
        .unwrap()
        .set_region_owner(1, EntityTeam::Neutral)
        .unwrap();
    server
        .territory_engine_mut()
        .unwrap()
        .set_region_owner(2, EntityTeam::Axis)
        .unwrap();
    server.flush_territory_events_and_configstrings();
    assert!(!server.territory_engine().unwrap().regions()[2].supplied);

    // Selecting a cut-off region spawn via `setspawnpt east` is rejected with a `cpm` notice.
    server.execute_client_command(0, "setspawnpt east", false, now);
    let c0_cmds = client_queued_commands(server.state.clients[0].as_ref().unwrap());
    assert!(
        c0_cmds.iter().any(|c| c.contains("cut off from HQ")),
        "cut-off spawnpt must send cpm rejection, got {c0_cmds:?}"
    );

    // Reconnect `east` by giving Axis ownership of `mid`: emits RegionReconnected broadcast!
    server
        .territory_engine_mut()
        .unwrap()
        .set_region_owner(1, EntityTeam::Axis)
        .unwrap();
    server
        .tick(50, now + Duration::from_millis(50))
        .expect("tick");
    let c0_cmds = client_queued_commands(server.state.clients[0].as_ref().unwrap());
    assert!(
        c0_cmds
            .iter()
            .any(|c| c.contains("East Ridge reconnected to HQ")),
        "expected RegionReconnected broadcast for East Ridge, got {c0_cmds:?}"
    );
    assert!(
        !c0_cmds
            .iter()
            .any(|c| c.contains("Central Bridge reconnected to HQ")),
        "newly captured Central Bridge must not broadcast RegionReconnected, got {c0_cmds:?}"
    );

    // `rally` in cut-off vs supplied region + `setspawnpt rally`.
    // Disconnect `mid` -> `east` becomes cut off again; check RegionCutOff broadcast.
    server
        .territory_engine_mut()
        .unwrap()
        .set_region_owner(1, EntityTeam::Neutral)
        .unwrap();
    server
        .tick(50, now + Duration::from_millis(100))
        .expect("tick");
    assert!(
        client_queued_commands(server.state.clients[0].as_ref().unwrap())
            .iter()
            .any(|c| c.contains("is cut off from HQ"))
    );

    // Reconnect `mid` to Axis so Axis HQ (`axis_hq`) and `mid` are supplied.
    server
        .territory_engine_mut()
        .unwrap()
        .set_region_owner(1, EntityTeam::Axis)
        .unwrap();
    server.flush_territory_events_and_configstrings();

    // Slot 0 is currently at Axis HQ (`(-2200, 0, 48)`), which is friendly & supplied!
    // Ensure enemy slot 1 is far away (`(2200, 0, 48)`).
    server.execute_client_command(0, "rally", false, now);
    assert_eq!(server.territory_engine().unwrap().rally_points().len(), 1);
    assert!(
        client_queued_commands(server.state.clients[0].as_ref().unwrap())
            .iter()
            .any(|c| c.contains("deployed a rally point"))
    );

    // Select rally spawn for slot 0 and verify `territory_client_sync` carries `is_rally = true`.
    server.execute_client_command(0, "setspawnpt rally", false, now);
    let sync = server
        .state
        .territory_client_sync(0)
        .expect("territory client sync");
    assert!(sync.supplied, "expected supplied=true, got {sync:?}");
    assert!(
        matches!(sync.preferred_spawn, Some((_, _, true))),
        "expected rally spawn, got {sync:?}"
    );

    // Verify rally consumption before step 4's explosion at Axis HQ destroys colocated spawns.
    let initial_rally_spawns =
        server.territory_engine().unwrap().rally_points()[&0].remaining_spawns;
    server
        .state
        .push_territory_host_event(TerritoryHostEvent::RallyConsumed { client_num: 0 });
    server
        .tick(50, now + Duration::from_millis(125))
        .expect("tick rally consume");
    assert_eq!(
        server.territory_engine().unwrap().rally_points()[&0].remaining_spawns,
        initial_rally_spawns - 1
    );

    // `construct_spawn` + `WP_PLIERS` proximity build + enemy sabotage destruction.
    // Start forward spawn in supplied region (slot 2 is Engineer at Axis HQ).
    server.execute_client_command(2, "construct_spawn", false, now);
    assert_eq!(server.territory_engine().unwrap().forward_spawns().len(), 1);
    let fs_id = *server
        .territory_engine()
        .unwrap()
        .forward_spawns()
        .keys()
        .next()
        .unwrap();
    assert!(!server.territory_engine().unwrap().forward_spawns()[&fs_id].constructed);
    // Simulate engineer `WP_PLIERS` proximity progress via host event channel
    // (3.0s * 25%/sec = 75%).
    server
        .state
        .push_territory_host_event(TerritoryHostEvent::PliersProgress {
            client_num: 2,
            dt_secs: 3.0,
        });
    server
        .tick(50, now + Duration::from_millis(150))
        .expect("tick pliers");
    assert!(
        server.territory_engine().unwrap().forward_spawns()[&fs_id].constructed,
        "WP_PLIERS proximity progress must finish forward spawn"
    );
    assert!(
        client_queued_commands(server.state.clients[0].as_ref().unwrap())
            .iter()
            .any(|c| c.contains("constructed a forward spawn"))
    );

    // Enemy explosion at forward spawn origin destroys it and broadcasts ForwardSpawnDestroyed.
    let fs_origin = server.territory_engine().unwrap().forward_spawns()[&fs_id].origin;
    server
        .state
        .push_territory_host_event(TerritoryHostEvent::Explosion {
            attacker_client_num: 1,
            origin: fs_origin,
            radius: 256.0,
            damage: 300,
        });
    server
        .tick(50, now + Duration::from_millis(200))
        .expect("tick explosion");
    assert!(
        server
            .territory_engine()
            .unwrap()
            .forward_spawns()
            .is_empty()
    );
    assert!(
        client_queued_commands(server.state.clients[0].as_ref().unwrap())
            .iter()
            .any(|c| c.contains("forward spawn in Axis Base was destroyed"))
    );

    // `setspawnpt east` spawn + cut-off resupply blocking & restore.

    // Select supplied `east` spawn (`900 0 48`), reconnect slot 0 via `client_begin` at `east`,
    // then cut off `east` by neutralizing `mid` and verify `resupply` is blocked!
    server.execute_client_command(0, "setspawnpt east", false, now);
    server
        .hosts
        .active_mut()
        .client_begin(0, &mut server.state)
        .expect("respawn slot 0 at east");
    assert_eq!(
        server.hosts.active().client_player_state(0).origin,
        Vec3::new(900.0, 0.0, 48.0)
    );
    server
        .territory_engine_mut()
        .unwrap()
        .set_region_owner(1, EntityTeam::Neutral)
        .unwrap();
    server.flush_territory_events_and_configstrings();
    server.execute_client_command(0, "resupply", false, now);
    assert!(
        client_queued_commands(server.state.clients[0].as_ref().unwrap())
            .iter()
            .any(|c| c.contains("Resupply disabled: region is cut off from HQ!")),
        "cut-off player in east must have resupply rejected"
    );
    // Reconnect `mid` to Axis -> `east` regains supply and `resupply` succeeds.
    server
        .territory_engine_mut()
        .unwrap()
        .set_region_owner(1, EntityTeam::Axis)
        .unwrap();
    server.flush_territory_events_and_configstrings();
    server.execute_client_command(0, "resupply", false, now);
    assert!(
        client_queued_commands(server.state.clients[0].as_ref().unwrap())
            .iter()
            .any(|c| c.contains("Resupplied health and ammo.")),
        "reconnected player in east must be able to resupply"
    );

    // MatchEnded sets CS_MULTI_MAPWINNER, CS_INTERMISSION, CS_INTERMISSION_START_TIME.
    server.apply_territory_match_ended(MatchOutcome {
        winner: Some(EntityTeam::Axis),
        reason: WinReason::EnemyHqCaptured,
    });
    assert_eq!(server.state.get_configstring(CS_MULTI_MAPWINNER), r"\w\0");
    assert_eq!(server.state.get_configstring(CS_INTERMISSION), "1");
    assert_ne!(
        server.state.get_configstring(CS_INTERMISSION_START_TIME),
        "0"
    );
    assert!(
        client_queued_commands(server.state.clients[0].as_ref().unwrap())
            .iter()
            .any(|c| c.contains("Axis win!"))
    );

    server.shutdown(now);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn territory_typed_bridge_sync_drains_dirty_only_and_gates_idle_configstrings() {
    use etgold_bsp::{EGW_FORMAT_VERSION, EgwTerritoryRegion};

    let root = std::env::temp_dir().join(format!(
        "etgold-server-territory-perf-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let maps_dir = root.join("etmain/maps");
    fs::create_dir_all(&maps_dir).unwrap();

    let entity_lump = concat!(
        "{\n\"classname\" \"worldspawn\"\n}\n",
        "{\n\"classname\" \"team_CTF_redspawn\"\n\"origin\" \"-1000 0 48\"\n}\n",
        "{\n\"classname\" \"team_CTF_bluespawn\"\n\"origin\" \"1000 0 48\"\n}\n",
    );
    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "rev_gate_valley".to_owned(),
        world_mins: [-2048.0, -2048.0, -64.0],
        world_maxs: [2048.0, 2048.0, 512.0],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: entity_lump.to_owned(),
        territory_links: vec![("axis_hq".to_owned(), "allies_hq".to_owned())],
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
                mins: [-1500.0, -512.0, -64.0],
                maxs: [-500.0, 512.0, 512.0],
                is_hq_team: Some("axis".to_owned()),
            },
            EgwTerritoryRegion {
                id: "allies_hq".to_owned(),
                name: "Allies HQ".to_owned(),
                mins: [500.0, -512.0, -64.0],
                maxs: [1500.0, 512.0, 512.0],
                is_hq_team: Some("allies".to_owned()),
            },
        ],
        materials: Vec::new(),
        grass_layers: Vec::new(),
    };
    fs::write(
        maps_dir.join("rev_gate_valley.egw"),
        manifest.to_manifest_string().unwrap(),
    )
    .unwrap();

    let mut cfg = test_server_config();
    cfg.fs_basepath = root.clone();
    cfg.fs_homepath = root.clone();
    cfg.gametype = GT_WOLF_TERRITORY;
    let mut server = DedicatedServer::bind_with_hosts(
        cfg,
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
        Box::new(NativeVehicleGameHost::new()),
    )
    .expect("bind");
    server
        .load_map_by_name("rev_gate_valley")
        .expect("load territory map");

    let now = Instant::now();
    let c0 = make_active_native_client(0, "AxisScout", 47100, now);
    server.state.set_client_slot(0, c0);
    server.seed_initial_territory_sync_for_client(0);
    server
        .hosts
        .active_mut()
        .client_begin(0, &mut server.state)
        .expect("client_begin");

    // Typed direct lookup works without string encoding.
    let sync0 = server.state.territory_client_sync(0).expect("typed sync");
    assert!(sync0.supplied);
    assert!(sync0.preferred_spawn.is_some());

    // First dirty drain delivers slot 0; unchanged ticks yield an empty dirty list.
    let mut dirty = Vec::new();
    assert!(server.state.take_dirty_territory_client_syncs(&mut dirty));
    assert_eq!(dirty, vec![(0, sync0)]);

    let rev_before = server.territory_engine().unwrap().revision();
    server.tick_territory(50);
    assert_eq!(server.territory_engine().unwrap().revision(), rev_before);
    assert!(server.state.take_dirty_territory_client_syncs(&mut dirty));
    assert!(dirty.is_empty());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn world_bounds_tracker_warns_and_kills_oob_player_in_dedicated_server() {
    use etgold_bsp::EGW_FORMAT_VERSION;

    let root =
        std::env::temp_dir().join(format!("etgold-server-world-bounds-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let maps_dir = root.join("etmain/maps");
    fs::create_dir_all(&maps_dir).unwrap();

    // Spawn point intentionally outside `[-512, 512]` playable XY bounds to trigger OOB timer.
    let entity_lump = concat!(
        "{\n\"classname\" \"worldspawn\"\n",
        "\"egw_bounds_mode\" \"out_of_bounds\"\n",
        "\"egw_bounds_mins\" \"-512 -512\"\n",
        "\"egw_bounds_maxs\" \"512 512\"\n",
        "\"egw_bounds_return_secs\" \"2\"\n}\n",
        "{\n\"classname\" \"team_CTF_redspawn\"\n\"origin\" \"900 0 64\"\n}\n",
    );
    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "bounded_valley".to_owned(),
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
    fs::write(
        maps_dir.join("bounded_valley.egw"),
        manifest.to_manifest_string().unwrap(),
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
    .expect("bind");
    server
        .load_map_by_name("bounded_valley")
        .expect("load bounded map");

    let policy = server
        .world_bounds()
        .policy()
        .expect("parsed bounds policy");
    assert_eq!(policy.return_timeout_ms, 2_000);

    let now = Instant::now();
    let c0 = make_active_native_client(0, "BoundaryRunner", 47200, now);
    server.state.set_client_slot(0, c0);
    server
        .hosts
        .active_mut()
        .client_begin(0, &mut server.state)
        .expect("client_begin");
    assert!(server.hosts.active().client_player_state(0).stats[STAT_HEALTH] > 0);

    // First OOB tick emits a countdown warning.
    server.tick_world_bounds(500);
    assert!(
        client_queued_commands(server.state.clients[0].as_ref().unwrap())
            .iter()
            .any(|c| c.contains("Leaving playable area!"))
    );

    // Exceeding the 2s grace period kills the out-of-bounds player.
    server.tick_world_bounds(1_600);
    assert_eq!(
        server.hosts.active().client_player_state(0).stats[STAT_HEALTH],
        0
    );
    assert!(
        client_queued_commands(server.state.clients[0].as_ref().unwrap())
            .iter()
            .any(|c| c.contains("Killed: out of playable area"))
    );

    let _ = fs::remove_dir_all(&root);
}
