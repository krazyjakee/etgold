use super::*;

fn entry(addr: &str, name: &str, humans: u32, bots: u32) -> ServerEntry {
    let mut e = placeholder_entry(addr.parse().unwrap(), Some(name));
    e.map_name = "oasis".to_owned();
    e.fs_game = "legacy".to_owned();
    e.human_players = humans;
    e.bot_players = bots;
    e.max_players = 20;
    e.ping_ms = 40;
    e
}

#[test]
fn favourites_and_recents_round_trip_through_the_list_file() {
    let a: SocketAddr = "192.0.2.1:27960".parse().unwrap();
    let b: SocketAddr = "[2001:db8::1]:27961".parse().unwrap();
    let list = vec![(a, "^1Gold ^7Server".to_owned()), (b, String::new())];
    let text = format_server_list(&list);
    assert_eq!(parse_server_list(&text), list);

    // Written to disk and read back (restart).
    let dir = std::env::temp_dir().join(format!("etgold-browser-{}", std::process::id()));
    let path = dir.join("profiles/test").join(RECENT_FILE);
    write_list(&path, &list);
    assert_eq!(read_list(&path), list);
    let _ = std::fs::remove_dir_all(&dir);

    // Garbage and duplicates are skipped; a bare IP gets the default port.
    let parsed = parse_server_list("// comment\nnot-an-address\n192.0.2.1\n192.0.2.1:27960 dup\n");
    assert_eq!(parsed, vec![(a, String::new())]);
}

#[test]
fn recent_list_moves_to_front_dedupes_and_caps() {
    let mut recent = Vec::new();
    for port in 0..40u16 {
        push_recent(
            &mut recent,
            SocketAddr::from(([192, 0, 2, 1], 27000 + port)),
            "x",
        );
    }
    assert_eq!(recent.len(), MAX_RECENT);
    let first: SocketAddr = "192.0.2.1:27039".parse().unwrap();
    assert_eq!(recent[0].0, first);
    let old: SocketAddr = "192.0.2.1:27020".parse().unwrap();
    push_recent(&mut recent, old, "");
    assert_eq!(
        recent[0],
        (old, "x".to_owned()),
        "empty name keeps the known one"
    );
    assert_eq!(recent.iter().filter(|(a, _)| *a == old).count(), 1);
}

#[test]
fn humans_filter_hides_bot_filled_servers() {
    let filters = BrowserFilters {
        humans: TriFilter::With,
        ..BrowserFilters::default()
    };
    assert!(!filters.passes(&entry("192.0.2.1:27960", "Bots", 0, 12), None));
    assert!(filters.passes(&entry("192.0.2.2:27960", "Mixed", 3, 9), None));
    let without = BrowserFilters {
        humans: TriFilter::Without,
        ..BrowserFilters::default()
    };
    assert!(without.passes(&entry("192.0.2.1:27960", "Bots", 0, 12), None));
}

#[test]
fn etlegacy_info_filters_and_name_map_lists() {
    let srv = entry("192.0.2.1:27960", "^1Fun ^7Server", 4, 0);
    let info = InfoString::parse(
        r"\gametype\4\friendlyFire\1\g_antilag\1\maxlives\0\weaprestrict\60\balancedteams\0",
    );
    let pass = |f: BrowserFilters| f.passes(&srv, Some(&info));
    assert!(pass(BrowserFilters {
        gametype: Some(4),
        ..Default::default()
    }));
    assert!(!pass(BrowserFilters {
        gametype: Some(3),
        ..Default::default()
    }));
    assert!(pass(BrowserFilters {
        friendly_fire: TriFilter::With,
        ..Default::default()
    }));
    assert!(!pass(BrowserFilters {
        antilag: TriFilter::Without,
        ..Default::default()
    }));
    assert!(!pass(BrowserFilters {
        maxlives: TriFilter::With,
        ..Default::default()
    }));
    assert!(pass(BrowserFilters {
        weapons_restricted: TriFilter::With,
        ..Default::default()
    }));
    assert!(!pass(BrowserFilters {
        balanced_teams: TriFilter::With,
        ..Default::default()
    }));
    assert!(!pass(BrowserFilters {
        password: TriFilter::With,
        ..Default::default()
    }));
    assert!(pass(BrowserFilters {
        name_include: "fun, other".into(),
        ..Default::default()
    }));
    assert!(!pass(BrowserFilters {
        name_exclude: "FUN".into(),
        ..Default::default()
    }));
    assert!(!pass(BrowserFilters {
        map_include: "goldrush".into(),
        ..Default::default()
    }));
    assert!(!pass(BrowserFilters {
        map_exclude: "oas".into(),
        ..Default::default()
    }));
    assert_eq!(gametype_short(Some(3)), "SW");
    assert_eq!(gametype_short(None), "?");
}

