use super::*;

fn entity_stream(numbers: &[i32]) -> Vec<u8> {
    let mut w = MsgWriter::new(MAX_MSGLEN);
    let base = EntityState::default();
    for &number in numbers {
        let to = EntityState {
            number,
            ..EntityState::default()
        };
        write_delta_entity(&mut w, &base, Some(&to), true, ProtocolProfile::EtLegacy).unwrap();
    }
    w.write_bits(ENTITYNUM_NONE, GENTITYNUM_BITS).unwrap();
    w.write_long(0).unwrap(); // trailing data so the stream is not at EOF
    w.into_bytes()
}

fn parse(bytes: &[u8]) -> Result<Vec<EntityState>, NetError> {
    let mut r = MsgReader::new(bytes);
    parse_packet_entities(&mut r, None, &BTreeMap::new(), ProtocolProfile::EtLegacy)
}

#[test]
fn packet_entities_accept_ascending_numbers() {
    let ents = parse(&entity_stream(&[0, 5, 1022])).unwrap();
    let nums: Vec<i32> = ents.iter().map(|e| e.number).collect();
    assert_eq!(nums, vec![0, 5, 1022]);
}

#[test]
fn packet_entities_reject_duplicate_or_descending_numbers() {
    // Repeated `new_num = 0` records must not amplify memory.
    assert!(matches!(
        parse(&entity_stream(&[0, 0, 0, 0])),
        Err(NetError::Protocol(_))
    ));
    assert!(matches!(
        parse(&entity_stream(&[7, 3])),
        Err(NetError::Protocol(_))
    ));
}

#[test]
fn history_survives_extreme_message_numbers() {
    // `latest + 1` / `new - old` must not overflow on crafted demos.
    let mut history = SnapshotHistory::new();
    for message_num in [i32::MAX, i32::MIN, -5, i32::MAX - 1, i32::MAX, 0] {
        history.record(Snapshot {
            message_num,
            valid: true,
            ..Snapshot::default()
        });
    }
    assert!(history.get(0).is_some());

    // `message_num - delta_byte` near `i32::MIN` saturates to an uncompressed snapshot.
    let profile = ProtocolProfile::EtLegacy;
    let old = Snapshot {
        message_num: 0,
        valid: true,
        ..Snapshot::default()
    };
    let snap = Snapshot {
        server_time: i32::MAX,
        message_num: 3,
        valid: true,
        ..Snapshot::default()
    };
    let mut w = MsgWriter::new(MAX_MSGLEN);
    w.set_bitstream();
    write_snapshot(&mut w, &snap, Some(&old), &BTreeMap::new(), profile).unwrap();
    w.write_byte(SvcOp::Eof as u8).unwrap();
    let bytes = w.into_bytes();
    let mut r = MsgReader::new(&bytes);
    r.set_bitstream();
    assert_eq!(r.read_byte().unwrap(), SvcOp::Snapshot as u8);
    let parsed = SnapshotHistory::new()
        .parse_snapshot(&mut r, i32::MIN + 1, 0, profile)
        .unwrap();
    assert_eq!(parsed.delta_num, i32::MIN);
    assert!(parsed.valid);
}

// `svc_download`, gamestate bounds, `PACKET_BACKUP` ring, entity merge.

fn bitstream(write: impl FnOnce(&mut MsgWriter)) -> Vec<u8> {
    let mut w = MsgWriter::new(MAX_MSGLEN);
    write(&mut w);
    w.into_bytes()
}

fn download(bytes: &[u8]) -> Result<DownloadMessage, NetError> {
    parse_download(&mut MsgReader::new(bytes))
}

