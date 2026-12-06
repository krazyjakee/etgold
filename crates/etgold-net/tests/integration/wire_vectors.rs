//! Bit-exact Wolfenstein: Enemy Territory / ET:Legacy wire vectors.
//!
//! Every byte string below is a *reference* encoding derived from the ET:Legacy C sources at
//! commit `9a1318e` (`src/qcommon/huffman.c`, `src/qcommon/msg.c`, `src/client/cl_net_chan.c`,
//! `src/server/sv_snapshot.c`, `src/server/sv_client.c`) by an independent, line-by-line
//! transliteration of those functions that shares no code with `etgold-net`. The derivation
//! script lives next to this file (`wire_vectors_derive.py`, run it with
//! `python3 -I wire_vectors_derive.py /path/to/etlegacy` to regenerate every constant). Stock
//! W:ET 2.60b uses the same `msg_hData` table, netfield tables and XOR scramblers, so the
//! vectors cover both protocol profiles; vectors that differ between them (high-ASCII
//! stripping, `Com_IsCompatible(&clc.agent, 0x1)`) are pinned once per profile.
//!
//! Provenance per vector:
//! - `MSG_HUFF_CODES`: root-to-leaf code of every byte in the static message tree built by
//!   `MSG_initHuffman` (`Huff_addRef` once per `msg_hData[i]` count, `send()` bit order).
//! - `CONNECT_HUFF_COMPRESS`: `Huff_Compress(msg, 12)` output (2-byte big-endian length plus the
//!   adaptive stream) for a `connect` userinfo. The input is long enough that `Huff_Compress`'s
//!   `size << 3` output cap is never hit, and the final byte is a partial, fully defined byte.
//! - `*_MSG`, `ENTITY_*`, `PLAYERSTATE_*`, `USERCMDS`, `MIXED_WIDTHS`, `HIGH_ASCII_*`:
//!   `MSG_WriteBits` / `MSG_WriteString` / `MSG_WriteBigString` / `MSG_WriteDeltaEntity` /
//!   `MSG_WriteDeltaPlayerstate` / `MSG_WriteDeltaUsercmdKey` call sequences as issued by
//!   `SV_SendClientGameState`, `SV_WriteSnapshotToClient` + `SV_EmitPacketEntities`,
//!   `SV_UpdateServerCommandsToClient`, `SV_BadDownload` and the `DLTYPE_WWW` redirect in
//!   `SV_SetupDownloadFile`, and `CL_WritePacket`. Only the first `ceil(bits / 8)` bytes are
//!   pinned: when a message ends on a byte boundary C leaves the trailing `cursize` byte
//!   uninitialised.
//! - `*_ENCODED` / `*_DECODED_*`: `CL_Netchan_Encode` / `CL_Netchan_Decode` applied to the
//!   plain messages above (decode runs over the full packet, i.e. from byte 8 of
//!   `sequence + payload`, so the `(i & 1)` key parity is the C one, not ours).
//! - `msg_hash_key` values: `MSG_HashKey(s, 32, strip)` with signed `char` arithmetic.

use std::collections::BTreeMap;

use etgold_net::{
    DownloadBlock, DownloadMessage, EntityState, Gamestate, InlineAreaMask, MAX_STATS, MAX_WEAPONS,
    MsgReader, MsgWriter, PlayerState, ProtocolProfile, ServerEvent, Snapshot, SnapshotHistory,
    SvcOp, Trajectory, TrajectoryType, UserCmd, compress_slice, decompress_slice, msg_hash_key,
    msg_huffman, netchan_decode, netchan_decode_from_header, netchan_encode,
    netchan_encode_from_header, parse_server_message, read_delta_entity, read_delta_playerstate,
    read_delta_usercmd_key, write_delta_entity, write_delta_playerstate, write_delta_usercmd_key,
    write_download_block, write_gamestate, write_snapshot,
};
use glam::Vec3;

const PROFILES: [ProtocolProfile; 2] = [ProtocolProfile::EtLegacy, ProtocolProfile::Et260b];
const CHALLENGE: i32 = 0x1A2B_3C4D;
const CHECKSUM_FEED: i32 = 0x55AA_3311;
const WELCOME: &str = "print \"Welcome to ETGold\\n\"";
const CLIENT_CP: &str = "cp 777 @ 12345";
const HIGH_ASCII_SAY: &str = "say caf\u{e9} 100%";