#[test]
fn tabs_split_sources_and_list_offline_favourites() {
    let mut browser = ServerBrowserState {
        filter_compatible_only: false,
        ..ServerBrowserState::default()
    };
    let net = entry("192.0.2.1:27960", "Net", 1, 0);
    let lan = entry("10.0.0.2:27960", "Lan", 1, 0);
    browser.servers = vec![net.clone(), lan.clone()];
    let offline: SocketAddr = "192.0.2.9:27960".parse().unwrap();
    browser.favorites.insert(offline);
    let mut extras = BrowserExtras::default();
    extras.row_sources.insert(lan.address, ServerSource::Lan);
    extras.favourite_names.insert(offline, "Old Fav".to_owned());

    let names = |extras: &BrowserExtras| -> Vec<String> {
        visible_rows(&browser, extras)
            .into_iter()
            .map(|e| e.hostname)
            .collect()
    };
    assert_eq!(names(&extras), vec!["Net"]);
    extras.source = BrowserSource::Lan;
    assert_eq!(names(&extras), vec!["Lan"]);
    extras.source = BrowserSource::Favourites;
    assert_eq!(names(&extras), vec!["Old Fav"]);
    extras.source = BrowserSource::Recent;
    push_recent(&mut extras.recent, net.address, "Net");
    assert_eq!(names(&extras), vec!["Net"]);
}

#[test]
fn browser_window_size_scales_and_clamps_safely() {
    let large = browser_window_size(egui::vec2(1920.0, 1080.0));
    assert_eq!(large, egui::vec2(1160.0, 680.0));

    let mid = browser_window_size(egui::vec2(1000.0, 600.0));
    assert!((mid.x - 920.0).abs() < 0.01);
    assert!((mid.y - 552.0).abs() < 0.01);

    let small = browser_window_size(egui::vec2(640.0, 480.0));
    assert!(small.x <= 640.0 - 16.0);
    assert!(small.y <= 480.0 - 16.0);
}

#[test]
fn browser_modal_toggles_are_mutually_exclusive() {
    let mut extras = BrowserExtras::default();
    assert!(!extras.show_connect_to_ip);
    assert!(!extras.show_server_info);

    extras.toggle_connect_to_ip();
    assert!(extras.show_connect_to_ip);
    assert!(!extras.show_server_info);

    extras.toggle_server_info();
    assert!(!extras.show_connect_to_ip);
    assert!(extras.show_server_info);

    extras.toggle_server_info();
    assert!(!extras.show_server_info);

    extras.toggle_connect_to_ip();
    extras.close_modals();
    assert!(!extras.show_connect_to_ip);
    assert!(!extras.show_server_info);
}

#[test]
fn main_menu_profile_label_never_shows_default_fallback() {
    let mut store = CvarStore::default();
    crate::config::register_profile_cvars(&mut store.0);
    // Unset `cl_profile` returns `None` rather than "default".
    assert_eq!(main_menu_profile_label(&store.0), None);

    // Synthetic "default" fallback shows player `name` ("ETPlayer") instead of "default".
    store.0.force_set("cl_profile", "default").unwrap();
    assert_eq!(
        main_menu_profile_label(&store.0).as_deref(),
        Some("ETPlayer")
    );

    // Named user profile displays cleanly.
    store.0.force_set("cl_profile", "Sniper").unwrap();
    assert_eq!(main_menu_profile_label(&store.0).as_deref(), Some("Sniper"));
}

#[test]
fn entering_server_browser_triggers_master_refresh_when_empty_or_stale() {
    #[derive(Resource, Default)]
    struct CapturedActions(Vec<ServerBrowserActionEvent>);

    fn collect(
        mut reader: MessageReader<ServerBrowserActionEvent>,
        mut out: ResMut<CapturedActions>,
    ) {
        for ev in reader.read() {
            out.0.push(ev.clone());
        }
    }

    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<ServerBrowserState>()
        .init_resource::<BrowserExtras>()
        .init_resource::<CapturedActions>()
        .add_message::<ServerBrowserActionEvent>()
        .add_systems(
            OnEnter(UiScreen::ServerBrowser),
            auto_refresh_server_browser_on_enter_system,
        )
        .add_systems(Update, collect);

    // Initial entry with empty server list triggers RefreshMasterList.
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::ServerBrowser);
    app.update();
    app.update();
    assert_eq!(
        app.world().resource::<CapturedActions>().0,
        vec![ServerBrowserActionEvent::RefreshMasterList]
    );

    // Populate a fresh list and re-enter: must not spam refresh.
    app.world_mut().resource_mut::<CapturedActions>().0.clear();
    app.world_mut()
        .resource_mut::<ServerBrowserState>()
        .servers
        .push(entry("192.0.2.1:27960", "Fresh", 4, 0));
    app.world_mut().resource_mut::<BrowserExtras>().last_refresh = Some(Instant::now());
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::MainMenu);
    app.update();
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::ServerBrowser);
    app.update();
    app.update();
    assert!(app.world().resource::<CapturedActions>().0.is_empty());

    // Staleness predicate holds deterministically regardless of host boot uptime.
    assert!(!should_auto_refresh_master_list(
        BrowserSource::Internet,
        false,
        Some(Duration::from_secs(10)),
    ));
    assert!(should_auto_refresh_master_list(
        BrowserSource::Internet,
        false,
        Some(SERVER_LIST_STALE_AFTER),
    ));
    assert!(!should_auto_refresh_master_list(
        BrowserSource::Favourites,
        true,
        None,
    ));

    // Mark list stale and re-enter when host uptime allows subtracting the window.
    if let Some(stale_at) =
        Instant::now().checked_sub(SERVER_LIST_STALE_AFTER + Duration::from_secs(1))
    {
        app.world_mut().resource_mut::<BrowserExtras>().last_refresh = Some(stale_at);
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::MainMenu);
        app.update();
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::ServerBrowser);
        app.update();
        app.update();
        assert_eq!(
            app.world().resource::<CapturedActions>().0,
            vec![ServerBrowserActionEvent::RefreshMasterList]
        );
    }
}

