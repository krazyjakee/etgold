use etgold_cgame::CS_PLAYERS;
use etgold_cvar::CvarFlags;
use glam::Vec3;

use crate::render::characters::EF_DEAD;
use crate::ui::hud_layout::HudLayout;
use crate::ui::quickmessage::{QmAction, QmMenu, QuickMessageMenu, parse_quick_message_menus};

use super::commands::{FireteamNotice, FireteamPromptKind, parse_fireteam_notice, prompt_text};
use super::menus::{FT_ADMIN_MENU, FT_MSG_MENU, fireteam_admin_menus, fireteam_message_menus};
use super::overlay::{
    fireteam_hud_scale, fireteam_sprite_z_offset, rows_signature, viewport_to_egui_pos,
};
use super::*;

/// ET:Legacy `G_UpdateFireteamConfigString`: Allies fireteam ident 1, leader 7, members
/// 2, 5, 7 (bitmask `0xa4`).
const FT_CS: &str = "\\id\\0\\l\\7\\p\\0\\c\\00000000000000a4";

fn state_with_fireteam() -> (CGameState, FireteamTable) {
    let mut s = CGameState::new();
    s.local_client_num = 2;
    for (cid, name) in [(2, "^1Me"), (5, "Alice"), (7, "Bob"), (9, "Eve")] {
        s.apply_configstring(CS_PLAYERS + cid, &format!("n\\{name}\\t\\2\\c\\1"));
    }
    let mut table = FireteamTable::default();
    table.set_configstring(CS_FIRETEAMS, FT_CS);
    table.set_configstring(CS_FIRETEAMS + 1, "\\id\\-1");
    (s, table)
}

fn keys(menu: &QmMenu) -> Vec<&str> {
    menu.items.iter().map(|i| i.key.as_str()).collect()
}

#[test]
fn fireteammsg_builds_keyboard_menu_with_selected_classes_and_general_voice_menu() {
    // `mp_fireteammsg` is the keyboard `ftMenuMode 0` menu, not the mouse window.
    let (s, table) = state_with_fireteam();
    let fts = table.fireteams(&s);
    let menus = fireteam_message_menus(&s, &fts, &BTreeSet::new(), false).unwrap();
    let root = menus.iter().find(|m| m.name == FT_MSG_MENU).unwrap();
    // No member selected: no class requests (`CG_FireteamHasClass(i, qtrue)`).
    assert_eq!(keys(root), ["g", "a", "b"]);
    assert_eq!(root.items[0].text, "G. General");
    assert_eq!(
        root.items[0].actions,
        vec![QmAction::Open("wm_ftquickmessage".into())]
    );
    let alt = fireteam_message_menus(&s, &fts, &BTreeSet::new(), true).unwrap();
    let alt_root = alt.iter().find(|m| m.name == FT_MSG_MENU).unwrap();
    assert_eq!(keys(alt_root), ["6", "7", "8"]);
    assert_eq!(
        alt_root.items[0].actions,
        vec![QmAction::Open("wm_ftquickmessageAlt".into())]
    );

    // Alice (medic) selected: `M. Medic` -> `H. Heal Squad` targets her and us.
    let selected = BTreeSet::from([5]);
    let mut qm = QuickMessageMenu::default();
    qm.extend(parse_quick_message_menus(include_str!(
        "../quickmessage_default.menu"
    )));
    qm.open_dynamic(
        fireteam_message_menus(&s, &fts, &selected, false).unwrap(),
        FT_MSG_MENU,
    );
    assert_eq!(keys(qm.current().unwrap()), ["m", "g", "a", "b"]);
    // On the wheel the `General` voice categories sit on the root ring (two clicks to any
    // message) between the class requests and Attack / Fall Back.
    let ring = qm.sectors();
    assert_eq!(ring.len(), 10);
    assert_eq!(ring[0].label, "Medic");
    assert_eq!(
        (ring[1].label.as_str(), ring[1].key.as_str()),
        ("Statements", "s")
    );
    assert!(ring[1].submenu && !ring[9].submenu);
    assert_eq!(ring[9].label, "Fall Back");
    assert_eq!(qm.press("m"), Some(vec![]));
    assert_eq!(
        qm.press("h"),
        Some(vec!["vsay_buddy 1 2 5 2 FTHealSquad".to_owned()])
    );
    assert!(qm.open.is_none());
    qm.open_menu(FT_MSG_MENU);
    assert_eq!(
        qm.press("a"),
        Some(vec!["vsay_buddy -1 2 5 2 FTAttack".to_owned()])
    );
    // The `General` voice categories answer to their own keys on the root ring.
    qm.open_menu(FT_MSG_MENU);
    assert_eq!(qm.press("s"), Some(vec![]));
    assert_eq!(qm.open.as_deref(), Some("wm_ftquickstatements"));
    assert_eq!(
        qm.press("p"),
        Some(vec!["VoiceFireteamChat PathCleared".to_owned()])
    );

    // Not on a fireteam: nothing opens (`CG_QuickFireteams_f`).
    let mut off = s.clone();
    off.local_client_num = 9;
    assert!(fireteam_message_menus(&off, &fts, &selected, false).is_none());
}

