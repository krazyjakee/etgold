use std::collections::BTreeMap;

use bevy::prelude::*;
use bevy_egui::egui;
use etgold_cgame::{
    CGameOutput, CGameState, CS_PLAYERS, FireteamInfo, Team as CgTeam, TerritoryPreset,
};
use etgold_cvar::CmdArgs;

use super::draw::render_scoreboard_window;
use super::*;
use crate::bridge::ClientGameSession;
use crate::cmd::{ForwardToServerCommand, LocalCommandEvent};
use crate::ui::limbo::fit_image_size;
use crate::ui::state::{PlayerClass, ScoreboardViewModel};
use crate::ui::theme::egui_colors;

#[test]
fn score_rows_use_full_sc0_fields() {
    let mut s = CGameState::new();
    s.local_client_num = 1;
    s.apply_configstring(CS_PLAYERS + 1, "n\\Me\\t\\2\\c\\1\\r\\3");
    s.apply_configstring(CS_PLAYERS + 4, "n\\Bot\\t\\2\\c\\0");
    s.apply_configstring(CS_PLAYERS + 6, "n\\Enemy\\t\\1\\c\\2");
    // sc0 <axis> <allies> <n> (client score ping time powerups flags lives)*
    s.apply_server_command(
        "sc0 2 5 3 6 30 80 12 0 0 -1 1 120 45 20 0 1 3 4 10 0 5 0 2 -2",
        &mut CGameOutput::new(),
    );
    let mut fts = BTreeMap::new();
    fts.insert(
        0,
        FireteamInfo {
            id: 0,
            name: "Able".into(),
            team: CgTeam::Allies,
            leader_client_num: 1,
            members: vec![1, 4],
            private: false,
        },
    );
    let rows = build_score_rows(&s, &fts);
    assert_eq!(rows.len(), 3);
    let me = rows.iter().find(|r| r.client == 1).unwrap();
    assert_eq!(
        (me.xp, me.time_min, me.lives, me.ready),
        (120, 20, Some(3), true)
    );
    assert_eq!(me.fireteam, Some('A'));
    let bot = rows.iter().find(|r| r.client == 4).unwrap();
    assert_eq!(bot.ping, "BOT");
    assert!(bot.dead);
    assert_eq!(bot.lives, None);
    let enemy = rows.iter().find(|r| r.client == 6).unwrap();
    assert_eq!(enemy.fireteam, None);
    assert_eq!(enemy.ping, "80");
    assert_eq!(rank_short(CgTeam::Allies, 1), "PFC");
}

#[test]
fn held_scores_request_score_at_most_every_two_seconds() {
    let mut t = ScoreRequestTimer::default();
    assert!(!t.poll(0.0), "nothing is sent until +scores");
    assert!(t.press(10.0), "the first press asks at once");
    assert!(!t.poll(10.5));
    assert!(!t.poll(12.0));
    assert!(t.poll(12.1), "re-sent while held");
    t.release();
    assert!(!t.poll(20.0), "released: no polling");
    // A quick re-press within 2 s shows the cached scores without asking again.
    assert!(t.press(20.0));
    t.release();
    assert!(!t.press(21.0));
    t.release();
    assert!(t.press(22.5));
}

#[test]
fn plus_scores_sends_score_only_while_connected() {
    #[derive(Resource, Default)]
    struct Sent(Vec<String>);

    fn collect(mut reader: MessageReader<ForwardToServerCommand>, mut out: ResMut<Sent>) {
        out.0.extend(reader.read().map(|c| c.0.clone()));
    }

    let mut app = App::new();
    app.init_resource::<Time<Real>>()
        .init_resource::<ClientGameSession>()
        .init_resource::<Sent>()
        .add_message::<LocalCommandEvent>()
        .add_message::<ForwardToServerCommand>()
        .add_systems(Update, (request_scores_system, collect).chain());
    let press = LocalCommandEvent(CmdArgs::tokenize("+scores \"TAB\""));
    app.world_mut().write_message(press);
    app.update();
    // No live `NetClient`: nothing goes out.
    assert!(app.world().resource::<Sent>().0.is_empty());
}

#[test]
fn scoreboard_flag_preserves_2_to_1_natural_aspect_ratio() {
    // Stock `gfx/limbo/flag_axis` / `flag_allied` are 2:1 (e.g. 256x128 or 128x64).
    let flag = fit_image_size(egui::vec2(256.0, 128.0), egui::vec2(48.0, 24.0));
    assert!((flag.x - 48.0).abs() < 1e-3);
    assert!((flag.y - 24.0).abs() < 1e-3);
    assert!((flag.x / flag.y - 2.0).abs() < 1e-3);

    // Even inside a square max box, a 2:1 flag keeps its 2:1 ratio instead of squashing.
    let flag_in_sq = fit_image_size(egui::vec2(128.0, 64.0), egui::vec2(28.0, 28.0));
    assert!((flag_in_sq.x / flag_in_sq.y - 2.0).abs() < 1e-3);
    assert!((flag_in_sq.x - 28.0).abs() < 1e-3);
    assert!((flag_in_sq.y - 14.0).abs() < 1e-3);

    // 1:1 class/rank icons stay 1:1.
    let cls = fit_image_size(egui::vec2(64.0, 64.0), egui::vec2(16.0, 16.0));
    assert_eq!(cls, egui::vec2(16.0, 16.0));
}