const MSG_HUFF_CODES: &str = "\
    01 11011 0001001 0011011 10000101 10001000 0000100 111111 \
    10101 0010110 1001011 1101000 1100100 101101 10011100 001101010 \
    1010010 000110100 000011111 000111111 1011101110 1100111111 1101010001 1100010011 \
    001011110 1011000110 1101010100 1100011011 1101011110 11000010 111100100 00101011 \
    111011 1100101100 001000100 1011001101 1010001111 1001111111 1011000011 1011001111 \
    001010010 0011010110 1100110000 0010100000 1000111001 0000111101 001011111 00011110 \
    1110010 11000011 11110111 111010011 11001010 10001101 101100000 100001101 \
    111000000 100011110 100110011 1000100110 1100010010 001111010 001000101 1100111110 \
    11110011 0000101 0011111 0010000 10000100 10001010 000000010 000011100 \
    101111001 1100011000 1110101101 1000111011 101110011 1101010101 1110001110 1100110011 \
    001101001 1011100100 1101011010 1101011011 1100101110 1000111010 1100011110 1100110001 \
    1110101100 1101001101 000011101 000101010 111000110 101000001 110101110 00011011 \
    110011110 00111100 110101011 111100011 111010010 0000110 10000010 111100101 \
    001110 00010100 101111010 001000110 00011001 111100010 00110000 11001101 \
    10100001 00110001 11100010 10011110 1001101 0000001 11101000 10011000 \
    11010010 10000111 11000101 11001110 11110110 0001011 0001000 1010011 \
    111110 1001010 0011001 1011111 11110000 11000001 10000000 11100001 \
    11100110 11100111 11101010 00101110 110100111 001000111 100000010 101100100 \
    100011001 1100011010 000000011 1110101111 1101010000 1010001010 1101011000 1011110000 \
    1101010011 1001111100 1100011100 1010001001 1101010010 1000110000 1101011111 1001110110 \
    001010001 1001111110 1100110010 0011010000 1011101101 1000001110 1011100011 1000101110 \
    000111001 1000011000 1100011101 1010001011 1101011001 1011001100 1101001100 1011001010 \
    000111000 1000001111 1011110001 0011110111 1010001100 0011010111 1100011111 1001100101 \
    1100101111 0010100001 1100000001 0011110110 1011100101 1000000111 1100011001 1011000100 \
    00101010 110000001 10111010 000001 1001000 1110001111 1110000011 00011101 \
    100011111 0011010001 1010001000 1100000000 1011100010 1010001110 1011001011 1011100000 \
    000000000 1001110111 1011101100 1000000110 1011000010 1001110100 1011001110 0010100111 \
    1011110110 0010100110 1011000111 0001101010 1011110111 1000001100 1011101111 0001111100 \
    100010110 100010010 1001100100 0001111101 1100010000 1000111000 1100101101 1000100111 \
    1001001 1000110001 1110000010 1000011001 1100010001 00011000 1010000001 1000001101 \
    1110101110 0000111100 1010001101 0000000011 1000101111 0001010111 1011100001 00000000101 \
    1010000000 0001101011 1001111101 0001010110 1001110101 1011000101 1111010 001001";
const CONNECT_HUFF_COMPRESS: &str = "\
    00 62 44 74 70 88 13 ec c7 a5 61 2c d8 e8 70 18 96 05 c7 f9 c4 0c 53 c3 \
    5e 70 26 6c 01 e3 92 63 a1 18 a6 2f 98 12 76 1b 73 bc 83 5e af 2c a4 80 \
    ed 6f 42 d4 a2 12 10 a7 69 4c 0c 0a 9e 25 9e e2 4a 94 65 a2 60 85 30 20 \
    f3 21 9c 21 05 e0 ea 0d 06 40 ff c1 5d f7 ba 11 d1 10 d3 15 ee 1a 03";
/// 185 bits.
const CLIENT_COMMAND_MSG: &str = "\
    34 b6 ce a0 6e 35 74 ab 8f 0b ef b0 61 c3 de cf f7 f0 fb e5 a9 58 23 00";
/// 75 bits.
const MIXED_WIDTHS: &str = "\
    ed e3 1d b7 83 a5 f1 a6 e0 07";
