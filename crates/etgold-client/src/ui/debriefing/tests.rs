use etgold_cgame::CS_PLAYERS;

use super::*;

fn tok(s: &str) -> CmdArgs {
    CmdArgs::tokenize(s)
}

#[test]
fn endgame_awards_parse_and_select_winners() {
    let mut state = CGameState::new();
    state.apply_configstring(CS_PLAYERS + 3, "n\\^1Bob\\t\\1\\c\\0");
    state.apply_configstring(CS_PLAYERS + 4, "n\\Alice\\t\\2\\c\\1");
    // 21 triples: non-rating build.
    let mut cs = String::from("3 5 1 4 1234 2 3 0 1 4 42 2");
    for _ in 4..21 {
        cs.push_str(" -1 0 0");
    }
    let awards = parse_endgame_awards(&cs);
    assert_eq!(awards.len(), 21);
    assert_eq!(awards[0].title, "Highest Ranking Officer");
    assert_eq!(awards[1].title, "Highest Experience Points");
    assert_eq!(awards[3].title, "Highest Fragger");
    let rows = select_awards(&awards, &state);
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].winner, "^1Bob");
    assert_eq!(rows[0].detail, "(5)");
    assert_eq!(rows[1].detail, "(1234)");
    assert_eq!(rows[2].detail, "", "zero value shows no detail");
    assert_eq!(rows[3].title, "Highest Fragger");
    assert_eq!(rows[3].team, CgTeam::Allies);
    // Rating build: 22 triples, fractional values.
    let mut cs = String::from("3 5 1 4 23.456 2");
    for _ in 2..22 {
        cs.push_str(" -1 0 0");
    }
    let awards = parse_endgame_awards(&cs);
    assert_eq!(awards[1].title, "Highest Skill Rating");
    assert_eq!(select_awards(&awards, &state)[1].detail, "(23.46)");
}

#[test]
fn debriefing_stat_commands_parse() {
    let acc = parse_imwa(&tok("imwa 25.5 10 0 0 33.3 50"));
    assert_eq!(
        acc,
        vec![(0, (25.5, 10.0)), (1, (0.0, 0.0)), (2, (33.3, 50.0))]
    );
    let t = parse_impt(&tok("impt 100 0 95 0 200 180"));
    assert_eq!(t, vec![(0, (100, 0, 95)), (1, (0, 200, 180))]);
    let kd = parse_impkd(&tok("impkd1 5 1 3 2 0 0 0 9 0 8 1 1 1 0"), true);
    assert_eq!(
        kd[0].0, 2,
        "second half starts after the first half's count"
    );
    assert_eq!(kd[0].1.kills, 5);
    assert_eq!(kd[1].1.deaths, 8);
    let mut line = String::from("imws 4 3 10 2");
    for w in 0..WEAPON_STATS_INFO.len() {
        line.push_str(if w == 4 { " 100 25 3" } else { " 0 0 0" });
    }
    let ws = parse_imws(&tok(&line));
    assert_eq!(ws.hit_regions, [4, 3, 10, 2]);
    assert_eq!(ws.weapons, vec![(4, 100, 25, 3)]);
}

#[test]
fn map_vote_lists_tally_and_command() {
    let (multi, maps) = parse_immaplist(&tok("immaplist 0 oasis 3 2 5 goldrush 7 0 1"), false);
    assert!(!multi);
    assert_eq!(maps.len(), 2);
    assert_eq!(maps[1].bsp, "goldrush");
    assert_eq!(maps[1].id, 7);
    let (_, rated) = parse_immaplist(&tok("immaplist 1 oasis 3 2 5 0.5"), true);
    assert_eq!(rated.len(), 1);
    let (voters, players, votes) = parse_imvotetally(&tok("imvotetally 3 8 2 1 2"));
    assert_eq!((voters, players, votes), (3, 8, vec![1, 2]));
    assert_eq!(mapvote_command(false, &[7]), Some("mapvote 7".into()));
    assert_eq!(
        mapvote_command(true, &[7, 3]),
        Some("mapvote 7 3 -1".into())
    );
    assert_eq!(mapvote_command(true, &[]), None);
}