#[test]
fn download_www_redirect_error_and_blocks_decode() {
    // `DLTYPE_WWW` (-1): url, size, flags (`SV_SetupDownloadFile` / `SV_CheckFallbackURL`).
    let www = bitstream(|w| {
        w.write_short(DLTYPE_WWW).unwrap();
        w.write_string("http://dl.invalid/x.pk3").unwrap();
        w.write_long(123_456).unwrap();
        w.write_long(DL_FLAG_URL).unwrap();
    });
    let expected = DownloadMessage::WwwRedirect {
        url: "http://dl.invalid/x.pk3".to_owned(),
        size: 123_456,
        flags: DL_FLAG_URL,
    };
    assert_eq!(download(&www).unwrap(), expected);

    // `SV_BadDownload`: block 0 with a negative size, followed by the reason.
    let err = bitstream(|w| {
        w.write_short(0).unwrap();
        w.write_long(-1).unwrap();
        w.write_string("File \"x.pk3\" not found on server")
            .unwrap();
    });
    let expected = DownloadMessage::Error("File \"x.pk3\" not found on server".to_owned());
    assert_eq!(download(&err).unwrap(), expected);

    // Block 0 carries the size, later blocks do not; an empty block is EOF.
    let first = bitstream(|w| {
        w.write_short(0).unwrap();
        w.write_long(4).unwrap();
        w.write_short(2).unwrap();
        w.write_data(b"PK").unwrap();
    });
    let expected = DownloadBlock {
        block: 0,
        total_size: Some(4),
        data: b"PK".to_vec(),
    };
    assert_eq!(download(&first).unwrap(), DownloadMessage::Block(expected));
    let last = bitstream(|w| {
        w.write_short(7).unwrap();
        w.write_short(0).unwrap();
    });
    let expected = DownloadBlock {
        block: 7,
        total_size: None,
        data: Vec::new(),
    };
    assert_eq!(download(&last).unwrap(), DownloadMessage::Block(expected));
}

#[test]
fn download_block_indices_past_i16_max_are_unsigned() {
    for block in [32_767u16, 32_768, 40_000, 65_534] {
        let bytes = bitstream(|w| {
            w.write_short(block as i16).unwrap();
            w.write_short(2).unwrap();
            w.write_data(b"ab").unwrap();
        });
        let expected = DownloadBlock {
            block,
            total_size: None,
            data: b"ab".to_vec(),
        };
        assert_eq!(
            download(&bytes).unwrap(),
            DownloadMessage::Block(expected),
            "{block}"
        );
    }
}

#[test]
fn malformed_downloads_are_rejected() {
    // Negative chunk length.
    let bad_len = bitstream(|w| {
        w.write_short(3).unwrap();
        w.write_short(-5).unwrap();
    });
    assert!(matches!(download(&bad_len), Err(NetError::Protocol(_))));

    // Chunk length larger than the remaining message.
    let truncated = bitstream(|w| {
        w.write_short(3).unwrap();
        w.write_short(1000).unwrap();
        w.write_data(b"abc").unwrap();
    });
    assert!(download(&truncated).is_err());
}

fn gamestate_body(write: impl FnOnce(&mut MsgWriter)) -> Result<Gamestate, NetError> {
    let bytes = bitstream(|w| {
        w.write_long(9).unwrap(); // serverCommandSequence
        write(w);
    });
    parse_gamestate(&mut MsgReader::new(&bytes), ProtocolProfile::EtLegacy)
}

