use bevy::input::ButtonState;
use bevy::input::keyboard::{Key, KeyboardInput};
use bevy::prelude::*;

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::ui::fonts::EtVfsFonts;
use crate::ui::hud_layout::HudLayout;
use crate::ui::state::{
    ChatChannel, ChatSubmitEvent, CvarStore, HudViewModel, Team, UiOverlays, UiScreen,
};
use crate::ui::vfs_assets::UiVfsImages;
use crate::ui::virtual_screen::{VRect, VirtualScreen};

use super::*;

fn chat_app() -> App {
    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<UiOverlays>()
        .init_resource::<HudViewModel>()
        .add_message::<KeyboardInput>()
        .add_message::<ChatSubmitEvent>()
        .add_systems(Update, handle_hud_interactive_input_system);
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::InGame);
    app.update();
    app
}

fn type_key(app: &mut App, key_code: KeyCode, text: &str) {
    app.world_mut().write_message(KeyboardInput {
        key_code,
        logical_key: Key::Character(text.into()),
        state: ButtonState::Pressed,
        text: Some(text.into()),
        repeat: false,
        window: Entity::PLACEHOLDER,
    });
}

#[test]
fn opening_chat_does_not_leak_trigger_or_gameplay_keys() {
    let mut app = chat_app();
    // Gameplay frame: W and D held while walking; nobody reads them as text.
    type_key(&mut app, KeyCode::KeyW, "w");
    type_key(&mut app, KeyCode::KeyD, "d");
    app.update();
    // Trigger frame: `T` runs `messagemode`, which opens the prompt this same frame.
    type_key(&mut app, KeyCode::KeyT, "t");
    app.world_mut().resource_mut::<UiOverlays>().show_chat_input = true;
    app.update();
    assert_eq!(app.world().resource::<HudViewModel>().chat_draft, "");
    // Still nothing stale on the next frame (`Messages` double-buffering).
    app.update();
    assert_eq!(app.world().resource::<HudViewModel>().chat_draft, "");

    // Real typing after the prompt is open is captured.
    type_key(&mut app, KeyCode::KeyH, "h");
    type_key(&mut app, KeyCode::KeyI, "i");
    app.update();
    assert_eq!(app.world().resource::<HudViewModel>().chat_draft, "hi");
}

fn press_named(app: &mut App, key_code: KeyCode, logical_key: Key) {
    app.world_mut().write_message(KeyboardInput {
        key_code,
        logical_key,
        state: ButtonState::Pressed,
        text: None,
        repeat: false,
        window: Entity::PLACEHOLDER,
    });
}

#[test]
fn chat_prompt_edits_at_the_cursor_and_recalls_history() {
    let mut app = chat_app();
    app.world_mut().resource_mut::<UiOverlays>().show_chat_input = true;
    app.update();
    for (code, ch) in [(KeyCode::KeyA, "a"), (KeyCode::KeyC, "c")] {
        type_key(&mut app, code, ch);
    }
    press_named(&mut app, KeyCode::ArrowLeft, Key::ArrowLeft);
    type_key(&mut app, KeyCode::KeyB, "b");
    app.update();
    let hud = app.world().resource::<HudViewModel>();
    assert_eq!((hud.chat_draft.as_str(), hud.chat_cursor), ("abc", 2));
    press_named(&mut app, KeyCode::Home, Key::Home);
    press_named(&mut app, KeyCode::Delete, Key::Delete);
    press_named(&mut app, KeyCode::End, Key::End);
    app.update();
    let hud = app.world().resource::<HudViewModel>();
    assert_eq!((hud.chat_draft.as_str(), hud.chat_cursor), ("bc", 2));

    press_named(&mut app, KeyCode::Enter, Key::Enter);
    app.update();
    assert!(!app.world().resource::<UiOverlays>().show_chat_input);
    // Reopen: `Up` brings the sent line back.
    app.world_mut().resource_mut::<UiOverlays>().show_chat_input = true;
    app.update();
    press_named(&mut app, KeyCode::ArrowUp, Key::ArrowUp);
    app.update();
    let hud = app.world().resource::<HudViewModel>();
    assert_eq!((hud.chat_draft.as_str(), hud.chat_cursor), ("bc", 2));
}

