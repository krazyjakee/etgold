use super::*;

#[test]
fn parse_master_getservers_response_ipv4_and_eot() {
    let mut pkt = Vec::new();
    pkt.extend_from_slice(&OOB_HEADER);
    pkt.extend_from_slice(b"getserversResponse");
    // Entry 1: 192.168.1.10:27960
    pkt.push(b'\\');
    pkt.extend_from_slice(&[192, 168, 1, 10]);
    pkt.extend_from_slice(&27960u16.to_be_bytes());
    // Entry 2: 10.0.0.5:27969
    pkt.push(b'\\');
    pkt.extend_from_slice(&[10, 0, 0, 5]);
    pkt.extend_from_slice(&27969u16.to_be_bytes());
    // Terminator
    pkt.extend_from_slice(b"\\EOT\0\0\0");

    let addrs = parse_getservers_response(&pkt).unwrap();
    assert_eq!(
        addrs,
        vec![
            SocketAddr::from(([192, 168, 1, 10], 27960)),
            SocketAddr::from(([10, 0, 0, 5], 27969)),
        ]
    );
}

#[test]
fn parse_status_and_info_responses() {
    let addr = SocketAddr::from(([127, 0, 0, 1], 27969));
    let raw = b"\xff\xff\xff\xffstatusResponse\n\\sv_hostname\\ETGold Test\\mapname\\oasis\\sv_maxclients\\16\n120 25 \"^1Medic\"\n0 0 \"^2OmniBot\"\n";
    let status = parse_status_response(raw, addr, 14).unwrap();
    assert_eq!(status.address, addr);
    assert_eq!(status.ping_ms, 14);
    assert_eq!(status.info.get("mapname"), Some("oasis"));
    assert_eq!(status.players.len(), 2);
    assert_eq!(status.players[0].score, 120);
    assert_eq!(status.players[0].ping, 25);
    assert_eq!(status.players[0].name, "^1Medic");
    assert_eq!(status.players[1].name, "^2OmniBot");

    let raw_info = b"\xff\xff\xff\xffinfoResponse\n\\protocol\\84\\hostname\\ETGold\\mapname\\goldrush\\clients\\4";
    let info = parse_info_response(raw_info, addr, 9).unwrap();
    assert_eq!(info.info.get("protocol"), Some("84"));
    assert_eq!(info.info.get("mapname"), Some("goldrush"));
}

#[test]
fn handshake_oob_builders_and_parsers_roundtrip() {
    assert_eq!(build_getchallenge(), b"\xff\xff\xff\xffgetchallenge");
    let ch = parse_challenge_response(b"\xff\xff\xff\xffchallengeResponse -987654321 1").unwrap();
    assert_eq!(ch.challenge, -987654321);
    assert!(ch.only_visible_clients);

    let mut userinfo = InfoString::new();
    userinfo.set("protocol", "84").unwrap();
    userinfo.set("qport", "27961").unwrap();
    userinfo.set("challenge", "-987654321").unwrap();
    userinfo.set("name", "^3ETGold").unwrap();

    let connect_pkt = build_connect_packet(&userinfo).unwrap();
    assert_eq!(&connect_pkt[..12], b"\xff\xff\xff\xffconnect ");
    let parsed = parse_connect_packet(&connect_pkt).unwrap();
    assert_eq!(parsed, userinfo);

    parse_connect_response(b"\xff\xff\xff\xffconnectResponse").unwrap();

    assert_eq!(
        build_rcon("pw", "status"),
        b"\xff\xff\xff\xffrcon pw status\0".to_vec()
    );
    assert_eq!(
        parse_disconnect(b"\xff\xff\xff\xffdisconnect \"Server full\"").unwrap(),
        Some("Server full".to_owned())
    );
}

#[test]
fn server_print_markups_are_classified() {
    assert_eq!(
        ServerPrint::classify("[err_dialog]Banned.\n"),
        ServerPrint::Dialog("Banned.\n".to_owned())
    );
    assert_eq!(ServerPrint::classify("[ERR_DIALOG]x").user_message(), "x");
    assert_eq!(
        ServerPrint::classify("[err_prot]whatever").user_message(),
        PROTOCOL_MISMATCH_ERROR_LONG
    );
    assert!(matches!(
        ServerPrint::classify("[err_update]Update"),
        ServerPrint::Update(_)
    ));
    assert_eq!(
        ServerPrint::classify("et://1.2.3.4:27961\n"),
        ServerPrint::Redirect("et://1.2.3.4:27961".to_owned())
    );
    let full = ServerPrint::classify("Server is full.\n");
    assert!(!full.is_error());
    assert_eq!(full.user_message(), "Server is full.");
}