#[test]
fn info_requests_follow_cg_debriefing_order() {
    let mut db = DebriefingState {
        selected_client: 2,
        ..Default::default()
    };
    assert_eq!(
        db.next_info_request(GT_WOLF_MAPVOTE).as_deref(),
        Some("immaplist")
    );
    assert_eq!(db.next_info_request(2).as_deref(), Some("impt"));
    db.apply_server_command(&tok("impt 1 2 3"));
    db.apply_server_command(&tok("impkd0 1 2 3 4 5 6 7"));
    assert_eq!(db.next_info_request(2).as_deref(), Some("impkd"));
    db.apply_server_command(&tok("impkd1 1 2 3 4 5 6 7"));
    db.apply_server_command(&tok("imwa 10 5"));
    assert_eq!(db.next_info_request(2).as_deref(), Some("imws 2"));
    db.apply_server_command(&tok("imws 0 0 0 0"));
    // The debriefing ends with a `score` request, answered by `sc0` / `sc1`.
    assert_eq!(db.next_info_request(2).as_deref(), Some("score"));
    db.apply_server_command(&tok("sc0 1 0 0"));
    assert_eq!(
        db.next_info_request(2).as_deref(),
        Some("score"),
        "scores from before the intermission do not count"
    );
    db.intermission = true;
    db.apply_server_command(&tok("sc0 1 0 0"));
    // Then the selected player's skill XP (`sgstats` -> `gstats`).
    assert_eq!(db.next_info_request(2).as_deref(), Some("sgstats 2"));
    db.apply_server_command(&tok("gstats 2 1 0 0"));
    assert_eq!(db.next_info_request(2), None);
    db.apply_server_command(&tok("cs 37 1 2 3"));
    assert_eq!(db.endgame, "1 2 3");
    db.apply_server_command(&tok(
        r"cs 21 \gamestate\3\g_currentCampaign\cmpgn_northafrica\g_currentCampaignMap\1",
    ));
    assert_eq!(
        db.campaign_progress(),
        ("cmpgn_northafrica".to_owned(), 1),
        "campaign progress comes from CS_WOLFINFO"
    );
}

#[test]
fn closed_debriefing_reopens_on_scores_or_limbo_during_intermission() {
    let mut app = App::new();
    app.init_resource::<DebriefingState>()
        .add_message::<LocalCommandEvent>()
        .add_systems(Update, reopen_debriefing_system);
    let send = |app: &mut App, cmd: &str| {
        app.world_mut()
            .write_message(LocalCommandEvent(CmdArgs::tokenize(cmd)));
        app.update();
        app.world().resource::<DebriefingState>().show
    };
    // Outside intermission nothing opens.
    assert!(!send(&mut app, "+scores \"TAB\""));
    app.world_mut()
        .resource_mut::<DebriefingState>()
        .intermission = true;
    assert!(send(&mut app, "+scores \"TAB\""));
    app.world_mut().resource_mut::<DebriefingState>().show = false;
    assert!(send(&mut app, "openlimbomenu"));
}

#[test]
fn campaign_script_and_map_results() {
    let text = r#"
// stock campaigns
{
name "Central Europe"
shortname "cmpgn_centraleurope"
description "x"
maps "fueldump;radar;railgun"
maptc 357 251
type "wolfmp"
}
/* second */
{
name "North Africa"
shortname "cmpgn_northafrica"
maps "oasis;battery;goldrush"
maptc 0 0
}
"#;
    let def = parse_campaign(text, "CMPGN_NORTHAFRICA").expect("found");
    assert_eq!(def.name, "North Africa");
    assert_eq!(def.maps, vec!["oasis", "battery", "goldrush"]);
    assert_eq!(
        parse_campaign(text, "cmpgn_centraleurope").map(|d| d.maps.len()),
        Some(3)
    );
    assert_eq!(parse_campaign(text, "missing"), None);

    let mut state = CGameState::new();
    // `CS_ROUNDSCORES1` (Axis won map 0), `CS_ROUNDSCORES2` (Allies won map 1).
    state.apply_configstring(etgold_cgame::objectives::CS_ROUNDSCORES1, "1");
    state.apply_configstring(etgold_cgame::objectives::CS_ROUNDSCORES2, "2");
    let campaign = CampaignInfo {
        shortname: "cmpgn_northafrica".into(),
        name: def.name,
        maps: def
            .maps
            .iter()
            .map(|m| (m.clone(), m.to_ascii_uppercase()))
            .collect(),
    };
    let rows = campaign_map_rows(&campaign, 1, &state);
    assert_eq!(
        rows,
        vec![
            ("OASIS".to_owned(), Some("AXIS WIN!")),
            ("BATTERY".to_owned(), Some("ALLIES WIN!")),
            ("GOLDRUSH".to_owned(), None),
        ],
        "maps after g_currentCampaignMap have no result yet"
    );
}