#[test]
fn map_explorer_picker_selects_and_emits_load_map_request() {
    #[derive(Resource, Default)]
    struct TriggerLoad(bool);

    #[derive(Resource, Default)]
    struct CapturedLoads(Vec<String>);

    fn drive_picker(
        mut trigger: ResMut<TriggerLoad>,
        mut explorer: ResMut<MapExplorerState>,
        mut load_map: MessageWriter<LoadMapRequest>,
        mut next_screen: ResMut<NextState<UiScreen>>,
    ) {
        if std::mem::take(&mut trigger.0) {
            assert!(explorer.load_selected(&mut load_map, &mut next_screen));
        }
    }

    fn collect(mut reader: MessageReader<LoadMapRequest>, mut out: ResMut<CapturedLoads>) {
        for ev in reader.read() {
            out.0.push(ev.map_name.clone());
        }
    }

    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<MapExplorerState>()
        .init_resource::<TriggerLoad>()
        .init_resource::<CapturedLoads>()
        .add_message::<LoadMapRequest>()
        .add_systems(Update, (drive_picker, collect).chain());

    {
        let mut explorer = app.world_mut().resource_mut::<MapExplorerState>();
        explorer.open_modal();
        explorer.set_maps(vec![
            "battery".to_owned(),
            "goldrush".to_owned(),
            "oasis".to_owned(),
        ]);
        assert_eq!(explorer.selected_map.as_deref(), Some("oasis"));
        explorer.filter = "gold".to_owned();
        assert_eq!(explorer.filtered_maps(), vec!["goldrush"]);
        explorer.filter.clear();
    }

    app.world_mut().resource_mut::<TriggerLoad>().0 = true;
    app.update();
    app.update();

    assert_eq!(
        app.world().resource::<CapturedLoads>().0,
        vec!["oasis".to_owned()]
    );
    assert_eq!(
        *app.world().resource::<State<UiScreen>>().get(),
        UiScreen::InGame
    );
    assert!(!app.world().resource::<MapExplorerState>().open);
}

#[test]
fn levelshot_preview_preserves_4_3_16_9_and_square_cc_aspect_ratios() {
    let bounds = egui::Rect::from_min_size(egui::pos2(10.0, 20.0), egui::vec2(200.0, 124.0));

    // 4:3 levelshot (512x384) fits height and pillar-boxes cleanly.
    let r43 = fit_rect_preserving_aspect(bounds, egui::vec2(512.0, 384.0));
    assert!((r43.width() / r43.height() - 4.0 / 3.0).abs() < 1e-3);
    assert!(r43.width() <= bounds.width() + 1e-3 && r43.height() <= bounds.height() + 1e-3);
    assert!((r43.center() - bounds.center()).length() < 1e-3);

    // 16:9 levelshot (1280x720) fits width and letter-boxes cleanly.
    let r169 = fit_rect_preserving_aspect(bounds, egui::vec2(1280.0, 720.0));
    assert!((r169.width() / r169.height() - 16.0 / 9.0).abs() < 1e-3);
    assert!(r169.width() <= bounds.width() + 1e-3 && r169.height() <= bounds.height() + 1e-3);
    assert!((r169.center() - bounds.center()).length() < 1e-3);

    // Square 1:1 `_cc` command-map fallback stays exact square instead of stretching.
    let r_cc = fit_rect_preserving_aspect(bounds, egui::vec2(512.0, 512.0));
    assert!((r_cc.width() - r_cc.height()).abs() < 1e-3);
    assert!((r_cc.height() - 124.0).abs() < 1e-3);
    assert!((r_cc.center() - bounds.center()).length() < 1e-3);
}