#[test]
fn fireteammsg_falls_back_to_quick_chat_outside_a_fireteam() {
    use crate::cmd::{ForwardToServerCommand, LocalCommandEvent};
    use crate::ui::console::ConsolePrintEvent;
    use crate::ui::state::{CvarStore, UiScreen};

    let (mut state, table) = state_with_fireteam();
    // Client 9 is on Allies but not in a fireteam.
    state.local_client_num = 9;
    let mut session = ClientGameSession::default();
    session.cgame.state = state;

    let mut qm = QuickMessageMenu::default();
    qm.extend(parse_quick_message_menus(include_str!(
        "../quickmessage_default.menu"
    )));

    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<Time<Real>>()
        .insert_resource(session)
        .insert_resource(table)
        .init_resource::<FireteamUiState>()
        .init_resource::<CvarStore>()
        .insert_resource(qm)
        .add_message::<LocalCommandEvent>()
        .add_message::<UiServerCommand>()
        .add_message::<ForwardToServerCommand>()
        .add_message::<ConsolePrintEvent>()
        .add_systems(Update, handle_fireteam_system);
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::InGame);
    app.update();

    let send = |app: &mut App, cmd: &str| {
        app.world_mut()
            .write_message(LocalCommandEvent(CmdArgs::tokenize(cmd)));
        app.update();
    };

    // `Z` (`mp_fireteammsg`) outside a fireteam opens the standard quick-chat wheel,
    // allowing Global (`VoiceChat`) and Talk (`VoiceTeamChat`) without joining a fireteam.
    send(&mut app, "mp_fireteammsg");
    assert_eq!(
        app.world().resource::<QuickMessageMenu>().open.as_deref(),
        Some("wm_quickmessage")
    );
    {
        let mut qm = app.world_mut().resource_mut::<QuickMessageMenu>();
        assert_eq!(qm.press("g"), Some(vec![]));
        assert_eq!(qm.press("h"), Some(vec!["VoiceChat Hi".to_owned()]));
        assert!(qm.open.is_none());
    }
    send(&mut app, "mp_fireteammsg");
    {
        let mut qm = app.world_mut().resource_mut::<QuickMessageMenu>();
        assert_eq!(qm.press("t"), Some(vec![]));
        assert_eq!(
            qm.press("y"),
            Some(vec!["VoiceTeamChat Affirmative".to_owned()])
        );
        assert!(qm.open.is_none());
    }

    // `cg_quickMessageAlt 1` opens the Alt quick-chat wheel on fallback, and a second press closes.
    let _ = app
        .world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set_with_flags("cg_quickMessageAlt", "1", CvarFlags::ARCHIVE);
    send(&mut app, "mp_fireteammsg");
    assert_eq!(
        app.world().resource::<QuickMessageMenu>().open.as_deref(),
        Some("wm_quickmessagealt")
    );
    send(&mut app, "mp_fireteammsg");
    assert!(app.world().resource::<QuickMessageMenu>().open.is_none());

    // `K` (`mp_fireteamadmin`) still opens the fireteam admin wheel when not in a fireteam.
    send(&mut app, "mp_fireteamadmin");
    assert_eq!(
        app.world().resource::<QuickMessageMenu>().open.as_deref(),
        Some(FT_ADMIN_MENU)
    );
    send(&mut app, "mp_fireteamadmin");
    assert!(app.world().resource::<QuickMessageMenu>().open.is_none());

    // Spectators also get the standard quick-chat wheel on `mp_fireteammsg` (for Global voice).
    app.world_mut()
        .resource_mut::<ClientGameSession>()
        .cgame
        .state
        .apply_configstring(CS_PLAYERS + 9, "n\\Eve\\t\\3\\c\\1");
    let _ = app
        .world_mut()
        .resource_mut::<CvarStore>()
        .0
        .set("cg_quickMessageAlt", "0");
    send(&mut app, "mp_fireteammsg");
    assert_eq!(
        app.world().resource::<QuickMessageMenu>().open.as_deref(),
        Some("wm_quickmessage")
    );
    send(&mut app, "mp_fireteammsg");

    // Once in a fireteam (client 2), `mp_fireteammsg` opens the fireteam message wheel as before.
    app.world_mut()
        .resource_mut::<ClientGameSession>()
        .cgame
        .state
        .local_client_num = 2;
    send(&mut app, "mp_fireteammsg");
    assert_eq!(
        app.world().resource::<QuickMessageMenu>().open.as_deref(),
        Some(FT_MSG_MENU)
    );
}