#[test]
fn locate_campaign_reads_scripts_with_latin1_bytes() {
    let root = std::env::temp_dir().join(format!("etgold_db_campaign_{}", std::process::id()));
    let scripts = root.join("etmain").join("scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(
        scripts.join("na.campaign"),
        concat!(
            "{\n name \"North Africa\"\n shortname \"cmpgn_na\"\n",
            " maps \"oasis;radar;battery\"\n}\n",
        ),
    )
    .unwrap();
    // Stock `oasis.arena` has a Windows-1252 apostrophe (0x92) and `radar.arena` has
    // 0xFC (`ü`).
    let mut arena =
        b"{\n map \"oasis\"\n longname \"Siwa Oasis\"\n alliedwintext \"High Command".to_vec();
    arena.extend_from_slice(b"\x92s\"\n}\n");
    std::fs::write(scripts.join("oasis.arena"), arena).unwrap();
    std::fs::write(
        scripts.join("radar.arena"),
        b"{\n map \"radar\"\n longname \"W\xfcrzburg Radar\"\n}\n",
    )
    .unwrap();
    let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&root, &root, "etmain")).unwrap();
    let campaign = locate_campaign(&vfs, "cmpgn_na").expect("campaign");
    assert_eq!(campaign.name, "North Africa");
    assert_eq!(
        campaign.maps,
        vec![
            ("oasis".to_owned(), "Siwa Oasis".to_owned()),
            ("radar".to_owned(), "Würzburg Radar".to_owned()),
            ("battery".to_owned(), "battery".to_owned()),
        ],
        "a missing .arena falls back to the BSP name"
    );
    assert_eq!(locate_campaign(&vfs, "nope"), None);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn team_and_skill_xp_follow_cg_debriefing() {
    let mut state = CGameState::new();
    state.apply_configstring(
        etgold_cgame::objectives::CS_AXIS_MAPS_XP,
        "1 2 3 4 5 6 7 10 0 0 0 0 0 0",
    );
    state.apply_configstring(etgold_cgame::objectives::CS_ALLIED_MAPS_XP, "8 0 0 0 0 0 1");
    // Campaigns sum every map; other gametypes use map 0.
    assert_eq!(
        team_skill_xp(&state, CgTeam::Axis, GT_WOLF_CAMPAIGN),
        [11, 2, 3, 4, 5, 6, 7, 38]
    );
    assert_eq!(
        team_skill_xp(&state, CgTeam::Axis, 2),
        [1, 2, 3, 4, 5, 6, 7, 28]
    );
    assert_eq!(team_skill_xp(&state, CgTeam::Allies, 2)[7], 9);

    // Level 1 (20 XP) with 35 XP: half way to level 2 (50 XP).
    let bar = skill_xp_bar(0, 1, 35, None);
    assert_eq!(bar.next, Some(50));
    assert!((bar.fraction - 0.5).abs() < 1e-6);
    // Top level: full bar, no next threshold.
    let top = skill_xp_bar(4, 4, 999, None);
    assert_eq!((top.next, top.fraction), (None, 1.0));
    // `CS_UPGRADERANGE` thresholds win; a disabled next level (`-1`) ends the bar.
    let mut table = [[20, 50, 90, 140]; SK_NUM_SKILLS];
    table[2] = [10, -1, -1, -1];
    let capped = skill_xp_bar(2, 1, 12, Some(&table));
    assert_eq!((capped.next, capped.fraction), (None, 1.0));
    assert_eq!(skill_xp_bar(1, 0, 5, Some(&table)).next, Some(20));
}

