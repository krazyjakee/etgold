use super::*;

fn esc_app() -> App {
    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<UiOverlays>()
        .init_resource::<IngameMenuState>()
        .init_resource::<ButtonInput<KeyCode>>()
        .add_systems(Update, ingame_menu_escape_system);
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::InGame);
    app.update();
    app
}

fn press_esc(app: &mut App) {
    let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
    keys.release(KeyCode::Escape);
    keys.clear();
    keys.press(KeyCode::Escape);
    app.update();
}

#[test]
fn escape_opens_and_closes_the_menu() {
    let mut app = esc_app();
    press_esc(&mut app);
    assert!(app.world().resource::<IngameMenuState>().open);
    press_esc(&mut app);
    assert!(!app.world().resource::<IngameMenuState>().open);

    // Sub-pages step back to the main page first.
    press_esc(&mut app);
    app.world_mut().resource_mut::<IngameMenuState>().page = IngamePage::VoteMap;
    press_esc(&mut app);
    assert_eq!(
        app.world().resource::<IngameMenuState>().page,
        IngamePage::Vote
    );

    // Esc with the quick-message menu open belongs to quickmessage.rs.
    app.world_mut().resource_mut::<IngameMenuState>().close();
    app.world_mut()
        .insert_resource(crate::ui::quickmessage::QuickMessageMenu {
            open: Some("wm_quickmessage".to_owned()),
            ..Default::default()
        });
    press_esc(&mut app);
    assert!(!app.world().resource::<IngameMenuState>().open);
}

#[test]
fn escape_closing_menu_suppresses_same_frame_gameplay_capture() {
    let mut app = esc_app();
    app.init_resource::<InputState>().add_systems(
        Update,
        (
            |mut input: ResMut<InputState>| {
                // Simulates `sync_gameplay_input_capture_system` enabling capture when no
                // overlay other than the Esc menu is open.
                input.capture_gameplay_input = true;
            },
            release_gameplay_input_system.after(ingame_menu_escape_system),
        )
            .chain(),
    );

    // Open menu with Esc -> capture must be suppressed.
    press_esc(&mut app);
    assert!(app.world().resource::<IngameMenuState>().open);
    assert!(!app.world().resource::<InputState>().capture_gameplay_input);

    // Close menu with Esc -> menu closes AND capture stays suppressed for that single frame
    // so `bind ESCAPE "togglemenu"` in `poll_input_system` cannot immediately re-open it.
    press_esc(&mut app);
    assert!(!app.world().resource::<IngameMenuState>().open);
    assert!(
        app.world()
            .resource::<IngameMenuState>()
            .escape_consumed_this_frame
    );
    assert!(!app.world().resource::<InputState>().capture_gameplay_input);

    // Next frame without Esc -> gameplay capture resumes cleanly.
    app.world_mut()
        .resource_mut::<ButtonInput<KeyCode>>()
        .release(KeyCode::Escape);
    app.world_mut()
        .resource_mut::<ButtonInput<KeyCode>>()
        .clear();
    app.update();
    assert!(!app.world().resource::<IngameMenuState>().open);
    assert!(
        !app.world()
            .resource::<IngameMenuState>()
            .escape_consumed_this_frame
    );
    assert!(app.world().resource::<InputState>().capture_gameplay_input);
}

#[test]
fn shift_escape_does_not_open_the_menu() {
    let mut app = esc_app();
    app.world_mut()
        .resource_mut::<ButtonInput<KeyCode>>()
        .press(KeyCode::ShiftLeft);
    press_esc(&mut app);
    assert!(
        !app.world().resource::<IngameMenuState>().open,
        "Shift+Esc belongs to the console toggle"
    );
    app.world_mut()
        .resource_mut::<ButtonInput<KeyCode>>()
        .release(KeyCode::ShiftLeft);
    press_esc(&mut app);
    assert!(app.world().resource::<IngameMenuState>().open);
}

