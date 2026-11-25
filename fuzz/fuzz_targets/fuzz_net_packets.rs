#![no_main]

//! Untrusted network inputs of `etgold-net` (issue #186). The first input byte selects a mode,
//! the rest is the payload. Multi-datagram modes split the payload into 2-byte little-endian
//! length-prefixed chunks. Seeds live in `fuzz/corpus/fuzz_net_packets/`.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::{Duration, Instant};

use etgold_cvar::CvarRegistry;
use etgold_net::auth::json_get_string;
use etgold_net::oob::parse_motd_response;
use etgold_net::{
    apply_system_info, build_oob_print, compress_slice, decompress_at_offset, decompress_slice,
    is_oob_packet, netchan_decode, netchan_decode_from_header, netchan_encode,
    netchan_encode_from_header, parse_challenge_response, parse_connect_packet,
    parse_connect_response, parse_disconnect, parse_download, parse_gamestate,
    parse_getservers_response, parse_info_response, parse_oob_packet, parse_server_list,
    parse_server_message, parse_status_response, read_delta_entity, read_delta_playerstate,
    read_delta_usercmd_key, read_demo_messages, write_delta_usercmd_key, AuthState, BrowserConfig,
    DemoReader, EntityState, MsgReader, MsgWriter, NetClient, NetClientConfig, NetSource, Netchan,
    ProtocolProfile, ServerBrowser, ServerCommandFilter, ServerPrint, ServerSource, ServerTarget,
    SnapshotHistory, UdpTransport, UdpTransportConfig, UserAgent, UserCmd, CONNECT_HUFFMAN_OFFSET,
    OOB_HEADER, PACKET_BACKUP,
};
use libfuzzer_sys::fuzz_target;

const DUMMY_ADDR: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 27960));
const BLOCK_MASTER: SocketAddr =
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(127, 0, 0, 2), 27950));
const OTHER_ADDR: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 9), 27961));
const LAN_ADDR: SocketAddr =
    SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 20), 27960));
const MAX_DECOMPRESS_OUT: usize = 4096;
const PROFILES: [ProtocolProfile; 2] = [ProtocolProfile::EtLegacy, ProtocolProfile::Et260b];

/// Connectionless commands understood by the client / browser, so mutations start deep in the
/// command parsers instead of having to discover the command names.
const OOB_COMMANDS: [&[u8]; 14] = [
    b"challengeResponse ",
    b"connectResponse",
    b"infoResponse\n",
    b"statusResponse\n",
    b"getserversResponse",
    b"getserversExtResponse",
    b"getBlockedServersResponse",
    b"print\n",
    b"disconnect",
    b"echo ",
    b"motdResponse ",
    b"updateResponse ",
    b"getchallenge",
    b"connect ",
];

/// 2-byte little-endian length-prefixed chunks (at most `max`).
fn chunks(payload: &[u8], max: usize) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while cursor + 2 <= payload.len() && out.len() < max {
        let len = u16::from_le_bytes([payload[cursor], payload[cursor + 1]]) as usize;
        cursor += 2;
        let end = cursor.saturating_add(len).min(payload.len());
        out.push(&payload[cursor..end]);
        cursor = end;
    }
    out
}

fn oob(command: &[u8], rest: &[u8]) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(OOB_HEADER.len() + command.len() + rest.len());
    pkt.extend_from_slice(&OOB_HEADER);
    pkt.extend_from_slice(command);
    pkt.extend_from_slice(rest);
    pkt
}

fn parse_all_oob(packet: &[u8]) {
    let _ = is_oob_packet(packet);
    let _ = parse_oob_packet(packet, DUMMY_ADDR, 15);
    let _ = parse_connect_packet(packet);
    let _ = parse_getservers_response(packet);
    let _ = parse_server_list(packet);
    let _ = parse_status_response(packet, DUMMY_ADDR, 15);
    let _ = parse_info_response(packet, DUMMY_ADDR, 15);
    let _ = parse_challenge_response(packet);
    let _ = parse_connect_response(packet);
    let _ = parse_disconnect(packet);
    let _ = parse_motd_response(packet, "fuzzchallenge");
}