#[test]
fn fireteamadmin_keyboard_menu_matches_member_leader_and_loner_lists() {
    let (mut s, table) = state_with_fireteam();
    let fts = table.fireteams(&s).into_owned();
    let find =
        |menus: &[QmMenu], name: &str| menus.iter().find(|m| m.name == name).cloned().unwrap();
    // Member (leader is 7): `ftOnMenuList` + the mouse-window item.
    let menus = fireteam_admin_menus(&s, &fts, false).unwrap();
    assert_eq!(keys(&find(&menus, FT_ADMIN_MENU)), ["p", "l", "z"]);
    let propose = find(&menus, &format!("{FT_ADMIN_MENU}_propose"));
    assert_eq!(propose.items[0].text, "A. Eve");
    assert_eq!(
        propose.items[0].actions[0],
        QmAction::Exec("fireteam propose 10".into())
    );

    // Leader: `ftLeaderMenuList`; alt digits by position.
    s.local_client_num = 7;
    let menus = fireteam_admin_menus(&s, &fts, false).unwrap();
    assert_eq!(
        keys(&find(&menus, FT_ADMIN_MENU)),
        ["d", "l", "i", "k", "w", "p", "a", "z"]
    );
    let kick = find(&menus, &format!("{FT_ADMIN_MENU}_kick"));
    assert_eq!(kick.items.len(), 2);
    assert_eq!(
        kick.items[0].actions[0],
        QmAction::Exec("fireteam kick 3".into())
    );
    let alt = fireteam_admin_menus(&s, &fts, true).unwrap();
    assert_eq!(
        keys(&find(&alt, FT_ADMIN_MENU)),
        ["1", "2", "3", "4", "5", "6", "7", "0"]
    );
    let mut qm = QuickMessageMenu::default();
    qm.open_dynamic(menus, FT_ADMIN_MENU);
    assert_eq!(qm.press("z"), Some(vec!["mp_fireteamwindow".to_owned()]));

    // Off a fireteam: `Apply` lists our team's fireteams (`fireteam apply <slot + 1>`).
    s.local_client_num = 9;
    let menus = fireteam_admin_menus(&s, &fts, false).unwrap();
    assert_eq!(keys(&find(&menus, FT_ADMIN_MENU)), ["a", "c", "z"]);
    let apply = find(&menus, &format!("{FT_ADMIN_MENU}_apply"));
    assert_eq!(
        apply.items[0].actions[0],
        QmAction::Exec("fireteam apply 1".into())
    );

    // Spectators get no admin menu.
    s.apply_configstring(CS_PLAYERS + 9, "n\\Eve\\t\\3\\c\\1");
    assert!(fireteam_admin_menus(&s, &fts, false).is_none());
}

