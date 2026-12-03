use super::decoder::{
    REINF_BLUEDELT, REINF_REDDELT, parse_charge_times, parse_reinforcement_seeds,
};
use super::*;

#[test]
fn configstring_decoder_handles_players_objectives_votes_and_wolfinfo() {
    let player_cs =
        r"\n\^1Axis^7Medic\t\1\c\1\lc\1\w\3\lw\3\r\5\s\2141301\m\0010000\dn\AlliedGuy\dr\2";
    match ConfigstringDecoder::decode(CS_PLAYERS + 4, player_cs) {
        DecodedConfigstring::Player {
            client_num,
            info: Some(p),
        } => {
            assert_eq!(client_num, 4);
            assert_eq!(p.clean_name, "AxisMedic");
            assert_eq!(p.team, Team::Axis);
            assert_eq!(p.class, PlayerClass::Medic);
            assert_eq!(p.weapon, WeaponId::Mp40);
            assert_eq!(p.rank, 5);
            assert_eq!(p.active_class_skill_level(), 4);
            assert_eq!(p.disguised_name.as_deref(), Some("AlliedGuy"));
            assert_eq!(p.disguised_rank, 2);
        }
        other => panic!("unexpected decode: {other:?}"),
    }

    match ConfigstringDecoder::decode(CS_MULTI_INFO, r"\d\1\numobjectives\4") {
        DecodedConfigstring::MultiInfo {
            defender,
            num_objectives,
        } => {
            assert_eq!(defender, Team::Allies);
            assert_eq!(num_objectives, 4);
        }
        other => panic!("unexpected decode: {other:?}"),
    }

    match ConfigstringDecoder::decode(
        CS_WOLFINFO,
        r"\gamestate\0\g_axisReinforceOffset\5000\g_alliedReinforceOffset\2000",
    ) {
        DecodedConfigstring::WolfInfo {
            game_state,
            axis_offset_ms,
            allies_offset_ms,
        } => {
            assert_eq!(game_state, GameStateKind::Playing);
            // wave offsets come from `CS_REINFSEEDS`, never `CS_WOLFINFO`.
            assert_eq!(axis_offset_ms, None);
            assert_eq!(allies_offset_ms, None);
        }
        other => panic!("unexpected decode: {other:?}"),
    }

    // `gamestate_t` (q_shared.h, vanilla 2.60b and ET:Legacy): intermission is 3, so the
    // HUD does not show "WARMUP" then and the debriefing opens.
    for (raw, want) in [
        (-1, GameStateKind::Playing), // GS_INITIALIZE
        (0, GameStateKind::Playing),
        (1, GameStateKind::WarmupCountdown),
        (2, GameStateKind::Warmup),
        (3, GameStateKind::Intermission),
        (4, GameStateKind::WaitingForPlayers),
        (5, GameStateKind::Reset),
    ] {
        assert_eq!(GameStateKind::from_i32(raw), want, "gamestate {raw}");
        match ConfigstringDecoder::decode(CS_WOLFINFO, &format!(r"\gamestate\{raw}")) {
            DecodedConfigstring::WolfInfo { game_state, .. } => {
                assert_eq!(game_state, want, "CS_WOLFINFO gamestate {raw}");
            }
            other => panic!("unexpected decode: {other:?}"),
        }
    }

    match ConfigstringDecoder::decode(CS_OID_TRIGGERS + 2, "Old City Wall") {
        DecodedConfigstring::OidTrigger { index, name } => {
            assert_eq!(index, 2);
            assert_eq!(name, "Old City Wall");
        }
        other => panic!("unexpected decode: {other:?}"),
    }

    let match_info = MatchInfo {
        level_start_time_ms: 1000,
        time_limit_min: 10.0,
        axis_reinforce_interval_ms: 30_000,
        axis_reinforce_offset_ms: 0,
        ..MatchInfo::default()
    };
    assert_eq!(match_info.axis_respawn_remaining_ms(11_000), 20_000);
}