#[test]
fn live_header_shows_campaign_and_stopwatch_round() {
    let mut state = CGameState::default();
    state.match_info.gametype = 4;
    let (campaign, gametype) = live_header(
        &state,
        "\\g_currentCampaign\\cmpgn_northafrica\\g_currentCampaignMap\\1",
    );
    assert_eq!(campaign, "Campaign cmpgn_northafrica (Map 2)");
    assert_eq!(gametype, "Campaign");

    state.match_info.gametype = 3;
    state.match_info.defender_team = CgTeam::Axis;
    let (campaign, gametype) = live_header(&state, "\\g_currentRound\\1");
    assert!(campaign.is_empty());
    assert_eq!(gametype, "Stopwatch - Round 2/2 - Axis defending");
}

#[test]
fn score_rows_include_skill_rating_only_when_enabled() {
    let mut s = CGameState::new();
    let mut out = CGameOutput::new();
    s.apply_configstring(CS_PLAYERS + 2, r"\n\AxisAce\t\1\c\0");
    s.apply_configstring(CS_PLAYERS + 5, r"\n\AlliesMed\t\2\c\1");

    // Vanilla / `R == 0`: `sra` is ignored and rows carry no rating.
    s.apply_server_command("sra 54.0 46.0 24.5 19.25", &mut out);
    s.apply_server_command("sc0 1 0 2 2 100 30 10 0 0 -1 5 80 40 9 0 0 -1", &mut out);
    let rows = build_score_rows(&s, &BTreeMap::new());
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r.rating.is_none()));

    // Enable `R = 2` via `CS_MODINFO`: ratings map in `sc0` sorted order.
    s.apply_server_command(r"cs 40 \R\2\M\0.535", &mut out);
    s.apply_server_command("sra 54.0 46.0 24.5 19.25", &mut out);
    s.apply_server_command("sc0 1 0 2 2 100 30 10 0 0 -1 5 80 40 9 0 0 -1", &mut out);
    let rows = build_score_rows(&s, &BTreeMap::new());
    let axis = rows.iter().find(|r| r.client == 2).unwrap();
    let allies = rows.iter().find(|r| r.client == 5).unwrap();
    assert_eq!(axis.rating, Some(24.5));
    assert_eq!(allies.rating, Some(19.25));
}

#[test]
fn skill_rating_and_map_bias_formatting_matches_etlegacy() {
    assert_eq!(format_skill_rating(Some(23.456)), "23.46");
    assert_eq!(format_skill_rating(Some(-0.001)), "0.00");
    assert_eq!(format_skill_rating(Some(-3.5)), "-3.50");
    assert_eq!(format_skill_rating(Some(f32::NAN)), "-");
    assert_eq!(format_skill_rating(None), "-");

    let (axis_txt, axis_col) = format_scoreboard_map_bias(0.54, CgTeam::Axis);
    assert_eq!(axis_txt, "+4.0%");
    assert_eq!(axis_col, egui_colors::ACCENT_COMPATIBLE);

    let (allies_txt, allies_col) = format_scoreboard_map_bias(0.54, CgTeam::Allies);
    assert_eq!(allies_txt, "-4.0%");
    assert_eq!(allies_col, egui_colors::ACCENT_CRIMSON);

    let (even_txt, even_col) = format_scoreboard_map_bias(0.50, CgTeam::Axis);
    assert_eq!(even_txt, "0.0%");
    assert_eq!(even_col, egui_colors::ACCENT_GOLD);
}