#[test]
fn gamestate_rejects_bad_sub_opcodes_indices_and_truncation() {
    let ok = gamestate_body(|w| {
        w.write_byte(SvcOp::Configstring as u8).unwrap();
        w.write_short(0).unwrap();
        w.write_big_string(r"\mapname\old").unwrap();
        // A repeated index replaces the earlier string, like `CL_ParseGamestate`.
        w.write_byte(SvcOp::Configstring as u8).unwrap();
        w.write_short(0).unwrap();
        w.write_big_string(r"\mapname\oasis").unwrap();
        w.write_byte(SvcOp::Configstring as u8).unwrap();
        w.write_short((MAX_CONFIGSTRINGS - 1) as i16).unwrap();
        w.write_big_string("last").unwrap();
        w.write_byte(SvcOp::Eof as u8).unwrap();
        w.write_long(5).unwrap();
        w.write_long(-77).unwrap();
    })
    .unwrap();
    assert_eq!(ok.server_command_sequence, 9);
    assert_eq!(ok.configstrings.len(), 2);
    assert_eq!(ok.server_info().get("mapname"), Some("oasis"));
    let last = ok.configstrings.get(&1023).map(String::as_str);
    assert_eq!(last, Some("last"));
    assert_eq!((ok.client_num, ok.checksum_feed), (5, -77));

    for idx in [-1i16, MAX_CONFIGSTRINGS as i16, i16::MAX] {
        let res = gamestate_body(|w| {
            w.write_byte(SvcOp::Configstring as u8).unwrap();
            w.write_short(idx).unwrap();
            w.write_big_string("x").unwrap();
            w.write_byte(SvcOp::Eof as u8).unwrap();
        });
        assert!(matches!(res, Err(NetError::Protocol(_))), "index {idx}");
    }

    for op in [
        SvcOp::Bad as u8,
        SvcOp::Gamestate as u8,
        SvcOp::ServerCommand as u8,
        SvcOp::Snapshot as u8,
        42,
    ] {
        let res = gamestate_body(|w| w.write_byte(op).unwrap());
        assert!(matches!(res, Err(NetError::Protocol(_))), "sub-opcode {op}");
    }

    // No svc_EOF / clientNum / checksumFeed: the reader runs off the end.
    let truncated = gamestate_body(|w| {
        w.write_byte(SvcOp::Configstring as u8).unwrap();
        w.write_short(1).unwrap();
        w.write_big_string("x").unwrap();
    });
    assert!(truncated.is_err());
}

fn snapshot_header(write: impl FnOnce(&mut MsgWriter)) -> Vec<u8> {
    bitstream(|w| {
        w.write_long(1000).unwrap(); // serverTime
        w.write_byte(0).unwrap(); // deltaNum: uncompressed
        w.write_byte(0).unwrap(); // snapFlags
        write(w);
    })
}

#[test]
fn snapshot_area_mask_is_bounded_by_max_map_area_bytes() {
    let profile = ProtocolProfile::EtLegacy;
    let too_long = snapshot_header(|w| {
        w.write_byte((MAX_MAP_AREA_BYTES + 1) as u8).unwrap();
        w.write_data(&[0xFF; MAX_MAP_AREA_BYTES + 1]).unwrap();
    });
    let mut r = MsgReader::new(&too_long);
    let res = SnapshotHistory::new().parse_snapshot(&mut r, 1, 0, profile);
    assert!(matches!(res, Err(NetError::Protocol(_))));

    let snap = Snapshot {
        server_time: 1000,
        message_num: 1,
        area_mask: InlineAreaMask::from_slice(&[0xA5; MAX_MAP_AREA_BYTES]),
        valid: true,
        ..Snapshot::default()
    };
    let max_len = bitstream(|w| {
        write_snapshot(w, &snap, None, &BTreeMap::new(), profile).unwrap();
    });
    let mut r = MsgReader::new(&max_len);
    assert_eq!(r.read_byte().unwrap(), SvcOp::Snapshot as u8);
    let mut history = SnapshotHistory::new();
    let parsed = history.parse_snapshot(&mut r, 1, 0, profile).unwrap();
    assert_eq!(parsed.area_mask, snap.area_mask);
}

fn valid_snap(message_num: i32) -> Snapshot {
    Snapshot {
        message_num,
        server_time: message_num * 50,
        valid: true,
        ..Snapshot::default()
    }
}

