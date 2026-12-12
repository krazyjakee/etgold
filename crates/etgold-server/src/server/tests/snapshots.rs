use super::*;

pub(super) struct MockVisibilityHost {
    pub(super) entries: Vec<SnapshotEntityEntry>,
    pub(super) view_client_num: i32,
    pub(super) score: i16,
    pub(super) callback_deny_ent: i32,
}

impl GameHost for MockVisibilityHost {
    fn init(
        &mut self,
        _level_time: i32,
        _random_seed: i32,
        _restart: bool,
        _engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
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
    fn console_command(&mut self, engine: &mut dyn GameEngineBridge) -> Result<bool, ServerError> {
        if engine.argv(0).eq_ignore_ascii_case("gprint_test") {
            engine.print("captured from qagame\n");
            return Ok(true);
        }
        Ok(false)
    }
    fn client_player_state(&self, _client_num: i32) -> PlayerState {
        let mut ps = PlayerState {
            client_num: self.view_client_num,
            ..PlayerState::default()
        };
        ps.persistant[0] = self.score;
        ps
    }
    fn snapshot_entities(&self) -> Vec<EntityState> {
        self.entries.iter().map(|e| e.entity).collect()
    }
    fn snapshot_entities_with_meta(&self) -> Vec<SnapshotEntityEntry> {
        self.entries.clone()
    }
    fn snapshot_callback_ext(
        &mut self,
        entity_num: i32,
        _view_client_num: i32,
        _real_client_num: i32,
        _engine: &mut dyn GameEngineBridge,
    ) -> bool {
        entity_num != self.callback_deny_ent
    }
}

fn make_meta_entry(
    number: i32,
    sv_flags: i32,
    single_client: i32,
    client_mask: u64,
    snapshot_callback: bool,
) -> SnapshotEntityEntry {
    SnapshotEntityEntry {
        entity: EntityState {
            number,
            ..EntityState::default()
        },
        sv_flags,
        single_client,
        client_mask,
        absmin: Vec3::ZERO,
        absmax: Vec3::ZERO,
        snapshot_callback,
    }
}

#[test]
fn snapshot_filters_svf_flags_callbacks_spectator_client_num_classic_cap_and_primed_flag() {
    let mut entries = vec![
        make_meta_entry(0, 0, 0, 0, false), // slot_idx, must be included when viewing client 5
        make_meta_entry(5, 0, 0, 0, false), // ps.client_num, must be excluded
        make_meta_entry(10, SVF_NOCLIENT, 0, 0, false),
        make_meta_entry(11, SVF_SINGLECLIENT, 5, 0, false),
        make_meta_entry(12, SVF_SINGLECLIENT, 3, 0, false),
        make_meta_entry(13, SVF_NOTSINGLECLIENT, 5, 0, false),
        make_meta_entry(14, SVF_NOTSINGLECLIENT, 3, 0, false),
        make_meta_entry(15, SVF_CLIENTMASK, 0, 1u64 << 5, false),
        make_meta_entry(16, SVF_CLIENTMASK, 0, 1u64 << 2, false),
        make_meta_entry(17, SVF_BROADCAST, 0, 0, true), // allowed by callback
        make_meta_entry(18, SVF_BROADCAST, 0, 0, true), // denied by callback
    ];
    // Add extra entities to verify Classic MAX_SNAPSHOT_ENTITIES = 256 cap.
    for ent_num in 100..400 {
        entries.push(make_meta_entry(ent_num, SVF_BROADCAST, 0, 0, false));
    }

    let host = MockVisibilityHost {
        entries,
        view_client_num: 5,
        score: 42,
        callback_deny_ent: 18,
    };
    let mut server =
        DedicatedServer::bind_with_game(test_server_config(), Box::new(host)).expect("bind");
    let desc = MapDescriptor::classic("oasis");
    server
        .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
        .expect("load map");

    // Baselines must be populated after map-load settle frames.
    assert!(server.state.world.baseline(11).is_some());
    assert!(server.state.world.baseline(17).is_some());

    let now = Instant::now();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 34567);
    let mut uinfo = InfoString::new();
    uinfo.set("name", "SpecPlayer").unwrap();
    uinfo.set("etVersion", "ET Legacy v2.83").unwrap();
    let mut client = ServerClient::new_connected(0, addr, 1111, 999, uinfo, now);
    client.state = ClientSlotState::Primed;
    client.pure_verified = true;
    server.state.clients[0] = Some(client);

    server.send_client_messages(now);

