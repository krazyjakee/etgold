use super::*;

#[test]
fn compress_slice_handles_high_entropy_and_skewed_inputs() {
    // These overflow a fixed `2 * len + 16` buffer.
    let mut inputs: Vec<Vec<u8>> = vec![(0u8..=255).collect(), (0u8..=255).rev().collect()];
    let mut state = 0x1234_5678u32;
    let random: Vec<u8> = (0..4096)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect();
    inputs.push(random);
    // Skewed: one dominant symbol, then every other symbol once.
    let mut skewed = vec![b'a'; 2000];
    skewed.extend(0u8..=255);
    inputs.push(skewed);
    for input in inputs {
        let compressed = compress_slice(&input).unwrap();
        let restored = decompress_slice(&compressed, input.len()).unwrap();
        assert_eq!(restored, input);
    }
}

#[test]
fn msg_huffman_tree_encodes_all_256_symbols_and_roundtrips() {
    let huff = msg_huffman();
    let mut buf = vec![0u8; 1024];
    let mut write_bit = 0usize;
    let max_bits = buf.len() << 3;
    for b in 0u8..=255 {
        huff.offset_transmit(b, &mut buf, &mut write_bit, max_bits)
            .unwrap();
    }
    let mut read_bit = 0usize;
    for expected in 0u8..=255 {
        let got = huff
            .offset_receive(&buf, &mut read_bit, write_bit)
            .unwrap()
            .unwrap();
        assert_eq!(got, expected);
    }
    assert_eq!(read_bit, write_bit);
}

#[test]
fn msg_huffman_codes_match_reference_tree_shape() {
    // Root-to-leaf codes of ET:Legacy `MSG_initHuffman` (full table and provenance in
    // `tests/wire_vectors.rs`): byte 0 (weight 250315) is the only 2-bit code, rare byte 247
    // (weight 740) shares the deepest level with the NYT escape.
    let huff = msg_huffman();
    let code = |sym: u8| huff.symbol_code(sym).unwrap();
    assert_eq!(code(0), [0, 1]);
    assert_eq!(code(1), [1, 1, 0, 1, 1]);
    assert_eq!(code(255), [0, 0, 1, 0, 0, 1]);
    assert_eq!(code(247), [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1]);
    let mut by_len = [0usize; 12];
    for sym in 0..=255u8 {
        by_len[code(sym).len()] += 1;
    }
    assert_eq!(by_len, [0, 0, 1, 0, 0, 2, 7, 24, 43, 49, 129, 1]);
}

#[test]
fn adaptive_compress_decompress_roundtrip_connect_payload() {
    let plain =
        br#""\challenge\123456789\qport\27961\protocol\84\name\ETGold\rate\25000\snaps\20""#;
    let compressed = compress_slice(plain).unwrap();
    // Big-endian length header matches uncompressed length.
    assert_eq!(
        u16::from_be_bytes([compressed[0], compressed[1]]) as usize,
        plain.len()
    );
    let decompressed = decompress_slice(&compressed, 4096).unwrap();
    assert_eq!(decompressed, plain);
}

