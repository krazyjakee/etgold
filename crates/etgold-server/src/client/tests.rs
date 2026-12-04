use super::*;
use etgold_net::{
    MsgReader, ServerEvent, SnapshotHistory, netchan_decode_from_header, parse_server_message,
};

fn make_etlegacy_client(now: Instant) -> ServerClient {
    let mut userinfo = InfoString::new();
    userinfo.set("name", "TestPlayer").unwrap();
    userinfo.set("etVersion", "ET Legacy v2.83").unwrap();
    ServerClient::new_connected(
        0,
        SocketAddr::from(([127, 0, 0, 1], 27961)),
        27961,
        0x1357_9BDF,
        userinfo,
        now,
    )
}

#[test]
fn reset_for_map_change_clears_usercmd_clock_and_state() {
    let now = Instant::now();
    let mut client = make_etlegacy_client(now);
    client.state = ClientSlotState::Active;
    client.gamestate_sent = true;
    client.pure_verified = true;
    client.delta_message = 42;
    client.force_no_delta = false;
    client.last_raw_usercmd_time = 123_456;
    client.last_usercmd = UserCmd {
        server_time: 123_456,
        forward_move: 127,
        ..UserCmd::default()
    };

    client.reset_for_map_change();

    assert_eq!(client.state, ClientSlotState::Connected);
    assert!(!client.gamestate_sent);
    assert!(!client.pure_verified);
    assert_eq!(client.delta_message, -1);
    assert!(client.force_no_delta);
    assert_eq!(client.last_raw_usercmd_time, 0);
    assert_eq!(client.last_usercmd, UserCmd::default());
}

#[test]
fn raw_non_ascii_client_command_bytes_roundtrip_netchan_xor() {
    let now = Instant::now();
    let mut client = make_etlegacy_client(now);
    assert_eq!(client.profile, ProtocolProfile::EtLegacy);

    // Raw Latin-1/Windows-1252 wire bytes sent by an ET:Legacy client (`Jörg`).
    let raw_client_cmd: &[u8] = b"userinfo \"\\name\\J\xf6rg\"";
    assert!(client.record_client_command(1, raw_client_cmd.to_vec()));
    assert!(!client.record_client_command(1, b"duplicate".to_vec()));
    assert_eq!(client.client_command_bytes(1), raw_client_cmd);

    client.queue_server_command("print \"hi\"\n").unwrap();
    let datagrams = client
        .build_outbound_datagrams(None, None, None, &BTreeMap::new())
        .unwrap();

    let mut client_chan = Netchan::new_client(27961);
    let mut reassembled = None;
    for dgram in &datagrams {
        if let Some(pkt) = client_chan.process(dgram).unwrap() {
            reassembled = Some(pkt);
        }
    }
    let mut pkt = reassembled.expect("client netchan must reassemble server reply");
    netchan_decode_from_header(
        &mut pkt.payload,
        client.challenge,
        pkt.sequence,
        client.profile.strip_high_ascii(),
        |ack| {
            assert_eq!(ack, 1);
            raw_client_cmd
        },
    )
    .unwrap();

    let mut reader = MsgReader::new(&pkt.payload);
    let mut server_cmd_seq = 0;
    let mut history = SnapshotHistory::new();
    let parsed = parse_server_message(
        &mut reader,
        pkt.sequence,
        &mut server_cmd_seq,
        &mut history,
        client.profile,
    )
    .unwrap();
    assert_eq!(parsed.reliable_acknowledge, 1);
    assert_eq!(
        parsed.events,
        vec![ServerEvent::ServerCommand {
            sequence: 1,
            command: "print \"hi\"\n".to_owned(),
            raw: b"print \"hi\"\n".to_vec(),
        }]
    );
}

#[test]
fn reliable_acknowledge_and_client_command_jump_bounds_are_enforced() {
    let now = Instant::now();
    let mut client = make_etlegacy_client(now);

    for i in 1..=5 {
        assert_eq!(client.queue_server_command(format!("print \"{i}\"")), Ok(i));
    }
    // Spoofed future ack, underflow, and i32::MIN must all fail without mutating state.
    assert!(!client.update_reliable_acknowledge(6));
    assert!(!client.update_reliable_acknowledge(i32::MIN));
    assert!(!client.update_reliable_acknowledge(-1));
    assert_eq!(client.reliable_acknowledge, 0);

    // Monotonic valid acks succeed; rolling backwards fails.
    assert!(client.update_reliable_acknowledge(3));
    assert_eq!(client.reliable_acknowledge, 3);
    assert!(!client.update_reliable_acknowledge(2));
    assert_eq!(client.reliable_acknowledge, 3);
    assert!(client.update_reliable_acknowledge(5));
    assert_eq!(client.reliable_acknowledge, 5);

    // Client command forward jumps > MAX_RELIABLE_COMMANDS are rejected.
    let too_far = (MAX_RELIABLE_COMMANDS as i32) + 1;
    assert!(client.is_client_command_jump_too_large(too_far));
    assert!(!client.record_client_command(too_far, b"say hi".to_vec()));
    assert_eq!(client.last_client_command, 0);
    assert!(client.record_client_command(1, b"say ok".to_vec()));
    assert_eq!(client.last_client_command, 1);
}