/// 135 bits.
const HIGH_ASCII_STRING_KEEP: &str = "\
    79 3c e1 f7 63 9e 20 30 8c 7b f8 74 a2 ef 8b 24 49";
/// 137 bits.
const HIGH_ASCII_STRING_STRIP: &str = "\
    79 3c e1 f7 63 9e 20 fa f4 ef e1 d3 89 be 2f 92 24 01";
/// 86 bits.
const ENTITY_FROM_NULL: &str = "\
    a6 fd df 97 74 24 03 0f d7 54 17";
/// 72 bits.
const ENTITY_DELTA: &str = "\
    a6 65 0d 08 00 00 00 c0 d9";
/// 10 bits.
const ENTITY_REMOVE: &str = "\
    a6 03";
/// 11 bits.
const ENTITY_FORCED_UNCHANGED: &str = "\
    a6 01";
/// 173 bits.
const PLAYERSTATE_FROM_NULL: &str = "\
    75 92 ad 7c 76 d3 64 a4 1f 0e 5f 07 42 df 5e 12 bb e1 8a ee 27 02";
/// 121 bits.
const USERCMDS: &str = "\
    a6 0b d5 3e a5 28 bd d3 da b0 b3 d6 1a 88 07 00";
/// 692 bits.
const GAMESTATE_MSG: &str = "\
    aa c8 ad b2 f5 d8 23 9e 42 06 9e 47 b0 63 b3 3c 79 28 79 c7 0a 8f 66 b3 \
    b3 8f 67 31 8f 1d 98 92 bd 3d 96 77 81 9d 07 3b ba 80 1d a1 5c 3a 16 36 \
    6c d8 63 79 17 d8 85 c0 23 d8 b1 93 a1 6d e1 3d 14 46 fa 43 01 63 e7 00 \
    00 00 00 db 98 24 c9 ca 56 b1 5c 1e 37 ae 0a";
/// 655 bits.
const SNAPSHOT_MSG: &str = "\
    5b 8d 40 aa 85 47 28 0c d9 9b c8 8c 30 cc c7 b3 8f 60 77 76 f6 8e 9a 0e \
    ce 2c e6 a5 63 0c 44 fc 57 09 55 45 92 ac f2 9f 64 2b 04 98 81 87 f0 07 \
    00 00 00 d9 6f 2f 09 dd 4f 44 5b 08 98 eb c3 36 f3 1b 46 9b dc 6f 14 1c \
    48 01 00 00 00 00 00 b8 4e 56";
/// 296 bits.
const DOWNLOAD_WWW_MSG: &str = "\
    5b 85 90 24 97 cd 16 66 c6 c3 1b 7e 0f 4b ff 44 ff 44 7f 18 0f 13 f6 94 \
    e7 71 38 de 12 fd 42 62 97 b5 a4 5b ad";
/// 487 bits.
const DOWNLOAD_ERROR_MSG: &str = "\
    5b 85 28 49 92 24 81 87 81 61 36 7b f3 00 b3 b3 97 66 33 18 30 67 79 2e \
    dd b3 41 41 28 8f 51 78 30 ef 42 62 97 ef 20 14 4c d8 4d 04 96 7d c4 83 \
    c2 80 57 c8 43 ec 44 bf 90 d8 65 22 56";
/// 76 bits.
const DOWNLOAD_BLOCK0_MSG: &str = "\
    5b 85 68 84 ca 96 65 dc ec 0a";
const CLIENT_COMMAND_MSG_ENCODED: &str = "\
    34 b6 ce a0 6e 35 74 ab 8f 0b ef b0 7f 39 4d 80 cc 8b a2 12 3b 12 0a f7";
const DOWNLOAD_WWW_DECODED_SEQ3: &str = "\
    5b 85 90 24 ba 00 fb e5 72 19 e1 04 55 73 f5 28 a7 76 2e a9 9e ec 3e 32 \
    61 77 1e 9a 64 ed 66 2c ba 78 49 d8 19";
const DOWNLOAD_WWW_DECODED_SEQ7: &str = "\
    5b 85 90 24 be 04 ff e1 76 1d e5 00 51 77 f1 2c a3 72 2a ad 9a e8 3a 36 \
    65 73 1a 9e 60 e9 62 28 be 7c 4d dc 1d";