#[test]
fn gstats_fills_skill_xp_and_selection_requests_it() {
    let mut db = DebriefingState {
        legacy_stats: true,
        got_times: true,
        got_kd: true,
        got_acc: true,
        got_ws: true,
        got_score: true,
        ..DebriefingState::default()
    };
    // Nothing else pending: the selected player's skill XP is requested a few times.
    for _ in 0..MAX_GSTATS_REQUESTS {
        let cmd = db.next_info_request(2).expect("sgstats");
        assert_eq!(cmd, "sgstats 0");
        db.note_request(&cmd);
    }
    assert_eq!(db.next_info_request(2), None, "gives up after the retries");
    // `gstats <client> <rounds> <weaponmask=0> <skillmask> <xp...>` (no weapons).
    db.apply_server_command(&tok("gstats 3 1 0 17 12 30"));
    assert_eq!(db.skill_points.get(&3), Some(&[12, 0, 0, 0, 30, 0, 0]));
    // Selecting a player asks for weapon stats and, when unknown, skill XP.
    assert_eq!(db.select_client(5), vec!["imws 5", "sgstats 5"]);
    assert_eq!(db.select_client(3), vec!["imws 3"]);
    assert!(db.select_client(3).is_empty());
}

#[test]
fn debriefing_chat_sends_on_the_picked_channel_and_keeps_start_skills() {
    let mut db = DebriefingState {
        chat_draft: "  gg  ".to_owned(),
        chat_channel: ChatChannel::Team,
        map_start_skills: Some([1, 0, 0, 0, 0, 0, 0]),
        ..DebriefingState::default()
    };
    let ev = take_debrief_chat(&mut db).expect("text");
    assert_eq!((ev.channel, ev.text.as_str()), (ChatChannel::Team, "gg"));
    assert!(db.chat_draft.is_empty());
    assert!(
        take_debrief_chat(&mut db).is_none(),
        "empty drafts are not sent"
    );
    // A new intermission keeps the map's starting skill levels for promotions.
    db.reset_round(0);
    assert_eq!(db.map_start_skills, Some([1, 0, 0, 0, 0, 0, 0]));
}

#[test]
fn round_outcome_and_gametype_labels_match_stock_et() {
    assert_eq!(gametype_label(2), "OBJECTIVE");
    assert_eq!(gametype_label(3), "STOPWATCH");
    assert_eq!(gametype_label(GT_WOLF_CAMPAIGN), "CAMPAIGN");
    assert_eq!(gametype_label(GT_WOLF_LMS), "LAST MAN STANDING");
    assert_eq!(gametype_label(GT_WOLF_MAPVOTE), "MAP VOTING");

    assert_eq!(
        local_round_outcome(Some(CgTeam::Axis), Some(CgTeam::Axis)).map(|(s, _)| s),
        Some("VICTORY")
    );
    assert_eq!(
        local_round_outcome(Some(CgTeam::Axis), Some(CgTeam::Allies)).map(|(s, _)| s),
        Some("DEFEAT")
    );
    assert_eq!(
        local_round_outcome(Some(CgTeam::Axis), Some(CgTeam::Spectator)),
        None
    );
    assert_eq!(local_round_outcome(None, Some(CgTeam::Axis)), None);
}

#[test]
fn impt_play_time_formats_milliseconds_as_mm_ss() {
    assert_eq!(fmt_time(-500), "0:00");
    assert_eq!(fmt_time(0), "0:00");
    assert_eq!(fmt_time(494_200), "8:14");
    assert_eq!(fmt_time(2_915_550), "48:35");
}

