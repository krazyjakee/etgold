//! Demo playback and `democlip`: round trip through the `.dm_84` writer, seeking
//! with rewind keyframes, and clip export validity.

use std::collections::BTreeMap;

use etgold_net::{
    ClientEvent, DemoReader, DemoWriter, EntityState, Gamestate, InlineAreaMask, MAX_MSGLEN,
    MsgWriter, NATIVE_ENTITYNUM_NONE, PlayerState, ProtocolProfile, Snapshot, SvcOp, list_demos,
    read_demo_messages, write_snapshot,
};

const PROFILE: ProtocolProfile = ProtocolProfile::EtLegacy;
/// `sv_fps 20`.
const FRAME_MS: i32 = 50;
const FIRST_TIME: i32 = 100_000;
const FIRST_SEQ: i32 = 500;
/// Snapshots delta from the one two packets back, as with ~100 ms of ping.
const DELTA_LAG: i32 = 2;

fn gamestate() -> Gamestate {
    let mut configstrings = BTreeMap::new();
    configstrings.insert(0, r"\mapname\oasis\sv_hostname\Gold".to_owned());
    configstrings.insert(1, r"\sv_serverid\77\sv_fps\20".to_owned());
    let mut baselines = BTreeMap::new();
    for n in [8u16, 9] {
        baselines.insert(
            n,
            EntityState {
                number: i32::from(n),
                e_type: 1,
                ..EntityState::default()
            },
        );
    }
    Gamestate {
        server_command_sequence: 3,
        configstrings,
        baselines,
        client_num: 2,
        checksum_feed: 42,
    }
}

fn snapshot(i: i32) -> Snapshot {
    let time = FIRST_TIME + i * FRAME_MS;
    let seq = FIRST_SEQ + i;
    Snapshot {
        server_time: time,
        message_num: seq,
        delta_num: if i >= DELTA_LAG { seq - DELTA_LAG } else { -1 },
        area_mask: InlineAreaMask::from_slice(&[0xff]),
        player_state: PlayerState {
            command_time: time,
            client_num: 2,
            ..PlayerState::default()
        },
        entities: vec![
            EntityState {
                number: 8,
                e_type: 1,
                time: i,
                ..EntityState::default()
            },
            EntityState {
                number: 9,
                e_type: 1,
                e_flags: i & 0xff,
                ..EntityState::default()
            },
        ],
        valid: true,
        ..Snapshot::default()
    }
}

