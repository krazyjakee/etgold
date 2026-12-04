use super::*;
use crate::msg::MsgWriter;

#[test]
fn xor_encode_and_decode_are_involutions() {
    let mut msg = MsgWriter::new(256);
    msg.write_long(42).unwrap(); // server_id
    msg.write_long(7).unwrap(); // message_acknowledge
    msg.write_long(3).unwrap(); // reliable_acknowledge
    msg.write_string("cp 42 111 222 333").unwrap();
    let original = msg.into_bytes();
    assert!(original.len() > CL_ENCODE_START);

    let mut buf = original.clone();
    netchan_encode(
        &mut buf,
        0x1357_2468,
        42,
        7,
        "cs 0 \"\\mapname\\oasis\"",
        false,
    );
    assert_eq!(&buf[..CL_ENCODE_START], &original[..CL_ENCODE_START]);
    assert_ne!(&buf[CL_ENCODE_START..], &original[CL_ENCODE_START..]);

    // XOR is self-inverse with identical inputs.
    netchan_encode(
        &mut buf,
        0x1357_2468,
        42,
        7,
        "cs 0 \"\\mapname\\oasis\"",
        false,
    );
    assert_eq!(buf, original);

    // Server->Client decode roundtrip (starts at CL_DECODE_START = 4).
    let mut sv_buf = original.clone();
    netchan_decode(&mut sv_buf, 0x1357_2468, 19, "team r 1 8", false);
    assert_eq!(&sv_buf[..CL_DECODE_START], &original[..CL_DECODE_START]);
    assert_ne!(&sv_buf[CL_DECODE_START..], &original[CL_DECODE_START..]);
    netchan_decode(&mut sv_buf, 0x1357_2468, 19, "team r 1 8", false);
    assert_eq!(sv_buf, original);
}

#[test]
fn encode_sanitizes_percent_and_high_ascii_like_sv_netchan_decode() {
    let mut msg = MsgWriter::new(256);
    msg.write_long(42).unwrap();
    msg.write_long(7).unwrap();
    msg.write_long(3).unwrap();
    msg.write_string("cp 42 111 222 333 some more bytes")
        .unwrap();
    let original = msg.into_bytes();

    // '%' is always replaced with '.', on both protocol profiles.
    let mut a = original.clone();
    netchan_encode(&mut a, 99, 42, 7, "say 100%", false);
    let mut b = original.clone();
    netchan_encode(&mut b, 99, 42, 7, "say 100.", false);
    assert_eq!(a, b);

    // High-ASCII bytes are replaced only when `strip_high_ascii` (vanilla 2.60b).
    let high = "say caf\u{e9}";
    let mut c = original.clone();
    netchan_encode(&mut c, 99, 42, 7, high, true);
    let mut d = original.clone();
    netchan_encode(&mut d, 99, 42, 7, "say caf..", true);
    assert_eq!(c, d);
    let mut e = original.clone();
    netchan_encode(&mut e, 99, 42, 7, high, false);
    assert_ne!(c, e);

    // The header variant forwards the flag.
    let mut f = original.clone();
    netchan_encode_from_header(&mut f, 99, true, |_| high).unwrap();
    assert_eq!(f, c);
}

#[test]
fn dropped_count_does_not_overflow_at_sequence_limits() {
    let mut chan = Netchan::new_client(1);
    chan.incoming_sequence = i32::MIN;
    let mut pkt = 5u32.to_le_bytes().to_vec();
    pkt.push(0);
    let res = chan.process(&pkt).unwrap().unwrap();
    assert_eq!(res.sequence, 5);
    chan.incoming_sequence = i32::MAX;
    assert!(chan.process(&pkt).unwrap().is_none());
}