fn fuzz_oob(payload: &[u8]) {
    parse_all_oob(payload);
    // Bare OOB header plus the payload.
    parse_all_oob(&oob(b"", payload));
    // Header plus a known command selected by the first byte.
    if let Some((&sel, rest)) = payload.split_first() {
        let command = OOB_COMMANDS[usize::from(sel) % OOB_COMMANDS.len()];
        parse_all_oob(&oob(command, rest));
    }
}

fn fuzz_netchan(payload: &[u8]) {
    let mut client_chan = Netchan::new_client(27961);
    let mut server_chan = Netchan::new(NetSource::Server, 0);

    // Single-datagram processing on both endpoints.
    let _ = client_chan.process(payload);
    let _ = server_chan.process(payload);

    // Multi-datagram fragment reassembly on both endpoints; reassembled server -> client
    // payloads go through the XOR descrambler and `CL_ParseServerMessage`.
    let profile = PROFILES[payload.first().map_or(0, |b| usize::from(b & 1))];
    let mut multi_client = Netchan::new_client(27961);
    let mut multi_server = Netchan::new(NetSource::Server, 0);
    let mut history = SnapshotHistory::new();
    let mut cmd_seq = 0i32;
    for chunk in chunks(payload, 48) {
        if let Ok(Some(pkt)) = multi_client.process(chunk) {
            let mut decoded = pkt.payload;
            let strip = profile.strip_high_ascii();
            let decoded_ok =
                netchan_decode_from_header(&mut decoded, 0x1234_5678, pkt.sequence, strip, |_| {
                    "team r 1 8"
                })
                .is_ok();
            if decoded_ok {
                let mut reader = MsgReader::new(&decoded);
                let _ = parse_server_message(
                    &mut reader,
                    pkt.sequence,
                    &mut cmd_seq,
                    &mut history,
                    profile,
                );
            }
        }
        if let Ok(Some(pkt)) = multi_server.process(chunk) {
            let mut encoded = pkt.payload;
            let _ = netchan_encode_from_header(&mut encoded, 0x1234_5678, false, |_| "cs 0 \"\"");
        }
    }

    // Exercise XOR scrambling directly and verify involution.
    if payload.len() >= 12 {
        let challenge = i32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
        let seq = i32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
        let body = &payload[8..];

        for strip in [false, true] {
            let mut buf = body.to_vec();
            netchan_decode(&mut buf, challenge, seq, "cp 42 1 2 3 caf\u{e9}%", strip);
            netchan_decode(&mut buf, challenge, seq, "cp 42 1 2 3 caf\u{e9}%", strip);
            assert_eq!(buf, body, "netchan_decode must be an exact XOR involution");

            let mut enc_buf = body.to_vec();
            let ack = seq.wrapping_add(1);
            netchan_encode(&mut enc_buf, challenge, seq, ack, "cs 0 \"\u{e9}\"", strip);
            netchan_encode(&mut enc_buf, challenge, seq, ack, "cs 0 \"\u{e9}\"", strip);
            assert_eq!(
                enc_buf, body,
                "netchan_encode must be an exact XOR involution"
            );
        }

        let mut hdr_dec = body.to_vec();
        let _ = netchan_decode_from_header(&mut hdr_dec, challenge, seq, true, |_| "score");

        let mut hdr_enc = body.to_vec();
        let _ = netchan_encode_from_header(&mut hdr_enc, challenge, false, |_| "print \"hi\"");
    }
}

fn exercise_reader(reader: &mut MsgReader<'_>, data_len: usize) {
    for &bits in &[1, 3, 7, 8, 10, 13, 16, 24, 32, -8, -16, 0] {
        if reader.read_bits(bits).is_err() {
            break;
        }
    }
    let _ = reader.read_byte();
    let _ = reader.read_short();
    let _ = reader.read_long();
    let _ = reader.read_float();
    let _ = reader.read_angle16();
    let _ = reader.read_delta_key(0x55AA_1234, 0, 16);
    let _ = reader.read_delta_key(0x55AA_1234, 0, -8);
    let _ = reader.read_delta_key_float(0x55AA_1234, 0.0);
    let _ = reader.read_data(data_len);
    let _ = reader.read_string();
    let _ = reader.read_string_line();
    let _ = reader.read_big_string();
    reader.set_uncompressed();
    let _ = reader.read_long();
    reader.set_bitstream();
    let _ = reader.read_byte();
}