#[test]
fn fireteam_configstring_parses_et_legacy_bitmask_layout() {
    // `G_UpdateFireteamConfigString`: ident 3 (-1), leader 32, private, members 32 and 2.
    let raw = r"\id\3\l\32\p\1\c\0000000100000004";
    let axis = FireteamInfo::parse_configstring_for(5, raw, |c| (c == 32).then_some(Team::Axis))
        .expect("in use");
    assert_eq!(axis.id, 3);
    assert_eq!(axis.name, "Dora");
    assert_eq!(axis.team, Team::Axis);
    assert_eq!(axis.leader_client_num, 32);
    assert_eq!(axis.members, vec![2, 32]);
    assert!(axis.private);

    // Unknown leader team: Allies names.
    let allies = FireteamInfo::parse_configstring(5, raw).unwrap();
    assert_eq!((allies.team, allies.name.as_str()), (Team::Allies, "Dog"));

    // `id -1` is an unused slot.
    assert!(FireteamInfo::parse_configstring(0, r"\id\-1").is_none());
    let empty = FireteamInfo::parse_configstring(0, r"\id\0\l\4\p\0\c\0000000000000000").unwrap();
    assert!(empty.members.is_empty());
    assert!(!empty.private);
    assert_eq!(empty.name, "Able");
}

fn spawn(index: u16, raw: &str) -> Option<SpawnPointInfo> {
    match ConfigstringDecoder::decode(CS_MULTI_SPAWNTARGETS + index, raw) {
        DecodedConfigstring::SpawnTarget { spawn, .. } => spawn,
        other => panic!("unexpected decode: {other:?}"),
    }
}

#[test]
fn spawn_targets_read_server_keys_and_disabled_bit() {
    // ET:Legacy `G_UpdateSpawnPointState` (`s`) and vanilla `objective_Register`
    // (`spawn_targ`); `t` carries the team plus bit 256 for a disabled spawn.
    let legacy = spawn(0, r"\s\Forward Bunker\x\-1024\y\512\t\1").unwrap();
    assert_eq!(legacy.index, 1);
    assert_eq!(legacy.name, "Forward Bunker");
    assert_eq!(legacy.team, Team::Axis);
    assert!(legacy.active);
    assert_eq!(legacy.origin, Some(Vec3::new(-1024.0, 512.0, 0.0)));

    let vanilla = spawn(3, r"\spawn_targ\Old City\x\10\y\20\z\30\t\258").unwrap();
    assert_eq!(vanilla.index, 4);
    assert_eq!(vanilla.name, "Old City");
    assert_eq!(vanilla.team, Team::Allies);
    assert!(!vanilla.active, "bit 256 disables the spawn");
    assert_eq!(vanilla.origin, Some(Vec3::new(10.0, 20.0, 30.0)));

    assert!(spawn(1, "").is_none());
    assert!(
        spawn(1, r"\x\1\y\2\t\1").is_none(),
        "no name: not a spawn point"
    );
}

#[test]
fn oid_data_decodes_spawnflags_owner_and_destroyed_state() {
    let oid = |raw: &str| match ConfigstringDecoder::decode(CS_OID_DATA + 2, raw) {
        DecodedConfigstring::OidData {
            index,
            owner,
            origin,
            state,
            stage,
        } => {
            assert_eq!((index, stage), (2, 0));
            (owner, origin, state)
        }
        other => panic!("unexpected decode: {other:?}"),
    };
    // `SP_trigger_objective_info`: `AXIS_OBJECTIVE` (1) is an Axis objective, not built.
    assert_eq!(
        oid(r"\e\120\o\0\s\1\n\Tank Barrier\x\100\y\-200\z\8"),
        (
            Team::Axis,
            Vec3::new(100.0, -200.0, 8.0),
            ObjectiveState::Active
        )
    );
    // `ALLIED_OBJECTIVE` (2) is an Allied objective, not destroyed.
    assert_eq!(
        oid(r"\e\121\s\2\n\Gate").0,
        Team::Allies,
        "allied objective"
    );
    assert_eq!(oid(r"\e\121\s\2\n\Gate").2, ObjectiveState::Active);
    // `OBJECTIVE_DESTROYED` (4) once blown.
    assert_eq!(oid(r"\s\5").2, ObjectiveState::Destroyed);
    assert_eq!(oid(r"\s\0").0, Team::Free);
}

