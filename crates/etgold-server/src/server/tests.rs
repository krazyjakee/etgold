mod bot_parity;

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::{Duration, Instant};

use etgold_bsp::{EgwManifest, EgwNavMesh};
use etgold_cvar::{CvarFlags, InfoString};
use etgold_net::{
    CS_SYSTEMINFO, ClientEvent, ConnectionState, ETGOLD_CLIENT_VERSION, ETGOLD_PROFILE_KEY,
    ETGOLD_USERINFO_KEY, EntityState, EtGoldCapabilities, EtGoldServerMode, MAX_PACKETLEN,
    MAX_RELIABLE_COMMANDS, NetClient, NetClientConfig, OobPacket, PlayerState, ProtocolProfile,
    SNAPFLAG_NOT_ACTIVE, SV_ETGOLD_MAPS_KEY, ServerPrint, UdpTransport, UdpTransportConfig,
    UserCmd, build_connect_packet, build_getchallenge, build_getinfo, build_getstatus,
    build_oob_print_reply, build_rcon, format_etgold_userinfo, parse_challenge_response,
    parse_info_response, parse_oob_packet, parse_status_response,
};
use etgold_physics::{EgwCollisionWorld, IbspCollisionWorld, PERS_TEAM, PmType, STAT_HEALTH};
use glam::Vec3;

use super::engine_bridge::ServerState;
use super::io_helpers::{chunk_rcon_output, current_unix_epoch_secs, server_version_string};
use super::*;
use crate::challenge::CHALLENGE_MIN_INTERVAL;
use crate::client::{ClientSlotState, ServerClient};
use crate::config::{
    CLASSIC_MAX_GENTITIES, DEFAULT_ETGOLD_REQUIRED_MESSAGE, MapDescriptor, ServerConfig,
};
use crate::error::ServerError;
use crate::fingerprint::{FingerprintStore, PRIVACY_DISCLOSURE_NOTICE};
use crate::game_abi::{
    BuiltinClassicGameHost, GameEngineBridge, GameHost, HostCombatEvent, SVF_BROADCAST,
    SVF_CLIENTMASK, SVF_NOCLIENT, SVF_NOTSINGLECLIENT, SVF_SINGLECLIENT, SnapshotEntityEntry,
    qagame_library_candidates,
};
use crate::interest::{EntityTeam, TrackedEntity};
use crate::pure::{MAX_DOWNLOAD_WINDOW, PureManifest};
use crate::territory::{
    GT_WOLF_TERRITORY, MatchOutcome, NATIVE_FIRETEAM_NAMES_AXIS, TerritoryMode, WinReason,
};
use crate::timing::CommandTimingVerdict;
use crate::vehicles::{NativeVehicleGameHost, VehicleSoundEvent, VehicleSoundKind};
use crate::xpsave::{DEFAULT_XPSAVE_EXPIRY_SECS, XpSaveStore};

fn native_etgold_userinfo() -> String {
    format_etgold_userinfo(
        ETGOLD_CLIENT_VERSION,
        EtGoldCapabilities::CLIENT_CAPABILITIES | EtGoldCapabilities::NATIVE_PROTOCOL,
    )
}

fn test_server_config() -> ServerConfig {
    ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        hostname: "ETGold Loopback Test".to_owned(),
        sv_pure: false,
        rcon_password: "testpassword".to_owned(),
        ..ServerConfig::default()
    }
}

#[test]
fn classic_server_accepts_etgold_and_legacy_clients_end_to_end() {
    let mut server = DedicatedServer::bind(test_server_config()).expect("bind server");
    let desc = MapDescriptor::classic("test_oasis");
    server
        .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
        .expect("load map");
    assert_eq!(server.mode(), EtGoldServerMode::Classic);

    let mut client_cfg = NetClientConfig::default();
    client_cfg.userinfo.set("name", "TestSoldier").unwrap();
    let mut client = NetClient::bind_ephemeral(client_cfg).expect("client");
    client.connect(server.local_addr()).expect("connect");

    let mut got_gamestate = false;
    let mut got_snapshot = false;
    let mut now = Instant::now();

    for step in 0..40 {
        now += Duration::from_millis(50);
        server.tick(50, now).expect("server tick");
        for ev in client.poll().expect("client poll") {
            match ev {
                ClientEvent::Gamestate(gs) => {
                    assert_eq!(gs.map_name().as_deref(), Some("test_oasis"));
                    got_gamestate = true;
                }
                ClientEvent::Snapshot(snap) => {
                    assert!(snap.valid);
                    got_snapshot = true;
                }
                _ => {}
            }
        }
        if client.state() >= ConnectionState::Primed {
            let cmd = UserCmd {
                server_time: (step + 1) * 50,
                forward_move: 127,
                ..Default::default()
            };
            client.push_usercmd(cmd);
            let _ = client.send_packet(false);
        }
        if got_gamestate && got_snapshot {
            break;
        }
    }

    assert!(got_gamestate, "client should receive svc_gamestate");
    assert!(got_snapshot, "client should receive live svc_snapshot");
    assert_eq!(server.active_client_count(), 1);
}

#[test]
fn native_server_rejects_legacy_client_with_err_dialog_and_accepts_etgold() {
    let mut cfg = test_server_config();
    cfg.max_clients = 128;
    let mut server = DedicatedServer::bind(cfg).expect("bind server");
    let native_desc = MapDescriptor::native_world("ironvalley");
    server
        .load_map_with_world(&native_desc, Box::new(IbspCollisionWorld::empty()))
        .expect("load native map");
    assert_eq!(server.mode(), EtGoldServerMode::Native);

    let raw_client = UdpTransport::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        UdpTransportConfig::default(),
    )
    .expect("bind raw client");
    let server_addr = server.local_addr();
    let now = Instant::now();

    // `getinfo` still advertises `protocol 84` alongside `etgold_mode = native`.
    raw_client
        .send_to(&build_getinfo(Some("abc")), server_addr)
        .unwrap();
    server.tick(50, now).unwrap();
    let mut buf = [0u8; 4096];
    let (len, _) = raw_client
        .recv_with_timeout(&mut buf, Duration::from_secs(1))
        .unwrap()
        .expect("infoResponse");
    let info = parse_info_response(&buf[..len], server_addr, 1).unwrap();
    assert_eq!(info.info.get("protocol"), Some("84"));
    assert_eq!(info.info.get("gamename"), Some("et"));
    assert_eq!(info.etgold_mode, Some(EtGoldServerMode::Native));

    raw_client
        .send_to(&build_getchallenge(), server_addr)
        .unwrap();
    server.tick(50, now).unwrap();
    let (len, _) = raw_client
        .recv_with_timeout(&mut buf, Duration::from_secs(1))
        .unwrap()
        .expect("challengeResponse");
    let challenge = parse_challenge_response(&buf[..len]).unwrap().challenge;

    // Connect WITHOUT `etgold` key (simulating ET 2.60b / ET:Legacy).
    let mut legacy_info = InfoString::new();
    legacy_info.set("protocol", "84").unwrap();
    legacy_info.set("qport", "12345").unwrap();
    legacy_info
        .set("challenge", &challenge.to_string())
        .unwrap();
    legacy_info.set("name", "LegacyPlayer").unwrap();
    let connect_pkt = build_connect_packet(&legacy_info).unwrap();
    raw_client.send_to(&connect_pkt, server_addr).unwrap();
    server.tick(50, now).unwrap();

    let (len, _) = raw_client
        .recv_with_timeout(&mut buf, Duration::from_secs(1))
        .unwrap()
        .expect("[err_dialog] reply");
    let oob = parse_oob_packet(&buf[..len], server_addr, 0).unwrap();
    match oob {
        OobPacket::Print(body) => {
            assert!(
                body.starts_with("[err_dialog]"),
                "expected [err_dialog], got: {body}"
            );
            assert!(!body.contains("[err_update]"));
            assert!(!body.contains("[err_prot]"));
            let classified = ServerPrint::classify(&body);
            assert_eq!(
                classified,
                ServerPrint::Dialog(format!("{DEFAULT_ETGOLD_REQUIRED_MESSAGE}\n"))
            );
            assert_eq!(classified.user_message(), DEFAULT_ETGOLD_REQUIRED_MESSAGE);
        }
        other => panic!("expected OobPacket::Print, got {other:?}"),
    }
    assert_eq!(server.active_client_count(), 0);

    // Replaying the consumed challenge must be rejected.
    let mut etgold_info = legacy_info;
    etgold_info
        .set(ETGOLD_USERINFO_KEY, &native_etgold_userinfo())
        .unwrap();
    let replay_connect = build_connect_packet(&etgold_info).unwrap();
    raw_client.send_to(&replay_connect, server_addr).unwrap();
    server.tick(50, now).unwrap();
    let (len, _) = raw_client
        .recv_with_timeout(&mut buf, Duration::from_secs(1))
        .unwrap()
        .expect("replay rejection");
    let replay_oob = parse_oob_packet(&buf[..len], server_addr, 0).unwrap();
    assert!(matches!(
        replay_oob,
        OobPacket::Print(ref s) if s.contains("challenge")
    ));
    assert_eq!(server.active_client_count(), 0);

    // ETGold client lacking `NATIVE_PROTOCOL` capability is rejected with `[err_dialog]`.
    let t_nocap = now + CHALLENGE_MIN_INTERVAL;
    raw_client
        .send_to(&build_getchallenge(), server_addr)
        .unwrap();
    server.tick(50, t_nocap).unwrap();
    let (len, _) = raw_client
        .recv_with_timeout(&mut buf, Duration::from_secs(1))
        .unwrap()
        .expect("nocap challengeResponse");
    let nocap_challenge = parse_challenge_response(&buf[..len]).unwrap().challenge;
    let mut nocap_info = etgold_info.clone();
    nocap_info
        .set("challenge", &nocap_challenge.to_string())
        .unwrap();
    nocap_info
        .set(
            ETGOLD_USERINFO_KEY,
            &format_etgold_userinfo(ETGOLD_CLIENT_VERSION, EtGoldCapabilities::ETGFX),
        )
        .unwrap();
    raw_client
        .send_to(&build_connect_packet(&nocap_info).unwrap(), server_addr)
        .unwrap();
    server.tick(50, t_nocap).unwrap();
    let (len, _) = raw_client
        .recv_with_timeout(&mut buf, Duration::from_secs(1))
        .unwrap()
        .expect("nocap [err_dialog]");
    let nocap_oob = parse_oob_packet(&buf[..len], server_addr, 0).unwrap();
    assert!(matches!(
        nocap_oob,
        OobPacket::Print(ref s) if s.starts_with("[err_dialog]")
    ));
    assert_eq!(server.active_client_count(), 0);

    // Fresh challenge + `etgold` with `NATIVE_PROTOCOL` is accepted.
    let t_fresh = t_nocap + CHALLENGE_MIN_INTERVAL;
    raw_client
        .send_to(&build_getchallenge(), server_addr)
        .unwrap();
    server.tick(50, t_fresh).unwrap();
    let (len, _) = raw_client
        .recv_with_timeout(&mut buf, Duration::from_secs(1))
        .unwrap()
        .expect("fresh challengeResponse");
    let fresh_challenge = parse_challenge_response(&buf[..len]).unwrap().challenge;
    assert_ne!(fresh_challenge, challenge);
    etgold_info
        .set("challenge", &fresh_challenge.to_string())
        .unwrap();
    let etgold_connect = build_connect_packet(&etgold_info).unwrap();
    raw_client.send_to(&etgold_connect, server_addr).unwrap();
    server.tick(50, t_fresh).unwrap();

    let (len, _) = raw_client
        .recv_with_timeout(&mut buf, Duration::from_secs(1))
        .unwrap()
        .expect("connectResponse");
    let oob = parse_oob_packet(&buf[..len], server_addr, 0).unwrap();
    assert_eq!(oob, OobPacket::ConnectResponse);
    assert_eq!(server.active_client_count(), 1);
    assert_eq!(
        server.state.clients[0].as_ref().unwrap().profile,
        ProtocolProfile::EtGoldNative
    );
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
fn rcon_status_and_startup_warnings_work_and_malformed_udp_never_panics() {
    let mut cfg = test_server_config();
    cfg.etgold_required_message_override = Some("bad \u{2014} em-dash".to_owned());
    cfg.map_rotation = vec![
        MapDescriptor::classic("oasis"),
        MapDescriptor::native_world("ironvalley"),
    ];
    let mut server = DedicatedServer::bind(cfg).expect("bind");
    assert_eq!(
        server.etgold_required_message(),
        DEFAULT_ETGOLD_REQUIRED_MESSAGE
    );
    assert_eq!(server.startup_warnings().len(), 2);

    let sock = UdpTransport::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        UdpTransportConfig::default(),
    )
    .unwrap();
    let now = Instant::now();

    // Hostile/garbage packets must never panic.
    for junk in [
        &[][..],
        &[0xFF][..],
        &[0xFF, 0xFF, 0xFF, 0xFF][..],
        b"\xff\xff\xff\xffconnect \x00\xff\xff",
        &[0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07],
    ] {
        if !junk.is_empty() {
            let _ = sock.send_to(junk, server.local_addr());
        }
    }
    server.tick(50, now).unwrap();

    // Drain any rejection packets generated by malformed connect junk before testing RCON.
    let mut buf = [0u8; 4096];
    while sock.try_recv_from(&mut buf).unwrap().is_some() {}

    // Valid RCON command returns status text.
    sock.send_to(&build_rcon("testpassword", "status"), server.local_addr())
        .unwrap();
    server.tick(50, now + Duration::from_secs(1)).unwrap();
    let (len, _) = sock
        .recv_with_timeout(&mut buf, Duration::from_secs(1))
        .unwrap()
        .expect("rcon reply");
    let oob = parse_oob_packet(&buf[..len], server.local_addr(), 0).unwrap();
    match oob {
        OobPacket::Print(text) => assert!(text.contains("map: empty")),
        other => panic!("expected OobPacket::Print, got {other:?}"),
    }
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