#[test]
fn favourites_and_recent_tabs_honour_every_sort_column() {
    let mut browser = ServerBrowserState::default();
    let mut extras = BrowserExtras::default();
    let a = entry("192.0.2.1:27960", "Bravo", 5, 0);
    let mut b = entry("192.0.2.2:27960", "alpha", 1, 0);
    b.fs_game = "etmain".to_owned();
    b.ping_ms = 90;
    browser.servers = vec![a.clone(), b.clone()];
    browser.favorites = [a.address, b.address].into_iter().collect();
    extras.source = BrowserSource::Favourites;
    extras
        .infos
        .insert(a.address, InfoString::parse("\\gametype\\3"));
    extras
        .infos
        .insert(b.address, InfoString::parse("\\gametype\\2"));

    let names = |browser: &ServerBrowserState, extras: &BrowserExtras| {
        visible_rows(browser, extras)
            .into_iter()
            .map(|r| r.hostname)
            .collect::<Vec<_>>()
    };
    browser.sort_by = ServerSortColumn::Name;
    browser.sort_ascending = true;
    assert_eq!(names(&browser, &extras), ["alpha", "Bravo"]);
    browser.sort_ascending = false;
    assert_eq!(names(&browser, &extras), ["Bravo", "alpha"]);
    browser.sort_by = ServerSortColumn::Ping;
    browser.sort_ascending = true;
    assert_eq!(names(&browser, &extras), ["Bravo", "alpha"]);
    browser.sort_by = ServerSortColumn::Mod;
    assert_eq!(names(&browser, &extras), ["alpha", "Bravo"]);
    browser.sort_by = ServerSortColumn::GameType;
    assert_eq!(names(&browser, &extras), ["alpha", "Bravo"]);

    // Recent keeps its own list but sorts the same way.
    extras.source = BrowserSource::Recent;
    extras.recent = vec![(b.address, String::new()), (a.address, String::new())];
    browser.sort_by = ServerSortColumn::Players;
    browser.sort_ascending = false;
    assert_eq!(names(&browser, &extras), ["Bravo", "alpha"]);

    // Internet tab: the gametype column sorts with the `getinfo` replies too.
    extras.source = BrowserSource::Internet;
    browser.sort_by = ServerSortColumn::GameType;
    browser.sort_ascending = false;
    browser.max_ping_ms = 0;
    assert_eq!(names(&browser, &extras), ["Bravo", "alpha"]);
    browser.set_sort(ServerSortColumn::Mod);
    assert_eq!(browser.sort_by, ServerSortColumn::Mod);
    assert_eq!(names(&browser, &extras), ["alpha", "Bravo"]);
}

#[test]
fn recent_search_and_sort_mix_live_and_offline_rows_with_or_without_metadata() {
    let live = entry("192.0.2.1:27960", "^2alpha", 1, 0);
    let offline = "192.0.2.2:27960".parse().unwrap();
    let extras = BrowserExtras {
        source: BrowserSource::Recent,
        recent: vec![
            (offline, "^1Alpha".to_owned()),
            (live.address, String::new()),
        ],
        ..default()
    };
    let mut browser = ServerBrowserState {
        servers: vec![live.clone()],
        ..default()
    };
    let addresses = |browser: &ServerBrowserState| {
        visible_rows(browser, &extras)
            .into_iter()
            .map(|row| row.address)
            .collect::<Vec<_>>()
    };
    for indexed in [false, true] {
        if indexed {
            browser.rebuild_index();
        }
        browser.search_text = " ALPHA ".to_owned();
        browser.sort_by = ServerSortColumn::Name;
        browser.sort_ascending = true;
        assert_eq!(addresses(&browser), [offline, live.address]);
        browser.sort_by = ServerSortColumn::Map;
        browser.sort_ascending = false;
        assert_eq!(addresses(&browser), [live.address, offline]);
        browser.sort_by = ServerSortColumn::GameType;
        assert_eq!(addresses(&browser), [offline, live.address]);
        browser.search_text = "?".to_owned();
        assert_eq!(addresses(&browser), [offline]);
        browser.search_text = "OASIS".to_owned();
        assert_eq!(addresses(&browser), [live.address]);
    }
}

#[test]
fn pure_tri_filter_uses_sv_pure() {
    let mut pure = entry("192.0.2.1:27960", "pure", 1, 0);
    pure.pure = true;
    let unpure = entry("192.0.2.2:27960", "unpure", 1, 0);
    let mut filters = BrowserFilters::default();
    assert!(filters.passes(&pure, None) && filters.passes(&unpure, None));
    filters.pure = TriFilter::With;
    assert!(filters.passes(&pure, None) && !filters.passes(&unpure, None));
    filters.pure = TriFilter::Without;
    assert!(!filters.passes(&pure, None) && filters.passes(&unpure, None));
}