#[test]
fn motd_query_and_reply() {
    let query = build_getmotd("1234", "0.1.0", "linux\\x86_64");
    assert_eq!(
        &query[4..],
        b"getmotd \"\\challenge\\1234\\version\\0.1.0\\platform\\linuxx86_64\""
    );
    let reply = build_oob_print("motd \"\\challenge\\1234\\motd\\^1Welcome ^7to ET\"\n");
    assert_eq!(
        parse_motd_response(&reply, "1234").as_deref(),
        Some("^1Welcome ^7to ET")
    );
    assert_eq!(
        parse_motd_response(&reply, "999"),
        None,
        "challenge mismatch"
    );
    assert_eq!(
        parse_motd_response(&build_oob_print("print hi"), "1234"),
        None
    );
    assert_eq!(
        parse_motd_response(b"motd x", "1234"),
        None,
        "missing OOB header"
    );
}

#[test]
fn status_response_decodes_windows_1252_and_mixed_utf8() {
    let mut pkt = OOB_HEADER.to_vec();
    pkt.extend_from_slice(b"statusResponse\n\\sv_hostname\\W\xfcrzburg Server\\mapname\\radar\n");
    pkt.extend_from_slice(b"12 35 \"J\xf6rg\"\n");
    pkt.extend_from_slice("10 28 \"Müller\"\n".as_bytes());
    let parsed = parse_status_response(&pkt, SocketAddr::from(([127, 0, 0, 1], 27960)), 0)
        .expect("status response");
    assert_eq!(parsed.info.get("sv_hostname"), Some("Würzburg Server"));
    assert_eq!(parsed.players.len(), 2);
    assert_eq!(parsed.players[0].name, "Jörg");
    assert_eq!(parsed.players[1].name, "Müller");
    assert_eq!(parsed.etgold_mode, None);
    assert_eq!(parsed.etgold_min, None);
}

#[test]
fn etgold_mode_and_min_roundtrip_in_info_and_status_with_protocol_84() {
    assert_eq!(
        EtGoldServerMode::parse("classic"),
        Some(EtGoldServerMode::Classic)
    );
    assert_eq!(
        EtGoldServerMode::parse("NATIVE"),
        Some(EtGoldServerMode::Native)
    );
    assert_eq!(
        EtGoldServerMode::parse(" Classic "),
        Some(EtGoldServerMode::Classic)
    );
    assert_eq!(EtGoldServerMode::parse("unknown"), None);
    assert_eq!(EtGoldServerMode::parse(""), None);
    assert_eq!(EtGoldServerMode::parse(&"x".repeat(64)), None);
    assert_eq!(EtGoldServerMode::Classic.to_string(), "classic");
    assert_eq!(EtGoldServerMode::Native.to_string(), "native");

    let addr = SocketAddr::from(([127, 0, 0, 1], 27960));

    // Native ETGold server still advertises protocol 84 alongside etgold_mode & etgold_min.
    let mut info = InfoString::new();
    info.set("hostname", "ETGold Big Battle").unwrap();
    info.set("mapname", "oasis").unwrap();
    set_etgold_server_info(
        &mut info,
        EtGoldServerMode::Native,
        Some(SemVer::new(0, 2, 0)),
    )
    .unwrap();
    assert_eq!(info.get("protocol"), Some("84"));
    assert_eq!(info.get(ETGOLD_MODE_KEY), Some("native"));
    assert_eq!(info.get(ETGOLD_MIN_KEY), Some("0.2.0"));

    let info_pkt = build_info_response(&info);
    let parsed_info = parse_info_response(&info_pkt, addr, 18).unwrap();
    assert_eq!(parsed_info.info.get("protocol"), Some("84"));
    assert_eq!(parsed_info.etgold_mode, Some(EtGoldServerMode::Native));
    assert_eq!(parsed_info.etgold_min, Some(SemVer::new(0, 2, 0)));

    // Classic ETGold server in statusResponse.
    let mut status_info = InfoString::new();
    status_info.set("sv_hostname", "ETGold Classic").unwrap();
    set_etgold_server_info(
        &mut status_info,
        EtGoldServerMode::Classic,
        Some(SemVer::new(0, 1, 5)),
    )
    .unwrap();
    let players = vec![StatusPlayer {
        score: 42,
        ping: 20,
        name: "^2Soldier".to_owned(),
    }];
    let status_pkt = build_status_response(&status_info, &players);
    let parsed_status = parse_status_response(&status_pkt, addr, 11).unwrap();
    assert_eq!(parsed_status.info.get("protocol"), Some("84"));
    assert_eq!(parsed_status.etgold_mode, Some(EtGoldServerMode::Classic));
    assert_eq!(parsed_status.etgold_min, Some(SemVer::new(0, 1, 5)));
    assert_eq!(parsed_status.players, players);

    // Malformed untrusted values degrade gracefully to None without panicking.
    let raw_bad =
        b"\xff\xff\xff\xffinfoResponse\n\\protocol\\84\\etgold_mode\\turbo\\etgold_min\\bad";
    let parsed_bad = parse_info_response(raw_bad, addr, 5).unwrap();
    assert_eq!(parsed_bad.etgold_mode, None);
    assert_eq!(parsed_bad.etgold_min, None);
    assert!(!parsed_bad.punkbuster);
}

