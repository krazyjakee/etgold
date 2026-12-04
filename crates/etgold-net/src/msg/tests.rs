use super::*;

#[test]
fn mixed_bit_widths_and_types_roundtrip() {
    let mut w = MsgWriter::new(1024);
    w.write_bits(1, 1).unwrap();
    w.write_bits(5, 3).unwrap();
    w.write_bits(777, 10).unwrap();
    w.write_bits(4096 + 123, 13).unwrap();
    w.write_bits(-42, -8).unwrap();
    w.write_bits(-1234, -16).unwrap();
    w.write_bits(0x00AB_CDEF, 24).unwrap();
    w.write_byte(0xFE).unwrap();
    w.write_short(-30000).unwrap();
    w.write_long(0x1234_5678).unwrap();
    w.write_float(123.75).unwrap();
    w.write_bits(42.5f32.to_bits() as i32, 0).unwrap();
    w.write_angle16(90.0).unwrap();
    w.write_string("hello %world").unwrap();
    w.write_big_string("big_string_value").unwrap();
    w.write_delta_key(0x55AA_1234, 10, 10, 16).unwrap();
    w.write_delta_key(0x55AA_1234, 10, 999, 16).unwrap();

    let bytes = w.into_bytes();
    let mut r = MsgReader::new(&bytes);

    assert_eq!(r.read_bits(1).unwrap(), 1);
    assert_eq!(r.read_bits(3).unwrap(), 5);
    assert_eq!(r.read_bits(10).unwrap(), 777);
    assert_eq!(r.read_bits(13).unwrap(), 4096 + 123);
    assert_eq!(r.read_bits(-8).unwrap(), -42);
    assert_eq!(r.read_bits(-16).unwrap(), -1234);
    assert_eq!(r.read_bits(24).unwrap(), 0x00AB_CDEF);
    assert_eq!(r.read_byte().unwrap(), 0xFE);
    assert_eq!(r.read_short().unwrap(), -30000);
    assert_eq!(r.read_long().unwrap(), 0x1234_5678);
    assert!((r.read_float().unwrap() - 123.75).abs() < 1e-6);
    assert!((f32::from_bits(r.read_bits(0).unwrap() as u32) - 42.5).abs() < 1e-6);
    assert!((r.read_angle16().unwrap() - 90.0).abs() < 0.01);
    // '%' is sanitized to '.' per id Tech 3 wire safety rules.
    assert_eq!(r.read_string().unwrap(), "hello .world");
    assert_eq!(r.read_big_string().unwrap(), "big_string_value");
    assert_eq!(r.read_delta_key(0x55AA_1234, 10, 16).unwrap(), 10);
    assert_eq!(r.read_delta_key(0x55AA_1234, 10, 16).unwrap(), 999);
}

#[test]
fn delta_key_negative_width_unxors_before_sign_extension() {
    // `new_val` 5 with key 0x80 at -8 bits must not read back as -251.
    for (key, new_val, bits) in [
        (0x80, 5, -8),
        (0x80, -5, -8),
        (0x55AA_1234, -1234, -16),
        (0x55AA_9234, 1234, -16),
        (0x7, -3, -3),
        (0x55AA_1234, -42, -8),
    ] {
        let mut w = MsgWriter::new(64);
        w.write_delta_key(key, 0, new_val, bits).unwrap();
        let bytes = w.into_bytes();
        let mut r = MsgReader::new(&bytes);
        assert_eq!(
            r.read_delta_key(key, 0, bits).unwrap(),
            new_val,
            "key {key:#x} new {new_val} bits {bits}"
        );
    }
}

#[test]
fn over_long_strings_are_consumed_up_to_the_terminator() {
    // Build a raw (Huffman) stream: 1100 non-NUL bytes, NUL, then a sentinel long.
    let mut w = MsgWriter::new(4096);
    for _ in 0..1100 {
        w.write_byte(b'a').unwrap();
    }
    w.write_byte(0).unwrap();
    w.write_long(0x1234_5678).unwrap();
    let bytes = w.into_bytes();

    let mut r = MsgReader::new(&bytes);
    let s = r.read_string().unwrap();
    assert_eq!(s.len(), MAX_STRING_CHARS - 1);
    assert_eq!(
        r.read_long().unwrap(),
        0x1234_5678,
        "bitstream must stay in sync"
    );

    let mut w = MsgWriter::new(16_384);
    for _ in 0..(BIG_INFO_STRING + 10) {
        w.write_byte(b'b').unwrap();
    }
    w.write_byte(0).unwrap();
    w.write_short(-77).unwrap();
    let bytes = w.into_bytes();
    let mut r = MsgReader::new(&bytes);
    assert_eq!(r.read_big_string().unwrap().len(), BIG_INFO_STRING - 1);
    assert_eq!(r.read_short().unwrap(), -77);
}