#[test]
fn browser_prefs_round_trip_through_archived_ui_cvars() {
    let mut reg = etgold_cvar::CvarRegistry::new();
    BrowserPrefs::register_cvars(&mut reg);
    for name in BROWSER_TRI_CVARS
        .iter()
        .chain(BROWSER_TEXT_CVARS.iter())
        .chain(["ui_netSource", "ui_joinGametype", "ui_browserMaxPing"].iter())
    {
        let flags = reg.get(name).expect("registered").flags();
        assert!(flags.contains(etgold_cvar::CvarFlags::ARCHIVE), "{name}");
    }
    let defaults =
        BrowserPrefs::from_state(&ServerBrowserState::default(), &BrowserExtras::default());
    assert_eq!(BrowserPrefs::from_cvars(&reg), defaults);

    let mut browser = ServerBrowserState::default();
    let mut extras = BrowserExtras {
        source: BrowserSource::Recent,
        ..BrowserExtras::default()
    };
    extras.filters.gametype = Some(3);
    extras.filters.pure = TriFilter::With;
    extras.filters.password = TriFilter::Without;
    extras.filters.map_include = "oasis, goldrush".to_owned();
    browser.filter_non_empty = true;
    browser.filter_compatible_only = false;
    browser.max_ping_ms = 120;
    let prefs = BrowserPrefs::from_state(&browser, &extras);
    prefs.write_cvars(&defaults, &mut reg);
    assert_eq!(reg.get_i32("ui_netSource"), Some(3));
    assert_eq!(reg.get_i32("ui_joinGametype"), Some(3));
    assert_eq!(reg.get_i32("ui_browserShowPure"), Some(1));
    assert_eq!(reg.get_i32("ui_browserShowPasswordProtected"), Some(2));
    assert_eq!(reg.get_str("ui_browserMapFilter"), Some("oasis, goldrush"));

    // "Restart": a fresh browser picks everything back up from the cvars.
    let loaded = BrowserPrefs::from_cvars(&reg);
    assert_eq!(loaded, prefs);
    let mut browser2 = ServerBrowserState::default();
    let mut extras2 = BrowserExtras::default();
    loaded.apply_to(&mut browser2, &mut extras2);
    assert_eq!(BrowserPrefs::from_state(&browser2, &extras2), prefs);
    assert!(!browser2.lan_mode);

    // Out-of-range values fall back to the defaults.
    reg.set_i32("ui_joinGametype", 42).unwrap();
    reg.set_i32("ui_netSource", 9).unwrap();
    let odd = BrowserPrefs::from_cvars(&reg);
    assert_eq!(odd.filters.gametype, None);
    assert_eq!(odd.source, BrowserSource::Internet);
    assert_eq!(
        net_source_from_cvar(net_source_cvar(BrowserSource::Lan)),
        BrowserSource::Lan
    );
}

#[test]
fn browser_prefs_system_loads_after_config_and_persists_edits() {
    let mut app = App::new();
    let mut config = ConfigState::default();
    config.phase = crate::config::ConfigPhase::Loaded;
    app.insert_resource(config)
        .init_resource::<CvarStore>()
        .init_resource::<ServerBrowserState>()
        .init_resource::<BrowserExtras>()
        .add_systems(Startup, register_browser_cvars_system)
        .add_systems(Update, sync_browser_prefs_system);
    app.update();
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set_i32("ui_browserShowHumans", 1)
        .unwrap();
    app.update();
    assert_eq!(
        app.world().resource::<BrowserExtras>().filters.humans,
        TriFilter::With,
        "console / config edits reach the browser"
    );
    app.world_mut().resource_mut::<BrowserExtras>().source = BrowserSource::Lan;
    app.update();
    assert_eq!(
        app.world()
            .resource::<CvarStore>()
            .0
            .get_i32("ui_netSource"),
        Some(0),
        "UI edits are written back"
    );
    app.update();
    assert_eq!(
        app.world().resource::<BrowserExtras>().source,
        BrowserSource::Lan
    );
}

