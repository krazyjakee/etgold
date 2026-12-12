use super::*;

#[test]
fn seek_plan_prefers_the_closest_start() {
    let kf = [10_000, 20_000, 30_000];
    // Ahead of the current snapshot with no closer keyframe: keep reading.
    assert_eq!(
        plan_seek(Some(12_000), &kf, 15_000, 1_000),
        SeekPlan::Forward
    );
    // Far ahead: jump to the keyframe past the current position.
    assert_eq!(
        plan_seek(Some(12_000), &kf, 35_000, 1_000),
        SeekPlan::Keyframe(2)
    );
    // Behind: rewind to the last keyframe a second before the target.
    assert_eq!(
        plan_seek(Some(32_000), &kf, 20_500, 1_000),
        SeekPlan::Keyframe(0)
    );
    assert_eq!(
        plan_seek(Some(32_000), &kf, 21_000, 1_000),
        SeekPlan::Keyframe(1)
    );
    // Before every keyframe, or nothing read yet without a keyframe: restart.
    assert_eq!(
        plan_seek(Some(32_000), &kf, 9_500, 1_000),
        SeekPlan::Restart
    );
    assert_eq!(plan_seek(None, &[], 5_000, 1_000), SeekPlan::Restart);
    assert_eq!(plan_seek(None, &kf, 25_000, 1_000), SeekPlan::Keyframe(1));
}

#[test]
fn empty_demo_is_rejected() {
    assert!(DemoReader::from_bytes(&[], ProtocolProfile::EtLegacy).is_err());
    // A gamestate without any snapshot.
    let mut w = DemoWriter::new(Vec::new());
    w.write_header(&Gamestate::default(), 0, 1, ProtocolProfile::EtLegacy)
        .unwrap();
    let bytes = w.finish().unwrap();
    assert!(DemoReader::from_bytes(&bytes, ProtocolProfile::EtLegacy).is_err());
}

#[test]
fn duration_never_overflows() {
    let info = DemoInfo {
        first_server_time: i32::MIN,
        last_server_time: i32::MAX,
        ..DemoInfo::default()
    };
    assert_eq!(info.duration_ms(), i32::MAX);
    let info = DemoInfo {
        first_server_time: 10,
        last_server_time: 5,
        ..DemoInfo::default()
    };
    assert_eq!(info.duration_ms(), 0);
}

#[test]
fn uncompressed_reencoding_keeps_gamestate_and_downloads() {
    let profile = ProtocolProfile::EtLegacy;
    let mut gs = Gamestate::default();
    gs.configstrings
        .insert(0, r"\mapname\oasis\version\ET Legacy v2.83.2".to_owned());
    let msg = SharedServerMessage {
        reliable_acknowledge: 7,
        events: vec![
            SharedServerEvent::Gamestate(gs.clone()),
            SharedServerEvent::Download(DownloadMessage::WwwRedirect {
                url: "x.pk3".to_owned(),
                size: 3,
                flags: 0,
            }),
            SharedServerEvent::Download(DownloadMessage::Error("nope".to_owned())),
        ],
    };
    let prefix = [(gs.server_command_sequence + 1, "bcs0 5 \"ab\"".to_owned())];
    let bytes = encode_uncompressed(&msg, &prefix, &[], profile).unwrap();
    let mut cursor = Cursor::new(profile);
    let parsed = cursor.parse(1, &bytes).unwrap();
    assert_eq!(parsed.reliable_acknowledge, 7);
    assert!(matches!(
        parsed.events.as_slice(),
        [
            SharedServerEvent::ServerCommand { .. },
            SharedServerEvent::Gamestate(_),
            SharedServerEvent::Download(DownloadMessage::WwwRedirect { .. }),
            SharedServerEvent::Download(DownloadMessage::Error(_)),
        ]
    ));
    assert_eq!(
        DemoReader::detect_profile(&[(1, bytes)]),
        ProtocolProfile::EtLegacy
    );
}

#[test]
fn detect_profile_recognizes_etgold_native_from_systeminfo() {
    let mut gs = Gamestate::default();
    gs.configstrings
        .insert(0, r"\mapname\ironvalley\version\ETGold 0.1.0".to_owned());
    gs.configstrings.insert(
        CS_SYSTEMINFO,
        r"\sv_serverid\9\sv_fps\20\etgold_profile\native".to_owned(),
    );
    gs.baselines.insert(
        5000,
        EntityState {
            number: 5000,
            e_type: 1,
            ..EntityState::default()
        },
    );
    let mut w = DemoWriter::new(Vec::new());
    w.write_header(&gs, 0, 10, ProtocolProfile::EtGoldNative)
        .unwrap();
    let records = read_demo_messages(&w.finish().unwrap());
    assert_eq!(
        DemoReader::detect_profile(&records),
        ProtocolProfile::EtGoldNative
    );
}

#[test]
fn bcs_fragments_are_tracked_until_complete() {
    let cmd = |sequence: i32, command: &str| SharedServerEvent::ServerCommand {
        sequence,
        command: command.to_owned(),
        raw: command.as_bytes().to_vec(),
    };
    let mut pending = Vec::new();
    track_bcs(&mut pending, &[cmd(1, "bcs1 3 \"orphan\"")]);
    assert!(pending.is_empty(), "bcs1 without bcs0 is not tracked");
    track_bcs(
        &mut pending,
        &[
            cmd(2, "bcs0 3 \"a\""),
            cmd(3, "print x"),
            cmd(4, "bcs1 3 \"b\""),
        ],
    );
    assert_eq!(
        pending.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
        vec![2, 4]
    );
    track_bcs(&mut pending, &[cmd(5, "bcs2 3 \"c\"")]);
    assert!(pending.is_empty());
    let flood: Vec<SharedServerEvent> = std::iter::once(cmd(6, "bcs0 3 \"a\""))
        .chain((7..200).map(|s| cmd(s, "bcs1 3 \"\"")))
        .collect();
    track_bcs(&mut pending, &flood);
    assert!(pending.len() <= MAX_PENDING_BCS);
}