#[test]
fn scoreboard_cache_reuses_rows_and_awards_until_inputs_change() {
    let mut s = CGameState::new();
    let mut out = CGameOutput::new();
    s.local_client_num = 1;
    s.apply_configstring(CS_PLAYERS + 1, r"\n\^2Hero\t\2\c\1");
    s.apply_configstring(CS_PLAYERS + 2, r"\n\^1Foe\t\1\c\0");
    s.apply_server_command("sc0 0 1 2 1 120 45 10 0 0 -1 2 80 60 10 0 0 -1", &mut out);
    let fts = BTreeMap::new();
    let mut cache = ScoreboardCache::default();

    cache.refresh_live_rows(&s, &fts);
    assert_eq!(cache.rows_rebuilds, 1);
    assert_eq!(cache.rows.len(), 2);

    // Unchanged inputs hit the cache without rebuilding.
    cache.refresh_live_rows(&s, &fts);
    assert_eq!(cache.rows_rebuilds, 1);

    // Score update invalidates the row cache.
    s.apply_server_command("sc0 0 2 2 1 150 40 11 0 0 -1 2 80 60 11 0 0 -1", &mut out);
    cache.refresh_live_rows(&s, &fts);
    assert_eq!(cache.rows_rebuilds, 2);
    assert_eq!(cache.rows.iter().find(|r| r.client == 1).unwrap().xp, 150);

    // Endgame awards cache hits while configstring + player names are unchanged.
    let endgame_v1 = "1 20 2 -1 0 0";
    cache.refresh_awards(endgame_v1, &s);
    assert_eq!(cache.awards_rebuilds, 1);
    assert_eq!(cache.awards.len(), 1);
    assert_eq!(cache.awards[0].1, "^2Hero");

    cache.refresh_awards(endgame_v1, &s);
    assert_eq!(cache.awards_rebuilds, 1);

    // New endgame configstring invalidates awards cache.
    let endgame_v2 = "2 35 1 -1 0 0";
    cache.refresh_awards(endgame_v2, &s);
    assert_eq!(cache.awards_rebuilds, 2);
    assert_eq!(cache.awards[0].1, "^1Foe");

    // Player rename invalidates awards cache even if raw endgame text is unchanged.
    s.apply_configstring(CS_PLAYERS + 2, r"\n\^1RenamedFoe\t\1\c\0");
    cache.refresh_awards(endgame_v2, &s);
    assert_eq!(cache.awards_rebuilds, 3);
    assert_eq!(cache.awards[0].1, "^1RenamedFoe");
}

#[test]
fn scoreboard_cache_partitions_128_players_and_renders_virtualized_rows() {
    let mut sb = ScoreboardViewModel {
        server_name: "^3Large Scale Test".to_owned(),
        map_name: "ironvalley".to_owned(),
        gametype: "Territory".to_owned(),
        ..Default::default()
    };
    for i in 0..64 {
        sb.axis_players.push(crate::ui::state::ScoreboardPlayer {
            name: format!("Axis{i}"),
            class: PlayerClass::Soldier,
            xp: 100 + i,
            kills: i,
            deaths: i / 2,
            ping_ms: 40,
            is_bot: false,
            ready: true,
        });
        sb.allies_players.push(crate::ui::state::ScoreboardPlayer {
            name: format!("Allies{i}"),
            class: PlayerClass::Medic,
            xp: 90 + i,
            kills: i / 2,
            deaths: i,
            ping_ms: 80,
            is_bot: false,
            ready: false,
        });
    }
    sb.spectators.push("Spec0".to_owned());

    let mut cache = ScoreboardCache::default();
    cache.refresh_offline_rows(&sb);
    assert_eq!(cache.axis_indices.len(), 64);
    assert_eq!(cache.allies_indices.len(), 64);
    assert_eq!(cache.spectator_indices.len(), 1);
    assert_eq!(cache.axis_avg_ping, 40);
    assert_eq!(cache.allies_avg_ping, 80);

    let ctx = egui::Context::default();
    let icons = SbIcons::default();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        let _ = render_scoreboard_window(
            ui.ctx(),
            &sb,
            ("", "Territory"),
            &cache,
            None,
            (10, 12),
            None,
            None,
            &[],
            &icons,
            0.0,
        );
    });
    output.textures_delta.clear();
    assert!(!output.shapes.is_empty());
}

