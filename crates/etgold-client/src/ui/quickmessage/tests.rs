use crate::audio::voice::voice_command_to_server;
use crate::input::{BindKeyInput, ConsoleCommandEvent, InputState, PadKey, PadKeyInput};
use crate::ui::UiOverlays;
use crate::ui::ingame_menu::IngameMenuState;

use super::input::key_name;
use super::*;

#[test]
fn parses_stock_menus_and_v_s_p_sends_vsay_team_path_cleared() {
    let mut qm = QuickMessageMenu::default();
    qm.extend(parse_quick_message_menus(DEFAULT_MENUS));
    assert!(qm.menus.len() >= 8);
    let main = &qm.menus["wm_quickmessage"];
    assert_eq!(main.items[0].text, "S. Statements");
    assert_eq!(main.items[0].key, "s");
    assert!(main.items[0].team);
    assert!(!main.items[4].team, "G. Global is not a team item");

    // V -> S -> P.
    qm.open_menu("wm_quickmessage");
    assert_eq!(qm.press("s"), Some(vec![]));
    assert_eq!(qm.open.as_deref(), Some("wm_quickstatements"));
    let execs = qm.press("P").unwrap();
    assert_eq!(execs, vec!["VoiceTeamChat PathCleared".to_owned()]);
    assert!(qm.open.is_none());
    let sent = voice_command_to_server(&CmdArgs::tokenize(&execs[0]));
    assert_eq!(sent.as_deref(), Some("vsay_team PathCleared"));

    // F. Function runs wm_sayPlayerClass; unknown keys do nothing.
    qm.open_menu("wm_quickmessage");
    assert_eq!(qm.press("z"), None);
    assert_eq!(qm.press("f"), Some(vec!["wm_sayPlayerClass".to_owned()]));
    // Missing menus fall back to the classic one.
    qm.open_menu("wm_no_such_menu");
    assert_eq!(qm.open.as_deref(), Some("wm_quickmessage"));
}

#[test]
fn fallback_menus_cover_alt_and_fireteam_variants() {
    // `cg_quickMessageAlt 1` and `mp_fireteammsg` work without the stock menu files.
    let mut qm = QuickMessageMenu::default();
    qm.extend(parse_quick_message_menus(DEFAULT_MENUS));
    for name in [
        "wm_quickmessagealt",
        "wm_ftquickmessage",
        "wm_ftquickmessagealt",
        "wm_ftquickstatements_alt",
    ] {
        assert!(qm.menus.contains_key(name), "{name} missing");
    }
    qm.open_menu("wm_quickmessageAlt");
    assert_eq!(qm.open.as_deref(), Some("wm_quickmessagealt"));
    assert_eq!(qm.press("1"), Some(vec![]));
    assert_eq!(
        qm.press("1"),
        Some(vec!["VoiceTeamChat PathCleared".to_owned()])
    );
    qm.open_menu("wm_ftquickmessage");
    assert_eq!(qm.press("s"), Some(vec![]));
    assert_eq!(
        qm.press("p"),
        Some(vec!["VoiceFireteamChat PathCleared".to_owned()])
    );
    assert!(qm.open.is_none());
}

#[test]
fn spectators_cannot_invoke_team_items() {
    // `QM_MENU_ITEM_TEAM` is checked against the local team.
    let mut qm = QuickMessageMenu::default();
    qm.extend(parse_quick_message_menus(DEFAULT_MENUS));
    qm.spectator = true;
    qm.open_menu("wm_quickmessage");
    let main = qm.current().unwrap().clone();
    assert!(
        !qm.item_enabled(&main.items[0]),
        "S. Statements is a team item"
    );
    assert!(qm.item_enabled(&main.items[4]), "G. Global stays available");
    assert_eq!(qm.press("s"), None);
    assert_eq!(qm.open.as_deref(), Some("wm_quickmessage"));
    assert_eq!(qm.press("g"), Some(vec![]));
    assert_eq!(qm.press("h"), Some(vec!["VoiceChat Hi".to_owned()]));
    qm.spectator = false;
    qm.open_menu("wm_quickmessage");
    assert_eq!(qm.press("s"), Some(vec![]));
}

