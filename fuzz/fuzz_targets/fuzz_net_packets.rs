#![no_main]

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};

use etgold_net::{
    CONNECT_HUFFMAN_OFFSET, MsgReader, NetSource, Netchan, OOB_HEADER, ProtocolProfile,
    SnapshotHistory, compress_slice, decompress_at_offset, decompress_slice, is_oob_packet,
    netchan_decode, netchan_decode_from_header, netchan_encode, netchan_encode_from_header,
    parse_challenge_response, parse_connect_packet, parse_connect_response, parse_disconnect,
    parse_download, parse_gamestate, parse_getservers_response, parse_info_response,
    parse_oob_packet, parse_server_message, parse_status_response,
};
use libfuzzer_sys::fuzz_target;

const DUMMY_ADDR: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 27960));
const MAX_DECOMPRESS_OUT: usize = 4096;

fn fuzz_oob(payload: &[u8]) {
    let _ = is_oob_packet(payload);
    let _ = parse_oob_packet(payload, DUMMY_ADDR, 15);
    let _ = parse_connect_packet(payload);
    let _ = parse_getservers_response(payload);
    let _ = parse_status_response(payload, DUMMY_ADDR, 15);
    let _ = parse_info_response(payload, DUMMY_ADDR, 15);
    let _ = parse_challenge_response(payload);
    let _ = parse_connect_response(payload);
    let _ = parse_disconnect(payload);

    // Also prepend the 0xFFFFFFFF OOB header so mutations immediately exercise command parsers.
    let mut prefixed = Vec::with_capacity(OOB_HEADER.len() + payload.len());
    prefixed.extend_from_slice(&OOB_HEADER);
    prefixed.extend_from_slice(payload);

    let _ = parse_oob_packet(&prefixed, DUMMY_ADDR, 15);
    let _ = parse_connect_packet(&prefixed);
    let _ = parse_getservers_response(&prefixed);
    let _ = parse_status_response(&prefixed, DUMMY_ADDR, 15);
    let _ = parse_info_response(&prefixed, DUMMY_ADDR, 15);
    let _ = parse_challenge_response(&prefixed);
    let _ = parse_connect_response(&prefixed);
    let _ = parse_disconnect(&prefixed);
}

fn fuzz_netchan(payload: &[u8]) {
    let mut client_chan = Netchan::new_client(27961);
    let mut server_chan = Netchan::new(NetSource::Server, 0);

    // Single-datagram processing on both endpoints.
    let _ = client_chan.process(payload);
    let _ = server_chan.process(payload);

    // Multi-datagram fragment reassembly using 2-byte length-prefixed chunks.
    let mut multi_client = Netchan::new_client(27961);
    let mut cursor = 0usize;
    let mut packets_fed = 0usize;
    while cursor + 2 <= payload.len() && packets_fed < 32 {
        let len = u16::from_le_bytes([payload[cursor], payload[cursor + 1]]) as usize;
        cursor += 2;
        let end = cursor.saturating_add(len).min(payload.len());
        let chunk = &payload[cursor..end];
        cursor = end;
        packets_fed += 1;

        if let Ok(Some(pkt)) = multi_client.process(chunk) {
            let mut decoded = pkt.payload;
            let _ = netchan_decode_from_header(&mut decoded, 0x1234_5678, pkt.sequence, false, |_| {
                "team r 1 8"
            });
        }
    }

    // Exercise XOR scrambling directly and verify involution on server->client decode.
    if payload.len() >= 12 {
        let challenge = i32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
        let seq = i32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]);
        let body = &payload[8..];

        let mut buf = body.to_vec();
        netchan_decode(&mut buf, challenge, seq, "cp 42 1 2 3", false);
        netchan_decode(&mut buf, challenge, seq, "cp 42 1 2 3", false);
        assert_eq!(buf, body, "netchan_decode must be an exact XOR involution");

        let mut enc_buf = body.to_vec();
        netchan_encode(&mut enc_buf, challenge, seq, seq.wrapping_add(1), "cs 0 \"\"", false);
        netchan_encode(&mut enc_buf, challenge, seq, seq.wrapping_add(1), "cs 0 \"\"", false);
        assert_eq!(enc_buf, body, "netchan_encode must be an exact XOR involution");

        let mut hdr_dec = body.to_vec();
        let _ = netchan_decode_from_header(&mut hdr_dec, challenge, seq, true, |_| "score");

        let mut hdr_enc = body.to_vec();
        let _ = netchan_encode_from_header(&mut hdr_enc, challenge, false, |_| "print \"hi\"");
    }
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

    // Exercise MsgReader in Huffman bitstream mode across varied bit widths & string reads.
    let mut reader = MsgReader::new(payload);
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
    let _ = reader.read_delta_key_float(0x55AA_1234, 0.0);
    let _ = reader.read_string();
    let _ = reader.read_string_line();
    let _ = reader.read_big_string();
    reader.set_uncompressed();
    let _ = reader.read_long();
    reader.set_bitstream();
    let _ = reader.read_byte();

    // Exercise OOB (uncompressed byte-aligned) reader.
    let mut oob_reader = MsgReader::new_oob(payload);
    let _ = oob_reader.read_long();
    let _ = oob_reader.read_short();
    let _ = oob_reader.read_byte();
    let _ = oob_reader.read_string();
}

fn fuzz_server_messages(payload: &[u8]) {
    for profile in [ProtocolProfile::EtLegacy, ProtocolProfile::Et260b] {
        // Direct full server message parse.
        let mut history = SnapshotHistory::new();
        let mut cmd_seq = 0i32;
        let mut reader = MsgReader::new(payload);
        let _ = parse_server_message(&mut reader, 1, &mut cmd_seq, &mut history, profile);

        // Sequential multi-message stream to exercise delta snapshots against cached history.
        let mut seq_history = SnapshotHistory::new();
        let mut seq_cmd = 0i32;
        let mut cursor = 0usize;
        let mut msg_num = 1i32;
        while cursor + 2 <= payload.len() && msg_num <= 16 {
            let len = u16::from_le_bytes([payload[cursor], payload[cursor + 1]]) as usize;
            cursor += 2;
            let end = cursor.saturating_add(len).min(payload.len());
            let mut r = MsgReader::new(&payload[cursor..end]);
            let _ = parse_server_message(&mut r, msg_num, &mut seq_cmd, &mut seq_history, profile);
            cursor = end;
            msg_num += 1;
        }
    }
}

fn fuzz_gamestate_and_snapshot(payload: &[u8]) {
    for profile in [ProtocolProfile::EtLegacy, ProtocolProfile::Et260b] {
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

        let mut snap_reader = MsgReader::new(payload);
        let _ = history.parse_snapshot(&mut snap_reader, 1, 0, profile);
    }

    let mut dl_reader = MsgReader::new(payload);
    let _ = parse_download(&mut dl_reader);
}

fuzz_target!(|data: &[u8]| {
    let Some((&mode, payload)) = data.split_first() else {
        return;
    };

    match mode % 5 {
        0 => fuzz_oob(payload),
        1 => fuzz_netchan(payload),
        2 => fuzz_huffman_and_msg_reader(payload),
        3 => fuzz_server_messages(payload),
        _ => fuzz_gamestate_and_snapshot(payload),
    }
});
