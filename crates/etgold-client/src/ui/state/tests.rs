use super::*;
use std::net::{IpAddr, Ipv4Addr};

#[allow(clippy::too_many_arguments)]
fn sample_server(
    octet: u8,
    hostname: &str,
    map: &str,
    fs_game: &str,
    humans: u32,
    bots: u32,
    max_players: u32,
    ping_ms: u32,
) -> ServerEntry {
    ServerEntry {
        address: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, octet)), 27960),
        hostname: hostname.to_owned(),
        map_name: map.to_owned(),
        fs_game: fs_game.to_owned(),
        human_players: humans,
        bot_players: bots,
        max_players,
        ping_ms,
        pure: true,
        needs_password: false,
        punkbuster: false,
        compatibility: ModCompatibility::classify(fs_game),
        etgold_mode: None,
        etgold_min: None,
    }
}

#[test]
fn server_game_prefers_gamename_and_selects_the_legacy_weapon_tables() {
    assert_eq!(
        ServerGame::detect(Some("legacy"), Some("legacy_v2")),
        ServerGame::Legacy
    );
    let legacy_dir = ServerGame::detect(None, Some("Legacy"));
    assert_eq!(legacy_dir, ServerGame::Legacy);
    let empty_name = ServerGame::detect(Some(""), Some("legacy"));
    assert_eq!(empty_name, ServerGame::Legacy);
    assert_eq!(
        ServerGame::detect(Some("etmain"), Some("legacy")),
        ServerGame::Etmain
    );
    assert_eq!(ServerGame::detect(None, None), ServerGame::Etmain);

    let legacy = |class: PlayerClass, team| class.primary_weapons_in(team, ServerGame::Legacy);
    assert_eq!(
        legacy(PlayerClass::Soldier, Team::Allies),
        [
            "Thompson",
            "Mobile Browning",
            "Flamethrower",
            "Bazooka",
            "Mortar"
        ]
    );
    assert_eq!(legacy(PlayerClass::Soldier, Team::Axis)[4], "Granatwerfer");
    assert_eq!(legacy(PlayerClass::CovertOps, Team::Axis)[0], "MP 34");
    assert_eq!(legacy(PlayerClass::CovertOps, Team::Allies)[0], "Sten");
    assert_eq!(
        PlayerClass::Soldier.primary_weapons(Team::Allies),
        [
            "Thompson",
            "Mobile MG42",
            "Flamethrower",
            "Panzerfaust",
            "Mortar"
        ]
    );
    for class in PlayerClass::ALL {
        for team in [Team::Axis, Team::Allies] {
            assert_eq!(
                legacy(class, team).len(),
                class.primary_weapons(team).len(),
                "both tables share slots"
            );
        }
    }
}