#[test]
fn map_winner_and_defender_accept_both_dialect_keys() {
    let winner = |raw: &str| match ConfigstringDecoder::decode(CS_MULTI_MAPWINNER, raw) {
        DecodedConfigstring::MapWinner(w) => w,
        other => panic!("unexpected decode: {other:?}"),
    };
    assert_eq!(winner(r"\w\0"), Some(Team::Axis), "ET:Legacy");
    assert_eq!(winner(r"\w\1"), Some(Team::Allies));
    assert_eq!(winner(r"\w\-1"), None);
    assert_eq!(winner(r"\winner\1"), Some(Team::Allies), "vanilla");
    assert_eq!(winner(""), None);

    let defender = |raw: &str| match ConfigstringDecoder::decode(CS_MULTI_INFO, raw) {
        DecodedConfigstring::MultiInfo { defender, .. } => defender,
        other => panic!("unexpected decode: {other:?}"),
    };
    assert_eq!(defender(r"\d\1\o\3"), Team::Allies, "ET:Legacy");
    assert_eq!(
        defender(r"\numobjectives\3\defender\1"),
        Team::Allies,
        "vanilla"
    );
    assert_eq!(defender(r"\defender\0"), Team::Axis);
}

#[test]
fn reinforcement_seeds_decode_like_cg_parse_reinforcement_times() {
    // `G_loadMatchGame`: allies index 5 (`5 << 3 | 6`), axis index 2 (`2 << 2 | 1`), then
    // `aRandomValues[i] = (rand() % 16) * aReinfSeeds[i]`.
    let values = [4 * 11, 9 * 3, 12 * 13, 0, 15 * 2, 7 * 5, 1, 3 * 17];
    let raw = format!(
        "{} {} {}",
        (5 << REINF_BLUEDELT) + 6,
        (2 << REINF_REDDELT) + 1,
        values.map(|v| v.to_string()).join(" ")
    );
    assert_eq!(parse_reinforcement_seeds(&raw), [Some(12_000), Some(7_000)]);

    let mut info = MatchInfo {
        level_start_time_ms: 0,
        axis_reinforce_interval_ms: 30_000,
        allies_reinforce_interval_ms: 20_000,
        ..MatchInfo::default()
    };
    assert_eq!(info.axis_respawn_remaining_ms(10_000), 20_000);
    info.apply_reinforcement_seeds(&raw);
    assert_eq!(info.axis_reinforce_offset_ms, 12_000);
    assert_eq!(info.allies_reinforce_offset_ms, 7_000);
    // `cg_draw.c`: `deployTime - (aReinfOffset[team] + cg.time - levelStartTime) % deployTime`.
    assert_eq!(info.axis_respawn_remaining_ms(10_000), 8_000);
    assert_eq!(info.allies_respawn_remaining_ms(10_000), 3_000);

    // Empty / truncated strings keep the previous offsets.
    assert_eq!(parse_reinforcement_seeds(""), [None, None]);
    assert_eq!(parse_reinforcement_seeds("40 9 44"), [None, None]);
    info.apply_reinforcement_seeds("");
    assert_eq!(info.axis_reinforce_offset_ms, 12_000);
}

#[test]
fn charge_times_accept_vanilla_and_legacy_keys() {
    let legacy = parse_charge_times(r"\x0\30000\a0\20000\x1\45000\a3\40000\x4\30000");
    assert_eq!(legacy[0].soldier_ms, 30_000);
    assert_eq!(legacy[1].soldier_ms, 20_000);
    assert_eq!(legacy[0].medic_ms, 45_000);
    assert_eq!(legacy[1].fieldops_ms, 40_000);
    assert_eq!(legacy[0].covertops_ms, 30_000);

    // vanilla `g_main.c` key names.
    let vanilla = parse_charge_times(
        r"\axs_sld\20000\ald_sld\20000\axs_mdc\45000\ald_mdc\45000\axs_eng\30000\ald_eng\30000\axs_lnt\40000\ald_lnt\40000\axs_cvo\30000\ald_cvo\30000",
    );
    for team in vanilla {
        assert_eq!(
            (
                team.soldier_ms,
                team.medic_ms,
                team.engineer_ms,
                team.fieldops_ms,
                team.covertops_ms
            ),
            (20_000, 45_000, 30_000, 40_000, 30_000)
        );
    }
}