#[test]
fn fireteam_configstring_flow_builds_sorted_rows() {
    let (s, table) = state_with_fireteam();
    let fts = table.fireteams(&s);
    assert_eq!(fts.len(), 1, "unused slot (id -1) skipped");
    let ft = fireteam_of(&fts, 2).expect("local player in fireteam");
    assert_eq!(ft.name, "Able");
    assert_eq!(ft.team, CgTeam::Allies);
    assert!(!ft.private);
    assert_eq!(sorted_members(ft), vec![7, 2, 5]);
    let rows = build_rows(
        &s,
        &fts,
        &LocationTable::default(),
        3,
        0,
        &BTreeSet::new(),
        Some(55),
    );
    assert_eq!(rows.len(), 3);
    assert!(rows[0].leader);
    assert_eq!(rows[1].health, 55);
    assert!(rows[1].is_local);
    assert!(fireteam_of(&fts, 9).is_none());
    // High word bit 0 = client 32.
    let hi = parse_fireteam_cs(0, "\\id\\3\\l\\32\\p\\1\\c\\0000000100000000", &s.players).unwrap();
    assert_eq!(hi.members, vec![32]);
    assert!(hi.private);
    assert_eq!(hi.name, "Dog");
}

#[test]
fn locations_resolve_member_area_names() {
    let (mut s, table) = state_with_fireteam();
    s.apply_server_command(
        "tinfo 1 5 3000 3000 0 80 0 40",
        &mut etgold_cgame::CGameOutput::new(),
    );
    let locs = LocationTable {
        locations: vec![crate::ui::command_map::MapLocation {
            origin: Vec3::new(2900.0, 3100.0, 0.0),
            name: "Old City".into(),
        }],
        grid: None,
    };
    let rows = build_rows(
        &s,
        &table.fireteams(&s),
        &locs,
        3,
        0,
        &BTreeSet::new(),
        None,
    );
    let alice = rows.iter().find(|r| r.client == 5).unwrap();
    assert_eq!(alice.location, "Old City");
    assert_eq!(alice.health, 80);
}

#[test]
fn selectbuddy_toggles_clears_and_selects_all() {
    let members = [7, 2, 5];
    let mut sel = BTreeSet::new();
    apply_selectbuddy(&mut sel, &members, 2);
    assert!(sel.contains(&5));
    apply_selectbuddy(&mut sel, &members, 2);
    assert!(sel.is_empty());
    apply_selectbuddy(&mut sel, &members, 6);
    assert!(sel.is_empty());
    apply_selectbuddy(&mut sel, &members, -2);
    assert_eq!(sel.len(), 3);
    apply_selectbuddy(&mut sel, &members, -1);
    assert!(sel.is_empty());
    assert_eq!(selected_buddy_string(&members, &sel, 2), "0");
    sel.insert(5);
    assert_eq!(selected_buddy_string(&members, &sel, 2), "2 5 2");
    assert_eq!(
        vsay_buddy_command(&members, &sel, 2, "FTHealMe"),
        "vsay_buddy -1 2 5 2 FTHealMe"
    );
    // Nothing selected: count `0`, which the server takes as the whole fireteam.
    assert_eq!(
        vsay_buddy_command(&members, &BTreeSet::new(), 2, "IamMedic"),
        "vsay_buddy -1 0 IamMedic"
    );
}