#[test]
fn mods_menu_lists_pk3_game_dirs_with_descriptions() {
    let root = std::env::temp_dir().join(format!("etgold_mods_{}", std::process::id()));
    let base = root.join("base");
    let home = root.join("home");
    for (dir, pk3) in [
        (base.join("etmain"), true),
        (base.join("legacy"), true),
        (base.join("empty_mod"), false),
        (home.join("jaymod"), true),
        (home.join(".hidden"), true),
        (home.join("legacy"), false),
    ] {
        std::fs::create_dir_all(&dir).unwrap();
        if pk3 {
            std::fs::write(dir.join("z.PK3"), b"").unwrap();
        }
    }
    std::fs::write(
        home.join("jaymod").join("description.txt"),
        "Jaymod 2.2.0\nsecond line",
    )
    .unwrap();
    let mods = list_mods(Some(&base), Some(&home));
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(
        mods,
        vec![
            ModEntry {
                dir: "jaymod".to_owned(),
                description: "Jaymod 2.2.0".to_owned(),
            },
            // Found in the home path without paks; the base path copy validates it.
            ModEntry {
                dir: "legacy".to_owned(),
                description: "legacy".to_owned(),
            },
        ]
    );
    assert_eq!(mod_fs_game(None), "etmain");
    assert_eq!(mod_fs_game(Some("legacy")), "legacy");
}

#[test]
fn mod_entry_layout_job_parses_quake_color_codes_and_resets_dir_suffix() {
    let default_col = egui_colors::ET_TEXT_BUTTON;
    let font = egui::FontId::proportional(13.0);
    let legacy = ModEntry {
        dir: "legacy".to_owned(),
        description: "^1ET^7: LEGACY^1 -^7 legacy mod".to_owned(),
    };
    let job = mod_entry_layout_job(&legacy, font.clone(), default_col);
    assert_eq!(job.text, "ET: LEGACY - legacy mod (legacy)");
    assert!(!job.text.contains('^'));
    // Adjacent `^7 legacy mod` and ` (legacy)` share `default_col`, so epaint merges them.
    assert_eq!(job.sections.len(), 4);
    assert_ne!(job.sections[0].format.color, default_col);
    assert_eq!(job.sections[1].format.color, default_col);
    assert_ne!(job.sections[2].format.color, default_col);
    assert_eq!(job.sections[3].format.color, default_col);
    let tail = &job.sections[3].byte_range;
    assert_eq!(&job.text[tail.start.0..tail.end.0], " legacy mod (legacy)");

    // Trailing non-white color in description must not bleed into the `(dir)` suffix.
    let trailing = ModEntry {
        dir: "custom".to_owned(),
        description: "^2Cool Mod".to_owned(),
    };
    let job = mod_entry_layout_job(&trailing, font.clone(), default_col);
    assert_eq!(job.text, "Cool Mod (custom)");
    assert_eq!(job.sections.len(), 2);
    assert_ne!(job.sections[0].format.color, default_col);
    assert_eq!(job.sections[1].format.color, default_col);

    // Directory-only entry without a separate description omits redundant `(dir)`.
    let plain = ModEntry {
        dir: "etmain_custom_disabled".to_owned(),
        description: "etmain_custom_disabled".to_owned(),
    };
    let job = mod_entry_layout_job(&plain, font, default_col);
    assert_eq!(job.text, "etmain_custom_disabled");
    assert_eq!(job.sections.len(), 1);
    assert_eq!(job.sections[0].format.color, default_col);
}

#[test]
fn main_menu_exit_and_mods_open_dialogs_instead_of_quitting() {
    let mut state = PregameMenuState {
        confirm_quit: true,
        ..PregameMenuState::default()
    };
    let mut reg = etgold_cvar::CvarRegistry::new();
    reg.register(
        "fs_basepath",
        "/nonexistent/etgold",
        etgold_cvar::CvarFlags::empty(),
    )
    .unwrap();
    state.open_mods(&reg);
    assert!(state.mods_open && !state.confirm_quit);
    assert!(state.mods.is_empty());
}

#[test]
fn row_cache_invalidates_off_screen_and_on_state_changes() {
    let mut cache = BrowserRowCache {
        rows: vec![CachedRow::Live(0)],
        valid: true,
        min_servers_len: 1,
        ..BrowserRowCache::default()
    };
    cache.sync_validity(UiScreen::ServerBrowser, false, false, false);
    assert!(cache.valid);

    // Leaving ServerBrowser (e.g. entering a match or main menu) must invalidate so
    // mutations made while off-screen are never hidden behind stale rows on return.
    cache.sync_validity(UiScreen::InGame, false, false, false);
    assert!(!cache.valid);
    assert!(cache.force_rebuild);

    cache.valid = true;
    cache.force_rebuild = false;
    cache.sync_validity(UiScreen::MainMenu, false, false, false);
    assert!(!cache.valid);
    assert!(cache.force_rebuild);

    cache.valid = true;
    cache.force_rebuild = false;
    cache.sync_validity(UiScreen::ServerBrowser, true, false, false);
    assert!(!cache.valid);
    assert!(cache.force_rebuild);

    cache.valid = true;
    cache.force_rebuild = false;
    cache.sync_validity(UiScreen::ServerBrowser, false, true, false);
    assert!(!cache.valid);
    assert!(cache.force_rebuild);
}