#[test]
fn scoreboard_territory_formatting_covers_all_presets_and_cutoffs() {
    use etgold_cgame::{TerritoryMapOverlay, TerritoryRegionView};
    use glam::Vec3;

    let mk_region = |index: usize, name: &str, owner: CgTeam, hq: Option<CgTeam>, cut: bool| {
        TerritoryRegionView {
            index,
            id: format!("r{index}"),
            name: name.to_owned(),
            owner,
            capturing_team: owner,
            progress_pct: 100,
            is_hq_team: hq,
            cut_off: cut,
            contested: false,
            has_forward_spawn: false,
            has_rally_point: false,
            attackable_by_axis: false,
            attackable_by_allies: false,
            center: Vec3::ZERO,
            half_extents_xy: [400.0, 400.0],
            points_axis: u8::from(owner == CgTeam::Axis),
            points_allies: u8::from(owner == CgTeam::Allies),
            points_total: 1,
            inactive: false,
        }
    };

    let base_regions = vec![
        mk_region(0, "Axis HQ", CgTeam::Axis, Some(CgTeam::Axis), false),
        mk_region(1, "Depot", CgTeam::Axis, None, true),
        mk_region(2, "Bridge", CgTeam::Axis, None, false),
        mk_region(3, "Town", CgTeam::Allies, None, false),
        mk_region(4, "Allies HQ", CgTeam::Allies, Some(CgTeam::Allies), false),
    ];

    // Territory preset
    let ter = TerritoryMapOverlay {
        mode: TerritoryPreset::Territory,
        regions: base_regions.clone(),
        axis_score: 45,
        allies_score: 20,
        ..Default::default()
    };
    let ter_info = scoreboard_territory_info(ter.as_overlay_ref(), CgTeam::Axis);
    assert_eq!(ter_info.axis_sectors, 2);
    assert_eq!(ter_info.allies_sectors, 1);
    assert_eq!(ter_info.total_sectors, 3);
    assert_eq!(ter_info.cut_off_note.as_deref(), Some("CUT OFF: Depot"));
    assert_eq!(
        format_scoreboard_banner_territory(&ter_info),
        "SECTORS: 2–1 / 3"
    );
    assert_eq!(
        format_scoreboard_team_territory(&ter_info, CgTeam::Axis),
        "SECTORS: 2/3"
    );

    // Allies viewer does not see Axis cut-off note.
    let allies_info = scoreboard_territory_info(ter.as_overlay_ref(), CgTeam::Allies);
    assert_eq!(allies_info.cut_off_note, None);

    // Frontline preset
    let fl = TerritoryMapOverlay {
        mode: TerritoryPreset::Frontline,
        regions: base_regions.clone(),
        axis_score: 60,
        allies_score: 30,
        ..Default::default()
    };
    let fl_info = scoreboard_territory_info(fl.as_overlay_ref(), CgTeam::Spectator);
    assert_eq!(fl_info.mode, TerritoryPreset::Frontline);
    assert_eq!(fl_info.cut_off_note.as_deref(), Some("CUT OFF: Depot"));
    assert_eq!(
        format_scoreboard_banner_territory(&fl_info),
        "SECTORS: 2–1 / 3"
    );

    // Conquest preset
    let conq = TerritoryMapOverlay {
        mode: TerritoryPreset::Conquest,
        regions: base_regions,
        axis_tickets: 310,
        allies_tickets: 245,
        axis_score: 120,
        allies_score: 95,
        ..Default::default()
    };
    let conq_info = scoreboard_territory_info(conq.as_overlay_ref(), CgTeam::Axis);
    assert_eq!(
        format_scoreboard_banner_territory(&conq_info),
        "SECTORS: 2–1 / 3  •  TICKETS: 310–245"
    );
    assert_eq!(
        format_scoreboard_team_territory(&conq_info, CgTeam::Allies),
        "SECTORS: 1/3  •  TKT: 245"
    );
}

#[test]
fn scoreboard_scroll_state_handles_wheel_keys_clamp_and_reset() {
    use bevy::input::mouse::{AccumulatedMouseScroll, MouseScrollUnit};
    use bevy::prelude::{ButtonInput, KeyCode, Vec2};

    use super::draw::ScoreboardScrollState;

    let mut scroll = ScoreboardScrollState::default();
    let max_offset = 600.0;

    // Wheel down (`delta.y < 0`) scrolls downward (+offset_y).
    let wheel_down = AccumulatedMouseScroll {
        unit: MouseScrollUnit::Line,
        delta: Vec2::new(0.0, -2.0),
    };
    assert!(scroll.apply_input(Some(&wheel_down), None, max_offset));
    assert!(scroll.offset_y > 0.0);

    // Wheel up (`delta.y > 0`) scrolls back toward top and clamps at 0.
    let wheel_up = AccumulatedMouseScroll {
        unit: MouseScrollUnit::Line,
        delta: Vec2::new(0.0, 10.0),
    };
    assert!(scroll.apply_input(Some(&wheel_up), None, max_offset));
    assert_eq!(scroll.offset_y, 0.0);

    // PageDown / End / Home keyboard navigation.
    let mut keys = ButtonInput::<KeyCode>::default();
    keys.press(KeyCode::PageDown);
    assert!(scroll.apply_input(None, Some(&keys), max_offset));
    assert!(scroll.offset_y > 0.0);

    keys.clear();
    keys.press(KeyCode::End);
    assert!(scroll.apply_input(None, Some(&keys), max_offset));
    assert_eq!(scroll.offset_y, max_offset);

    keys.clear();
    keys.press(KeyCode::Home);
    assert!(scroll.apply_input(None, Some(&keys), max_offset));
    assert_eq!(scroll.offset_y, 0.0);

    // Closing resets offset for the next Tab hold.
    scroll.offset_y = 250.0;
    scroll.reset();
    assert_eq!(scroll.offset_y, 0.0);
}