#[test]
fn write_string_stops_at_embedded_nul() {
    let mut w = MsgWriter::new(256);
    w.write_string("abc\0def").unwrap();
    w.write_long(99).unwrap();
    let bytes = w.into_bytes();
    let mut r = MsgReader::new(&bytes);
    assert_eq!(r.read_string().unwrap(), "abc");
    assert_eq!(r.read_long().unwrap(), 99);
}

#[test]
fn read_data_with_huge_len_fails_without_huge_allocation() {
    let bytes = [0u8; 4];
    let mut r = MsgReader::new(&bytes);
    assert!(r.read_data(usize::MAX).is_err());
}

#[test]
fn angle2short_and_short2angle_roundtrip() {
    for deg in [-180.0f32, -90.0, -45.0, 0.0, 45.0, 90.0, 135.0, 179.5] {
        let s = angle2short(deg);
        let back = short2angle(s);
        let diff = ((back - deg + 540.0) % 360.0) - 180.0;
        assert!(diff.abs() < 0.02, "deg={deg}, s={s}, back={back}");
    }
}

#[test]
fn writer_reset_matches_fresh_writer_across_lengths() {
    let mut reused = MsgWriter::new(1024);
    // First write a long dirty payload to taint backing memory.
    for i in 0..128 {
        reused.write_long(i * 17 + 0x55AA).unwrap();
    }
    reused.write_string("long dirty payload string").unwrap();

    // Now reset and write several shorter packets (including exact byte-aligned bit counts).
    for &(a, b, s) in &[
        (1i32, 0xFFu8, "short"),
        (42, 0x00, ""),
        (-999, 0x7F, "hello %world"),
    ] {
        reused.reset();
        let mut fresh = MsgWriter::new(1024);
        for w in [&mut reused, &mut fresh] {
            w.write_bits(a, 13).unwrap();
            w.write_byte(b).unwrap();
            w.write_string(s).unwrap();
        }
        assert_eq!(reused.as_bytes(), fresh.as_bytes());
    }
}

// Known answers and the 2.60b (`strip_high_ascii`) profile.

#[test]
fn huffman_bits_are_packed_lsb_first_with_the_reference_codes() {
    // Byte 0 is the 2-bit code `01` in the `msg_hData` tree; `Huff_putBit` fills each byte
    // from bit 0 upwards, so two zero bytes pack into 0b1010 after 4 bits.
    let mut w = MsgWriter::new(8);
    w.write_byte(0).unwrap();
    assert_eq!((w.bit_pos(), w.as_bytes()), (2, &[0x02u8][..]));
    w.write_byte(0).unwrap();
    assert_eq!((w.bit_pos(), w.as_bytes()), (4, &[0x0Au8][..]));
    // Raw (non byte-aligned) bits follow at bit 4: 0b101 -> 0x50.
    w.write_bits(0b101, 3).unwrap();
    assert_eq!((w.bit_pos(), w.as_bytes()), (7, &[0x5Au8][..]));
}

#[test]
fn strip_high_ascii_applies_to_strings_and_hash_keys_only() {
    let mut w = MsgWriter::new(64);
    w.set_strip_high_ascii(true);
    w.write_string("caf\u{e9}").unwrap();
    w.write_bits(0xE9, 8).unwrap(); // raw bytes are never stripped
    let bytes = w.into_bytes();
    let mut r = MsgReader::new(&bytes);
    assert_eq!(r.read_string().unwrap(), "caf..");
    assert_eq!(r.read_byte().unwrap(), 0xE9);

    // Reader-side stripping (`msg->strip`) covers strings, big strings and lines.
    let mut w = MsgWriter::new(64);
    w.write_string("\u{e9}").unwrap();
    w.write_big_string("x\u{e9}").unwrap();
    w.write_string("y\u{e9}\nz").unwrap();
    let bytes = w.into_bytes();
    let mut r = MsgReader::new(&bytes);
    r.set_strip_high_ascii(true);
    assert_eq!(r.read_string().unwrap(), "..");
    assert_eq!(r.read_big_string().unwrap(), "x..");
    assert_eq!(r.read_string_line().unwrap(), "y..");
    let mut r = MsgReader::new(&bytes);
    assert_eq!(r.read_string().unwrap(), "\u{e9}");

    // `MSG_HashKey`: 'a' * 119 = 11543, 11543 ^ (11543 >> 10) = 11548.
    assert_eq!(msg_hash_key("a", 32, false), 11_548);
    // Signed `char` arithmetic for bytes > 127 unless stripped (values derived from msg.c,
    // see `tests/wire_vectors.rs`).
    assert_eq!(msg_hash_key("say caf\u{e9} 100%", 32, false), 91_067);
    assert_eq!(msg_hash_key("say caf\u{e9} 100%", 32, true), 121_598);
    // `maxlen` bounds the hash and '%' always hashes as '.'.
    assert_eq!(msg_hash_key("abc", 2, false), msg_hash_key("ab", 32, false));
    assert_eq!(msg_hash_key("a%", 32, false), msg_hash_key("a.", 32, false));
}