#[test]
fn row_cache_throttles_streaming_refresh_and_flushes_on_user_edit_or_completion() {
    let mut browser = ServerBrowserState {
        filter_compatible_only: false,
        ..ServerBrowserState::default()
    };
    let extras = BrowserExtras::default();
    let srv_a = entry("192.0.2.1:27960", "^1Alpha", 4, 0);
    let srv_b = entry("192.0.2.2:27960", "^2Beta", 2, 0);
    browser.upsert_server(srv_a.clone());

    let t0 = Instant::now();
    let mut cache = BrowserRowCache::default();
    cache.sync_validity(UiScreen::ServerBrowser, true, false, true);
    assert!(cache.should_rebuild(
        t0,
        true,
        browser.structural_generation,
        browser.servers.len(),
    ));
    cache.rebuild(&browser, &extras, t0);
    assert_eq!(cache.rows, vec![CachedRow::Live(0)]);

    // Streaming reply within the 100 ms throttle window is deferred.
    browser.upsert_server(srv_b);
    cache.sync_validity(UiScreen::ServerBrowser, true, false, true);
    assert!(!cache.should_rebuild(
        t0 + Duration::from_millis(20),
        true,
        browser.structural_generation,
        browser.servers.len(),
    ));

    // Once the throttle interval elapses, rebuild fires.
    let t1 = t0 + ROW_CACHE_REFRESH_INTERVAL;
    assert!(cache.should_rebuild(
        t1,
        true,
        browser.structural_generation,
        browser.servers.len(),
    ));
    cache.rebuild(&browser, &extras, t1);
    assert_eq!(cache.rows.len(), 2);

    // User filter/sort/tab change bypasses the throttle immediately.
    cache.mark_immediate_rebuild();
    assert!(cache.should_rebuild(
        t1 + Duration::from_millis(5),
        true,
        browser.structural_generation,
        browser.servers.len(),
    ));
    cache.rebuild(&browser, &extras, t1 + Duration::from_millis(5));

    // Structural removal (e.g. ServerBlocked) bypasses the throttle immediately so cached
    // indices can never go out of bounds.
    assert!(browser.remove_server(srv_a.address));
    assert!(cache.should_rebuild(
        t1 + Duration::from_millis(10),
        true,
        browser.structural_generation,
        browser.servers.len(),
    ));
    cache.rebuild(&browser, &extras, t1 + Duration::from_millis(10));
    assert_eq!(cache.rows.len(), 1);

    // Refresh completion (`true -> false`) flushes immediately without waiting 100 ms.
    cache.sync_validity(UiScreen::ServerBrowser, false, false, false);
    assert!(cache.should_rebuild(
        t1 + Duration::from_millis(15),
        false,
        browser.structural_generation,
        browser.servers.len(),
    ));
}