#[test]
fn parses_pak_style_items_with_plain_text() {
    let text = r#"
	#define QM_MENU_ITEM( WINDOWTEXT, ACTION, KEY, POS )				\
    execKey KEY { ACTION }
QM_MENU_START( "wm_quickmessageAlt" )
	QM_MENU_ITEM_TEAM( 	"1. Statements", 	close wm_quickmessageAlt; 	open wm_quickstatements_alt, 	"1", 0 )
	QM_MENU_ITEM( "5. Global",	 	close wm_quickmessageAlt; 	open wm_quickglobal_alt, 		"5", 4 )
QM_MENU_END
"#;
    let menus = parse_quick_message_menus(text);
    assert_eq!(menus.len(), 1);
    assert_eq!(menus[0].items.len(), 2);
    assert_eq!(menus[0].items[0].key, "1");
    assert_eq!(
        menus[0].items[1].actions,
        vec![
            QmAction::Close("wm_quickmessageAlt".into()),
            QmAction::Open("wm_quickglobal_alt".into())
        ]
    );
    assert_eq!(key_name(KeyCode::KeyP), Some('p'));
    assert_eq!(key_name(KeyCode::Digit7), Some('7'));
    assert_eq!(key_name(KeyCode::Space), None);
}

fn qm_app() -> App {
    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<UiOverlays>()
        .init_resource::<IngameMenuState>()
        .init_resource::<BindKeyInput>()
        .init_resource::<ButtonInput<KeyCode>>()
        .init_resource::<ButtonInput<MouseButton>>()
        .init_resource::<PadKeyInput>()
        .init_resource::<InputState>()
        .init_resource::<QuickMessageMenu>()
        .add_message::<ConsoleCommandEvent>()
        .add_systems(
            Update,
            (quick_message_input, quick_message_pointer_system).chain(),
        );
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::InGame);
    app.update();
    let mut qm = app.world_mut().resource_mut::<QuickMessageMenu>();
    qm.extend(parse_quick_message_menus(DEFAULT_MENUS));
    qm.open_menu("wm_quickmessage");
    app
}

fn press(app: &mut App, physical: KeyCode, typed: &str) {
    let mut keys = app.world_mut().resource_mut::<BindKeyInput>();
    keys.keys.clear();
    keys.apply(
        physical,
        &bevy::input::keyboard::Key::Character(typed.into()),
        true,
        false,
    );
    app.update();
}

#[test]
fn hotkeys_consume_layout_aware_bind_keys() {
    let mut app = qm_app();
    // Dvorak: the QWERTY `;` position types "s" -> S. Statements.
    press(&mut app, KeyCode::Semicolon, "s");
    let world = app.world();
    assert_eq!(
        world.resource::<QuickMessageMenu>().open.as_deref(),
        Some("wm_quickstatements")
    );
    let keys = &world.resource::<BindKeyInput>().keys;
    assert!(keys.pressed(KeyCode::KeyS));
    assert!(
        !keys.just_pressed(KeyCode::KeyS),
        "matched hotkey must not reach gameplay binds (`+back`)"
    );

    // `P. Path Cleared.` runs its exec line and closes the menu.
    press(&mut app, KeyCode::KeyR, "p");
    let sent: Vec<_> = app
        .world()
        .resource::<Messages<ConsoleCommandEvent>>()
        .iter_current_update_messages()
        .cloned()
        .collect();
    assert_eq!(
        sent,
        vec![ConsoleCommandEvent("VoiceTeamChat PathCleared".to_owned())]
    );
    assert!(app.world().resource::<QuickMessageMenu>().open.is_none());

    // Unmatched keys are left for gameplay binds.
    app.world_mut()
        .resource_mut::<QuickMessageMenu>()
        .open_menu("wm_quickmessage");
    press(&mut app, KeyCode::KeyZ, "z");
    assert!(
        app.world()
            .resource::<BindKeyInput>()
            .keys
            .just_pressed(KeyCode::KeyZ)
    );
}

#[test]
fn menu_closes_with_esc_menu_or_leaving_the_game() {
    let mut app = qm_app();
    app.world_mut().resource_mut::<IngameMenuState>().open = true;
    app.update();
    assert!(app.world().resource::<QuickMessageMenu>().open.is_none());

    let mut app = qm_app();
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::MainMenu);
    app.update();
    assert!(app.world().resource::<QuickMessageMenu>().open.is_none());
}

/// Every sector of a ring has a hotkey of its own.
fn assert_unique_keys(ring: &[WheelSector]) {
    for (i, sector) in ring.iter().enumerate() {
        assert!(!sector.key.is_empty(), "{} has no hotkey", sector.label);
        assert!(
            ring[..i].iter().all(|other| other.key != sector.key),
            "{} shares the `{}` hotkey",
            sector.label,
            sector.key
        );
    }
}