#[test]
fn read_string_bytes_keeps_invalid_utf8_verbatim() {
    // Latin-1 `J\xf6rg` and a UTF-8 sequence cut mid-codepoint.
    let raw: &[u8] = b"n\\J\xf6rg\\x\xc3";
    let mut w = MsgWriter::new(64);
    w.write_data(raw).unwrap();
    w.write_byte(0).unwrap();
    w.write_data(b"100%\0").unwrap();
    let bytes = w.into_bytes();

    let mut r = MsgReader::new(&bytes);
    assert_eq!(r.read_string_bytes().unwrap(), raw);
    // '%' is still sanitized exactly like `MSG_ReadString`.
    assert_eq!(r.read_string_bytes().unwrap(), b"100.");
    // The text reader decodes invalid UTF-8 as Windows-1252, so its UTF-8 bytes (and hash)
    // differ from the server's raw wire bytes.
    let mut r = MsgReader::new(&bytes);
    let text = r.read_string().unwrap();
    assert_eq!(text, "n\\Jörg\\xÃ");
    assert_ne!(text.as_bytes(), raw);
    assert_ne!(msg_hash_key(&text, 32, false), msg_hash_key(raw, 32, false));

    // Reader-side stripping applies to the byte form too.
    let mut r = MsgReader::new(&bytes);
    r.set_strip_high_ascii(true);
    assert_eq!(r.read_string_bytes().unwrap(), b"n\\J.rg\\x.");
}

#[test]
fn write_bit_and_shifted_small_bit_pack_match_put_bit_across_alignments_and_reset() {
    use crate::huffman::put_bit;

    let mut reused = MsgWriter::new(128);
    // Dirty every byte in the backing buffer first.
    reused.data.fill(0xFF);

    for lead_bits in 0..8usize {
        for nbits in 1..=7i32 {
            let pattern = (0x5Au32 & ((1u32 << nbits) - 1)) as i32;

            // Compare `write_bit` + `write_bits` on a dirty reset writer against a
            // clean `put_bit`-constructed reference buffer.
            reused.reset();
            let mut ref_buf = vec![0u8; 128];
            let mut ref_bit = 0usize;

            for b in 0..lead_bits {
                let bit = (b & 1) != 0;
                reused.write_bit(bit).unwrap();
                put_bit(u8::from(bit), &mut ref_buf, &mut ref_bit);
            }

            reused.write_bits(pattern, nbits).unwrap();
            let mut v = pattern as u32;
            for _ in 0..nbits {
                put_bit((v & 1) as u8, &mut ref_buf, &mut ref_bit);
                v >>= 1;
            }

            // Append one more bit to exercise post-pack cursor alignment too.
            reused.write_bit(true).unwrap();
            put_bit(1, &mut ref_buf, &mut ref_bit);

            let ref_len = (ref_bit >> 3) + 1;
            assert_eq!(reused.bit_pos(), ref_bit);
            assert_eq!(
                reused.as_bytes(),
                &ref_buf[..ref_len],
                "mismatch at lead_bits={lead_bits}, nbits={nbits}"
            );

            let mut r = MsgReader::new(reused.as_bytes());
            for b in 0..lead_bits {
                assert_eq!(r.read_bits(1).unwrap(), i32::from((b & 1) != 0));
            }
            assert_eq!(r.read_bits(nbits).unwrap(), pattern);
            assert_eq!(r.read_bits(1).unwrap(), 1);
        }
    }

    // OOB writer rejects `write_bit`.
    let mut oob = MsgWriter::new_oob(16);
    assert!(matches!(
        oob.write_bit(true),
        Err(NetError::InvalidBitCount(1))
    ));
}