struct MockVisibilityHost {
    entries: Vec<SnapshotEntityEntry>,
    view_client_num: i32,
    score: i16,
    callback_deny_ent: i32,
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

#[test]
fn donedl_gamestate_is_deferred_not_dropped() {
    let mut server = DedicatedServer::bind(test_server_config()).expect("bind");
    server
        .load_map_with_world(
            &MapDescriptor::classic("oasis"),
            Box::new(IbspCollisionWorld::empty()),
        )
        .unwrap();
    let t0 = Instant::now();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40003);
    let mut c = ServerClient::new_connected(0, addr, 2225, 1237, InfoString::new(), t0);
    c.state = ClientSlotState::Primed;
    c.mark_gamestate_sent(1, t0);
    server.state.clients[0] = Some(c);
    fn client(server: &DedicatedServer) -> &ServerClient {
        server.state.clients[0].as_ref().unwrap()
    }

    // A fragmented snapshot is still being paced out when `donedl` arrives.
    let t1 = t0 + GAMESTATE_RESEND_INTERVAL * 5;
    server.state.clients[0]
        .as_mut()
        .unwrap()
        .netchan
        .unsent_fragments = true;
    server.execute_client_command(0, "donedl", false, t1);
    assert!(
        client(&server).gamestate_requested,
        "donedl must not be dropped"
    );
    assert_eq!(client(&server).last_gamestate_sent_at, Some(t0));

    // Fragments drained: the next frame answers it.
    server.state.clients[0]
        .as_mut()
        .unwrap()
        .netchan
        .unsent_fragments = false;
    server.send_client_messages(t1);
    assert!(!client(&server).gamestate_requested);
    assert_eq!(client(&server).last_gamestate_sent_at, Some(t1));

    // A repeat within the resend interval waits, and holds back snapshots until it is sent.
    server.state.clients[0]
        .as_mut()
        .unwrap()
        .netchan
        .unsent_fragments = false;
    server.execute_client_command(0, "donedl", false, t1);
    assert!(client(&server).gamestate_requested);
    let seq = client(&server).netchan.outgoing_sequence;
    server.send_client_messages(t1);
    assert_eq!(
        client(&server).netchan.outgoing_sequence,
        seq,
        "no snapshot may go out ahead of the requested gamestate"
    );
    let t2 = t1 + GAMESTATE_RESEND_INTERVAL;
    server.state.clients[0]
        .as_mut()
        .unwrap()
        .netchan
        .unsent_fragments = false;
    server.send_client_messages(t2);
    assert!(!client(&server).gamestate_requested);
    assert_eq!(client(&server).last_gamestate_sent_at, Some(t2));
}