#[test]
fn punkbuster_oob_packet_round_trips_binary_payload_and_rejects_oversized() {
    let addr = SocketAddr::from(([127, 0, 0, 1], 27960));
    let payload = [0x00, 0x01, 0x7f, 0x80, 0xfe, 0xff, b'P', b'B'];
    let wire = build_pb_oob_packet(b'C', &payload).unwrap();
    assert!(is_oob_packet(&wire));
    assert_eq!(&wire[4..8], b"PB_C");

    let parsed = parse_oob_packet(&wire, addr, 0).unwrap();
    let OobPacket::PunkBuster(pb) = parsed else {
        panic!("expected OobPacket::PunkBuster");
    };
    assert_eq!(pb.tag, b'C');
    assert_eq!(pb.tag_char(), Some('C'));
    assert!(pb.is_client_bound());
    assert!(!pb.is_server_bound());
    assert_eq!(pb.payload, payload);

    // Server-bound packet (`PB_S`) and invalid / oversized inputs.
    let srv = parse_pb_oob_packet(&build_pb_oob_packet(b'S', b"hello").unwrap()).unwrap();
    assert!(srv.is_server_bound());
    assert!(!srv.is_client_bound());

    assert!(build_pb_oob_packet(0x00, b"bad tag").is_err());
    assert!(build_pb_oob_packet(b'C', &vec![0u8; MAX_PB_PAYLOAD_LEN + 1]).is_err());
    assert!(parse_pb_oob_packet(b"\xff\xff\xff\xffPB_").is_err());
    let mut oversized = b"\xff\xff\xff\xffPB_C".to_vec();
    oversized.resize(oversized.len() + MAX_PB_PAYLOAD_LEN + 1, 0xAA);
    assert!(parse_oob_packet(&oversized, addr, 0).is_err());
}

#[test]
fn info_and_status_responses_parse_punkbuster_flag() {
    let addr = SocketAddr::from(([127, 0, 0, 1], 27960));
    let raw_info = b"\xff\xff\xff\xffinfoResponse\n\\protocol\\84\\game\\etpro\\punkbuster\\1";
    let info = parse_info_response(raw_info, addr, 15).unwrap();
    assert!(info.punkbuster);

    let raw_status =
        b"\xff\xff\xff\xffstatusResponse\n\\sv_hostname\\PB Server\\sv_punkbuster\\1\n";
    let status = parse_status_response(raw_status, addr, 15).unwrap();
    assert!(status.punkbuster);

    let raw_off = b"\xff\xff\xff\xffinfoResponse\n\\protocol\\84\\punkbuster\\0";
    assert!(!parse_info_response(raw_off, addr, 15).unwrap().punkbuster);
}