#[test]
fn invitation_prompt_and_status_codes() {
    let n = |t: &str| parse_fireteam_notice(&CmdArgs::tokenize(t));
    assert_eq!(
        n("invitation 5"),
        Some(FireteamNotice::Prompt(
            FireteamPromptKind::Invitation(5),
            20.0
        ))
    );
    assert_eq!(
        n("proposition 9 5"),
        Some(FireteamNotice::Prompt(
            FireteamPromptKind::Proposition(9, 5),
            20.0
        ))
    );
    assert_eq!(
        n("application 3"),
        Some(FireteamNotice::Prompt(
            FireteamPromptKind::Application(3),
            20.0
        ))
    );
    assert_eq!(
        n("invitation -3"),
        Some(FireteamNotice::Status(
            "Your invitation was accepted".into(),
            10.0
        ))
    );
    assert_eq!(
        n("application -2"),
        Some(FireteamNotice::Status(
            "Your application failed".into(),
            10.0
        ))
    );
    assert_eq!(
        n("aftc -1"),
        Some(FireteamNotice::Prompt(FireteamPromptKind::AutoCreate, 20.0))
    );
    assert_eq!(
        n("aft -2"),
        Some(FireteamNotice::Status("Response Sent".into(), 10.0))
    );
    assert_eq!(n("aftj 3"), None);
    assert_eq!(n("cp hello"), None);
    let (s, _) = state_with_fireteam();
    assert!(prompt_text(FireteamPromptKind::Invitation(5), &s).contains("Alice"));
}

#[test]
fn name_truncation_and_alignment_keep_colors() {
    assert_eq!(truncate_visible("^1Al^2ice", 3), "^1Al^2i");
    assert_eq!(truncate_visible("Bob", 0), "Bob");
    assert_eq!(align_name("Bob", 5, 1), "  Bob");
    assert_eq!(align_name("Bob", 5, 0), "Bob^7  ");
    assert_eq!(align_name("Bobby", 3, 0), "Bobby");
}

#[test]
fn sprite_colors_parse_like_q_parsecolor() {
    assert_eq!(parse_color("Green"), Some([0, 255, 0, 255]));
    assert_eq!(parse_color("0xff8000"), Some([255, 128, 0, 255]));
    assert_eq!(parse_color("0xff800080"), Some([255, 128, 0, 128]));
    assert_eq!(parse_color("1 0.5 0"), Some([255, 128, 0, 255]));
    assert_eq!(parse_color("255 128 0 64"), Some([255, 128, 0, 64]));
    assert_eq!(parse_color("nope"), None);
    assert_eq!(status_color(0), egui_colors::ACCENT_CRIMSON);
    assert_eq!(status_color(100), egui::Color32::WHITE);
}

#[test]
fn viewport_to_egui_pos_accounts_for_zoom_and_hidpi() {
    // 1080p @ 1x DPI, zoom 1.0 -> identity.
    let p = viewport_to_egui_pos(Vec2::new(960.0, 540.0), 1.0, 1.0);
    assert!((p.x - 960.0).abs() < 1e-4 && (p.y - 540.0).abs() < 1e-4);

    // 1440p @ 1x DPI, auto_ui_scale zoom 1.35 -> divides logical viewport by 1.35.
    let p = viewport_to_egui_pos(Vec2::new(1350.0, 675.0), 1.0, 1.35);
    assert!((p.x - 1000.0).abs() < 1e-3 && (p.y - 500.0).abs() < 1e-3);

    // 4K @ 2x OS DPI (logical 1920x1080), zoom 1.0 -> pixels_per_point = 2.0, ratio = 1.0.
    let p = viewport_to_egui_pos(Vec2::new(960.0, 540.0), 2.0, 2.0);
    assert!((p.x - 960.0).abs() < 1e-4 && (p.y - 540.0).abs() < 1e-4);

    // 4K @ 1.5x OS DPI (logical 2560x1440), zoom 1.35 -> pixels_per_point = 2.025.
    let p = viewport_to_egui_pos(Vec2::new(1350.0, 675.0), 1.5, 1.5 * 1.35);
    assert!((p.x - 1000.0).abs() < 1e-3 && (p.y - 500.0).abs() < 1e-3);

    // Degenerate scale inputs fall back safely without NaN/Inf.
    let p = viewport_to_egui_pos(Vec2::new(100.0, 200.0), 1.0, 0.0);
    assert_eq!(p, egui::pos2(100.0, 200.0));
}

#[test]
fn fireteam_sprite_z_offset_tracks_stance_and_death() {
    assert_eq!(fireteam_sprite_z_offset(0, 0), 56.0);
    assert_eq!(fireteam_sprite_z_offset(0, 1), 38.0);
    assert_eq!(fireteam_sprite_z_offset(EF_DEAD, 0), 16.0);
    assert_eq!(fireteam_sprite_z_offset(EF_DEAD, 1), 16.0);
}