#[test]
fn compress_at_offset_12_preserves_connect_prefix() {
    let mut packet = Vec::new();
    packet.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
    packet.extend_from_slice(b"connect ");
    packet.extend_from_slice(br#""\protocol\84\qport\1234\challenge\42""#);

    let compressed = compress_at_offset(&packet, 12).unwrap();
    assert_eq!(&compressed[..12], b"\xff\xff\xff\xffconnect ");
    let restored = decompress_at_offset(&compressed, 12, 4096).unwrap();
    assert_eq!(restored, packet);
}

#[test]
fn static_huff_codec_is_bit_exact_with_huff_tree_for_all_256_symbols() {
    let tree = HuffTree::from_msg_hdata();
    let codec = msg_huffman_codec();

    // 1. Verify every single symbol `0..=255` at every starting bit alignment `0..8`.
    for align in 0..8usize {
        for sym in 0u8..=255 {
            // Pre-fill buffers with 0xFF so stale-bit bugs would surface immediately.
            let mut tree_buf = [0xFFu8; 8];
            let mut codec_buf = [0xFFu8; 8];
            let mut tree_off = 0usize;
            let mut codec_off = 0usize;
            let max_bits = tree_buf.len() << 3;
            for i in 0..align {
                let b = (i & 1) as u8;
                put_bit(b, &mut tree_buf, &mut tree_off);
                put_bit(b, &mut codec_buf, &mut codec_off);
            }
            tree.offset_transmit(sym, &mut tree_buf, &mut tree_off, max_bits)
                .unwrap();
            codec
                .offset_transmit(sym, &mut codec_buf, &mut codec_off, max_bits)
                .unwrap();
            assert_eq!(
                codec_off, tree_off,
                "bit len mismatch for sym={sym} align={align}"
            );
            let used_bytes = codec_off.div_ceil(8);
            assert_eq!(
                &codec_buf[..used_bytes],
                &tree_buf[..used_bytes],
                "encoded bytes mismatch for sym={sym} align={align}"
            );

            // Decode back from the encoded stream and compare cursor + symbol.
            let mut tree_read = align;
            let mut codec_read = align;
            let got_tree = tree
                .offset_receive(&tree_buf, &mut tree_read, tree_off)
                .unwrap();
            let got_codec = codec
                .offset_receive(&codec_buf, &mut codec_read, codec_off)
                .unwrap();
            assert_eq!(got_codec, Some(sym));
            assert_eq!(got_codec, got_tree);
            assert_eq!(codec_read, tree_read);
            assert_eq!(codec_read, codec_off);

            // Verify truncated EOF behavior matches `HuffTree::offset_receive` for every
            // shorter `max_bits` cut inside this symbol's code.
            for cut in align..codec_off {
                let mut tr = align;
                let mut cr = align;
                let rt = tree.offset_receive(&tree_buf, &mut tr, cut).unwrap();
                let rc = codec.offset_receive(&codec_buf, &mut cr, cut).unwrap();
                assert_eq!(rc, rt, "EOF mismatch for sym={sym} align={align} cut={cut}");
                assert_eq!(
                    cr, tr,
                    "EOF cursor mismatch for sym={sym} align={align} cut={cut}"
                );
            }
        }
    }

    // 2. Multi-byte pseudorandom stream covering all 256 symbols (including >9-bit codes).
    let mut payload = Vec::with_capacity(2048);
    let mut x: u32 = 0x1234_5678;
    for i in 0..2048u32 {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let sym = if i < 256 { i as u8 } else { (x >> 24) as u8 };
        payload.push(sym);
    }

    let mut tree_enc = vec![0xAAu8; 4096];
    let mut codec_enc = vec![0x55u8; 4096];
    let mut tree_bit = 0usize;
    let mut codec_bit = 0usize;
    let max_bits = tree_enc.len() << 3;

    for &b in &payload {
        tree.offset_transmit(b, &mut tree_enc, &mut tree_bit, max_bits)
            .unwrap();
        codec
            .offset_transmit(b, &mut codec_enc, &mut codec_bit, max_bits)
            .unwrap();
    }
    assert_eq!(codec_bit, tree_bit);
    let used = codec_bit.div_ceil(8);
    assert_eq!(&codec_enc[..used], &tree_enc[..used]);

    let mut dec_bit = 0usize;
    for &expected in &payload {
        let got = codec
            .offset_receive(&codec_enc, &mut dec_bit, codec_bit)
            .unwrap()
            .unwrap();
        assert_eq!(got, expected);
    }
    assert_eq!(dec_bit, codec_bit);
}

#[test]
fn add_ref_count_matches_repeated_add_ref_bit_for_bit() {
    let counts: &[(u8, u32)] = &[
        (0, 503),
        (1, 137),
        (2, 1),
        (3, 2),
        (4, 3),
        (5, 4),
        (6, 137),
        (7, 250),
        (8, 12),
        (9, 13),
        (10, 14),
        (255, 600),
        (42, 77),
        (0, 19),
        (6, 5),
    ];
    let mut slow = HuffTree::new();
    let mut fast = HuffTree::new();
    for &(sym, count) in counts {
        for _ in 0..count {
            slow.add_ref(sym);
        }
        fast.add_ref_count(sym, count);
        assert_eq!(fast.tree, slow.tree);
        assert_eq!(fast.lhead, slow.lhead);
        assert_eq!(fast.loc, slow.loc);
        assert_eq!(fast.node_ptrs, slow.node_ptrs);
        assert_eq!(fast.free_ptrs, slow.free_ptrs);
        assert_eq!(fast.nodes.len(), slow.nodes.len());
        for (f, s) in fast.nodes.iter().zip(&slow.nodes) {
            assert_eq!(
                (
                    f.left, f.right, f.parent, f.next, f.prev, f.head, f.weight, f.symbol
                ),
                (
                    s.left, s.right, s.parent, s.next, s.prev, s.head, s.weight, s.symbol
                ),
            );
        }
    }
    for sym in 0u8..=255 {
        assert_eq!(fast.symbol_code(sym), slow.symbol_code(sym));
    }
}