#[test]
fn immaplist_uses_cs_modinfo_skill_rating_and_bounded_history_requests() {
    let mut db = DebriefingState::default();
    // ET:Legacy transmits `g_skillRating` in `CS_MODINFO` (`R`), not `CS_SERVERINFO`.
    db.apply_server_command(&tok(r"cs 40 \X\0\R\2\M\0.500\MV\1\fp\0"));
    db.reset_round(0);
    assert!(
        db.modinfo.contains(r"\R\2"),
        "reset_round must keep CS_MODINFO for the intermission"
    );
    db.apply_server_command(&tok("immaplist 16 oasis 0 2 5 0.512 goldrush 3 4 9 0.487"));
    assert!(db.map_vote.multi);
    assert_eq!(db.map_vote.maps.len(), 2);
    assert_eq!(db.map_vote.maps[0].bsp, "oasis");
    assert_eq!(db.map_vote.maps[0].id, 0);
    assert_eq!(db.map_vote.maps[1].bsp, "goldrush");
    assert_eq!(db.map_vote.maps[1].id, 3);
    assert_eq!(db.map_vote.maps[1].last_played, 4);
    assert_eq!(db.map_vote.maps[1].times_played, 9);

    // Next request is `imvotetally`, then `immaphistory` bounded to `MAX_HISTORY_REQUESTS`.
    assert_eq!(
        db.next_info_request(GT_WOLF_MAPVOTE).as_deref(),
        Some("imvotetally")
    );
    db.apply_server_command(&tok("imvotetally 3 8 2 2 1"));
    assert_eq!(db.map_vote.voters, (3, 8));
    assert_eq!(db.map_vote.votes, vec![2, 1]);
    for _ in 0..MAX_HISTORY_REQUESTS {
        let cmd = db
            .next_info_request(GT_WOLF_MAPVOTE)
            .expect("immaphistory retry");
        assert_eq!(cmd, "immaphistory");
        db.note_request(&cmd);
    }
    assert_eq!(
        db.next_info_request(GT_WOLF_MAPVOTE).as_deref(),
        Some("impt"),
        "missing immaphistory must not stall debriefing stat requests"
    );

    // Fallback detection when neither `CS_MODINFO` nor `CS_SERVERINFO` declares skill rating.
    let rated_args = tok("immaplist 0 oasis 1 2 3 0.500 battery 2 0 1 0.450");
    assert!(detect_immaplist_rating(&rated_args, None));
    assert!(!detect_immaplist_rating(&rated_args, Some(false)));
    let plain_args = tok("immaplist 0 oasis 1 2 3 battery 2 0 1");
    assert!(!detect_immaplist_rating(&plain_args, None));
}

#[test]
fn debrief_panel_cycles_and_map_vote_metadata_helpers_match_original() {
    // Without mapvote: 0 -> 1 -> 2 -> 0 (`CG_Debriefing_NextButton_KeyDown`).
    assert_eq!(DebriefPanel::Scoreboard.next(false), DebriefPanel::Awards);
    assert_eq!(DebriefPanel::Awards.next(false), DebriefPanel::Stats);
    assert_eq!(DebriefPanel::Stats.next(false), DebriefPanel::Scoreboard);
    // With mapvote: 0 -> 1 -> 2 -> 3 -> 0.
    assert_eq!(DebriefPanel::Stats.next(true), DebriefPanel::MapVote);
    assert_eq!(DebriefPanel::MapVote.next(true), DebriefPanel::Scoreboard);

    // History, min_age, biases, and popularity fraction.
    let mut db = DebriefingState::default();
    db.apply_server_command(&tok(r"cs 40 \R\2"));
    db.apply_server_command(&tok("immaplist 0 oasis 0 2 5 0.540 goldrush 1 4 10 0.430"));
    db.apply_server_command(&tok("immaphistory 0 1 1 0 1 1"));
    db.apply_server_command(&tok("imvotetally 2 6 3 1 1"));
    assert_eq!(db.map_vote.min_age, 3);
    assert_eq!(db.map_vote.history, vec![0, 1, 1, 0, 1, 1]);
    assert_eq!(db.map_vote.biases.len(), 2);
    assert!((db.map_vote.biases[0].unwrap() - 0.54).abs() < 1e-4);
    assert!((map_popularity_fraction(&db.map_vote, 0) - 1.0).abs() < 1e-4);
    assert_eq!(format_map_bias(0.54).0, "Axis 54.0%");
    assert_eq!(format_map_bias(0.43).0, "Allies 57.0%");
    assert_eq!(format_map_bias(0.50).0, "50.0% (Even)");

    // Intermission 60-second countdown from `CS_INTERMISSION_START_TIME`.
    let mut state = CGameState::new();
    assert_eq!(intermission_time_left_secs(&state), None);
    state.objective_cs.intermission_start_time_ms = 10_000;
    state.server_time_ms = 25_000;
    assert_eq!(intermission_time_left_secs(&state), Some(45));
    state.server_time_ms = 90_000;
    assert_eq!(intermission_time_left_secs(&state), Some(0));
}

