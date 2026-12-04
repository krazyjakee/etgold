//! Integration & deterministic golden-vector tests for `etgold-net` (handshake, snapshots,
//! `svc_download`, and `clc_move` / `usercmd_t`).

#[allow(dead_code)]
mod live_support;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use etgold_cvar::InfoString;
use etgold_net::{
    CL_DECODE_START, CL_ENCODE_START, ChallengeResponse, ClcOp, ClientEvent, ConnectionState,
    DownloadBlock, DownloadMessage, ENTITY_STATE_FIELDS, EntityState, FRAGMENT_SIZE, Gamestate,
    InlineAreaMask, MAX_MSGLEN, MSG_HDATA, MsgReader, MsgWriter, NetClient, NetClientConfig,
    NetSource, Netchan, OOB_HEADER, PLAYER_STATE_FIELDS, PlayerState, ProtocolProfile, Snapshot,
    SvcOp, TrajectoryType, UdpTransport, UdpTransportConfig, UserCmd, angle2short,
    build_connect_packet, build_getchallenge, build_getservers_84, build_oob_print, buttons,
    compress_slice, decompress_slice, msg_hash_key, msg_huffman, netchan_decode, netchan_encode,
    parse_challenge_response, parse_connect_packet, parse_getservers_response,
    parse_status_response, read_delta_usercmd_key, short2angle, write_download_block,
    write_gamestate, write_snapshot,
};
use etgold_vfs::{UdpBlockStatus, UdpDownloadSession, Vfs, VfsConfig};
use glam::Vec3;

#[test]
fn golden_huffman_and_bitstream_vectors() {
    // Verify canonical table invariants from Wolfenstein: ET qcommon/msg.c.
    assert_eq!(MSG_HDATA.len(), 256);
    assert_eq!(MSG_HDATA[0], 250_315);
    assert_eq!(MSG_HDATA[1], 41_193);
    assert_eq!(MSG_HDATA[71], 1_524);
    assert_eq!(MSG_HDATA[255], 13_504);

    // Pre-seeded msg_huffman tree must deterministically encode/decode identical sequences.
    let huff = msg_huffman();
    let sample = b"\x00\x00\x00\x01\x02hello Protocol 84!\xff\xfe\x00";
    let mut enc = vec![0u8; 128];
    let mut wbit = 0usize;
    let max_bits = enc.len() << 3;
    for &b in sample {
        huff.offset_transmit(b, &mut enc, &mut wbit, max_bits)
            .unwrap();
    }
    let mut rbit = 0usize;
    let mut dec = Vec::new();
    for _ in 0..sample.len() {
        let sym = huff.offset_receive(&enc, &mut rbit, wbit).unwrap().unwrap();
        dec.push(sym);
    }
    assert_eq!(dec, sample);
    assert_eq!(rbit, wbit);

    // Dynamic adaptive Huffman (OOB connect) compresses realistic userinfo strings cleanly.
    let raw = br#""\protocol\84\qport\27961\challenge\99999\name\ETGoldPlayer\rate\25000\snaps\20\cl_anonymous\0\cl_punkbuster\0\cg_predictItems\1\cg_uinfo\13 0 30\cl_wwwDownload\1\cl_guid\00000000000000000000000000000000\etVersion\ET 2.60b linux-i386\protocol\84""#;
    let compressed = compress_slice(raw).unwrap();
    assert!(
        compressed.len() < raw.len(),
        "expected adaptive Huffman compression: {} >= {}",
        compressed.len(),
        raw.len()
    );
    assert_eq!(decompress_slice(&compressed, 4096).unwrap(), raw);

    // Mixed bitstream packing (raw non-aligned + Huffman aligned + negative sign-extended + float).
    let mut w = MsgWriter::new(512);
    w.write_bits(0b101, 3).unwrap();
    w.write_bits(513, 10).unwrap();
    w.write_bits(-77, -8).unwrap();
    w.write_bits(-12345, -16).unwrap();
    w.write_float(-42.125).unwrap();
    w.write_angle16(-135.0).unwrap();
    let buf = w.into_bytes();

    let mut r = MsgReader::new(&buf);
    assert_eq!(r.read_bits(3).unwrap(), 0b101);
    assert_eq!(r.read_bits(10).unwrap(), 513);
    assert_eq!(r.read_bits(-8).unwrap(), -77);
    assert_eq!(r.read_bits(-16).unwrap(), -12345);
    assert_eq!(r.read_float().unwrap(), -42.125);
    assert!((r.read_angle16().unwrap() + 135.0).abs() < 0.02);
    assert!((short2angle(angle2short(45.0)) - 45.0).abs() < 0.02);
}