/// Every message a ring offers, as `(hotkey taps, commands)`, clicking through sub-menus.
fn wheel_messages(qm: &mut QuickMessageMenu, root: &str) -> Vec<(String, Vec<String>)> {
    let mut found = Vec::new();
    qm.open_menu(root);
    assert_unique_keys(&qm.sectors());
    for first in qm.sectors() {
        qm.open_menu(root);
        let execs = qm.activate_path(&first.path).expect("first click");
        if !first.submenu {
            assert!(qm.open.is_none(), "{} leaves the wheel open", first.label);
            found.push((first.key.clone(), execs));
            continue;
        }
        assert!(execs.is_empty());
        let ring = qm.sectors();
        assert!(!ring.is_empty() && ring.len() <= WHEEL_MAX_SECTORS);
        assert_unique_keys(&ring);
        for second in ring {
            assert!(!second.submenu, "{} needs a third click", second.label);
            qm.open_menu(root);
            qm.activate_path(&first.path).unwrap();
            let execs = qm.activate_path(&second.path).expect("second click");
            assert!(qm.open.is_none(), "{} leaves the wheel open", second.label);
            found.push((format!("{} > {}", first.key, second.key), execs));
        }
    }
    found
}

#[test]
fn wheel_reaches_every_stock_message_in_two_clicks() {
    let mut qm = QuickMessageMenu::default();
    qm.extend(parse_quick_message_menus(DEFAULT_MENUS));
    for root in [
        "wm_quickmessage",
        "wm_quickmessageAlt",
        "wm_ftquickmessage",
        "wm_ftquickmessageAlt",
    ] {
        qm.open_menu(root);
        let ring = qm.sectors();
        assert_eq!(ring.len(), 7, "{root}");
        assert_eq!(ring[0].label, "Statements");
        assert!(ring[0].submenu);
        assert!(!ring[5].submenu, "Function sends straight away");

        let messages = wheel_messages(&mut qm, root);
        assert!(messages.len() > 50, "{root}: {}", messages.len());
        for (keys, execs) in &messages {
            assert_eq!(execs.len(), 1, "{root} {keys}: {execs:?}");
        }
    }

    // `More Globals` is folded into the Global ring: its messages keep their letter when it
    // is free (`T`, `O`, and `G` now that the sub-menu item is gone) and take a spare one
    // otherwise, so two taps reach every message.
    let messages = wheel_messages(&mut qm, "wm_quickmessage");
    let sent = |keys: &str| {
        messages
            .iter()
            .find(|(k, _)| k == keys)
            .map(|(_, execs)| execs[0].as_str())
    };
    assert_eq!(sent("s > p"), Some("VoiceTeamChat PathCleared"));
    assert_eq!(sent("f"), Some("wm_sayPlayerClass"));
    assert_eq!(sent("g > h"), Some("VoiceChat Hi"));
    assert_eq!(sent("g > w"), Some("VoiceChat EnemyWeak"));
    assert_eq!(sent("g > t"), Some("VoiceChat Thanks"));
    assert_eq!(sent("g > e"), Some("VoiceChat Welcome"));
    assert_eq!(sent("g > r"), Some("VoiceChat Sorry"));
    assert_eq!(sent("g > l"), Some("VoiceChat HoldFire"));
    assert_eq!(sent("g > g"), Some("VoiceChat GoodGame"));

    // The hotkeys pick what the ring shows: V, G, G is Good Game.
    qm.open_menu("wm_quickmessage");
    assert_eq!(qm.press("g"), Some(vec![]));
    assert_eq!(qm.title.as_deref(), Some("Global"));
    assert_eq!(qm.sectors().len(), 13);
    assert_eq!(qm.press("G"), Some(vec!["VoiceChat GoodGame".to_owned()]));
    assert!(qm.open.is_none());

    // `cg_quickMessageAlt`: folded items continue the digits, then fall back to letters.
    qm.open_menu("wm_quickmessageAlt");
    assert_eq!(qm.press("5"), Some(vec![]));
    let keys: Vec<String> = qm.sectors().into_iter().map(|s| s.key).collect();
    assert_eq!(
        keys,
        [
            "1", "2", "3", "4", "5", "6", "7", "8", "9", "0", "s", "h", "g"
        ]
    );
    assert_eq!(qm.press("8"), Some(vec!["VoiceChat Thanks".to_owned()]));
}