#[test]
fn round_clock_counts_down_with_limit() {
    assert_eq!(round_clock_secs(60, 600), 540);
    assert_eq!(round_clock_secs(700, 600), 0);
    assert_eq!(round_clock_secs(75, 0), 75);
    assert_eq!(format_clock(540), "09:00");
    assert_eq!(format_clock(75), "01:15");
}

#[test]
fn crosshair_px_scale_uses_virtual_screen_and_divides_ui_scale() {
    let vs_4_3 = VirtualScreen::new(640.0, 480.0, 1.0);
    let vs_1080 = VirtualScreen::new(1920.0, 1080.0, 1.0);
    let vs_21_9 = VirtualScreen::new(2560.0, 1080.0, 1.0);
    assert!((crosshair_px_scale(&vs_4_3, 1.0) - 1.0).abs() < 1e-4);
    assert!((crosshair_px_scale(&vs_1080, 1.0) - 2.25).abs() < 1e-4);
    assert!((crosshair_px_scale(&vs_21_9, 1.0) - crosshair_px_scale(&vs_1080, 1.0)).abs() < 1e-4);
    assert!((crosshair_px_scale(&vs_1080, 2.0) - 1.125).abs() < 1e-4);
}

#[test]
fn stock_layout_anchors_to_classic_quadrants() {
    use crate::ui::virtual_screen::{HAnchor, VAnchor};
    let bl = [
        layout::STAMINA_BAR,
        layout::HEALTH_BAR,
        layout::PORTRAIT,
        layout::HEALTH_TEXT,
    ];
    for rect in bl {
        assert_eq!(
            rect.auto_anchor(),
            (HAnchor::Left, VAnchor::Bottom),
            "{rect:?}"
        );
    }
    for rect in [layout::CHARGE_BAR, layout::WEAPON_ICON, layout::AMMO_TEXT] {
        assert_eq!(
            rect.auto_anchor(),
            (HAnchor::Right, VAnchor::Bottom),
            "{rect:?}"
        );
    }
    assert_eq!(
        layout::COMPASS.auto_anchor(),
        (HAnchor::Right, VAnchor::Top)
    );
    // Timer / objective stack under the compass regardless of the window height.
    for rect in [layout::ROUND_TIMER, layout::OBJECTIVE] {
        assert_eq!(rect.auto_anchor().0, HAnchor::Right, "{rect:?}");
        let a = HudAnchor::top_right(rect);
        assert_eq!((a.h, a.v), (HAnchor::Right, VAnchor::Top));
    }
    assert_eq!(
        layout::CENTER.auto_anchor(),
        (HAnchor::Center, VAnchor::Middle)
    );
    assert_eq!(
        layout::CROSSHAIR.auto_anchor(),
        (HAnchor::Center, VAnchor::Middle)
    );
    assert_eq!(layout::POPUPS.auto_anchor().0, HAnchor::Left);
    assert_eq!(
        layout::bar_icon(layout::STAMINA_BAR),
        VRect::new(4.0, 464.0, 12.0, 12.0)
    );
}

#[test]
fn widescreen_hud_keeps_edge_margins() {
    let vs = VirtualScreen::new(2560.0, 1080.0, 1.0);
    let a = HudAnchor::auto(layout::CHARGE_BAR);
    let r = vs.to_screen(a.rect, a.h, a.v);
    assert!((2560.0 - (r.x + r.w) - 4.0 * vs.scale).abs() < 1e-3);
    let c = HudAnchor::auto(layout::CROSSHAIR);
    let r = vs.to_screen(c.rect, c.h, c.v);
    assert!((r.x + r.w * 0.5 - 1280.0).abs() < 1e-3);
}

#[test]
fn health_bar_color_goes_white_to_red() {
    let full = health_bar_color(1.0).to_srgba();
    assert!(full.red > 0.99 && full.green > 0.99 && full.blue > 0.99);
    let empty = health_bar_color(0.0).to_srgba();
    assert!(empty.red > 0.99 && empty.green < 0.01);
}

