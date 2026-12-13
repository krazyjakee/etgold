use super::*;

#[derive(Debug, Default)]
struct RecordedClassicQagame {
    init_omnibot_enable_reg: Vec<(i32, i32, String)>,
    init_omnibot_enable_int: Vec<i32>,
    init_omnibot_enable_str: Vec<String>,
    init_omnibot_enable_latched: Vec<String>,
    omnibot_enable_handle: Option<i32>,
    console_commands: Vec<String>,
    client_commands: Vec<(i32, String)>,
}

struct RecordingClassicQagameHost {
    inner: BuiltinClassicGameHost,
    log: Arc<std::sync::Mutex<RecordedClassicQagame>>,
    team_overrides: HashMap<i32, EntityTeam>,
}

impl RecordingClassicQagameHost {
    fn new(log: Arc<std::sync::Mutex<RecordedClassicQagame>>) -> Self {
        Self {
            inner: BuiltinClassicGameHost::new(Vec3::ZERO),
            log,
            team_overrides: HashMap::new(),
        }
    }
}

impl GameHost for RecordingClassicQagameHost {
    fn init(
        &mut self,
        level_time: i32,
        random_seed: i32,
        restart: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.team_overrides.clear();
        let (handle, _mod_count, _fval, ival, sval) = engine.cvar_register(
            "omnibot_enable",
            "0",
            (CvarFlags::ARCHIVE | CvarFlags::LATCH).bits(),
        );
        let int_val = engine.cvar_integer("omnibot_enable");
        let str_val = engine.cvar_string("omnibot_enable");
        let latched_val = engine.cvar_latched_string("omnibot_enable");
        engine.cvar_register(
            "omnibot_playing",
            "0",
            (CvarFlags::SERVERINFO_NOUPDATE | CvarFlags::ROM).bits(),
        );
        engine.cvar_register(
            "P",
            "",
            (CvarFlags::SERVERINFO_NOUPDATE | CvarFlags::ROM).bits(),
        );
        {
            let mut rec = self.log.lock().unwrap();
            rec.omnibot_enable_handle = Some(handle);
            rec.init_omnibot_enable_reg.push((handle, ival, sval));
            rec.init_omnibot_enable_int.push(int_val);
            rec.init_omnibot_enable_str.push(str_val);
            rec.init_omnibot_enable_latched.push(latched_val);
        }
        self.inner.init(level_time, random_seed, restart, engine)
    }

    fn shutdown(&mut self, restart: bool, engine: &mut dyn GameEngineBridge) {
        self.team_overrides.clear();
        self.inner.shutdown(restart, engine);
    }