#[test]
fn netchan_fragments_and_reassembles_large_20kb_gamestate() {
    let mut server = Netchan::new(NetSource::Server, 0);
    let mut client = Netchan::new_client(27961);

    // 20 KiB payload (> 16 KiB gamestate)
    let big_payload: Vec<u8> = (0..20_480).map(|i| ((i * 31 + 7) & 0xff) as u8).collect();
    let datagrams = server.transmit_all(&big_payload).unwrap();
    assert_eq!(datagrams.len(), big_payload.len().div_ceil(FRAGMENT_SIZE));

    let mut reassembled = None;
    for (idx, dgram) in datagrams.iter().enumerate() {
        let res = client.process(dgram).unwrap();
        if idx + 1 < datagrams.len() {
            assert!(res.is_none(), "fragment {idx} completed prematurely");
        } else {
            reassembled = res;
        }
    }

    let pkt = reassembled.expect("final fragment must yield reassembled packet");
    assert_eq!(pkt.sequence, 1);
    assert_eq!(pkt.dropped, 0);
    assert_eq!(pkt.payload, big_payload);
}

#[test]
fn netchan_exact_fragment_size_multiple_sends_trailing_zero_fragment() {
    let mut server = Netchan::new(NetSource::Server, 0);
    let mut client = Netchan::new_client(12345);

    let exact = vec![0xAB; FRAGMENT_SIZE * 2];
    let datagrams = server.transmit_all(&exact).unwrap();
    assert_eq!(datagrams.len(), 3); // 1300 + 1300 + 0

    assert!(client.process(&datagrams[0]).unwrap().is_none());
    assert!(client.process(&datagrams[1]).unwrap().is_none());
    let pkt = client.process(&datagrams[2]).unwrap().unwrap();
    assert_eq!(pkt.payload, exact);
}

// Known answers, hostile framing, reordering and overflow.

#[test]
fn xor_scramblers_match_hand_computed_cl_netchan_vectors() {
    // CL_Netchan_Encode with challenge ^ serverId ^ messageAcknowledge == 0 and the
    // acknowledged server command "A": key ^= 'A' << (i & 1) from byte 12 on, i.e.
    // 0x41, 0x41 ^ 0x82, ^ 0x41, ^ 0x82.
    let mut buf = [0u8; 16];
    netchan_encode(&mut buf, 0x7700, 0x5500, 0x2200, "A", false);
    assert_eq!(buf[..12], [0u8; 12]);
    assert_eq!(buf[12..], [0x41u8, 0xC3, 0x82, 0x00]);

    // CL_Netchan_Decode: only the low byte of challenge ^ sequence seeds the key and the
    // first 4 payload bytes (the reliable acknowledge) stay clear.
    let mut buf = [0u8; 8];
    netchan_decode(&mut buf, 0x1234_5600, 0x101, "A", false);
    assert_eq!(buf, [0, 0, 0, 0, 0x40, 0xC2, 0x83, 0x01]);

    // An empty command leaves the key constant.
    let mut buf = [0u8; 8];
    netchan_decode(&mut buf, 0, 0x5A, "", false);
    assert_eq!(buf, [0, 0, 0, 0, 0x5A, 0x5A, 0x5A, 0x5A]);

    // Payloads that end at the start offset are untouched.
    let mut short = [0xEEu8; CL_ENCODE_START];
    netchan_encode(&mut short, 1, 2, 3, "A", false);
    assert_eq!(short, [0xEE; CL_ENCODE_START]);
    let mut short = [0xEEu8; CL_DECODE_START];
    netchan_decode(&mut short, 1, 2, "A", false);
    assert_eq!(short, [0xEE; CL_DECODE_START]);
}