#[test]
fn fireteam_honors_hud_scale_and_layout_edits() {
    let mut reg = etgold_cvar::CvarRegistry::new();
    let _ = reg.register_f32("cg_hudScale", 0.8, CvarFlags::ARCHIVE);
    assert!((fireteam_hud_scale(&reg, None) - 0.8).abs() < 1e-4);

    let mut layout = HudLayout::default();
    assert!(layout.place("fireteam", FIRETEAM_RECT).is_some());
    let active = layout.active;
    if let Some(comp) = layout.huds[active].components.get_mut("fireteam") {
        comp.rect = VRect::new(40.0, 50.0, 280.0, 90.0);
    }
    let placed = layout.place("fireteam", FIRETEAM_RECT).unwrap();
    assert!((placed.rect.x - 40.0).abs() < 1e-3);
    assert!((placed.rect.y - 50.0).abs() < 1e-3);
    if let Some(comp) = layout.huds[active].components.get_mut("fireteam") {
        comp.visible = false;
    }
    assert!(layout.place("fireteam", FIRETEAM_RECT).is_none());
}

#[test]
fn fireteam_table_parses_once_per_change() {
    let (mut s, mut table) = state_with_fireteam();
    // Stale until refreshed: decoded on the fly, nothing cached yet.
    assert!(matches!(table.fireteams(&s), Cow::Owned(_)));
    table.refresh(&s);
    assert_eq!(table.parse_count(), 1);
    for _ in 0..3 {
        table.refresh(&s);
        assert!(matches!(table.fireteams(&s), Cow::Borrowed(_)));
    }
    assert_eq!(table.parse_count(), 1, "unchanged slots are not re-parsed");

    // Re-sent identical configstring: still cached.
    table.set_configstring(CS_FIRETEAMS, FT_CS);
    table.refresh(&s);
    assert_eq!(table.parse_count(), 1);

    // A changed slot re-parses exactly once.
    table.set_configstring(CS_FIRETEAMS, "\\id\\0\\l\\7\\p\\1\\c\\00000000000000a4");
    table.refresh(&s);
    table.refresh(&s);
    assert_eq!(table.parse_count(), 2);
    assert!(table.fireteams(&s)[&0].private);

    // The leader switching team renames the fireteam: the cache is invalidated.
    s.apply_configstring(CS_PLAYERS + 7, "n\\Bob\\t\\1\\c\\1");
    assert!(matches!(table.fireteams(&s), Cow::Owned(_)));
    table.refresh(&s);
    assert_eq!(table.parse_count(), 3);
    assert_eq!(table.fireteams(&s)[&0].name, "Anton");

    // Without tracked slots the cgame table is borrowed as-is.
    let empty = FireteamTable::default();
    assert!(matches!(empty.fireteams(&s), Cow::Borrowed(_)));
}

#[test]
fn rows_signature_tracks_visible_inputs() {
    let (mut s, table) = state_with_fireteam();
    let fts = table.fireteams(&s).into_owned();
    let none = BTreeSet::new();
    let base = rows_signature(&s, &fts, 3, 0, &none, Some(55));
    assert_eq!(base, rows_signature(&s, &fts, 3, 0, &none, Some(55)));
    assert_ne!(base, rows_signature(&s, &fts, 3, 0, &none, Some(54)));
    assert_ne!(base, rows_signature(&s, &fts, 1, 0, &none, Some(55)));
    let picked = BTreeSet::from([5]);
    assert_ne!(base, rows_signature(&s, &fts, 3, 0, &picked, Some(55)));
    s.apply_server_command(
        "tinfo 1 5 3000 3000 0 80 0 40",
        &mut etgold_cgame::CGameOutput::new(),
    );
    assert_ne!(base, rows_signature(&s, &fts, 3, 0, &none, Some(55)));
}

