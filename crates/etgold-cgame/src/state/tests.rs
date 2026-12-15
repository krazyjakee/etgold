use std::sync::Arc;

use etgold_net::{EntityState, Gamestate, PlayerState, Snapshot, Trajectory, TrajectoryType};
use etgold_physics::{ClipMap, EntityFlags, PERS_TEAM, PmType, STAT_HEALTH};
use glam::Vec3;

use super::autoswitch::handle_pickup_autoswitch;
use super::frame::{allow_free_look, sync_prediction_inputs};
use super::*;
use crate::bg_public::{EF_FAKEBMODEL, ET_MISSILE, ET_OID_TRIGGER, ET_PLAYER, WEAPON_RELOADING};
use crate::classes::Team;
use crate::engine_api::{
    CGameAudioEvent, CGameFrameInput, CGameModule, CGameOutput, CGameRenderEvent, CHAN_ITEM,
    HudAlertChannel, PopupIcon, RecordingEngineApi,
};
use crate::events::{EntityEvent, et_events_base};
use crate::objectives::{
    CS_CHARACTERS, CS_FIRETEAMS, CS_LEVEL_START_TIME, CS_MODELS, CS_OID_TRIGGERS, CS_PLAYERS,
    CS_SERVERINFO, CS_SKINS, CS_SOUNDS, CS_STRINGS, CS_VOTE_NO, CS_VOTE_STRING, CS_VOTE_TIME,
    CS_VOTE_YES, CS_WOLFINFO,
};
use crate::weapons::{WeaponId, WeaponSelectContext};

mod autoswitch;
mod frame;