#[test]
fn packet_backup_ring_wraps_and_invalidates_skipped_slots() {
    let mut history = SnapshotHistory::new();
    for n in 1..=40 {
        history.record(valid_snap(n));
    }
    assert_eq!(history.latest().map(|s| s.message_num), Some(40));
    // Slot 40 & PACKET_MASK == 8 now holds 40: message 8 is gone, 9..=40 remain.
    assert!(history.get(8).is_none());
    assert!((9..=40).all(|n| history.get(n).is_some()));
    assert!(history.get(41).is_none());
    assert!(history.get(-1).is_none());

    // Dropping message 41 invalidates the slot it would have reused (message 9), so a
    // wrapped-around delta can never reference stale data (`CL_ParseSnapshot`).
    history.record(valid_snap(42));
    assert!(history.get(9).is_none(), "skipped slot must be invalidated");
    assert!(history.get(10).is_none(), "overwritten by 42");
    assert!(history.get(11).is_some());

    // A gap of more than PACKET_BACKUP invalidates every older slot.
    history.record(valid_snap(42 + 3 * PACKET_BACKUP as i32));
    let latest = 42 + 3 * PACKET_BACKUP as i32;
    assert_eq!(history.latest().map(|s| s.message_num), Some(latest));
    assert!((1..latest).all(|n| history.get(n).is_none()));

    // Invalid snapshots are never recorded.
    history.record(Snapshot {
        valid: false,
        ..valid_snap(latest + 1)
    });
    assert_eq!(history.latest().map(|s| s.message_num), Some(latest));
}

#[test]
fn delta_from_a_snapshot_outside_the_ring_is_invalid() {
    let profile = ProtocolProfile::EtLegacy;
    let mut history = SnapshotHistory::new();
    for n in 1..=40 {
        history.record(valid_snap(n));
    }
    // Message 45 deltas from 5 (delta byte 40): older than PACKET_BACKUP, so gone.
    let old = valid_snap(5);
    let new = valid_snap(45);
    let bytes = bitstream(|w| {
        write_snapshot(w, &new, Some(&old), &BTreeMap::new(), profile).unwrap();
    });
    let mut r = MsgReader::new(&bytes);
    assert_eq!(r.read_byte().unwrap(), SvcOp::Snapshot as u8);
    let parsed = history.parse_snapshot(&mut r, 45, 0, profile).unwrap();
    assert_eq!(parsed.delta_num, 5);
    assert!(!parsed.valid);
    assert_eq!(history.latest().map(|s| s.message_num), Some(40));
    assert!(history.get(45).is_none());

    // The same delta from a snapshot still in the ring (message 20) is valid.
    let old = valid_snap(20);
    let bytes = bitstream(|w| {
        write_snapshot(w, &new, Some(&old), &BTreeMap::new(), profile).unwrap();
    });
    let mut r = MsgReader::new(&bytes);
    r.read_byte().unwrap();
    let parsed = history.parse_snapshot(&mut r, 45, 0, profile).unwrap();
    assert_eq!(parsed.delta_num, 20);
    assert!(parsed.valid);
    assert_eq!(history.latest().map(|s| s.message_num), Some(45));
}

fn numbered(number: i32, e_type: i32) -> EntityState {
    EntityState {
        number,
        e_type,
        ..EntityState::default()
    }
}

#[test]
fn packet_entities_merge_keeps_updates_removes_and_adds_from_baselines() {
    let profile = ProtocolProfile::EtLegacy;
    let old = [numbered(3, 1), numbered(5, 1), numbered(9, 1)];
    let mut baselines = BTreeMap::new();
    baselines.insert(7, numbered(7, 4));
    let bytes = bitstream(|w| {
        // 3: absent from the stream -> kept as is.
        write_delta_entity(w, &old[1], Some(&numbered(5, 2)), false, profile).unwrap();
        // 7: new, unchanged from its baseline (forced "no delta" record).
        write_delta_entity(w, &baselines[&7], Some(&numbered(7, 4)), true, profile).unwrap();
        // 9: removed.
        write_delta_entity(w, &old[2], None, true, profile).unwrap();
        w.write_bits(ENTITYNUM_NONE, GENTITYNUM_BITS).unwrap();
        w.write_long(0).unwrap();
    });
    let mut r = MsgReader::new(&bytes);
    let merged = parse_packet_entities(&mut r, Some(&old[..]), &baselines, profile).unwrap();
    assert_eq!(merged, vec![numbered(3, 1), numbered(5, 2), numbered(7, 4)]);
}