#[test]
fn golden_protocol_field_counts_and_oob_packets() {
    assert_eq!(ENTITY_STATE_FIELDS.len(), 71);
    assert_eq!(PLAYER_STATE_FIELDS.len(), 77);
    assert_eq!(ProtocolProfile::Et260b.protocol_version(), 84);
    assert_eq!(ProtocolProfile::EtLegacy.protocol_version(), 84);
    assert!(ProtocolProfile::Et260b.strip_high_ascii());
    assert!(!ProtocolProfile::EtLegacy.strip_high_ascii());

    assert_eq!(
        build_getservers_84(),
        b"\xff\xff\xff\xffgetservers 84 full empty"
    );
    assert_eq!(build_getchallenge(), b"\xff\xff\xff\xffgetchallenge");

    // Master server response with 2 IPv4 servers + EOT.
    let mut master_pkt = Vec::new();
    master_pkt.extend_from_slice(&OOB_HEADER);
    master_pkt.extend_from_slice(b"getserversResponse");
    master_pkt.push(b'\\');
    master_pkt.extend_from_slice(&[127, 0, 0, 1]);
    master_pkt.extend_from_slice(&27969u16.to_be_bytes());
    master_pkt.push(b'\\');
    master_pkt.extend_from_slice(&[8, 8, 8, 8]);
    master_pkt.extend_from_slice(&27960u16.to_be_bytes());
    master_pkt.extend_from_slice(b"\\EOT\0\0\0");

    let list = parse_getservers_response(&master_pkt).unwrap();
    assert_eq!(
        list,
        vec![
            SocketAddr::from(([127, 0, 0, 1], 27969)),
            SocketAddr::from(([8, 8, 8, 8], 27960)),
        ]
    );

    let status_raw = b"\xff\xff\xff\xffstatusResponse\n\\sv_hostname\\^2ETGold\\mapname\\oasis\\sv_pure\\1\n250 18 \"^1PlayerOne\"\n";
    let status =
        parse_status_response(status_raw, SocketAddr::from(([127, 0, 0, 1], 27969)), 12).unwrap();
    assert_eq!(status.info.get("mapname"), Some("oasis"));
    assert_eq!(status.players.len(), 1);
    assert_eq!(status.players[0].score, 250);
    assert_eq!(status.players[0].ping, 18);
    assert_eq!(status.players[0].name, "^1PlayerOne");

    let ch = parse_challenge_response(b"\xff\xff\xff\xffchallengeResponse 424242").unwrap();
    assert_eq!(ch.challenge, 424242);

    let mut ui = InfoString::new();
    ui.set("protocol", "84").unwrap();
    ui.set("challenge", "424242").unwrap();
    ui.set("qport", "27961").unwrap();
    ui.set("name", "Tester").unwrap();
    let connect = build_connect_packet(&ui).unwrap();
    assert_eq!(parse_connect_packet(&connect).unwrap(), ui);
}