/// Builds a demo of `count` snapshots. Snapshot 40 carries a `cs` update and 41 a `print`.
fn build_demo(count: i32) -> Vec<u8> {
    let gs = gamestate();
    let mut writer = DemoWriter::new(Vec::new());
    writer.write_header(&gs, 0, FIRST_SEQ, PROFILE).unwrap();
    let snaps: Vec<Snapshot> = (0..count).map(snapshot).collect();
    for (i, snap) in snaps.iter().enumerate() {
        let i = i32::try_from(i).unwrap();
        let mut w = MsgWriter::new(MAX_MSGLEN);
        w.set_bitstream();
        w.write_long(0).unwrap();
        let commands: &[(i32, &str)] = match i {
            40 => &[(4, r#"cs 20 "hello""#)],
            41 => &[(4, r#"cs 20 "hello""#), (5, "print \"round\"")],
            _ => &[],
        };
        for (seq, cmd) in commands {
            w.write_byte(SvcOp::ServerCommand as u8).unwrap();
            w.write_long(*seq).unwrap();
            w.write_string(cmd).unwrap();
        }
        let old = (i >= DELTA_LAG).then(|| &snaps[(i - DELTA_LAG) as usize]);
        write_snapshot(&mut w, snap, old, &gs.baselines, PROFILE).unwrap();
        w.write_byte(SvcOp::Eof as u8).unwrap();
        writer
            .write_message(snap.message_num, &w.into_bytes())
            .unwrap();
    }
    writer.finish().unwrap()
}

fn snapshots(events: &[ClientEvent]) -> Vec<&Snapshot> {
    events
        .iter()
        .filter_map(|e| match e {
            ClientEvent::Snapshot(s) => Some(s.as_ref()),
            _ => None,
        })
        .collect()
}

#[test]
fn reader_round_trips_the_demo_writer() {
    let bytes = build_demo(200);
    let mut reader = DemoReader::from_bytes(&bytes, PROFILE).unwrap();
    let info = reader.info().clone();
    assert_eq!(info.map, "oasis");
    assert_eq!(info.client_num, 2);
    assert_eq!(info.sv_fps, 20);
    assert_eq!(info.snapshots, 200);
    assert_eq!(info.messages, 201);
    assert_eq!(info.first_server_time, FIRST_TIME);
    assert_eq!(info.last_server_time, FIRST_TIME + 199 * FRAME_MS);
    assert_eq!(info.duration_ms(), 199 * FRAME_MS);

    let mut events = Vec::new();
    while let Some(evs) = reader.read_message().unwrap() {
        events.extend(evs);
    }
    assert!(reader.is_finished());
    assert!(matches!(events.first(), Some(ClientEvent::Gamestate(gs)) if gs.client_num == 2));
    let snaps = snapshots(&events);
    assert_eq!(snaps.len(), 200);
    assert!(snaps.iter().all(|s| s.valid));
    assert_eq!(snaps[123].entities[0].time, 123);
    assert_eq!(snaps[123].entities[1].e_flags, 123);
    // The resent `cs` (sequence 4) is delivered once, like `NetClient` does.
    let commands: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            ClientEvent::ServerCommand { command, .. } => Some(command.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(commands, vec![r#"cs 20 "hello""#, "print \"round\""]);
    assert_eq!(reader.gamestate().unwrap().configstrings[&20], "hello");
}

#[test]
fn read_until_keeps_the_next_snapshot_buffered() {
    let bytes = build_demo(50);
    let mut reader = DemoReader::from_bytes(&bytes, PROFILE).unwrap();
    let events = reader.read_until(FIRST_TIME + 120).unwrap();
    assert!(matches!(events.first(), Some(ClientEvent::Gamestate(_))));
    assert_eq!(reader.snap_server_time(), Some(FIRST_TIME + 150));
    let events = reader.read_until(FIRST_TIME + 120).unwrap();
    assert!(
        events.is_empty(),
        "nothing more is needed for the same time"
    );
}

fn assert_within_one_snapshot(reader: &DemoReader, target: i32) {
    let snap = reader.snap_server_time().unwrap();
    assert!(
        snap > target && snap <= target + FRAME_MS,
        "snapshot {snap} should be the first after {target}"
    );
}

#[test]
fn seek_and_rewind_land_within_one_snapshot() {
    // 60 s demo with few keyframes, so thinning kicks in.
    let bytes = build_demo(1200);
    let mut reader = DemoReader::from_records(read_demo_messages(&bytes), PROFILE, 4).unwrap();
    let keyframes = reader.keyframe_times();
    assert!(
        keyframes.len() <= 5 && keyframes.len() >= 2,
        "{keyframes:?}"
    );
    assert!(keyframes.windows(2).all(|w| w[0] < w[1]));

    // `seek 50`: forward from the start.
    let target = FIRST_TIME + 50_000;
    let events = reader.seek(target).unwrap();
    assert_within_one_snapshot(&reader, target);
    assert!(snapshots(&events).iter().all(|s| s.valid));

    // `rewind 10`: back through a keyframe, starting with a gamestate reset.
    let target = target - 10_000;
    let events = reader.seek(target).unwrap();
    assert_within_one_snapshot(&reader, target);
    let Some(ClientEvent::Gamestate(gs)) = events.first() else {
        panic!("a rewind restarts the cgame with a gamestate");
    };
    assert_eq!(
        gs.configstrings[&20], "hello",
        "configstrings as of the keyframe"
    );
    let snaps = snapshots(&events);
    assert!(
        snaps.first().unwrap().server_time <= target,
        "a snapshot before the target"
    );
    assert!(
        snaps.iter().all(|s| s.valid),
        "deltas resolve after the restore"
    );

    // Seeking before the first keyframe restarts; past the end clamps.
    let target = FIRST_TIME + 1_000;
    let events = reader.seek(target).unwrap();
    assert_within_one_snapshot(&reader, target);
    assert!(matches!(events.first(), Some(ClientEvent::Gamestate(_))));
    reader.seek(i32::MAX).unwrap();
    assert_eq!(
        reader.snap_server_time(),
        Some(reader.info().last_server_time)
    );
    assert!(reader.is_finished());
}

#[test]
fn democlip_exports_a_playable_range() {
    let bytes = build_demo(400);
    let reader = DemoReader::from_bytes(&bytes, PROFILE).unwrap();
    let start = FIRST_TIME + 5_000;
    let end = FIRST_TIME + 8_000;
    let clip = reader.clip(start, end).unwrap();
    assert_eq!(&clip[clip.len() - 8..], &[0xff; 8], "end marker");

    let mut clipped = DemoReader::from_bytes(&clip, PROFILE).unwrap();
    let info = clipped.info().clone();
    assert_eq!(info.first_server_time, start);
    assert_eq!(info.last_server_time, end);
    assert_eq!(info.snapshots, 61);
    assert_eq!(info.map, "oasis");

    let mut events = Vec::new();
    while let Some(evs) = clipped.read_message().unwrap() {
        events.extend(evs);
    }
    let Some(ClientEvent::Gamestate(gs)) = events.first() else {
        panic!("clip starts with a gamestate");
    };
    assert_eq!(
        gs.configstrings[&20], "hello",
        "configstrings set before the clip are kept"
    );
    let snaps = snapshots(&events);
    assert_eq!(snaps.len(), 61);
    assert!(
        snaps.iter().all(|s| s.valid),
        "deltas into the cut part were re-encoded"
    );
    assert_eq!(snaps[0].delta_num, -1);
    assert_eq!(snaps[10].entities[0].time, 110);

    assert!(
        reader
            .clip(FIRST_TIME + 50_000, FIRST_TIME + 60_000)
            .is_err()
    );
    assert!(reader.clip(end, start).is_err());
}

#[test]
fn demo_listing_finds_nested_demos() {
    let dir = std::env::temp_dir().join(format!("etgold-demo-list-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("2026-11")).unwrap();
    std::fs::write(dir.join("b.dm_84"), b"x").unwrap();
    std::fs::write(dir.join("A.DM_84"), b"x").unwrap();
    std::fs::write(dir.join("old.dm_83"), b"x").unwrap();
    std::fs::write(dir.join("2026-11/c.dm_84"), b"x").unwrap();
    assert_eq!(list_demos(&dir), vec!["2026-11/c", "A", "b"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// One server message: `commands`, then `snap` delta-encoded from `old`.
fn message(
    snap: &Snapshot,
    old: Option<&Snapshot>,
    gs: &Gamestate,
    commands: &[(i32, &str)],
) -> Vec<u8> {
    let mut w = MsgWriter::new(MAX_MSGLEN);
    w.set_bitstream();
    w.write_long(0).unwrap();
    for (seq, cmd) in commands {
        w.write_byte(SvcOp::ServerCommand as u8).unwrap();
        w.write_long(*seq).unwrap();
        w.write_string(cmd).unwrap();
    }
    write_snapshot(&mut w, snap, old, &gs.baselines, PROFILE).unwrap();
    w.write_byte(SvcOp::Eof as u8).unwrap();
    w.into_bytes()
}

fn second_map() -> Gamestate {
    let mut gs = gamestate();
    gs.configstrings
        .insert(0, r"\mapname\goldrush\sv_hostname\Gold".to_owned());
    gs.server_command_sequence = 10;
    gs
}

/// `first` snapshots of oasis from [`FIRST_TIME`], then a map change to goldrush whose server
/// time restarts at `second_start` for `second` snapshots.
fn build_multi_map_demo(first: i32, second: i32, second_start: i32) -> Vec<u8> {
    let gs = gamestate();
    let mut writer = DemoWriter::new(Vec::new());
    writer.write_header(&gs, 0, FIRST_SEQ, PROFILE).unwrap();
    let snaps: Vec<Snapshot> = (0..first).map(snapshot).collect();
    for (i, snap) in snaps.iter().enumerate() {
        let old = (i >= DELTA_LAG as usize).then(|| &snaps[i - DELTA_LAG as usize]);
        writer
            .write_message(snap.message_num, &message(snap, old, &gs, &[]))
            .unwrap();
    }
    let gs2 = second_map();
    let seq = FIRST_SEQ + first;
    let gs_msg = etgold_net::demo::gamestate_message(&gs2, 0, PROFILE).unwrap();
    writer.write_message(seq, &gs_msg).unwrap();
    for i in 0..second {
        let mut snap = snapshot(i);
        snap.server_time = second_start + i * FRAME_MS;
        snap.player_state.command_time = snap.server_time;
        snap.message_num = seq + 1 + i;
        snap.delta_num = -1;
        writer
            .write_message(snap.message_num, &message(&snap, None, &gs2, &[]))
            .unwrap();
    }
    writer.finish().unwrap()
}

fn mapname(events: &[ClientEvent]) -> Option<String> {
    events.iter().rev().find_map(|e| match e {
        ClientEvent::Gamestate(gs) => gs.server_info().get("mapname").map(str::to_owned),
        _ => None,
    })
}

#[test]
fn multi_map_demo_has_one_timeline_per_map() {
    // The second map's server time restarts below the first's.
    let second_start = 5_000;
    let bytes = build_multi_map_demo(300, 300, second_start);
    let mut reader = DemoReader::from_bytes(&bytes, PROFILE).unwrap();
    let info = reader.info().clone();
    assert_eq!(info.segments, 2);
    assert_eq!(info.map, "oasis");
    assert_eq!(info.first_server_time, FIRST_TIME);
    assert_eq!(info.last_server_time, FIRST_TIME + 299 * FRAME_MS);
    assert_eq!(
        reader.segment_range(1),
        Some((second_start, second_start + 299 * FRAME_MS))
    );

    // Seeking anywhere never panics (`clamp` with min > max).
    for target in [i32::MIN, 0, second_start, FIRST_TIME + 1_000, i32::MAX] {
        reader.seek(target).unwrap();
    }

    // Playing through the map change stops at the new map's first snapshot instead of
    // consuming the rest of the demo with the old, higher target time.
    reader.restart();
    let events = reader.read_until(FIRST_TIME + 298 * FRAME_MS).unwrap();
    assert_eq!(mapname(&events).as_deref(), Some("oasis"));
    let events = reader.read_until(FIRST_TIME + 299 * FRAME_MS).unwrap();
    assert_eq!(mapname(&events).as_deref(), Some("goldrush"));
    assert_eq!(reader.snap_server_time(), Some(second_start));
    assert_eq!(reader.current_segment(), 1);
    assert_eq!(
        reader.current_range(),
        (second_start, second_start + 299 * FRAME_MS)
    );
    assert!(!reader.is_finished());

    // The second map has its own keyframes, and seeks stay inside its timeline.
    let keyframes = reader.keyframe_times();
    assert!(!keyframes.is_empty());
    assert!(
        keyframes
            .iter()
            .all(|&t| (second_start..second_start + 300 * FRAME_MS).contains(&t))
    );
    let target = second_start + 12_000;
    reader.seek(target).unwrap();
    assert_within_one_snapshot(&reader, target);
    let target = second_start + 1_000;
    let events = reader.seek(target).unwrap();
    assert_within_one_snapshot(&reader, target);
    assert_eq!(mapname(&events).as_deref(), Some("goldrush"));
    assert_eq!(reader.current_segment(), 1);
}

#[test]
fn seek_inside_the_interpolation_window_does_not_rewind() {
    let bytes = build_demo(400);
    let mut reader = DemoReader::from_bytes(&bytes, PROFILE).unwrap();
    reader.seek(FIRST_TIME + 10_020).unwrap();
    let snap = reader.snap_server_time().unwrap();
    assert_eq!(snap, FIRST_TIME + 10_050);
    let position = reader.position();
    // Forward and backward within `[previous snapshot, newest snapshot)`.
    for target in [FIRST_TIME + 10_040, FIRST_TIME + 10_000] {
        assert!(reader.seek(target).unwrap().is_empty());
        assert_eq!(reader.position(), position, "no rewind for {target}");
    }
}

#[test]
fn reversed_and_extreme_server_times_do_not_panic() {
    let gs = gamestate();
    let times = [i32::MAX, i32::MAX, 50, i32::MIN, i32::MAX, 10];
    let mut writer = DemoWriter::new(Vec::new());
    writer.write_header(&gs, 0, i32::MIN, PROFILE).unwrap();
    let nums = [i32::MIN, i32::MIN + 1, i32::MAX - 1, i32::MAX, 0, 1];
    for (time, num) in times.into_iter().zip(nums) {
        let mut snap = snapshot(0);
        snap.server_time = time;
        snap.message_num = num;
        writer
            .write_message(num, &message(&snap, None, &gs, &[]))
            .unwrap();
    }
    let bytes = writer.finish().unwrap();
    let mut reader = DemoReader::from_bytes(&bytes, PROFILE).unwrap();
    let info = reader.info().clone();
    assert_eq!(info.first_server_time, i32::MIN);
    assert_eq!(info.last_server_time, i32::MAX);
    assert_eq!(info.duration_ms(), i32::MAX);
    // Snapshots at `i32::MAX` capture a single keyframe instead of one per record.
    assert_eq!(reader.keyframe_times(), vec![i32::MAX]);
    for target in [i32::MIN, -1, 0, 50, i32::MAX] {
        reader.seek(target).unwrap();
    }
    assert!(reader.clip(0, i32::MAX).is_ok());
}

#[test]
fn records_after_a_disconnect_are_not_counted() {
    let gs = gamestate();
    let mut writer = DemoWriter::new(Vec::new());
    writer.write_header(&gs, 0, FIRST_SEQ, PROFILE).unwrap();
    for i in 0..20 {
        let mut snap = snapshot(i);
        snap.delta_num = -1;
        let commands: &[(i32, &str)] = if i == 9 { &[(4, "disconnect")] } else { &[] };
        writer
            .write_message(snap.message_num, &message(&snap, None, &gs, commands))
            .unwrap();
    }
    let bytes = writer.finish().unwrap();
    let mut reader = DemoReader::from_bytes(&bytes, PROFILE).unwrap();
    // Header + 10 messages, the last one carrying the `disconnect`.
    assert_eq!(reader.info().messages, 11);
    let mut count = 0;
    while reader.read_message().unwrap().is_some() {
        count += 1;
    }
    assert_eq!(count, 11);
}

#[test]
fn clip_header_and_bcs_reassembly_stay_consistent() {
    let gs = gamestate();
    let mut writer = DemoWriter::new(Vec::new());
    writer.write_header(&gs, 0, FIRST_SEQ, PROFILE).unwrap();
    for i in 0..200 {
        let mut snap = snapshot(i);
        snap.delta_num = -1;
        let commands: &[(i32, &str)] = match i {
            // A big configstring started before the clip and completed inside it.
            80 => &[(4, r#"bcs0 22 "abc""#), (5, "print \"before\"")],
            90 => &[(6, r#"bcs1 22 "def""#)],
            // The first clip message changes a configstring.
            100 => &[(7, r#"cs 21 "new""#)],
            101 => &[(8, r#"bcs2 22 "ghi""#)],
            _ => &[],
        };
        writer
            .write_message(snap.message_num, &message(&snap, None, &gs, commands))
            .unwrap();
    }
    let bytes = writer.finish().unwrap();
    let reader = DemoReader::from_bytes(&bytes, PROFILE).unwrap();
    let start = FIRST_TIME + 100 * FRAME_MS;
    let clip = reader.clip(start, start + 2_000).unwrap();

    let mut clipped = DemoReader::from_bytes(&clip, PROFILE).unwrap();
    let mut events = Vec::new();
    while let Some(evs) = clipped.read_message().unwrap() {
        events.extend(evs);
    }
    let Some(ClientEvent::Gamestate(header)) = events.first() else {
        panic!("clip starts with a gamestate");
    };
    assert!(
        !header.configstrings.contains_key(&21),
        "commands of the first clip message are not baked into the header"
    );
    let commands: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            ClientEvent::ServerCommand { command, .. } => Some(command.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(commands, vec![r#"cs 21 "new""#, r#"cs 22 "abcdefghi""#]);
    let configstrings = &clipped.gamestate().unwrap().configstrings;
    assert_eq!(configstrings[&21], "new");
    assert_eq!(configstrings[&22], "abcdefghi");
}

/// A vanilla 2.60b demo is detected from its `CS_SERVERINFO` version and read with
/// `msg->strip` (high-ASCII text becomes '.'), unlike ET:Legacy which keeps the bytes.
#[test]
fn vanilla_260b_demo_is_detected_and_strips_high_ascii() {
    let vanilla = ProtocolProfile::Et260b;
    let mut gs = gamestate();
    let server_info = r"\mapname\oasis\version\ET 2.60b linux-i386 May  8 2006";
    gs.configstrings.insert(0, server_info.to_owned());
    let mut writer = DemoWriter::new(Vec::new());
    writer.write_header(&gs, 0, FIRST_SEQ, vanilla).unwrap();
    let mut w = MsgWriter::new(MAX_MSGLEN);
    w.write_long(0).unwrap();
    w.write_byte(SvcOp::ServerCommand as u8).unwrap();
    w.write_long(4).unwrap();
    w.write_string("print \"caf\u{e9}\"").unwrap();
    write_snapshot(&mut w, &snapshot(0), None, &gs.baselines, vanilla).unwrap();
    w.write_byte(SvcOp::Eof as u8).unwrap();
    writer.write_message(FIRST_SEQ, &w.into_bytes()).unwrap();
    let bytes = writer.finish().unwrap();

    let records = read_demo_messages(&bytes);
    assert_eq!(DemoReader::detect_profile(&records), vanilla);
    for (profile, print) in [
        (vanilla, "print \"caf..\""),
        (ProtocolProfile::EtLegacy, "print \"caf\u{e9}\""),
    ] {
        let mut reader = DemoReader::from_bytes(&bytes, profile).unwrap();
        assert_eq!(reader.profile(), profile);
        let mut events = Vec::new();
        while let Some(evs) = reader.read_message().unwrap() {
            events.extend(evs);
        }
        let commands: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                ClientEvent::ServerCommand { command, .. } => Some(command.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(commands, vec![print], "{profile:?}");
        assert_eq!(snapshots(&events).len(), 1);
    }
}

fn native_gamestate(map: &str) -> Gamestate {
    let mut configstrings = BTreeMap::new();
    configstrings.insert(
        0,
        format!(r"\mapname\{map}\sv_hostname\ETGold Native\version\ETGold 0.1.0"),
    );
    configstrings.insert(
        1,
        r"\sv_serverid\88\sv_fps\20\etgold_profile\native".to_owned(),
    );
    let mut baselines = BTreeMap::new();
    for n in [100u16, 1024, 4096, 8190] {
        baselines.insert(
            n,
            EntityState {
                number: i32::from(n),
                e_type: 1,
                other_entity_num: 100,
                ..EntityState::default()
            },
        );
    }
    Gamestate {
        server_command_sequence: 3,
        configstrings,
        baselines,
        client_num: 100,
        checksum_feed: 99,
    }
}

fn native_snapshot(i: i32, base_time: i32, base_seq: i32, delta_lag: i32) -> Snapshot {
    let time = base_time + i * FRAME_MS;
    let seq = base_seq + i;
    Snapshot {
        server_time: time,
        message_num: seq,
        delta_num: if delta_lag > 0 && i >= delta_lag {
            seq - delta_lag
        } else {
            -1
        },
        area_mask: InlineAreaMask::from_slice(&[0xff]),
        player_state: PlayerState {
            command_time: time,
            client_num: 100,
            ground_entity_num: NATIVE_ENTITYNUM_NONE,
            ..PlayerState::default()
        },
        entities: vec![
            EntityState {
                number: 100,
                e_type: 1,
                time: i,
                ..EntityState::default()
            },
            EntityState {
                number: 1024,
                e_type: 1,
                time: i + 10,
                other_entity_num: 8190,
                ..EntityState::default()
            },
            EntityState {
                number: 4096,
                e_type: 1,
                e_flags: i & 0xff,
                ..EntityState::default()
            },
            EntityState {
                number: 8190,
                e_type: 1,
                time: i + 20,
                ground_entity_num: 4096,
                ..EntityState::default()
            },
        ],
        valid: true,
        ..Snapshot::default()
    }
}

fn message_with_profile(
    snap: &Snapshot,
    old: Option<&Snapshot>,
    gs: &Gamestate,
    commands: &[(i32, &str)],
    profile: ProtocolProfile,
) -> Vec<u8> {
    let mut w = MsgWriter::new(MAX_MSGLEN);
    w.set_bitstream();
    w.set_strip_high_ascii(profile.strip_high_ascii());
    w.write_long(0).unwrap();
    for (seq, cmd) in commands {
        w.write_byte(SvcOp::ServerCommand as u8).unwrap();
        w.write_long(*seq).unwrap();
        w.write_string(cmd).unwrap();
    }
    write_snapshot(&mut w, snap, old, &gs.baselines, profile).unwrap();
    w.write_byte(SvcOp::Eof as u8).unwrap();
    w.into_bytes()
}

fn build_native_demo(count: i32) -> Vec<u8> {
    let native = ProtocolProfile::EtGoldNative;
    let gs = native_gamestate("ironvalley");
    let mut writer = DemoWriter::new(Vec::new());
    writer.write_header(&gs, 0, FIRST_SEQ, native).unwrap();
    let snaps: Vec<Snapshot> = (0..count)
        .map(|i| native_snapshot(i, FIRST_TIME, FIRST_SEQ, DELTA_LAG))
        .collect();
    for (i, snap) in snaps.iter().enumerate() {
        let old = (i >= DELTA_LAG as usize).then(|| &snaps[i - DELTA_LAG as usize]);
        writer
            .write_message(
                snap.message_num,
                &message_with_profile(snap, old, &gs, &[], native),
            )
            .unwrap();
    }
    writer.finish().unwrap()
}

#[test]
fn native_128_player_demo_detects_profile_decodes_seeks_and_clips() {
    let bytes = build_native_demo(400);
    let records = read_demo_messages(&bytes);
    assert_eq!(
        DemoReader::detect_profile(&records),
        ProtocolProfile::EtGoldNative
    );

    // Both pre-detected `EtGoldNative` and fallback `EtLegacy` decode 13-bit Native demos cleanly.
    for initial in [ProtocolProfile::EtGoldNative, ProtocolProfile::EtLegacy] {
        let mut reader = DemoReader::from_bytes(&bytes, initial).unwrap();
        let info = reader.info().clone();
        assert_eq!(info.map, "ironvalley");
        assert_eq!(info.client_num, 100);
        assert_eq!(info.snapshots, 400);

        let mut events = Vec::new();
        while let Some(evs) = reader.read_message().unwrap() {
            events.extend(evs);
        }
        assert_eq!(reader.profile(), ProtocolProfile::EtGoldNative);
        let snaps = snapshots(&events);
        assert_eq!(snaps.len(), 400);
        assert!(snaps.iter().all(|s| s.valid));
        let last = snaps.last().unwrap();
        assert_eq!(last.player_state.client_num, 100);
        assert_eq!(last.player_state.ground_entity_num, NATIVE_ENTITYNUM_NONE);
        let nums: Vec<i32> = last.entities.iter().map(|e| e.number).collect();
        assert_eq!(nums, vec![100, 1024, 4096, 8190]);
        assert_eq!(last.entities[1].other_entity_num, 8190);
        assert_eq!(last.entities[3].ground_entity_num, 4096);

        // Seek forward, rewind through a keyframe, and restart to the start of the demo.
        let forward_target = FIRST_TIME + 15_000;
        let forward_events = reader.seek(forward_target).unwrap();
        assert_within_one_snapshot(&reader, forward_target);
        assert_eq!(reader.profile(), ProtocolProfile::EtGoldNative);
        assert!(
            snapshots(&forward_events)
                .last()
                .unwrap()
                .entities
                .iter()
                .any(|e| e.number == 8190)
        );

        let rewind_target = FIRST_TIME + 7_000;
        let rewind_events = reader.seek(rewind_target).unwrap();
        assert_within_one_snapshot(&reader, rewind_target);
        assert_eq!(reader.profile(), ProtocolProfile::EtGoldNative);
        let rewind_snaps = snapshots(&rewind_events);
        assert!(rewind_snaps.iter().all(|s| s.valid));
        assert!(
            rewind_snaps
                .last()
                .unwrap()
                .entities
                .iter()
                .any(|e| e.number == 8190)
        );

        let restart_target = FIRST_TIME + 500;
        let restart_events = reader.seek(restart_target).unwrap();
        assert_within_one_snapshot(&reader, restart_target);
        assert_eq!(reader.profile(), ProtocolProfile::EtGoldNative);
        assert!(snapshots(&restart_events).iter().all(|s| s.valid));

        // `democlip` exports a playable Native `.dm_84` with 13-bit entities and baselines.
        let clip_start = FIRST_TIME + 5_000;
        let clip_end = FIRST_TIME + 8_000;
        let clip = reader.clip(clip_start, clip_end).unwrap();
        let clip_records = read_demo_messages(&clip);
        assert_eq!(
            DemoReader::detect_profile(&clip_records),
            ProtocolProfile::EtGoldNative
        );
        let mut clipped = DemoReader::from_bytes(&clip, ProtocolProfile::EtGoldNative).unwrap();
        assert_eq!(clipped.info().snapshots, 61);
        let mut clip_events = Vec::new();
        while let Some(evs) = clipped.read_message().unwrap() {
            clip_events.extend(evs);
        }
        let clip_snaps = snapshots(&clip_events);
        assert_eq!(clip_snaps.len(), 61);
        assert!(clip_snaps.iter().all(|s| s.valid));
        assert!(
            clip_snaps[10]
                .entities
                .iter()
                .any(|e| e.number == 8190 && e.ground_entity_num == 4096)
        );
    }
}

#[test]
fn mid_demo_gamestate_transitions_between_classic_and_native() {
    let classic = ProtocolProfile::EtLegacy;
    let native = ProtocolProfile::EtGoldNative;
    let seg_snaps = 250;

    let mut gs0 = gamestate();
    gs0.configstrings.insert(
        0,
        r"\mapname\oasis\sv_hostname\Gold\version\ET Legacy v2.83.2 linux-x86_64".to_owned(),
    );
    let gs1 = native_gamestate("ironvalley");
    // Segment 2 reverts to Classic with `etgold_profile` omitted from `CS_SYSTEMINFO`.
    let gs2 = second_map();

    let mut writer = DemoWriter::new(Vec::new());
    writer.write_header(&gs0, 0, FIRST_SEQ, classic).unwrap();

    // Segment 0: Classic (oasis).
    let snaps0: Vec<Snapshot> = (0..seg_snaps).map(snapshot).collect();
    for (i, snap) in snaps0.iter().enumerate() {
        let old = (i >= DELTA_LAG as usize).then(|| &snaps0[i - DELTA_LAG as usize]);
        writer
            .write_message(
                snap.message_num,
                &message_with_profile(snap, old, &gs0, &[], classic),
            )
            .unwrap();
    }

    // Segment 1: Native (ironvalley) with 13-bit entities and delta snapshots.
    let seg1_gs_seq = FIRST_SEQ + seg_snaps;
    let gs1_msg = etgold_net::demo::gamestate_message(&gs1, 0, native).unwrap();
    writer.write_message(seg1_gs_seq, &gs1_msg).unwrap();
    let seg1_start = 10_000;
    let seg1_base_seq = seg1_gs_seq + 1;
    let snaps1: Vec<Snapshot> = (0..seg_snaps)
        .map(|i| native_snapshot(i, seg1_start, seg1_base_seq, DELTA_LAG))
        .collect();
    for (i, snap) in snaps1.iter().enumerate() {
        let old = (i >= DELTA_LAG as usize).then(|| &snaps1[i - DELTA_LAG as usize]);
        writer
            .write_message(
                snap.message_num,
                &message_with_profile(snap, old, &gs1, &[], native),
            )
            .unwrap();
    }

    // Segment 2: Classic (goldrush) after Native, omitting `etgold_profile`.
    let seg2_gs_seq = seg1_base_seq + seg_snaps;
    let gs2_msg = etgold_net::demo::gamestate_message(&gs2, 0, classic).unwrap();
    writer.write_message(seg2_gs_seq, &gs2_msg).unwrap();
    let seg2_start = 2_000;
    let seg2_base_seq = seg2_gs_seq + 1;
    let snaps2: Vec<Snapshot> = (0..seg_snaps)
        .map(|i| {
            let mut snap = snapshot(i);
            snap.server_time = seg2_start + i * FRAME_MS;
            snap.player_state.command_time = snap.server_time;
            snap.message_num = seg2_base_seq + i;
            snap.delta_num = if i >= DELTA_LAG {
                snap.message_num - DELTA_LAG
            } else {
                -1
            };
            snap
        })
        .collect();
    for (i, snap) in snaps2.iter().enumerate() {
        let old = (i >= DELTA_LAG as usize).then(|| &snaps2[i - DELTA_LAG as usize]);
        writer
            .write_message(
                snap.message_num,
                &message_with_profile(snap, old, &gs2, &[], classic),
            )
            .unwrap();
    }

    let bytes = writer.finish().unwrap();
    let records = read_demo_messages(&bytes);
    assert_eq!(DemoReader::detect_profile(&records), classic);

    let mut reader = DemoReader::from_bytes(&bytes, classic).unwrap();
    assert_eq!(reader.info().segments, 3);
    assert_eq!(reader.info().snapshots, (seg_snaps * 3) as usize);

    // Segment 0 -> Segment 1 (Classic -> Native).
    let evs0 = reader
        .read_until(FIRST_TIME + (seg_snaps - 2) * FRAME_MS)
        .unwrap();
    assert_eq!(mapname(&evs0).as_deref(), Some("oasis"));
    assert_eq!(reader.profile(), classic);

    let evs1 = reader
        .read_until(FIRST_TIME + (seg_snaps - 1) * FRAME_MS)
        .unwrap();
    assert_eq!(mapname(&evs1).as_deref(), Some("ironvalley"));
    assert_eq!(reader.current_segment(), 1);
    assert_eq!(reader.profile(), native);
    assert!(
        snapshots(&evs1)
            .last()
            .unwrap()
            .entities
            .iter()
            .any(|e| e.number == 8190)
    );

    // Seek forward, rewind via keyframe, and restart inside Segment 1 (Native).
    let seg1_mid = seg1_start + 10_000;
    reader.seek(seg1_mid).unwrap();
    assert_within_one_snapshot(&reader, seg1_mid);
    assert_eq!(reader.profile(), native);
    let seg1_early = seg1_start + 500;
    let restart_evs = reader.seek(seg1_early).unwrap();
    assert_within_one_snapshot(&reader, seg1_early);
    assert_eq!(mapname(&restart_evs).as_deref(), Some("ironvalley"));
    assert_eq!(reader.profile(), native);
    assert!(
        snapshots(&restart_evs)
            .last()
            .unwrap()
            .entities
            .iter()
            .any(|e| e.number == 8190)
    );

    // Segment 1 -> Segment 2 (Native -> Classic).
    let evs2 = reader
        .read_until(seg1_start + (seg_snaps - 1) * FRAME_MS)
        .unwrap();
    assert_eq!(mapname(&evs2).as_deref(), Some("goldrush"));
    assert_eq!(reader.current_segment(), 2);
    assert_eq!(reader.profile(), classic);
    assert!(
        snapshots(&evs2)
            .last()
            .unwrap()
            .entities
            .iter()
            .any(|e| e.number == 8)
    );

    // Seek forward and restart inside Segment 2 (Classic).
    let seg2_mid = seg2_start + 10_000;
    reader.seek(seg2_mid).unwrap();
    assert_within_one_snapshot(&reader, seg2_mid);
    assert_eq!(reader.profile(), classic);
    let seg2_early = seg2_start + 500;
    let seg2_restart = reader.seek(seg2_early).unwrap();
    assert_within_one_snapshot(&reader, seg2_early);
    assert_eq!(mapname(&seg2_restart).as_deref(), Some("goldrush"));
    assert_eq!(reader.profile(), classic);
}

#[test]
fn mid_demo_systeminfo_cs_command_switches_profile() {
    let classic = ProtocolProfile::EtLegacy;
    let native = ProtocolProfile::EtGoldNative;
    let gs = gamestate();

    let mut writer = DemoWriter::new(Vec::new());
    writer.write_header(&gs, 0, FIRST_SEQ, classic).unwrap();

    // Snapshot 0 (Classic) carries `cs 1` switching to Native for subsequent messages.
    let mut s0 = snapshot(0);
    s0.delta_num = -1;
    let cmd0 = r#"cs 1 "\sv_serverid\77\sv_fps\20\etgold_profile\native""#;
    let cmds0 = [(4, cmd0)];
    writer
        .write_message(
            s0.message_num,
            &message_with_profile(&s0, None, &gs, &cmds0, classic),
        )
        .unwrap();

    // Snapshot 1 (Native, 13-bit entity #8190) carries `cs 1` switching back to Classic.
    let s1 = native_snapshot(1, FIRST_TIME, FIRST_SEQ, 0);
    let cmd1 = r#"cs 1 "\sv_serverid\77\sv_fps\20\etgold_profile\classic""#;
    let cmds1 = [(5, cmd1)];
    writer
        .write_message(
            s1.message_num,
            &message_with_profile(&s1, None, &gs, &cmds1, native),
        )
        .unwrap();

    // Snapshot 2 (Classic again).
    let mut s2 = snapshot(2);
    s2.delta_num = -1;
    writer
        .write_message(
            s2.message_num,
            &message_with_profile(&s2, None, &gs, &[], classic),
        )
        .unwrap();

    let bytes = writer.finish().unwrap();
    let mut reader = DemoReader::from_bytes(&bytes, classic).unwrap();
    assert_eq!(reader.info().snapshots, 3);

    let mut events = Vec::new();
    while let Some(evs) = reader.read_message().unwrap() {
        events.extend(evs);
    }
    assert_eq!(reader.profile(), classic);
    let snaps = snapshots(&events);
    assert_eq!(snaps.len(), 3);
    assert!(snaps.iter().all(|s| s.valid));
    assert!(snaps[1].entities.iter().any(|e| e.number == 8190));
    assert!(snaps[2].entities.iter().any(|e| e.number == 8));
}