#[test]
fn server_browser_filtering_sorting_and_compatibility_badges() {
    let mut browser = ServerBrowserState::default();
    let s1 = sample_server(1, "^2Legacy ^7Oasis", "oasis", "legacy", 12, 4, 24, 35);
    let s2 = sample_server(
        2,
        "^1Unknown Mod",
        "goldrush",
        "custombinmod",
        10,
        0,
        12,
        20,
    );
    let s3 = sample_server(3, "^4Classic Etmain", "battery", "etmain", 0, 0, 20, 60);
    let s4 = sample_server(4, "^3High Ping EU", "fueldump", "legacy", 18, 0, 24, 320);

    assert!(s1.compatibility.is_compatible());
    assert!(!s2.compatibility.is_compatible());
    assert!(s3.compatibility.is_compatible());
    if let ModCompatibility::Unsupported { mod_name, reason } = &s2.compatibility {
        assert_eq!(mod_name, "custombinmod");
        assert!(reason.contains("custombinmod"));
    } else {
        panic!("expected unknown binary mod to be marked unsupported");
    }

    // Supported community mods (`etpro`, `jaymod`, `silent`, `nitmod` / `n!tmod`, `etjump`,
    // `nq` / `noquarter`) classify as joinable `ModCompatibility::CommunityMod`.
    for (dir, expected) in [
        ("etpro", ServerGame::Etpro),
        ("jaymod", ServerGame::Jaymod),
        ("jaymod-2.2.0", ServerGame::Jaymod),
        ("silent", ServerGame::Silent),
        ("nitmod", ServerGame::Nitmod),
        ("n!tmod", ServerGame::Nitmod),
        ("etjump", ServerGame::Etjump),
        ("etjump-3.2.0", ServerGame::Etjump),
        ("nq", ServerGame::NoQuarter),
        ("noquarter", ServerGame::NoQuarter),
        ("nq_129", ServerGame::NoQuarter),
    ] {
        let compat = ModCompatibility::classify(dir);
        assert!(compat.is_compatible(), "{dir} should be compatible");
        assert!(
            matches!(compat, ModCompatibility::CommunityMod { profile, .. } if profile == expected),
            "unexpected classification for {dir}: {compat:?}"
        );
    }

    // `ServerEntry::from_info` parses the `punkbuster` flag cleanly.
    let pb_info = etgold_cvar::InfoString::parse(
        r"\hostname\PB ETPro\mapname\supply\game\etpro\clients\8\humans\8\sv_maxclients\12\punkbuster\1",
    );
    let pb_entry = ServerEntry::from_info(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9)), 27960),
        &pb_info,
        25,
    );
    assert!(pb_entry.punkbuster);
    assert!(pb_entry.compatibility.is_compatible());

    // `filter_hide_punkbuster` hides PB-enabled servers while keeping non-PB servers.
    let pb_browser = ServerBrowserState {
        servers: vec![
            sample_server(1, "No PB", "oasis", "legacy", 6, 0, 20, 30),
            pb_entry,
        ],
        filter_hide_punkbuster: true,
        ..ServerBrowserState::default()
    };
    let no_pb_rows = pb_browser.filtered_and_sorted();
    assert_eq!(no_pb_rows.len(), 1);
    assert!(!no_pb_rows[0].punkbuster);

    let fav_addr = s1.address;
    browser.servers = vec![s1, s2, s3, s4];
    browser.filter_compatible_only = true;
    browser.max_ping_ms = 250;

    // Default: compatible only & ping <= 250 -> s1 (35ms), s3 (60ms) sorted by ping asc.
    let filtered = browser.filtered_and_sorted();
    assert_eq!(filtered.len(), 2);
    assert_eq!(filtered[0].map_name, "oasis");
    assert_eq!(filtered[1].map_name, "battery");

    // Filter non-empty excludes s3.
    browser.filter_non_empty = true;
    let non_empty = browser.filtered_and_sorted();
    assert_eq!(non_empty.len(), 1);
    assert_eq!(non_empty[0].map_name, "oasis");

    // Disable compatible & ping limits and sort by players descending.
    browser.filter_compatible_only = false;
    browser.filter_non_empty = false;
    browser.max_ping_ms = 0;
    browser.set_sort(ServerSortColumn::Players);
    let by_players = browser.filtered_and_sorted();
    assert_eq!(by_players[0].map_name, "fueldump");
    assert_eq!(by_players[1].map_name, "oasis");
    assert_eq!(by_players[2].map_name, "goldrush");
    assert_eq!(by_players[3].map_name, "battery");

    // Favorites toggle filter.
    assert!(browser.toggle_favorite(fav_addr));
    browser.filter_favorites_only = true;
    let favs = browser.filtered_and_sorted();
    assert_eq!(favs.len(), 1);
    assert_eq!(favs[0].address, fav_addr);
    assert!(!browser.toggle_favorite(fav_addr));
    assert!(browser.filtered_and_sorted().is_empty());
}

#[test]
fn netgraph_ring_buffer_evicts_oldest_and_computes_stats() {
    let mut history = NetGraphHistory::with_capacity(4);
    assert!(history.is_empty());
    assert_eq!(history.avg_latency_ms(), 0.0);

    for i in 1..=6 {
        history.push(NetGraphSample {
            snapshot_latency_ms: (i * 10) as f32,
            packet_loss_pct: if i % 2 == 0 { 4.0 } else { 0.0 },
            prediction_error_units: i as f32 * 0.5,
            frame_time_ms: 6.9,
        });
    }

    // Only samples 3, 4, 5, 6 remain in the 4-slot ring buffer.
    assert_eq!(history.len(), 4);
    let latencies: Vec<f32> = history.iter().map(|s| s.snapshot_latency_ms).collect();
    assert_eq!(latencies, vec![30.0, 40.0, 50.0, 60.0]);
    assert!((history.avg_latency_ms() - 45.0).abs() < 1e-4);
    assert!((history.max_latency_ms() - 60.0).abs() < 1e-4);
    assert!((history.avg_packet_loss_pct() - 2.0).abs() < 1e-4);
    assert!((history.max_prediction_error() - 3.0).abs() < 1e-4);
}