#[test]
fn dynamic_icons_follow_view_model() {
    let mut hud = HudViewModel {
        weapon_name: "Thompson".to_owned(),
        team: Team::Allies,
        rank: 3,
        ..Default::default()
    };
    assert_eq!(
        dynamic_icon_path(HudDynamicIcon::Weapon, &hud, 1, None),
        "icons/iconw_thompson_1_select"
    );
    assert_eq!(
        dynamic_icon_path(HudDynamicIcon::Class, &hud, 1, None),
        "gfx/limbo/ic_soldier"
    );
    assert_eq!(
        dynamic_icon_path(HudDynamicIcon::Rank, &hud, 1, None),
        "gfx/hud/ranks/rank4"
    );
    assert_eq!(
        dynamic_icon_path(HudDynamicIcon::Crosshair, &hud, 1, None),
        "gfx/2d/crosshairb"
    );
    assert_eq!(
        dynamic_icon_path(HudDynamicIcon::CrosshairAlt, &hud, 1, None),
        "gfx/2d/crosshairb_alt"
    );
    hud.team = Team::Spectator;
    hud.crosshair.visible = false;
    assert_eq!(dynamic_icon_path(HudDynamicIcon::Class, &hud, 1, None), "");
    assert_eq!(
        dynamic_icon_path(HudDynamicIcon::Crosshair, &hud, 1, None),
        ""
    );

    // Mounted gun ammo suppression & Browning -> MG42 fallback on vanilla installs.
    hud.weapon_name = "Browning".to_owned();
    hud.ammo_clip = -1;
    hud.ammo_reserve = -1;
    assert_eq!(
        dynamic_icon_path(HudDynamicIcon::Weapon, &hud, 1, None),
        "icons/iconw_browning_1_select"
    );
    assert_eq!(
        role_text(HudTextRole::Ammo, &hud, &UiOverlays::default()),
        Some(String::new())
    );

    // #383 & #392: single-count (landmines), clip/reserve, and two-magazine akimbo formats.
    hud.weapon_name = "Landmine".to_owned();
    hud.ammo_clip = 7;
    hud.ammo_reserve = -1;
    hud.ammo_akimbo = -1;
    assert_eq!(
        role_text(HudTextRole::Ammo, &hud, &UiOverlays::default()),
        Some("7".to_owned())
    );
    hud.weapon_name = "Thompson".to_owned();
    hud.ammo_clip = 24;
    hud.ammo_reserve = 60;
    assert_eq!(
        role_text(HudTextRole::Ammo, &hud, &UiOverlays::default()),
        Some("24/60".to_owned())
    );
    hud.weapon_name = "Akimbo Colts".to_owned();
    hud.ammo_akimbo = 6;
    hud.ammo_clip = 5;
    hud.ammo_reserve = 32;
    assert_eq!(
        role_text(HudTextRole::Ammo, &hud, &UiOverlays::default()),
        Some("6:5/32".to_owned())
    );
    hud.weapon_name = "Knife".to_owned();
    hud.ammo_clip = -1;
    hud.ammo_reserve = -1;
    hud.ammo_akimbo = -1;
    assert_eq!(
        role_text(HudTextRole::Ammo, &hud, &UiOverlays::default()),
        Some(String::new())
    );
    let mut vanilla_imgs = UiVfsImages::default();
    vanilla_imgs.insert(
        "icons/iconw_mg42_1_select",
        crate::ui::vfs_assets::UiVfsImage::shared(Handle::default(), UVec2::new(64, 32)),
    );
    hud.weapon_name = "Browning".to_owned();
    assert_eq!(
        dynamic_icon_path(HudDynamicIcon::Weapon, &hud, 1, Some(&vanilla_imgs)),
        "icons/iconw_mg42_1_select"
    );
}