#[test]
fn clearing_a_live_vote_does_not_start_a_blank_vote() {
    let mut state = CGameState::new();
    state.server_time_ms = 2500;
    let mut out = CGameOutput::new();
    state.apply_server_command(&format!(r#"cs {CS_VOTE_TIME} "2000""#), &mut out);
    state.apply_server_command(
        &format!(r#"cs {CS_VOTE_STRING} "Change map to norddal""#),
        &mut out,
    );
    assert!(state.active_vote.as_ref().unwrap().is_active(2500));
    for slot in [CS_VOTE_TIME, CS_VOTE_STRING, CS_VOTE_YES, CS_VOTE_NO] {
        state.apply_server_command(&format!(r#"cs {slot} """#), &mut out);
    }
    assert!(state.active_vote.is_none());
}

#[test]
fn cgame_runtime_lifecycle_decodes_gamestate_votes_fireteams_and_runs_frame() {
    let mut engine = RecordingEngineApi::default();
    engine.set_cvar("cg_errordecay", "100");
    engine.set_cvar("pmove_fixed", "1");

    let mut rt = CGameRuntime::default();
    rt.init(&mut engine).expect("init succeeds");

    let mut gs = Gamestate {
        client_num: 1,
        ..Gamestate::default()
    };
    gs.configstrings.insert(
        CS_SERVERINFO,
        r"\mapname\oasis\sv_hostname\ETGold Test\timelimit\20".to_owned(),
    );
    gs.configstrings
        .insert(CS_LEVEL_START_TIME, "1000".to_owned());
    gs.configstrings
        .insert(CS_WOLFINFO, r"\gamestate\0".to_owned());
    gs.configstrings
        .insert(CS_MODELS + 3, "models/weapons2/mp40/mp40.md3".to_owned());
    gs.configstrings
        .insert(CS_SOUNDS + 2, "sound/vo/general/axis_win.wav".to_owned());
    gs.configstrings.insert(
        CS_PLAYERS + 1,
        r"\n\^2PlayerOne\t\2\c\2\w\8\r\4\s\1321100".to_owned(),
    );
    gs.configstrings.insert(
        CS_PLAYERS + 2,
        r"\n\^1EnemyTwo\t\1\c\0\w\3\r\2\s\1000010".to_owned(),
    );
    gs.configstrings
        .insert(CS_FIRETEAMS, r"\id\0\t\2\l\1\m\1\p\0".to_owned());
    gs.configstrings
        .insert(CS_OID_TRIGGERS, "Old City Water Pump".to_owned());
    gs.configstrings.insert(CS_VOTE_TIME, "2000".to_owned());
    gs.configstrings
        .insert(CS_VOTE_STRING, "map goldrush".to_owned());
    gs.configstrings.insert(CS_VOTE_YES, "4".to_owned());
    gs.configstrings.insert(CS_VOTE_NO, "1".to_owned());

    rt.on_gamestate(&gs).expect("gamestate applied");
    assert_eq!(rt.state.match_info.map_name, "oasis");
    assert_eq!(rt.state.players.len(), 2);
    assert_eq!(rt.state.fireteams.len(), 1);
    assert_eq!(rt.state.objectives.len(), 1);
    assert_eq!(rt.state.active_vote.as_ref().map(|v| v.yes_votes), Some(4));

    let cmd_out = rt
        .on_server_command(r#"cp "Defend the Old City!""#)
        .expect("server cmd");
    assert_eq!(cmd_out.alerts.len(), 1);
    assert_eq!(
        rt.state.last_center_print.as_deref(),
        Some("Defend the Old City!")
    );

    // Ingest a snapshot containing a firing enemy entity.
    let enemy = EntityState {
        number: 2,
        client_num: 2,
        modelindex: 3,
        weapon: WeaponId::Mp40.as_i32(),
        event: EntityEvent::FireWeapon.as_raw(),
        pos: Trajectory {
            tr_type: TrajectoryType::Stationary,
            tr_base: Vec3::new(120.0, 0.0, 24.0),
            ..Trajectory::default()
        },
        ..EntityState::default()
    };
    let mut snap = Snapshot {
        server_time: 2500,
        message_num: 1,
        valid: true,
        player_state: PlayerState {
            client_num: 1,
            command_time: 2500,
            origin: Vec3::new(0.0, 0.0, 24.0),
            weapon: WeaponId::Thompson.as_i32(),
            ..PlayerState::default()
        },
        entities: vec![enemy],
        ..Snapshot::default()
    };
    snap.player_state.stats[0] = 100; // alive: first-person view with a viewmodel
    rt.on_snapshot(Arc::new(snap)).expect("snapshot accepted");

    let frame_out = rt
        .frame(
            &mut engine,
            CGameFrameInput {
                cg_time_ms: 2500,
                dt_sec: 1.0 / 60.0,
                ..CGameFrameInput::default()
            },
        )
        .expect("frame ok");

    assert!(
        frame_out
            .render
            .iter()
            .any(|r| matches!(r, CGameRenderEvent::CameraUpdate { .. }))
    );
    assert!(
        frame_out
            .render
            .iter()
            .any(|r| matches!(r, CGameRenderEvent::ViewModelUpdate { .. }))
    );
    assert!(
        frame_out
            .render
            .iter()
            .any(|r| matches!(r, CGameRenderEvent::EntitySync { entity_num: 2, .. }))
    );
    assert!(!frame_out.audio.is_empty());
    assert_eq!(engine.submitted_outputs.len(), 1);
}

#[test]
fn cpm_parses_the_popup_icon_type() {
    let mut state = CGameState::new();
    let mut out = CGameOutput::new();
    state.apply_server_command(r#"cpm "Axis captured the flag" 5"#, &mut out);
    state.apply_server_command(r#"cpm "plain""#, &mut out);
    state.apply_server_command(r#"cpm "bad" 99"#, &mut out);
    state.apply_server_command(r#"cpm "Bob disconnected" 0"#, &mut out);
    let icons: Vec<_> = out.alerts.iter().map(|a| a.icon).collect();
    assert_eq!(
        icons,
        vec![
            Some(PopupIcon::Objective),
            Some(PopupIcon::Message),
            Some(PopupIcon::Message),
            Some(PopupIcon::Disconnect),
        ]
    );
    assert!(
        out.alerts
            .iter()
            .all(|a| a.channel == HudAlertChannel::Popup)
    );
}

#[test]
fn tchat_carries_origin_and_location() {
    let mut state = CGameState::new();
    state.map_locations.load_map_entities(vec![
        vec![
            ("classname", "worldspawn"),
            ("mapcoordsmins", "-4200 4200"),
            ("mapcoordsmaxs", "4200 -4200"),
        ],
        vec![
            ("classname", "target_location"),
            ("message", "Water Pump"),
            ("origin", "100 200 30"),
        ],
    ]);
    let mut out = CGameOutput::new();
    state.apply_server_command(r#"tchat "^5go" 7 110 190 30"#, &mut out);
    state.apply_server_command(r#"tchat "^3[nol]wait" 7 110 190 30"#, &mut out);
    state.apply_server_command(r#"chat "^7foo: hi" 3"#, &mut out);
    assert_eq!(out.chat[0].origin, Some(Vec3::new(110.0, 190.0, 30.0)));
    assert_eq!(out.chat[0].location.as_deref(), Some("^3Water Pump"));
    assert!(out.chat[0].team_only);
    assert_eq!(out.chat[1].location, None);
    assert!(out.chat[1].origin.is_some());
    assert_eq!(
        (out.chat[2].origin, out.chat[2].location.as_deref()),
        (None, None)
    );

    // Map locations survive a new gamestate (they come from the map load).
    state.apply_gamestate(&Gamestate::default());
    assert!(state.map_locations.coords.is_some());
    assert_eq!(state.map_locations.locations.len(), 1);
}

#[test]
fn legacy_fireteam_configstrings_resolve_team_and_members() {
    use crate::objectives::{CS_FIRETEAMS, CS_PLAYERS};
    let mut state = CGameState::new();
    state.apply_configstring(CS_PLAYERS + 2, r"\n\Leader\t\1\c\0");
    state.apply_configstring(CS_PLAYERS + 5, r"\n\Member\t\1\c\1");
    state.apply_configstring(CS_FIRETEAMS + 4, r"\id\1\l\2\p\0\c\0000000000000024");
    let ft = &state.fireteams[&4];
    assert_eq!((ft.id, ft.name.as_str(), ft.team), (1, "Bruno", Team::Axis));
    assert_eq!(ft.members, vec![2, 5]);
    assert_eq!(state.players[&5].fireteam_id, Some(1));

    // Leader switches team: the fireteam follows (`CG_ParseFireteams` uses clientinfo).
    state.apply_configstring(CS_PLAYERS + 2, r"\n\Leader\t\2\c\0");
    assert_eq!(state.fireteams[&4].team, Team::Allies);
    assert_eq!(state.fireteams[&4].name, "Baker");

    // Member leaves, then the fireteam disbands (`id -1`).
    state.apply_configstring(CS_FIRETEAMS + 4, r"\id\1\l\2\p\0\c\0000000000000004");
    assert_eq!(state.players[&5].fireteam_id, None);
    assert_eq!(state.players[&2].fireteam_id, Some(1));
    state.apply_configstring(CS_FIRETEAMS + 4, r"\id\-1");
    assert!(state.fireteams.is_empty());
    assert_eq!(state.players[&2].fireteam_id, None);
}

/// `CG_TouchTriggerPrediction` runs every frame: next to an objective trigger the
/// predicted player reads "You are near <objective>".
#[test]
fn touching_an_objective_trigger_prints_you_are_near() {
    use crate::objectives::CS_OID_TRIGGERS;

    let mut rt = CGameRuntime::default();
    let mut gs = Gamestate {
        client_num: 0,
        ..Gamestate::default()
    };
    gs.configstrings
        .insert(CS_OID_TRIGGERS + 3, "the Old City Wall".to_owned());
    rt.on_gamestate(&gs).expect("gamestate");

    let snapshot = |trigger_x: f32| {
        let mut ps = PlayerState {
            command_time: 1000,
            ..PlayerState::default()
        };
        ps.stats[0] = 100;
        ps.mins = Vec3::new(-15.0, -15.0, -24.0);
        ps.maxs = Vec3::new(15.0, 15.0, 32.0);
        Snapshot {
            server_time: 1000,
            message_num: 1,
            valid: true,
            player_state: ps,
            entities: vec![EntityState {
                number: 80,
                e_type: ET_OID_TRIGGER,
                // An etpro fake brush model: a 32-unit box packed into `solid`
                // (`x | zd << 8 | (zu + 32) << 16`).
                e_flags: EF_FAKEBMODEL,
                solid: 16 | 16 << 8 | 48 << 16,
                team_num: 3,
                pos: Trajectory {
                    tr_type: TrajectoryType::Stationary,
                    tr_base: Vec3::new(trigger_x, 0.0, 0.0),
                    ..Trajectory::default()
                },
                ..EntityState::default()
            }],
            ..Snapshot::default()
        }
    };
    let clipmap = ClipMap::empty();
    for (message_num, x, near) in [(1, 60.0, true), (2, 400.0, false)] {
        let mut snap = snapshot(x);
        snap.message_num = message_num;
        snap.server_time = 1000 + message_num * 50;
        rt.on_snapshot(Arc::new(snap)).expect("snapshot");
        let out = rt
            .tick_frame(
                &clipmap,
                CGameFrameInput {
                    cg_time_ms: 1000 + message_num * 50,
                    ..CGameFrameInput::default()
                },
            )
            .expect("frame");
        let prints: Vec<_> = out
            .alerts
            .iter()
            .filter(|a| a.channel == HudAlertChannel::ObjectivePrint)
            .map(|a| a.message.as_str())
            .collect();
        if near {
            assert_eq!(prints, ["You are near the Old City Wall"], "x {x}");
        } else {
            assert!(prints.is_empty(), "x {x}: {prints:?}");
        }
    }
}

#[test]
fn game_profile_follows_the_server_and_converts_snapshots_and_usercmds() {
    use etgold_net::ProtocolProfile;

    use crate::objectives::CS_SYSTEMINFO;

    let gamestate = |cs: &[(u16, &str)]| Gamestate {
        configstrings: cs.iter().map(|&(i, v)| (i, v.to_owned())).collect(),
        ..Gamestate::default()
    };
    let mut rt = CGameRuntime::default();
    assert_eq!(rt.game_profile(), GameProfile::Legacy);

    rt.on_gamestate(&gamestate(&[(
        CS_SERVERINFO,
        "\\mapname\\oasis\\gamename\\etmain",
    )]))
    .unwrap();
    assert_eq!(rt.game_profile(), GameProfile::Etmain);
    assert_eq!(rt.prediction.pmove_config.game, GameProfile::Etmain);
    // snapshots are normalized, so the dispatcher stays on the internal numbering.
    assert_eq!(rt.events.profile(), ProtocolProfile::EtLegacy);

    // a vanilla snapshot is stored in the internal numbering.
    let mut ps = PlayerState {
        weapon: 31, // vanilla WP_MOBILE_MG42
        ..PlayerState::default()
    };
    ps.stats[0] = 100;
    ps.stats[5] = 0; // vanilla STAT_PLAYER_CLASS = PC_SOLDIER
    ps.stats[8] = 0; // vanilla STAT_XP
    rt.on_snapshot(Arc::new(Snapshot {
        server_time: 1000,
        message_num: 1,
        valid: true,
        player_state: ps,
        ..Snapshot::default()
    }))
    .unwrap();
    let snap_ps = &rt.interpolator.snap().unwrap().player_state;
    assert_eq!(snap_ps.weapon, 30);
    assert_eq!(snap_ps.stats[8], 20_000, "stamina slot, not the XP");
    // `usercmd_t.weapon` goes out in the vanilla numbering.
    rt.weapon_selection.weapon_select = 30;
    assert_eq!(rt.user_cmd_value().weapon, 31);
    rt.weapon_selection.weapon_select = 41; // WP_K43_SCOPE
    assert_eq!(rt.user_cmd_value().weapon, 43);

    // A map change to an ET:Legacy server switches back.
    rt.on_gamestate(&gamestate(&[(CS_SERVERINFO, "\\gamename\\legacy")]))
        .unwrap();
    assert_eq!(rt.game_profile(), GameProfile::Legacy);
    assert_eq!(rt.events.profile(), ProtocolProfile::EtLegacy);
    rt.weapon_selection.weapon_select = 41;
    assert_eq!(rt.user_cmd_value().weapon, 41);

    // No `gamename`: `fs_game` decides; the base game is etmain.
    rt.on_gamestate(&gamestate(&[(CS_SYSTEMINFO, "\\fs_game\\legacy")]))
        .unwrap();
    assert_eq!(rt.game_profile(), GameProfile::Legacy);
    rt.on_gamestate(&gamestate(&[
        (CS_SERVERINFO, "\\mapname\\oasis"),
        (CS_SYSTEMINFO, ""),
    ]))
    .unwrap();
    assert_eq!(rt.game_profile(), GameProfile::Etmain);

    // An ETGold Native server's own game module speaks the internal numbering whatever its
    // `gamename` / `fs_game`, including after later serverinfo updates.
    rt.on_gamestate(&gamestate(&[
        (CS_SERVERINFO, "\\mapname\\ironvalley\\gamename\\etmain"),
        (CS_SYSTEMINFO, "\\fs_game\\etmain\\etgold_profile\\native"),
    ]))
    .unwrap();
    assert_eq!(rt.game_profile(), GameProfile::Legacy);
    assert_eq!(rt.prediction.pmove_config.game, GameProfile::Legacy);
    rt.on_configstring(CS_SERVERINFO, "\\mapname\\ironvalley\\gamename\\etmain")
        .unwrap();
    assert_eq!(rt.game_profile(), GameProfile::Legacy);
    rt.weapon_selection.weapon_select = 41;
    assert_eq!(rt.user_cmd_value().weapon, 41);
}

#[test]
fn forced_set_mg_drop_moves_weapon_select_along() {
    // standing up from a deployed MG42 (47) switches to the MG42 (30) and the next
    // usercmd must ask for it instead of the set MG.
    let clipmap = ClipMap::empty();
    let mut rt = CGameRuntime::default();
    let mut ps = PlayerState {
        command_time: 1000,
        weapon: 47,
        ..PlayerState::default()
    };
    ps.stats[0] = 100;
    ps.weapons[0] = 1 << 30;
    ps.weapons[1] = 1 << (47 - 32);
    ps.ammoclip[30] = 150;
    rt.on_snapshot(Arc::new(Snapshot {
        server_time: 1000,
        message_num: 1,
        valid: true,
        player_state: ps,
        ..Snapshot::default()
    }))
    .unwrap();
    rt.weapon_selection.weapon_select = 47;
    rt.push_usercmd(UserCmd {
        server_time: 1008,
        weapon: 47,
        ..UserCmd::default()
    });
    rt.tick_frame(
        &clipmap,
        CGameFrameInput {
            cg_time_ms: 1008,
            ..CGameFrameInput::default()
        },
    )
    .unwrap();
    assert_eq!(rt.prediction.predicted_player_state().next_weapon, 30);
    assert_eq!(rt.weapon_selection.weapon_select, 30);
    assert_eq!(rt.weapon_selection.weapon_select_during_firing, 0);
    assert_eq!(rt.user_cmd_value().weapon, 30);
}

#[test]
fn ident_client_and_demo_playback_reach_usercmd_and_prediction() {
    let mut rt = CGameRuntime::default();
    assert_eq!(rt.user_cmd_value().ident_client, 0);
    rt.set_identify_client_request(17);
    assert_eq!(rt.user_cmd_value().ident_client, 17);

    assert!(!rt.demo_playback());
    rt.set_demo_playback(true);
    assert!(rt.demo_playback());
    assert!(rt.prediction.config.demo_playback);
    rt.set_demo_playback(false);
    assert!(!rt.prediction.config.demo_playback);
}

#[test]
fn prediction_inputs_follow_skills_charge_times_tag_connects_and_activate_lean() {
    use crate::objectives::{CS_CHARGETIMES, CS_TAGCONNECTS};

    let mut rt = CGameRuntime::default();
    rt.state
        .apply_configstring(CS_PLAYERS + 3, "n\\Medic\\t\\2\\c\\1\\s\\0123401");
    let mut ps = PlayerState {
        client_num: 3,
        ..PlayerState::default()
    };
    ps.persistant[PERS_TEAM] = 2;

    // Until `CS_CHARGETIMES` arrives the server-info / stock charge times apply.
    sync_prediction_inputs(&rt.state, &mut rt.prediction, &ps, &[]);
    let cfg = rt.prediction.pmove_config;
    assert_eq!(cfg.skills, [0, 1, 2, 3, 4, 0, 1]);
    assert_eq!(cfg.charge_times.soldier, 20_000);
    assert_eq!(rt.prediction.local_tag_parent, None);

    let times = concat!(
        "x0\\10000\\a0\\25000\\x1\\45000\\a1\\60000\\x2\\30000\\a2\\35000\\",
        "x3\\40000\\a3\\45000\\x4\\30000\\a4\\33000",
    );
    rt.state.apply_configstring(CS_CHARGETIMES, times);
    rt.state
        .apply_configstring(CS_TAGCONNECTS + 2, "3 120 tag_player");
    sync_prediction_inputs(&rt.state, &mut rt.prediction, &ps, &[]);
    let charge = rt.prediction.pmove_config.charge_times;
    assert_eq!(
        (charge.soldier, charge.medic, charge.engineer),
        (25_000, 60_000, 35_000)
    );
    assert_eq!((charge.fieldops, charge.covertops), (45_000, 33_000));
    assert_eq!(rt.prediction.local_tag_parent, Some(120));
    assert_eq!(
        rt.state.tag_names.get(&3).map(String::as_str),
        Some("tag_player")
    );

    // Axis uses the `x` keys; spectators keep the last playing team's times.
    ps.persistant[PERS_TEAM] = 1;
    sync_prediction_inputs(&rt.state, &mut rt.prediction, &ps, &[]);
    assert_eq!(rt.prediction.pmove_config.charge_times.soldier, 10_000);
    ps.persistant[PERS_TEAM] = 3;
    sync_prediction_inputs(&rt.state, &mut rt.prediction, &ps, &[]);
    assert_eq!(rt.prediction.pmove_config.charge_times.soldier, 10_000);

    // `cg_activateLean` reaches `pm->activateLean`.
    assert!(!rt.prediction.pmove_config.activate_lean);
    rt.update_cvars(&|name| (name == "cg_activateLean").then(|| "1".to_owned()));
    assert!(rt.prediction.pmove_config.activate_lean);
}

#[test]
fn scripted_dlights_screen_fade_and_target_effect_run_and_reset() {
    use crate::objectives::{CS_DLIGHTS, CS_SCREENFADE, CS_TARGETEFFECT};

    let mut engine = RecordingEngineApi::default();
    let mut rt = CGameRuntime::default();
    rt.init(&mut engine).expect("init succeeds");
    let mut gs = Gamestate {
        client_num: 1,
        ..Gamestate::default()
    };
    gs.configstrings
        .insert(CS_SOUNDS + 2, "sound/world/alarm_01.wav".to_owned());
    gs.configstrings
        .insert(CS_DLIGHTS + 1, "70 az 0 2 0".to_owned());
    gs.configstrings
        .insert(CS_SCREENFADE, "1 2000 1000".to_owned());
    gs.configstrings
        .insert(CS_TARGETEFFECT, "stone/rubble".to_owned());
    rt.on_gamestate(&gs).expect("gamestate applied");
    assert_eq!(rt.state.target_effect, "stone/rubble");
    assert_eq!(rt.state.dlight_styles.len(), 1);

    let alarm = EntityState {
        number: 70,
        constant_light: 0x00ff_00ff,
        pos: Trajectory {
            tr_type: TrajectoryType::Stationary,
            tr_base: Vec3::new(64.0, 0.0, 96.0),
            ..Trajectory::default()
        },
        ..EntityState::default()
    };
    let mut snap = Snapshot {
        server_time: 2500,
        message_num: 1,
        valid: true,
        player_state: PlayerState {
            client_num: 1,
            command_time: 2500,
            ..PlayerState::default()
        },
        entities: vec![alarm],
        ..Snapshot::default()
    };
    snap.player_state.stats[0] = 100;
    rt.on_snapshot(Arc::new(snap)).expect("snapshot accepted");
    let mut frame = |rt: &mut CGameRuntime, time| {
        rt.frame(
            &mut engine,
            CGameFrameInput {
                cg_time_ms: time,
                dt_sec: 0.1,
                ..CGameFrameInput::default()
            },
        )
        .expect("frame ok")
    };
    let light = |out: &CGameOutput| {
        out.render.iter().find_map(|r| match r {
            CGameRenderEvent::ScriptedLight {
                entity_num: 70,
                origin,
                color,
                intensity,
                ..
            } => Some((*origin, *color, *intensity)),
            _ => None,
        })
    };
    let fade = |out: &CGameOutput| {
        out.render.iter().find_map(|r| match r {
            CGameRenderEvent::ScreenFade { alpha } => Some(*alpha),
            _ => None,
        })
    };

    let out = frame(&mut rt, 2500);
    let (origin, color, intensity) = light(&out).expect("scripted dlight");
    assert_eq!(origin, Vec3::new(64.0, 0.0, 96.0));
    assert_eq!(color, [1.0, 0.0, 1.0]);
    assert!(intensity > 1.7, "starts on 'z': {intensity}");
    // The fade moves 100 ms / 1000 ms toward black each frame until it ends at 3000.
    assert!((fade(&out).expect("fade") - 0.1).abs() < 1e-4);
    let out = frame(&mut rt, 2550);
    assert!(
        light(&out).expect("light").2 < intensity,
        "the style animates"
    );
    assert!((fade(&out).expect("fade") - 0.2).abs() < 1e-4);
    assert_eq!(fade(&frame(&mut rt, 3001)), Some(1.0));

    // A map change (or disconnect) clears every scripted visual.
    rt.on_gamestate(&Gamestate::default()).expect("gamestate");
    assert_eq!(rt.screen_fade.alpha(), 0.0);
    assert!(rt.state.dlight_styles.is_empty());
    assert!(rt.state.target_effect.is_empty());
}

#[test]
fn prediction_cvars_are_live_after_init() {
    let mut engine = RecordingEngineApi::default();
    let mut rt = CGameRuntime::default();
    rt.init(&mut engine).expect("init succeeds");
    assert!(!rt.prediction.pmove_config.pmove_fixed);

    let cvars = |name: &str| -> Option<String> {
        let v = match name {
            "pmove_fixed" => "1",
            "pmove_msec" => "50",
            "cg_errordecay" => "250",
            "cg_optimizePrediction" => "1",
            "cg_nopredict" => "1",
            "cg_showmiss" => "3",
            _ => return None,
        };
        Some(v.to_owned())
    };
    rt.update_cvars(&cvars);
    assert!(rt.prediction.pmove_config.pmove_fixed);
    assert_eq!(
        rt.prediction.pmove_config.pmove_msec, 33,
        "clamped to 8..=33"
    );
    assert_eq!(rt.prediction.error_decay_ms, 250);
    assert!(rt.prediction.config.optimize_prediction);
    assert!(rt.prediction.config.no_predict);
    assert_eq!(rt.prediction.config.show_miss, 3);

    // Unset cvars keep the current values.
    rt.update_cvars(&|_| None);
    assert!(rt.prediction.pmove_config.pmove_fixed);
    assert_eq!(rt.prediction.error_decay_ms, 250);
}

#[test]
fn modinfo_physics_settings_do_not_leak_to_the_next_server() {
    use crate::objectives::CS_MODINFO;

    let mut rt = CGameRuntime::default();
    let mut legacy = Gamestate::default();
    legacy
        .configstrings
        .insert(CS_MODINFO, r"\fp\1\fpv\125\pd\1".to_owned());
    rt.on_gamestate(&legacy).expect("gamestate");
    let cfg = rt.prediction.pmove_config;
    assert!(cfg.fixed_physics);
    assert_eq!((cfg.fixed_physics_fps, cfg.pronedelay), (125, 1));

    // Vanilla 2.60b `etmain` has no `CS_MODINFO` at all.
    rt.on_gamestate(&Gamestate::default()).expect("gamestate");
    let cfg = rt.prediction.pmove_config;
    assert!(!cfg.fixed_physics);
    assert_eq!(cfg.pronedelay, 0);
}

#[test]
fn map_splines_reach_interpolation_and_prediction() {
    let mut rt = CGameRuntime::default();
    let lump: [&[(&str, &str)]; 3] = [
        &[("classname", "worldspawn")],
        &[
            ("classname", "info_train_spline_main"),
            ("targetname", "a"),
            ("target", "b"),
            ("origin", "0 0 0"),
        ],
        &[
            ("classname", "info_train_spline_main"),
            ("targetname", "b"),
            ("origin", "0 256 0"),
        ],
    ];
    rt.load_map_splines(lump.iter().map(|e| e.iter().copied()));
    assert_eq!(rt.interpolator.splines().len(), 2);
    let shared = Arc::ptr_eq(rt.interpolator.splines(), &rt.prediction.splines);
    assert!(shared);
    // Prediction resets (map restart) keep the map's splines.
    rt.prediction.reset();
    assert_eq!(rt.prediction.splines.len(), 2);
}

#[test]
fn objective_skin_and_character_configstrings_reach_cgame_state() {
    // `CS_CUSTMOTD`, `CS_FILTERCAMS`, `CS_STRINGS`, `CS_SKINS`,
    // `CS_CHARACTERS` and the `ch` key are kept for the HUD and demo playback.
    let mut state = CGameState::new();
    state.apply_configstring(crate::objectives::CS_CUSTMOTD, "Welcome");
    state.apply_configstring(39, "1"); // CS_FILTERCAMS
    state.apply_configstring(CS_STRINGS + 2, "the Gold");
    state.apply_configstring(CS_SKINS + 3, "models/mapobjects/tanks/tank.skin");
    state.apply_configstring(CS_CHARACTERS + 1, "characters/temperate/axis/soldier.char");
    state.apply_configstring(crate::objectives::CS_PLAYERS + 4, r"\n\Hans\t\1\c\0\ch\1");
    assert_eq!(
        state.objective_cs.motd_lines().collect::<Vec<_>>(),
        ["Welcome"]
    );
    assert!(state.objective_cs.filter_cams);
    assert_eq!(
        state.cs_strings.get(&2).map(String::as_str),
        Some("the Gold")
    );
    assert_eq!(
        state.model_skins.get(&3).map(String::as_str),
        Some("models/mapobjects/tanks/tank.skin")
    );
    assert_eq!(state.players[&4].character, Some(1));
    assert!(state.characters.contains_key(&1));
    state.apply_configstring(CS_SKINS + 3, "");
    assert!(state.model_skins.is_empty());
}

#[test]
fn auto_triggering_speakers_play_on_chan_item_with_a_random_wait() {
    // `CG_Speaker`: `clientNum` != 0 auto-triggers `eventParm` every
    // `frame * 100 + clientNum * 100 * crandom()` ms.
    let mut rt = CGameRuntime::default();
    let mut gs = Gamestate {
        client_num: 1,
        ..Gamestate::default()
    };
    gs.configstrings
        .insert(CS_SOUNDS + 2, "sound/world/bird.wav".to_owned());
    rt.on_gamestate(&gs).expect("gamestate");
    let speaker = EntityState {
        number: 40,
        e_type: 7, // ET_SPEAKER
        client_num: 2,
        frame: 50,
        event_parm: 2 + crate::events::GAMESOUND_MAX,
        ..EntityState::default()
    };
    let clipmap = ClipMap::empty();
    let mut plays = Vec::new();
    for (i, t) in [1000, 1050, 7000].into_iter().enumerate() {
        rt.on_snapshot(Arc::new(Snapshot {
            server_time: t,
            message_num: i as i32 + 1,
            valid: true,
            entities: vec![speaker],
            ..Snapshot::default()
        }))
        .expect("snap");
        let out = rt
            .tick_frame(
                &clipmap,
                CGameFrameInput {
                    cg_time_ms: t,
                    ..CGameFrameInput::default()
                },
            )
            .expect("frame");
        plays.push(out.audio.iter().any(|a| {
            matches!(a, CGameAudioEvent::ChannelSound { channel: CHAN_ITEM, entity_num: 40, sound_path, .. }
                if sound_path.as_ref() == "sound/world/bird.wav")
        }));
    }
    // Plays at once, waits 5000 +- 200 ms, then plays again.
    assert_eq!(plays, [true, false, true]);
}

#[test]
fn skill_rating_modinfo_does_not_leak_to_vanilla_etmain() {
    use crate::objectives::CS_MODINFO;

    let mut rt = CGameRuntime::default();
    let mut legacy = Gamestate::default();
    legacy
        .configstrings
        .insert(CS_MODINFO, r"\X\0\R\2\M\0.540\MV\1".to_owned());
    rt.on_gamestate(&legacy).expect("legacy gamestate");
    assert_eq!(rt.state.skill_rating.enabled, 2);
    assert!((rt.state.skill_rating.map_prob - 0.54).abs() < 1e-6);

    rt.on_server_command("sra 54.2 45.8 23.5 18.0")
        .expect("sra");
    rt.on_server_command("sc0 1 2 2 5 120 40 10 0 0 -1 9 80 55 8 0 0 -1")
        .expect("sc0");
    rt.on_server_command("imsr 0 0 0 0 0 0 0 0 0 0 23.5 0.45")
        .expect("imsr");
    assert_eq!(rt.state.skill_rating.client_rating(5), Some(23.5));
    assert_eq!(rt.state.skill_rating.client_rating(9), Some(18.0));
    assert_eq!(rt.state.skill_rating.debrief_rating(5), Some((23.5, 0.45)));

    // Vanilla 2.60b `etmain` sends no `CS_MODINFO`; all rating state resets cleanly.
    rt.on_gamestate(&Gamestate::default())
        .expect("vanilla gamestate");
    assert!(!rt.state.skill_rating.is_enabled());
    assert_eq!(rt.state.skill_rating.map_prob, 0.0);
    assert_eq!(rt.state.skill_rating.axis_prob, 0.0);
    assert_eq!(rt.state.skill_rating.allies_prob, 0.0);
    assert!(rt.state.skill_rating.sorted_ratings.is_empty());
    assert!(rt.state.skill_rating.client_ratings.is_empty());
    assert!(rt.state.skill_rating.debrief_ratings.is_empty());

    // Subsequent `sra` / `imsr` are ignored when `R == 0`.
    rt.on_server_command("sra 60.0 40.0 30.0").expect("sra");
    rt.on_server_command("imsr 30.0 1.0").expect("imsr");
    assert!(rt.state.skill_rating.sorted_ratings.is_empty());
    assert!(rt.state.skill_rating.debrief_ratings.is_empty());
}

#[test]
fn sra_sr_sc0_sc1_and_imsr_server_commands_populate_cgame_state() {
    let mut state = CGameState::new();
    let mut out = CGameOutput::new();

    state.apply_server_command(r"cs 40 \R\2\M\0.475", &mut out);
    assert_eq!(state.skill_rating.enabled, 2);
    assert!((state.skill_rating.map_prob - 0.475).abs() < 1e-6);

    // ET:Legacy wire order: `sra` arrives before `sc0` + `sc1`.
    state.apply_server_command("sra 49.5 50.5 25.25 19.75 14.0", &mut out);
    state.apply_server_command("sc0 2 1 2 6 300 35 15 0 0 -1 3 150 50 12 0 0 -1", &mut out);
    state.apply_server_command("sc1 1 8 90 60 5 0 0 -1", &mut out);
    assert!((state.skill_rating.axis_prob - 49.5).abs() < 1e-4);
    assert!((state.skill_rating.allies_prob - 50.5).abs() < 1e-4);
    assert_eq!(state.skill_rating.client_rating(6), Some(25.25));
    assert_eq!(state.skill_rating.client_rating(3), Some(19.75));
    assert_eq!(state.skill_rating.client_rating(8), Some(14.0));

    // Legacy 2.76 `sr` arriving after `sc0`/`sc1` also remaps existing scores.
    state.apply_server_command("sr 51.0 49.0 26.0 +0.75 19.0 -0.75 14.5 +0.5", &mut out);
    assert_eq!(state.skill_rating.client_rating(6), Some(26.0));
    assert_eq!(state.skill_rating.client_rating(3), Some(19.0));
    assert_eq!(state.skill_rating.client_rating(8), Some(14.5));

    // `imsr` stores per-slot `(rating, delta)`.
    state.apply_server_command("imsr 10.0 0.0 11.0 0.1 12.0 -0.2 19.5 -0.25", &mut out);
    assert_eq!(state.skill_rating.debrief_rating(3), Some((19.5, -0.25)));

    // Turning off `R` via `cs 40` clears active skill rating data.
    state.apply_server_command(r"cs 40 \R\0", &mut out);
    assert!(!state.skill_rating.is_enabled());
    assert_eq!(state.skill_rating.client_rating(6), None);
    assert_eq!(state.skill_rating.debrief_rating(3), None);
}

#[test]
fn native_client_slots_64_to_127_flow_through_scores_tinfo_and_cast() {
    use crate::objectives::CS_PLAYERS_EXT;

    let mut state = CGameState::new();
    let mut out = CGameOutput::new();

    // Slot 95 = CS_PLAYERS_EXT + 31.
    state.apply_configstring(CS_PLAYERS_EXT + 31, r"\n\Native95\t\2\c\1\sc\1");
    assert_eq!(
        state.players.get(&95).map(|p| p.clean_name.as_str()),
        Some("Native95")
    );
    assert!(state.cast.is_shoutcaster(95));

    // Scoreboard `sc0` must preserve client_num 95 (not clamp to 0 or drop).
    state.apply_server_command("sc0 10 20 1 95 450 38 14 0 0 -1", &mut out);
    assert_eq!(state.scores.len(), 1);
    assert_eq!(state.scores[0].client_num, 95);
    assert_eq!(state.scores[0].score, 450);
    assert_eq!(state.players[&95].score, 450);
    assert_eq!(state.players[&95].ping, 38);

    // `tinfo` must retain teammate slot 95.
    state.apply_server_command("tinfo 1 95 128 -256 64 92 0 41", &mut out);
    assert_eq!(state.team_info[&95].health, 92);
    assert_eq!(state.team_info[&95].ping, 41);
    assert_eq!(state.players[&95].ping, 41);
}

#[test]
fn on_snapshot_shares_arc_on_legacy_and_copy_on_writes_only_on_etmain() {
    let mut legacy_rt = CGameRuntime::default();
    let mut legacy_gs = Gamestate::default();
    legacy_gs
        .configstrings
        .insert(0, r"\gamename\legacy\sv_hostname\Legacy".to_owned());
    legacy_rt.on_gamestate(&legacy_gs).unwrap();
    assert!(legacy_rt.game_profile().is_legacy());

    let shared_legacy = Arc::new(Snapshot {
        server_time: 1000,
        message_num: 1,
        valid: true,
        ..Snapshot::default()
    });
    legacy_rt
        .on_snapshot(Arc::clone(&shared_legacy))
        .expect("legacy snapshot");
    let stored_legacy = legacy_rt
        .interpolator
        .snap_arc()
        .expect("interpolator stored arc");
    assert!(
        Arc::ptr_eq(&shared_legacy, stored_legacy),
        "ET:Legacy / Native must share the decoded Arc<Snapshot> without deep cloning"
    );

    // Vanilla etmain mutates the snapshot via `Arc::make_mut` without modifying the caller's Arc.
    let mut etmain_rt = CGameRuntime::default();
    let mut etmain_gs = Gamestate::default();
    etmain_gs
        .configstrings
        .insert(0, r"\gamename\etmain\sv_hostname\Vanilla".to_owned());
    etmain_rt.on_gamestate(&etmain_gs).unwrap();
    assert!(!etmain_rt.game_profile().is_legacy());

    let shared_etmain = Arc::new(Snapshot {
        server_time: 1000,
        message_num: 1,
        valid: true,
        ..Snapshot::default()
    });
    etmain_rt
        .on_snapshot(Arc::clone(&shared_etmain))
        .expect("etmain snapshot");
    let stored_etmain = etmain_rt
        .interpolator
        .snap_arc()
        .expect("interpolator stored normalized arc");
    assert!(
        !Arc::ptr_eq(&shared_etmain, stored_etmain),
        "vanilla etmain must copy-on-write so SnapshotHistory retains wire values"
    );
}

#[test]
fn gamestate_and_configstrings_populate_territory_overlay_capture_zone_and_announcements() {
    use crate::objectives::CS_PLAYERS;
    use crate::territory::{
        CS_TERRITORY_CAPPOINTS_BASE, CS_TERRITORY_LINKS_BASE, CS_TERRITORY_META,
        CS_TERRITORY_REGIONS_BASE, REGION_FLAG_CONTESTED, REGION_FLAG_CUT_OFF,
        REGION_FLAG_HQ_ALLIES, REGION_FLAG_HQ_AXIS, TerritoryPreset,
    };

    let mut runtime = CGameRuntime::default();
    let mut gs = Gamestate {
        client_num: 1,
        ..Gamestate::default()
    };
    gs.configstrings
        .insert(CS_PLAYERS + 1, r"\n\AlliedLead\t\2\c\0".to_owned());
    gs.configstrings.insert(
        CS_TERRITORY_META,
        "v=1;m=0;rc=3;lc=2;at=0;lt=0;as=10;ls=20;af=-1;w=0;wh=0:0".to_owned(),
    );
    let initial_regions = format!(
        "0,axis_hq,Axis Base,1,1,100,{REGION_FLAG_HQ_AXIS},-2000,0,64,512,512,1,0,1|\
         1,mid,Central Bridge,2,2,100,{REGION_FLAG_CONTESTED},0,0,64,512,512,0,1,1|\
         2,allies_hq,Allies Base,2,2,100,{REGION_FLAG_HQ_ALLIES},2000,0,64,512,512,0,1,1"
    );
    gs.configstrings
        .insert(CS_TERRITORY_REGIONS_BASE, initial_regions);
    gs.configstrings
        .insert(CS_TERRITORY_LINKS_BASE, "0-1,1-2".to_owned());
    gs.configstrings.insert(
        CS_TERRITORY_CAPPOINTS_BASE,
        "1,0,A,2,1,30,100,1000,0,0,64,256".to_owned(),
    );

    runtime.on_gamestate(&gs).expect("apply gamestate");
    assert!(runtime.state.territory.is_active());
    let overlay = runtime.state.territory.map_overlay();
    assert_eq!(overlay.mode, TerritoryPreset::Territory);
    assert_eq!(overlay.regions.len(), 3);
    assert_eq!(overlay.links.len(), 2);
    assert_eq!(overlay.capture_points.len(), 1);
    assert_eq!(overlay.axis_score, 10);
    assert_eq!(overlay.allies_score, 20);

    // Local player inside capture point A at t=3000ms (2s after stamp 1000ms @ +10%/s).
    let zone = runtime
        .state
        .update_territory_hud(Vec3::new(32.0, 0.0, 64.0), Team::Allies, 3000)
        .expect("local player inside capture zone")
        .clone();
    assert_eq!(zone.region_name, "Central Bridge");
    assert_eq!(zone.point_name, "A");
    assert_eq!(zone.progress_pct, 50);
    assert!(zone.contested);
    assert_eq!(runtime.state.active_capture_zone.as_ref(), Some(&zone));

    // Incremental `cs` server command flips Central Bridge to Axis and marks Allies HQ cut-off.
    runtime.state.server_time_ms = 5000;
    let flipped_regions = format!(
        "0,axis_hq,Axis Base,1,1,100,{REGION_FLAG_HQ_AXIS},-2000,0,64,512,512,1,0,1|\
         1,mid,Central Bridge,1,1,100,0,0,0,64,512,512,1,0,1|\
         2,allies_hq,Allies Base,2,2,100,{},2000,0,64,512,512,0,1,1",
        REGION_FLAG_HQ_ALLIES | REGION_FLAG_CUT_OFF
    );
    let cmd = format!("cs {CS_TERRITORY_REGIONS_BASE} \"{flipped_regions}\"");
    let _ = runtime
        .on_server_command(&cmd)
        .expect("apply cs territory update");

    let mut out = CGameOutput::new();
    runtime.update_territory_after_frame(&mut out);
    assert!(
        out.alerts
            .iter()
            .any(|a| a.message.contains("Central Bridge") && a.message.contains("lost")),
        "expected RegionLost alert for local Allied player, got {:?}",
        out.alerts
    );
    assert!(
        out.audio.iter().any(|a| matches!(
            a,
            CGameAudioEvent::Global { sound_path, .. }
                if &**sound_path == "allies_hq_objective_lost"
        )),
        "expected the Allied HQ 'objective lost' voice line, got {:?}",
        out.audio
    );
    assert!(
        out.alerts
            .iter()
            .any(|a| a.message.contains("Allies Base") && a.message.contains("cut off")),
        "expected RegionCutOff alert, got {:?}",
        out.alerts
    );

    // Reset clears territory state and active capture zone cleanly.
    runtime.state.reset();
    assert!(!runtime.state.territory.is_active());
    assert!(runtime.state.active_capture_zone.is_none());
}

#[test]
fn vehicle_def_configstrings_decode_verify_hash_and_degrade_gracefully() {
    use etgold_net::{VehicleDefWireEntry, encode_vehicle_def_configstrings};
    use etgold_physics::{
        BUILTIN_TANK_VEHICLE_TOML, BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML, VehicleDefId,
        format_vehicle_def_hash,
    };

    const JEEP_TOML: &str = r#"
schema_version = 1
name = "jeep"
display_name = "Scout Jeep"
class = "wheeled"

[hull]
mins = [-72.0, -32.0, 0.0]
maxs = [72.0, 32.0, 60.0]
ground_clearance = 14.0

[handling]
max_forward_speed = 500.0
max_reverse_speed = 150.0
acceleration = 340.0
brake_decel = 440.0
rolling_drag = 1.2
lateral_grip = 9.0
turn_rate_deg_per_sec = 88.0
max_steer_angle_deg = 34.0
wheel_radius = 15.0
step_height = 20.0
max_climb_deg = 32.0

[suspension]
probes = [[50.0, 24.0], [50.0, -24.0], [-50.0, 24.0], [-50.0, -24.0]]
sag = 6.0
travel = 10.0
droop = 10.0
damping = 0.4
tilt_rate = 11.0

[health]
max_health = 160

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [6.0, 12.0, 28.0]
eye_offset = [0.0, 0.0, 24.0]
pitch_min_deg = -35.0
pitch_max_deg = 35.0
exit_local_offset = [10.0, 64.0, 0.0]

[render]
model_lod0 = "models/vehicles/jeep_lod0.glb"
"#;

    let jeep_hash = format_vehicle_def_hash(JEEP_TOML);
    let entries = vec![
        VehicleDefWireEntry {
            id: 0,
            name: "tank".to_owned(),
            vfs_path: "vehicles/tank.vehicle.toml".to_owned(),
            content_hash: format_vehicle_def_hash(BUILTIN_TANK_VEHICLE_TOML),
        },
        VehicleDefWireEntry {
            id: 1,
            name: "transport_truck".to_owned(),
            vfs_path: "vehicles/transport_truck.vehicle.toml".to_owned(),
            content_hash: format_vehicle_def_hash(BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML),
        },
        VehicleDefWireEntry {
            id: 2,
            name: "jeep".to_owned(),
            vfs_path: "vehicles/jeep.vehicle.toml".to_owned(),
            content_hash: jeep_hash.clone(),
        },
        VehicleDefWireEntry {
            id: 3,
            name: "missing_halftrack".to_owned(),
            vfs_path: "vehicles/missing_halftrack.vehicle.toml".to_owned(),
            content_hash: "0123456789abcdef".to_owned(),
        },
    ];
    let chunks = encode_vehicle_def_configstrings(&entries).expect("encode vehicle defs");

    let mut gs = Gamestate::default();
    for (idx, payload) in chunks {
        gs.configstrings.insert(idx, payload);
    }

    let mut rt = CGameRuntime::default();
    rt.on_gamestate(&gs).expect("apply gamestate");
    assert_eq!(rt.state.vehicle_def_wire_entries, entries);

    // Matching hash loads built-ins + jeep, while missing file degrades gracefully.
    let report = rt.load_vehicle_defs(true, |path| match path {
        "vehicles/jeep.vehicle.toml" => Some(JEEP_TOML.to_owned()),
        _ => None,
    });
    assert_eq!(report.loaded, 3);
    assert_eq!(report.skipped, 1);
    assert_eq!(
        rt.state
            .vehicle_defs
            .get(VehicleDefId(2))
            .map(|d| d.display_name.as_str()),
        Some("Scout Jeep")
    );
    assert!(rt.state.vehicle_defs.get(VehicleDefId(3)).is_none());

    // Tampered TOML with mismatched hash is rejected under hash verification.
    let tampered = JEEP_TOML.replace("max_forward_speed = 500.0", "max_forward_speed = 999.0");
    let bad_report = rt.load_vehicle_defs(true, |path| match path {
        "vehicles/jeep.vehicle.toml" => Some(tampered.clone()),
        _ => None,
    });
    assert_eq!(bad_report.loaded, 2);
    assert_eq!(bad_report.skipped, 2);
    assert!(rt.state.vehicle_defs.get(VehicleDefId(2)).is_none());
    assert!(rt.state.vehicle_defs.get(VehicleDefId::TANK).is_some());
    assert!(
        rt.state
            .vehicle_defs
            .get(VehicleDefId::TRANSPORT_TRUCK)
            .is_some()
    );

    // Direct register helper enforces expected_hash cleanly.
    assert!(
        rt.state
            .register_vehicle_def_toml(VehicleDefId(2), &tampered, Some(&jeep_hash))
            .is_err()
    );
    assert!(
        rt.state
            .register_vehicle_def_toml(VehicleDefId(2), JEEP_TOML, Some(&jeep_hash))
            .is_ok()
    );
}

#[test]
fn community_mod_serverinfo_flags_and_mapvote_commands_wire_cleanly() {
    use crate::objectives::{CS_SERVERINFO, CS_SYSTEMINFO};

    let mut rt = CGameRuntime::default();
    let mut gs = Gamestate::default();
    gs.configstrings.insert(
        CS_SERVERINFO,
        r"\gamename\silent\mod_version\0.9.0\g_misc\32\g_doubleJumpHeight\1.5\mapname\oasis"
            .to_owned(),
    );
    gs.configstrings
        .insert(CS_SYSTEMINFO, r"\fs_game\silent".to_owned());
    rt.on_gamestate(&gs).unwrap();

    assert_eq!(rt.game_profile(), GameProfile::Silent);
    assert_eq!(rt.state.mod_flags.mod_version.as_deref(), Some("0.9.0"));
    assert!(rt.state.mod_flags.double_jump);
    assert!((rt.state.mod_flags.double_jump_height - 1.5).abs() < 1e-4);

    // Intermission mapvote & live tally & private message commands.
    let mut out = CGameOutput::default();
    rt.state
        .apply_server_command("mapvote oasis goldrush radar", &mut out);
    assert!(rt.state.map_vote.active);
    assert_eq!(rt.state.map_vote.candidates.len(), 3);
    assert_eq!(rt.state.map_vote.candidates[1].map_name, "goldrush");

    rt.state.apply_server_command("mvt 2 5 1", &mut out);
    assert_eq!(rt.state.map_vote.candidates[0].votes, 2);
    assert_eq!(rt.state.map_vote.candidates[1].votes, 5);
    assert_eq!(rt.state.map_vote.candidates[2].votes, 1);

    rt.state
        .apply_server_command("pm \"Hello from admin\"", &mut out);
    assert!(
        out.chat
            .iter()
            .any(|c| c.text.contains("[PM]") && c.text.contains("Hello from admin"))
    );

    // ETPro flags parse `b_anticheat` and `b_fixedphysics`.
    let mut etpro_gs = Gamestate::default();
    etpro_gs.configstrings.insert(
        CS_SERVERINFO,
        r"\gamename\etpro\etpro_version\3.2.6\b_anticheat\1\b_fixedphysics\1\b_fixedphysicsfps\125\b_sv_hitsounds\1".to_owned(),
    );
    rt.on_gamestate(&etpro_gs).unwrap();
    assert_eq!(rt.game_profile(), GameProfile::Etpro);
    assert!(rt.state.mod_flags.b_anticheat);
    assert_eq!(rt.state.mod_flags.b_fixedphysics, Some(true));
    assert_eq!(rt.state.mod_flags.b_fixedphysics_fps, Some(125));
    assert!(rt.state.mod_flags.b_sv_hitsounds);
    let cfg = rt.prediction.pmove_config;
    assert!(cfg.fixed_physics);
    assert_eq!(cfg.fixed_physics_fps, 125);
}

#[test]
fn etpro_without_fixed_physics_flag_predicts_stock_physics() {
    use crate::objectives::CS_SERVERINFO;

    let mut rt = CGameRuntime::default();
    let mut gs = Gamestate::default();
    gs.configstrings.insert(
        CS_SERVERINFO,
        r"\gamename\etpro\etpro_version\3.2.6\mapname\oasis".to_owned(),
    );
    rt.on_gamestate(&gs).unwrap();
    assert_eq!(rt.game_profile(), GameProfile::Etpro);
    assert!(!rt.prediction.pmove_config.fixed_physics);

    // No client cvar can switch prediction into a physics mode the server did not advertise.
    rt.update_cvars(&|name| (name == "b_fixedphysics").then(|| "1".to_owned()));
    assert!(!rt.prediction.pmove_config.fixed_physics);
}

#[test]
fn mod_map_vote_lists_parse_pairs_and_only_open_on_map_voting_mods() {
    use crate::objectives::CS_SERVERINFO;

    let mut rt = CGameRuntime::default();
    let mut out = CGameOutput::default();

    // A server whose mod has no map voting cannot open the vote window.
    rt.state.apply_server_command("mapvote a b c", &mut out);
    rt.state.apply_server_command("mv 1 oasis 3", &mut out);
    assert!(!rt.state.map_vote.active);
    assert!(rt.state.map_vote.candidates.is_empty());

    let mut gs = Gamestate::default();
    gs.configstrings.insert(
        CS_SERVERINFO,
        r"\gamename\nitmod\mapname\oasis\n_NxAC\2".to_owned(),
    );
    rt.on_gamestate(&gs).unwrap();
    assert_eq!(rt.game_profile(), GameProfile::Nitmod);
    assert_eq!(rt.state.mod_flags.n_nxac, 2);
    assert_eq!(
        rt.state.mod_flags.enforced_anticheat_label(),
        Some("N!tmod NxAC")
    );

    // `mv <count> (<map> <votes>)*`: indices follow the pair order.
    rt.state
        .apply_server_command("mv 2 oasis 3 goldrush 5", &mut out);
    let names: Vec<_> = rt
        .state
        .map_vote
        .candidates
        .iter()
        .map(|c| (c.index, c.map_name.as_str(), c.votes))
        .collect();
    assert_eq!(names, [(0, "oasis", 3), (1, "goldrush", 5)]);

    // Malformed lists (short, non-numeric tallies) leave the current vote untouched.
    rt.state.apply_server_command("mv 3 radar 1", &mut out);
    rt.state.apply_server_command("mv 1 radar x", &mut out);
    assert_eq!(rt.state.map_vote.candidates.len(), 2);

    // `mv 0` closes the vote.
    rt.state.apply_server_command("mv 0", &mut out);
    assert!(!rt.state.map_vote.active);
}

#[test]
fn noquarter_models_sounds_and_low_configstrings_use_its_own_numbering() {
    use crate::objectives::{CS_CONFIGNAME, CS_GLOBALFOGVARS, CS_MODINFO};
    use crate::profile::WireLayout;

    const TANK: &str = "models/mapobjects/tanks_sd/churchhill.md3";
    const ENGINE: &str = "sound/vehicles/tank/tank_idle.wav";
    const ANNOUNCER: &str = "sound/vo/allies/hq_objective.wav";

    let gamestate = |version: &str| {
        let mut gs = Gamestate::default();
        let cs = &mut gs.configstrings;
        cs.insert(
            CS_SERVERINFO,
            format!("\\mapname\\fueldump\\gamename\\nq\\mod_version\\{version}"),
        );
        // No Quarter numbering: `CS_SCRIPT_MOVER_NAMES` 26, `CS_CONFIGNAME` 41,
        // `CS_CSMETHODINFO` 42 (ET:Legacy's `CS_CONFIGNAME`).
        cs.insert(26, r"\120\Churchill Tank".to_owned());
        cs.insert(41, "public".to_owned());
        cs.insert(42, "0 0 0 0 0".to_owned());
        cs.insert(CS_MODELS + 1, TANK.to_owned());
        cs.insert(CS_SOUNDS + 2, ENGINE.to_owned());
        cs.insert(CS_SOUNDS + 36, ANNOUNCER.to_owned());
        gs
    };

    let mut state = CGameState::new();
    state.apply_gamestate(&gamestate("1.2.9"));
    assert_eq!(state.game_profile, GameProfile::NoQuarter);
    assert_eq!(state.wire_layout, WireLayout::Reference);
    // `G_ModelIndex` = slot + `GAMEMODEL_MAX` (30); lower indices are the client's own models.
    assert_eq!(state.model_path(31), Some(TANK));
    assert_eq!(state.model_path_arc(31).as_deref(), Some(TANK));
    assert_eq!(
        state.model_path(1),
        Some("models/multiplayer/dogtags/dogtags.md3")
    );
    assert_eq!(state.model_path(32), None);
    // `G_SoundIndex` = slot + `GAMESOUND_MAX` (34): the tank's loop is not the announcer line
    // that happens to sit 34 configstrings further on.
    assert_eq!(state.game_sound(36), Some(ENGINE));
    assert_eq!(state.game_sound_arc(36).as_deref(), Some(ENGINE));
    assert_eq!(state.game_sound(70), Some(ANNOUNCER));
    assert_eq!(state.game_sound(11), Some("sound/misc/vo_revive.wav"));
    // The scalar strings land on their ET:Legacy meaning.
    assert_eq!(
        state
            .objective_cs
            .script_mover_names
            .get(&120)
            .map(String::as_str),
        Some("Churchill Tank")
    );
    assert_eq!(state.config_name, "public");
    assert_eq!(state.wire_configstring_index(CS_CONFIGNAME), Some(41));
    assert_eq!(state.wire_configstring_index(CS_GLOBALFOGVARS), Some(30));
    assert_eq!(state.wire_configstring_index(CS_MODINFO), None);

    // 1.2.7 / 1.2.8 have one built-in model fewer.
    state.apply_gamestate(&gamestate("1.2.7"));
    assert_eq!(state.wire_layout, WireLayout::NoQuarter127);
    assert_eq!(state.model_path(30), Some(TANK));
    assert_eq!(state.game_sound(36), Some(ENGINE));

    // ET:Legacy numbers only sounds ahead of the configstrings, vanilla nothing at all.
    let mut gs = gamestate("1.2.9");
    gs.configstrings.insert(
        CS_SERVERINFO,
        r"\mapname\fueldump\gamename\legacy".to_owned(),
    );
    state.apply_gamestate(&gs);
    assert_eq!(state.model_path(1), Some(TANK));
    assert_eq!(state.game_sound(16), Some(ENGINE));
    gs.configstrings.insert(
        CS_SERVERINFO,
        r"\mapname\fueldump\gamename\etmain".to_owned(),
    );
    state.apply_gamestate(&gs);
    assert_eq!(state.model_path(1), Some(TANK));
    assert_eq!(state.game_sound(2), Some(ENGINE));
}

#[test]
fn etjump_prediction_syncs_worldspawn_jump_delay_and_resets_cleanly() {
    use crate::objectives::{CS_ETJUMP_WS_KEYS, CS_SERVERINFO, CS_SYSTEMINFO};

    let mut rt = CGameRuntime::default();
    let mut gs = Gamestate::default();
    gs.configstrings.insert(
        CS_SERVERINFO,
        r"\gamename\etjump\mod_version\3.7.1\mapname\verihard".to_owned(),
    );
    gs.configstrings
        .insert(CS_ETJUMP_WS_KEYS, r"\ob\0\njd\1\drop\0".to_owned());
    rt.on_gamestate(&gs).unwrap();
    let cfg = rt.prediction.pmove_config;
    assert_eq!(cfg.game, GameProfile::Etjump);
    assert!(!cfg.fixed_physics);
    assert_eq!(cfg.jump_delay_ms, etgold_physics::PM_JUMP_DELAY);
    assert!(cfg.etjump_surface_jump_delay);
    assert!(cfg.worldspawn_no_jump_delay);
    assert!(!cfg.jump_delay_bug);

    // Pre-3.5 ETJump servers advertise `nojumpdelay` via `CS_SYSTEMINFO` `shared` bit 1 (`2`),
    // and `solstice` / `stonehalls2` enable `jump_delay_bug`.
    let mut legacy_ej = Gamestate::default();
    legacy_ej.configstrings.insert(
        CS_SERVERINFO,
        r"\gamename\etjump\mod_version\3.4.2\mapname\solstice".to_owned(),
    );
    legacy_ej
        .configstrings
        .insert(CS_SYSTEMINFO, r"\fs_game\etjump\shared\2".to_owned());
    rt.on_gamestate(&legacy_ej).unwrap();
    let cfg = rt.prediction.pmove_config;
    assert!(cfg.etjump_surface_jump_delay);
    assert!(cfg.worldspawn_no_jump_delay);
    assert!(cfg.jump_delay_bug);

    // Switching to a stock server clears ETJump jump-delay flags.
    let mut stock = Gamestate::default();
    stock
        .configstrings
        .insert(CS_SERVERINFO, r"\gamename\etmain\mapname\oasis".to_owned());
    rt.on_gamestate(&stock).unwrap();
    let cfg = rt.prediction.pmove_config;
    assert!(!cfg.etjump_surface_jump_delay);
    assert!(!cfg.worldspawn_no_jump_delay);
    assert!(!cfg.jump_delay_bug);
    assert_eq!(cfg.jump_delay_ms, etgold_physics::PM_JUMP_DELAY);
}