fn fuzz_huffman_and_msg_reader(payload: &[u8]) {
    let _ = decompress_slice(payload, MAX_DECOMPRESS_OUT);
    let _ = decompress_at_offset(payload, CONNECT_HUFFMAN_OFFSET, MAX_DECOMPRESS_OUT);

    // Adaptive Huffman roundtrip check on bounded inputs.
    if payload.len() <= 2048 {
        if let Ok(compressed) = compress_slice(payload) {
            let restored = decompress_slice(&compressed, 4096)
                .expect("decompress_slice must succeed on compress_slice output");
            assert_eq!(restored, payload);
        }
    }

    // MsgReader in Huffman bitstream mode, with and without 2.60b high-ASCII stripping, and
    // with a wire-controlled `read_data` length.
    let data_len = payload.first().map_or(0, |&b| usize::from(b) * 64);
    for strip in [false, true] {
        let mut reader = MsgReader::new(payload);
        reader.set_strip_high_ascii(strip);
        exercise_reader(&mut reader, data_len);
    }

    // OOB (uncompressed byte-aligned) reader.
    let mut oob_reader = MsgReader::new_oob(payload);
    let _ = oob_reader.read_long();
    let _ = oob_reader.read_short();
    let _ = oob_reader.read_byte();
    let _ = oob_reader.read_data(data_len);
    let _ = oob_reader.read_string();

    // Writer -> reader string roundtrip under both profiles.
    let text = String::from_utf8_lossy(payload);
    for strip in [false, true] {
        let mut w = MsgWriter::new(4 * payload.len() + 64);
        w.set_strip_high_ascii(strip);
        if w.write_big_string(&text).is_ok() && w.write_long(-7).is_ok() {
            let bytes = w.into_bytes();
            let mut r = MsgReader::new(&bytes);
            r.set_strip_high_ascii(strip);
            let _ = r.read_big_string();
            assert_eq!(
                r.read_long().ok(),
                Some(-7),
                "string must not desync the stream"
            );
        }
    }
}

fn fuzz_server_messages(payload: &[u8]) {
    let Some((&start, payload)) = payload.split_first() else {
        return;
    };
    for profile in PROFILES {
        // Direct full server message parse.
        let mut history = SnapshotHistory::new();
        let mut cmd_seq = 0i32;
        let mut reader = MsgReader::new(payload);
        let _ = parse_server_message(&mut reader, 1, &mut cmd_seq, &mut history, profile);

        // Sequential stream of up to 64 messages whose message numbers advance by 1..=8 (the
        // low bits of each chunk length), so delta snapshots reach past the PACKET_BACKUP ring
        // and across gaps that invalidate skipped slots.
        let mut seq_history = SnapshotHistory::new();
        let mut seq_cmd = 0i32;
        let mut msg_num = i32::from(start) * 4;
        for chunk in chunks(payload, 2 * PACKET_BACKUP) {
            msg_num = msg_num.wrapping_add(1 + (chunk.len() % 8) as i32);
            let mut r = MsgReader::new(chunk);
            let _ = parse_server_message(&mut r, msg_num, &mut seq_cmd, &mut seq_history, profile);
        }
    }
}

fn fuzz_gamestate_and_snapshot(payload: &[u8]) {
    let Some((&start, payload)) = payload.split_first() else {
        return;
    };
    for profile in PROFILES {
        let mut gs_reader = MsgReader::new(payload);
        let mut history = SnapshotHistory::new();
        if let Ok(gs) = parse_gamestate(&mut gs_reader, profile) {
            let _ = gs.server_info();
            let _ = gs.system_info();
            let _ = gs.server_id();
            let _ = gs.sv_fps();
            let _ = gs.is_pure();
            let _ = gs.pure_paks();
            history.set_baselines(gs.baselines);
        }

        // Snapshot bodies at message numbers that wrap the 32-entry ring several times.
        let mut msg_num = i32::from(start);
        for chunk in chunks(payload, 2 * PACKET_BACKUP) {
            msg_num = msg_num.wrapping_add(1 + i32::from(chunk.first().copied().unwrap_or(0) % 40));
            let mut snap_reader = MsgReader::new(chunk);
            let _ = history.parse_snapshot(&mut snap_reader, msg_num, 0, profile);
        }
        let mut snap_reader = MsgReader::new(payload);
        let _ = history.parse_snapshot(&mut snap_reader, PACKET_BACKUP as i32 + 1, 0, profile);
    }

    let mut dl_reader = MsgReader::new(payload);
    let _ = parse_download(&mut dl_reader);
}