#[test]
fn header_variants_read_huffman_acknowledges_and_reject_truncation() {
    let mut msg = MsgWriter::new(64);
    msg.write_long(9).unwrap(); // server_id
    msg.write_long(10).unwrap(); // message_acknowledge
    msg.write_long(11).unwrap(); // reliable_acknowledge
    msg.write_string("payload").unwrap();
    let plain = msg.into_bytes();

    let mut seen = None;
    let lookup = |rel_ack: i32| {
        seen = Some(rel_ack);
        "cmd"
    };
    let mut via_header = plain.clone();
    netchan_encode_from_header(&mut via_header, 77, false, lookup).unwrap();
    assert_eq!(seen, Some(11));
    let mut direct = plain.clone();
    netchan_encode(&mut direct, 77, 9, 10, "cmd", false);
    assert_eq!(via_header, direct);

    // Server -> client: the first long is the reliable acknowledge.
    let mut seen = None;
    let lookup = |rel_ack: i32| {
        seen = Some(rel_ack);
        "cmd"
    };
    let mut via_header = plain.clone();
    let rel_ack = netchan_decode_from_header(&mut via_header, 77, 5, true, lookup).unwrap();
    assert_eq!((rel_ack, seen), (9, Some(9)));
    let mut direct = plain.clone();
    netchan_decode(&mut direct, 77, 5, "cmd", true);
    assert_eq!(via_header, direct);

    // Short client payloads are not scrambled and never consult the command table.
    let mut tiny = vec![1u8; CL_ENCODE_START];
    let no_lookup = |_: i32| -> &'static str { panic!("no lookup") };
    netchan_encode_from_header(&mut tiny, 77, false, no_lookup).unwrap();
    assert_eq!(tiny, vec![1u8; CL_ENCODE_START]);
    // A server payload too short for its reliable acknowledge is an error.
    let res = netchan_decode_from_header(&mut [], 77, 5, false, |_| "x");
    assert!(matches!(res, Err(NetError::UnexpectedEof(_))));
}

fn header(sequence: u32) -> Vec<u8> {
    sequence.to_le_bytes().to_vec()
}

fn fragment(sequence: u32, start: i16, len: i16, data: &[u8]) -> Vec<u8> {
    let mut pkt = header(sequence | FRGMNT_BIT);
    pkt.extend_from_slice(&start.to_le_bytes());
    pkt.extend_from_slice(&len.to_le_bytes());
    pkt.extend_from_slice(data);
    pkt
}

fn invalid(res: Result<Option<NetchanPacket>, NetError>) -> bool {
    matches!(res, Err(NetError::InvalidNetchan(_)))
}

#[test]
fn runts_missing_qport_and_bad_fragment_headers_are_rejected() {
    for side in [NetSource::Client, NetSource::Server] {
        let mut chan = Netchan::new(side, 1);
        assert!(invalid(chan.process(&[])), "{side:?}");
        assert!(invalid(chan.process(&[1, 0, 0])), "{side:?}");
    }

    // Client -> server packets must carry the 2-byte qport.
    let mut server = Netchan::new(NetSource::Server, 0);
    assert!(invalid(server.process(&header(1))));
    assert!(invalid(server.process(&[1, 0, 0, 0, 0x39])));
    let mut with_qport = header(1);
    with_qport.extend_from_slice(&27961u16.to_le_bytes());
    with_qport.extend_from_slice(b"data");
    let pkt = server.process(&with_qport).unwrap().unwrap();
    assert_eq!(pkt.payload, b"data");

    let mut client = Netchan::new_client(1);
    // Fragment bit set but the 4-byte fragment header is cut short.
    let mut cut = header(1 | FRGMNT_BIT);
    cut.extend_from_slice(&[0, 0, 4]);
    assert!(invalid(client.process(&cut)));
    // Negative fragment start / length.
    assert!(invalid(client.process(&fragment(1, -1, 4, b"abcd"))));
    assert!(invalid(client.process(&fragment(1, 0, -4, b"abcd"))));
    // Fragment length larger than the datagram.
    assert!(invalid(client.process(&fragment(1, 0, 100, b"abcd"))));
    // None of the rejected packets advanced the channel.
    assert_eq!(client.incoming_sequence, 0);
    let pkt = client
        .process(&fragment(1, 0, 4, b"abcd"))
        .unwrap()
        .unwrap();
    assert_eq!(pkt.sequence, 1);
    assert_eq!(pkt.payload, b"abcd");
}