#[test]
fn packet_entities_reject_truncation_and_bad_field_counts() {
    let profile = ProtocolProfile::EtLegacy;
    // No ENTITYNUM_NONE terminator.
    let (null, four) = (EntityState::default(), numbered(4, 1));
    let mut w = MsgWriter::new(64);
    write_delta_entity(&mut w, &null, Some(&four), true, profile).unwrap();
    let bytes = w.into_bytes();
    let mut r = MsgReader::new(&bytes);
    let res = parse_packet_entities(&mut r, None, &BTreeMap::new(), profile);
    assert!(res.is_err());

    // A delta record claiming more fields than `entityState_t` has (`lc > numFields`).
    let bytes = bitstream(|w| {
        w.write_bits(4, GENTITYNUM_BITS).unwrap();
        w.write_bits(0, 1).unwrap(); // not removed
        w.write_bits(1, 1).unwrap(); // delta
        w.write_byte(200).unwrap(); // field count
        w.write_long(0).unwrap();
    });
    let mut r = MsgReader::new(&bytes);
    let res = parse_packet_entities(&mut r, None, &BTreeMap::new(), profile);
    assert!(matches!(res, Err(NetError::Protocol(_))));
}

fn server_message_with(
    profile: ProtocolProfile,
    cmd_seq: &mut i32,
    history: &mut SnapshotHistory,
    write: impl FnOnce(&mut MsgWriter),
) -> Result<ServerMessage, NetError> {
    let bytes = bitstream(|w| {
        w.write_long(0).unwrap(); // reliable acknowledge
        write(w);
    });
    let mut r = MsgReader::new(&bytes);
    parse_server_message(&mut r, 1, cmd_seq, history, profile)
}

fn server_message(
    profile: ProtocolProfile,
    write: impl FnOnce(&mut MsgWriter),
) -> Result<ServerMessage, NetError> {
    server_message_with(profile, &mut 0, &mut SnapshotHistory::new(), write)
}

fn commands_of(events: &[ServerEvent]) -> Vec<(i32, &str)> {
    events
        .iter()
        .filter_map(|ev| match ev {
            ServerEvent::ServerCommand {
                sequence, command, ..
            } => Some((*sequence, &**command)),
            _ => None,
        })
        .collect()
}

#[test]
fn server_message_rejects_unknown_and_gamestate_only_opcodes() {
    let legacy = ProtocolProfile::EtLegacy;
    // svc_bad, svc_configstring and svc_baseline (gamestate-only), then unknown opcodes.
    for op in [0u8, 3, 4, 11, 255] {
        let res = server_message(legacy, |w| w.write_byte(op).unwrap());
        assert!(matches!(res, Err(NetError::Protocol(_))), "opcode {op}");
    }

    // A message that just stops (no svc_EOF) is an error; svc_nop alone is skipped.
    let res = server_message(legacy, |w| w.write_byte(SvcOp::Nop as u8).unwrap());
    assert!(matches!(res, Err(NetError::UnexpectedEof(_))));
    let res = server_message(legacy, |w| {
        w.write_byte(SvcOp::Nop as u8).unwrap();
        w.write_byte(SvcOp::Eof as u8).unwrap();
    });
    assert!(res.unwrap().events.is_empty());
}

#[test]
fn server_commands_are_deduplicated_and_strip_high_ascii_on_260b() {
    let commands = |w: &mut MsgWriter| {
        for (seq, cmd) in [(4, "a"), (5, "say caf\u{e9}"), (5, "b"), (6, "100%")] {
            w.write_byte(SvcOp::ServerCommand as u8).unwrap();
            w.write_long(seq).unwrap();
            w.write_string(cmd).unwrap();
        }
        w.write_byte(SvcOp::Eof as u8).unwrap();
    };
    for (profile, say) in [
        (ProtocolProfile::EtLegacy, "say caf\u{e9}"),
        (ProtocolProfile::Et260b, "say caf.."),
    ] {
        let mut cmd_seq = 4;
        let mut history = SnapshotHistory::new();
        let msg = server_message_with(profile, &mut cmd_seq, &mut history, commands).unwrap();
        // Sequence 4 is already executed and the second 5 is a duplicate.
        assert_eq!(msg.events.len(), 2, "{profile:?}");
        assert_eq!(commands_of(&msg.events), vec![(5, say), (6, "100.")]);
        assert_eq!(cmd_seq, 6);
    }
}

