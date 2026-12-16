use super::*;

#[test]
fn arena_timer_uses_only_a_valid_matching_map_block() {
    use crate::server::io_helpers::arena_timelimit_minutes;

    let script = br#"
        { map other timelimit 10 }
        // timelimit 5
        { briefing "timelimit 2" timeLimit "35" map "DublonIsland" }
    "#;
    assert_eq!(arena_timelimit_minutes(script, "dublonisland"), Some(35));
    assert_eq!(arena_timelimit_minutes(script, "absent"), None);
    for invalid in ["-1", "0", "NaN", "35792", "35;quit"] {
        let script = format!("{{ map test timelimit {invalid} }}");
        assert_eq!(arena_timelimit_minutes(script.as_bytes(), "test"), None);
    }
    assert_eq!(
        arena_timelimit_minutes(b"{ map test timelimit 35", "test"),
        None
    );
}

#[test]
fn native_objective_round_expires_and_rotates_with_per_map_arena_limits() {
    let root = std::env::temp_dir().join(format!("etgold-arena-clock-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let etmain = root.join("etmain");
    fs::create_dir_all(etmain.join("maps")).unwrap();
    fs::create_dir_all(etmain.join("scripts")).unwrap();
    for (name, minutes) in [("island", 35), ("railway", 25)] {
        fs::write(
            etmain.join(format!("maps/{name}.egw")),
            format!(
                r#"version = 1
name = "{name}"
world_mins = [-512.0, -512.0, -128.0]
world_maxs = [512.0, 512.0, 256.0]
entity_string = '{{ "classname" "worldspawn" "egw_defending_team" "axis" }}'
"#
            ),
        )
        .unwrap();
        fs::write(
            etmain.join(format!("scripts/{name}.arena")),
            format!("{{\n\tmap\t\"{name}\"\n\ttimelimit\t{minutes}\n}}\n"),
        )
        .unwrap();
    }

    let mut cfg = test_server_config();
    cfg.fs_basepath = root.clone();
    cfg.fs_homepath = root.clone();
    let mut server = DedicatedServer::bind_with_hosts(
        cfg,
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
        Box::new(NativeVehicleGameHost::new()),
    )
    .unwrap();
    let now = Instant::now();
    server.load_map_by_name("island").unwrap();
    server.execute_console_command("set nextmap map railway", now);
    server.execute_console_command("map_restart 0", now);
    assert_eq!(server.state.build_serverinfo().get("timelimit"), Some("35"));
    let start: i32 = server
        .state
        .get_configstring(CS_LEVEL_START_TIME)
        .parse()
        .unwrap();
    server.state.level_time_ms = start + 35 * 60_000 - 2;
    server.tick(1, now).unwrap();
    assert_eq!(server.state.get_configstring(CS_INTERMISSION), "0");
    server.tick(1, now).unwrap();
    assert_eq!(server.state.get_configstring(CS_INTERMISSION), "1");
    assert_eq!(server.state.get_configstring(CS_MULTI_MAPWINNER), r"\w\0");
    // With no players, intermission queues nextmap immediately.
    server.tick(50, now).unwrap();
    server.tick(50, now).unwrap();
    assert_eq!(server.state.world.map_name, "railway");
    assert_eq!(server.state.build_serverinfo().get("timelimit"), Some("25"));

    // An operator can still disable or override the map clock.
    server.execute_console_command("set timelimit 0", now);
    server.load_map_by_name("island").unwrap();
    assert_eq!(server.cvars().get_str("timelimit"), Some("0"));
    drop(server);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn classic_to_native_map_change_disconnects_legacy_clients_only() {
    let mut server = DedicatedServer::bind(test_server_config()).expect("bind");
    let classic = MapDescriptor::classic("oasis");
    server
        .load_map_with_world(&classic, Box::new(IbspCollisionWorld::empty()))
        .unwrap();

    // Connect a legacy client (no `etgold` key) and a Native-capable ETGold client.
    let mut legacy_cfg = NetClientConfig::default();
    legacy_cfg.userinfo.remove(ETGOLD_USERINFO_KEY);
    legacy_cfg.userinfo.set("name", "LegacyUser").unwrap();
    let mut legacy = NetClient::bind_ephemeral(legacy_cfg).unwrap();
    legacy.connect(server.local_addr()).unwrap();

    let mut etgold_cfg = NetClientConfig::default();
    etgold_cfg
        .userinfo
        .set(ETGOLD_USERINFO_KEY, &native_etgold_userinfo())
        .unwrap();
    etgold_cfg.userinfo.set("name", "EtGoldUser").unwrap();
    let mut etgold = NetClient::bind_ephemeral(etgold_cfg).unwrap();
    etgold.connect(server.local_addr()).unwrap();

    let mut now = Instant::now();
    for _ in 0..25 {
        now += Duration::from_millis(50);
        server.tick(50, now).unwrap();
        let _ = legacy.poll();
        let _ = etgold.poll();
        if legacy.state() >= ConnectionState::Primed && etgold.state() >= ConnectionState::Primed {
            break;
        }
    }
    assert_eq!(server.active_client_count(), 2);

    // Transition to a Native map: legacy client must receive `disconnect "<message>"`.
    let native = MapDescriptor::native_world("ironvalley");
    server
        .load_map_with_world(&native, Box::new(IbspCollisionWorld::empty()))
        .unwrap();
    assert_eq!(server.mode(), EtGoldServerMode::Native);
    assert_eq!(server.active_client_count(), 1);
    assert_eq!(
        server.state.build_systeminfo().get(ETGOLD_PROFILE_KEY),
        Some("native")
    );
    let surviving = server
        .state
        .clients
        .iter()
        .flatten()
        .find(|c| ServerState::is_live_client_state(c.state))
        .expect("surviving ETGold client");
    assert_eq!(surviving.profile, ProtocolProfile::EtGoldNative);

    let mut legacy_disconnect_reason = None;
    for _ in 0..10 {
        for ev in legacy.poll().unwrap() {
            if let ClientEvent::Disconnected(reason) = ev {
                legacy_disconnect_reason = reason;
            }
        }
        if legacy_disconnect_reason.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
        legacy_disconnect_reason.as_deref(),
        Some(DEFAULT_ETGOLD_REQUIRED_MESSAGE)
    );
    assert_ne!(etgold.state(), ConnectionState::Disconnected);
}

#[test]
fn egw_maps_appear_in_qagame_file_list_and_arena_probes_for_map_vote() {
    let root =
        std::env::temp_dir().join(format!("etgold-server-egw-mapvote-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let etmain = root.join("etmain");
    let maps_dir = etmain.join("maps");
    fs::create_dir_all(&maps_dir).unwrap();
    fs::write(maps_dir.join("oasis.bsp"), b"IBSP").unwrap();
    let egw_manifest = "version = 1\nname = \"ironvalley\"\nworld_mins = [-1024.0, -1024.0, -256.0]\nworld_maxs = [1024.0, 1024.0, 1024.0]\nentity_string = \"{\\n\\\"classname\\\" \\\"worldspawn\\\"\\n\\\"message\\\" \\\"Iron Valley\\\"\\n}\"\n";
    fs::write(maps_dir.join("ironvalley.egw"), egw_manifest).unwrap();

    let mut cfg = test_server_config();
    cfg.fs_basepath = root.clone();
    cfg.fs_homepath = root.clone();
    let mut server = DedicatedServer::bind(cfg).expect("bind");

    // `G_FS_GETFILELIST("maps", ".bsp")` returns relative filenames including virtual `.bsp`
    // alias for `.egw` maps so stock `qagame` map vote sees `ironvalley`.
    let bsp_list = server.state.fs_get_file_list("maps", ".bsp");
    assert!(bsp_list.contains(&"oasis.bsp".to_owned()));
    assert!(bsp_list.contains(&"ironvalley.bsp".to_owned()));
    assert!(!bsp_list.iter().any(|p| p.contains('/')));

    // `G_FS_GETFILELIST("scripts", ".arena")` returns relative filenames including
    // `ironvalley.arena`, and `G_FS_FOPEN_FILE` yields a valid `.arena` definition.
    let arena_list = server.state.fs_get_file_list("scripts", ".arena");
    assert!(arena_list.contains(&"ironvalley.arena".to_owned()));
    assert!(!arena_list.iter().any(|p| p.contains('/')));

    let (arena_handle, arena_len) = server
        .state
        .fs_open_read("scripts/ironvalley.arena")
        .expect("ironvalley.arena should open");
    assert!(arena_len > 0);
    let arena_bytes = server.state.fs_read(arena_handle, arena_len as usize);
    server.state.fs_close(arena_handle);
    let arena_text = String::from_utf8(arena_bytes).unwrap();
    assert!(arena_text.contains("\"ironvalley\""));
    assert!(arena_text.contains("\"Iron Valley\""));
    assert!(arena_text.contains("wolfmp"));

    // `G_FS_FOPEN_FILE("maps/ironvalley.bsp", FS_READ)` resolves to `maps/ironvalley.egw` so
    // `qagame` accepts `callvote map ironvalley` and `GT_WOLF_MAPVOTE` entries.
    let (bsp_handle, bsp_len) = server
        .state
        .fs_open_read("maps/ironvalley.bsp")
        .expect("maps/ironvalley.bsp probe should succeed");
    assert!(bsp_len > 0);
    server.state.fs_close(bsp_handle);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn map_descriptor_autodetects_bsp_vehicle_spawn_into_native_mode() {
    let root =
        std::env::temp_dir().join(format!("etgold-server-bsp-veh-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let maps_dir = root.join("etmain/maps");
    fs::create_dir_all(&maps_dir).unwrap();

    // Build a minimal IBSP header with lump 0 pointing to an entity string containing
    // `vehicle_spawn`.
    let entity_text = concat!(
        "{\n\"classname\" \"worldspawn\"\n}\n",
        "{\n\"classname\" \"vehicle_spawn\"\n\"vehicle_type\" \"panzer\"\n",
        "\"origin\" \"0 0 64\"\n}\n\0",
    )
    .as_bytes();
    let mut bsp = vec![0u8; 144];
    bsp[0..4].copy_from_slice(b"IBSP");
    bsp[4..8].copy_from_slice(&47i32.to_le_bytes());
    bsp[8..12].copy_from_slice(&(144i32).to_le_bytes());
    bsp[12..16].copy_from_slice(&(entity_text.len() as i32).to_le_bytes());
    bsp.extend_from_slice(entity_text);
    fs::write(maps_dir.join("panzer_bsp.bsp"), &bsp).unwrap();

    let mut cfg = test_server_config();
    cfg.fs_basepath = root.clone();
    cfg.fs_homepath = root.clone();
    let mut server = DedicatedServer::bind(cfg).expect("bind");

    let desc = server.map_descriptor("panzer_bsp");
    assert!(desc.uses_vehicles);
    assert_eq!(desc.required_mode(), EtGoldServerMode::Native);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn load_map_by_name_loads_bsp_with_vehicles_in_single_pass() {
    let root = std::env::temp_dir().join(format!(
        "etgold-server-single-pass-map-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let maps_dir = root.join("etmain/maps");
    fs::create_dir_all(&maps_dir).unwrap();

    let entity_text = concat!(
        "{\n\"classname\" \"worldspawn\"\n}\n",
        "{\n\"classname\" \"vehicle_spawn\"\n\"vehicle_type\" \"panzer\"\n",
        "\"origin\" \"0 0 64\"\n}\n\0",
    )
    .as_bytes();
    let mut bsp = vec![0u8; 144];
    bsp[0..4].copy_from_slice(b"IBSP");
    bsp[4..8].copy_from_slice(&47i32.to_le_bytes());
    bsp[8..12].copy_from_slice(&(144i32).to_le_bytes());
    bsp[12..16].copy_from_slice(&(entity_text.len() as i32).to_le_bytes());
    bsp.extend_from_slice(entity_text);
    fs::write(maps_dir.join("motor_pool.bsp"), &bsp).unwrap();

    let mut cfg = test_server_config();
    cfg.fs_basepath = root.clone();
    cfg.fs_homepath = root.clone();
    let mut server = DedicatedServer::bind(cfg).expect("bind");

    server
        .load_map_by_name("motor_pool")
        .expect("load_map_by_name");
    assert_eq!(server.state.mode, EtGoldServerMode::Native);
    assert_eq!(server.state.world.map_name, "motor_pool");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn server_loads_custom_vehicle_toml_from_pk3_and_publishes_configstrings() {
    use etgold_net::{
        CS_VEHICLE_DEFS_BASE, CS_VEHICLE_DEFS_END, ET_VEHICLE, decode_entity_vehicle_def_id,
        decode_vehicle_def_configstrings,
    };
    use etgold_physics::{BUILTIN_TANK_VEHICLE_TOML, VehicleDefId, format_vehicle_def_hash};

    let jeep_toml = r#"
schema_version = 1
name = "jeep"
display_name = "Recon Jeep"
class = "wheeled"

[hull]
mins = [-76.0, -38.0, 0.0]
maxs = [76.0, 38.0, 68.0]
mass_kg = 1100.0
ground_clearance = 14.0
deck_height = 56.0
superstructure_half_length = 0.0

[handling]
max_forward_speed = 520.0
max_reverse_speed = 160.0
acceleration = 360.0
brake_decel = 480.0
rolling_drag = 1.2
lateral_grip = 8.5
turn_rate_deg_per_sec = 82.0
max_steer_angle_deg = 36.0
wheel_radius = 16.0
step_height = 20.0
max_climb_deg = 32.0

[suspension]
probes = [
    [52.0, 30.0],
    [52.0, -30.0],
    [-52.0, 30.0],
    [-52.0, -30.0],
]
sag = 6.0
travel = 12.0
droop = 10.0
damping = 0.4
tilt_rate = 11.0
body_pitch_per_g = 5.0
body_roll_per_g = 6.0

[health]
max_health = 180
default_respawn_ms = 20000

[health.damage_multipliers]
bullet = 0.4
explosive = 1.0
anti_tank = 1.5
satchel = 1.5
landmine = 1.5
airstrike = 1.0
artillery = 1.0
flamethrower = 0.8

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [10.0, 14.0, 28.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = false
pitch_min_deg = -35.0
pitch_max_deg = 35.0
exit_local_offset = [10.0, 68.0, 0.0]

[[seats]]
label = "Rear MG"
role = "gunner"
attach_tag = "tag_seat_mg"
local_offset = [-36.0, 0.0, 36.0]
eye_offset = [0.0, 0.0, 28.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = false
weapon_slot = "top_mg"
pitch_min_deg = -45.0
pitch_max_deg = 15.0
exit_local_offset = [-104.0, 0.0, 0.0]

[weapons.top_mg]
weapon_ref = "mg42"
pivot_offset = [-36.0, 0.0, 56.0]
muzzle_tag = "tag_muzzle_top_mg"
fire_interval_ms = 90
damage = 18
heat_per_shot = 10
cool_per_sec = 70.0
slew_deg_per_sec = 210.0

[render]
model_lod0 = "models/vehicles/jeep_lod0.glb"
model_lod1 = "models/vehicles/jeep_lod1.glb"
hull_node = "hull"
top_mg_node = "top_mg_mount"
wheel_nodes = ["wheel_fl", "wheel_fr", "wheel_rl", "wheel_rr"]
steerable_wheel_nodes = ["wheel_fl", "wheel_fr"]
"#;

    let root = std::env::temp_dir().join(format!(
        "etgold-server-custom-veh-def-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let etmain = root.join("etmain");
    fs::create_dir_all(etmain.join("maps")).unwrap();
    fs::create_dir_all(etmain.join("vehicles")).unwrap();

    // Package `vehicles/jeep.vehicle.toml` in a `.pk3` and drop a malformed loose file to
    // verify graceful skipping and `sv_pure` referenced-pak tracking.
    write_stored_pk3_file(
        &etmain.join("custom_vehicles.pk3"),
        "vehicles/jeep.vehicle.toml",
        jeep_toml.as_bytes(),
    );
    fs::write(
        etmain.join("vehicles/broken.vehicle.toml"),
        b"schema_version = 999\nname = \"INVALID!\"\n",
    )
    .unwrap();

    let entity_string = concat!(
        "{\n\"classname\" \"worldspawn\"\n}\n",
        "{\n\"classname\" \"team_CTF_redspawn\"\n\"origin\" \"-200 0 32\"\n}\n",
        "{\n\"classname\" \"vehicle_spawn\"\n\"vehicle_type\" \"tank\"\n",
        "\"team\" \"axis\"\n\"origin\" \"0 0 16\"\n}\n",
        "{\n\"classname\" \"vehicle_spawn\"\n\"vehicle_type\" \"jeep\"\n",
        "\"team\" \"allies\"\n\"origin\" \"320 0 16\"\n}\n",
        "{\n\"classname\" \"vehicle_spawn\"\n\"vehicle_type\" \"ufo\"\n",
        "\"team\" \"axis\"\n\"origin\" \"600 0 16\"\n}\n",
    );
    let egw = EgwManifest {
        version: etgold_bsp::EGW_FORMAT_VERSION,
        scenario: None,
        name: "jeep_proving_ground".to_owned(),
        world_mins: [-1024.0, -1024.0, -64.0],
        world_maxs: [1024.0, 1024.0, 512.0],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: entity_string.to_owned(),
        territory_links: Vec::new(),
        interior_lightmaps: Vec::new(),
        sun: etgold_bsp::EgwSunLight::default(),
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
        etmain.join("maps/jeep_proving_ground.egw"),
        egw.to_manifest_string().unwrap(),
    )
    .unwrap();

    let mut cfg = test_server_config();
    cfg.sv_pure = true;
    cfg.fs_basepath = root.clone();
    cfg.fs_homepath = root.clone();
    let mut server = DedicatedServer::bind_with_hosts(
        cfg,
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
        Box::new(NativeVehicleGameHost::new()),
    )
    .expect("bind server");
    server
        .load_map_by_name("jeep_proving_ground")
        .expect("load map");

    assert_eq!(server.mode(), EtGoldServerMode::Native);
    assert_eq!(
        server.vehicle_defs().id_by_name("jeep"),
        Some(VehicleDefId(VehicleDefId::FIRST_CUSTOM_ID))
    );
    assert!(server.vehicle_defs().id_by_name("broken").is_none());

    // CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END publishes active built-in `tank` (0) and
    // custom `jeep` (2) with exact VFS paths and canonical content hashes.
    let raw_slots: Vec<(u16, String)> = (CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END)
        .map(|idx| (idx, server.state.world.get_configstring(idx).to_owned()))
        .collect();
    let entries = decode_vehicle_def_configstrings(raw_slots.iter().map(|(i, s)| (*i, s.as_str())))
        .expect("decode vehicle def configstrings");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].id, VehicleDefId::TANK.0);
    assert_eq!(entries[0].name, "tank");
    assert_eq!(
        entries[0].content_hash,
        format_vehicle_def_hash(BUILTIN_TANK_VEHICLE_TOML)
    );
    assert_eq!(entries[1].id, VehicleDefId::FIRST_CUSTOM_ID);
    assert_eq!(entries[1].name, "jeep");
    assert_eq!(entries[1].vfs_path, "vehicles/jeep.vehicle.toml");
    assert_eq!(entries[1].content_hash, format_vehicle_def_hash(jeep_toml));

    // Reading `vehicles/jeep.vehicle.toml` from `custom_vehicles.pk3` registered it as a
    // `sv_pure` referenced pak in `CS_SYSTEMINFO`.
    let sysinfo = server.state.world.get_configstring(CS_SYSTEMINFO);
    assert!(
        sysinfo.contains("etmain/custom_vehicles"),
        "expected custom_vehicles.pk3 in sv_referencedPakNames, got: {sysinfo}"
    );

    // `NativeVehicleGameHost` spawned `tank` (id 0) and `jeep` (id 2), skipping unknown `ufo`.
    let vehicle_def_ids: Vec<u16> = server
        .hosts
        .active()
        .snapshot_entities()
        .iter()
        .filter(|e| e.e_type == ET_VEHICLE)
        .filter_map(decode_entity_vehicle_def_id)
        .collect();
    assert_eq!(
        vehicle_def_ids,
        vec![VehicleDefId::TANK.0, VehicleDefId::FIRST_CUSTOM_ID]
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn map_restart_preserves_initial_entity_baselines_for_connected_clients() {
    #[derive(Default)]
    struct ShiftingTankHost {
        tank_x: f32,
    }

    impl GameHost for ShiftingTankHost {
        fn init(
            &mut self,
            _level_time: i32,
            _random_seed: i32,
            restart: bool,
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<(), ServerError> {
            self.tank_x = if restart { 900.0 } else { 100.0 };
            Ok(())
        }
        fn shutdown(&mut self, _restart: bool, _engine: &mut dyn GameEngineBridge) {}
        fn client_connect(
            &mut self,
            _client_num: i32,
            _first_time: bool,
            _is_bot: bool,
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<Option<String>, ServerError> {
            Ok(None)
        }
        fn client_begin(
            &mut self,
            _client_num: i32,
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<(), ServerError> {
            Ok(())
        }
        fn client_userinfo_changed(
            &mut self,
            _client_num: i32,
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<(), ServerError> {
            Ok(())
        }
        fn client_disconnect(
            &mut self,
            _client_num: i32,
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<(), ServerError> {
            Ok(())
        }
        fn client_command(
            &mut self,
            _client_num: i32,
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<(), ServerError> {
            Ok(())
        }
        fn client_think(
            &mut self,
            _client_num: i32,
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<(), ServerError> {
            Ok(())
        }
        fn run_frame(
            &mut self,
            _level_time: i32,
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<(), ServerError> {
            Ok(())
        }
        fn console_command(
            &mut self,
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<bool, ServerError> {
            Ok(false)
        }
        fn client_player_state(&self, client_num: i32) -> PlayerState {
            PlayerState {
                client_num,
                ..Default::default()
            }
        }
        fn snapshot_entities(&self) -> Vec<EntityState> {
            let mut tank = EntityState {
                number: 70,
                ..Default::default()
            };
            tank.pos.tr_base = Vec3::new(self.tank_x, 0.0, 0.0);
            vec![tank]
        }
    }

    let mut server = DedicatedServer::bind_with_game(
        test_server_config(),
        Box::new(ShiftingTankHost::default()),
    )
    .expect("bind");
    let desc = MapDescriptor::classic("goldrush");
    server
        .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
        .expect("load map");

    let initial_baseline = *server
        .state
        .world
        .baseline(70)
        .expect("initial baseline for tank");
    assert_eq!(initial_baseline.pos.tr_base.x, 100.0);
    assert_eq!(server.state.flat_baselines[70].pos.tr_base.x, 100.0);

    server
        .perform_map_restart(Instant::now())
        .expect("map_restart");

    // Server baselines must remain identical to the `svc_gamestate` baselines sent to clients.
    assert_eq!(
        server.state.world.baseline(70).unwrap().pos.tr_base.x,
        100.0
    );
    assert_eq!(server.state.flat_baselines[70].pos.tr_base.x, 100.0);
}