    fn client_connect(
        &mut self,
        client_num: i32,
        first_time: bool,
        is_bot: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<Option<String>, ServerError> {
        self.inner
            .client_connect(client_num, first_time, is_bot, engine)
    }

    fn client_begin(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.inner.client_begin(client_num, engine)
    }

    fn client_userinfo_changed(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.inner.client_userinfo_changed(client_num, engine)
    }

    fn client_disconnect(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.team_overrides.remove(&client_num);
        self.inner.client_disconnect(client_num, engine)
    }

    fn client_command(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let line = (0..engine.argc())
            .map(|i| engine.argv(i))
            .collect::<Vec<_>>()
            .join(" ");
        if engine.argv(0).eq_ignore_ascii_case("team") && engine.argc() >= 2 {
            match engine.argv(1).to_ascii_lowercase().as_str() {
                "r" | "axis" => {
                    self.team_overrides.insert(client_num, EntityTeam::Axis);
                }
                "b" | "allies" => {
                    self.team_overrides.insert(client_num, EntityTeam::Allies);
                }
                "s" | "spectator" => {
                    self.team_overrides.insert(client_num, EntityTeam::Neutral);
                }
                _ => {}
            }
        }
        self.log
            .lock()
            .unwrap()
            .client_commands
            .push((client_num, line));
        self.inner.client_command(client_num, engine)
    }

    fn client_think(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        self.inner.client_think(client_num, engine)
    }

    fn run_frame(
        &mut self,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        if engine.cvar_integer("omnibot_enable") == 0 {
            engine.cvar_set("omnibot_playing", "0");
        }
        self.inner.run_frame(level_time, engine)
    }

    fn console_command(&mut self, engine: &mut dyn GameEngineBridge) -> Result<bool, ServerError> {
        if engine.argv(0).eq_ignore_ascii_case("bot") {
            let line = (0..engine.argc())
                .map(|i| engine.argv(i))
                .collect::<Vec<_>>()
                .join(" ");
            self.log.lock().unwrap().console_commands.push(line);
            return Ok(true);
        }
        self.inner.console_command(engine)
    }

    fn client_player_state(&self, client_num: i32) -> PlayerState {
        let mut ps = self.inner.client_player_state(client_num);
        if let Some(&team) = self.team_overrides.get(&client_num) {
            ps.team_num = i32::from(team.wire_id());
            ps.persistant[PERS_TEAM] = i16::from(team.wire_id());
        }
        ps
    }

    fn snapshot_entities(&self) -> Vec<EntityState> {
        self.inner.snapshot_entities()
    }

    fn snapshot_entities_with_meta(&self) -> Vec<SnapshotEntityEntry> {
        self.inner.snapshot_entities_with_meta()
    }
}

#[test]
fn classic_bot_engine_native_masks_omnibot_syncs_cfg_and_routes_commands() {
    use crate::bots::omnibot_compat::BotEngine;

    let root = std::env::temp_dir().join(format!(
        "etgold-server-classic-native-bots-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let omni_user = root.join("legacy/omni-bot/et/user");
    fs::create_dir_all(&omni_user).unwrap();
    fs::write(
        omni_user.join("omni-bot.cfg"),
        "[ServerManager]\nMinBots = 2\nMaxBots = 6\nMaxBotsPerTeam = 4\nBalanceTeams = 1\n\
         SleepBots = 0\n\n[Difficulty]\nCurrentDifficulty = 4\n",
    )
    .unwrap();

    let mut cfg = test_server_config();
    cfg.fs_basepath = root.clone();
    cfg.fs_homepath = root.clone();
    cfg.fs_game = "legacy".to_owned();
    cfg.max_clients = 16;

    let log = Arc::new(std::sync::Mutex::new(RecordedClassicQagame::default()));
    let mut server = DedicatedServer::bind_with_hosts(
        cfg,
        Box::new(RecordingClassicQagameHost::new(Arc::clone(&log))),
        Box::new(NativeVehicleGameHost::new()),
    )
    .expect("bind");

    let mut now = Instant::now();
    let _ = server.execute_console_command("set omnibot_enable 1", now);
    let _ = server.execute_console_command("set omnibot_path \"./legacy/omni-bot\"", now);
    let _ = server.execute_console_command("set bot_engine native", now);
    assert_eq!(server.bot_engine(), BotEngine::Native);
    assert!(
        server
            .cvars()
            .get("bot_engine")
            .is_some_and(|c| c.flags().contains(CvarFlags::ARCHIVE))
    );

    let classic = MapDescriptor::classic("oasis");
    server
        .load_map_with_world(&classic, Box::new(IbspCollisionWorld::empty()))
        .expect("load classic");
    assert_eq!(server.mode(), EtGoldServerMode::Classic);
    assert!(server.native_bots_enabled());

    // `qagame` must see `omnibot_enable = 0` on every cvar read and cannot allocate bot slots,
    // while the admin's `omnibot_enable = 1` remains intact and drives `omni-bot.cfg` sync.
    let omni_handle = {
        let rec = log.lock().unwrap();
        assert_eq!(rec.init_omnibot_enable_reg.last().unwrap().1, 0);
        assert_eq!(rec.init_omnibot_enable_reg.last().unwrap().2, "0");
        assert_eq!(rec.init_omnibot_enable_int.last(), Some(&0));
        assert_eq!(
            rec.init_omnibot_enable_str.last().map(String::as_str),
            Some("0")
        );
        assert_eq!(
            rec.init_omnibot_enable_latched.last().map(String::as_str),
            Some("0")
        );
        rec.omnibot_enable_handle.expect("omnibot_enable handle")
    };
    let (_, fval, ival, sval) = server.state.cvar_update(omni_handle).expect("cvar_update");
    assert_eq!((fval, ival, sval.as_str()), (0.0, 0, "0"));
    assert_eq!(server.state.bot_allocate_client(-1), -1);
    assert_eq!(server.cvars().get_i32("omnibot_enable"), Some(1));

    // `omni-bot.cfg` synced into `BotRuntime` for Classic mode.
    assert_eq!(server.bot_runtime().manager.config.min_players, 6);
    assert_eq!(server.bot_runtime().omnibot_min_bots, 2);
    assert_eq!(server.bot_runtime().manager.config.max_bots, 8);
    assert_eq!(
        server.bot_runtime().manager.config.difficulty,
        crate::bots::BotDifficulty::Expert
    );
    assert!(!server.bot_runtime().scheduler.config.sleep_when_empty);

    for _ in 0..4 {
        now += Duration::from_millis(50);
        server.tick(50, now).expect("tick classic native bots");
    }
    assert_eq!(server.bot_count(), 6);
    assert_eq!(server.bot_runtime().manager.bot_count(), 6);
    assert!(server.bot_runtime().scheduler.telemetry().total_ticks > 0);

    // `CS_SERVERINFO` keeps `omnibot_playing` and `P` synced even though `qagame` tried to
    // overwrite `omnibot_playing` back to `0` on `run_frame`.
    let info = server.state.build_serverinfo();
    assert_eq!(info.get("omnibot_playing"), Some("6"));
    let team_map = info.get("P").expect("P team map in Classic serverinfo");
    assert_eq!(team_map.len(), 6);
    assert_eq!(team_map.matches('1').count(), 3);
    assert_eq!(team_map.matches('2').count(), 3);
    assert_eq!(info.get("bot_enable"), Some("1"));
    assert_eq!(info.get("bot_minplayers"), Some("6"));

    // `bot <subcmd>` routes to ETGold's native Omni-Bot command handler, never `qagame`.
    let out = server.execute_console_command("bot addbot 1 2 FieldMedic", now);
    assert!(out.contains("Added bot"), "got: {out}");
    assert_eq!(server.bot_count(), 7);
    let out = server.execute_console_command("bot kickbot FieldMedic", now);
    assert!(out.contains("Kicked bot"), "got: {out}");
    assert_eq!(server.bot_count(), 6);
    let out = server.execute_console_command("bot maxbots 4", now);
    assert!(out.contains("MaxBots set to 4"), "got: {out}");
    assert_eq!(server.bot_count(), 4);
    assert_eq!(
        server.state.build_serverinfo().get("omnibot_playing"),
        Some("4")
    );
    let out = server.execute_console_command("bot kickall", now);
    assert!(out.contains("Kicked 4 bot(s)"), "got: {out}");
    assert_eq!(server.bot_count(), 0);
    assert!(
        log.lock().unwrap().console_commands.is_empty(),
        "qagame must not receive `bot` commands when bot_engine=native"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn classic_bot_engine_omnibot_and_auto_preserve_qagame_passthrough() {
    use crate::bots::omnibot_compat::BotEngine;

    let log = Arc::new(std::sync::Mutex::new(RecordedClassicQagame::default()));
    let mut cfg = test_server_config();
    cfg.max_clients = 16;
    let mut server = DedicatedServer::bind_with_hosts(
        cfg,
        Box::new(RecordingClassicQagameHost::new(Arc::clone(&log))),
        Box::new(NativeVehicleGameHost::new()),
    )
    .expect("bind");

    let mut now = Instant::now();
    let _ = server.execute_console_command("set omnibot_enable 1", now);
    let _ = server.execute_console_command("set bot_engine omnibot", now);
    assert_eq!(server.bot_engine(), BotEngine::Omnibot);

    let classic = MapDescriptor::classic("oasis");
    server
        .load_map_with_world(&classic, Box::new(IbspCollisionWorld::empty()))
        .expect("load classic");
    assert_eq!(server.mode(), EtGoldServerMode::Classic);
    assert!(!server.native_bots_enabled());

    // Under `bot_engine omnibot`, `qagame` sees `omnibot_enable = 1`, can allocate bot slots,
    // and receives `bot <subcmd>` console commands directly.
    let omni_handle = {
        let rec = log.lock().unwrap();
        assert_eq!(rec.init_omnibot_enable_reg.last().unwrap().1, 1);
        assert_eq!(rec.init_omnibot_enable_int.last(), Some(&1));
        assert_eq!(
            rec.init_omnibot_enable_str.last().map(String::as_str),
            Some("1")
        );
        rec.omnibot_enable_handle.expect("omnibot_enable handle")
    };
    let mod_before = server
        .state
        .cvar_modification_count(omni_handle)
        .expect("mod_count");

    let _ = server.execute_console_command("bot maxbots 6", now);
    let last_cmd = log.lock().unwrap().console_commands.last().cloned();
    assert_eq!(last_cmd.as_deref(), Some("bot maxbots 6"));
    let omni_slot = server.state.bot_allocate_client(-1);
    assert!(omni_slot >= 0, "Omni-Bot must allocate slots normally");
    assert_eq!(server.bot_count(), 1);

    // Live switch `bot_engine native` on the running Classic map drops unmanaged Omni-Bot slots,
    // flips `omnibot_enable` modification count parity so `G_CVAR_UPDATE` sees `0`, and activates
    // native bots immediately.
    let _ = server.execute_console_command("set bot_engine native", now);
    assert!(server.native_bots_enabled());
    assert_eq!(server.bot_count(), 0);
    assert!(server.bot_runtime().classic_goals.is_some());
    assert_ne!(
        server.state.cvar_modification_count(omni_handle),
        Some(mod_before)
    );
    assert_eq!(server.state.cvar_integer("omnibot_enable"), 0);

    let add = server.execute_console_command("bot addbot 1 2 LiveNative", now);
    assert!(add.contains("Added bot"), "got: {add}");
    assert_eq!(server.bot_count(), 1);

    // Live switch back to `bot_engine auto` cleanly drops native bots and resets Classic state.
    let _ = server.execute_console_command("set bot_engine auto", now);
    assert!(!server.native_bots_enabled());
    assert_eq!(server.bot_count(), 0);
    assert!(server.bot_runtime().classic_goals.is_none());

    // Native `.egw` maps still run ETGold's built-in bot runtime under `auto` and `omnibot`.
    let native = MapDescriptor::native_world("ironvalley");
    server
        .load_map_with_world(&native, Box::new(IbspCollisionWorld::empty()))
        .expect("load native");
    assert!(server.native_bots_enabled());
    let _ = server.execute_console_command("set bot_engine omnibot", now);
    assert!(server.native_bots_enabled());
    now += Duration::from_millis(50);
    let out = server.execute_console_command("addbot axis soldier", now);
    assert!(out.contains("Added bot"), "got: {out}");
    assert_eq!(server.bot_count(), 1);
}

#[test]
fn classic_native_bots_enforce_classic_max_clients_cap() {
    use crate::config::CLASSIC_MAX_CLIENTS;

    let mut cfg = test_server_config();
    cfg.max_clients = 128;
    let mut server = DedicatedServer::bind_with_hosts(
        cfg,
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
        Box::new(NativeVehicleGameHost::new()),
    )
    .expect("bind");

    let mut now = Instant::now();
    let _ = server.execute_console_command("set bot_engine native", now);
    let _ = server.execute_console_command("set bot_sleep_when_empty 0", now);
    let _ = server.execute_console_command("set bot_maxbots 128", now);
    let _ = server.execute_console_command("set bot_minplayers 80", now);

    // Native map spawns 80 bots across 128 slots.
    let mut native = MapDescriptor::native_world("ironvalley");
    native.max_clients = 128;
    server
        .load_map_with_world(&native, Box::new(IbspCollisionWorld::empty()))
        .expect("load native 128p");
    now += Duration::from_millis(50);
    server.tick(50, now).expect("tick native");
    assert_eq!(server.bot_count(), 80);

    // Transitioning to a Classic map caps slots strictly to `CLASSIC_MAX_CLIENTS` (64).
    let mut classic = MapDescriptor::classic("oasis");
    classic.max_clients = CLASSIC_MAX_CLIENTS;
    server
        .load_map_with_world(&classic, Box::new(IbspCollisionWorld::empty()))
        .expect("load classic 64p");
    assert_eq!(server.mode(), EtGoldServerMode::Classic);
    assert_eq!(server.state.effective_max_clients(), CLASSIC_MAX_CLIENTS);
    assert_eq!(server.bot_count(), CLASSIC_MAX_CLIENTS);
    assert_eq!(
        server.bot_runtime().manager.bot_count(),
        CLASSIC_MAX_CLIENTS
    );
    let all_in_cap = server
        .bot_runtime()
        .manager
        .agents()
        .all(|a| a.client_num < CLASSIC_MAX_CLIENTS);
    assert!(all_in_cap);

    now += Duration::from_millis(50);
    server.tick(50, now).expect("tick classic at cap");
    assert_eq!(server.bot_count(), CLASSIC_MAX_CLIENTS);
    let overflow = server.execute_console_command("addbot axis soldier", now);
    assert!(
        overflow.contains("no free client slots"),
        "expected slot cap error, got: {overflow}"
    );
}

#[test]
fn classic_native_bots_emit_setspawnpt_to_qagame() {
    let mut manifest = EgwManifest::parse(concat!(
        "version = 1\n",
        "name = \"classic_spawns\"\n",
        "world_mins = [-4096.0, -4096.0, -256.0]\n",
        "world_maxs = [4096.0, 4096.0, 1024.0]\n",
    ))
    .expect("manifest");
    manifest.entity_string = concat!(
        "{\n\"classname\" \"worldspawn\"\n}\n",
        "{\n\"classname\" \"team_WOLF_objective\"\n\"description\" \"Axis Rear\"\n\
         \"origin\" \"-2000 0 0\"\n\"spawnflags\" \"1\"\n}\n",
        "{\n\"classname\" \"team_WOLF_objective\"\n\"description\" \"Axis Forward\"\n\
         \"origin\" \"100 0 0\"\n\"spawnflags\" \"1\"\n}\n",
        "{\n\"classname\" \"team_WOLF_objective\"\n\"description\" \"Allies Base\"\n\
         \"origin\" \"2000 0 0\"\n\"spawnflags\" \"2\"\n}\n",
        "{\n\"classname\" \"team_WOLF_checkpoint\"\n\"targetname\" \"forward_flag\"\n\
         \"origin\" \"200 0 0\"\n}\n",
    )
    .to_owned();

    let log = Arc::new(std::sync::Mutex::new(RecordedClassicQagame::default()));
    let mut cfg = test_server_config();
    cfg.max_clients = 16;
    let mut server = DedicatedServer::bind_with_hosts(
        cfg,
        Box::new(RecordingClassicQagameHost::new(Arc::clone(&log))),
        Box::new(NativeVehicleGameHost::new()),
    )
    .expect("bind");

    let mut now = Instant::now();
    let _ = server.execute_console_command("set bot_engine native", now);
    let _ = server.execute_console_command("set bot_sleep_when_empty 0", now);

    let classic = MapDescriptor::classic("oasis");
    server
        .load_map_with_world(
            &classic,
            Box::new(EgwCollisionWorld::from_manifest(&manifest, Vec::new())),
        )
        .expect("load classic with spawn entities");
    assert_eq!(server.mode(), EtGoldServerMode::Classic);

    let out = server.execute_console_command("addbot axis engineer SpawnBot", now);
    assert!(out.contains("Added bot"), "got: {out}");

    for _ in 0..8 {
        now += Duration::from_millis(50);
        server.tick(50, now).expect("tick classic spawn bot");
    }

    let spawn_cmds: Vec<String> = log
        .lock()
        .unwrap()
        .client_commands
        .iter()
        .filter(|(_, cmd)| cmd.starts_with("setspawnpt "))
        .map(|(_, cmd)| cmd.clone())
        .collect();
    assert_eq!(
        spawn_cmds,
        vec!["setspawnpt 2".to_owned()],
        "expected exactly one optimal forward `setspawnpt 2` command without spam"
    );
}

#[test]
fn classic_native_bots_survive_map_restart_and_map_rotations() {
    let log = Arc::new(std::sync::Mutex::new(RecordedClassicQagame::default()));
    let mut cfg = test_server_config();
    cfg.max_clients = 16;
    let mut server = DedicatedServer::bind_with_hosts(
        cfg,
        Box::new(RecordingClassicQagameHost::new(Arc::clone(&log))),
        Box::new(NativeVehicleGameHost::new()),
    )
    .expect("bind");

    let mut now = Instant::now();
    let _ = server.execute_console_command("set bot_engine native", now);
    let _ = server.execute_console_command("set bot_sleep_when_empty 0", now);

    let oasis = MapDescriptor::classic("oasis");
    server
        .load_map_with_world(&oasis, Box::new(IbspCollisionWorld::empty()))
        .expect("load oasis");
    let _ = server.execute_console_command("bot maxbots 4", now);
    assert_eq!(server.bot_count(), 4);

    let assert_four_balanced_bots = |srv: &DedicatedServer, phase: &str| {
        assert_eq!(srv.bot_count(), 4, "{phase}: bot_count");
        assert_eq!(
            srv.bot_runtime().manager.bot_count(),
            4,
            "{phase}: manager.bot_count"
        );
        let info = srv.state.build_serverinfo();
        assert_eq!(
            info.get("omnibot_playing"),
            Some("4"),
            "{phase}: omnibot_playing"
        );
        let team_map = info.get("P").expect("P team map");
        assert_eq!(team_map.len(), 4, "{phase}: P length");
        assert_eq!(team_map.matches('1').count(), 2, "{phase}: P axis count");
        assert_eq!(team_map.matches('2').count(), 2, "{phase}: P allies count");
    };

    assert_four_balanced_bots(&server, "initial oasis");

    now += Duration::from_millis(50);
    server
        .perform_map_restart(now)
        .expect("map_restart on classic");
    assert_four_balanced_bots(&server, "after map_restart");

    let goldrush = MapDescriptor::classic("goldrush");
    server
        .load_map_with_world(&goldrush, Box::new(IbspCollisionWorld::empty()))
        .expect("rotate to goldrush");
    assert_eq!(server.mode(), EtGoldServerMode::Classic);
    assert_four_balanced_bots(&server, "after Classic->Classic rotation");

    let ironvalley = MapDescriptor::native_world("ironvalley");
    server
        .load_map_with_world(&ironvalley, Box::new(IbspCollisionWorld::empty()))
        .expect("rotate to native ironvalley");
    assert_eq!(server.mode(), EtGoldServerMode::Native);
    assert_four_balanced_bots(&server, "after Classic->Native transition");

    server
        .load_map_with_world(&oasis, Box::new(IbspCollisionWorld::empty()))
        .expect("rotate back to classic oasis");
    assert_eq!(server.mode(), EtGoldServerMode::Classic);
    assert_four_balanced_bots(&server, "after Native->Classic transition");
}