    let slot = server.state.clients[0].as_ref().expect("slot 0");
    assert_eq!(slot.score, 42, "score must sync from PERS_SCORE");
    let snap = slot
        .snapshot_ring
        .iter()
        .flatten()
        .next()
        .expect("Primed client must receive initial snapshot");
    assert_ne!(
        snap.snap_flags & SNAPFLAG_NOT_ACTIVE,
        0,
        "Primed snapshot must carry SNAPFLAG_NOT_ACTIVE"
    );
    assert_eq!(
        snap.entities.len(),
        MAX_SNAPSHOT_ENTITIES,
        "Classic profile must cap snapshots at 256 entities"
    );
    let nums: Vec<i32> = snap.entities.iter().map(|e| e.number).collect();
    assert!(nums.contains(&0));
    assert!(!nums.contains(&5));
    assert!(!nums.contains(&10));
    assert!(nums.contains(&11));
    assert!(!nums.contains(&12));
    assert!(!nums.contains(&13));
    assert!(nums.contains(&14));
    assert!(nums.contains(&15));
    assert!(!nums.contains(&16));
    assert!(nums.contains(&17));
    assert!(!nums.contains(&18));
}

pub(super) struct MockNativeInterestHost {
    pub(super) tracked: Vec<TrackedEntity>,
    pub(super) sounds: Vec<VehicleSoundEvent>,
    pub(super) combat: Vec<HostCombatEvent>,
    pub(super) observer_ps: PlayerState,
}

impl GameHost for MockNativeInterestHost {
    fn init(
        &mut self,
        _level_time: i32,
        _random_seed: i32,
        _restart: bool,
        _engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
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
    fn console_command(&mut self, _engine: &mut dyn GameEngineBridge) -> Result<bool, ServerError> {
        Ok(false)
    }
    fn client_player_state(&self, client_num: i32) -> PlayerState {
        let mut ps = self.observer_ps.clone();
        ps.client_num = client_num;
        ps.persistant[PERS_TEAM] = if client_num == 0 { 1 } else { 2 };
        ps
    }
    fn snapshot_entities(&self) -> Vec<EntityState> {
        self.tracked.iter().map(|t| t.state).collect()
    }
    fn tracked_entities(&self) -> Vec<TrackedEntity> {
        self.tracked.clone()
    }
    fn last_sound_events(&self) -> Vec<VehicleSoundEvent> {
        self.sounds.clone()
    }
    fn drain_combat_events(&mut self) -> Vec<HostCombatEvent> {
        std::mem::take(&mut self.combat)
    }
}

#[test]
fn native_interest_engine_los_occlusion_carry_forward_and_sound_routing() {
    use etgold_bsp::{EgwBrushPlane, EgwCollisionBrush};
    use etgold_physics::CONTENTS_SOLID;

    let mut manifest = EgwManifest::parse(concat!(
        "version = 1\n",
        "name = \"wall_test\"\n",
        "world_mins = [-2048.0, -2048.0, -512.0]\n",
        "world_maxs = [2048.0, 2048.0, 1024.0]\n",
    ))
    .expect("parse manifest");
    // Solid wall across X = [180..220], Y = [-512..512], Z = [-128..512].
    let mins = [180.0, -512.0, -128.0];
    let maxs = [220.0, 512.0, 512.0];
    manifest.collision_brushes.push(EgwCollisionBrush {
        mins,
        maxs,
        contents: CONTENTS_SOLID,
        planes: vec![
            EgwBrushPlane {
                normal: [1.0, 0.0, 0.0],
                dist: maxs[0],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [-1.0, 0.0, 0.0],
                dist: -mins[0],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 1.0, 0.0],
                dist: maxs[1],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, -1.0, 0.0],
                dist: -mins[1],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, 1.0],
                dist: maxs[2],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, -1.0],
                dist: -mins[2],
                surface_flags: 0,
            },
        ],
    });
    let world = EgwCollisionWorld::from_manifest(&manifest, Vec::new());

    let mut obs_ps = PlayerState {
        client_num: 0,
        origin: Vec3::new(0.0, 0.0, 24.0),
        viewheight: 48,
        ..PlayerState::default()
    };
    obs_ps.persistant[PERS_TEAM] = 1; // Axis

    let mut visible_enemy = EntityState {
        number: 1,
        ..EntityState::default()
    };
    visible_enemy.pos.tr_base = Vec3::new(96.0, 0.0, 24.0);

    let mut hidden_enemy = EntityState {
        number: 2,
        ..EntityState::default()
    };
    hidden_enemy.pos.tr_base = Vec3::new(360.0, 0.0, 24.0);

    let mut visible_veh = EntityState {
        number: 200,
        ..EntityState::default()
    };
    visible_veh.pos.tr_base = Vec3::new(80.0, 33.0, 12.0);

    let host = MockNativeInterestHost {
        tracked: vec![
            TrackedEntity::new(
                visible_enemy,
                EntityTeam::Allies,
                true,
                Vec3::new(-18.0, -18.0, -24.0),
                Vec3::new(18.0, 18.0, 48.0),
            ),
            TrackedEntity::new(
                hidden_enemy,
                EntityTeam::Allies,
                true,
                Vec3::new(-18.0, -18.0, -24.0),
                Vec3::new(18.0, 18.0, 48.0),
            ),
            TrackedEntity::new(
                visible_veh,
                EntityTeam::Neutral,
                false,
                Vec3::new(-40.0, -40.0, -20.0),
                Vec3::new(40.0, 40.0, 40.0),
            )
            .with_vehicle(Vec::new()),
        ],
        sounds: vec![
            VehicleSoundEvent {
                vehicle_entity_num: 200,
                kind: VehicleSoundKind::Engine,
                origin: Vec3::new(80.0, 33.0, 12.0),
                server_time_ms: 400,
            },
            VehicleSoundEvent {
                vehicle_entity_num: 201,
                kind: VehicleSoundKind::MainCannonFire,
                origin: Vec3::new(355.0, 17.0, 19.0),
                server_time_ms: 400,
            },
        ],
        combat: Vec::new(),
        observer_ps: obs_ps,
    };

    let mut server = DedicatedServer::bind_with_hosts(
        test_server_config(),
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
        Box::new(host),
    )
    .expect("bind");
    let desc = MapDescriptor::native_world("wall_test");
    server
        .load_map_with_world(&desc, Box::new(world))
        .expect("load native map");

    let now = Instant::now();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 41000);
    let mut uinfo = InfoString::new();
    uinfo.set("name", "Observer").unwrap();
    uinfo
        .set(ETGOLD_USERINFO_KEY, &native_etgold_userinfo())
        .unwrap();
    let mut client = ServerClient::new_connected(0, addr, 6100, 777, uinfo, now);
    client.update_profile_for_mode(EtGoldServerMode::Native);
    client.state = ClientSlotState::Active;
    client.pure_verified = true;
    server.state.set_client_slot(0, client);

    server.send_client_messages(now);

    let c0 = server.state.clients[0].as_ref().unwrap();
    assert_eq!(c0.interest_state.visible_enemies(), &[1]);
    assert!(
        !c0.interest_state.is_enemy_emitted(2),
        "enemy behind solid wall must be occluded"
    );
    let routed = server.last_routed_sounds(0);
    assert_eq!(routed.len(), 2);
    assert!(routed[0].in_line_of_sight);
    assert_eq!(routed[0].origin, Vec3::new(80.0, 33.0, 12.0));
    assert!(!routed[1].in_line_of_sight);
    assert_eq!(routed[1].origin, Vec3::new(384.0, 0.0, 0.0));
}