#[test]
fn hud_input_does_not_mutate_vote_on_raw_f1_f2() {
    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<ButtonInput<KeyCode>>()
        .init_resource::<UiOverlays>()
        .init_resource::<HudViewModel>()
        .add_message::<KeyboardInput>()
        .add_message::<ChatSubmitEvent>()
        .add_systems(Update, handle_hud_interactive_input_system);

    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::InGame);
    app.world_mut().resource_mut::<HudViewModel>().active_vote =
        Some(crate::ui::state::ActiveVote {
            description: "Change map to oasis?".to_owned(),
            yes_votes: 2,
            no_votes: 1,
            time_left_secs: 20.0,
            local_voted: None,
        });
    app.update();

    for key in [KeyCode::F1, KeyCode::F2] {
        {
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            keys.clear();
            keys.press(key);
        }
        app.update();
        let vote = app
            .world()
            .resource::<HudViewModel>()
            .active_vote
            .as_ref()
            .unwrap();
        assert_eq!(vote.yes_votes, 2, "raw {key:?} must not mutate yes_votes");
        assert_eq!(vote.no_votes, 1, "raw {key:?} must not mutate no_votes");
        assert_eq!(
            vote.local_voted, None,
            "raw {key:?} must not mutate local_voted"
        );
    }
}

#[test]
fn offline_map_explorer_hides_combat_hud_root() {
    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<UiOverlays>()
        .init_resource::<HudLayout>()
        .init_resource::<ClientGameSession>()
        .init_resource::<LiveFrame>()
        .add_systems(Update, update_hud_visibility_system);

    let root = app.world_mut().spawn((HudRoot, Visibility::Visible)).id();
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::InGame);
    app.update();
    app.update();

    // Offline map exploration (`!session.is_connected() && !frame.active`) hides combat HUD.
    assert_eq!(
        *app.world().get::<Visibility>(root).unwrap(),
        Visibility::Hidden
    );

    // Active live match/replay frame shows the combat HUD again.
    app.world_mut().resource_mut::<LiveFrame>().active = true;
    app.update();
    assert_eq!(
        *app.world().get::<Visibility>(root).unwrap(),
        Visibility::Visible
    );
}

#[test]
fn cg_hud_scale_syncs_to_hud_view_model_across_full_range() {
    let mut app = App::new();
    let mut store = CvarStore::default();
    store.0.set_f32("cg_hudScale", 1.85).unwrap();
    app.init_resource::<Time>()
        .init_resource::<UiOverlays>()
        .insert_resource(store)
        .init_resource::<HudViewModel>()
        .add_systems(Update, update_hud_metrics_system);

    app.update();
    assert!((app.world().resource::<HudViewModel>().hud_scale - 1.85).abs() < 1e-4);

    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set_f32("cg_hudScale", 0.5)
        .unwrap();
    app.update();
    assert!((app.world().resource::<HudViewModel>().hud_scale - 0.5).abs() < 1e-4);

    // Values outside 0.5..=2.0 clamp cleanly.
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set_f32("cg_hudScale", 3.5)
        .unwrap();
    app.update();
    assert!((app.world().resource::<HudViewModel>().hud_scale - 2.0).abs() < 1e-4);
}

fn glyph_font() -> crate::ui::fonts::LoadedEtFont {
    use crate::ui::fonts::{EtFontInfo, EtGlyph, LoadedEtFont};
    let glyph = EtGlyph {
        height: 8,
        top: 8,
        bottom: 0,
        x_skip: 8,
        image_width: 8,
        image_height: 8,
        uv: [0.0, 0.0, 0.5, 0.5],
        page: "fonts/test_0_27".to_owned(),
    };
    LoadedEtFont {
        info: EtFontInfo {
            glyphs: vec![glyph; 256],
            glyph_scale: 1.0,
            name: "test".to_owned(),
        },
        pages: vec![(Handle::default(), UVec2::new(16, 16))],
    }
}