#[test]
fn team_info_uses_dialect_stride() {
    let legacy = CmdArgs::tokenize("tinfo 2 3 100 200 300 80 0 50 7 -10 -20 -30 0 4 90");
    let rows = parse_team_info(&legacy, true);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].location, Vec3::new(100.0, 200.0, 300.0));
    assert_eq!((rows[0].health, rows[0].ping), (80, 50));
    assert_eq!(
        (rows[1].client_num, rows[1].powerups, rows[1].ping),
        (7, 4, 90)
    );

    // vanilla `client x y health powerups`.
    let vanilla = CmdArgs::tokenize("tinfo 3 3 100 200 80 0 7 -10 -20 0 4 9 1 2 55 0");
    let rows = parse_team_info(&vanilla, false);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].location, Vec3::new(100.0, 200.0, 0.0));
    assert_eq!((rows[0].health, rows[0].powerups), (80, 0));
    assert_eq!(
        (rows[1].client_num, rows[1].health, rows[1].powerups),
        (7, 0, 4)
    );
    assert_eq!((rows[2].client_num, rows[2].health), (9, 55));

    assert!(parse_team_info(&CmdArgs::tokenize("tinfo 99"), true).is_empty());

    // Native client slots `64..128` parse cleanly; `>= 128` stops parsing.
    let native = CmdArgs::tokenize("tinfo 1 95 100 200 300 85 0 42");
    let rows = parse_team_info(&native, true);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].client_num, 95);
    assert_eq!((rows[0].health, rows[0].ping), (85, 42));

    let bad_slot = CmdArgs::tokenize("tinfo 1 128 0 0 0 100 0 20");
    assert!(parse_team_info(&bad_slot, true).is_empty());
}