#[test]
fn snapshot_rtt_ping_smoothing_and_duplicate_ack_dedup() {
    let t0 = Instant::now();
    let mut client = make_etlegacy_client(t0);

    client.record_snapshot_sent(10, t0);
    let p1 = client.update_ping_from_ack(10, t0 + Duration::from_millis(40));
    assert_eq!(p1, Some(40));
    assert_eq!(client.ping_ms, 40);

    // Re-acking the same sequence must not inflate ping.
    assert_eq!(
        client.update_ping_from_ack(10, t0 + Duration::from_millis(200)),
        None
    );
    assert_eq!(client.ping_ms, 40);

    // Second sample smooths via EWMA: (40*3 + 80 + 2) / 4 = 50.
    client.record_snapshot_sent(11, t0 + Duration::from_millis(50));
    let p2 = client.update_ping_from_ack(11, t0 + Duration::from_millis(130));
    assert_eq!(p2, Some(50));
    assert_eq!(client.ping_ms, 50);
}

#[test]
fn drop_with_reason_still_delivers_disconnect_when_reliable_queue_overflowed() {
    let now = Instant::now();
    let mut client = make_etlegacy_client(now);
    for i in 0..(MAX_RELIABLE_COMMANDS - 1) {
        client
            .queue_server_command(format!("print \"{i}\""))
            .unwrap();
    }
    assert!(client.queue_server_command("overflow").is_err());

    let dgrams = client.drop_with_reason("Server command overflow", now);
    assert_eq!(client.state, ClientSlotState::Zombie);
    assert!(!dgrams.is_empty());
    assert_eq!(client.pending_server_commands().len(), 1);
    assert_eq!(
        client.pending_server_commands()[0].1,
        "disconnect \"Server command overflow\""
    );
}

#[test]
fn native_profile_activation_compatibility_and_reversion_to_classic() {
    let now = Instant::now();
    let mut userinfo = InfoString::new();
    userinfo.set("name", "NativeSoldier").unwrap();
    let caps = EtGoldCapabilities::ETGFX | EtGoldCapabilities::NATIVE_PROTOCOL;
    userinfo
        .set(
            etgold_net::ETGOLD_USERINFO_KEY,
            &etgold_net::format_etgold_userinfo("0.2.0", caps),
        )
        .unwrap();

    assert_eq!(
        detect_client_profile_for_mode(&userinfo, EtGoldServerMode::Classic),
        ProtocolProfile::EtLegacy
    );
    assert_eq!(
        detect_client_profile_for_mode(&userinfo, EtGoldServerMode::Native),
        ProtocolProfile::EtGoldNative
    );

    let mut client = ServerClient::new_connected(
        0,
        SocketAddr::from(([127, 0, 0, 1], 27962)),
        27962,
        0x2468_ACE0,
        userinfo,
        now,
    );
    assert!(client.is_native_compatible(None));
    assert!(client.is_native_compatible(Some(SemVer::new(0, 2, 0))));
    assert!(!client.is_native_compatible(Some(SemVer::new(0, 3, 0))));

    client.update_profile_for_mode(EtGoldServerMode::Native);
    assert_eq!(client.profile, ProtocolProfile::EtGoldNative);

    client.update_profile_for_mode(EtGoldServerMode::Classic);
    assert_eq!(client.profile, ProtocolProfile::EtLegacy);

    // ETGold client lacking `NATIVE_PROTOCOL` is NOT native-compatible.
    let mut old_caps_ui = InfoString::new();
    old_caps_ui
        .set(
            etgold_net::ETGOLD_USERINFO_KEY,
            &etgold_net::format_etgold_userinfo("0.2.0", EtGoldCapabilities::ETGFX),
        )
        .unwrap();
    let old_client = ServerClient::new_connected(
        1,
        SocketAddr::from(([127, 0, 0, 1], 27963)),
        27963,
        123,
        old_caps_ui,
        now,
    );
    assert!(!old_client.is_native_compatible(None));
}

#[test]
fn reused_msg_writer_and_snapshot_ring_buffers_roundtrip_without_clones() {
    let now = Instant::now();
    let mut client = make_etlegacy_client(now);
    client.state = ClientSlotState::Active;
    let mut writer = MsgWriter::new(MAX_MSGLEN);
    let mut tx_buf = Vec::with_capacity(1400);
    let flat_baselines = vec![EntityState::default(); 16];

    // Emit PACKET_BACKUP + 2 snapshots so the ring wraps and recycles entity Vec capacity.
    for tick in 1..=(PACKET_BACKUP as i32 + 2) {
        let (mut ents, _) = client.take_reusable_snapshot_buffers();
        ents.push(EntityState {
            number: 5,
            modelindex: tick,
            ..EntityState::default()
        });
        let snap = Snapshot {
            server_time: tick * 50,
            message_num: client.netchan.outgoing_sequence,
            delta_num: -1,
            snap_flags: 0,
            area_mask: InlineAreaMask::from_slice(&[0xFF]),
            player_state: etgold_net::PlayerState::default(),
            entities: ents,
            server_command_num: client.reliable_sequence,
            valid: true,
        };
        client
            .build_paced_outbound_datagram_into(
                &mut writer,
                None,
                None,
                Some(snap),
                &flat_baselines,
                now + Duration::from_millis((tick as u64) * 50),
                &mut tx_buf,
            )
            .expect("build paced outbound datagram into");
        assert!(!tx_buf.is_empty());
        client.delta_message = client.netchan.outgoing_sequence - 1;
    }
    assert!(client.delta_reference_snapshot().is_some());

    // Interest/fingerprint state clears cleanly on drop_with_reason.
    client.interest_state.set_visible_enemies(&[5, 7]);
    client.fingerprint_id = Some("fp:test".to_owned());
    let _ = client.drop_with_reason("bye", now);
    assert!(client.interest_state.visible_enemies().is_empty());
    assert!(client.fingerprint_id.is_none());
}