#[test]
fn synthetic_full_protocol84_handshake_gamestate_snapshots_usercmd_and_download() {
    let server_sock = UdpTransport::bind(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        UdpTransportConfig::default(),
    )
    .unwrap();
    let server_addr = server_sock.local_addr();

    let cfg = NetClientConfig {
        qport: 27965,
        packet_dup: 1,
        auto_send_cp: true,
        // This synthetic server does not answer the `getinfo` profile-detection step.
        detect_profile: false,
        ..NetClientConfig::default()
    };
    let mut client = NetClient::new(SocketAddr::from(([127, 0, 0, 1], 0)), cfg).unwrap();

    // 1. Client starts handshake -> getchallenge.
    client.connect(server_addr).unwrap();
    assert_eq!(client.state(), ConnectionState::Challenging);

    let mut sbuf = vec![0u8; MAX_MSGLEN];
    let (n, client_addr) = server_sock
        .recv_with_timeout(&mut sbuf, Duration::from_secs(1))
        .unwrap()
        .expect("server should receive getchallenge");
    assert_eq!(&sbuf[..n], b"\xff\xff\xff\xffgetchallenge");

    // 2. Server replies with challengeResponse.
    let challenge = 0x1A2B_3C4D_i32;
    server_sock
        .send_to(
            &build_oob_print(&format!("challengeResponse {challenge} 1")),
            client_addr,
        )
        .unwrap();

    let events = poll_until(&mut client, Duration::from_secs(1), |evs| {
        evs.iter()
            .any(|e| matches!(e, ClientEvent::ChallengeReceived(_)))
    });
    assert_eq!(client.state(), ConnectionState::Connecting);
    assert_eq!(client.challenge(), challenge);
    // ET:Legacy's optional `onlyVisibleClients` argument is decoded and kept.
    let received = ChallengeResponse {
        challenge,
        only_visible_clients: true,
    };
    assert!(events.contains(&ClientEvent::ChallengeReceived(received)));
    assert!(client.only_visible_clients());

    // 3. Server receives Huffman-compressed connect packet and replies connectResponse.
    let (n, _) = server_sock
        .recv_with_timeout(&mut sbuf, Duration::from_secs(1))
        .unwrap()
        .expect("server should receive connect packet");
    let parsed_ui = parse_connect_packet(&sbuf[..n]).unwrap();
    assert_eq!(parsed_ui.get("protocol"), Some("84"));
    assert_eq!(parsed_ui.get("qport"), Some("27965"));
    assert_eq!(parsed_ui.get("challenge"), Some("439041101"));

    server_sock
        .send_to(&build_oob_print("connectResponse"), client_addr)
        .unwrap();

    let _ = poll_until(&mut client, Duration::from_secs(1), |evs| {
        evs.iter().any(|e| {
            matches!(
                e,
                ClientEvent::StateChanged {
                    to: ConnectionState::Connected,
                    ..
                }
            )
        })
    });
    assert_eq!(client.state(), ConnectionState::Connected);

    // 4. Server receives initial client Netchan packet.
    let mut sv_netchan = Netchan::new(NetSource::Server, 0);
    let (n, _) = server_sock
        .recv_with_timeout(&mut sbuf, Duration::from_secs(1))
        .unwrap()
        .expect("server should receive initial netchan packet");
    let pkt = sv_netchan.process(&sbuf[..n]).unwrap().unwrap();
    assert_eq!(pkt.sequence, 1);

    // 5. Server sends a >16 KiB fragmented, XOR-scrambled svc_gamestate.
    let server_id = 777;
    let checksum_feed = 0x55AA_3311_i32;
    let mut configstrings = BTreeMap::new();
    configstrings.insert(0, r"\mapname\oasis\sv_hostname\MockET".to_owned());
    configstrings.insert(1, format!(r"\sv_serverid\{server_id}\sv_fps\20\sv_pure\0"));
    // Populate many configstrings so the serialized gamestate exceeds 16 KiB and exercises
    // multi-fragment Netchan transmission and reassembly.
    for idx in 10u16..280u16 {
        configstrings.insert(
            idx,
            format!(
                "models/mapobjects/prop_{idx:03}/mesh_variant_long_asset_path_0123456789abcdef.md3"
            ),
        );
    }

    let baseline_ent = EntityState {
        number: 5,
        e_type: 4, // ET_MOVER
        pos: etgold_net::Trajectory {
            tr_type: TrajectoryType::Stationary,
            tr_type_raw: TrajectoryType::Stationary.as_i32(),
            tr_time: 0,
            tr_duration: 0,
            tr_base: Vec3::new(100.0, 200.0, 300.0),
            tr_delta: Vec3::ZERO,
        },
        solid: 0x00ff_ffff,
        modelindex: 2,
        ..EntityState::default()
    };

    let mut baselines = BTreeMap::new();
    baselines.insert(5u16, baseline_ent);

    let gs = Gamestate {
        server_command_sequence: 1,
        configstrings,
        baselines: baselines.clone(),
        client_num: 3,
        checksum_feed,
    };

    let mut gs_writer = MsgWriter::new(MAX_MSGLEN);
    gs_writer.write_long(0).unwrap(); // reliable_acknowledge = 0
    write_gamestate(&mut gs_writer, &gs, ProtocolProfile::EtLegacy).unwrap();
    gs_writer.write_byte(SvcOp::Eof as u8).unwrap();
    let mut gs_payload = gs_writer.into_bytes();
    assert!(
        gs_payload.len() > 16 * 1024 && gs_payload.len() > FRAGMENT_SIZE * 2,
        "expected >16 KiB fragmented gamestate, got {} bytes",
        gs_payload.len()
    );

    let gs_seq = sv_netchan.outgoing_sequence;
    // Server encodes with `challenge ^ sequence` and client reliable command[0] ("").
    netchan_decode(&mut gs_payload, challenge, gs_seq, "", false);
    for dgram in sv_netchan.transmit_all(&gs_payload).unwrap() {
        server_sock.send_to(&dgram, client_addr).unwrap();
    }

    let gs_events = poll_until(&mut client, Duration::from_secs(1), |evs| {
        evs.iter().any(|e| matches!(e, ClientEvent::Gamestate(_)))
    });
    assert_eq!(client.state(), ConnectionState::Primed);
    assert_eq!(client.server_id(), server_id);
    assert_eq!(client.client_num(), 3);
    assert_eq!(client.checksum_feed(), checksum_feed);
    let received_gs = gs_events
        .iter()
        .find_map(|e| match e {
            ClientEvent::Gamestate(g) => Some(g),
            _ => None,
        })
        .expect("gamestate event expected");
    assert_eq!(received_gs.baselines.get(&5), Some(&baseline_ent));
    // Every one of the 272 configstrings survived the >16 KiB fragmented reassembly.
    assert_eq!(received_gs.configstrings.len(), 272);
    assert_eq!(*received_gs, gs);

    // 6. Server receives client's auto-sent `cp 777` reliable command packet and descrambles it!
    let (n, _) = server_sock
        .recv_with_timeout(&mut sbuf, Duration::from_secs(1))
        .unwrap()
        .expect("server should receive cp packet");
    let mut cp_pkt = sv_netchan.process(&sbuf[..n]).unwrap().unwrap();
    assert!(cp_pkt.payload.len() > CL_ENCODE_START);
    // Descramble client payload using server_id, message_ack (gs_seq), and server_commands[1] ("").
    netchan_encode(&mut cp_pkt.payload, challenge, server_id, gs_seq, "", false);
    let mut cr = MsgReader::new(&cp_pkt.payload);
    assert_eq!(cr.read_long().unwrap(), server_id);
    assert_eq!(cr.read_long().unwrap(), gs_seq);
    assert_eq!(cr.read_long().unwrap(), 1); // server_command_sequence
    assert_eq!(cr.read_byte().unwrap(), ClcOp::ClientCommand as u8);
    let client_cmd_seq = cr.read_long().unwrap();
    let client_cmd_str = cr.read_string().unwrap();
    assert_eq!(client_cmd_seq, 1);
    assert_eq!(client_cmd_str, format!("cp {server_id} @ {checksum_feed}"));
    assert_eq!(cr.read_byte().unwrap(), ClcOp::Eof as u8);

    // 7. Server sends svc_serverCommand + initial uncompressed svc_snapshot (seq 2) acknowledging
    //    client command 1 ("cp 777")!
    let mut ps1_stats = [0i16; etgold_net::MAX_STATS];
    ps1_stats[0] = 100; // health
    let mut ps1_clip = [0i16; etgold_net::MAX_WEAPONS];
    ps1_clip[8] = 30;
    let ps1 = PlayerState {
        command_time: 1000,
        origin: Vec3::new(64.0, 128.0, 24.0),
        viewangles: Vec3::new(0.0, 90.0, 0.0),
        client_num: 3,
        stats: ps1_stats,
        ammoclip: ps1_clip,
        ..PlayerState::default()
    };

    let mut ent5_snap1 = baseline_ent;
    ent5_snap1.pos.tr_base = Vec3::new(110.0, 200.0, 300.0);

    let ent12_snap1 = EntityState {
        number: 12,
        e_type: 1, // ET_PLAYER
        pos: etgold_net::Trajectory {
            tr_base: Vec3::new(500.0, -250.5, 32.0),
            ..etgold_net::Trajectory::default()
        },
        weapon: 8,
        ..EntityState::default()
    };

    let snap1_seq = sv_netchan.outgoing_sequence;
    let snap1 = Snapshot {
        server_time: 1050,
        message_num: snap1_seq,
        delta_num: -1,
        snap_flags: 0,
        area_mask: InlineAreaMask::from_slice(&[0xFF, 0x0F]),
        player_state: ps1.clone(),
        entities: vec![ent5_snap1, ent12_snap1],
        server_command_num: 2,
        valid: true,
    };

    let server_cmd_2 = r#"print "Welcome to ETGold\n""#;
    let mut s1_writer = MsgWriter::new(MAX_MSGLEN);
    s1_writer.write_long(client_cmd_seq).unwrap(); // ack client cmd 1 ("cp 777")
    s1_writer.write_byte(SvcOp::ServerCommand as u8).unwrap();
    s1_writer.write_long(2).unwrap();
    s1_writer.write_string(server_cmd_2).unwrap();
    write_snapshot(
        &mut s1_writer,
        &snap1,
        None,
        &baselines,
        ProtocolProfile::EtLegacy,
    )
    .unwrap();
    s1_writer.write_byte(SvcOp::Eof as u8).unwrap();
    let mut s1_payload = s1_writer.into_bytes();
    assert!(s1_payload.len() > CL_DECODE_START);
    // Server XORs using client_commands[1] = "cp 777"!
    netchan_decode(
        &mut s1_payload,
        challenge,
        snap1_seq,
        &client_cmd_str,
        false,
    );
    for dgram in sv_netchan.transmit_all(&s1_payload).unwrap() {
        server_sock.send_to(&dgram, client_addr).unwrap();
    }

    let s1_events = poll_until(&mut client, Duration::from_secs(1), |evs| {
        evs.iter().any(|e| matches!(e, ClientEvent::Snapshot(_)))
    });
    assert_eq!(client.state(), ConnectionState::Active);
    let got_snap1 = s1_events
        .iter()
        .find_map(|e| match e {
            ClientEvent::Snapshot(s) => Some(s),
            _ => None,
        })
        .unwrap();
    assert!(got_snap1.valid);
    // The reliable `svc_serverCommand` in front of the snapshot is delivered too.
    let welcome = ClientEvent::ServerCommand {
        sequence: 2,
        command: server_cmd_2.to_owned(),
    };
    assert!(s1_events.contains(&welcome), "{s1_events:?}");
    assert_eq!(got_snap1.server_time, 1050);
    assert_eq!(got_snap1.player_state, ps1);
    assert_eq!(got_snap1.entities, vec![ent5_snap1, ent12_snap1]);

    // 8. Server sends delta snapshot (seq 3) updating ent 5, removing ent 12, adding ent 20!
    let mut ps2 = ps1.clone();
    ps2.command_time = 1100;
    ps2.origin = Vec3::new(96.0, 128.0, 24.0);
    ps2.ammoclip[8] = 29;

    let ent20 = EntityState {
        number: 20,
        e_type: 3, // ET_MISSILE
        pos: etgold_net::Trajectory {
            tr_type: TrajectoryType::Gravity,
            tr_type_raw: TrajectoryType::Gravity.as_i32(),
            tr_time: 0,
            tr_duration: 0,
            tr_base: Vec3::new(120.0, 128.0, 48.0),
            tr_delta: Vec3::new(400.0, 0.0, 150.0),
        },
        ..EntityState::default()
    };

    let snap2_seq = sv_netchan.outgoing_sequence;
    let snap2 = Snapshot {
        server_time: 1100,
        message_num: snap2_seq,
        delta_num: snap1_seq,
        snap_flags: 0,
        area_mask: InlineAreaMask::from_slice(&[0xFF, 0x0F]),
        player_state: ps2.clone(),
        entities: vec![ent5_snap1, ent20],
        server_command_num: 2,
        valid: true,
    };

    let mut s2_writer = MsgWriter::new(MAX_MSGLEN);
    s2_writer.write_long(client_cmd_seq).unwrap();
    write_snapshot(
        &mut s2_writer,
        &snap2,
        Some(&snap1),
        &baselines,
        ProtocolProfile::EtLegacy,
    )
    .unwrap();
    s2_writer.write_byte(SvcOp::Eof as u8).unwrap();
    let mut s2_payload = s2_writer.into_bytes();
    netchan_decode(
        &mut s2_payload,
        challenge,
        snap2_seq,
        &client_cmd_str,
        false,
    );
    for dgram in sv_netchan.transmit_all(&s2_payload).unwrap() {
        server_sock.send_to(&dgram, client_addr).unwrap();
    }

    let s2_events = poll_until(&mut client, Duration::from_secs(1), |evs| {
        evs.iter().any(|e| matches!(e, ClientEvent::Snapshot(_)))
    });
    let got_snap2 = s2_events
        .iter()
        .find_map(|e| match e {
            ClientEvent::Snapshot(s) => Some(s),
            _ => None,
        })
        .unwrap();
    assert!(got_snap2.valid);
    assert_eq!(got_snap2.delta_num, snap1_seq);
    assert_eq!(got_snap2.player_state, ps2);
    assert_eq!(got_snap2.entities, vec![ent5_snap1, ent20]);

    // 9. Client pushes two UserCmds and sends clc_move; server descrambles and decodes both!
    let mut cmd1 = UserCmd {
        server_time: 1108,
        buttons: buttons::BUTTON_SPRINT,
        wbuttons: 0,
        weapon: 8,
        flags: 0,
        angles: [0; 3],
        forward_move: 127,
        right_move: 0,
        up_move: 0,
        double_tap: 0,
        ident_client: 0,
    };
    cmd1.set_view_angles(0.0, 90.0, 0.0);

    let mut cmd2 = UserCmd {
        server_time: 1116,
        buttons: buttons::BUTTON_ATTACK | buttons::BUTTON_SPRINT,
        wbuttons: buttons::WBUTTON_LEANRIGHT,
        weapon: 8,
        flags: 0,
        angles: [0; 3],
        forward_move: 127,
        right_move: 64,
        up_move: 0,
        double_tap: 2,
        ident_client: 0,
    };
    cmd2.set_view_angles(-5.0, 92.5, 0.0);

    client.push_usercmd(cmd1);
    client.push_usercmd(cmd2);
    client.send_packet(false).unwrap();

    let (n, _) = server_sock
        .recv_with_timeout(&mut sbuf, Duration::from_secs(1))
        .unwrap()
        .expect("server should receive clc_move packet");
    let mut mv_pkt = sv_netchan.process(&sbuf[..n]).unwrap().unwrap();
    // Client XORs with server_commands[2] = server_cmd_2!
    netchan_encode(
        &mut mv_pkt.payload,
        challenge,
        server_id,
        snap2_seq,
        server_cmd_2,
        false,
    );

    let mut mr = MsgReader::new(&mv_pkt.payload);
    assert_eq!(mr.read_long().unwrap(), server_id);
    assert_eq!(mr.read_long().unwrap(), snap2_seq);
    assert_eq!(mr.read_long().unwrap(), 2);
    assert_eq!(mr.read_byte().unwrap(), ClcOp::Move as u8);
    assert_eq!(mr.read_byte().unwrap(), 2); // 2 usercmds
    let key = checksum_feed ^ snap2_seq ^ msg_hash_key(server_cmd_2, 32, false);
    let dec1 = read_delta_usercmd_key(&mut mr, key, &UserCmd::default()).unwrap();
    let dec2 = read_delta_usercmd_key(&mut mr, key, &dec1).unwrap();
    assert_eq!(dec1, cmd1);
    assert_eq!(dec2, cmd2);
    assert_eq!(mr.read_byte().unwrap(), ClcOp::Eof as u8);

    // 10. Server sends svc_download blocks -> fed into etgold_vfs::UdpDownloadSession.
    let tmp_home = std::env::temp_dir().join(format!("etgold-net-dl-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_home);
    let mut dl_session =
        UdpDownloadSession::start(&tmp_home, "etmain/test_dl.pk3", 1024 * 1024).unwrap();

    let chunk0 = b"PK\x03\x04first-block-data".to_vec();
    let chunk1 = b"-second-block-data".to_vec();
    let blocks = [
        DownloadBlock {
            block: 0,
            total_size: Some((chunk0.len() + chunk1.len()) as i32),
            data: chunk0.clone(),
        },
        DownloadBlock {
            block: 1,
            total_size: None,
            data: chunk1.clone(),
        },
        DownloadBlock {
            block: 2,
            total_size: None,
            data: Vec::new(), // EOF
        },
    ];

    for blk in &blocks {
        let dl_seq = sv_netchan.outgoing_sequence;
        let mut dw = MsgWriter::new(MAX_MSGLEN);
        dw.write_long(client_cmd_seq).unwrap();
        write_download_block(&mut dw, blk).unwrap();
        dw.write_byte(SvcOp::Eof as u8).unwrap();
        let mut dp = dw.into_bytes();
        netchan_decode(&mut dp, challenge, dl_seq, &client_cmd_str, false);
        for dgram in sv_netchan.transmit_all(&dp).unwrap() {
            server_sock.send_to(&dgram, client_addr).unwrap();
        }

        let dl_events = poll_until(&mut client, Duration::from_secs(1), |evs| {
            evs.iter().any(|e| matches!(e, ClientEvent::Download(_)))
        });
        let got_blk = dl_events
            .into_iter()
            .find_map(|e| match e {
                ClientEvent::Download(DownloadMessage::Block(b)) => Some(b),
                _ => None,
            })
            .unwrap();
        assert_eq!(got_blk, *blk);

        let status = got_blk.apply_to_session(&mut dl_session).unwrap();
        if blk.data.is_empty() {
            assert!(matches!(status, UdpBlockStatus::Completed { .. }));
        } else {
            assert!(matches!(status, UdpBlockStatus::InProgress { .. }));
        }
    }

    let written = std::fs::read(dl_session.target_path()).unwrap();
    let mut expected = chunk0;
    expected.extend_from_slice(&chunk1);
    assert_eq!(written, expected);
    let _ = std::fs::remove_dir_all(&tmp_home);
}

/// Live handshake against `etlded`. `ETGOLD_TEST_SERVER=host:port` targets an
/// already running server, which then must answer; otherwise `ETGOLD_LIVE=1` /
/// `ETGOLD_REQUIRE_LIVE=1` start an `sv_pure 1` server through `live_support`, and by default
/// the test prints a `SKIP` banner.
#[test]
fn live_etlded_handshake_and_snapshots_if_configured() {
    let test = "live_etlded_handshake_and_snapshots_if_configured";
    let _serial = live_support::serial();
    let explicit = std::env::var("ETGOLD_TEST_SERVER")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let mut et_dir = std::env::var("ETGOLD_ET_DIR").map_or_else(
        |_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("etlegacy"),
        PathBuf::from,
    );
    let mut _server = None;
    let server_addr: SocketAddr = if let Some(val) = explicit {
        val.trim()
            .parse()
            .expect("ETGOLD_TEST_SERVER must be a valid SocketAddr like 127.0.0.1:27969")
    } else {
        let Some(env) = live_support::live_env(test) else {
            return;
        };
        let options = live_support::ServerOptions {
            sv_pure: 1,
            ..live_support::ServerOptions::default()
        };
        let server = live_support::EtldedServer::start(&env, &options);
        et_dir = env.et_dir;
        let addr = server.addr;
        _server = Some(server);
        addr
    };

    // The server was asked for explicitly or started here: silence is a failure, not a skip.
    let status = live_support::query_status(server_addr, 5)
        .unwrap_or_else(|| panic!("no getstatus reply from {server_addr}"));
    assert_eq!(status.info.get("protocol"), Some("84"));
    assert!(status.info.get("mapname").is_some(), "{:?}", status.info);

    let cfg = NetClientConfig {
        auto_send_cp: false,
        ..NetClientConfig::default()
    };
    let mut client = NetClient::bind_ephemeral(cfg).unwrap();
    client.connect(server_addr).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut got_gamestate = false;
    let mut snapshot_count = 0usize;

    let mut vfs = if et_dir.join("etmain").is_dir() {
        Vfs::mount(VfsConfig::new(&et_dir, &et_dir, "etmain")).ok()
    } else {
        None
    };

    let mut cp_queued = false;
    while Instant::now() < deadline && snapshot_count < 3 {
        let events = client.poll().unwrap();
        for ev in events {
            match ev {
                ClientEvent::Gamestate(gs) => {
                    got_gamestate = true;
                    if let Some(vfs_ref) = &mut vfs {
                        let fs_game = gs
                            .system_info()
                            .get("fs_game")
                            .unwrap_or("etmain")
                            .to_owned();
                        if fs_game != "etmain"
                            && let Ok(mod_vfs) =
                                Vfs::mount(VfsConfig::new(&et_dir, &et_dir, &fs_game))
                        {
                            *vfs_ref = mod_vfs;
                        }
                        gs.apply_to_vfs(vfs_ref);
                        // Reference maps/oasis.bsp from pak0.pk3 so etlded verifies our real MD4/CRC32 pure checksum!
                        let _ = vfs_ref.read_bytes("maps/oasis.bsp");
                        client.send_cp_from_vfs(vfs_ref).unwrap();
                    } else {
                        client
                            .queue_reliable_command(format!(
                                "cp {} @ {}",
                                gs.server_id(),
                                gs.checksum_feed
                            ))
                            .unwrap();
                    }
                    cp_queued = true;
                }
                ClientEvent::Snapshot(snap) if snap.valid => {
                    snapshot_count += 1;
                }
                ClientEvent::Disconnected(reason) => {
                    panic!("live etlded unexpectedly disconnected: {reason:?}");
                }
                _ => {}
            }
        }
        // `CL_CreateNewCommands` + `CL_WritePacket` exactly as the game loop does once `cp` is
        // queued: one usercmd per frame from `usercmd_server_time`, also while primed with no
        // snapshot. etlded only puts us into the world (and starts sending snapshots) when the
        // first usercmd arrives; there is deliberately no primed-only pump here.
        if cp_queued && let Some(server_time) = client.usercmd_server_time() {
            client.push_usercmd(UserCmd {
                server_time,
                ..UserCmd::default()
            });
            client.send_packet(false).unwrap();
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    // The `getinfo` handshake step picks the dialect from the server user agent.
    if status
        .info
        .get("version")
        .is_some_and(|v| v.starts_with(etgold_net::PRODUCT_LABEL))
    {
        assert_eq!(client.config().profile, ProtocolProfile::EtLegacy);
    }
    assert!(got_gamestate, "expected svc_gamestate from live etlded");
    assert_eq!(snapshot_count, 3, "valid snapshots from live etlded");
    assert_eq!(client.state(), ConnectionState::Active);
    let _ = client.disconnect();
}

fn poll_until<F>(client: &mut NetClient, timeout: Duration, mut pred: F) -> Vec<ClientEvent>
where
    F: FnMut(&[ClientEvent]) -> bool,
{
    let deadline = Instant::now() + timeout;
    let mut all = Vec::new();
    while Instant::now() < deadline {
        let batch = client.poll().unwrap();
        all.extend(batch);
        if pred(&all) {
            return all;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    all
}