const DOWNLOAD_WWW_DECODED_KEEP_HIGH: &str = "\
    5b 85 90 24 aa 32 90 a0 63 a4 1a f9 21 25 a0 7b f0 17 5f fa 94 c8 4e ee \
    fb eb 0b ad 50 df 50 2c aa 4a 22 9d 08";
const DOWNLOAD_WWW_DECODED_STRIP_HIGH: &str = "\
    5b 85 90 24 aa 32 90 a0 63 a4 1a 23 7c 78 fd 26 ad 4a 02 a7 c9 95 13 b3 \
    a6 6c 0b ad 50 df 50 2c aa 4a 22 9d 08";

const CONNECT_USERINFO: &[u8] = br#""\protocol\84\qport\27961\challenge\424242\name\ETGoldPlayer\rate\25000\snaps\20\cl_wwwDownload\1""#;

fn hex(s: &str) -> Vec<u8> {
    s.split_whitespace()
        .map(|b| u8::from_str_radix(b, 16).expect("hex byte"))
        .collect()
}

/// Assert that `w` produced exactly `bits` bits whose defined bytes equal `expected`.
#[track_caller]
fn assert_wire(w: &MsgWriter, expected: &str, bits: usize) {
    let expected = hex(expected);
    assert_eq!(expected.len(), bits.div_ceil(8), "vector length");
    assert_eq!(w.bit_pos(), bits, "bit length");
    assert_eq!(&w.as_bytes()[..expected.len()], expected.as_slice());
}

fn entity_42() -> EntityState {
    EntityState {
        number: 42,
        e_type: 1,
        e_flags: 0x10,
        pos: Trajectory {
            tr_type: TrajectoryType::Linear,
            tr_type_raw: TrajectoryType::Linear.as_i32(),
            tr_base: Vec3::new(128.0, -64.5, 0.0),
            ..Trajectory::default()
        },
        ..EntityState::default()
    }
}

fn entity_42_moved() -> EntityState {
    let mut ent = entity_42();
    ent.pos.tr_base.y = 0.0;
    ent.modelindex = 7;
    ent
}

fn baseline_5() -> EntityState {
    EntityState {
        number: 5,
        e_type: 4,
        pos: Trajectory {
            tr_base: Vec3::new(100.0, 200.0, 300.0),
            ..Trajectory::default()
        },
        modelindex: 2,
        solid: 0x00ff_ffff,
        ..EntityState::default()
    }
}

fn reference_gamestate() -> Gamestate {
    let mut configstrings = BTreeMap::new();
    configstrings.insert(0, r"\mapname\oasis\protocol\84".to_owned());
    configstrings.insert(1, r"\sv_serverid\777\sv_pure\0".to_owned());
    let mut baselines = BTreeMap::new();
    baselines.insert(5, baseline_5());
    Gamestate {
        server_command_sequence: 1,
        configstrings,
        baselines,
        client_num: 3,
        checksum_feed: CHECKSUM_FEED,
    }
}

fn reference_snapshot(message_num: i32) -> Snapshot {
    let mut stats = [0i16; MAX_STATS];
    stats[0] = 100;
    let mut ammoclip = [0i16; MAX_WEAPONS];
    ammoclip[8] = 30;
    let mut ent5 = baseline_5();
    ent5.pos.tr_base.x = 110.0;
    let ent12 = EntityState {
        number: 12,
        e_type: 1,
        pos: Trajectory {
            tr_base: Vec3::new(500.0, -250.5, 32.0),
            ..Trajectory::default()
        },
        weapon: 8,
        ..EntityState::default()
    };
    Snapshot {
        server_time: 1050,
        message_num,
        delta_num: -1,
        snap_flags: 0,
        area_mask: InlineAreaMask::from_slice(&[0xFF, 0x0F]),
        player_state: PlayerState {
            command_time: 1000,
            origin: Vec3::new(64.0, 128.0, 24.0),
            client_num: 3,
            stats,
            ammoclip,
            ..PlayerState::default()
        },
        entities: vec![ent5, ent12],
        server_command_num: 2,
        valid: true,
    }
}

fn code_string(bits: &[u8]) -> String {
    bits.iter().map(|&b| char::from(b'0' + b)).collect()
}