#[test]
fn read_bit_and_fast_small_bit_peek_match_bit_by_bit_across_offsets_signs_and_eof() {
    use crate::huffman::get_bit;

    // Deterministic multi-byte pattern spanning byte boundaries with mixed 0/1 nibbles.
    let raw_bytes: [u8; 6] = [0xA5, 0x3C, 0xF0, 0x0F, 0x96, 0x5A];

    // 1. Sweep every starting bit offset 0..16 and width 1..=7 (both unsigned & negative
    //    sign-extended), comparing fast `read_bits` against bit-by-bit `get_bit`.
    for lead_bits in 0..16usize {
        for nbits in 1..=7i32 {
            // Unsigned parity.
            let mut r_fast = MsgReader::new(&raw_bytes);
            let mut ref_bit = 0usize;
            for _ in 0..lead_bits {
                let expected = get_bit(&raw_bytes, &mut ref_bit) != 0;
                assert_eq!(r_fast.read_bit().unwrap(), expected);
            }
            let got_u = r_fast.read_bits(nbits).unwrap();
            let mut expected_u = 0u32;
            for i in 0..(nbits as usize) {
                expected_u |= u32::from(get_bit(&raw_bytes, &mut ref_bit)) << i;
            }
            assert_eq!(
                got_u, expected_u as i32,
                "unsigned mismatch at lead_bits={lead_bits}, nbits={nbits}"
            );
            assert_eq!(r_fast.bit_pos(), ref_bit);

            // Negative (sign-extended) parity.
            let mut r_signed = MsgReader::new(&raw_bytes);
            for _ in 0..lead_bits {
                let _ = r_signed.read_bit().unwrap();
            }
            let got_s = r_signed.read_bits(-nbits).unwrap();
            let sign_bit = 1u32 << ((nbits as usize) - 1);
            let expected_s = if (expected_u & sign_bit) != 0 {
                (expected_u | !((1u32 << (nbits as usize)) - 1)) as i32
            } else {
                expected_u as i32
            };
            assert_eq!(
                got_s, expected_s,
                "signed mismatch at lead_bits={lead_bits}, nbits={nbits}"
            );
        }
    }

    // 2. Exact end-of-buffer boundary: reading the final bits of a 1-byte buffer must not
    //    index past `data.len()`, and the next read must return UnexpectedEof.
    let one_byte = [0b1011_0101u8];
    let mut r_edge = MsgReader::new(&one_byte);
    assert_eq!(r_edge.read_bits(3).unwrap(), 0b101);
    assert_eq!(r_edge.read_bits(5).unwrap(), 0b10110);
    assert!(r_edge.is_eof());
    assert!(matches!(r_edge.read_bit(), Err(NetError::UnexpectedEof(_))));
    assert!(matches!(
        r_edge.read_bits(1),
        Err(NetError::UnexpectedEof(_))
    ));

    // 3. Partial truncation: only 3 bits remain, requesting 4 bits must error and set EOF.
    let mut r_trunc = MsgReader::new(&one_byte);
    assert_eq!(r_trunc.read_bits(5).unwrap(), 0b1_0101);
    assert!(matches!(
        r_trunc.read_bits(4),
        Err(NetError::UnexpectedEof(_))
    ));
    assert!(r_trunc.is_eof());

    // 4. OOB reader rejects `read_bit` with InvalidBitCount(1), matching `read_bits(1)`.
    let mut oob = MsgReader::new_oob(&raw_bytes);
    assert!(matches!(oob.read_bit(), Err(NetError::InvalidBitCount(1))));
    assert!(matches!(
        oob.read_bits(1),
        Err(NetError::InvalidBitCount(1))
    ));
}

#[test]
fn read_data_into_matches_read_data_and_reports_truncation() {
    let payload = [0xDEu8, 0xAD, 0xBE, 0xEF, 0x12, 0x34, 0x56];
    let mut w = MsgWriter::new(64);
    w.write_bit(true).unwrap();
    w.write_data(&payload).unwrap();
    let wire = w.into_bytes();

    let mut r_vec = MsgReader::new(&wire);
    assert!(r_vec.read_bit().unwrap());
    let expected = r_vec.read_data(payload.len()).unwrap();

    let mut r_buf = MsgReader::new(&wire);
    assert!(r_buf.read_bit().unwrap());
    let mut dst = [0u8; 7];
    r_buf.read_data_into(&mut dst).unwrap();
    assert_eq!(dst.as_slice(), expected.as_slice());
    assert_eq!(dst, payload);

    // Truncated buffer returns UnexpectedEof.
    let mut r_short = MsgReader::new(&wire[..wire.len() - 2]);
    let _ = r_short.read_bit().unwrap();
    let mut short_dst = [0u8; 7];
    assert!(matches!(
        r_short.read_data_into(&mut short_dst),
        Err(NetError::UnexpectedEof(_))
    ));
}