#[test]
fn duplicate_and_out_of_order_sequences_are_dropped_and_gaps_counted() {
    let mut chan = Netchan::new_client(1);
    let pkt = |seq: u32| {
        let mut p = header(seq);
        p.push(seq as u8);
        p
    };
    assert_eq!(chan.process(&pkt(5)).unwrap().unwrap().dropped, 4);
    assert!(chan.process(&pkt(5)).unwrap().is_none(), "duplicate");
    assert!(chan.process(&pkt(3)).unwrap().is_none(), "stale");
    let next = chan.process(&pkt(6)).unwrap().unwrap();
    assert_eq!((next.sequence, next.dropped), (6, 0));
    assert_eq!(next.payload, vec![6]);
    let gap = chan.process(&pkt(9)).unwrap().unwrap();
    assert_eq!((gap.sequence, gap.dropped), (9, 2));
    assert_eq!((chan.incoming_sequence, chan.dropped), (9, 2));
}

fn three_fragments(sequence: i32) -> (Vec<u8>, Vec<Vec<u8>>) {
    let mut server = Netchan::new(NetSource::Server, 0);
    server.outgoing_sequence = sequence;
    let payload: Vec<u8> = (0..3000u32)
        .map(|i| (i * 7 + sequence as u32) as u8)
        .collect();
    let datagrams = server.transmit_all(&payload).unwrap();
    assert_eq!(datagrams.len(), 3); // 1300 + 1300 + 400
    assert_eq!(server.outgoing_sequence, sequence + 1);
    (payload, datagrams)
}

#[test]
fn reordered_or_missing_fragments_never_deliver_a_corrupt_message() {
    let (_, first) = three_fragments(1);
    let mut client = Netchan::new_client(1);
    // Middle fragment first: its offset does not match what was collected (0), dropped.
    assert!(client.process(&first[1]).unwrap().is_none());
    assert!(client.process(&first[0]).unwrap().is_none());
    // The last fragment now arrives with a hole before it: still incomplete.
    assert!(client.process(&first[2]).unwrap().is_none());
    assert_eq!(client.incoming_sequence, 0, "nothing delivered");

    // The next message reassembles from scratch even after the broken one.
    let (payload, second) = three_fragments(2);
    assert!(client.process(&second[0]).unwrap().is_none());
    assert!(client.process(&second[1]).unwrap().is_none());
    let pkt = client.process(&second[2]).unwrap().unwrap();
    assert_eq!((pkt.sequence, pkt.dropped), (2, 1));
    assert_eq!(pkt.payload, payload);

    // A late fragment of the abandoned message is now stale.
    assert!(client.process(&first[1]).unwrap().is_none());
    assert_eq!(client.incoming_sequence, 2);
}

#[test]
fn interleaved_fragments_never_splice_two_messages() {
    let (_, old) = three_fragments(1);
    let (_, new) = three_fragments(2);
    let mut client = Netchan::new_client(1);
    // `Netchan_Process` keeps one reassembly buffer and restarts it whenever the fragment
    // sequence changes, so interleaving loses both messages instead of mixing them.
    for dgram in [&old[0], &new[0], &old[1], &new[1], &old[2], &new[2]] {
        assert!(client.process(dgram).unwrap().is_none());
    }
    assert_eq!(client.incoming_sequence, 0);

    // The next complete message still gets through.
    let (payload, resent) = three_fragments(3);
    assert!(client.process(&resent[0]).unwrap().is_none());
    assert!(client.process(&resent[1]).unwrap().is_none());
    let pkt = client.process(&resent[2]).unwrap().unwrap();
    assert_eq!(pkt.sequence, 3);
    assert_eq!(pkt.payload, payload);
}

#[test]
fn server_side_reassembles_client_fragments_after_the_qport() {
    let mut client = Netchan::new_client(0xBEEF);
    let payload: Vec<u8> = (0..2700u32).map(|i| (i % 251) as u8).collect();
    let datagrams = client.transmit_all(&payload).unwrap();
    assert_eq!(datagrams.len(), 3);
    assert!(datagrams.iter().all(|d| d[4..6] == 0xBEEFu16.to_le_bytes()));
    let mut server = Netchan::new(NetSource::Server, 0);
    assert!(server.process(&datagrams[0]).unwrap().is_none());
    assert!(server.process(&datagrams[1]).unwrap().is_none());
    let pkt = server.process(&datagrams[2]).unwrap().unwrap();
    assert_eq!(pkt.payload, payload);
}