#[test]
fn recent_servers_persist_in_etmain_across_fs_game_and_config_reloads() {
    let home = std::env::temp_dir().join(format!("etgold-recent-mod-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);

    let mut cvars = CvarStore::default();
    crate::config::register_profile_cvars(&mut cvars.0);
    cvars
        .0
        .force_set("fs_homepath", &home.display().to_string())
        .unwrap();
    cvars.0.force_set("cl_profile", "Tester").unwrap();
    cvars.0.force_set("fs_game", "etmain").unwrap();

    let expected = home
        .join("etmain")
        .join("profiles")
        .join("Tester")
        .join(RECENT_FILE);
    assert_eq!(
        browser_list_file(&cvars.0, RECENT_FILE),
        Some(expected.clone())
    );

    // Switching to a mod (`legacy`) keeps browser lists in `etmain` so servers played on a
    // mod remain visible after returning to `etmain` or restarting.
    cvars.0.force_set("fs_game", "legacy").unwrap();
    assert_eq!(
        browser_list_file(&cvars.0, RECENT_FILE),
        Some(expected.clone())
    );

    let mut config = ConfigState::default();
    config.phase = crate::config::ConfigPhase::Loaded;
    let mut app = App::new();
    app.insert_resource(config)
        .insert_resource(cvars)
        .init_resource::<ServerBrowserState>()
        .init_resource::<BrowserExtras>()
        .add_systems(Update, persist_browser_lists_system);
    app.update();

    // Simulate `fs_game` restarting configs while a newly joined server is recorded in memory:
    // Bevy consumes `extras.is_changed()` while `ConfigPhase != Loaded`, yet the pending save
    // must still flush once configs finish loading.
    app.world_mut().resource_mut::<ConfigState>().phase =
        crate::config::ConfigPhase::WaitingForData;
    let srv: SocketAddr = "192.0.2.42:27960".parse().unwrap();
    push_recent(
        &mut app.world_mut().resource_mut::<BrowserExtras>().recent,
        srv,
        "^2Legacy Server",
    );
    app.update();
    app.world_mut().resource_mut::<ConfigState>().phase = crate::config::ConfigPhase::Executing;
    app.update();
    app.world_mut().resource_mut::<ConfigState>().phase = crate::config::ConfigPhase::Loaded;
    app.update();

    assert_eq!(
        read_list(&expected),
        vec![(srv, "^2Legacy Server".to_owned())]
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn internet_auto_refresh_ignores_manual_and_lan_rows() {
    let mut browser = ServerBrowserState::default();
    let mut extras = BrowserExtras::default();
    let manual = entry("192.0.2.5:27960", "Recent", 2, 0);
    let lan = entry("10.0.0.5:27960", "LAN", 1, 0);
    browser.servers = vec![manual.clone(), lan.clone()];
    extras
        .row_sources
        .insert(manual.address, ServerSource::Manual);
    extras.row_sources.insert(lan.address, ServerSource::Lan);

    assert!(internet_servers_empty(&browser, &extras));
    assert!(!lan_servers_empty(&browser, &extras));
    assert!(should_auto_refresh_master_list(
        BrowserSource::Internet,
        internet_servers_empty(&browser, &extras),
        Some(Duration::from_secs(5)),
    ));

    let global = entry("192.0.2.6:27960", "Master", 10, 0);
    browser.servers.push(global.clone());
    extras
        .row_sources
        .insert(global.address, ServerSource::Global);
    assert!(!internet_servers_empty(&browser, &extras));
}

#[test]
fn etgold_server_badges_and_min_version_filtering_across_tabs() {
    assert_eq!(
        etgold_server_badge(EtGoldServerMode::Classic, None),
        ("ETG", "ETGold Classic".to_owned())
    );
    assert_eq!(
        etgold_server_badge(EtGoldServerMode::Native, Some(SemVer::new(0, 1, 5))),
        ("ETG NATIVE", "ETGold Native (min v0.1.5)".to_owned())
    );

    let cur = etgold_net::current_client_semver().expect("workspace version must parse");
    let newer = SemVer::new(cur.major, cur.minor, cur.patch + 1);

    let stock = entry("192.0.2.10:27960", "Stock", 4, 0);
    let mut compat = entry("192.0.2.11:27960", "ETGCompat", 8, 0);
    compat.etgold_mode = Some(EtGoldServerMode::Classic);
    compat.etgold_min = Some(cur);
    let mut too_new = entry("192.0.2.12:27960", "ETGFuture", 12, 0);
    too_new.etgold_mode = Some(EtGoldServerMode::Native);
    too_new.etgold_min = Some(newer);

    let filters = BrowserFilters::default();
    assert!(filters.passes(&stock, None));
    assert!(filters.passes(&compat, None));
    assert!(!filters.passes(&too_new, None));

    let browser = ServerBrowserState {
        servers: vec![stock.clone(), compat.clone(), too_new.clone()],
        favorites: [stock.address, compat.address, too_new.address]
            .into_iter()
            .collect(),
        ..ServerBrowserState::default()
    };
    let mut extras = BrowserExtras {
        recent: vec![
            (stock.address, stock.hostname.clone()),
            (compat.address, compat.hostname.clone()),
            (too_new.address, too_new.hostname.clone()),
        ],
        ..BrowserExtras::default()
    };

    let visible_names = |extras: &BrowserExtras| -> Vec<String> {
        visible_rows(&browser, extras)
            .into_iter()
            .map(|r| r.hostname)
            .collect()
    };

    assert_eq!(visible_names(&extras), vec!["Stock", "ETGCompat"]);

    extras.source = BrowserSource::Favourites;
    assert_eq!(visible_names(&extras), vec!["Stock", "ETGCompat"]);

    extras.source = BrowserSource::Recent;
    assert_eq!(visible_names(&extras), vec!["Stock", "ETGCompat"]);
}

#[test]
fn enforced_mod_anticheat_from_rules_detects_nxac_and_etpro() {
    let nxac_on = InfoString::parse(r"\gamename\nitmod\n_NxAC\2");
    assert_eq!(
        enforced_mod_anticheat_from_rules(&nxac_on),
        Some("N!tmod NxAC")
    );

    let nxac_off = InfoString::parse(r"\gamename\nitmod\n_NxAC\0");
    assert_eq!(enforced_mod_anticheat_from_rules(&nxac_off), None);

    let etpro_on = InfoString::parse(r"\gamename\etpro\b_anticheat\1");
    assert_eq!(
        enforced_mod_anticheat_from_rules(&etpro_on),
        Some("ETPro b_anticheat")
    );

    let etpro_off = InfoString::parse(r"\gamename\etpro\b_anticheat\0");
    assert_eq!(enforced_mod_anticheat_from_rules(&etpro_off), None);
}
