//! Remaining `CG_ServerCommand` handlers (issue #63): voice chats, `gamechat`, `tinfo`, `entnfo`,
//! `sc0`/`sc1`, `remapShader` / `CS_SHADERSTATE`, `bp`, `xpgain`, `complaint`, `reqforcespawn`,
//! spawn point commands, `authMsg`, and the `CS_TEAMRESTRICTIONS` / `CS_UPGRADERANGE`
//! configstrings. Each test feeds a line in the exact format the ET:Legacy game module sends.

use etgold_cgame::{
    CGameModule, CGamePrompt, CGameRuntime, CGameShaderRemap, CS_PLAYERS, CS_SHADERS,
    CS_SHADERSTATE, CS_TEAMRESTRICTIONS, CS_UPGRADERANGE, CS_VERSIONINFO, HudAlertChannel, Team,
    TeamRestrictions, VoiceChatMode, map_entity_type, unescape_unicode,
};
use glam::Vec3;

fn cmd(rt: &mut CGameRuntime, line: &str) -> etgold_cgame::CGameOutput {
    rt.on_server_command(line).expect("server command handled")
}

#[test]
fn vchat_queues_global_voice_event() {
    let mut rt = CGameRuntime::default();
    let out = cmd(&mut rt, r#"vchat 0 3 Medic 0.513245 -1 """#);
    assert_eq!(out.voice_chat.len(), 1);
    let v = &out.voice_chat[0];
    assert_eq!(v.mode, VoiceChatMode::All);
    assert_eq!(v.client_num, 3);
    assert_eq!(v.voice_id, "Medic");
    assert!(!v.voice_only);
    assert_eq!(v.origin, None);
    assert!((v.random - 0.513_245).abs() < 1e-6);
    assert_eq!(v.vsay_num, -1);
    assert!(v.custom_message.is_empty());
}

#[test]
fn vtchat_queues_team_voice_event_with_sender_client_number() {
    let mut rt = CGameRuntime::default();
    let out = cmd(&mut rt, r#"vtchat 0 5 NeedAmmo 1024 -512 64 0.250000 2 """#);
    let v = &out.voice_chat[0];
    assert_eq!(v.mode, VoiceChatMode::Team);
    assert_eq!(v.client_num, 5);
    assert_eq!(v.voice_id, "NeedAmmo");
    assert_eq!(v.origin, Some(Vec3::new(1024.0, -512.0, 64.0)));
    assert_eq!(v.random, 0.25);
    assert_eq!(v.vsay_num, 2);
}

#[test]
fn vbchat_is_fireteam_scoped_with_custom_text() {
    let mut rt = CGameRuntime::default();
    let out = cmd(
        &mut rt,
        r#"vbchat 1 7 FTAttack 10 20 30 0.900000 -1 "go \u{9731}""#,
    );
    let v = &out.voice_chat[0];
    assert_eq!(v.mode, VoiceChatMode::Fireteam);
    assert!(v.voice_only);
    assert_eq!(v.client_num, 7);
    assert_eq!(v.custom_message, "go \u{2603}");
}

#[test]
fn vschat_plays_team_hq_message() {
    let mut rt = CGameRuntime::default();
    cmd(&mut rt, &format!(r#"cs {} "\n\Axe\t\1""#, CS_PLAYERS + 2));
    let out = cmd(&mut rt, "vschat 2 0");
    let v = &out.voice_chat[0];
    assert_eq!(v.mode, VoiceChatMode::Hq);
    assert_eq!(v.client_num, 2);
    assert_eq!(v.voice_id, "axis_hq_need_medic");
    assert_eq!(out.chat[0].text, "^7(HQ): ^3We need a Medic!");
    assert_eq!(out.chat[0].client_num, Some(2));

    // Out-of-range message ids are ignored.
    assert!(cmd(&mut rt, "vschat 2 99").is_empty());
}

#[test]
fn gamechat_unescapes_unicode_and_uses_local_client() {
    let mut rt = CGameRuntime::default();
    rt.state.local_client_num = 4;
    let out = cmd(&mut rt, "gamechat \"^7Bob^7: ^2hi \\u{9731}\x19\" 1");
    assert_eq!(out.chat.len(), 1);
    assert_eq!(out.chat[0].text, "^7Bob^7: ^2hi \u{2603}");
    assert_eq!(out.chat[0].client_num, Some(4));
    assert!(!out.chat[0].team_only);

    assert_eq!(unescape_unicode(r"a\u{65}b\u{7}c\u{}d"), "aAbcd");
    assert_eq!(unescape_unicode(r"x\u{123"), "x");
}

#[test]
fn tinfo_updates_teammate_overlay() {
    let mut rt = CGameRuntime::default();
    cmd(&mut rt, &format!(r#"cs {} "\n\Mate\t\2""#, CS_PLAYERS + 3));
    cmd(&mut rt, "tinfo 2 3 100 200 -50 98 0 45 7 -10 20 30 0 0 80");
    let mate = rt.state.team_info[&3];
    assert_eq!(mate.location, Vec3::new(100.0, 200.0, -50.0));
    assert_eq!(mate.health, 98);
    assert_eq!(mate.ping, 45);
    assert_eq!(rt.state.team_info[&7].health, 0);
    assert_eq!(rt.state.players[&3].ping, 45);

    // Out-of-range counts are rejected wholesale.
    cmd(&mut rt, "tinfo 99 1 0 0 0 1 0 0");
    assert_eq!(rt.state.team_info.len(), 2);
}

#[test]
fn entnfo_fills_command_map_entities() {
    let mut rt = CGameRuntime::default();
    cmd(&mut rt, "entnfo 1 1 0 10 -5 90 3 4 2 3 1");
    let ents = &rt.state.map_entities;
    assert_eq!(ents.len(), 2);
    assert_eq!(ents[0].kind, map_entity_type::PLAYER);
    assert_eq!(ents[0].team, Team::Axis);
    assert_eq!(ents[0].origin, Vec3::new(1280.0, -640.0, 0.0));
    assert_eq!(ents[0].yaw, Some(90));
    assert_eq!(ents[0].data, 3);
    assert_eq!(ents[1].kind, map_entity_type::CONSTRUCT);
    assert_eq!(ents[1].team, Team::Allies);
    assert_eq!(ents[1].yaw, None);
    assert_eq!(ents[1].data, 1);

    rt.state.command_map_layers = true;
    cmd(&mut rt, "entnfo 0 1 7 1 2 3 45 0");
    assert_eq!(
        rt.state.map_entities[0].origin,
        Vec3::new(128.0, 256.0, 384.0)
    );
    assert_eq!(rt.state.map_entities[0].yaw, Some(45));
}

#[test]
fn sc0_and_sc1_build_scoreboard() {
    let mut rt = CGameRuntime::default();
    cmd(&mut rt, &format!(r#"cs {} "\n\Ace\t\1""#, CS_PLAYERS + 4));
    cmd(&mut rt, "sc0 5 3 2 4 120 45 12 0 0 -1 2 80 20 3 0 1 -1");
    assert_eq!(rt.state.team_scores, [5, 3]);
    assert_eq!(rt.state.scores.len(), 2);
    assert_eq!(rt.state.scores[0].client_num, 4);
    assert_eq!(rt.state.scores[0].score, 120);
    assert_eq!(rt.state.scores[0].time_min, 12);
    assert_eq!(rt.state.scores[0].respawns_left, -1);
    assert_eq!(rt.state.players[&4].score, 120);
    assert_eq!(rt.state.players[&4].ping, 45);

    cmd(&mut rt, "sc1 1 9 10 0 1 0 0 -1");
    assert_eq!(rt.state.scores.len(), 3);
    assert_eq!(rt.state.scores[2].client_num, 9);
    assert_eq!(rt.state.team_scores, [5, 3], "sc1 keeps team scores");

    cmd(&mut rt, "sc0 0 0 0");
    assert!(rt.state.scores.is_empty(), "sc0 resets the list");
}

#[test]
fn remap_shader_emits_renderer_remap() {
    let mut rt = CGameRuntime::default();
    let out = cmd(&mut rt, "remapShader textures/a/b textures/a/c 1.5");
    let expected = CGameShaderRemap {
        old_shader: "textures/a/b".to_owned(),
        new_shader: "textures/a/c".to_owned(),
        time_offset: 1.5,
    };
    assert_eq!(out.shader_remaps, vec![expected.clone()]);
    assert_eq!(rt.state.shader_remaps["textures/a/b"], expected);

    // Wrong arity is ignored (`trap_Argc() == 4`).
    assert!(cmd(&mut rt, "remapShader a b").shader_remaps.is_empty());
}

#[test]
fn shaderstate_configstring_resolves_game_shader_names() {
    let mut rt = CGameRuntime::default();
    cmd(&mut rt, &format!("cs {} textures/x/old", CS_SHADERS));
    cmd(&mut rt, &format!("cs {} textures/x/new", CS_SHADERS + 1));
    let out = cmd(&mut rt, &format!(r#"cs {CS_SHADERSTATE} "0=1:2.5@""#));
    assert_eq!(
        out.shader_remaps,
        vec![CGameShaderRemap {
            old_shader: "textures/x/old".to_owned(),
            new_shader: "textures/x/new".to_owned(),
            time_offset: 2.5,
        }]
    );
    assert!(rt.state.shader_remaps.contains_key("textures/x/old"));
}

#[test]
fn bp_and_authmsg_reach_the_hud() {
    let mut rt = CGameRuntime::default();
    let out = cmd(&mut rt, r#"bp "^3Visit etlegacy.com""#);
    assert_eq!(out.alerts[0].channel, HudAlertChannel::Banner);
    assert_eq!(out.alerts[0].message, "^3Visit etlegacy.com");
    assert_eq!(
        rt.state.banner_print.as_deref(),
        Some("^3Visit etlegacy.com")
    );

    let out = cmd(&mut rt, r#"authMsg "Please log in""#);
    assert_eq!(out.alerts[0].channel, HudAlertChannel::CenterPrint);
    assert_eq!(out.alerts[0].duration_ms, 20_000);
}

#[test]
fn xpgain_queues_popup() {
    let mut rt = CGameRuntime::default();
    let out = cmd(&mut rt, r#"xpgain 2 3.000000 "reviving a teammate""#);
    assert_eq!(out.xp_gains.len(), 1);
    assert_eq!(out.xp_gains[0].skill, 2);
    assert_eq!(out.xp_gains[0].points, 3.0);
    assert_eq!(out.xp_gains[0].reason, "reviving a teammate");

    let out = cmd(&mut rt, r#"xpgain 0 -5.000000 "team kill""#);
    assert!(out.xp_gains[0].points < 0.0);
}

#[test]
fn complaint_prompts_and_status() {
    let mut rt = CGameRuntime::default();
    rt.state.server_time_ms = 1000;
    let out = cmd(&mut rt, "complaint 4");
    assert_eq!(
        out.prompts,
        vec![CGamePrompt::Complaint {
            client_num: 4,
            expires_at_ms: 21_000
        }]
    );
    assert_eq!(rt.state.complaint.unwrap().client_num, 4);

    let out = cmd(&mut rt, "complaint -1");
    assert_eq!(
        out.prompts,
        vec![CGamePrompt::ComplaintStatus {
            code: -1,
            message: "Your complaint has been filed".to_owned()
        }]
    );
    assert_eq!(rt.state.complaint.unwrap().expires_at_ms, 11_000);

    // Ignored outside GS_PLAYING.
    rt.state.match_info.game_state = etgold_cgame::GameStateKind::Warmup;
    assert!(cmd(&mut rt, "complaint 4").prompts.is_empty());
}

#[test]
fn reqforcespawn_opens_tapout_or_forces_it() {
    let mut rt = CGameRuntime::default();
    let out = cmd(&mut rt, "reqforcespawn");
    assert_eq!(
        out.prompts,
        vec![CGamePrompt::TapOut {
            last_man_standing: false
        }]
    );

    cmd(&mut rt, r#"cs 0 "\g_gametype\5\mapname\oasis""#);
    let out = cmd(&mut rt, "reqforcespawn");
    assert_eq!(
        out.prompts,
        vec![CGamePrompt::TapOut {
            last_man_standing: true
        }]
    );

    rt.state.instant_tapout = true;
    let out = cmd(&mut rt, "reqforcespawn");
    assert!(out.prompts.is_empty());
    assert_eq!(out.client_commands, vec!["forcetapout".to_owned()]);
}

#[test]
fn spawn_point_and_spawnserver_commands() {
    let mut rt = CGameRuntime::default();
    cmd(&mut rt, "setspawnpt 2");
    assert_eq!(rt.state.limbo.selected_spawn_point, 3);
    cmd(&mut rt, "getspawnpt 1 0 4");
    assert_eq!(rt.state.limbo.selected_spawn_point, 1);
    assert_eq!(rt.state.resolved_spawn_point, 4);
    cmd(&mut rt, "spawnserver");
    assert!(rt.state.server_respawning);
}

#[test]
fn team_restrictions_upgrade_range_and_version_configstrings() {
    let mut rt = CGameRuntime::default();
    cmd(
        &mut rt,
        &format!(
            r#"cs {CS_TEAMRESTRICTIONS} "\c0\-1\c1\50.\c2\-1\c3\-1\c4\2\w0\1\w1\-1\w2\10.-\w3\1\w4\-1\w5\-1\m\12""#
        ),
    );
    let r = &rt.state.team_restrictions;
    assert_eq!(r.max_classes[1], "50.");
    assert_eq!(r.max_players, 12);
    assert_eq!(TeamRestrictions::max_count(&r.max_classes[0], 7), 64);
    assert_eq!(TeamRestrictions::max_count(&r.max_classes[1], 7), 4);
    assert_eq!(TeamRestrictions::max_count(&r.max_machineguns, 15), 1);
    assert_eq!(TeamRestrictions::max_count(&r.max_classes[4], 7), 2);

    cmd(
        &mut rt,
        &format!(
            r#"cs {CS_UPGRADERANGE} "\bs\20,50,90,140\en\20,50,90,140\md\20,50,90,140\fo\20,50,90,140\lw\20,50,90,140\sd\30,60,100,160\cv\20,50,90,140""#
        ),
    );
    let table = rt.state.skill_levels.expect("upgrade range parsed");
    assert_eq!(table[0], [20, 50, 90, 140]);
    assert_eq!(table[5], [30, 60, 100, 160]);

    cmd(
        &mut rt,
        &format!(r#"cs {CS_VERSIONINFO} "ET Legacy v2.83.2""#),
    );
    assert_eq!(rt.state.version_info, "ET Legacy v2.83.2");
}