#[test]
fn server_command_keeps_raw_bytes_of_invalid_utf8() {
    // A 2.60b player named `J\xf6rg` on an ET:Legacy server, which does not strip
    // high-ASCII for a compatible client.
    let raw: &[u8] = b"cs 689 \"n\\J\xf6rg\"";
    let msg = server_message(ProtocolProfile::EtLegacy, |w| {
        w.write_byte(SvcOp::ServerCommand as u8).unwrap();
        w.write_long(1).unwrap();
        w.write_data(raw).unwrap();
        w.write_byte(0).unwrap();
        w.write_byte(SvcOp::Eof as u8).unwrap();
    })
    .unwrap();
    assert_eq!(msg.events.len(), 1, "{:?}", msg.events);
    let ServerEvent::ServerCommand {
        command, raw: got, ..
    } = &msg.events[0]
    else {
        panic!("expected a server command, got {:?}", msg.events);
    };
    assert_eq!(got.as_slice(), raw);
    assert_eq!(command, "cs 689 \"n\\Jörg\"");
}

#[test]
fn gamestate_message_resets_snapshot_history() {
    let legacy = ProtocolProfile::EtLegacy;
    let mut history = SnapshotHistory::new();
    history.record(valid_snap(3));
    let mut cmd_seq = 0;
    let gs = Gamestate {
        server_command_sequence: 17,
        ..Gamestate::default()
    };
    let msg = server_message_with(legacy, &mut cmd_seq, &mut history, |w| {
        write_gamestate(w, &gs, legacy).unwrap();
        w.write_byte(SvcOp::Eof as u8).unwrap();
    })
    .unwrap();
    assert_eq!(msg.events, vec![ServerEvent::Gamestate(gs)]);
    assert_eq!(cmd_seq, 17);
    assert!(history.get(3).is_none());
    assert!(history.latest().is_none());
}

#[test]
fn server_message_rejects_duplicate_snapshots_and_caps_events() {
    let legacy = ProtocolProfile::EtLegacy;
    let base_entities: Vec<EntityState> = (0..64).map(|i| numbered(i, 1)).collect();
    let base = Snapshot {
        message_num: 1,
        server_time: 100,
        entities: base_entities.clone(),
        valid: true,
        ..Snapshot::default()
    };
    let delta = Snapshot {
        message_num: 2,
        server_time: 150,
        entities: base_entities,
        valid: true,
        ..Snapshot::default()
    };

    // A normal packet with a reliable command followed by a single delta snapshot succeeds.
    let mut history = SnapshotHistory::new();
    history.record(base.clone());
    let mut cmd_seq = 0;
    let ok_bytes = bitstream(|w| {
        w.write_long(0).unwrap();
        w.write_byte(SvcOp::ServerCommand as u8).unwrap();
        w.write_long(1).unwrap();
        w.write_string("print \"ok\"").unwrap();
        write_snapshot(w, &delta, Some(&base), &BTreeMap::new(), legacy).unwrap();
        w.write_byte(SvcOp::Eof as u8).unwrap();
    });
    let ok = parse_server_message(
        &mut MsgReader::new(&ok_bytes),
        2,
        &mut cmd_seq,
        &mut history,
        legacy,
    )
    .unwrap();
    assert_eq!(ok.events.len(), 2);

    // Many delta snapshots packed into one server message are rejected on the second snapshot.
    let mut history = SnapshotHistory::new();
    history.record(base.clone());
    let mut cmd_seq = 0;
    let amp_bytes = bitstream(|w| {
        w.write_long(0).unwrap();
        for _ in 0..16 {
            write_snapshot(w, &delta, Some(&base), &BTreeMap::new(), legacy).unwrap();
        }
        w.write_byte(SvcOp::Eof as u8).unwrap();
    });
    let res = parse_server_message(
        &mut MsgReader::new(&amp_bytes),
        2,
        &mut cmd_seq,
        &mut history,
        legacy,
    );
    assert!(matches!(res, Err(NetError::Protocol(_))));
}