#[test]
fn timing_guard_calibrates_on_primed_to_active_and_validates_classic_usercmds() {
    let mut server = DedicatedServer::bind(test_server_config()).expect("bind");
    let desc = MapDescriptor::classic("oasis");
    server
        .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
        .unwrap();
    // Simulate a server that has already been running for 120 seconds before a late joiner.
    server.state.level_time_ms = 120_000;

    let now = Instant::now();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 42000);
    let mut uinfo = InfoString::new();
    uinfo.set("name", "LateJoiner").unwrap();
    let mut client = ServerClient::new_connected(0, addr, 6200, 888, uinfo, now);
    client.state = ClientSlotState::Primed;
    client.pure_verified = true;
    server.state.set_client_slot(0, client);

    // Calibrate on Primed -> Active and verify Classic usercmd validation runs.
    let c = server.state.clients[0].as_mut().unwrap();
    c.timing_guard.reset_for_active(server.state.level_time_ms);
    let valid_cmd = UserCmd {
        server_time: 120_016,
        forward_move: 127,
        ..UserCmd::default()
    };
    assert!(matches!(
        c.timing_guard
            .validate_usercmd_classic(&valid_cmd, server.state.level_time_ms),
        CommandTimingVerdict::Accept { .. }
    ));
}

#[test]
fn sv_min_view_and_fog_dist_sync_to_systeminfo_and_observer_view() {
    use etgold_net::{
        MIN_SERVER_VIEW_DIST, SV_FOG_DIST_KEY, SV_MIN_VIEW_DIST_KEY, parse_systeminfo_view_limits,
    };

    let mut cfg = test_server_config();
    cfg.sv_min_view_dist = 100.0; // clamps to MIN_SERVER_VIEW_DIST (256)
    cfg.sv_fog_dist = 0.0; // unset -> omitted from CS_SYSTEMINFO

    let mut far_enemy = EntityState {
        number: 1,
        ..EntityState::default()
    };
    far_enemy.pos.tr_base = Vec3::new(1500.0, 0.0, 24.0);
    let mut obs_ps = PlayerState {
        client_num: 0,
        origin: Vec3::new(0.0, 0.0, 24.0),
        viewheight: 48,
        ..PlayerState::default()
    };
    obs_ps.persistant[PERS_TEAM] = 1;

    let host = MockNativeInterestHost {
        tracked: vec![TrackedEntity::new(
            far_enemy,
            EntityTeam::Allies,
            true,
            Vec3::new(-18.0, -18.0, -24.0),
            Vec3::new(18.0, 18.0, 48.0),
        )],
        sounds: Vec::new(),
        combat: Vec::new(),
        observer_ps: obs_ps,
    };
    let mut server = DedicatedServer::bind_with_hosts(
        cfg,
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
        Box::new(host),
    )
    .expect("bind");
    let desc = MapDescriptor::native_world("fog_view_test");
    server
        .load_map_with_world(&desc, Box::new(EgwCollisionWorld::empty()))
        .expect("load native map");

    // Cvars are registered SYSTEMINFO; unset sv_fogDist is omitted from CS_SYSTEMINFO.
    let min_cvar = server.state.cvars.get(SV_MIN_VIEW_DIST_KEY).unwrap();
    assert!(min_cvar.flags().contains(CvarFlags::SYSTEMINFO));
    let fog_cvar = server.state.cvars.get(SV_FOG_DIST_KEY).unwrap();
    assert!(fog_cvar.flags().contains(CvarFlags::SYSTEMINFO));

    let sys_initial = server.state.build_systeminfo();
    assert_eq!(
        sys_initial.get(SV_MIN_VIEW_DIST_KEY),
        Some(MIN_SERVER_VIEW_DIST.to_string().as_str())
    );
    assert!(sys_initial.get(SV_FOG_DIST_KEY).is_none());

    // Live cvar change updates config, CS_SYSTEMINFO, and ObserverView::view_distance.
    let now = Instant::now();
    let client = make_active_native_client(0, "Observer", 46200, now);
    server.state.set_client_slot(0, client);

    // At 1500u (> NEAR_ENTITY_DISTANCE = 1024u), priority accumulates ~0.94/tick; staggered
    // initial phase may emit on tick 1 and cool down on tick 2, so check across both ticks.
    let mut emitted_without_fog = false;
    for step in 0..2u64 {
        server.send_client_messages(now + Duration::from_millis(step * 25));
        emitted_without_fog |= server.state.clients[0]
            .as_ref()
            .unwrap()
            .interest_state
            .is_enemy_emitted(1);
    }
    assert!(
        emitted_without_fog,
        "enemy at 1500u is visible when fog is unset"
    );

    let _ = server.execute_console_command("set sv_fogDist 512", now);
    let _ = server.execute_console_command("set sv_minViewDist 300", now);
    let raw_sys = server.state.get_configstring(CS_SYSTEMINFO);
    let parsed = parse_systeminfo_view_limits(&InfoString::parse(&raw_sys));
    assert_eq!(parsed.min_view_dist, Some(300.0));
    assert_eq!(parsed.fog_dist, Some(512.0));

    // Reset interest state and verify ObserverView::view_distance (512) culls enemy at 1500u.
    server.state.clients[0]
        .as_mut()
        .unwrap()
        .interest_state
        .clear();
    server.send_client_messages(now + Duration::from_millis(50));
    server.send_client_messages(now + Duration::from_millis(75));
    assert!(
        !server.state.clients[0]
            .as_ref()
            .unwrap()
            .interest_state
            .is_enemy_emitted(1),
        "sv_fogDist 512 must cap ObserverView::view_distance and cull 1500u enemy"
    );

    // Clearing sv_fogDist back to 0 removes it from CS_SYSTEMINFO and restores visibility.
    let _ = server.execute_console_command("set sv_fogDist 0", now);
    assert!(
        server
            .state
            .build_systeminfo()
            .get(SV_FOG_DIST_KEY)
            .is_none()
    );
    let mut emitted_after_clear = false;
    for step in 0..2u64 {
        server.send_client_messages(now + Duration::from_millis(100 + step * 25));
        emitted_after_clear |= server.state.clients[0]
            .as_ref()
            .unwrap()
            .interest_state
            .is_enemy_emitted(1);
    }
    assert!(emitted_after_clear);
    server.shutdown(now);
}