#[test]
fn oversized_messages_are_rejected_on_both_ends() {
    let mut server = Netchan::new(NetSource::Server, 0);
    let too_big = vec![0u8; MAX_MSGLEN + 1];
    let res = server.transmit(&too_big);
    assert!(matches!(res, Err(NetError::InvalidNetchan(_))));

    // A hostile peer streaming full-size fragments past MAX_MSGLEN.
    let mut client = Netchan::new_client(1);
    let chunk = vec![0x5Au8; FRAGMENT_SIZE];
    let mut start = 0usize;
    let res = loop {
        let pkt = fragment(1, start as i16, FRAGMENT_SIZE as i16, &chunk);
        match client.process(&pkt) {
            Ok(None) => start += FRAGMENT_SIZE,
            other => break other,
        }
        assert!(start <= MAX_MSGLEN, "overflow must be detected");
    };
    assert!(invalid(res));
    assert!(start + FRAGMENT_SIZE > MAX_MSGLEN);
    assert_eq!(client.incoming_sequence, 0);
}

#[test]
fn scratch_buffer_transmit_and_process_reuse_allocations() {
    let mut client = Netchan::new_client(0x1234);
    let mut server = Netchan::new(NetSource::Server, 0);
    let mut tx_buf = Vec::with_capacity(MAX_PACKETLEN);
    let mut rx_buf = Vec::with_capacity(MAX_MSGLEN);
    let tx_ptr = tx_buf.as_ptr();
    let rx_ptr = rx_buf.as_ptr();

    // Unfragmented roundtrip reuses both buffers.
    let small = b"hello world";
    assert!(!client.transmit_into(small, &mut tx_buf).unwrap());
    let hdr = server.process_into(&tx_buf, &mut rx_buf).unwrap().unwrap();
    assert_eq!(
        hdr,
        NetchanHeader {
            sequence: 1,
            dropped: 0
        }
    );
    assert_eq!(rx_buf.as_slice(), small);
    assert_eq!(tx_buf.as_ptr(), tx_ptr);
    assert_eq!(rx_buf.as_ptr(), rx_ptr);

    // Fragmented roundtrip (including exact multiple of FRAGMENT_SIZE) reuses both buffers.
    let big: Vec<u8> = (0..FRAGMENT_SIZE * 2).map(|i| (i & 0xff) as u8).collect();
    let mut more = client.transmit_into(&big, &mut tx_buf).unwrap();
    assert!(more);
    let mut frames = 1usize;
    let mut done = server.process_into(&tx_buf, &mut rx_buf).unwrap();
    while more {
        assert!(done.is_none());
        assert!(client.transmit_next_fragment_into(&mut tx_buf));
        frames += 1;
        done = server.process_into(&tx_buf, &mut rx_buf).unwrap();
        more = client.unsent_fragments;
    }
    assert_eq!(frames, 3);
    let hdr = done.expect("final fragment must complete");
    assert_eq!(
        hdr,
        NetchanHeader {
            sequence: 2,
            dropped: 0
        }
    );
    assert_eq!(rx_buf, big);
    assert_eq!(tx_buf.as_ptr(), tx_ptr);
    assert_eq!(rx_buf.as_ptr(), rx_ptr);
}

