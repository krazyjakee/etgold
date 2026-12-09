use etgold_cvar::CvarRegistry;

use crate::clock::SNAPFLAG_NOT_ACTIVE;
use crate::msg::{MsgReader, msg_hash_key};
use crate::netchan::{NetSource, netchan_decode, netchan_encode_from_header};
use crate::oob::{OobPacket, build_oob_print};
use crate::protocol::{
    ClcOp, MAX_PACKET_USERCMDS, PACKET_MASK, PlayerState, ProtocolProfile, SvcOp,
    write_delta_usercmd_key,
};
use crate::snapshot::{DownloadMessage, Snapshot, write_gamestate};
use crate::transport::UdpTransportConfig;

use super::*;

mod peer_trust;

/// Independent socket-less `clc_move` / `clc_moveNoDelta` message builder, the reference the
/// client's own packets are checked against.
#[allow(clippy::too_many_arguments)]
fn build_move_message(
    server_id: i32,
    message_acknowledge: i32,
    server_command_sequence: i32,
    checksum_feed: i32,
    last_server_command: impl AsRef<[u8]>,
    reliable_commands: &[(i32, &str)],
    usercmds: &[UserCmd],
    no_delta: bool,
    profile: ProtocolProfile,
) -> Result<Vec<u8>, NetError> {
    let mut writer = MsgWriter::new(MAX_MSGLEN);
    writer.set_bitstream();
    writer.set_strip_high_ascii(profile.strip_high_ascii());

    writer.write_long(server_id)?;
    writer.write_long(message_acknowledge)?;
    writer.write_long(server_command_sequence)?;

    for &(seq, cmd) in reliable_commands {
        writer.write_byte(ClcOp::ClientCommand as u8)?;
        writer.write_long(seq)?;
        writer.write_string(cmd)?;
    }

    if !usercmds.is_empty() {
        let count = usercmds.len().min(MAX_PACKET_USERCMDS);
        writer.write_byte(if no_delta {
            ClcOp::MoveNoDelta as u8
        } else {
            ClcOp::Move as u8
        })?;
        writer.write_byte(count as u8)?;

        let key = checksum_feed
            ^ message_acknowledge
            ^ msg_hash_key(last_server_command, 32, profile.strip_high_ascii());
        let mut prev = UserCmd::default();
        for &cmd in &usercmds[..count] {
            write_delta_usercmd_key(&mut writer, key, &prev, &cmd)?;
            prev = cmd;
        }
    }

    writer.write_byte(ClcOp::Eof as u8)?;
    Ok(writer.into_bytes())
}

fn test_client() -> NetClient {
    NetClient::bind_ephemeral(NetClientConfig::default()).expect("bind ephemeral UDP socket")
}