#[test]
fn voice_chat_reads_vanilla_color_argument() {
    // ET:Legacy `vtchat voiceOnly client id x y z random vsayNum "custom"`.
    let legacy = CmdArgs::tokenize(r#"vtchat 0 4 Medic 10 20 30 0.5 2 "hurry""#);
    let chat = parse_voice_chat(&legacy, VoiceChatMode::Team, true, 0.9);
    assert_eq!(chat.voice_id, "Medic");
    assert_eq!(chat.client_num, 4);
    assert_eq!(chat.origin, Some(Vec3::new(10.0, 20.0, 30.0)));
    assert_eq!((chat.random, chat.vsay_num), (0.5, 2));
    assert_eq!(chat.custom_message, "hurry");

    // Vanilla `G_VoiceTo`: `vtchat voiceOnly client color id x y z`.
    let vanilla = CmdArgs::tokenize("vtchat 0 4 5 Medic 10 20 30");
    let chat = parse_voice_chat(&vanilla, VoiceChatMode::Team, false, 0.25);
    assert_eq!(chat.voice_id, "Medic", "argv 4, not the colour digit");
    assert_eq!(chat.origin, Some(Vec3::new(10.0, 20.0, 30.0)));
    assert_eq!((chat.random, chat.vsay_num), (0.25, -1));
    assert!(chat.custom_message.is_empty());

    let all = CmdArgs::tokenize("vchat 1 2 2 FollowMe");
    let chat = parse_voice_chat(&all, VoiceChatMode::All, false, 0.0);
    assert_eq!((chat.voice_id.as_str(), chat.origin), ("FollowMe", None));
    assert!(chat.voice_only);
}

#[test]
fn team_chat_layout_follows_argument_count() {
    // ET:Legacy 2.83.x `tchat "^5msg" client localize x y z`.
    let v283 = parse_team_chat(&CmdArgs::tokenize(r#"tchat "^5hi" 3 0 100 200 300"#));
    assert_eq!(v283.client_num, 3);
    assert_eq!(v283.origin, Some(Vec3::new(100.0, 200.0, 300.0)));
    assert!(!v283.localize);
    // 2.84+ `tchat "^5msg" client x y z`.
    let master = parse_team_chat(&CmdArgs::tokenize(r#"tchat "^5hi" 3 100 200 300"#));
    assert_eq!(master.origin, Some(Vec3::new(100.0, 200.0, 300.0)));
    assert!(!master.localize);
    // Vanilla `tchat "[lof](name^7) (loc): ^5msg" client localize`.
    let vanilla = parse_team_chat(&CmdArgs::tokenize(r#"tchat "[lof](A^7) (B): ^5hi" 3 1"#));
    assert_eq!((vanilla.client_num, vanilla.origin), (3, None));
    assert!(vanilla.localize);

    assert!(chat_localized(&CmdArgs::tokenize(r#"chat "x" 3 1"#)));
    assert!(!chat_localized(&CmdArgs::tokenize(r#"chat "x" 3"#)));
}

#[test]
fn localization_markers_are_stripped() {
    // `g_client.c` join line, vanilla team chat prefix, vote `cp`.
    assert_eq!(
        strip_localization_markers("[lof]ETGold_E2E [lon]entered the game\n"),
        "ETGold_E2E entered the game\n"
    );
    assert_eq!(
        strip_localization_markers("[lof](Name^7) (Axis Base): ^5need ammo"),
        "(Name^7) (Axis Base): ^5need ammo"
    );
    assert_eq!(
        strip_localization_markers("Client[lof] 3 [lon]is not active"),
        "Client 3 is not active"
    );
    assert_eq!(
        strip_localization_markers("[lon]Server:[lof] g_speed [lon]changed to[lof] 320"),
        "Server: g_speed changed to 320"
    );
    assert_eq!(
        strip_localization_markers("[x] [lo] [lofn] [[lon]"),
        "[x] [lo] [lofn] ["
    );
    assert_eq!(strip_localization_markers("plain"), "plain");
    assert_eq!(strip_localization_markers("end[lon]"), "end");
}

#[test]
fn extended_configstrings_decode_objective_campaign_and_name_tables() {
    // every index below used to fall through to `DecodedConfigstring::Other`.
    let mut st = ObjectiveConfigState::default();
    assert!(st.apply_configstring(CS_MULTI_OBJECTIVE, r"\x1\1\a1\2\x3\2"));
    assert_eq!(
        st.multi_objective.status(Team::Axis, 0),
        ObjectiveStatus::Complete
    );
    assert_eq!(
        st.multi_objective.status(Team::Allies, 0),
        ObjectiveStatus::Failed
    );
    assert_eq!(
        st.multi_objective.status(Team::Axis, 2),
        ObjectiveStatus::Failed
    );
    assert_eq!(
        st.multi_objective.status(Team::Allies, 1),
        ObjectiveStatus::Default
    );
    assert_eq!(
        st.multi_objective.status(Team::Spectator, 0),
        ObjectiveStatus::Default
    );

    // `g_axiswins` / `g_alliedwins` bitmasks: Axis won map 0 and 2, Allies map 1.
    assert!(st.apply_configstring(CS_ROUNDSCORES1, "5"));
    assert!(st.apply_configstring(CS_ROUNDSCORES2, "2"));
    assert_eq!(st.won_maps, [5, 2]);
    assert_eq!(st.campaign_map_winner(0), Some(Team::Axis));
    assert_eq!(st.campaign_map_winner(1), Some(Team::Allies));
    assert_eq!(st.campaign_map_winner(3), None);
    assert_eq!(st.campaign_map_winner(64), None);

    assert!(st.apply_configstring(CS_SCRIPT_MOVER_NAMES, r"\120\the Tank\121\Truck"));
    assert!(st.apply_configstring(CS_CONSTRUCTION_NAMES, r"\300\Command Post"));
    assert_eq!(st.entity_display_name(120), Some("the Tank"));
    assert_eq!(st.entity_display_name(121), Some("Truck"));
    assert_eq!(st.entity_display_name(300), Some("Command Post"));
    assert_eq!(st.entity_display_name(5), None);
    // `g_main.c` clears the mover names on map start.
    assert!(st.apply_configstring(CS_SCRIPT_MOVER_NAMES, ""));
    assert_eq!(st.entity_display_name(120), None);

    // Two maps of 7 skills; a truncated third map stops parsing (`CG_ParseTeamXPs`).
    assert!(st.apply_configstring(CS_AXIS_MAPS_XP, "1 2 3 4 5 6 7 10 20 30 40 50 60 70 99"));
    assert!(st.apply_configstring(CS_ALLIED_MAPS_XP, "8 0 0 0 0 0 1"));
    assert_eq!(st.axis_maps_xp[1], [10, 20, 30, 40, 50, 60, 70]);
    assert_eq!(st.axis_maps_xp[2][0], 99);
    assert_eq!(
        st.team_campaign_xp(Team::Axis),
        [11 + 99, 22, 33, 44, 55, 66, 77]
    );
    assert_eq!(st.team_campaign_xp(Team::Allies), [8, 0, 0, 0, 0, 0, 1]);

    assert!(st.apply_configstring(CS_INTERMISSION_START_TIME, "123456"));
    assert_eq!(st.intermission_start_time_ms, 123_456);
    assert!(st.apply_configstring(CS_FILTERCAMS, "1"));
    assert!(st.filter_cams);
    assert!(st.apply_configstring(CS_FILTERCAMS, "0"));
    assert!(!st.filter_cams);

    assert!(st.apply_configstring(CS_CUSTMOTD, "Welcome"));
    assert!(st.apply_configstring(CS_CUSTMOTD + 1, "^1Rules"));
    assert!(st.apply_configstring(CS_CUSTMOTD + 3, "hidden after gap"));
    assert_eq!(st.motd_lines().collect::<Vec<_>>(), ["Welcome", "^1Rules"]);
    assert_eq!(st.custom_motd[3], "hidden after gap");

    // Unrelated slots are not claimed.
    assert!(!st.apply_configstring(CS_MESSAGE, "Goldrush"));
    assert!(!st.apply_configstring(CS_STRINGS, "x"));
    assert!(ConfigstringDecoder::decode_extended(CS_CHARGETIMES, "").is_none());
}

#[test]
fn oid_data_keeps_entity_owner_custom_images_and_name() {
    // `CG_ParseOIDInfo` fields `e`, `o`, `cix`, `cia`, `n`.
    let raw = r"\e\212\o\3\cix\4\cia\5\n\Old City Wall\s\1\x\-1024\y\512\z\64";
    let mut st = ObjectiveConfigState::default();
    assert!(st.apply_configstring(CS_OID_DATA + 2, raw));
    let info = &st.oid_info[&2];
    assert_eq!(info.entity_num, 212);
    assert_eq!(info.objflags, 3);
    assert_eq!(info.custom_image_axis, Some(4));
    assert_eq!(info.custom_image_allies, Some(5));
    assert_eq!(info.name, "Old City Wall");
    assert_eq!(info.spawnflags, OID_AXIS_OBJECTIVE);
    assert_eq!(info.origin, Vec3::new(-1024.0, 512.0, 64.0));
    assert!(!info.is_destroyed());
    assert!(info.matches_objective_bit(1));
    assert!(info.matches_objective_bit(2));
    assert!(!info.matches_objective_bit(3));
    assert!(!info.matches_objective_bit(0));

    let tank = OidInfo::parse(r"\e\44\o\4\s\26\n\the Tank\x\0\y\0\z\0").unwrap();
    assert!(tank.is_tank());
    assert!(tank.is_mission_objective());
    assert!(!tank.is_cabinet());
    assert!(!tank.is_command_post());
    assert!(tank.matches_objective_bit(3));

    let cab = OidInfo::parse(r"\e\45\o\0\s\32\n\Health Cabinet").unwrap();
    assert!(cab.is_cabinet());
    let cp = OidInfo::parse(r"\e\46\o\0\s\68\n\Command Post").unwrap();
    assert!(cp.is_command_post());
    assert!(cp.is_destroyed());

    // No custom images → `None`; clearing removes the slot.
    let bare = OidInfo::parse(r"\e\7\x\1\y\2").unwrap();
    assert_eq!(bare.custom_image_axis, None);
    assert_eq!(bare.objflags, 0);
    assert!(bare.name.is_empty());
    assert!(st.apply_configstring(CS_OID_DATA + 2, ""));
    assert!(!st.oid_info.contains_key(&2));

    // The legacy decoder output is unchanged for `CGameState`.
    assert!(matches!(
        ConfigstringDecoder::decode(CS_OID_DATA + 2, raw),
        DecodedConfigstring::OidData {
            index: 2,
            owner: Team::Axis,
            ..
        }
    ));
}

#[test]
fn team_landmine_supply_reads_game_manager_and_handles_absence() {
    assert_eq!(TeamLandmineSupply::from_entities(&[]), None);
    let mut gm = EntityState {
        number: 500,
        e_type: ET_GAMEMANAGER,
        other_entity_num: 7,
        other_entity_num2: 4,
        ..EntityState::default()
    };
    let supply = TeamLandmineSupply::from_entities(&[gm]).expect("game manager present");
    assert_eq!(supply.for_team(Team::Axis), 7);
    assert_eq!(supply.for_team(Team::Allies), 4);
    assert_eq!(supply.for_team(Team::Spectator), 0);

    // Armed/removed mines update the counts cleanly.
    gm.other_entity_num = 6;
    gm.other_entity_num2 = 5;
    let updated = TeamLandmineSupply::from_entities(&[gm]).expect("updated game manager");
    assert_eq!(updated.for_team(Team::Axis), 6);
    assert_eq!(updated.for_team(Team::Allies), 5);

    let limits = TeamRestrictions::parse(r"\w5\10");
    assert_eq!(limits.max_landmines_limit(), 10);
    assert_eq!(TeamRestrictions::default().max_landmines_limit(), -1);
}