#[test]
fn wheel_folds_oversized_and_looping_menus() {
    let item = |text: &str, key: &str, actions: Vec<QmAction>| QmItem {
        text: text.to_owned(),
        key: key.to_owned(),
        actions,
        team: false,
    };
    let mut qm = QuickMessageMenu::default();
    qm.extend(parse_quick_message_menus(DEFAULT_MENUS));
    // A root whose `General` item holds the whole voice menu: too many messages for one
    // ring, so its categories join the root ring instead of costing a third click.
    qm.extend(vec![
        QmMenu {
            name: "outer".into(),
            items: vec![
                item(
                    "G. General",
                    "g",
                    vec![QmAction::Open("wm_quickmessage".into())],
                ),
                item("A. Attack", "a", vec![QmAction::Exec("attack".into())]),
            ],
        },
        QmMenu {
            name: "ping".into(),
            items: vec![
                item("A. Pong", "a", vec![QmAction::Open("pong".into())]),
                item("B. Stay", "b", vec![QmAction::Exec("stay".into())]),
            ],
        },
        QmMenu {
            name: "pong".into(),
            items: vec![
                item("C. Ping", "c", vec![QmAction::Open("ping".into())]),
                item("D. Me", "d", vec![QmAction::Open("pong".into())]),
                item("E. Go", "e", vec![QmAction::Exec("go".into())]),
            ],
        },
    ]);
    qm.open_menu("outer");
    let ring = qm.sectors();
    let labels: Vec<&str> = ring.iter().map(|s| s.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "Statements",
            "Requests",
            "Commands",
            "Talk",
            "Global",
            "Function",
            "Objectives",
            "Attack"
        ]
    );
    assert_eq!(ring[0].key, "s");
    assert_eq!(ring[0].path, [0, 0]);
    assert!(ring[0].submenu && !ring[7].submenu);
    assert_eq!(qm.activate_path(&ring[0].path), Some(vec![]));
    assert_eq!(qm.open.as_deref(), Some("wm_quickstatements"));
    assert_eq!(qm.steps, 2);
    qm.back();
    assert_eq!(qm.open.as_deref(), Some("outer"));
    assert_eq!(qm.steps, 0);
    qm.back();
    assert!(qm.open.is_none());

    // Menus that open each other terminate: an item leading back into a menu already on
    // the ring stays a plain sector.
    qm.open_menu("ping");
    let ring = qm.sectors();
    assert_eq!(ring.len(), 2);
    assert!(ring[0].submenu);
    qm.activate_path(&ring[0].path).unwrap();
    let ring = qm.sectors();
    let labels: Vec<&str> = ring.iter().map(|s| s.label.as_str()).collect();
    assert_eq!(labels, ["Pong", "Stay", "Me", "Go"]);
    assert_eq!(ring[1].key, "b");
    assert_eq!(
        qm.activate_path(&ring[1].path),
        Some(vec!["stay".to_owned()])
    );
}

#[test]
fn wheel_disables_team_sectors_for_spectators() {
    let mut qm = QuickMessageMenu::default();
    qm.extend(parse_quick_message_menus(DEFAULT_MENUS));
    qm.spectator = true;
    qm.open_menu("wm_quickmessage");
    let ring = qm.sectors();
    let enabled: Vec<&str> = ring
        .iter()
        .filter(|s| s.enabled)
        .map(|s| s.label.as_str())
        .collect();
    assert_eq!(enabled, ["Global"]);
    assert_eq!(qm.activate_path(&ring[0].path), None);
    assert_eq!(qm.open.as_deref(), Some("wm_quickmessage"));
}

#[test]
fn wheel_hover_counts_clockwise_from_the_top() {
    let rim = WHEEL_POINTER_RANGE;
    assert_eq!(wheel_hover(Vec2::ZERO, 7), None);
    assert_eq!(
        wheel_hover(Vec2::new(0.0, -rim * 0.2), 7),
        None,
        "in the hub"
    );
    assert_eq!(wheel_hover(Vec2::new(0.0, -rim), 0), None);
    assert_eq!(wheel_hover(Vec2::new(f32::NAN, 1.0), 4), None);
    // Four sectors: up, right, down, left.
    assert_eq!(wheel_hover(Vec2::new(0.0, -rim), 4), Some(0));
    assert_eq!(wheel_hover(Vec2::new(rim, 0.0), 4), Some(1));
    assert_eq!(wheel_hover(Vec2::new(0.0, rim), 4), Some(2));
    assert_eq!(wheel_hover(Vec2::new(-rim, 0.0), 4), Some(3));
    // Sector 0 straddles straight up.
    assert_eq!(wheel_hover(Vec2::new(-rim * 0.1, -rim), 4), Some(0));
    assert_eq!(wheel_hover(Vec2::new(rim * 0.1, -rim), 4), Some(0));
    assert_eq!(wheel_hover(Vec2::new(rim, rim), 1), Some(0));
}