#[test]
fn msg_huffman_code_table_matches_reference_for_all_256_symbols() {
    let huff = msg_huffman();
    let expected: Vec<&str> = MSG_HUFF_CODES.split_whitespace().collect();
    assert_eq!(expected.len(), 256);
    for (sym, want) in expected.iter().enumerate() {
        let got = huff.symbol_code(sym as u8).expect("every byte is seeded");
        assert_eq!(code_string(&got), *want, "code of byte {sym}");
    }
}

#[test]
fn huff_compress_of_connect_userinfo_matches_reference() {
    let reference = hex(CONNECT_HUFF_COMPRESS);
    assert_eq!(compress_slice(CONNECT_USERINFO).unwrap(), reference);
    assert_eq!(
        decompress_slice(&reference, 4096).unwrap(),
        CONNECT_USERINFO,
        "a C-compressed connect payload must decompress to the userinfo"
    );
}

#[test]
fn msg_writer_bitstreams_match_reference() {
    // `CL_WritePacket` header + `clc_clientCommand` + `clc_EOF`.
    let mut w = MsgWriter::new(64);
    w.write_long(777).unwrap();
    w.write_long(42).unwrap();
    w.write_long(1).unwrap();
    w.write_byte(4).unwrap(); // clc_clientCommand
    w.write_long(1).unwrap();
    w.write_string(CLIENT_CP).unwrap();
    w.write_byte(5).unwrap(); // clc_EOF
    assert_wire(&w, CLIENT_COMMAND_MSG, 185);

    let wire = hex(CLIENT_COMMAND_MSG);
    let mut r = MsgReader::new(&wire);
    assert_eq!(r.read_long().unwrap(), 777);
    assert_eq!(r.read_long().unwrap(), 42);
    assert_eq!(r.read_long().unwrap(), 1);
    assert_eq!(r.read_byte().unwrap(), 4);
    assert_eq!(r.read_long().unwrap(), 1);
    assert_eq!(r.read_string().unwrap(), CLIENT_CP);
    assert_eq!(r.read_byte().unwrap(), 5);
    assert_eq!(r.bit_pos(), 185);

    // Raw low bits, Huffman bytes, negative widths and a trailing single bit.
    let mut w = MsgWriter::new(64);
    w.write_bits(5, 3).unwrap();
    w.write_bits(513, 10).unwrap();
    w.write_bits(-77, -8).unwrap();
    w.write_bits(-12345, -16).unwrap();
    w.write_bits(0x1234_5678, 32).unwrap();
    w.write_bits(1, 1).unwrap();
    assert_wire(&w, MIXED_WIDTHS, 75);

    let wire = hex(MIXED_WIDTHS);
    let mut r = MsgReader::new(&wire);
    assert_eq!(r.read_bits(3).unwrap(), 5);
    assert_eq!(r.read_bits(10).unwrap(), 513);
    assert_eq!(r.read_bits(-8).unwrap(), -77);
    assert_eq!(r.read_bits(-16).unwrap(), -12345);
    assert_eq!(r.read_bits(32).unwrap(), 0x1234_5678);
    assert_eq!(r.read_bits(1).unwrap(), 1);
}

#[test]
fn high_ascii_strings_follow_each_profile() {
    // ET:Legacy keeps bytes > 127 (`Q_SafeNetString(.., strip = 0)`), '%' is always replaced.
    let mut w = MsgWriter::new(64);
    w.set_strip_high_ascii(ProtocolProfile::EtLegacy.strip_high_ascii());
    w.write_string(HIGH_ASCII_SAY).unwrap();
    w.write_long(-2).unwrap();
    assert_wire(&w, HIGH_ASCII_STRING_KEEP, 135);

    // Vanilla 2.60b strips both UTF-8 bytes of the e-acute to '.'.
    let mut w = MsgWriter::new(64);
    w.set_strip_high_ascii(ProtocolProfile::Et260b.strip_high_ascii());
    w.write_string(HIGH_ASCII_SAY).unwrap();
    w.write_long(-2).unwrap();
    assert_wire(&w, HIGH_ASCII_STRING_STRIP, 137);

    // Reading the unstripped wire string: ET:Legacy keeps it, 2.60b (`msg->strip`) dots it.
    let wire = hex(HIGH_ASCII_STRING_KEEP);
    let mut r = MsgReader::new(&wire);
    assert_eq!(r.read_string().unwrap(), "say caf\u{e9} 100.");
    assert_eq!(r.read_long().unwrap(), -2);
    let mut r = MsgReader::new(&wire);
    r.set_strip_high_ascii(true);
    assert_eq!(r.read_string().unwrap(), "say caf.. 100.");
    assert_eq!(r.read_long().unwrap(), -2);
}