#[test]
fn default_name_cvar_is_etplayer() {
    let store = CvarStore::default();
    assert_eq!(store.0.get_str("name"), Some("ETPlayer"));
    let cvar = store.0.get("name").expect("name cvar must be registered");
    assert!(
        cvar.flags()
            .contains(CvarFlags::ARCHIVE | CvarFlags::USERINFO)
    );
}

#[test]
fn com_introplayed_cvar_is_registered_as_archived_zero() {
    let store = CvarStore::default();
    assert_eq!(store.0.get_str("com_introplayed"), Some("0"));
    let cvar = store
        .0
        .get("com_introplayed")
        .expect("com_introplayed cvar must be registered");
    assert!(cvar.flags().contains(CvarFlags::ARCHIVE));
}

#[test]
fn browser_hides_servers_with_newer_etgold_min_and_keeps_compatible_or_stock() {
    use etgold_net::{EtGoldServerMode, SemVer};

    let mut browser = ServerBrowserState {
        filter_compatible_only: false,
        ..ServerBrowserState::default()
    };

    let stock = sample_server(1, "Stock Legacy", "oasis", "legacy", 4, 0, 24, 30);
    let mut classic = sample_server(2, "ETGold Classic", "goldrush", "legacy", 6, 0, 32, 35);
    classic.etgold_mode = Some(EtGoldServerMode::Classic);
    classic.etgold_min = Some(SemVer::new(0, 1, 5));

    let mut native_ok = sample_server(3, "ETGold Native OK", "radar", "legacy", 20, 0, 128, 40);
    native_ok.etgold_mode = Some(EtGoldServerMode::Native);
    native_ok.etgold_min = Some(SemVer::new(0, 1, 0));

    let mut native_future =
        sample_server(4, "ETGold Native Future", "radar", "legacy", 40, 0, 128, 20);
    native_future.etgold_mode = Some(EtGoldServerMode::Native);
    native_future.etgold_min = Some(SemVer::new(0, 2, 0));

    browser.servers = vec![stock, classic, native_ok, native_future];

    let visible_015: Vec<&str> = browser
        .filtered_and_sorted_for_version(Some(SemVer::new(0, 1, 5)))
        .into_iter()
        .map(|s| s.hostname.as_str())
        .collect();
    assert_eq!(
        visible_015,
        vec!["Stock Legacy", "ETGold Classic", "ETGold Native OK"]
    );

    let visible_020: Vec<&str> = browser
        .filtered_and_sorted_for_version(Some(SemVer::new(0, 2, 0)))
        .into_iter()
        .map(|s| s.hostname.as_str())
        .collect();
    assert_eq!(
        visible_020,
        vec![
            "ETGold Native Future",
            "Stock Legacy",
            "ETGold Classic",
            "ETGold Native OK",
        ]
    );
}

#[test]
fn server_entry_from_info_parses_etgold_metadata_and_ignores_malformed() {
    use etgold_net::{EtGoldServerMode, SemVer};

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 50)), 27960);
    let info = InfoString::parse(
        r"\hostname\ETG Native\mapname\oasis\game\legacy\protocol\84\etgold_mode\native\etgold_min\0.1.5",
    );
    let entry = ServerEntry::from_info(addr, &info, 25);
    assert_eq!(entry.etgold_mode, Some(EtGoldServerMode::Native));
    assert_eq!(entry.etgold_min, Some(SemVer::new(0, 1, 5)));

    let bad =
        InfoString::parse(r"\hostname\Malformed\mapname\oasis\etgold_mode\hyper\etgold_min\99.x");
    let bad_entry = ServerEntry::from_info(addr, &bad, 25);
    assert_eq!(bad_entry.etgold_mode, None);
    assert_eq!(bad_entry.etgold_min, None);
}