#[test]
fn bitmap_label_glyphs_are_pooled_not_respawned() {
    let mut app = App::new();
    app.insert_resource(EtVfsFonts {
        hud: Some(glyph_font()),
        ..default()
    })
    .init_resource::<HudViewport>()
    .insert_resource(UiScale(1.0))
    .add_systems(Update, update_hud_bitmap_text_system);
    let label = app
        .world_mut()
        .spawn((
            HudBitmapLabel {
                role: HudTextRole::Ammo,
                text: "30".to_owned(),
                textscale: 0.25,
                align: Justify::Left,
                box_size: Vec2::new(40.0, 12.0),
                color: Color::WHITE,
            },
            Node::default(),
            Visibility::Hidden,
        ))
        .id();
    let slots = |app: &App| -> Vec<Entity> {
        app.world()
            .get::<Children>(label)
            .map(|c| c.to_vec())
            .unwrap_or_default()
    };
    let shown = |app: &App| {
        slots(app)
            .iter()
            .filter(|e| app.world().get::<Visibility>(**e) == Some(&Visibility::Inherited))
            .count()
    };
    app.update();
    let first = slots(&app);
    assert_eq!(first.len(), 4, "shadow + glyph per character");

    // A shorter readout reuses the same entities and parks the tail.
    app.world_mut()
        .get_mut::<HudBitmapLabel>(label)
        .unwrap()
        .text = "9".to_owned();
    app.update();
    assert_eq!(slots(&app), first);
    assert_eq!(shown(&app), 2);

    // A longer one keeps every pooled slot and only appends the missing ones.
    app.world_mut()
        .get_mut::<HudBitmapLabel>(label)
        .unwrap()
        .text = "120".to_owned();
    app.update();
    let grown = slots(&app);
    assert_eq!(grown.len(), 6);
    assert_eq!(&grown[..4], &first[..]);
    assert_eq!(shown(&app), 6);

    // Unchanged text: nothing respawned or re-laid out.
    app.update();
    assert_eq!(slots(&app), grown);
}

#[test]
fn timer_decay_only_reports_visible_expiry() {
    let mut hud = HudViewModel::default();
    hud.crosshair.hitmarker_alpha = 1.0;
    hud.center_print = Some("hello".to_owned());
    hud.center_print_ttl = 1.0;
    assert!(
        !decay_hud_timers(&mut hud, 0.1),
        "plain decay is not a HUD change"
    );
    assert!(hud.crosshair.hitmarker_alpha < 1.0);
    assert!(decay_hud_timers(&mut hud, 1.0), "centre print cleared");
    assert!(hud.center_print.is_none());
    assert!(!decay_hud_timers(&mut hud, 1.0));
}

#[test]
fn chat_rows_compare_without_formatting() {
    let entry = crate::ui::state::ChatEntry {
        channel: ChatChannel::Team,
        sender: "^1Bob".to_owned(),
        message: "hi".to_owned(),
        ttl_secs: 1.0,
    };
    assert!(chat_row_is("^1Bob^7: hi", &entry));
    assert!(!chat_row_is("^1Bob^7: ho", &entry));
    let server = crate::ui::state::ChatEntry {
        sender: String::new(),
        message: "Bob^7: hi".to_owned(),
        ..entry
    };
    assert!(chat_row_is("Bob^7: hi", &server));
}

#[test]
fn hud_chat_feed_includes_console_notify_lines_when_enabled() {
    let mut app = App::new();
    let mut cvars = CvarStore::default();
    let _ = cvars
        .0
        .register("con_drawnotify", "1", etgold_cvar::CvarFlags::TEMP);
    let mut console = crate::ui::console::ConsoleState::default();
    console.push_line("^3[BOT]^7 Merki entered the game");
    let mut hud = HudViewModel::default();
    hud.chat_log.push(crate::ui::state::ChatEntry {
        channel: ChatChannel::Global,
        sender: String::new(),
        message: "Alice^7: ^2hi".to_owned(),
        ttl_secs: 8.0,
    });

    app.insert_resource(cvars)
        .insert_resource(console)
        .insert_resource(hud)
        .add_systems(Update, update_hud_feeds_system);

    let container = app
        .world_mut()
        .spawn((HudChatLogContainer, Node::default()))
        .id();
    app.update();

    let rows = app
        .world()
        .get::<Children>(container)
        .map_or(0, |c| c.len());
    assert_eq!(rows, 2, "notify line + chat line share bottom-middle feed");

    // Disabling `con_drawnotify` removes the notify row while keeping chat.
    app.world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set("con_drawnotify", "0")
        .unwrap();
    app.update();
    let rows = app
        .world()
        .get::<Children>(container)
        .map_or(0, |c| c.len());
    assert_eq!(rows, 1, "only chat row remains when con_drawnotify is 0");
}