#[test]
fn debriefing_requests_and_parses_imsr_only_when_skill_rating_enabled() {
    let mut db = DebriefingState::default();
    // Vanilla / `R == 0`: `imsr` is never requested and incoming `imsr` is ignored.
    assert!(!db.skill_rating_enabled());
    db.apply_server_command(&tok("impt 10 20 30"));
    assert_eq!(db.next_info_request(2).as_deref(), Some("impkd"));
    db.apply_server_command(&tok("imsr 21.5 0.40 18.0 -0.15"));
    assert!(db.skill_ratings.is_empty());

    // Enable `R = 2` via `CS_MODINFO`: `imsr` is requested right after `impt`.
    db.apply_server_command(&tok(r"cs 40 \R\2\M\0.515"));
    assert!(db.skill_rating_enabled());
    assert_eq!(db.skill_rating_mode(), 2);
    assert_eq!(db.next_info_request(2).as_deref(), Some("imsr"));

    // Bounded retries ensure an unresponsive custom mod does not stall `impkd`.
    for _ in 0..MAX_SR_REQUESTS {
        let cmd = db.next_info_request(2).expect("imsr retry");
        assert_eq!(cmd, "imsr");
        db.note_request(&cmd);
    }
    assert_eq!(db.next_info_request(2).as_deref(), Some("impkd"));

    // A new round preserves `modinfo`, clears cached ratings, and re-enables `imsr`.
    db.reset_round(1);
    assert!(db.skill_rating_enabled());
    db.apply_server_command(&tok("impt 10 20 30"));
    assert_eq!(db.next_info_request(2).as_deref(), Some("imsr"));

    // Valid `imsr` populates per-client `(rating, delta)` and advances to `impkd`.
    db.apply_server_command(&tok("imsr 23.456 +0.425 17.5 -0.180 nan 1e999 99.0"));
    assert_eq!(db.skill_ratings.len(), 3);
    assert_eq!(db.skill_ratings.get(&0), Some(&(23.456, 0.425)));
    assert_eq!(db.skill_ratings.get(&1), Some(&(17.5, -0.18)));
    assert_eq!(db.skill_ratings.get(&2), Some(&(0.0, 0.0)));
    assert_eq!(db.next_info_request(2).as_deref(), Some("impkd"));

    // Turning off `R` clears debriefing ratings.
    db.apply_server_command(&tok(r"cs 40 \R\0"));
    assert!(!db.skill_rating_enabled());
    assert!(db.skill_ratings.is_empty());
}

#[test]
fn debrief_client_rating_fallback_and_delta_formatting() {
    let mut state = CGameState::new();
    let mut out = etgold_cgame::CGameOutput::new();
    let mut db = DebriefingState::default();

    // Disabled: returns `(None, None)`.
    assert_eq!(debrief_client_rating(&state, &db, 2), (None, None));

    // Enabled with only `sra` + `sc0`: falls back to live scoreboard rating, `None` delta.
    state.apply_server_command(r"cs 40 \R\2\M\0.500", &mut out);
    state.apply_server_command("sra 52.0 48.0 21.25", &mut out);
    state.apply_server_command("sc0 1 0 1 2 100 30 10 0 0 -1", &mut out);
    assert_eq!(debrief_client_rating(&state, &db, 2), (Some(21.25), None));

    // Once `imsr` arrives in `db`, `(rating, delta)` wins over the live fallback.
    db.apply_server_command(&tok(r"cs 40 \R\2\M\0.500"));
    db.apply_server_command(&tok("imsr 0 0 0 0 21.75 +0.50"));
    assert_eq!(
        debrief_client_rating(&state, &db, 2),
        (Some(21.75), Some(0.5))
    );

    let (pos_txt, pos_col) = format_skill_rating_delta(Some(0.426));
    assert_eq!(pos_txt, "+0.43");
    assert_eq!(pos_col, egui_colors::ACCENT_COMPATIBLE);

    let (neg_txt, neg_col) = format_skill_rating_delta(Some(-0.184));
    assert_eq!(neg_txt, "-0.18");
    assert_eq!(neg_col, egui_colors::ACCENT_CRIMSON);

    let (zero_txt, zero_col) = format_skill_rating_delta(Some(-0.001));
    assert_eq!(zero_txt, "+0.00");
    assert_eq!(zero_col, egui_colors::TEXT_MUTED);

    let (none_txt, none_col) = format_skill_rating_delta(None);
    assert_eq!(none_txt, "-");
    assert_eq!(none_col, egui_colors::TEXT_MUTED);
}