#[test]
fn wwwdl_commands_and_protocol_hardening_work() {
    let root =
        std::env::temp_dir().join(format!("etgold-server-wwwdl-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let pk3_path = root.join("etmain/custom.pk3");
    fs::create_dir_all(pk3_path.parent().unwrap()).unwrap();
    fs::write(&pk3_path, vec![0x5Au8; 2048]).unwrap();

    let mut cfg = test_server_config();
    cfg.sv_allow_download = true;
    cfg.sv_www_download = true;
    cfg.sv_www_base_url = "https://dl.example.com".to_owned();
    cfg.sv_max_clients_per_ip = 1;
    let mut server = DedicatedServer::bind(cfg).expect("bind");
    let desc = MapDescriptor::classic("oasis");
    server
        .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
        .unwrap();
    let pak = etgold_vfs::PakInfo {
        name: "custom".to_owned(),
        game_dir: "etmain".to_owned(),
        path: pk3_path,
        checksum: 123,
        pure_checksum: 456,
        entry_count: 1,
    };
    server.state.pure_manifest = PureManifest::from_paks(77, vec![pak.clone()], vec![pak]);

    let now = Instant::now();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40001);
    let mut uinfo = InfoString::new();
    uinfo.set("name", "Downloader").unwrap();
    uinfo.set("cl_wwwDownload", "1").unwrap();
    let mut client = ServerClient::new_connected(0, addr, 2222, 1234, uinfo, now);
    client.state = ClientSlotState::Primed;
    server.state.clients[0] = Some(client);

    server.execute_client_command(0, "download etmain/custom.pk3", false, now);
    assert!(server.state.clients[0].as_ref().unwrap().download.is_some());
    server.execute_client_command(0, "wwwdl ack", false, now);
    assert!(server.state.clients[0].as_ref().unwrap().download.is_some());
    server.execute_client_command(0, "wwwdl done", false, now);
    assert!(server.state.clients[0].as_ref().unwrap().download.is_none());

    // `wwwdl bbl8r` drops client cleanly into Zombie state.
    server.execute_client_command(0, "download etmain/custom.pk3", false, now);
    server.execute_client_command(0, "wwwdl bbl8r", false, now);
    assert_eq!(
        server.state.clients[0].as_ref().unwrap().state,
        ClientSlotState::Zombie
    );
    // Dropping an already-Zombie slot is idempotent.
    assert!(!server.drop_client_slot(0, "again", now));

    // Reliable queue overflow queues a pending drop instead of discarding the error.
    let mut overflow_client =
        ServerClient::new_connected(1, addr, 2223, 1235, InfoString::new(), now);
    overflow_client.state = ClientSlotState::Active;
    server.state.clients[1] = Some(overflow_client);
    for i in 0..MAX_RELIABLE_COMMANDS {
        server
            .state
            .send_server_command(1, &format!("print \"msg {i}\""));
    }
    assert!(
        server
            .state
            .pending_drops
            .iter()
            .any(|(slot, reason)| *slot == 1 && reason.contains("overflow"))
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn udp_download_streams_a_full_window_per_frame_paced_by_sv_dl_rate() {
    let root =
        std::env::temp_dir().join(format!("etgold-server-udpdl-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let pk3_path = root.join("etmain/custom.pk3");
    fs::create_dir_all(pk3_path.parent().unwrap()).unwrap();
    // Pseudo-random bytes, like deflated `.pk3` data (~9 Huffman bits per byte, so a 1 KiB
    // block stays one unfragmented datagram).
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let payload: Vec<u8> = (0..crate::pure::MAX_DOWNLOAD_BLOCK_SIZE * MAX_DOWNLOAD_WINDOW * 2)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 56) as u8
        })
        .collect();
    fs::write(&pk3_path, payload).unwrap();

    let mut cfg = test_server_config();
    cfg.sv_allow_download = true;
    cfg.sv_dl_rate = 0;
    let mut server = DedicatedServer::bind(cfg).expect("bind");
    server
        .load_map_with_world(
            &MapDescriptor::classic("oasis"),
            Box::new(IbspCollisionWorld::empty()),
        )
        .unwrap();
    let pak = etgold_vfs::PakInfo {
        name: "custom".to_owned(),
        game_dir: "etmain".to_owned(),
        path: pk3_path,
        checksum: 123,
        pure_checksum: 456,
        entry_count: 1,
    };
    server.state.pure_manifest = PureManifest::from_paks(77, vec![pak.clone()], vec![pak]);

    let peer = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    peer.set_read_timeout(Some(Duration::from_millis(100)))
        .unwrap();
    let drain = || {
        let mut buf = [0u8; MAX_PACKETLEN * 2];
        let mut datagrams = 0;
        while peer.recv(&mut buf).is_ok() {
            datagrams += 1;
        }
        datagrams
    };

    let now = Instant::now();
    let mut client = ServerClient::new_connected(
        0,
        peer.local_addr().unwrap(),
        2222,
        1234,
        InfoString::new(),
        now,
    );
    client.state = ClientSlotState::Primed;
    server.state.clients[0] = Some(client);
    server.execute_client_command(0, "download etmain/custom.pk3", false, now);

    // Unlimited `sv_dlRate`: the whole window goes out in one frame, with no snapshot.
    server.send_client_messages(now);
    assert_eq!(drain(), MAX_DOWNLOAD_WINDOW);
    // Window full: nothing more until blocks are acknowledged.
    server.send_client_messages(now);
    assert_eq!(drain(), 0);
    for block in 0..10 {
        server.execute_client_command(0, &format!("nextdl {block}"), false, now);
    }
    server.send_client_messages(now);
    assert_eq!(drain(), 10);

    // `sv_dlRate 100` (KB/s): a 50 ms frame carries about 5 KiB of 1 KiB blocks.
    server.state.config.sv_dl_rate = 100;
    for block in 10..40 {
        server.execute_client_command(0, &format!("nextdl {block}"), false, now);
    }
    server.send_client_messages(now);
    assert_eq!(drain(), 0, "no allowance earned yet");
    server.send_client_messages(now + Duration::from_millis(50));
    let paced = drain();
    assert!((3..=6).contains(&paced), "sent {paced} blocks in 50 ms");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn console_chaining_vstr_cap_cvar_flags_serverinfo_sync_and_rcon_chunking() {
    let host = MockVisibilityHost {
        entries: Vec::new(),
        view_client_num: 0,
        score: 0,
        callback_deny_ent: -1,
    };
    let mut cfg = test_server_config();
    cfg.set_initial_cvar("custom_mod_cvar", "hello", CvarFlags::SERVERINFO.bits());
    let mut server = DedicatedServer::bind_with_game(cfg, Box::new(host)).expect("bind");
    let desc = MapDescriptor::classic("oasis");
    server
        .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
        .unwrap();
    let now = Instant::now();

    // Initial CLI cvar landed in CvarRegistry and CS_SERVERINFO.
    assert_eq!(server.cvars().get_str("custom_mod_cvar"), Some("hello"));
    assert_eq!(
        server.state.build_serverinfo().get("custom_mod_cvar"),
        Some("hello")
    );

    // `;`-chained commands execute in order and `vstr` recursion aborts cleanly.
    let chained = server.execute_console_command("set a \"vstr a\"; vstr a", now);
    assert!(chained.contains("vstr recursion limit exceeded"));

    // `ROM` cvars cannot be overwritten via console `set` or `G_CVAR_SET`; `LATCH` latches.
    let rom_out = server.execute_console_command("set mapname hacked", now);
    assert!(rom_out.contains("read-only"));
    assert_eq!(server.cvars().get_str("mapname"), Some("oasis"));
    let latch_out = server.execute_console_command("set sv_maxclients 16", now);
    assert!(latch_out.contains("restarting"));

    // `G_CVAR_REGISTER` preserves canonical uppercase `P` and updates `CS_SERVERINFO`.
    let _ = server
        .state
        .cvar_register("P", "1210", CvarFlags::SERVERINFO.bits());
    assert_eq!(server.state.build_serverinfo().get("P"), Some("1210"));
    assert!(server.state.get_serverinfo().contains("\\P\\1210"));

    // Inspection commands (`cvarlist`, `serverinfo`, `systeminfo`, `reset`, `kickall`).
    assert!(
        server
            .execute_console_command("cvarlist sv_", now)
            .contains("sv_hostname")
    );
    assert!(
        server
            .execute_console_command("serverinfo", now)
            .contains("sv_hostname")
    );
    assert!(
        server
            .execute_console_command("systeminfo", now)
            .contains("sv_serverid")
    );
    assert!(
        server
            .execute_console_command("set sv_hostname Renamed", now)
            .contains("Renamed")
    );
    let reset_out = server.execute_console_command("reset sv_hostname", now);
    assert!(reset_out.contains("ETGold Loopback Test"));
    assert!(
        server
            .execute_console_command("kickall", now)
            .contains("Kicked 0")
    );

    // RCON redirect captures `G_PRINT` output and chunks replies to `<= 1300` bytes.
    server.state.rcon_redirect = Some(String::new());
    let _ = server.execute_console_command("gprint_test", now);
    let captured = server.state.rcon_redirect.take().unwrap_or_default();
    assert_eq!(captured, "captured from qagame\n");

    let huge_text = "player_row 0 100 50 VeryLongPlayerName 127.0.0.1:27960\n".repeat(80);
    let chunks = chunk_rcon_output(&huge_text, MAX_RCON_CHUNK_BYTES);
    assert!(chunks.len() > 1);
    for chunk in &chunks {
        let pkt = build_oob_print_reply(chunk);
        assert!(
            pkt.len() <= 1300,
            "RCON reply datagram exceeded 1300 bytes: {}",
            pkt.len()
        );
    }
    assert_eq!(chunks.concat(), huge_text);
}

fn build_test_pcm_wav(sample_rate: u32, channels: u16, bits: u16, data_bytes: usize) -> Vec<u8> {
    let byte_rate = sample_rate * u32::from(channels) * u32::from(bits / 8);
    let block_align = channels * (bits / 8);
    let riff_size = (36 + data_bytes) as u32;
    let mut out = Vec::with_capacity(44 + data_bytes);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_bytes as u32).to_le_bytes());
    out.resize(44 + data_bytes, 0);
    out
}

fn write_stored_pk3_file(path: &Path, entry_name: &str, data: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let crc = etgold_vfs::crc32_bytes(data);
    let name_bytes = entry_name.as_bytes();
    let mut out = Vec::new();
    // Local file header
    out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // stored
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(name_bytes);
    out.extend_from_slice(data);
    let cd_offset = out.len() as u32;
    // Central directory header
    out.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(name_bytes);
    let cd_size = (out.len() as u32) - cd_offset;
    // End of central directory
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    fs::write(path, out).unwrap();
}

#[test]
fn qagame_extraction_ignores_community_and_dlcache_paks() {
    let root = std::env::temp_dir().join(format!(
        "etgold-server-qagame-trust-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let basepath = root.join("base");
    let homepath = root.join("home");
    let candidate = qagame_library_candidates()[0];

    // Community paks that would win VFS precedence over `mp_bin.pk3` must never supply native
    // code: a map pak sorting after `mp_bin`, a `dlcache` download, and a lookalike name.
    write_stored_pk3_file(&basepath.join("etmain/zzz_map.pk3"), candidate, b"EVIL_MAP");
    write_stored_pk3_file(
        &homepath.join("etmain/dlcache/zz.pk3"),
        candidate,
        b"EVIL_DL",
    );
    write_stored_pk3_file(
        &basepath.join("etmain/legacy_v9.pk3"),
        candidate,
        b"EVIL_NAME",
    );

    let mut cfg = test_server_config();
    cfg.fs_basepath = basepath.clone();
    cfg.fs_homepath = homepath.clone();
    assert!(
        discover_qagame_library(&cfg, true).is_none(),
        "untrusted paks alone must not yield a qagame library"
    );
    assert!(!homepath.join("etmain").join(candidate).exists());

    let payload = b"OFFICIAL_QAGAME_BYTES";
    write_stored_pk3_file(&basepath.join("etmain/mp_bin.pk3"), candidate, payload);
    let (extracted, _) = discover_qagame_library(&cfg, true).expect("extract from mp_bin.pk3");
    assert_eq!(extracted, homepath.join("etmain").join(candidate));
    assert_eq!(fs::read(&extracted).unwrap(), payload);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn trap_get_value_wav_sound_length_and_pk3_qagame_extraction() {
    let root = std::env::temp_dir().join(format!("etgold-server-p68-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let basepath = root.join("base");
    let homepath = root.join("home");
    fs::create_dir_all(homepath.join("etmain/sound/vo")).unwrap();

    // 1.5 seconds of 22050 Hz, 16-bit mono PCM = 66150 bytes.
    let wav = build_test_pcm_wav(22_050, 1, 16, 66_150);
    fs::write(homepath.join("etmain/sound/vo/alert.wav"), &wav).unwrap();
    fs::write(homepath.join("etmain/sound/vo/corrupt.wav"), b"RIFFbad").unwrap();

    let candidate = qagame_library_candidates()[0];
    let payload = b"FAKE_QAGAME_BINARY_BYTES";
    write_stored_pk3_file(&basepath.join("etmain/mp_bin.pk3"), candidate, payload);

    let mut cfg = test_server_config();
    cfg.fs_basepath = basepath;
    cfg.fs_homepath = homepath.clone();

    // `.pk3` extraction fallback extracts qagame into `fs_homepath/<fs_game>/<candidate>`.
    let (extracted, inferred) =
        discover_qagame_library(&cfg, false).expect("extract qagame from pk3");
    assert!(inferred.is_none());
    assert_eq!(extracted, homepath.join("etmain").join(candidate));
    assert_eq!(fs::read(&extracted).unwrap(), payload);

    let mut server =
        DedicatedServer::bind_with_game(cfg, Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)))
            .expect("bind");

    // `"//trap_GetValue" = "700"` with `ROM | NOTABCOMPLETE`.
    let trap_cv = server
        .cvars()
        .get("//trap_GetValue")
        .expect("//trap_GetValue registered");
    assert_eq!(trap_cv.value(), "700");
    assert!(trap_cv.flags().contains(CvarFlags::ROM));
    assert!(trap_cv.flags().contains(CvarFlags::NOTABCOMPLETE));

    // WAV duration lookup (`G_REGISTERSOUND` / `G_GET_SOUND_LENGTH`).
    let h1 = server.state.register_sound("sound/vo/alert.wav", false);
    assert!(h1 > 0);
    assert_eq!(server.state.get_sound_length(h1), 1500);
    assert_eq!(server.state.register_sound("sound/vo/alert.wav", false), h1);
    let h_bad = server.state.register_sound("sound/vo/corrupt.wav", false);
    assert!(h_bad > 0);
    assert_eq!(server.state.get_sound_length(h_bad), 0);
    assert_eq!(server.state.get_sound_length(999), 0);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn browser_telemetry_passwords_private_slots_version_and_master_slots() {
    let mut cfg = test_server_config();
    cfg.max_clients = 2;
    cfg.sv_private_clients = 1;
    cfg.sv_private_password = "vip".to_owned();
    cfg.g_password = "join".to_owned();
    cfg.sv_min_ping = 10;
    cfg.sv_max_ping = 250;
    cfg.sv_allow_anonymous = true;
    cfg.dedicated = 1;
    cfg.set_master_slot(1, "127.0.0.1:27950");

    let mut server = DedicatedServer::bind(cfg).expect("bind");
    let desc = MapDescriptor {
        name: "oasis".to_owned(),
        is_egw_world: false,
        max_clients: 2,
        max_entities: CLASSIC_MAX_GENTITIES,
        gametype: 2,
        uses_vehicles: false,
    };
    server
        .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
        .unwrap();

    // Consistent OS/arch version across cvars, serverinfo, and infoResponse.
    let expected_ver = server_version_string();
    assert!(expected_ver.contains(std::env::consts::OS));
    assert!(expected_ver.contains(std::env::consts::ARCH));
    assert_eq!(
        server.cvars().get_str("version"),
        Some(expected_ver.as_str())
    );
    let serverinfo = server.state.build_serverinfo();
    assert_eq!(serverinfo.get("version"), Some(expected_ver.as_str()));
    assert_eq!(serverinfo.get("clients"), None);
    let _ = server
        .state
        .cvars
        .register("URL", "", CvarFlags::SERVERINFO);
    assert_eq!(server.state.build_serverinfo().get("URL"), None);

    let info = server.state.build_info_response_info(Some("chal"));
    assert_eq!(info.get("version"), Some(expected_ver.as_str()));
    assert_eq!(info.get("needpass"), Some("1"));
    assert_eq!(info.get("sv_maxclients"), Some("1"));
    assert_eq!(info.get("sv_privateClients"), Some("1"));
    assert_eq!(info.get("humans"), Some("0"));
    assert_eq!(info.get("minPing"), Some("10"));
    assert_eq!(info.get("maxPing"), Some("250"));
    assert_eq!(info.get("sv_allowAnonymous"), Some("1"));

    // Master manager respects `dedicated = 1` and syncs live `sv_master1` changes.
    let now = Instant::now();
    assert!(server.master_mut().poll_due(now).is_empty());
    let _ = server.execute_console_command("set sv_master2 127.0.0.1:27951", now);
    assert_eq!(server.master_mut().targets().len(), 2);

    let connect_helper =
        |srv: &mut DedicatedServer, qport: &str, pw: &str, ts: Instant| -> OobPacket {
            let sock = UdpTransport::bind(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                UdpTransportConfig::default(),
            )
            .unwrap();
            let addr = srv.local_addr();
            sock.send_to(&build_getchallenge(), addr).unwrap();
            srv.tick(50, ts).unwrap();
            let mut buf = [0u8; 4096];
            let (len, _) = sock
                .recv_with_timeout(&mut buf, Duration::from_secs(1))
                .unwrap()
                .expect("challengeResponse");
            let ch = parse_challenge_response(&buf[..len]).unwrap().challenge;
            let mut ui = InfoString::new();
            ui.set("protocol", "84").unwrap();
            ui.set("qport", qport).unwrap();
            ui.set("challenge", &ch.to_string()).unwrap();
            ui.set("name", "Player").unwrap();
            if !pw.is_empty() {
                ui.set("password", pw).unwrap();
            }
            sock.send_to(&build_connect_packet(&ui).unwrap(), addr)
                .unwrap();
            srv.tick(50, ts).unwrap();
            let (len, _) = sock
                .recv_with_timeout(&mut buf, Duration::from_secs(1))
                .unwrap()
                .expect("connect reply");
            parse_oob_packet(&buf[..len], addr, 0).unwrap()
        };

    // Wrong password rejected.
    let bad_pw = connect_helper(&mut server, "1001", "wrong", now);
    assert!(matches!(bad_pw, OobPacket::Print(ref s) if s.contains("Invalid password")));

    // 1st public client fills the single non-private slot.
    assert_eq!(
        connect_helper(&mut server, "1002", "join", now + Duration::from_millis(50)),
        OobPacket::ConnectResponse
    );
    // 2nd public client sees "Server is full.\n" because 1 slot is reserved.
    let full = connect_helper(
        &mut server,
        "1003",
        "join",
        now + Duration::from_millis(100),
    );
    assert!(matches!(full, OobPacket::Print(ref s) if s.contains("Server is full")));
    // Client with `sv_privatePassword` claims the reserved private slot.
    assert_eq!(
        connect_helper(&mut server, "1004", "vip", now + Duration::from_millis(150)),
        OobPacket::ConnectResponse
    );
    assert_eq!(server.active_client_count(), 2);
}

#[test]
fn native_profile_min_version_gate_and_reversion_to_classic() {
    let mut cfg = test_server_config();
    cfg.max_clients = 128;
    cfg.etgold_min_version = etgold_net::parse_semver("9.0.0");
    let mut server = DedicatedServer::bind(cfg).expect("bind");
    let native = MapDescriptor::native_world("ironvalley");
    server
        .load_map_with_world(&native, Box::new(IbspCollisionWorld::empty()))
        .unwrap();
    assert_eq!(
        server.state.build_systeminfo().get(ETGOLD_PROFILE_KEY),
        Some("native")
    );

    let raw = UdpTransport::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        UdpTransportConfig::default(),
    )
    .unwrap();
    let addr = server.local_addr();
    let now = Instant::now();
    let mut buf = [0u8; 4096];

    // Client below `etgold_min_version` is rejected with `[err_dialog]`.
    raw.send_to(&build_getchallenge(), addr).unwrap();
    server.tick(50, now).unwrap();
    let (len, _) = raw
        .recv_with_timeout(&mut buf, Duration::from_secs(1))
        .unwrap()
        .expect("challenge");
    let ch1 = parse_challenge_response(&buf[..len]).unwrap().challenge;
    let mut old_info = InfoString::new();
    old_info.set("protocol", "84").unwrap();
    old_info.set("qport", "5101").unwrap();
    old_info.set("challenge", &ch1.to_string()).unwrap();
    old_info.set("name", "OldClient").unwrap();
    old_info
        .set(ETGOLD_USERINFO_KEY, &native_etgold_userinfo())
        .unwrap();
    raw.send_to(&build_connect_packet(&old_info).unwrap(), addr)
        .unwrap();
    server.tick(50, now).unwrap();
    let (len, _) = raw
        .recv_with_timeout(&mut buf, Duration::from_secs(1))
        .unwrap()
        .expect("old version rejection");
    let oob = parse_oob_packet(&buf[..len], addr, 0).unwrap();
    assert!(matches!(
        oob,
        OobPacket::Print(ref s) if s.starts_with("[err_dialog]") && s.contains("9.0.0")
    ));
    assert_eq!(server.active_client_count(), 0);

    // Client meeting `etgold_min_version` + `NATIVE_PROTOCOL` connects with `EtGoldNative`.
    let t2 = now + CHALLENGE_MIN_INTERVAL;
    raw.send_to(&build_getchallenge(), addr).unwrap();
    server.tick(50, t2).unwrap();
    let (len, _) = raw
        .recv_with_timeout(&mut buf, Duration::from_secs(1))
        .unwrap()
        .expect("challenge 2");
    let ch2 = parse_challenge_response(&buf[..len]).unwrap().challenge;
    let mut ok_info = old_info;
    ok_info.set("challenge", &ch2.to_string()).unwrap();
    ok_info
        .set(
            ETGOLD_USERINFO_KEY,
            &format_etgold_userinfo(
                "9.0.0",
                EtGoldCapabilities::CLIENT_CAPABILITIES | EtGoldCapabilities::NATIVE_PROTOCOL,
            ),
        )
        .unwrap();
    raw.send_to(&build_connect_packet(&ok_info).unwrap(), addr)
        .unwrap();
    server.tick(50, t2).unwrap();
    let (len, _) = raw
        .recv_with_timeout(&mut buf, Duration::from_secs(1))
        .unwrap()
        .expect("connectResponse");
    assert_eq!(
        parse_oob_packet(&buf[..len], addr, 0).unwrap(),
        OobPacket::ConnectResponse
    );
    assert_eq!(
        server.state.clients[0].as_ref().unwrap().profile,
        ProtocolProfile::EtGoldNative
    );

    // Native -> Classic transition restores `EtLegacy` and clears `etgold_profile`.
    let classic = MapDescriptor::classic("oasis");
    server
        .load_map_with_world(&classic, Box::new(IbspCollisionWorld::empty()))
        .unwrap();
    assert_eq!(server.mode(), EtGoldServerMode::Classic);
    assert_eq!(
        server.state.build_systeminfo().get(ETGOLD_PROFILE_KEY),
        None
    );
    assert_eq!(
        server.state.clients[0].as_ref().unwrap().profile,
        ProtocolProfile::EtLegacy
    );
}

struct MockNativeInterestHost {
    tracked: Vec<TrackedEntity>,
    sounds: Vec<VehicleSoundEvent>,
    combat: Vec<HostCombatEvent>,
    observer_ps: PlayerState,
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
fn single_snapshot_demo_capture_map_clear_and_demo_cvars() {
    let mut server = DedicatedServer::bind(test_server_config()).expect("bind");
    let desc = MapDescriptor::classic("oasis");
    server
        .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
        .unwrap();

    let now = Instant::now();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 43000);
    let mut uinfo = InfoString::new();
    uinfo.set("name", "DemoPlayer").unwrap();
    let mut client = ServerClient::new_connected(0, addr, 6300, 900, uinfo, now);
    client.state = ClientSlotState::Active;
    client.pure_verified = true;
    server.state.set_client_slot(0, client);

    server.tick(50, now).unwrap();
    assert_eq!(server.demo_buffer().len(), 1);

    // `sv_demoRecord 0` pauses recording; `sv_demoMaxMiB` updates budget.
    let _ = server.execute_console_command("set sv_demoRecord 0; set sv_demoMaxMiB 16", now);
    assert!(!server.demo_buffer().is_enabled());
    assert_eq!(server.demo_buffer().max_bytes(), 16 * 1024 * 1024);
    server.tick(50, now + Duration::from_millis(50)).unwrap();
    assert_eq!(server.demo_buffer().len(), 1);

    // Map change clears the rolling demo buffer to prevent cross-map contamination.
    let desc2 = MapDescriptor::classic("goldrush");
    server
        .load_map_with_world(&desc2, Box::new(IbspCollisionWorld::empty()))
        .unwrap();
    assert!(server.demo_buffer().is_empty());
}

#[test]
fn o1_client_routing_cached_oob_replies_and_async_append_sync_flush() {
    let root = std::env::temp_dir().join(format!("etgold-server-p80-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let mut cfg = test_server_config();
    cfg.fs_homepath = root.clone();
    let mut server = DedicatedServer::bind(cfg).expect("bind");
    let desc = MapDescriptor::classic("oasis");
    server
        .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
        .unwrap();

    // O(1) client index + incremental active_client_count.
    let now = Instant::now();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 44000);
    let mut uinfo = InfoString::new();
    uinfo.set("name", "IndexedPlayer").unwrap();
    let mut client = ServerClient::new_connected(0, addr, 6400, 901, uinfo, now);
    client.state = ClientSlotState::Active;
    server.state.set_client_slot(0, client);
    assert_eq!(server.state.lookup_client_slot(addr, 6400), Some(0));
    assert_eq!(server.active_client_count(), 1);

    // Cached `getinfo` and `getstatus` replies stay <= MAX_PACKETLEN and refresh on change.
    let sock = UdpTransport::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        UdpTransportConfig::default(),
    )
    .unwrap();
    let srv_addr = server.local_addr();
    sock.send_to(&build_getstatus(Some("c1")), srv_addr)
        .unwrap();
    server.tick(50, now).unwrap();
    let mut buf = [0u8; 4096];
    let (len, _) = sock
        .recv_with_timeout(&mut buf, Duration::from_secs(1))
        .unwrap()
        .expect("statusResponse");
    assert!(len <= MAX_PACKETLEN);
    let status = parse_status_response(&buf[..len], srv_addr, 1).unwrap();
    assert_eq!(status.players.len(), 1);
    assert_eq!(status.players[0].name, "IndexedPlayer");

    // `FS_APPEND_SYNC` offloads to background thread and flushes cleanly on close/shutdown.
    let fh = server
        .state
        .fs_open_write("server_events.log", true, true)
        .expect("open async append");
    assert_eq!(server.state.fs_write(fh, b"line1\n"), 6);
    assert_eq!(server.state.fs_write(fh, b"line2\n"), 6);
    server.state.fs_close(fh);
    if let Some(writer) = server.state.async_log_writer.as_ref() {
        writer.flush_all();
    }
    let log_path = root.join("etmain/server_events.log");
    assert_eq!(fs::read_to_string(&log_path).unwrap(), "line1\nline2\n");

    // Dropping client clears O(1) index and decrements active count.
    assert!(server.drop_client_slot(0, "bye", now));
    assert_eq!(server.state.lookup_client_slot(addr, 6400), None);
    assert_eq!(server.active_client_count(), 0);

    server.shutdown(now);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn suspicion_clips_rcon_report_scaled_votekick_and_disconnect_cleanup() {
    let mut obs_ps = PlayerState::default();
    obs_ps.persistant[PERS_TEAM] = 1;
    let host = MockNativeInterestHost {
        tracked: Vec::new(),
        sounds: Vec::new(),
        combat: vec![
            HostCombatEvent {
                attacker: 0,
                victim: 1,
                hit: true,
                headshot: true,
                indirect: false,
                damage: 50,
                time_ms: 400,
            },
            HostCombatEvent {
                attacker: 0,
                victim: 1,
                hit: true,
                headshot: true,
                indirect: false,
                damage: 50,
                time_ms: 410,
            },
            HostCombatEvent {
                attacker: 0,
                victim: 1,
                hit: true,
                headshot: true,
                indirect: false,
                damage: 50,
                time_ms: 420,
            },
            HostCombatEvent {
                attacker: 0,
                victim: 1,
                hit: true,
                headshot: true,
                indirect: false,
                damage: 50,
                time_ms: 430,
            },
        ],
        observer_ps: obs_ps,
    };
    let mut server = DedicatedServer::bind_with_hosts(
        test_server_config(),
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
        Box::new(host),
    )
    .expect("bind");
    let desc = MapDescriptor::native_world("review_arena");
    server
        .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
        .unwrap();

    let now = Instant::now();
    for (slot, name) in [(0, "Suspect"), (1, "Reporter"), (2, "Admin")] {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 45000 + slot as u16);
        let mut uinfo = InfoString::new();
        uinfo.set("name", name).unwrap();
        uinfo
            .set(ETGOLD_USERINFO_KEY, &native_etgold_userinfo())
            .unwrap();
        let mut c = ServerClient::new_connected(slot, addr, 6500 + slot as u16, 910, uinfo, now);
        c.update_profile_for_mode(EtGoldServerMode::Native);
        c.state = ClientSlotState::Active;
        c.pure_verified = true;
        c.netchan.outgoing_sequence = 5; // simulate snapshots already sent
        server.state.set_client_slot(slot, c);
    }

    // Prime demo buffer and drain combat events (hidden-target hits trigger auto-flag + clip).
    server.tick(50, now).unwrap();
    assert!(server.suspicion().score(0) >= 45.0);
    let flagged = server.admin_review().flagged_players();
    assert_eq!(flagged.len(), 1);
    assert_eq!(flagged[0].client_num, 0);
    let clip_id = flagged[0].clip_ids[0];

    // RCON review commands.
    let list_out = server.execute_console_command("review", now);
    assert!(list_out.contains("Suspect"));
    let clip_out = server.execute_console_command(&format!("review_clip {clip_id}"), now);
    assert!(clip_out.contains(&format!("Clip #{clip_id}")));
    let spec_out = server.execute_console_command("spectate_flag 2 next", now);
    assert!(spec_out.contains("spectating flagged client 0"));
    assert_eq!(server.admin_review().spectate_target(2), Some(0));

    // Client `/report` command files an additional clip and note.
    server.execute_client_command(1, "report 0 snapping through walls", false, now);
    assert!(server.admin_review().clip_count() >= 2);

    // Client `/callvote kick` starts a suspicion-scaled vote targeting slot 0.
    server.execute_client_command(1, "callvote kick 0", false, now);
    assert_eq!(server.callvote().active_kick_target(), Some(0));

    // Disconnecting slot 0 clears suspicion, review entry, spectate target, and kick vote.
    assert!(server.drop_client_slot(0, "left", now));
    assert_eq!(server.suspicion().score(0), 0.0);
    assert!(server.admin_review().flagged_players().is_empty());
    assert_eq!(server.admin_review().spectate_target(2), None);
    assert!(!server.callvote().is_active());
    // Clips remain retained for post-disconnect admin review.
    assert!(server.admin_review().clip(clip_id).is_some());
}

#[test]
fn fingerprint_persistence_connect_matching_rcon_and_privacy_notice() {
    let root = std::env::temp_dir().join(format!("etgold-server-p82-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);

    let mut cfg = test_server_config();
    cfg.fs_homepath = root.clone();
    let mut server = DedicatedServer::bind(cfg.clone()).expect("bind");
    let desc = MapDescriptor::classic("oasis");
    server
        .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
        .unwrap();

    // Privacy disclosure notice is advertised in `sv_privacyNotice` serverinfo.
    assert_eq!(server.privacy_notice(), Some(PRIVACY_DISCLOSURE_NOTICE));
    assert_eq!(
        server.state.build_serverinfo().get("sv_privacyNotice"),
        Some(PRIVACY_DISCLOSURE_NOTICE)
    );

    // Connect a player so a passive fingerprint record is created, then ban via `fp_ban`.
    let sock = UdpTransport::bind(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        UdpTransportConfig::default(),
    )
    .unwrap();
    let srv_addr = server.local_addr();
    let now = Instant::now();
    let mut buf = [0u8; 4096];
    sock.send_to(&build_getchallenge(), srv_addr).unwrap();
    server.tick(50, now).unwrap();
    let (len, _) = sock
        .recv_with_timeout(&mut buf, Duration::from_secs(1))
        .unwrap()
        .expect("challenge");
    let ch = parse_challenge_response(&buf[..len]).unwrap().challenge;
    let mut uinfo = InfoString::new();
    uinfo.set("protocol", "84").unwrap();
    uinfo.set("qport", "7100").unwrap();
    uinfo.set("challenge", &ch.to_string()).unwrap();
    uinfo.set("name", "FpPlayerxxxxxxxxxxxx").unwrap();
    uinfo.set("cl_guid", "ABCDEF0123456789").unwrap();
    let pkt1 = build_connect_packet(&uinfo).unwrap();
    let pkt1_bucket = pkt1.len() / 16;
    sock.send_to(&pkt1, srv_addr).unwrap();
    server.tick(50, now).unwrap();
    let (len, _) = sock
        .recv_with_timeout(&mut buf, Duration::from_secs(1))
        .unwrap()
        .expect("connectResponse");
    assert_eq!(
        parse_oob_packet(&buf[..len], srv_addr, 0).unwrap(),
        OobPacket::ConnectResponse
    );

    let record_id = server.state.clients[0]
        .as_ref()
        .unwrap()
        .fingerprint_id
        .clone()
        .expect("fingerprint_id assigned");

    let ban_out = server.execute_console_command("fp_ban 0 7", now);
    assert!(ban_out.contains("Banned fingerprint"));
    let export_out =
        server.execute_console_command(&format!("fp_export {record_id} secret123 cheater"), now);
    assert!(export_out.contains("SharedBanEntry"));
    assert!(!export_out.contains("127.0.0.1"));

    let store_path = FingerprintStore::default_store_path(&root);
    server.flush_fingerprint_persistence();
    assert!(store_path.is_file(), "fp_ban must persist store to disk");
    server.shutdown(now);
    // Drain any Netchan disconnect datagram sent by `server.shutdown` before reusing `sock`.
    while sock.try_recv_from(&mut buf).unwrap().is_some() {}

    // Restarting a fresh server reloads the persisted ban and flags a matching reconnect.
    let mut server2 = DedicatedServer::bind(cfg).expect("bind 2");
    server2
        .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
        .unwrap();
    assert_eq!(
        server2
            .fingerprints()
            .active_bans(current_unix_epoch_secs())
            .len(),
        1
    );

    let t2 = now + Duration::from_secs(5);
    sock.send_to(&build_getchallenge(), server2.local_addr())
        .unwrap();
    server2.tick(50, t2).unwrap();
    let (len, _) = loop {
        let (len, from) = sock
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("challenge 2");
        if from == server2.local_addr() {
            break (len, from);
        }
    };
    let ch2 = parse_challenge_response(&buf[..len]).unwrap().challenge;
    uinfo.set("challenge", &ch2.to_string()).unwrap();
    // Keep the connect packet in the same 16-byte length bucket regardless of random challenge
    // decimal width so the JA3 handshake bucket is deterministic across test runs.
    let mut pkt2 = build_connect_packet(&uinfo).unwrap();
    if pkt2.len() / 16 != pkt1_bucket {
        for pad_len in 0..32 {
            let name = format!("FpPlayer{}", "x".repeat(pad_len));
            uinfo.set("name", &name).unwrap();
            let candidate = build_connect_packet(&uinfo).unwrap();
            if candidate.len() / 16 == pkt1_bucket {
                pkt2 = candidate;
                break;
            }
        }
    }
    assert_eq!(pkt2.len() / 16, pkt1_bucket);
    sock.send_to(&pkt2, server2.local_addr()).unwrap();
    server2.tick(50, t2).unwrap();
    // Default policy is flag-only (`sv_fingerprintAutoKick 0`): client connects AND is flagged.
    assert_eq!(server2.active_client_count(), 1);
    assert!(
        server2
            .admin_review()
            .flagged_players()
            .iter()
            .any(|e| e.client_num == 0),
        "reconnecting banned fingerprint must be flagged for admin review"
    );

    let unban_out = server2.execute_console_command(&format!("fp_unban {record_id}"), t2);
    assert!(unban_out.contains("Cleared ban"));
    let purge_out = server2.execute_console_command("fp_purge", t2);
    assert!(purge_out.contains("Purged"));

    server2.shutdown(t2);
    let _ = fs::remove_dir_all(&root);
}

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

fn client_queued_commands(client: &ServerClient) -> Vec<String> {
    (1..=client.reliable_sequence)
        .filter_map(|seq| {
            std::str::from_utf8(client.server_command_bytes(seq))
                .ok()
                .map(str::to_owned)
        })
        .collect()
}

fn make_active_native_client(slot: usize, name: &str, port: u16, now: Instant) -> ServerClient {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    let mut uinfo = InfoString::new();
    uinfo.set("name", name).unwrap();
    uinfo
        .set(ETGOLD_USERINFO_KEY, &native_etgold_userinfo())
        .unwrap();
    let mut client = ServerClient::new_connected(slot, addr, port, 1000 + slot as i32, uinfo, now);
    client.update_profile_for_mode(EtGoldServerMode::Native);
    client.state = ClientSlotState::Active;
    client.pure_verified = true;
    client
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

    // Select rally spawn for slot 0 and verify `territory_client_sync` carries `is_rally = 1`.
    server.execute_client_command(0, "setspawnpt rally", false, now);
    let sync_val = server
        .state
        .vm_ext_get_value("etgold_territory_client:0")
        .expect("territory client sync");
    assert!(sync_val.starts_with("1|1|1|"), "got {sync_val}");

    // Verify rally consumption before step 4's explosion at Axis HQ destroys colocated spawns.
    let initial_rally_spawns =
        server.territory_engine().unwrap().rally_points()[&0].remaining_spawns;
    server
        .state
        .cvar_set_description(TERRITORY_HOST_EVENT_KEY, "rally_consumed:0");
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
        .cvar_set_description(TERRITORY_HOST_EVENT_KEY, "pliers:2:3.0");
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
    server.state.cvar_set_description(
        TERRITORY_HOST_EVENT_KEY,
        &format!(
            "explosion:1:{:.1}:{:.1}:{:.1}:256.0:300",
            fs_origin.x, fs_origin.y, fs_origin.z
        ),
    );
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
fn server_state_cvar_modification_count_tracks_mutations_for_fast_path() {
    let mut server = DedicatedServer::bind(test_server_config()).expect("bind");
    let (handle, mod0, _, _, _) =
        server
            .state
            .cvar_register("g_fastpath_test", "10", CvarFlags::ARCHIVE.bits());
    assert_eq!(server.state.cvar_modification_count(handle), Some(mod0));
    assert_eq!(server.state.cvar_modification_count(0), None);
    assert_eq!(server.state.cvar_modification_count(-1), None);
    assert_eq!(server.state.cvar_modification_count(handle + 99), None);

    // Setting the same value does not bump modification_count.
    server.state.cvar_set("g_fastpath_test", "10");
    assert_eq!(server.state.cvar_modification_count(handle), Some(mod0));

    // Mutating the value bumps modification_count in lockstep with cvar_update.
    server.state.cvar_set("g_fastpath_test", "42");
    let mod1 = server.state.cvar_modification_count(handle).unwrap();
    assert_eq!(mod1, mod0 + 1);
    let (updated_mod, _, ival, sval) = server.state.cvar_update(handle).unwrap();
    assert_eq!(updated_mod, mod1);
    assert_eq!(ival, 42);
    assert_eq!(sval, "42");
}

#[test]
fn build_systeminfo_caches_discoverable_maps_and_coalesces_info_broadcasts() {
    let root = std::env::temp_dir().join(format!(
        "etgold-server-map-cache-test-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let maps_dir = root.join("etmain/maps");
    fs::create_dir_all(&maps_dir).unwrap();
    fs::write(maps_dir.join("oasis.bsp"), b"IBSP").unwrap();

    let mut cfg = test_server_config();
    cfg.fs_basepath = root.clone();
    cfg.fs_homepath = root.clone();
    cfg.advertise_etgold_info = true;
    let mut server = DedicatedServer::bind(cfg).expect("bind");

    let initial_recomps = server.state.discoverable_maps_cache.recomputations();
    let sys1 = server.state.build_systeminfo();
    let sys2 = server.state.build_systeminfo();
    assert_eq!(sys1.get(SV_ETGOLD_MAPS_KEY), sys2.get(SV_ETGOLD_MAPS_KEY));
    assert_eq!(
        server.state.discoverable_maps_cache.recomputations(),
        initial_recomps
    );

    // Coalescing defers repeated SERVERINFO/SYSTEMINFO broadcasts during GAME_INIT.
    server.state.info_broadcast_coalescer.begin_batch();
    let _ = server.state.cvar_register(
        "g_batch_info_a",
        "1",
        (CvarFlags::SERVERINFO | CvarFlags::SYSTEMINFO).bits(),
    );
    let _ = server
        .state
        .cvar_register("g_batch_info_b", "2", CvarFlags::SERVERINFO.bits());
    assert!(!server.state.get_configstring(0).contains("g_batch_info_a"));
    let pending = server.state.info_broadcast_coalescer.end_batch();
    assert_eq!(pending, CvarFlags::SERVERINFO | CvarFlags::SYSTEMINFO);
    server.state.flush_info_configstrings(pending);
    assert!(server.state.get_configstring(0).contains("g_batch_info_a"));
    assert!(server.state.get_configstring(0).contains("g_batch_info_b"));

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
fn fingerprint_maintenance_staggers_connects_and_caps_per_tick_with_cursor() {
    let mut cfg = test_server_config();
    cfg.max_clients = 8;
    let mut server = DedicatedServer::bind(cfg).expect("bind");
    let now = Instant::now();

    for slot in 0..5usize {
        let client = make_active_native_client(slot, &format!("P{slot}"), 47000 + slot as u16, now);
        let expected_eval = now + crate::client::FINGERPRINT_EVAL_STAGGER_STEP * (slot as u32);
        assert_eq!(client.last_fingerprint_eval_at, expected_eval);
        server.state.set_client_slot(slot, client);
    }

    // Advance well past 30s so all 5 slots are due simultaneously.
    let due_now = now + FINGERPRINT_EVAL_INTERVAL + Duration::from_secs(5);
    server.periodic_fingerprint_maintenance(due_now);
    let updated_t1 = (0..5usize)
        .filter(|&s| {
            server.state.clients[s]
                .as_ref()
                .is_some_and(|c| c.last_fingerprint_eval_at == due_now)
        })
        .count();
    assert_eq!(updated_t1, MAX_FINGERPRINT_EVALS_PER_TICK);

    // Next two ticks rotate the cursor across the remaining due clients.
    server.periodic_fingerprint_maintenance(due_now);
    let updated_t2 = (0..5usize)
        .filter(|&s| {
            server.state.clients[s]
                .as_ref()
                .is_some_and(|c| c.last_fingerprint_eval_at == due_now)
        })
        .count();
    assert_eq!(updated_t2, MAX_FINGERPRINT_EVALS_PER_TICK * 2);

    server.periodic_fingerprint_maintenance(due_now);
    let updated_t3 = (0..5usize)
        .filter(|&s| {
            server.state.clients[s]
                .as_ref()
                .is_some_and(|c| c.last_fingerprint_eval_at == due_now)
        })
        .count();
    assert_eq!(updated_t3, 5);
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
        NavTile,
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
                verts: vec![0, 1, 2, 3],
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
fn default_etgold_client_userinfo_connects_to_native_server() {
    let mut cfg = test_server_config();
    cfg.max_clients = 128;
    let mut server = DedicatedServer::bind(cfg).expect("bind server");
    let native_desc = MapDescriptor::native_world("ironvalley");
    server
        .load_map_with_world(&native_desc, Box::new(IbspCollisionWorld::empty()))
        .expect("load native map");
    assert_eq!(server.mode(), EtGoldServerMode::Native);

    // Build client config through the exact `sync_userinfo_cvars` -> `NetClientConfig::from_cvars`
    // path used by `etgold-client` without manually injecting capability bits.
    let mut client_cvars = CvarRegistry::new();
    etgold_net::sync_userinfo_cvars(&mut client_cvars);
    let client_cfg = NetClientConfig::from_cvars(&client_cvars);
    let mut client = NetClient::bind_ephemeral(client_cfg).expect("bind client");
    client.connect(server.local_addr()).expect("connect");

    let mut now = Instant::now();
    for _ in 0..25 {
        now += Duration::from_millis(50);
        server.tick(50, now).expect("server tick");
        let _ = client.poll();
        if client.state() >= ConnectionState::Primed {
            break;
        }
    }

    assert!(
        client.state() >= ConnectionState::Primed,
        "default etgold-client userinfo should be admitted on Native server, got {:?}",
        client.state()
    );
    assert_eq!(server.active_client_count(), 1);
    assert_eq!(
        server.state.clients[0].as_ref().unwrap().profile,
        ProtocolProfile::EtGoldNative
    );
}

#[test]
fn initial_cvars_deduplicate_required_message_warning_and_preserve_egw_rotation() {
    let root = std::env::temp_dir().join(format!(
        "etgold-server-initial-cvars-gating-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let maps_dir = root.join("etmain/maps");
    fs::create_dir_all(&maps_dir).unwrap();
    fs::write(maps_dir.join("ironvalley.egw"), b"egw_version 1\n").unwrap();

    let mut cfg = test_server_config();
    cfg.fs_basepath = root.clone();
    cfg.fs_homepath = root.clone();
    cfg.etgold_required_message_override = Some("bad \u{2014} em-dash".to_owned());
    cfg.set_initial_cvar("sv_etgoldRequiredMessage", "bad \u{2014} em-dash", 0);
    cfg.map_rotation = vec![
        MapDescriptor::classic("ironvalley"),
        MapDescriptor::classic("oasis"),
    ];
    cfg.set_initial_cvar("sv_mapRotation", "ironvalley oasis", 0);

    let mut server = DedicatedServer::bind(cfg).expect("bind");
    assert_eq!(
        server.etgold_required_message(),
        DEFAULT_ETGOLD_REQUIRED_MESSAGE
    );
    assert_eq!(
        server.cvars().get_str("sv_etgoldRequiredMessage"),
        Some(DEFAULT_ETGOLD_REQUIRED_MESSAGE)
    );
    assert_eq!(server.mode(), EtGoldServerMode::Native);
    assert_eq!(server.startup_warnings().len(), 2);

    // Runtime overrides also validate, reset rejected cvar text to default, and detect `.egw`
    // maps in `sv_mapRotation` (e.g. when configured via `+exec server.cfg`).
    let now = Instant::now();
    let _ = server.execute_console_command(
        "set sv_etgoldRequiredMessage \"still \u{2014} invalid\"",
        now,
    );
    assert_eq!(
        server.etgold_required_message(),
        DEFAULT_ETGOLD_REQUIRED_MESSAGE
    );
    assert_eq!(
        server.cvars().get_str("sv_etgoldRequiredMessage"),
        Some(DEFAULT_ETGOLD_REQUIRED_MESSAGE)
    );

    let _ = server.execute_console_command("set sv_mapRotation \"oasis ironvalley\"", now);
    assert_eq!(server.state.config.map_rotation.len(), 2);
    assert_eq!(
        server.state.config.map_rotation[0].required_mode(),
        EtGoldServerMode::Classic
    );
    assert_eq!(
        server.state.config.map_rotation[1].required_mode(),
        EtGoldServerMode::Native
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

#[test]
fn qagame_cvar_set_updates_game_rom_cvars_and_serverinfo_noupdate() {
    let mut server = DedicatedServer::bind_with_game(
        test_server_config(),
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
    )
    .expect("bind");
    let desc = MapDescriptor::classic("oasis");
    server
        .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
        .expect("load map");

    server.state.cvar_register(
        "omnibot_playing",
        "0",
        (CvarFlags::SERVERINFO_NOUPDATE | CvarFlags::ROM).bits(),
    );
    server
        .state
        .cvar_register("g_restarted", "0", CvarFlags::ROM.bits());

    server.state.cvar_set("omnibot_playing", "5");
    server.state.cvar_set("g_restarted", "1");
    // Core engine-owned `ROM` and `INIT` cvars must stay protected from game-module writes.
    server.state.cvar_set("mapname", "spoofed_map");
    server.state.cvar_set("fs_game", "spoofed_mod");

    assert_eq!(server.state.cvar_string("omnibot_playing"), "5");
    assert_eq!(server.state.cvar_string("g_restarted"), "1");
    assert_eq!(server.state.cvar_string("mapname"), "oasis");
    assert_ne!(server.state.cvar_string("fs_game"), "spoofed_mod");

    let info = server.state.build_serverinfo();
    assert_eq!(info.get("omnibot_playing"), Some("5"));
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

fn connect_native_client_with_guid(
    server: &mut DedicatedServer,
    name: &str,
    guid: &str,
    now: &mut Instant,
) -> (NetClient, i32) {
    let mut client_cfg = NetClientConfig::default();
    client_cfg.userinfo.set("name", name).unwrap();
    client_cfg.userinfo.set("cl_guid", guid).unwrap();
    client_cfg
        .userinfo
        .set(ETGOLD_USERINFO_KEY, &native_etgold_userinfo())
        .unwrap();
    let mut client = NetClient::bind_ephemeral(client_cfg).expect("bind client");
    client.connect(server.local_addr()).expect("connect");

    let mut got_snapshot = false;
    let mut active = false;
    for step in 0i32..40 {
        *now += Duration::from_millis(50);
        server.tick(50, *now).expect("server tick");
        for ev in client.poll().expect("client poll") {
            if let ClientEvent::Snapshot(snap) = ev
                && snap.valid
            {
                got_snapshot = true;
            }
        }
        let server_active = usize::try_from(client.client_num())
            .ok()
            .and_then(|s| server.state.clients.get(s))
            .and_then(Option::as_ref)
            .is_some_and(|c| c.state == ClientSlotState::Active);
        if got_snapshot && server_active {
            active = true;
            break;
        }
        if client.state() >= ConnectionState::Primed {
            let cmd = UserCmd {
                server_time: server.state.level_time_ms.saturating_add((step + 1) * 50),
                ..Default::default()
            };
            client.push_usercmd(cmd);
            let _ = client.send_packet(false);
        }
    }
    assert!(active, "native client '{name}' should reach Active state");
    let slot = client.client_num();
    (client, slot)
}

#[test]
fn builtin_xpsave_persists_and_expires_after_24h_disconnected() {
    let root = std::env::temp_dir().join(format!(
        "etgold_server_xpsave_e2e_{}_{}",
        std::process::id(),
        current_unix_epoch_secs()
    ));
    let _ = fs::remove_dir_all(&root);

    let mut cfg = test_server_config();
    cfg.fs_homepath = root.clone();
    cfg.max_clients = 16;
    let mut server = DedicatedServer::bind_with_hosts(
        cfg.clone(),
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
        Box::new(NativeVehicleGameHost::new()),
    )
    .expect("bind");
    let native_desc = MapDescriptor::native_world("ironvalley");
    server
        .load_map_with_world(&native_desc, Box::new(IbspCollisionWorld::empty()))
        .expect("load native");

    // Default cvars: built-in XP save enabled with 24h (86400s) disconnect expiry.
    assert_eq!(server.cvars().get_i32("sv_xpSave"), Some(1));
    assert_eq!(server.cvars().get_str("sv_xpSaveMaxAge"), Some("86400"));
    assert_eq!(server.xpsave().expiry_secs(), DEFAULT_XPSAVE_EXPIRY_SECS);

    let mut now = Instant::now();
    let guid = "101C78A2CF5FAAFA3B38855362F6F579";
    let (mut client1, slot1) = connect_native_client_with_guid(&mut server, "Hero", guid, &mut now);

    // Join Axis so XP can be awarded (spectators don't accrue XP).
    server.execute_client_command(slot1 as usize, "team r 2", false, now);
    now += Duration::from_millis(50);
    server.tick(50, now).unwrap();

    // Award 65 XP across Battle Sense (0) and Engineering (1).
    server
        .hosts
        .active_mut()
        .award_xp(slot1, 0, 25.0, "combat", &mut server.state);
    server
        .hosts
        .active_mut()
        .award_xp(slot1, 1, 40.0, "objective", &mut server.state);
    assert_eq!(
        server.hosts.active().client_skill_xp(slot1),
        Some([25.0, 40.0, 0.0, 0.0, 0.0, 0.0, 0.0])
    );

    // Connected player keeps XP across `map_restart` (never expires while connected).
    let restart_out = server.execute_console_command("map_restart 0", now);
    assert!(restart_out.contains("Map restarted"), "got: {restart_out}");
    assert_eq!(
        server.hosts.active().client_skill_xp(slot1),
        Some([25.0, 40.0, 0.0, 0.0, 0.0, 0.0, 0.0])
    );
    assert!(server.xpsave().is_connected(guid));

    // Disconnect saves XP and marks GUID offline; reconnecting within 24h restores it.
    let _ = client1.disconnect();
    server.drop_client_slot(slot1 as usize, "disconnected", now);
    assert!(!server.xpsave().is_connected(guid));
    assert_eq!(server.xpsave().get(guid).map(|r| r.total_xp()), Some(65));

    // Server shutdown flushes `etgold-xpsave.dat` atomically to `fs_homepath`.
    let store_path = XpSaveStore::default_store_path(&root);
    server.shutdown(now);
    assert!(
        store_path.is_file(),
        "etgold-xpsave.dat must be persisted on shutdown"
    );

    // Fresh server instance reloads `etgold-xpsave.dat` and restores XP on reconnect.
    let mut server2 = DedicatedServer::bind_with_hosts(
        cfg,
        Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
        Box::new(NativeVehicleGameHost::new()),
    )
    .expect("bind 2");
    server2
        .load_map_with_world(&native_desc, Box::new(IbspCollisionWorld::empty()))
        .expect("load native 2");
    assert_eq!(server2.xpsave().get(guid).map(|r| r.total_xp()), Some(65));

    let (mut client2, slot2) =
        connect_native_client_with_guid(&mut server2, "Hero", guid, &mut now);
    assert_eq!(
        server2.hosts.active().client_skill_xp(slot2),
        Some([25.0, 40.0, 0.0, 0.0, 0.0, 0.0, 0.0])
    );
    let ps = server2.hosts.active().client_player_state(slot2);
    assert_eq!(ps.persistant[0], 65, "PERS_SCORE reflects restored XP");
    assert_eq!(ps.stats[5], 65, "STAT_XP reflects restored XP");

    // `xpsave_list` reports the online player and their XP.
    let list_out = server2.execute_console_command("xpsave_list", now);
    assert!(list_out.contains(guid), "got: {list_out}");
    assert!(list_out.contains("xp=65"), "got: {list_out}");
    assert!(list_out.contains("online"), "got: {list_out}");

    // Disconnect and simulate 24h elapsed offline -> reconnecting player starts at 0 XP.
    let _ = client2.disconnect();
    server2.drop_client_slot(slot2 as usize, "disconnected", now);
    let expired_ts = current_unix_epoch_secs().saturating_sub(DEFAULT_XPSAVE_EXPIRY_SECS + 5);
    server2.xpsave_mut().upsert(
        guid,
        "Hero",
        [25.0, 40.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        expired_ts,
    );

    let (_client3, slot3) = connect_native_client_with_guid(&mut server2, "Hero", guid, &mut now);
    assert_eq!(
        server2.hosts.active().client_skill_xp(slot3),
        Some([0.0; 7]),
        "XP must expire after 24 hours disconnected"
    );
    assert!(server2.xpsave().get(guid).is_none());

    // Bots never create XP save records.
    let _ = server2.execute_console_command("addbot axis engineer BotNoSave", now);
    assert_eq!(server2.xpsave().len(), 0);

    // `xpsave_reset` clears both active and stored XP.
    server2.execute_client_command(slot3 as usize, "team r 2", false, now);
    now += Duration::from_millis(50);
    server2.tick(50, now).unwrap();
    server2
        .hosts
        .active_mut()
        .award_xp(slot3, 0, 50.0, "combat", &mut server2.state);
    server2.xpsave_checkpoint_all_live_clients();
    assert_eq!(server2.xpsave().get(guid).map(|r| r.total_xp()), Some(50));

    let reset_out = server2.execute_console_command("xpsave_reset all", now);
    assert!(reset_out.contains("Reset all saved XP"), "got: {reset_out}");
    assert!(server2.xpsave().is_empty());
    assert_eq!(
        server2.hosts.active().client_skill_xp(slot3),
        Some([0.0; 7])
    );

    server2.shutdown(now);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn server_punkbuster_enforces_cl_punkbuster_routes_oob_and_reports_stats() {
    let mut cfg = test_server_config();
    cfg.sv_punkbuster = true;
    let mut server = DedicatedServer::bind(cfg).expect("bind server");
    server
        .load_map_with_world(
            &MapDescriptor::classic("oasis"),
            Box::new(IbspCollisionWorld::empty()),
        )
        .expect("load map");

    let now = Instant::now();
    // 1. `getinfo` advertises `punkbuster = 1`.
    let probe = UdpTransport::bind(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        UdpTransportConfig::default(),
    )
    .unwrap();
    probe
        .send_to(
            &etgold_net::build_getinfo(Some("pbtest")),
            server.local_addr(),
        )
        .unwrap();
    server.tick(50, now).unwrap();
    let mut buf = vec![0u8; MAX_MSGLEN];
    let mut n = 0usize;
    for _ in 0..20 {
        if let Ok(Some((len, _))) = probe.try_recv_from(&mut buf) {
            n = len;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(n > 0, "expected infoResponse");
    let info = etgold_net::parse_info_response(&buf[..n], server.local_addr(), 1).unwrap();
    assert!(info.punkbuster);

    // 2. Incoming `PB_S` OOB packet is routed to `pb_host`.
    let pb_dgram = etgold_net::build_pb_oob_packet(b'S', b"pb-ping").unwrap();
    probe.send_to(&pb_dgram, server.local_addr()).unwrap();
    server.tick(50, now + Duration::from_millis(50)).unwrap();
    assert_eq!(server.pb_host.received_packet_count(), 1);

    // 3. `G_PB_STAT_REPORT` emitted through GameEngineBridge drains into `pb_host`.
    server.state.pb_stat_report(0, "weapons", "mp40=10");
    server.tick(50, now + Duration::from_millis(100)).unwrap();
    assert_eq!(server.pb_host.stat_reports().len(), 1);
    assert_eq!(server.pb_host.stat_reports()[0].category, "weapons");

    // 4. Console command `pb_sv_status` reports enabled + counters; `pb_sv_disable` toggles off.
    let status = server.execute_console_command("pb_sv_status", now);
    assert!(status.contains("ENABLED"), "got: {status}");
    assert!(status.contains("oob_packets: 1"), "got: {status}");
    assert!(status.contains("stat_reports: 1"), "got: {status}");

    // 5. Client with `cl_punkbuster 0` is rejected when `sv_punkbuster 1`.
    let mut rejected_cfg = NetClientConfig::default();
    rejected_cfg.set_punkbuster(false);
    let mut client_no_pb = NetClient::bind_ephemeral(rejected_cfg).unwrap();
    client_no_pb.connect(server.local_addr()).unwrap();
    let mut t = now + Duration::from_millis(150);
    let mut saw_pb_reject = false;
    for _ in 0..15 {
        t += Duration::from_millis(50);
        server.tick(50, t).unwrap();
        if let Ok(events) = client_no_pb.poll() {
            for ev in events {
                match ev {
                    etgold_net::ClientEvent::Disconnected(Some(message))
                    | etgold_net::ClientEvent::Print { message, .. }
                        if message.contains("PunkBuster must be enabled") =>
                    {
                        saw_pb_reject = true;
                    }
                    _ => {}
                }
            }
        }
        if saw_pb_reject {
            break;
        }
    }
    assert!(
        saw_pb_reject,
        "client without cl_punkbuster 1 must be rejected when sv_punkbuster 1"
    );

    // 6. NativeGameHost cleanly rejects a 32-bit x86 qagame binary on 64-bit hosts.
    if crate::game_abi::BinaryArch::X86_32.requires_32bit_bridge() {
        let fake_so =
            std::env::temp_dir().join(format!("etgold_fake_qagame_i386_{}.so", std::process::id()));
        let mut elf32 = vec![0u8; 64];
        elf32[0..4].copy_from_slice(b"\x7fELF");
        elf32[4] = 1;
        elf32[5] = 1;
        elf32[18..20].copy_from_slice(&3u16.to_le_bytes());
        fs::write(&fake_so, &elf32).unwrap();
        let err = crate::game_abi::NativeGameHost::load(&fake_so)
            .err()
            .expect("32-bit qagame must fail cleanly on 64-bit host");
        assert!(
            err.to_string().contains("32-bit qagame bridge"),
            "unexpected error: {err}"
        );
        let _ = fs::remove_file(&fake_so);
    }

    server.shutdown(t);
}

#[test]
fn server_punkbuster_admits_client_with_cl_punkbuster_and_valid_guid_and_preserves_mod_userinfo() {
    let mut cfg = test_server_config();
    cfg.sv_punkbuster = true;
    cfg.fs_game = "silent".to_owned();
    cfg.set_initial_cvar("g_misc", "32", CvarFlags::SERVERINFO.bits());
    let mut server = DedicatedServer::bind(cfg).expect("bind server");
    server
        .load_map_with_world(
            &MapDescriptor::classic("oasis"),
            Box::new(IbspCollisionWorld::empty()),
        )
        .expect("load map");

    // 1. Client with `cl_punkbuster 1` and valid `cl_guid` + `sil_guid` connects cleanly.
    let tmp_home =
        std::env::temp_dir().join(format!("etgold_pb_silent_loopback_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_home);
    let mut client_cvars = CvarRegistry::new();
    etgold_net::ensure_cl_guid(&mut client_cvars, &tmp_home).expect("cl_guid");
    let sil_guid = etgold_net::load_or_generate_silent_guid(&tmp_home).expect("sil_guid");
    etgold_net::register_mod_guid(&mut client_cvars, etgold_net::SIL_GUID_CVAR, &sil_guid)
        .expect("register sil_guid");
    client_cvars
        .register("cl_punkbuster", "1", CvarFlags::USERINFO)
        .unwrap();

    let client_cfg = NetClientConfig::from_cvars(&client_cvars);
    assert!(client_cfg.punkbuster_enabled());
    assert_eq!(
        client_cfg.userinfo.get(etgold_net::SIL_GUID_CVAR),
        Some(sil_guid.as_str())
    );

    let mut client = NetClient::bind_ephemeral(client_cfg).expect("bind client");
    client.connect(server.local_addr()).expect("connect");

    let mut now = Instant::now();
    let mut gamestate = None;
    for _ in 0..30 {
        now += Duration::from_millis(50);
        server.tick(50, now).expect("server tick");
        if let Ok(events) = client.poll() {
            for ev in events {
                if let etgold_net::ClientEvent::Gamestate(gs) = ev {
                    gamestate = Some(gs);
                }
            }
        }
        if gamestate.is_some() {
            break;
        }
    }

    let gs = gamestate.expect("client with cl_punkbuster=1 + valid cl_guid must receive gamestate");
    assert_eq!(server.active_client_count(), 1);
    assert_eq!(
        server.state.clients[0]
            .as_ref()
            .unwrap()
            .userinfo
            .get(etgold_net::SIL_GUID_CVAR),
        Some(sil_guid.as_str())
    );
    let sysinfo =
        etgold_cvar::InfoString::parse(gs.configstrings.get(&1).map_or("", String::as_str));
    assert_eq!(sysinfo.get("fs_game"), Some("silent"));
    let srvinfo =
        etgold_cvar::InfoString::parse(gs.configstrings.get(&0).map_or("", String::as_str));
    assert_eq!(srvinfo.get("sv_punkbuster"), Some("1"));
    assert_eq!(srvinfo.get("g_misc"), Some("32"));

    // 2. Client with `cl_punkbuster 1` but `cl_guid = "unknown"` is rejected under strict PB.
    let mut bad_guid_cfg = NetClientConfig::default();
    bad_guid_cfg.set_punkbuster(true);
    let _ = bad_guid_cfg.userinfo.set("cl_guid", "unknown");
    let mut bad_client = NetClient::bind_ephemeral(bad_guid_cfg).unwrap();
    bad_client.connect(server.local_addr()).unwrap();
    let mut rejected = false;
    for _ in 0..15 {
        now += Duration::from_millis(50);
        server.tick(50, now).unwrap();
        if let Ok(events) = bad_client.poll() {
            for ev in events {
                if let etgold_net::ClientEvent::Disconnected(Some(msg)) = ev
                    && msg.contains("cl_guid")
                {
                    rejected = true;
                }
            }
        }
        if rejected {
            break;
        }
    }
    assert!(
        rejected,
        "missing/unknown cl_guid must be rejected when sv_punkbuster=1"
    );

    server.shutdown(now);
    let _ = fs::remove_dir_all(&tmp_home);
}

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

    // 1. In-place `map_restart` preserves roster and `P` / `omnibot_playing`.
    now += Duration::from_millis(50);
    server
        .perform_map_restart(now)
        .expect("map_restart on classic");
    assert_four_balanced_bots(&server, "after map_restart");

    // 2. Classic -> Classic map rotation preserves roster and serverinfo.
    let goldrush = MapDescriptor::classic("goldrush");
    server
        .load_map_with_world(&goldrush, Box::new(IbspCollisionWorld::empty()))
        .expect("rotate to goldrush");
    assert_eq!(server.mode(), EtGoldServerMode::Classic);
    assert_four_balanced_bots(&server, "after Classic->Classic rotation");

    // 3. Classic -> Native -> Classic transitions preserve roster under `bot_engine native`.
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