#[test]
fn pad_start_toggles_the_menu_once() {
    let mut app = esc_app();
    app.init_resource::<PadKeyInput>()
        .insert_resource(KeyBindTable::default_et())
        .init_resource::<InputState>();
    let press_start = |app: &mut App, captured: bool| {
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = captured;
        let mut pad = app.world_mut().resource_mut::<PadKeyInput>();
        pad.0.release(PadKey::Start);
        pad.0.clear();
        pad.0.press(PadKey::Start);
        app.update();
        app.world().resource::<IngameMenuState>().open
    };
    // In gameplay the preset's `togglemenu` bind (fired by `poll_input_system`) opens the
    // menu; the Esc handling must not toggle it a second time on the same press.
    let start = InputKey::Pad(PadKey::Start);
    assert_eq!(KeyBindTable::default_et().get(start), Some("togglemenu"));
    assert!(!press_start(&mut app, true));
    // Inside the open menu binds do not fire, so Start closes it here.
    app.world_mut().resource_mut::<IngameMenuState>().open = true;
    assert!(!press_start(&mut app, false));
    // An unbound Start still opens the menu.
    app.world_mut().resource_mut::<KeyBindTable>().unbind(start);
    assert!(press_start(&mut app, true));
}

#[test]
fn parent_page_and_favorite_label_helpers() {
    assert_eq!(parent_page(IngamePage::VoteMap), IngamePage::Vote);
    assert_eq!(parent_page(IngamePage::VotePlayers), IngamePage::Vote);
    assert_eq!(parent_page(IngamePage::VoteMisc), IngamePage::Vote);
    assert_eq!(parent_page(IngamePage::Vote), IngamePage::Main);
    assert_eq!(parent_page(IngamePage::ServerInfo), IngamePage::Main);
    assert_eq!(parent_page(IngamePage::SwitchMap), IngamePage::Main);
    assert_eq!(parent_page(IngamePage::ConfirmQuit), IngamePage::Main);

    assert_eq!(favorite_button_label(false), "FAVORITE");
    assert_eq!(favorite_button_label(true), "REMOVE FAVORITE");
    assert_eq!(admin_button_label(false), "REFEREE / RCON");
    assert_eq!(admin_button_label(true), "RCON");
}

#[test]
fn native_server_detection_checks_profile_and_serverinfo() {
    use etgold_cvar::InfoString;

    let empty = InfoString::new();
    let classic = InfoString::parse(r"\mapname\oasis\etgold_mode\classic");
    let native = InfoString::parse(r"\mapname\ironvalley\etgold_mode\native");

    assert!(!is_native_server(false, &empty));
    assert!(!is_native_server(false, &classic));
    assert!(is_native_server(true, &empty));
    assert!(is_native_server(false, &native));
}

#[test]
fn vote_map_prefers_server_advertised_maps_over_stale_local_vfs() {
    let local = vec![
        "goldrush".to_owned(),
        "iron_valley".to_owned(),
        "oasis".to_owned(),
    ];
    let server = vec![
        "oasis".to_owned(),
        "ironvalley".to_owned(),
        "oasis".to_owned(),
    ];

    // Online Vote Map uses only the server's advertised `etgold_maps` (no stale `iron_valley`).
    assert_eq!(
        resolve_menu_maps(local.clone(), Some(server), true),
        vec!["ironvalley".to_owned(), "oasis".to_owned()]
    );
    // Legacy server without `etgold_maps` falls back to local VFS maps.
    assert_eq!(
        resolve_menu_maps(local.clone(), Some(Vec::new()), true),
        vec![
            "goldrush".to_owned(),
            "iron_valley".to_owned(),
            "oasis".to_owned()
        ]
    );
    // Offline Switch Map keeps local VFS maps.
    assert_eq!(
        resolve_menu_maps(local, None, false),
        vec![
            "goldrush".to_owned(),
            "iron_valley".to_owned(),
            "oasis".to_owned()
        ]
    );
}
