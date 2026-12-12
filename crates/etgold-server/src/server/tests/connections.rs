use etgold_net::{ETGOLD_PROFILE_KEY, ProtocolProfile, ServerPrint};

use super::*;
use crate::challenge::CHALLENGE_MIN_INTERVAL;
use crate::config::CLASSIC_MAX_GENTITIES;
use crate::server::engine_bridge::ServerState;
use crate::server::io_helpers::server_version_string;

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