#[test]
fn debriefing_territory_summary_covers_all_presets_and_win_reasons() {
    use etgold_cgame::{TerritoryMapOverlay, TerritoryRegionView};
    use glam::Vec3;

    assert_eq!(gametype_label(GT_WOLF_TERRITORY), "TERRITORY");
    assert_eq!(gametype_label(GT_WOLF_FRONTLINE), "FRONTLINE");
    assert_eq!(gametype_label(GT_WOLF_CONQUEST), "CONQUEST");

    let mk = |index: usize, owner: CgTeam, hq: Option<CgTeam>| TerritoryRegionView {
        index,
        id: format!("r{index}"),
        name: format!("Sector {index}"),
        owner,
        capturing_team: owner,
        progress_pct: 100,
        is_hq_team: hq,
        cut_off: false,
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
    };

    // 1. Territory — Enemy HQ Captured (Axis takes Allies HQ).
    let hq_cap = TerritoryMapOverlay {
        mode: TerritoryPreset::Territory,
        regions: vec![
            mk(0, CgTeam::Axis, Some(CgTeam::Axis)),
            mk(1, CgTeam::Axis, None),
            mk(2, CgTeam::Axis, None),
            mk(3, CgTeam::Axis, Some(CgTeam::Allies)),
        ],
        axis_score: 120,
        allies_score: 40,
        winner: Some(CgTeam::Axis),
        ..Default::default()
    };
    let s1 = territory_debrief_summary(hq_cap.as_overlay_ref(), None);
    assert_eq!(s1.mode_label, "TERRITORY");
    assert_eq!(s1.reason, TerritoryWinReason::EnemyHqCaptured);
    assert_eq!(s1.headline, "AXIS VICTORY — ENEMY HQ CAPTURED");
    assert_eq!(s1.axis_sectors, 2);
    assert_eq!(s1.allies_sectors, 0);
    assert_eq!(s1.total_sectors, 2);

    // 2. Frontline — Dominance Hold (Allies hold_progress_pct == 100).
    let dom = TerritoryMapOverlay {
        mode: TerritoryPreset::Frontline,
        regions: vec![
            mk(0, CgTeam::Axis, Some(CgTeam::Axis)),
            mk(1, CgTeam::Allies, None),
            mk(2, CgTeam::Allies, None),
            mk(3, CgTeam::Allies, Some(CgTeam::Allies)),
        ],
        axis_score: 35,
        allies_score: 90,
        winner: Some(CgTeam::Allies),
        hold_team: Some(CgTeam::Allies),
        hold_progress_pct: 100,
        ..Default::default()
    };
    let s2 = territory_debrief_summary(dom.as_overlay_ref(), Some(CgTeam::Allies));
    assert_eq!(s2.mode_label, "FRONTLINE");
    assert_eq!(s2.reason, TerritoryWinReason::DominanceHold);
    assert_eq!(s2.headline, "ALLIES VICTORY — DOMINANCE HOLD");
    assert_eq!(s2.axis_sectors, 0);
    assert_eq!(s2.allies_sectors, 2);
    assert_eq!(s2.total_sectors, 2);

    // 3. Conquest — Tickets Exhausted (Allies dropped to 0 tickets).
    let conq = TerritoryMapOverlay {
        mode: TerritoryPreset::Conquest,
        regions: vec![
            mk(0, CgTeam::Axis, Some(CgTeam::Axis)),
            mk(1, CgTeam::Axis, None),
            mk(2, CgTeam::Allies, None),
            mk(3, CgTeam::Allies, Some(CgTeam::Allies)),
        ],
        axis_tickets: 142,
        allies_tickets: 0,
        axis_score: 80,
        allies_score: 65,
        winner: Some(CgTeam::Axis),
        ..Default::default()
    };
    let s3 = territory_debrief_summary(conq.as_overlay_ref(), None);
    assert_eq!(s3.mode_label, "CONQUEST");
    assert_eq!(s3.reason, TerritoryWinReason::TicketsExhausted);
    assert_eq!(s3.headline, "AXIS VICTORY — TICKETS EXHAUSTED");
    assert_eq!((s3.axis_tickets, s3.allies_tickets), (142, 0));

    // 4. Time Limit victory and Time Limit draw.
    let time_win = TerritoryMapOverlay {
        mode: TerritoryPreset::Territory,
        regions: vec![
            mk(0, CgTeam::Axis, Some(CgTeam::Axis)),
            mk(1, CgTeam::Axis, None),
            mk(2, CgTeam::Allies, None),
            mk(3, CgTeam::Allies, Some(CgTeam::Allies)),
        ],
        axis_score: 55,
        allies_score: 40,
        winner: Some(CgTeam::Axis),
        ..Default::default()
    };
    let s4 = territory_debrief_summary(time_win.as_overlay_ref(), None);
    assert_eq!(s4.reason, TerritoryWinReason::TimeLimit);
    assert_eq!(s4.headline, "AXIS VICTORY — TIME LIMIT");

    let draw = TerritoryMapOverlay {
        winner: None,
        ..time_win
    };
    let s5 = territory_debrief_summary(draw.as_overlay_ref(), None);
    assert_eq!(s5.reason, TerritoryWinReason::TimeLimit);
    assert_eq!(s5.headline, "DRAW — TIME LIMIT");
}