#[test]
fn bcs_sequence_yields_single_configstring_update() {
    let mut client = test_client();
    client.latest_gamestate = Some(Gamestate::default());
    let mut events = Vec::new();
    assert!(client.execute_server_command(1, r#"bcs0 0 "\mapname\oasis""#, &mut events));
    assert!(client.execute_server_command(2, r#"bcs1 0 "\sv_hostname\Big""#, &mut events));
    assert!(client.execute_server_command(3, r#"bcs2 0 " Server""#, &mut events));

    assert_eq!(events.len(), 1);
    let ClientEvent::ServerCommand { sequence, command } = &events[0] else {
        panic!("expected a single ServerCommand event, got {events:?}");
    };
    assert_eq!(*sequence, 3);
    assert_eq!(command, r#"cs 0 "\mapname\oasis\sv_hostname\Big Server""#);
    assert_eq!(
        client
            .gamestate()
            .and_then(|gs| gs.configstrings.get(&0))
            .map(String::as_str),
        Some(r"\mapname\oasis\sv_hostname\Big Server")
    );
}

#[test]
fn map_restart_clears_queued_usercmds_but_keeps_cmd_number() {
    let mut client = test_client();
    for t in 1..=5 {
        client.push_usercmd(UserCmd {
            server_time: t * 50,
            ..UserCmd::default()
        });
    }
    let mut events = Vec::new();
    assert!(client.execute_server_command(1, "map_restart 0", &mut events));
    assert_eq!(client.cmd_number, 5);
    assert!(client.usercmds.iter().all(|c| *c == UserCmd::default()));
    assert!(matches!(
        &events[..],
        [ClientEvent::ServerCommand { command, .. }] if command == "map_restart 0"
    ));
}

#[test]
fn comment_commands_are_not_forwarded() {
    let mut client = test_client();
    let mut events = Vec::new();
    assert!(client.execute_server_command(1, "//auth-srv challenge 123", &mut events));
    assert!(events.is_empty());
    // ...but `//auth-srv` reaches the auth handler, once.
    assert!(client.execute_server_command(1, "//auth-srv challenge 123", &mut events));
    assert!(client.execute_server_command(2, "//other 1", &mut events));
    assert_eq!(
        client.take_auth_commands(),
        vec!["auth-srv challenge 123".to_owned()]
    );
    assert!(client.take_auth_commands().is_empty());
}

#[test]
fn userinfo_changes_queue_a_reliable_userinfo_command() {
    let mut client = test_client();
    let mut info = client.config().userinfo.clone();
    info.set("name", "Renamed").unwrap();
    // Disconnected: stored for the next `connect` only.
    assert!(client.update_userinfo(info.clone()).unwrap());
    assert_eq!(client.reliable_sequence, 0);

    client.state = ConnectionState::Active;
    assert!(!client.update_userinfo(info.clone()).unwrap(), "unchanged");
    info.set("name", "Renamed^1Again").unwrap();
    assert!(client.update_userinfo(info.clone()).unwrap());
    assert_eq!(client.reliable_sequence, 1);
    assert_eq!(
        client.reliable_commands[1],
        format!("userinfo \"{}\"", info.to_wire_string())
    );
    assert!(client.reliable_commands[1].contains(r"\name\Renamed^1Again"));
}

#[test]
fn demo_recording_waits_for_uncompressed_snapshot_and_frames_messages() {
    use crate::demo::read_demo_messages;
    use crate::snapshot::ServerEvent;

    let mut client = test_client();
    let path = std::env::temp_dir()
        .join(format!("etgold-netclient-demo-{}", std::process::id()))
        .join("demos/test.dm_84");
    assert!(
        client.start_demo_recording(&path, "test").is_err(),
        "not in a level"
    );

    let mut gs = Gamestate::default();
    gs.configstrings.insert(0, r"\mapname\oasis".to_owned());
    client.latest_gamestate = Some(gs);
    client.state = ConnectionState::Active;
    client.server_message_sequence = 50;
    client.server_command_sequence = 7;
    client.start_demo_recording(&path, "test").unwrap();
    assert!(client.start_demo_recording(&path, "again").is_err());
    assert!(
        client
            .demo_status()
            .is_some_and(|s| s.waiting && s.name == "test")
    );

    let delta = ServerEvent::Snapshot(Snapshot {
        delta_num: 49,
        valid: true,
        ..Snapshot::default()
    });
    let full = ServerEvent::Snapshot(Snapshot {
        delta_num: -1,
        valid: true,
        ..Snapshot::default()
    });
    client.record_demo_message(51, &[1, 2, 3], std::slice::from_ref(&delta));
    // A map change before the first uncompressed snapshot is kept.
    let new_map = ServerEvent::Gamestate(Gamestate::default());
    client.record_demo_message(52, &[9], std::slice::from_ref(&new_map));
    assert!(client.demo_status().is_some_and(|s| s.waiting));
    client.record_demo_message(53, &[1, 2, 3], std::slice::from_ref(&delta));
    client.record_demo_message(54, &[4, 5], std::slice::from_ref(&full));
    client.record_demo_message(55, &[6], std::slice::from_ref(&delta));
    assert!(client.demo_status().is_some_and(|s| !s.waiting));

    // Disconnecting finishes the file.
    client.disconnect().unwrap();
    assert!(client.demo_status().is_none());
    let records = read_demo_messages(&std::fs::read(&path).unwrap());
    assert_eq!(records.len(), 4);
    assert_eq!(
        records[0].0, 49,
        "header is stamped serverMessageSequence - 1"
    );
    assert_eq!(records[1], (52, vec![9]));
    assert_eq!(records[2], (54, vec![4, 5]));
    assert_eq!(records[3], (55, vec![6]));
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[bytes.len() - 8..], &[0xff; 8]);
    let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
}

#[test]
fn cycled_out_reliable_command_drops_connection() {
    let mut client = test_client();
    let mut events = Vec::new();
    assert!(client.execute_server_command(1, "print \"a\"", &mut events));
    let lost = 2 + MAX_RELIABLE_COMMANDS as i32;
    assert!(!client.execute_server_command(lost, "print \"b\"", &mut events));
    assert!(matches!(
        events.last(),
        Some(ClientEvent::Disconnected(Some(reason)))
            if reason == crate::server_cmd::ERR_RELIABLE_CYCLED_OUT
    ));
    assert_eq!(client.state(), ConnectionState::Disconnected);
}

fn loopback_server() -> UdpTransport {
    UdpTransport::bind(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        UdpTransportConfig::default(),
    )
    .unwrap()
}

fn loopback_client(config: NetClientConfig) -> NetClient {
    NetClient::new(SocketAddr::from(([127, 0, 0, 1], 0)), config).unwrap()
}

fn recv(server: &UdpTransport) -> Option<(Vec<u8>, SocketAddr)> {
    let mut buf = vec![0u8; MAX_MSGLEN];
    server
        .recv_with_timeout(&mut buf, Duration::from_millis(500))
        .unwrap()
        .map(|(n, from)| (buf[..n].to_vec(), from))
}

fn silent(sock: &UdpTransport) -> bool {
    let mut buf = vec![0u8; MAX_MSGLEN];
    let wait = Duration::from_millis(100);
    sock.recv_with_timeout(&mut buf, wait).unwrap().is_none()
}

fn poll_until(
    client: &mut NetClient,
    mut pred: impl FnMut(&[ClientEvent]) -> bool,
) -> Vec<ClientEvent> {
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut all = Vec::new();
    while Instant::now() < deadline {
        all.extend(client.poll().unwrap());
        if pred(&all) {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    all
}

/// Drive challenge -> getinfo -> connect against a fake server advertising `version`.
fn handshake_with_version(version: Option<&str>) -> (NetClient, UdpTransport, Vec<ClientEvent>) {
    let server = loopback_server();
    let mut client = loopback_client(NetClientConfig::default());
    client.connect(server.local_addr()).unwrap();
    let (pkt, client_addr) = recv(&server).expect("getchallenge");
    assert_eq!(pkt, b"\xff\xff\xff\xffgetchallenge");

    server
        .send_to(&build_oob_print("challengeResponse 1234"), client_addr)
        .unwrap();
    poll_until(&mut client, |evs| {
        evs.iter()
            .any(|e| matches!(e, ClientEvent::ChallengeReceived(_)))
    });
    assert!(client.awaiting_server_info());
    let (pkt, _) = recv(&server).expect("getinfo");
    assert_eq!(pkt, b"\xff\xff\xff\xffgetinfo 1234");
    assert_eq!(client.state(), ConnectionState::Connecting);

    let mut info = String::from("infoResponse\n\\protocol\\84\\gamename\\et");
    if let Some(v) = version {
        info.push_str(&format!("\\version\\{v}"));
    }
    server
        .send_to(&build_oob_print(&info), client_addr)
        .unwrap();
    let events = poll_until(&mut client, |evs| {
        evs.iter()
            .any(|e| matches!(e, ClientEvent::ProfileDetected { .. }))
    });
    let (pkt, _) = recv(&server).expect("connect");
    let ui = crate::oob::parse_connect_packet(&pkt).unwrap();
    assert_eq!(ui.get("challenge"), Some("1234"));
    (client, server, events)
}

#[test]
fn getinfo_step_autodetects_etlegacy_and_260b() {
    let (client, _server, events) = handshake_with_version(Some("ET Legacy v2.83.2 linux-x86_64"));
    assert_eq!(client.config().profile, ProtocolProfile::EtLegacy);
    assert!(events.iter().any(|e| matches!(
        e,
        ClientEvent::ProfileDetected {
            profile: ProtocolProfile::EtLegacy,
            ..
        }
    )));

    let (client, _server, events) = handshake_with_version(None);
    assert_eq!(client.config().profile, ProtocolProfile::Et260b);
    assert!(events.iter().any(|e| matches!(
        e,
        ClientEvent::ProfileDetected { agent, .. } if agent.compatible == 0
    )));
}

#[test]
fn full_server_print_surfaces_reason_and_stops_retrying() {
    let (mut client, server, _) = handshake_with_version(Some("ET Legacy v2.83.2 x"));
    client.config_mut().retransmit_interval = Duration::from_millis(5);
    let client_addr = client.local_addr();
    server
        .send_to(&build_oob_print("print\nServer is full.\n"), client_addr)
        .unwrap();
    let events = poll_until(&mut client, |evs| {
        evs.iter()
            .any(|e| matches!(e, ClientEvent::Disconnected(_)))
    });
    assert!(events.contains(&ClientEvent::Disconnected(Some(
        "Server is full.".to_owned()
    ))));
    assert_eq!(client.state(), ConnectionState::Disconnected);
    assert_eq!(client.server_message(), Some("Server is full."));

    // Drain connect retransmits that raced with the rejection, then expect silence.
    let mut buf = vec![0u8; MAX_MSGLEN];
    while server
        .recv_with_timeout(&mut buf, Duration::from_millis(20))
        .unwrap()
        .is_some()
    {}
    std::thread::sleep(Duration::from_millis(20));
    client.poll().unwrap();
    assert!(
        server
            .recv_with_timeout(&mut buf, Duration::from_millis(50))
            .unwrap()
            .is_none(),
        "no handshake retransmits after rejection"
    );
}

#[test]
fn protocol_mismatch_in_getinfo_aborts() {
    let server = loopback_server();
    let mut client = loopback_client(NetClientConfig::default());
    client.connect(server.local_addr()).unwrap();
    client.state = ConnectionState::Connecting;
    client.awaiting_info = true;
    let mut events = Vec::new();
    client
        .handle_oob(
            server.local_addr(),
            b"\xff\xff\xff\xffinfoResponse\n\\protocol\\83",
            &mut events,
        )
        .unwrap();
    assert_eq!(client.state(), ConnectionState::Disconnected);
    assert!(matches!(
        &events[..],
        [ClientEvent::Disconnected(Some(r))] if r.contains("unsupported protocol: 83")
    ));
}

fn connected_client(server: SocketAddr, state: ConnectionState) -> NetClient {
    let mut client = loopback_client(NetClientConfig::default());
    client.server_addr = Some(server);
    client.state = state;
    client
}

#[test]
fn err_markups_and_redirects_end_the_connection() {
    let server = SocketAddr::from(([127, 0, 0, 1], 27960));
    let mut client = connected_client(server, ConnectionState::Active);
    let mut events = Vec::new();
    client
        .handle_oob(
            server,
            b"\xff\xff\xff\xffprint\n[err_dialog]Banned.\n",
            &mut events,
        )
        .unwrap();
    assert_eq!(
        events,
        vec![ClientEvent::Disconnected(Some("Banned.".to_owned()))]
    );

    let mut client = connected_client(server, ConnectionState::Connecting);
    let mut events = Vec::new();
    client
        .handle_oob(
            server,
            b"\xff\xff\xff\xffprint\net://10.0.0.1:27961\n",
            &mut events,
        )
        .unwrap();
    assert_eq!(
        events,
        vec![
            ClientEvent::Redirect("et://10.0.0.1:27961".to_owned()),
            ClientEvent::Disconnected(Some("et://10.0.0.1:27961".to_owned())),
        ]
    );

    // Plain prints while connected are just forwarded; prints from strangers are dropped.
    let mut client = connected_client(server, ConnectionState::Active);
    let mut events = Vec::new();
    client
        .handle_oob(server, b"\xff\xff\xff\xffprint\nhello\n", &mut events)
        .unwrap();
    let stranger = SocketAddr::from(([10, 9, 9, 9], 1));
    client
        .handle_oob(
            stranger,
            b"\xff\xff\xff\xffprint\n[err_dialog]x\n",
            &mut events,
        )
        .unwrap();
    assert_eq!(
        events,
        vec![ClientEvent::Print {
            from: server,
            message: "hello\n".to_owned()
        }]
    );
    assert_eq!(client.state(), ConnectionState::Active);
}

#[test]
fn oob_disconnect_is_ignored_within_three_seconds_of_traffic() {
    let server = SocketAddr::from(([127, 0, 0, 1], 27960));
    let mut client = connected_client(server, ConnectionState::Active);
    client.last_packet_recv = Instant::now();
    let mut events = Vec::new();
    client
        .handle_oob(server, b"\xff\xff\xff\xffdisconnect", &mut events)
        .unwrap();
    assert!(events.is_empty());
    assert_eq!(client.state(), ConnectionState::Active);

    client.last_packet_recv = Instant::now() - Duration::from_secs(4);
    client
        .handle_oob(server, b"\xff\xff\xff\xffdisconnect", &mut events)
        .unwrap();
    assert_eq!(
        events,
        vec![ClientEvent::Disconnected(Some(
            UNKNOWN_DISCONNECT_MESSAGE.to_owned()
        ))]
    );
}

#[test]
fn cl_timeout_disconnects_after_consecutive_frames() {
    let server = SocketAddr::from(([127, 0, 0, 1], 27960));
    let mut client = connected_client(server, ConnectionState::Active);
    client.config.timeout = Duration::from_secs(1);
    client.last_packet_recv = Instant::now() - Duration::from_secs(2);
    let mut events = Vec::new();
    for _ in 0..TIMEOUT_FRAME_COUNT {
        client.check_timeout(&mut events);
    }
    assert_eq!(client.state(), ConnectionState::Active);
    client.check_timeout(&mut events);
    assert_eq!(client.state(), ConnectionState::Disconnected);
    assert_eq!(
        events,
        vec![ClientEvent::Disconnected(Some(TIMEOUT_MESSAGE.to_owned()))]
    );
}

#[test]
fn active_timeout_drops_active_client_after_10s_while_primed_uses_cl_timeout() {
    let server = SocketAddr::from(([127, 0, 0, 1], 27960));

    // While loading/primed, the 200 s `cl_timeout` still applies so slow map loads never drop.
    let mut primed = connected_client(server, ConnectionState::Primed);
    primed.last_packet_recv = Instant::now() - Duration::from_secs(15);
    assert!(!primed.is_server_unresponsive());
    let mut events = Vec::new();
    for _ in 0..=TIMEOUT_FRAME_COUNT {
        primed.check_timeout(&mut events);
    }
    assert_eq!(primed.state(), ConnectionState::Primed);
    assert!(events.is_empty());

    // Once active, `cl_activeTimeout` (default 10 s) flags unresponsiveness at 1 s and drops
    // after 10 s of silence with the user-facing lost-connection message.
    let mut active = connected_client(server, ConnectionState::Active);
    active.last_packet_recv = Instant::now() - Duration::from_secs(2);
    assert!(active.is_server_unresponsive());
    assert!(
        active
            .timeout_remaining()
            .is_some_and(|rem| rem > Duration::from_secs(7) && rem <= Duration::from_secs(9))
    );
    active.check_timeout(&mut events);
    assert_eq!(active.state(), ConnectionState::Active);

    active.last_packet_recv = Instant::now() - Duration::from_secs(11);
    for _ in 0..=TIMEOUT_FRAME_COUNT {
        active.check_timeout(&mut events);
    }
    assert_eq!(active.state(), ConnectionState::Disconnected);
    assert_eq!(
        events,
        vec![ClientEvent::Disconnected(Some(
            "Lost connection to the server.".to_owned()
        ))]
    );
}

#[test]
fn connection_interrupted_when_no_usercmd_in_backup_was_acknowledged() {
    let server = SocketAddr::from(([127, 0, 0, 1], 27960));
    let mut client = connected_client(server, ConnectionState::Active);
    client.snapshot_history.record(Snapshot {
        message_num: 1,
        server_time: 1000,
        player_state: PlayerState {
            command_time: 1000,
            ..PlayerState::default()
        },
        valid: true,
        ..Snapshot::default()
    });
    for i in 0..CMD_BACKUP as i32 {
        client.push_usercmd(UserCmd {
            server_time: 1001 + i * 8,
            ..UserCmd::default()
        });
    }
    let cg_time = 1001 + 64 * 8;
    assert!(client.connection_interrupted(cg_time));
    // map_restart guard: commands from the future relative to cg.time do not count.
    assert!(!client.connection_interrupted(1000));

    // Once the server acknowledged the oldest backed-up command, the HUD clears.
    client.snapshot_history.record(Snapshot {
        message_num: 2,
        server_time: 1050,
        player_state: PlayerState {
            command_time: 1001,
            ..PlayerState::default()
        },
        valid: true,
        ..Snapshot::default()
    });
    assert!(!client.connection_interrupted(cg_time));
}

#[test]
fn connection_interrupted_does_not_false_trigger_at_high_tick_rate_with_normal_lag() {
    let server = SocketAddr::from(([127, 0, 0, 1], 27960));
    let mut client = connected_client(server, ConnectionState::Active);
    client.snapshot_history.record(Snapshot {
        message_num: 1,
        server_time: 1050,
        player_state: PlayerState {
            command_time: 1000,
            ..PlayerState::default()
        },
        valid: true,
        ..Snapshot::default()
    });
    // `com_maxfps 0` / high FPS: 64 commands spaced 2 ms apart only span 128 ms (< normal RTT +
    // sv_fps lag), so rolling over `CMD_BACKUP` with only 160 ms total lag must not false-trigger.
    for i in 0..CMD_BACKUP as i32 {
        client.push_usercmd(UserCmd {
            server_time: 1034 + i * 2,
            ..UserCmd::default()
        });
    }
    assert!(!client.connection_interrupted(1160));
    assert!(client.connection_interrupted(1500));
}

#[test]
fn qport_is_randomised() {
    let ports: Vec<u16> = (0..4).map(|_| NetClientConfig::default().qport).collect();
    assert!(ports.windows(2).any(|w| w[0] != w[1]), "{ports:?}");
}

#[test]
fn rcon_works_unconnected_via_rcon_address_and_reply_is_printed() {
    let server = loopback_server();
    let mut client = loopback_client(NetClientConfig::default());
    assert!(matches!(
        client.send_rcon("", "status", ""),
        Err(NetError::Command(_))
    ));
    assert!(matches!(
        client.send_rcon("pw", "status", ""),
        Err(NetError::Command(_))
    ));

    let target = server.local_addr().to_string();
    assert_eq!(
        client.send_rcon("pw", "status", &target).unwrap(),
        server.local_addr()
    );
    let (pkt, client_addr) = recv(&server).expect("rcon packet");
    assert_eq!(pkt, b"\xff\xff\xff\xffrcon pw status\0");

    server
        .send_to(&build_oob_print("print\nmap: oasis\n"), client_addr)
        .unwrap();
    let events = poll_until(&mut client, |evs| !evs.is_empty());
    assert_eq!(
        events,
        vec![ClientEvent::Print {
            from: server.local_addr(),
            message: "map: oasis\n".to_owned()
        }]
    );
}

#[test]
fn echo_is_answered_for_the_server_only() {
    let server = loopback_server();
    let mut client = connected_client(server.local_addr(), ConnectionState::Active);
    let mut events = Vec::new();
    client
        .handle_oob(
            server.local_addr(),
            b"\xff\xff\xff\xffecho abc123",
            &mut events,
        )
        .unwrap();
    let (pkt, _) = recv(&server).expect("echo reply");
    assert_eq!(pkt, b"\xff\xff\xff\xffabc123");
    assert!(events.is_empty());
}

#[test]
fn ping_and_serverstatus_measure_round_trip() {
    let server = loopback_server();
    let mut client = loopback_client(NetClientConfig::default());
    assert!(client.send_server_status(None, AddressFamily::Any).is_err());

    client
        .send_ping(&server.local_addr().to_string(), AddressFamily::Any)
        .unwrap();
    let (pkt, client_addr) = recv(&server).expect("getinfo xxx");
    assert_eq!(pkt, b"\xff\xff\xff\xffgetinfo xxx");
    std::thread::sleep(Duration::from_millis(15));
    server
        .send_to(
            &build_oob_print("infoResponse\n\\protocol\\84\\hostname\\x"),
            client_addr,
        )
        .unwrap();
    let events = poll_until(&mut client, |evs| !evs.is_empty());
    let Some(ClientEvent::Oob(OobPacket::InfoResponse(info))) = events.first() else {
        panic!("expected infoResponse, got {events:?}");
    };
    assert!(info.ping_ms >= 10, "ping {}", info.ping_ms);

    client
        .send_server_status(Some(&server.local_addr().to_string()), AddressFamily::V4)
        .unwrap();
    let (pkt, _) = recv(&server).expect("getstatus");
    assert_eq!(pkt, b"\xff\xff\xff\xffgetstatus");
}

#[test]
fn connect_to_hostname_and_reconnect() {
    let server = loopback_server();
    let mut client = loopback_client(NetClientConfig::default());
    let target = format!("localhost:{}", server.local_addr().port());
    let addr = client.connect_to(&target, AddressFamily::V4).unwrap();
    assert_eq!(addr, server.local_addr());
    assert_eq!(client.server_name(), Some(target.as_str()));
    assert_eq!(recv(&server).unwrap().0, b"\xff\xff\xff\xffgetchallenge");

    client.disconnect().unwrap();
    assert_eq!(client.reconnect().unwrap(), server.local_addr());
    assert_eq!(client.state(), ConnectionState::Challenging);
    assert_eq!(recv(&server).unwrap().0, b"\xff\xff\xff\xffgetchallenge");
}

#[test]
fn connect_to_ipv6_literal_rebinds_socket_family() {
    let Ok(server) = UdpTransport::bind("[::1]:0".parse().unwrap(), UdpTransportConfig::default())
    else {
        eprintln!("SKIP: IPv6 loopback unavailable");
        return;
    };
    let mut client = loopback_client(NetClientConfig::default());
    assert!(client.local_addr().is_ipv4());
    let target = format!("[::1]:{}", server.local_addr().port());
    client.connect_to(&target, AddressFamily::Any).unwrap();
    assert!(client.local_addr().is_ipv6());
    let (pkt, from) = recv(&server).expect("getchallenge over IPv6");
    assert_eq!(pkt, b"\xff\xff\xff\xffgetchallenge");
    assert!(from.is_ipv6());
}

#[test]
fn clientinfo_and_configstrings_text() {
    let server = SocketAddr::from(([127, 0, 0, 1], 27960));
    let mut client = connected_client(server, ConnectionState::Primed);
    client.server_name = Some("127.0.0.1:27960".to_owned());
    let text = client.clientinfo_text();
    assert!(text.contains("Server: 127.0.0.1:27960"));
    assert!(text.contains(&format!("{:<20}{}", "name", "ETGoldPlayer")));
    assert_eq!(client.configstrings_text(), None);

    let mut gs = Gamestate::default();
    gs.configstrings.insert(0, r"\mapname\oasis".to_owned());
    client.latest_gamestate = Some(gs);
    client.state = ConnectionState::Active;
    assert_eq!(
        client.configstrings_text().as_deref(),
        Some("   0: \\mapname\\oasis\n")
    );
}

#[test]
fn simulated_full_packet_loss_drops_outgoing() {
    let server = loopback_server();
    let mut client = loopback_client(NetClientConfig {
        packet_loss: 100,
        ..NetClientConfig::default()
    });
    client.connect(server.local_addr()).unwrap();
    let mut buf = vec![0u8; 64];
    assert!(
        server
            .recv_with_timeout(&mut buf, Duration::from_millis(50))
            .unwrap()
            .is_none()
    );
    client.set_packet_simulation(0, Duration::ZERO);
    client.disconnect().unwrap();
    client.connect(server.local_addr()).unwrap();
    assert!(recv(&server).is_some());
}

#[test]
fn pushed_usercmds_carry_drift_flags_once() {
    let mut client = test_client();
    client.clock.set_cgame_flags(
        crate::clock::MASK_CGAMEFLAGS_SERVERTIMEDELTA_BACKWARD,
        crate::clock::MASK_CGAMEFLAGS_SERVERTIMEDELTA,
    );
    let n = client.push_usercmd(UserCmd::default());
    assert_eq!(client.usercmds[(n as usize) & CMD_MASK].flags, 0x4);
    let n = client.push_usercmd(UserCmd::default());
    assert_eq!(client.usercmds[(n as usize) & CMD_MASK].flags, 0);
}

#[test]
fn snapshot_stats_record_ping_drops_and_rate_delay() {
    let mut client = test_client();
    let snap = |message_num, flags| Snapshot {
        message_num,
        server_time: message_num * 50,
        snap_flags: flags,
        valid: true,
        ..Snapshot::default()
    };
    client.record_snapshot_stats(&snap(5, 0));
    client.record_snapshot_stats(&snap(8, crate::clock::SNAPFLAG_RATE_DELAYED));
    let stats = client.drain_snapshot_stats();
    assert_eq!(stats.len(), 2);
    assert_eq!(stats[0].ping_ms, UNKNOWN_PING);
    assert_eq!(stats[1].dropped_packets, 2);
    assert!(stats[1].rate_delayed);
    assert!(client.last_snapshot_stats().is_none());
}

#[test]
fn cl_www_download_zero_overrides_userinfo_and_declines_http_redirect() {
    let mut cvars = CvarRegistry::new();
    cvars
        .register(
            "cl_wwwDownload",
            "0",
            etgold_cvar::CvarFlags::ARCHIVE | etgold_cvar::CvarFlags::USERINFO,
        )
        .unwrap();
    let cfg = NetClientConfig::from_cvars(&cvars);
    assert_eq!(cfg.userinfo.get("cl_wwwDownload"), Some("0"));
    assert!(!cfg.www_download_enabled());

    // Even when registered without USERINFO, `sync_www_download_from_cvars` overrides "1".
    let mut non_userinfo = CvarRegistry::new();
    non_userinfo
        .register("cl_wwwDownload", "0", etgold_cvar::CvarFlags::ARCHIVE)
        .unwrap();
    let mut cfg2 = NetClientConfig::default();
    assert!(cfg2.www_download_enabled());
    cfg2.sync_www_download_from_cvars(&non_userinfo);
    assert_eq!(cfg2.userinfo.get("cl_wwwDownload"), Some("0"));
    assert!(!cfg2.www_download_enabled());

    // When cl_wwwDownload is 0, a server WWW redirect is declined with `wwwdl fail`.
    let mut client = loopback_client(cfg);
    let mut events = Vec::new();
    client.dispatch_download_event(
        DownloadMessage::WwwRedirect {
            url: "http://cdn.example.com/etmain/custom.pk3".to_owned(),
            size: 1024,
            flags: 0,
        },
        &mut events,
    );
    assert!(
        !events.iter().any(|e| matches!(
            e,
            ClientEvent::Download(DownloadMessage::WwwRedirect { .. })
        )),
        "HTTP redirect must not be emitted when cl_wwwDownload is 0"
    );
    // `wwwdl ack` first: the server drops a client sending `fail` before `ack`.
    assert_eq!(client.reliable_sequence, 2);
    assert_eq!(client.reliable_commands[1], "wwwdl ack");
    assert_eq!(client.reliable_commands[2], "wwwdl fail");

    // A repeated redirect for the same URL is not declined a second time.
    let seq_after_decline = client.reliable_sequence;
    client.dispatch_download_event(
        DownloadMessage::WwwRedirect {
            url: "http://cdn.example.com/etmain/custom.pk3".to_owned(),
            size: 1024,
            flags: 0,
        },
        &mut events,
    );
    assert_eq!(client.reliable_sequence, seq_after_decline);

    // When cl_wwwDownload is 1, WWW redirect is forwarded normally.
    client.config_mut().set_www_download(true);
    client.dispatch_download_event(
        DownloadMessage::WwwRedirect {
            url: "http://cdn.example.com/etmain/custom.pk3".to_owned(),
            size: 1024,
            flags: 0,
        },
        &mut events,
    );
    assert!(matches!(
        events.last(),
        Some(ClientEvent::Download(DownloadMessage::WwwRedirect { .. }))
    ));
}

/// Frame a server -> client message whose body (starting with the `reliable_acknowledge`
/// long) is emitted by `write`, XOR-scrambled against an empty client command.
fn server_packet(sv: &mut Netchan, challenge: i32, write: impl FnOnce(&mut MsgWriter)) -> Vec<u8> {
    let mut w = MsgWriter::new(MAX_MSGLEN);
    write(&mut w);
    w.write_byte(SvcOp::Eof as u8).unwrap();
    let mut payload = w.into_bytes();
    netchan_decode(&mut payload, challenge, sv.outgoing_sequence, "", false);
    sv.transmit(&payload).unwrap()
}

#[test]
fn gamestate_resets_map_state_and_keeps_later_server_commands() {
    let server = loopback_server();
    let mut client = connected_client(server.local_addr(), ConnectionState::Connected);
    client.netchan = Some(Netchan::new_client(client.config.qport));
    for _ in 0..3 {
        client.push_usercmd(UserCmd {
            server_time: 600_000,
            ..UserCmd::default()
        });
    }
    client.out_packets[7] = OutPacket {
        cmd_number: 3,
        server_time: 600_000,
        sent_at: Some(Instant::now()),
    };

    let mut sv = Netchan::new(NetSource::Server, 0);
    let gs = Gamestate {
        server_command_sequence: 5,
        ..Gamestate::default()
    };
    let dgram = server_packet(&mut sv, 0, |w| {
        w.write_long(0).unwrap(); // reliable_acknowledge
        write_gamestate(w, &gs, ProtocolProfile::EtLegacy).unwrap();
        w.write_byte(SvcOp::ServerCommand as u8).unwrap();
        w.write_long(6).unwrap();
        w.write_string("print \"hi\"").unwrap();
    });
    let mut events = Vec::new();
    client
        .handle_datagram(server.local_addr(), &dgram, &mut events)
        .unwrap();

    assert!(
        events
            .iter()
            .any(|e| matches!(e, ClientEvent::Gamestate(_)))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, ClientEvent::ServerCommand { sequence: 6, .. }))
    );
    // Not rewound to the gamestate's sequence (5).
    assert_eq!(client.server_command_sequence, 6);
    // `CL_ClearState`: previous map's usercmds and packet history are gone.
    assert_eq!(client.cmd_number, 0);
    assert!(client.usercmds.iter().all(|c| *c == UserCmd::default()));
    assert!(client.out_packets[7].sent_at.is_none());

    // The automatic `cp` goes out only after the whole message, acknowledging command 6.
    let (pkt, _) = recv(&server).expect("cp packet");
    let mut sv_in = Netchan::new(NetSource::Server, 0);
    let payload = sv_in.process(&pkt).unwrap().unwrap().payload;
    let mut r = MsgReader::new(&payload);
    r.read_long().unwrap(); // server_id
    r.read_long().unwrap(); // message acknowledge
    assert_eq!(r.read_long().unwrap(), 6);
}

#[test]
fn bogus_reliable_acknowledge_is_clamped() {
    let server = SocketAddr::from(([127, 0, 0, 1], 27960));
    let mut client = connected_client(server, ConnectionState::Active);
    client.netchan = Some(Netchan::new_client(1));
    let mut sv = Netchan::new(NetSource::Server, 0);
    let dgram = server_packet(&mut sv, 0, |w| w.write_long(i32::MAX).unwrap());
    client
        .handle_datagram(server, &dgram, &mut Vec::new())
        .unwrap();
    // Nothing was ever sent: the acknowledge cannot exceed `reliable_sequence` (0).
    assert_eq!(client.reliable_acknowledge, 0);
    // Must neither panic nor loop over ~2^32 sequence numbers.
    client.build_client_packet(false).unwrap();
    assert_eq!(client.queue_reliable_command("say hi").unwrap(), 1);
}

#[test]
fn keepalive_packets_stamp_latest_usercmd_server_time() {
    let mut client = test_client();
    let mut chan = Netchan::new_client(1);
    chan.outgoing_sequence = 5;
    client.netchan = Some(chan);
    client.push_usercmd(UserCmd {
        server_time: 1000,
        ..UserCmd::default()
    });
    // Every usercmd was already sent, so this packet carries none (`count == 0`).
    let old_idx = (5 - 1 - client.config.packet_dup as i32) as usize & PACKET_MASK;
    client.out_packets[old_idx].cmd_number = client.cmd_number;
    client.build_client_packet(false).unwrap();
    assert_eq!(client.out_packets[5].server_time, 1000);
}

#[test]
fn build_move_message_honours_strip_high_ascii() {
    let cmd = UserCmd {
        server_time: 1234,
        forward_move: 127,
        ..UserCmd::default()
    };
    let build = |profile| {
        build_move_message(1, 2, 3, 4, "say caf\u{e9}", &[], &[cmd], false, profile).unwrap()
    };
    let legacy = build(ProtocolProfile::EtLegacy);
    let vanilla = build(ProtocolProfile::Et260b);
    assert_ne!(
        legacy, vanilla,
        "the usercmd key must depend on high-ASCII stripping"
    );
}

#[test]
fn invalid_utf8_server_command_keys_usercmds_and_scramble_with_raw_bytes() {
    use crate::netchan::netchan_encode;

    // A Latin-1 name relayed by an ET:Legacy server, which does not strip high-ASCII for a
    // compatible client.
    let raw: &[u8] = b"print \"J\xf6rg entered the game\"";
    let server = SocketAddr::from(([127, 0, 0, 1], 27960));
    let mut client = connected_client(server, ConnectionState::Active);
    client.netchan = Some(Netchan::new_client(1));
    let mut sv = Netchan::new(NetSource::Server, 0);
    let dgram = server_packet(&mut sv, 0, |w| {
        w.write_long(0).unwrap();
        w.write_byte(SvcOp::ServerCommand as u8).unwrap();
        w.write_long(1).unwrap();
        w.write_data(raw).unwrap();
        w.write_byte(0).unwrap();
    });
    client
        .handle_datagram(server, &dgram, &mut Vec::new())
        .unwrap();
    assert_eq!(client.server_command_sequence, 1);
    assert_eq!(client.server_commands[1], raw);

    let cmd = UserCmd {
        server_time: 5000,
        forward_move: 127,
        ..UserCmd::default()
    };
    client.push_usercmd(cmd);
    let packet = client.build_client_packet(false).unwrap();

    // What the server decodes with its own raw copy (`SV_Netchan_Decode`, `SV_UserMove`).
    let profile = client.config().profile;
    let expected = |server_cmd: &[u8]| {
        let mut msg =
            build_move_message(0, 1, 1, 0, server_cmd, &[], &[cmd], true, profile).unwrap();
        netchan_encode(&mut msg, 0, 0, 1, server_cmd, profile.strip_high_ascii());
        msg
    };
    assert_eq!(packet, expected(raw));
    let lossy = String::from_utf8_lossy(raw).into_owned();
    assert_ne!(
        packet,
        expected(lossy.as_bytes()),
        "U+FFFD would desync the keys"
    );
}

#[test]
fn disconnect_is_transmitted_three_times() {
    let server = loopback_server();
    let mut client = connected_client(server.local_addr(), ConnectionState::Active);
    client.netchan = Some(Netchan::new_client(client.config.qport));
    client.disconnect().unwrap();
    assert_eq!(client.state(), ConnectionState::Disconnected);

    // `CL_Disconnect` writes the packet three times in case one is dropped.
    let mut sv_in = Netchan::new(NetSource::Server, 0);
    for i in 0..DISCONNECT_PACKET_COUNT {
        let (pkt, _) = recv(&server).unwrap_or_else(|| panic!("disconnect packet {i}"));
        let mut payload = sv_in.process(&pkt).unwrap().expect("in order").payload;
        netchan_encode_from_header(&mut payload, 0, false, |_| "").unwrap();
        let mut r = MsgReader::new(&payload);
        r.read_long().unwrap(); // server_id
        r.read_long().unwrap(); // message acknowledge
        r.read_long().unwrap(); // reliable acknowledge
        assert_eq!(r.read_byte().unwrap(), ClcOp::ClientCommand as u8);
        assert_eq!(r.read_long().unwrap(), 1);
        assert_eq!(r.read_string().unwrap(), "disconnect");
    }
    assert!(silent(&server));
}

#[test]
fn primed_client_stamps_usercmds_before_the_clock_starts() {
    let server = SocketAddr::from(([127, 0, 0, 1], 27960));
    let mut client = connected_client(server, ConnectionState::Connected);
    assert_eq!(
        client.usercmd_server_time(),
        None,
        "no usercmds before the gamestate"
    );

    // ET:Legacy sends a primed client no snapshot until its first usercmd.
    client.state = ConnectionState::Primed;
    assert!(!client.clock().is_active());
    assert_eq!(client.usercmd_server_time(), Some(0));

    // Vanilla's `SNAPFLAG_NOT_ACTIVE` snapshots keep the clock inactive but give a time.
    client.snapshot_history.record(Snapshot {
        message_num: 1,
        server_time: 4200,
        snap_flags: SNAPFLAG_NOT_ACTIVE,
        valid: true,
        ..Snapshot::default()
    });
    assert_eq!(client.usercmd_server_time(), Some(4200));

    // Such a usercmd goes out as a move, behind the queued `cp`.
    client.netchan = Some(Netchan::new_client(1));
    client.queue_reliable_command("cp 0 @ 0").unwrap();
    let server_time = client.usercmd_server_time().unwrap();
    client.push_usercmd(UserCmd {
        server_time,
        ..UserCmd::default()
    });
    let mut payload = client.build_client_packet(false).unwrap();
    netchan_encode_from_header(&mut payload, 0, false, |_| "").unwrap();
    let mut r = MsgReader::new(&payload);
    for _ in 0..3 {
        r.read_long().unwrap();
    }
    assert_eq!(r.read_byte().unwrap(), ClcOp::ClientCommand as u8);
    r.read_long().unwrap();
    assert_eq!(r.read_string().unwrap(), "cp 0 @ 0");
    assert_eq!(r.read_byte().unwrap(), ClcOp::MoveNoDelta as u8);
    assert_eq!(r.read_byte().unwrap(), 1);
}

#[test]
fn cl_punkbuster_syncs_userinfo_and_routes_pb_oob_packets() {
    let mut cvars = CvarRegistry::new();
    cvars
        .register("cl_punkbuster", "1", etgold_cvar::CvarFlags::ARCHIVE)
        .unwrap();
    let cfg = NetClientConfig::from_cvars(&cvars);
    assert!(cfg.punkbuster_enabled());
    assert_eq!(cfg.userinfo.get("cl_punkbuster"), Some("1"));

    let server = loopback_server();
    let server_addr = server.local_addr();
    let mut client = connected_client(server_addr, ConnectionState::Connected);
    client
        .send_pb_packet(b'S', &[0x01, 0x02, 0xff], None)
        .unwrap();
    let (wire, _) = recv(&server).expect("server should receive PB_S datagram");
    let OobPacket::PunkBuster(pb) =
        crate::oob::parse_oob_packet(&wire, client.local_addr(), 0).unwrap()
    else {
        panic!("expected OobPacket::PunkBuster");
    };
    assert_eq!(pb.tag, b'S');
    assert_eq!(pb.payload, vec![0x01, 0x02, 0xff]);

    // Server -> Client PB_C datagram surfaces as ClientEvent::Oob(OobPacket::PunkBuster(..)).
    let reply = crate::oob::build_pb_oob_packet(b'C', b"challenge").unwrap();
    server.send_to(&reply, client.local_addr()).unwrap();
    let events = poll_until(&mut client, |evs| {
        evs.iter()
            .any(|ev| matches!(ev, ClientEvent::Oob(OobPacket::PunkBuster(_))))
    });
    assert!(events.iter().any(|ev| matches!(
        ev,
        ClientEvent::Oob(OobPacket::PunkBuster(p)) if p.tag == b'C' && p.payload == b"challenge"
    )));
}