#[test]
fn msg_hash_key_matches_reference() {
    assert_eq!(msg_hash_key(WELCOME, 32, false), 317_192);
    assert_eq!(msg_hash_key(WELCOME, 32, true), 317_192);
    // Signed `char` arithmetic for bytes > 127 unless stripped.
    assert_eq!(msg_hash_key(HIGH_ASCII_SAY, 32, false), 91_067);
    assert_eq!(msg_hash_key(HIGH_ASCII_SAY, 32, true), 121_598);
    assert_eq!(msg_hash_key("", 32, false), 0);
}

#[test]
fn client_netchan_encode_matches_cl_netchan_encode() {
    let plain = hex(CLIENT_COMMAND_MSG);
    let encoded = hex(CLIENT_COMMAND_MSG_ENCODED);

    let mut buf = plain.clone();
    netchan_encode(&mut buf, CHALLENGE, 777, 42, WELCOME, false);
    assert_eq!(buf, encoded);

    // The header variant must read (server_id, message_acknowledge, reliable_acknowledge)
    // from the plain Huffman header and look up command 1.
    let mut seen = None;
    let lookup = |rel_ack: i32| {
        seen = Some(rel_ack);
        WELCOME
    };
    let mut buf = plain.clone();
    netchan_encode_from_header(&mut buf, CHALLENGE, false, lookup).unwrap();
    assert_eq!(seen, Some(1));
    assert_eq!(buf, encoded);

    // The vector pins the key schedule: a different challenge byte yields different bytes.
    let mut wrong = plain.clone();
    netchan_encode(&mut wrong, CHALLENGE ^ 1, 777, 42, WELCOME, false);
    assert_ne!(wrong, encoded);
}

#[test]
fn server_netchan_decode_matches_cl_netchan_decode() {
    let plain = hex(DOWNLOAD_WWW_MSG);
    for (sequence, expected) in [
        (3, DOWNLOAD_WWW_DECODED_SEQ3),
        (7, DOWNLOAD_WWW_DECODED_SEQ7),
    ] {
        let mut buf = plain.clone();
        netchan_decode(&mut buf, CHALLENGE, sequence, CLIENT_CP, false);
        assert_eq!(buf, hex(expected), "sequence {sequence}");

        let mut seen = None;
        let lookup = |rel: i32| {
            seen = Some(rel);
            CLIENT_CP
        };
        let mut buf = plain.clone();
        let rel_ack =
            netchan_decode_from_header(&mut buf, CHALLENGE, sequence, false, lookup).unwrap();
        assert_eq!((rel_ack, seen), (1, Some(1)));
        assert_eq!(buf, hex(expected), "header variant, sequence {sequence}");
    }

    // `Com_IsCompatible(&clc.agent, 0x1)`: ET:Legacy keys on the raw bytes, 2.60b on '.'.
    for (profile, expected) in [
        (ProtocolProfile::EtLegacy, DOWNLOAD_WWW_DECODED_KEEP_HIGH),
        (ProtocolProfile::Et260b, DOWNLOAD_WWW_DECODED_STRIP_HIGH),
    ] {
        let strip = profile.strip_high_ascii();
        let mut buf = plain.clone();
        netchan_decode(&mut buf, CHALLENGE, 3, HIGH_ASCII_SAY, strip);
        assert_eq!(buf, hex(expected), "{profile:?}");
    }
}

