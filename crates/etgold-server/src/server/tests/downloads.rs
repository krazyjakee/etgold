use etgold_net::MAX_RELIABLE_COMMANDS;

use super::*;
use crate::pure::{MAX_DOWNLOAD_WINDOW, PureManifest};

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

fn download_manifest(pk3_path: std::path::PathBuf) -> PureManifest {
    let pak = etgold_vfs::PakInfo {
        name: "custom".to_owned(),
        game_dir: "etmain".to_owned(),
        path: pk3_path,
        checksum: 123,
        pure_checksum: 456,
        entry_count: 1,
    };
    PureManifest::from_paks(77, vec![pak.clone()], vec![pak])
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
    server.state.pure_manifest = download_manifest(pk3_path);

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
    server.state.pure_manifest = download_manifest(pk3_path);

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