#[test]
fn unsent_buffer_shrinks_after_large_gamestate_burst_completes() {
    let mut server = Netchan::new(NetSource::Server, 0);
    let mut client = Netchan::new_client(27961);
    let mut tx_buf = Vec::with_capacity(MAX_PACKETLEN);
    let mut rx_buf = Vec::with_capacity(MAX_MSGLEN);

    // Large 24 KiB gamestate burst expands `unsent_buffer`, then releases it on completion.
    let gamestate: Vec<u8> = (0..24_576).map(|i| ((i * 19 + 3) & 0xff) as u8).collect();
    assert!(server.transmit_into(&gamestate, &mut tx_buf).unwrap());
    assert!(server.unsent_buffer.capacity() >= gamestate.len());

    let mut completed = client.process_into(&tx_buf, &mut rx_buf).unwrap();
    while server.unsent_fragments {
        assert!(completed.is_none());
        assert!(server.transmit_next_fragment_into(&mut tx_buf));
        completed = client.process_into(&tx_buf, &mut rx_buf).unwrap();
    }
    assert!(completed.is_some());
    assert_eq!(rx_buf, gamestate);
    assert!(!server.unsent_fragments);
    assert_eq!(server.unsent_buffer.len(), 0);
    assert_eq!(server.unsent_buffer.capacity(), 0);

    // Small 2-fragment payload stays at or below threshold without shrinking to 0.
    let small_frag: Vec<u8> = (0..FRAGMENT_SIZE + 200).map(|i| (i & 0xff) as u8).collect();
    assert!(server.transmit_into(&small_frag, &mut tx_buf).unwrap());
    assert!(client.process_into(&tx_buf, &mut rx_buf).unwrap().is_none());
    assert!(server.transmit_next_fragment_into(&mut tx_buf));
    assert!(client.process_into(&tx_buf, &mut rx_buf).unwrap().is_some());
    assert_eq!(rx_buf, small_frag);
    assert!(server.unsent_buffer.capacity() <= UNSENT_BUFFER_SHRINK_THRESHOLD);
    assert!(server.unsent_buffer.capacity() >= small_frag.len());
}

#[test]
fn fragment_buffer_allocates_lazily_and_shrinks_after_large_reassembly() {
    let mut server = Netchan::new(NetSource::Server, 0);
    let mut client = Netchan::new_client(27962);
    assert_eq!(server.fragment_buffer.capacity(), 0);
    assert_eq!(client.fragment_buffer.capacity(), 0);

    let mut tx_buf = Vec::with_capacity(MAX_PACKETLEN);
    let mut rx_buf = Vec::with_capacity(MAX_MSGLEN);

    // Unfragmented packets never allocate `fragment_buffer`.
    let small = b"steady-state clc_move packet";
    assert!(!client.transmit_into(small, &mut tx_buf).unwrap());
    let hdr = server
        .process_into(&tx_buf, &mut rx_buf)
        .unwrap()
        .expect("unfragmented packet");
    assert_eq!(hdr.sequence, 1);
    assert_eq!(rx_buf.as_slice(), small.as_slice());
    assert_eq!(server.fragment_buffer.capacity(), 0);

    // Large 24 KiB fragmented burst allocates lazily, reassembles bit-exact, then shrinks.
    let big: Vec<u8> = (0..24_576).map(|i| ((i * 29 + 7) & 0xff) as u8).collect();
    assert!(server.transmit_into(&big, &mut tx_buf).unwrap());
    let mut completed = client.process_into(&tx_buf, &mut rx_buf).unwrap();
    assert!(client.fragment_buffer.capacity() >= FRAGMENT_SIZE);
    while server.unsent_fragments {
        assert!(completed.is_none());
        assert!(server.transmit_next_fragment_into(&mut tx_buf));
        completed = client.process_into(&tx_buf, &mut rx_buf).unwrap();
    }
    assert!(completed.is_some());
    assert_eq!(rx_buf, big);
    assert_eq!(client.fragment_length, 0);
    assert_eq!(client.fragment_buffer.len(), 0);
    assert_eq!(client.fragment_buffer.capacity(), 0);

    // Exact multiple of FRAGMENT_SIZE (trailing 0-byte fragment) also reassembles cleanly.
    let exact_mult: Vec<u8> = (0..FRAGMENT_SIZE * 3)
        .map(|i| ((i * 11 + 5) & 0xff) as u8)
        .collect();
    let dgrams = server.transmit_all(&exact_mult).unwrap();
    assert_eq!(dgrams.len(), 4);
    let mut out = None;
    for d in &dgrams {
        out = client.process_into(d, &mut rx_buf).unwrap();
    }
    assert!(out.is_some());
    assert_eq!(rx_buf, exact_mult);
    assert_eq!(client.fragment_buffer.capacity(), 0);
}