#[test]
fn native_vote_discovery_does_not_block_stats_without_a_rotation() {
    let mut db = DebriefingState {
        native_vote: true,
        ..default()
    };
    for _ in 0..3 {
        assert_eq!(db.next_info_request(2).as_deref(), Some("immaplist"));
        db.note_request("immaplist");
    }
    assert_eq!(db.next_info_request(2).as_deref(), Some("impt"));
    let list = tok("immaplist 0 norddal 0 0 0 ironvalley 1 0 0");
    db.apply_server_command(&list);
    assert_eq!(db.active_panel, DebriefPanel::MapVote);
    db.map_vote.selected_map = Some(1);
    db.active_panel = DebriefPanel::Stats;
    db.apply_server_command(&list);
    assert_eq!(db.active_panel, DebriefPanel::Stats);
    assert_eq!(db.map_vote.selected_map, Some(1));
}

#[test]
fn native_server_pushed_immaplist_and_imvotetally_populate_debriefing_map_vote() {
    let mut db = DebriefingState {
        native_vote: true,
        ..default()
    };
    assert_eq!(db.next_info_request(2).as_deref(), Some("immaplist"));
    // Native servers push `immaplist` and `imvotetally` proactively on intermission entry
    // without `CS_MODINFO` skill rating or `GT_WOLF_MAPVOTE`.
    db.apply_server_command(&tok(
        "immaplist 0 ironvalley 0 1 2 desert_outpost 1 0 0 alpine 2 0 0",
    ));
    assert_eq!(db.active_panel, DebriefPanel::MapVote);
    assert_eq!(db.next_info_request(2).as_deref(), Some("imvotetally"));
    db.apply_server_command(&tok("imvotetally 1 3 0 0 1 0"));

    assert!(!db.map_vote.multi);
    assert_eq!(db.map_vote.maps.len(), 3);
    assert_eq!(db.map_vote.maps[0].bsp, "ironvalley");
    assert_eq!(db.map_vote.maps[0].id, 0);
    assert_eq!(db.map_vote.maps[0].last_played, 1);
    assert_eq!(db.map_vote.maps[0].times_played, 2);
    assert_eq!(db.map_vote.maps[1].bsp, "desert_outpost");
    assert_eq!(db.map_vote.maps[1].id, 1);
    assert_eq!(db.map_vote.voters, (1, 3));
    assert_eq!(db.map_vote.votes, vec![0, 1, 0]);
    assert_eq!(
        mapvote_command(db.map_vote.multi, &[db.map_vote.maps[1].id]),
        Some("mapvote 1".to_owned())
    );
}