fn click(app: &mut App, button: MouseButton) {
    app.world_mut().resource_mut::<BindKeyInput>().keys.clear();
    let mut mouse = app.world_mut().resource_mut::<ButtonInput<MouseButton>>();
    mouse.clear();
    mouse.release(button);
    mouse.clear();
    mouse.press(button);
    app.update();
}

fn sent(app: &App) -> Vec<String> {
    app.world()
        .resource::<Messages<ConsoleCommandEvent>>()
        .iter_current_update_messages()
        .map(|ev| ev.0.clone())
        .collect()
}

#[test]
fn two_clicks_send_a_message_without_turning_or_firing() {
    let mut app = qm_app();
    // The mouse steers the wheel pointer instead of the view: up is `S. Statements`.
    app.world_mut().resource_mut::<InputState>().pending_mouse = Vec2::new(0.0, -400.0);
    app.update();
    let world = app.world();
    assert_eq!(world.resource::<InputState>().pending_mouse, Vec2::ZERO);
    assert_eq!(
        world.resource::<QuickMessageMenu>().pointer,
        Vec2::new(0.0, -WHEEL_POINTER_RANGE)
    );

    click(&mut app, MouseButton::Left);
    let world = app.world();
    let qm = world.resource::<QuickMessageMenu>();
    assert_eq!(qm.open.as_deref(), Some("wm_quickstatements"));
    assert_eq!(qm.pointer, Vec2::ZERO, "each ring starts from the hub");
    assert!(
        !world
            .resource::<ButtonInput<MouseButton>>()
            .just_pressed(MouseButton::Left),
        "the click must not reach `+attack`"
    );

    // Second click: up again is `P. Path Cleared.`.
    app.world_mut().resource_mut::<InputState>().pending_mouse = Vec2::new(0.0, -90.0);
    app.update();
    click(&mut app, MouseButton::Left);
    assert_eq!(sent(&app), ["VoiceTeamChat PathCleared"]);
    assert!(app.world().resource::<QuickMessageMenu>().open.is_none());

    // With the wheel closed the mouse turns the view again.
    app.world_mut().resource_mut::<InputState>().pending_mouse = Vec2::new(5.0, 0.0);
    click(&mut app, MouseButton::Left);
    let world = app.world();
    assert_eq!(
        world.resource::<InputState>().pending_mouse,
        Vec2::new(5.0, 0.0)
    );
    assert!(
        world
            .resource::<ButtonInput<MouseButton>>()
            .just_pressed(MouseButton::Left)
    );
}

#[test]
fn right_click_and_hub_click_step_back_then_close() {
    let mut app = qm_app();
    app.world_mut()
        .resource_mut::<QuickMessageMenu>()
        .activate(1)
        .unwrap();
    click(&mut app, MouseButton::Right);
    let world = app.world();
    assert_eq!(
        world.resource::<QuickMessageMenu>().open.as_deref(),
        Some("wm_quickmessage")
    );
    assert!(
        !world
            .resource::<ButtonInput<MouseButton>>()
            .just_pressed(MouseButton::Right)
    );
    // A left click on the hub (pointer not moved) cancels too.
    click(&mut app, MouseButton::Left);
    assert!(app.world().resource::<QuickMessageMenu>().open.is_none());
    assert!(sent(&app).is_empty());

    // Pad: `A` picks the sector the right stick points at, `B` backs out.
    let mut app = qm_app();
    app.world_mut().resource_mut::<QuickMessageMenu>().pointer =
        Vec2::new(0.0, -WHEEL_POINTER_RANGE);
    app.world_mut()
        .resource_mut::<PadKeyInput>()
        .0
        .press(PadKey::A);
    app.update();
    assert_eq!(
        app.world().resource::<QuickMessageMenu>().open.as_deref(),
        Some("wm_quickstatements")
    );
    let mut pad = app.world_mut().resource_mut::<PadKeyInput>();
    pad.0.clear();
    pad.0.press(PadKey::B);
    app.update();
    assert_eq!(
        app.world().resource::<QuickMessageMenu>().open.as_deref(),
        Some("wm_quickmessage")
    );
}