#[test]
fn delta_entities_match_msg_write_delta_entity() {
    let null = EntityState::default();
    let (first, moved) = (entity_42(), entity_42_moved());
    for profile in PROFILES {
        let mut w = MsgWriter::new(64);
        write_delta_entity(&mut w, &null, Some(&first), true, profile).unwrap();
        assert_wire(&w, ENTITY_FROM_NULL, 86);

        let mut w = MsgWriter::new(64);
        write_delta_entity(&mut w, &first, Some(&moved), false, profile).unwrap();
        assert_wire(&w, ENTITY_DELTA, 72);

        let mut w = MsgWriter::new(64);
        write_delta_entity(&mut w, &moved, None, true, profile).unwrap();
        assert_wire(&w, ENTITY_REMOVE, 10);

        let mut w = MsgWriter::new(64);
        write_delta_entity(&mut w, &moved, Some(&moved), true, profile).unwrap();
        assert_wire(&w, ENTITY_FORCED_UNCHANGED, 11);

        // Decode the reference bitstreams.
        let wire = hex(ENTITY_FROM_NULL);
        let mut r = MsgReader::new(&wire);
        assert_eq!(r.read_bits(10).unwrap(), 42);
        let got = read_delta_entity(&mut r, &null, 42, profile).unwrap();
        assert_eq!(got, first);

        let wire = hex(ENTITY_DELTA);
        let mut r = MsgReader::new(&wire);
        assert_eq!(r.read_bits(10).unwrap(), 42);
        let got = read_delta_entity(&mut r, &first, 42, profile).unwrap();
        assert_eq!(got, moved);

        let wire = hex(ENTITY_REMOVE);
        let mut r = MsgReader::new(&wire);
        assert_eq!(r.read_bits(10).unwrap(), 42);
        let removed = read_delta_entity(&mut r, &moved, 42, profile).unwrap();
        assert_eq!(removed.number, etgold_net::ENTITYNUM_NONE);
    }
}

#[test]
fn delta_playerstate_matches_msg_write_delta_playerstate() {
    let mut stats = [0i16; MAX_STATS];
    stats[0] = 100;
    let mut ammo = [0i16; MAX_WEAPONS];
    ammo[8] = 90;
    let mut ammoclip = [0i16; MAX_WEAPONS];
    ammoclip[8] = 30;
    let ps = PlayerState {
        command_time: 1000,
        pm_flags: 0x40,
        pm_time: -50,
        origin: Vec3::new(100.0, -200.0, 24.125),
        stats,
        ammo,
        ammoclip,
        ..PlayerState::default()
    };
    for profile in PROFILES {
        let mut w = MsgWriter::new(128);
        write_delta_playerstate(&mut w, None, &ps, profile).unwrap();
        assert_wire(&w, PLAYERSTATE_FROM_NULL, 173);

        let wire = hex(PLAYERSTATE_FROM_NULL);
        let mut r = MsgReader::new(&wire);
        let got = read_delta_playerstate(&mut r, None, profile).unwrap();
        assert_eq!(got, ps);
        assert_eq!(r.bit_pos(), 173);
    }
}

#[test]
fn delta_usercmds_match_msg_write_delta_usercmd_key() {
    // `CL_WritePacket`: checksumFeed ^ serverMessageSequence ^ MSG_HashKey(last command, 32).
    let key = CHECKSUM_FEED ^ 42 ^ msg_hash_key(WELCOME, 32, false);
    assert_eq!(key, 1_437_525_043);
    let cmd1 = UserCmd {
        server_time: 1108,
        angles: [0, 16384, 0],
        forward_move: 127,
        right_move: -127,
        buttons: 0x41,
        weapon: 8,
        double_tap: 2,
        ..UserCmd::default()
    };
    let cmd2 = UserCmd {
        server_time: 1116,
        buttons: 0x40,
        ..cmd1
    };
    let mut w = MsgWriter::new(64);
    write_delta_usercmd_key(&mut w, key, &UserCmd::default(), &cmd1).unwrap();
    write_delta_usercmd_key(&mut w, key, &cmd1, &cmd2).unwrap();
    assert_wire(&w, USERCMDS, 121);

    let wire = hex(USERCMDS);
    let mut r = MsgReader::new(&wire);
    let got1 = read_delta_usercmd_key(&mut r, key, &UserCmd::default()).unwrap();
    let got2 = read_delta_usercmd_key(&mut r, key, &got1).unwrap();
    assert_eq!((got1, got2), (cmd1, cmd2));
}

