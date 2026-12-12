use super::*;
use crate::fingerprint::{FingerprintStore, PRIVACY_DISCLOSURE_NOTICE};
use crate::server::io_helpers::current_unix_epoch_secs;
use crate::timing::CommandTimingVerdict;
use crate::xpsave::{DEFAULT_XPSAVE_EXPIRY_SECS, XpSaveStore};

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