/// Stateful `NetClient` over loopback: a fake server completes the handshake, then every
/// chunk is delivered as a datagram (`handle_datagram` / `handle_oob`, netchan, XOR,
/// `CL_ParseServerMessage`, `ServerCommandFilter`, downloads, demo recording hooks).
fn fuzz_net_client(payload: &[u8]) {
    let Some((&flags, payload)) = payload.split_first() else {
        return;
    };
    let loopback = SocketAddr::from(([127, 0, 0, 1], 0));
    let Ok(server) = UdpTransport::bind(loopback, UdpTransportConfig::default()) else {
        return;
    };
    let cfg = NetClientConfig {
        profile: PROFILES[usize::from(flags & 1)],
        detect_profile: false,
        auto_send_cp: flags & 2 != 0,
        ..NetClientConfig::default()
    };
    let Ok(mut client) = NetClient::new(loopback, cfg) else {
        return;
    };
    let server_addr = server.local_addr();
    let client_addr = client.local_addr();
    if client.connect(server_addr).is_err() {
        return;
    }
    let _ = server.send_to(&build_oob_print("challengeResponse 4660"), client_addr);
    let _ = client.poll();
    let _ = server.send_to(&build_oob_print("connectResponse"), client_addr);
    let _ = client.poll();
    for chunk in chunks(payload, 32) {
        // Chunks starting with 0xFF are sent as connectionless commands.
        let datagram = match chunk.split_first() {
            Some((&0xFF, rest)) if !rest.is_empty() => {
                let command = OOB_COMMANDS[usize::from(rest[0]) % OOB_COMMANDS.len()];
                oob(command, &rest[1..])
            }
            _ => chunk.to_vec(),
        };
        if server.send_to(&datagram, client_addr).is_err() {
            break;
        }
        let _ = client.poll();
        let _ = client.build_client_packet(false);
    }
    let _ = client.drain_snapshot_stats();
    let _ = client.take_auth_commands();
}

fn fuzz_server_command_filter(payload: &[u8]) {
    let text = String::from_utf8_lossy(payload);
    let mut filter = ServerCommandFilter::new();
    let mut seq = 0i32;
    for line in text.split('\n').take(512) {
        // Replays, in-order commands and gaps (cycled-out reliable commands).
        seq = match line.len() % 4 {
            0 => seq,
            1 | 2 => seq.wrapping_add(1),
            _ => seq.wrapping_add(70),
        };
        let _ = filter.process(seq, line);
    }
    filter.reset(seq);
    let _ = filter.last_executed();
}

fn fuzz_demo(payload: &[u8]) {
    let _ = read_demo_messages(payload);
    for profile in PROFILES {
        let Ok(mut reader) = DemoReader::from_bytes(payload, profile) else {
            continue;
        };
        let _ = reader.info().duration_ms();
        let _ = reader.keyframe_times();
        for _ in 0..512 {
            match reader.read_message() {
                Ok(Some(_)) => {}
                _ => break,
            }
        }
        let (start, end) = reader.current_range();
        let mid = (i64::from(start) + i64::from(end)) / 2;
        let _ = reader.seek(mid as i32);
        let _ = reader.seek(start);
        let _ = reader.clip(start, end);
        reader.restart();
        let _ = reader.read_until(end);
    }
}