#[test]
fn svc_gamestate_and_svc_snapshot_match_server_messages() {
    let gs = reference_gamestate();
    let snap = reference_snapshot(2);
    for profile in PROFILES {
        // SV_SendClientGameState (reliable acknowledge 0).
        let mut w = MsgWriter::new(1024);
        w.write_long(0).unwrap();
        write_gamestate(&mut w, &gs, profile).unwrap();
        w.write_byte(SvcOp::Eof as u8).unwrap();
        assert_wire(&w, GAMESTATE_MSG, 692);

        // svc_serverCommand + uncompressed SV_WriteSnapshotToClient (reliable acknowledge 1).
        let mut w = MsgWriter::new(1024);
        w.write_long(1).unwrap();
        w.write_byte(SvcOp::ServerCommand as u8).unwrap();
        w.write_long(2).unwrap();
        w.write_string(WELCOME).unwrap();
        write_snapshot(&mut w, &snap, None, &gs.baselines, profile).unwrap();
        w.write_byte(SvcOp::Eof as u8).unwrap();
        assert_wire(&w, SNAPSHOT_MSG, 655);

        // Parse the reference messages through the full `CL_ParseServerMessage` path.
        let mut history = SnapshotHistory::new();
        let mut cmd_seq = 0;
        let wire = hex(GAMESTATE_MSG);
        let msg = parse_server_message(
            &mut MsgReader::new(&wire),
            1,
            &mut cmd_seq,
            &mut history,
            profile,
        )
        .unwrap();
        assert_eq!(msg.reliable_acknowledge, 0);
        assert_eq!(msg.events, vec![ServerEvent::Gamestate(gs.clone())]);
        assert_eq!(cmd_seq, 1);
        assert_eq!(gs.server_id(), 777);

        let wire = hex(SNAPSHOT_MSG);
        let msg = parse_server_message(
            &mut MsgReader::new(&wire),
            2,
            &mut cmd_seq,
            &mut history,
            profile,
        )
        .unwrap();
        assert_eq!(msg.reliable_acknowledge, 1);
        assert_eq!(
            msg.events,
            vec![
                ServerEvent::ServerCommand {
                    sequence: 2,
                    command: WELCOME.to_owned(),
                    raw: WELCOME.as_bytes().to_vec(),
                },
                ServerEvent::Snapshot(snap.clone()),
            ]
        );
        assert_eq!(history.latest(), Some(&snap));
    }
}

#[test]
fn svc_download_variants_match_server_messages() {
    let parse = |wire: Vec<u8>| {
        let mut history = SnapshotHistory::new();
        let mut cmd_seq = 0;
        let msg = parse_server_message(
            &mut MsgReader::new(&wire),
            1,
            &mut cmd_seq,
            &mut history,
            ProtocolProfile::EtLegacy,
        )
        .unwrap();
        assert_eq!(msg.reliable_acknowledge, 1);
        let [ServerEvent::Download(dl)] = &msg.events[..] else {
            panic!("expected one svc_download, got {:?}", msg.events);
        };
        dl.clone()
    };

    // `DLTYPE_WWW` redirect. The message ends on a byte boundary, so append the trailing
    // `cursize` byte C always transmits.
    let mut wire = hex(DOWNLOAD_WWW_MSG);
    wire.push(0);
    let redirect = DownloadMessage::WwwRedirect {
        url: "http://127.0.0.1/legacy/x.pk3".to_owned(),
        size: 4096,
        flags: etgold_net::DL_FLAG_DISCON,
    };
    assert_eq!(parse(wire), redirect);

    // `SV_BadDownload` + error string.
    let error = "Cannot autodownload official pk3 file \"etmain/pak0.pk3\"";
    let got = parse(hex(DOWNLOAD_ERROR_MSG));
    assert_eq!(got, DownloadMessage::Error(error.to_owned()));

    // First UDP block carries the total size.
    let block = DownloadBlock {
        block: 0,
        total_size: Some(5),
        data: b"PK\x03".to_vec(),
    };
    let got = parse(hex(DOWNLOAD_BLOCK0_MSG));
    assert_eq!(got, DownloadMessage::Block(block.clone()));
    let mut w = MsgWriter::new(64);
    w.write_long(1).unwrap();
    write_download_block(&mut w, &block).unwrap();
    w.write_byte(SvcOp::Eof as u8).unwrap();
    assert_wire(&w, DOWNLOAD_BLOCK0_MSG, 76);
}