#[test]
fn fireteam_rally_status_formatting_and_leader_deploy_action() {
    use etgold_cgame::territory::{CS_TERRITORY_META, FireteamRallyStatus};

    let active = FireteamRallyStatus {
        active: true,
        remaining_spawns: 9,
        max_spawns: 12,
        time_left_secs: 84,
        cooldown_secs: 0,
        enemy_blocked: false,
    };
    assert_eq!(
        format_rally_status_row(Some(active), false),
        Some((
            "RALLY: 9/12 · 1:24".to_owned(),
            egui_colors::ACCENT_COMPATIBLE
        ))
    );

    let blocked = FireteamRallyStatus {
        enemy_blocked: true,
        ..active
    };
    assert_eq!(
        format_rally_status_row(Some(blocked), false),
        Some(("RALLY BLOCKED".to_owned(), egui_colors::ACCENT_GOLD))
    );

    let cooldown = FireteamRallyStatus {
        active: false,
        remaining_spawns: 0,
        max_spawns: 12,
        time_left_secs: 0,
        cooldown_secs: 32,
        enemy_blocked: false,
    };
    assert_eq!(
        format_rally_status_row(Some(cooldown), false),
        Some(("RALLY CD 0:32".to_owned(), egui_colors::TEXT_MUTED))
    );
    assert_eq!(
        format_rally_status_row(None, true),
        Some(("RALLY: ACTIVE".to_owned(), egui_colors::ACCENT_COMPATIBLE))
    );
    assert_eq!(format_rally_status_row(None, false), None);

    // Leader sees `R. Deploy rally point` in `mp_fireteamadmin` when Territory is active.
    let (mut s, table) = state_with_fireteam();
    s.local_client_num = 7;
    let ter = &mut s.territory;
    assert!(ter.apply_configstring(
        CS_TERRITORY_META,
        "v=1;m=0;rc=1;lc=0;at=0;lt=0;as=0;ls=0;af=-1;w=0;wh=0:0",
        1000,
    ));
    let fts = table.fireteams(&s).into_owned();
    let menus = fireteam_admin_menus(&s, &fts, false).unwrap();
    let admin = menus.iter().find(|m| m.name == FT_ADMIN_MENU).unwrap();
    let rally_item = admin
        .items
        .iter()
        .find(|i| i.key == "r")
        .expect("leader rally deploy item");
    assert_eq!(rally_item.text, "R. Deploy rally point");
    assert_eq!(rally_item.actions[0], QmAction::Exec("rally".into()));
}

#[test]
fn native_fireteam_hud_helpers_match_style_and_geometry() {
    use etgold_cgame::territory::FireteamRallyStatus;

    assert_eq!(status_bevy_color(0), crate::ui::theme::ACCENT_CRIMSON);
    assert_eq!(status_bevy_color(25), Color::srgb_u8(0xe8, 0x9a, 0x2a));
    assert_eq!(status_bevy_color(60), crate::ui::theme::ACCENT_GOLD);
    assert_eq!(status_bevy_color(100), Color::WHITE);

    let active = FireteamRallyStatus {
        active: true,
        remaining_spawns: 4,
        max_spawns: 8,
        time_left_secs: 65,
        cooldown_secs: 0,
        enemy_blocked: false,
    };
    let (label, color) = format_rally_status_bevy(Some(active), false).unwrap();
    assert_eq!(label, "RALLY: 4/8 · 1:05");
    assert_eq!(color, Color::srgb_u8(0x4e, 0xa6, 0x4e));

    let vs = crate::ui::virtual_screen::VirtualScreen::new(1920.0, 1080.0, 1.0);
    let anchor = crate::ui::hud::HudAnchor::auto(FIRETEAM_RECT);
    let (x, y, max_w, ts) = fireteam_overlay_geometry(anchor, &vs);
    assert!(x >= 0.0 && y >= 0.0 && max_w >= 120.0);
    assert!((0.6..=2.0).contains(&ts));

    let diamond = procedural_fireteam_diamond_image();
    assert_eq!(diamond.width(), 32);
    assert_eq!(diamond.height(), 32);
    let bytes = diamond.data.as_ref().expect("diamond image bytes");
    let center_idx = (16 * 32 + 16) * 4;
    assert!(bytes[center_idx + 3] > 200);
    assert_eq!(bytes[3], 0);
}