fn fuzz_browser(payload: &[u8]) {
    let mut browser = ServerBrowser::new(BrowserConfig::default());
    let t0 = Instant::now();
    browser.refresh_global(&[DUMMY_ADDR], Some(BLOCK_MASTER), t0);
    browser.refresh_lan(t0);
    browser.add_server(OTHER_ADDR, ServerSource::Manual);
    browser.request_status(OTHER_ADDR, t0);
    let challenge = browser.challenge().to_owned();
    let sources = [DUMMY_ADDR, BLOCK_MASTER, OTHER_ADDR, LAN_ADDR];
    for (i, chunk) in chunks(payload, 64).into_iter().enumerate() {
        let Some((&sel, rest)) = chunk.split_first() else {
            continue;
        };
        let from = sources[usize::from(sel & 3)];
        // Optionally authenticate the reply with the browser's real challenge.
        let datagram = match sel >> 2 {
            0 => oob(
                format!("infoResponse\n\\challenge\\{challenge}").as_bytes(),
                rest,
            ),
            1 => oob(
                format!("statusResponse\n\\challenge\\{challenge}").as_bytes(),
                rest,
            ),
            n => {
                let command = OOB_COMMANDS[usize::from(n) % OOB_COMMANDS.len()];
                oob(command, rest)
            }
        };
        let now = t0 + Duration::from_millis(i as u64 * 37);
        let _ = browser.handle_packet(from, &datagram, now);
        let _ = browser.handle_packet(from, chunk, now);
        browser.poll(now);
        let _ = browser.take_outgoing();
        let _ = browser.take_events();
    }
    let _ = browser.servers().len();
}

fn fuzz_text_parsers(payload: &[u8]) {
    let text = String::from_utf8_lossy(payload);
    let _ = UserAgent::parse(&text).profile();
    let _ = ServerTarget::parse(&text);
    let print = ServerPrint::classify(&text);
    let _ = (print.is_error(), print.user_message());
    let mut cvars = CvarRegistry::new();
    let _ = apply_system_info(&mut cvars, &text);
    for key in ["token", "username", "message", "status", ""] {
        let _ = json_get_string(&text, key);
    }
    let auth = AuthState {
        server: "https://auth.example.invalid".to_owned(),
        token: "token".to_owned(),
        username: "user".to_owned(),
    };
    let _ = auth.server_command(&text);
    let mut prefixed = b"auth-srv ".to_vec();
    prefixed.extend_from_slice(payload);
    let _ = auth.server_command(&String::from_utf8_lossy(&prefixed));
    let headers: [&[u8]; 4] = [
        b"getserversResponse",
        b"getserversExtResponse",
        b"getBlockedServersResponse",
        b"motdResponse ",
    ];
    for header in headers {
        let pkt = oob(header, payload);
        let _ = parse_server_list(&pkt);
        let _ = parse_motd_response(&pkt, "fuzzchallenge");
    }
}

fn fuzz_deltas(payload: &[u8]) {
    if payload.len() < 4 {
        return;
    }
    let key = i32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let body = &payload[4..];
    for profile in PROFILES {
        let mut r = MsgReader::new(body);
        let mut from = UserCmd::default();
        for _ in 0..32 {
            let Ok(cmd) = read_delta_usercmd_key(&mut r, key, &from) else {
                break;
            };
            // Whatever decodes must re-encode to the same command.
            let mut w = MsgWriter::new(256);
            write_delta_usercmd_key(&mut w, key, &from, &cmd).expect("re-encode usercmd");
            let bytes = w.into_bytes();
            let again = read_delta_usercmd_key(&mut MsgReader::new(&bytes), key, &from);
            assert_eq!(again.ok(), Some(cmd), "usercmd delta must roundtrip");
            from = cmd;
        }
        let mut r = MsgReader::new(body);
        let _ = read_delta_playerstate(&mut r, None, profile);
        let mut r = MsgReader::new(body);
        let _ = read_delta_entity(&mut r, &EntityState::default(), 1, profile);
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&mode, payload)) = data.split_first() else {
        return;
    };

    match mode % 11 {
        0 => fuzz_oob(payload),
        1 => fuzz_netchan(payload),
        2 => fuzz_huffman_and_msg_reader(payload),
        3 => fuzz_server_messages(payload),
        4 => fuzz_gamestate_and_snapshot(payload),
        5 => fuzz_net_client(payload),
        6 => fuzz_server_command_filter(payload),
        7 => fuzz_demo(payload),
        8 => fuzz_browser(payload),
        9 => fuzz_text_parsers(payload),
        _ => fuzz_deltas(payload),
    }
});
