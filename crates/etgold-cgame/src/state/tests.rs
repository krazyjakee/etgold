use std::sync::Arc;

use etgold_net::{Gamestate, PlayerState, Snapshot, UserCmd};
use etgold_physics::{ClipMap, EntityFlags, PERS_TEAM, PmFlags, PmType, STAT_HEALTH};
use glam::Vec3;

use super::runtime::LocalTickInterp;
use super::tick::*;
use crate::classes::{PlayerClass, Team};
use crate::engine_api::*;
use crate::entity_const::*;
use crate::events::et_events_base;
use crate::objectives::*;
use crate::profile::GameProfile;
use crate::view::ViewState;
use crate::weapons::{WeaponId, WeaponSelectContext, WeaponSelection};
use etgold_net::{EntityState, Trajectory, TrajectoryType};

use super::*;
use crate::engine_api::RecordingEngineApi;
use crate::events::EntityEvent;
use crate::objectives::{
    CS_FIRETEAMS, CS_LEVEL_START_TIME, CS_MODELS, CS_OID_TRIGGERS, CS_PLAYERS, CS_SERVERINFO,
    CS_SOUNDS, CS_VOTE_NO, CS_VOTE_STRING, CS_VOTE_TIME, CS_VOTE_YES, CS_WOLFINFO,
};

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
    rt.on_snapshot(snap).expect("snapshot accepted");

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

    // Verify Limbo commit command validation.
    let limbo = LimboState {
        open: true,
        selected_team: Team::Axis,
        selected_class: PlayerClass::Engineer,
        selected_weapon: WeaponId::Kar98,
        selected_spawn_point: 2,
    };
    let cmds = limbo.build_commit_commands();
    assert_eq!(cmds[0], format!("team r 2 {}", WeaponId::Kar98.as_i32()));
    assert_eq!(cmds[1], "setspawnpt 2");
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

/// #262: `CG_TouchTriggerPrediction` runs every frame: next to an objective trigger the
/// predicted player reads "You are near <objective>".
#[test]
fn touching_an_objective_trigger_prints_you_are_near() {
    use crate::interp::EF_FAKEBMODEL;
    use crate::objectives::CS_OID_TRIGGERS;
    use crate::predict::ET_OID_TRIGGER;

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
        rt.on_snapshot(snap).expect("snapshot");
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
    // #306: snapshots are normalized, so the dispatcher stays on the internal numbering.
    assert_eq!(rt.events.profile(), ProtocolProfile::EtLegacy);

    // #227 / #228: a vanilla snapshot is stored in the internal numbering.
    let mut ps = PlayerState {
        weapon: 31, // vanilla WP_MOBILE_MG42
        ..PlayerState::default()
    };
    ps.stats[0] = 100;
    ps.stats[5] = 0; // vanilla STAT_PLAYER_CLASS = PC_SOLDIER
    ps.stats[8] = 0; // vanilla STAT_XP
    rt.on_snapshot(Snapshot {
        server_time: 1000,
        message_num: 1,
        valid: true,
        player_state: ps,
        ..Snapshot::default()
    })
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
}

#[test]
fn forced_set_mg_drop_moves_weapon_select_along() {
    // #241: standing up from a deployed MG42 (47) switches to the MG42 (30) and the next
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
    rt.on_snapshot(Snapshot {
        server_time: 1000,
        message_num: 1,
        valid: true,
        player_state: ps,
        ..Snapshot::default()
    })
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
fn entity_loop_sound_emits_looping_tracks_motion_and_stops_when_cleared_or_gone() {
    use crate::engine_api::ScriptSpeakerAction;
    use crate::events::ET_EVENTS_LEGACY;

    let mut rt = CGameRuntime::default();
    let mut gs = Gamestate {
        client_num: 1,
        ..Gamestate::default()
    };
    gs.configstrings.insert(
        CS_SOUNDS + 4,
        "sound/vehicles/tank/tank_move.wav".to_owned(),
    );
    gs.configstrings.insert(
        CS_SOUNDS + 5,
        "sound/weapons/dynamite/dynamite_timer.wav".to_owned(),
    );
    rt.on_gamestate(&gs).expect("gamestate applied");

    let clipmap = ClipMap::empty();
    let make_ent = |number: i32, e_type: i32, loop_sound: i32, pos: Vec3| EntityState {
        number,
        e_type,
        loop_sound,
        pos: Trajectory {
            tr_type: TrajectoryType::Stationary,
            tr_base: pos,
            ..Trajectory::default()
        },
        ..EntityState::default()
    };

    // Frame 1: moving tank (ent 20) + ticking dynamite (ent 21) + obituary temp entity
    // with `loop_sound = 1` (headshot flag must NOT emit a looping sound) + AlertSpeaker.
    let mut obit = make_ent(
        200,
        ET_EVENTS_LEGACY + EntityEvent::Obituary.as_raw(),
        1,
        Vec3::ZERO,
    );
    obit.other_entity_num = 2;
    obit.other_entity_num2 = 1;
    let mut speaker = make_ent(
        201,
        ET_EVENTS_LEGACY + EntityEvent::AlertSpeaker.as_raw(),
        0,
        Vec3::ZERO,
    );
    speaker.other_entity_num = 3;
    speaker.other_entity_num2 = 2; // On
    let snap1 = Snapshot {
        server_time: 1000,
        message_num: 1,
        valid: true,
        player_state: PlayerState {
            client_num: 1,
            command_time: 1000,
            ..PlayerState::default()
        },
        entities: vec![
            // ET:Legacy `G_SoundIndex` = `CS_SOUNDS` slot + `GAMESOUND_MAX` (14).
            make_ent(20, 4, 18, Vec3::new(100.0, 0.0, 0.0)),
            make_ent(21, 3, 19, Vec3::new(200.0, 50.0, 10.0)),
            obit,
            speaker,
        ],
        ..Snapshot::default()
    };
    rt.on_snapshot(snap1).expect("snap1");
    let out1 = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1000,
                ..CGameFrameInput::default()
            },
        )
        .expect("frame 1");

    assert!(out1.audio.contains(&CGameAudioEvent::Looping {
        entity_num: 20,
        sound_path: "sound/vehicles/tank/tank_move.wav".to_owned(),
        origin: Vec3::new(100.0, 0.0, 0.0),
        volume: 1.0,
        range: 1250.0,
    }));
    assert!(out1.audio.contains(&CGameAudioEvent::Looping {
        entity_num: 21,
        sound_path: "sound/weapons/dynamite/dynamite_timer.wav".to_owned(),
        origin: Vec3::new(200.0, 50.0, 10.0),
        volume: 1.0,
        range: 1250.0,
    }));
    assert!(
        !out1.audio.iter().any(|a| matches!(
            a,
            CGameAudioEvent::Looping {
                entity_num: 200,
                ..
            }
        )),
        "temp event headshot loop_sound must not emit Looping"
    );
    assert!(out1.audio.contains(&CGameAudioEvent::AlertSpeaker {
        speaker_index: 3,
        action: ScriptSpeakerAction::On,
    }));

    // Frame 2: tank moved and still loops; dynamite cleared `loop_sound` -> StopEntity(21).
    let snap2 = Snapshot {
        server_time: 1050,
        message_num: 2,
        valid: true,
        player_state: PlayerState {
            client_num: 1,
            command_time: 1050,
            ..PlayerState::default()
        },
        entities: vec![
            make_ent(20, 4, 18, Vec3::new(140.0, 0.0, 0.0)),
            make_ent(21, 3, 0, Vec3::new(200.0, 50.0, 10.0)),
        ],
        ..Snapshot::default()
    };
    rt.on_snapshot(snap2).expect("snap2");
    let out2 = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1050,
                ..CGameFrameInput::default()
            },
        )
        .expect("frame 2");
    assert!(out2.audio.contains(&CGameAudioEvent::Looping {
        entity_num: 20,
        sound_path: "sound/vehicles/tank/tank_move.wav".to_owned(),
        origin: Vec3::new(140.0, 0.0, 0.0),
        volume: 1.0,
        range: 1250.0,
    }));
    assert!(
        out2.audio
            .contains(&CGameAudioEvent::StopEntity { entity_num: 21 })
    );

    // Frame 3: tank leaves snapshot / PVS -> StopEntity(20).
    let snap3 = Snapshot {
        server_time: 1100,
        message_num: 3,
        valid: true,
        player_state: PlayerState {
            client_num: 1,
            command_time: 1100,
            ..PlayerState::default()
        },
        entities: Vec::new(),
        ..Snapshot::default()
    };
    rt.on_snapshot(snap3).expect("snap3");
    let out3 = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1100,
                ..CGameFrameInput::default()
            },
        )
        .expect("frame 3");
    assert!(
        out3.audio
            .contains(&CGameAudioEvent::StopEntity { entity_num: 20 })
    );
}

/// #273: frames of a playerstate with `event` as its newest predictable event (`seq`).
fn frame_with_event(
    rt: &mut CGameRuntime,
    seq: i32,
    event: EntityEvent,
    tweak: impl Fn(&mut PlayerState),
) -> CGameOutput {
    let mut ps = PlayerState {
        client_num: 0,
        command_time: 1000 + seq * 50,
        weapon: WeaponId::Mp40.as_i32(),
        event_sequence: seq,
        ..PlayerState::default()
    };
    ps.stats[0] = 100;
    let id = WeaponId::Mp40.as_i32() as usize;
    ps.weapons[id / 32] |= 1 << (id % 32);
    ps.ammo[id] = 30;
    ps.ammoclip[id] = 30;
    if seq > 0 {
        ps.events[((seq - 1) & 3) as usize] = event.as_raw();
    }
    tweak(&mut ps);
    rt.on_snapshot(Snapshot {
        server_time: 1000 + seq * 50,
        message_num: seq + 1,
        valid: true,
        player_state: ps,
        ..Snapshot::default()
    })
    .unwrap();
    rt.tick_frame(
        &ClipMap::empty(),
        CGameFrameInput {
            cg_time_ms: 1000 + seq * 50,
            dt_sec: 0.016,
            ..CGameFrameInput::default()
        },
    )
    .unwrap()
}

fn viewmodel_update(out: &CGameOutput) -> (WeaponId, Vec3, Vec3) {
    out.render
        .iter()
        .find_map(|r| match r {
            CGameRenderEvent::ViewModelUpdate {
                weapon,
                offset,
                angles_deg,
                ..
            } => Some((*weapon, *offset, *angles_deg)),
            _ => None,
        })
        .expect("first-person viewmodel")
}

/// #273 / #391: weapon fire kicks the first-person weapon, and becoming unarmed emits
/// `WeaponId::None` cleanly before switching to another weapon.
#[test]
fn local_fire_event_and_unarmed_transitions_drive_the_viewmodel() {
    let mut rt = CGameRuntime::default();
    for seq in 0..3 {
        frame_with_event(&mut rt, seq, EntityEvent::None, |_| {});
    }
    let (weapon, offset, angles) =
        viewmodel_update(&frame_with_event(&mut rt, 3, EntityEvent::None, |_| {}));
    assert_eq!(weapon, WeaponId::Mp40);
    let (_, fired_offset, fired_angles) = viewmodel_update(&frame_with_event(
        &mut rt,
        4,
        EntityEvent::FireWeapon,
        |_| {},
    ));
    assert!(
        fired_offset != offset || fired_angles != angles,
        "recoil: {fired_offset:?} {fired_angles:?}"
    );

    // Becoming unarmed clears the emitted weapon instead of retaining MP40.
    let (unarmed_weapon, unarmed_offset, unarmed_angles) =
        viewmodel_update(&frame_with_event(&mut rt, 5, EntityEvent::None, |ps| {
            ps.weapon = WeaponId::None.as_i32();
        }));
    assert_eq!(unarmed_weapon, WeaponId::None);
    assert_eq!(unarmed_offset, Vec3::ZERO);
    assert_eq!(unarmed_angles, Vec3::ZERO);

    // Switching to a different weapon emits the new weapon.
    let (next_weapon, _, _) =
        viewmodel_update(&frame_with_event(&mut rt, 6, EntityEvent::None, |ps| {
            ps.weapon = WeaponId::Luger.as_i32();
        }));
    assert_eq!(next_weapon, WeaponId::Luger);
}

/// #273: limbo without anyone to follow (`PM_SPECTATOR`) keeps the third-person death
/// camera but draws no local body (`BG_PlayerStateToEntityState` makes it `ET_INVISIBLE`);
/// a dead (not yet limbo) player still shows the body.
#[test]
fn limbo_spectator_draws_no_local_body() {
    use crate::predict::physics_pm_type_to_net;

    let local_body = |out: &CGameOutput| {
        out.render.iter().any(|r| {
            matches!(
                r,
                CGameRenderEvent::EntitySync {
                    entity_num: 0,
                    e_type: ET_PLAYER,
                    ..
                }
            )
        })
    };
    let mut rt = CGameRuntime::default();
    let dead = |ps: &mut PlayerState| {
        ps.stats[0] = 0;
        ps.pm_type = physics_pm_type_to_net(PmType::Dead);
    };
    frame_with_event(&mut rt, 0, EntityEvent::None, dead);
    assert!(local_body(&frame_with_event(
        &mut rt,
        0,
        EntityEvent::None,
        dead
    )));

    let limbo = |ps: &mut PlayerState| {
        ps.stats[0] = 0;
        ps.pm_type = physics_pm_type_to_net(PmType::Spectator);
        ps.pm_flags = PmFlags::LIMBO.bits() as i32;
    };
    let out = frame_with_event(&mut rt, 0, EntityEvent::None, limbo);
    let snap_ps = rt.prediction.predicted_player_state().clone();
    assert!(rt.view.rendering_third_person(&snap_ps));
    assert!(!local_body(&out));
}

#[test]
fn cg_autoswitch_respects_all_modes_on_weapon_and_ammo_pickups() {
    let clipmap = ClipMap::empty();
    let make_ps = |weapons: &[WeaponId], active: WeaponId, ev_seq: i32, item_idx: i32| {
        let mut ps = PlayerState {
            client_num: 0,
            command_time: 1000 + ev_seq * 50,
            weapon: active.as_i32(),
            event_sequence: ev_seq,
            ..PlayerState::default()
        };
        ps.stats[0] = 100;
        for &w in weapons {
            let id = w.as_i32() as usize;
            ps.weapons[id / 32] |= 1 << (id % 32);
            ps.ammo[id] = 30;
            ps.ammoclip[id] = 30;
        }
        if ev_seq > 0 {
            let slot = ((ev_seq - 1) & 3) as usize;
            ps.events[slot] = EntityEvent::ItemPickup.as_raw();
            ps.event_parms[slot] = item_idx;
        }
        ps
    };

    let run_pickup = |mode: i32,
                      initial_weaps: &[WeaponId],
                      current: WeaponId,
                      after_weaps: &[WeaponId],
                      item_idx: i32|
     -> u8 {
        let mut rt = CGameRuntime::default();
        rt.update_cvars(&|name| (name == "cg_autoswitch").then(|| mode.to_string()));
        assert_eq!(rt.auto_switch, mode);

        // Frame 1: initial loadout, no pickup event.
        rt.on_snapshot(Snapshot {
            server_time: 1000,
            message_num: 1,
            valid: true,
            player_state: make_ps(initial_weaps, current, 0, 0),
            ..Snapshot::default()
        })
        .unwrap();
        rt.tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1000,
                ..CGameFrameInput::default()
            },
        )
        .unwrap();

        // Frame 2: player picks up `item_idx`.
        rt.on_snapshot(Snapshot {
            server_time: 1050,
            message_num: 2,
            valid: true,
            player_state: make_ps(after_weaps, current, 1, item_idx),
            ..Snapshot::default()
        })
        .unwrap();
        rt.tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1050,
                ..CGameFrameInput::default()
            },
        )
        .unwrap();
        rt.user_cmd_value().weapon
    };

    let mp40_item = crate::items::item_by_classname("weapon_mp40").unwrap().0 as i32;
    let luger_item = crate::items::item_by_classname("weapon_luger").unwrap().0 as i32;
    let ammo_9mm_item = crate::items::item_by_classname("ammo_9mm").unwrap().0 as i32;

    // Mode 0 (Off): never switches even when picking up a new better weapon (MP40 over Luger).
    assert_eq!(
        run_pickup(
            0,
            &[WeaponId::Luger],
            WeaponId::Luger,
            &[WeaponId::Luger, WeaponId::Mp40],
            mp40_item
        ),
        WeaponId::Luger.as_i32() as u8
    );

    // Mode 1 (Always): switches even to an already-owned weaker weapon (Luger over MP40).
    assert_eq!(
        run_pickup(
            1,
            &[WeaponId::Luger, WeaponId::Mp40],
            WeaponId::Mp40,
            &[WeaponId::Luger, WeaponId::Mp40],
            luger_item
        ),
        WeaponId::Luger.as_i32() as u8
    );

    // Mode 1 (Always): ammo pickups (`IT_AMMO`) must never trigger weapon switches.
    assert_eq!(
        run_pickup(
            1,
            &[WeaponId::Knife, WeaponId::Luger],
            WeaponId::Knife,
            &[WeaponId::Knife, WeaponId::Luger],
            ammo_9mm_item
        ),
        WeaponId::Knife.as_i32() as u8
    );

    // Mode 0 (Off): swapping the currently held weapon via `+activate` (`selectedWeaponDropped`)
    // still updates `weapon_select` to the newly picked weapon.
    let thompson_item = crate::items::item_by_classname("weapon_thompson")
        .unwrap()
        .0 as i32;
    assert_eq!(
        run_pickup(
            0,
            &[WeaponId::Luger, WeaponId::Mp40],
            WeaponId::Mp40,
            &[WeaponId::Luger, WeaponId::Thompson],
            thompson_item
        ),
        WeaponId::Thompson.as_i32() as u8
    );

    // Mode 2 (If new): switches to newly acquired Luger over MP40, skips already-owned MP40.
    assert_eq!(
        run_pickup(
            2,
            &[WeaponId::Mp40],
            WeaponId::Mp40,
            &[WeaponId::Luger, WeaponId::Mp40],
            luger_item
        ),
        WeaponId::Luger.as_i32() as u8
    );
    assert_eq!(
        run_pickup(
            2,
            &[WeaponId::Luger, WeaponId::Mp40],
            WeaponId::Luger,
            &[WeaponId::Luger, WeaponId::Mp40],
            mp40_item
        ),
        WeaponId::Luger.as_i32() as u8
    );

    // Mode 3 (If better): switches to already-owned MP40 over Luger, skips weaker Luger.
    assert_eq!(
        run_pickup(
            3,
            &[WeaponId::Luger, WeaponId::Mp40],
            WeaponId::Luger,
            &[WeaponId::Luger, WeaponId::Mp40],
            mp40_item
        ),
        WeaponId::Mp40.as_i32() as u8
    );
    assert_eq!(
        run_pickup(
            3,
            &[WeaponId::Mp40],
            WeaponId::Mp40,
            &[WeaponId::Luger, WeaponId::Mp40],
            luger_item
        ),
        WeaponId::Mp40.as_i32() as u8
    );

    // Mode 4 (New or better): switches for either new (Luger) or better (MP40).
    assert_eq!(
        run_pickup(
            4,
            &[WeaponId::Mp40],
            WeaponId::Mp40,
            &[WeaponId::Luger, WeaponId::Mp40],
            luger_item
        ),
        WeaponId::Luger.as_i32() as u8
    );
    assert_eq!(
        run_pickup(
            4,
            &[WeaponId::Luger, WeaponId::Mp40],
            WeaponId::Luger,
            &[WeaponId::Luger, WeaponId::Mp40],
            mp40_item
        ),
        WeaponId::Mp40.as_i32() as u8
    );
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
    rt.on_snapshot(snap).expect("snapshot accepted");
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
    assert_eq!(rt.screen_fade_alpha(), 0.0);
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
    // #305 / #272: `CS_CUSTMOTD`, `CS_FILTERCAMS`, `CS_STRINGS`, `CS_SKINS`,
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
    // #293 `CG_Speaker`: `clientNum` != 0 auto-triggers `eventParm` every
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
        rt.on_snapshot(Snapshot {
            server_time: t,
            message_num: i as i32 + 1,
            valid: true,
            entities: vec![speaker],
            ..Snapshot::default()
        })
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
                if sound_path == "sound/world/bird.wav")
        }));
    }
    // Plays at once, waits 5000 +- 200 ms, then plays again.
    assert_eq!(plays, [true, false, true]);
}

#[test]
fn free_look_disables_bypass_when_prone_deployed_or_in_limbo() {
    // #407: intermediate render frames must follow `predicted_ps.viewangles` whenever
    // `PM_UpdateViewAngles` clamps or skips look input.
    let base = PlayerState {
        weapon: WeaponId::Mp40.as_i32(),
        ..PlayerState::default()
    };
    assert!(allow_free_look(false, &base));
    assert!(!allow_free_look(true, &base));

    let mut limbo = base.clone();
    limbo.pm_flags = PmFlags::LIMBO.bits() as i32;
    assert!(!allow_free_look(false, &limbo));

    let mut prone = base.clone();
    prone.e_flags = EntityFlags::PRONE.bits() as i32;
    assert!(!allow_free_look(false, &prone));

    for set_weapon in [
        WeaponId::MortarSet,
        WeaponId::Mortar2Set,
        WeaponId::MobileMg42Set,
        WeaponId::MobileBrowningSet,
    ] {
        let mut deployed = base.clone();
        deployed.weapon = set_weapon.as_i32();
        assert!(
            !allow_free_look(false, &deployed),
            "{set_weapon:?} must disable free_look"
        );
    }
}

#[test]
fn pickup_autoswitch_guards_reloads_scoped_riflenade_and_uses_bank_order() {
    // #408: `CG_ItemPickup` guards for reload, scoped, riflenade, and bank-ordered priority.
    fn make_ctx(ps: &PlayerState) -> WeaponSelectContext<'_> {
        WeaponSelectContext {
            ps,
            snap_ps: ps,
            time: 2_000,
            silenced_side_arm: 0,
            zoomed_binoc: false,
            water_level: 0,
            pronedelay: 0,
            crouch_eye_in_water: false,
        }
    }
    let mask_of = |weapons: &[WeaponId]| {
        let mut m = [0_i32; 2];
        for &w in weapons {
            let id = w.as_i32();
            m[(id >> 5) as usize] |= 1 << (id & 31);
        }
        m
    };

    let mp40_item = crate::items::item_by_classname("weapon_mp40").unwrap().1;
    let panzer_item = crate::items::item_by_classname("weapon_panzerfaust")
        .unwrap()
        .1;
    let kar98_item = crate::items::item_by_classname("weapon_kar98Rifle")
        .unwrap()
        .1;
    let garand_scope_item = crate::items::item_by_classname("weapon_garandRifleScope")
        .unwrap()
        .1;

    // 1. Reloading suppresses autoswitch even on mode 1.
    let mut reloading_ps = PlayerState {
        weapon: WeaponId::Luger.as_i32(),
        weaponstate: WEAPON_RELOADING,
        weapons: mask_of(&[WeaponId::Luger, WeaponId::Mp40]),
        ..PlayerState::default()
    };
    let mut sel = WeaponSelection {
        weapon_select: WeaponId::Luger.as_i32(),
        ..WeaponSelection::default()
    };
    handle_pickup_autoswitch(
        1,
        mask_of(&[WeaponId::Luger]),
        &mut sel,
        &make_ctx(&reloading_ps),
        EntityEvent::ItemPickup,
        Some(mp40_item),
    );
    assert_eq!(sel.weapon_select, WeaponId::Luger.as_i32());

    // 2. Scoped weapon pickup never autoswitches.
    reloading_ps.weaponstate = 0;
    reloading_ps.weapons = mask_of(&[WeaponId::Luger, WeaponId::GarandScope]);
    handle_pickup_autoswitch(
        1,
        mask_of(&[WeaponId::Luger]),
        &mut sel,
        &make_ctx(&reloading_ps),
        EntityEvent::ItemPickup,
        Some(garand_scope_item),
    );
    assert_eq!(sel.weapon_select, WeaponId::Luger.as_i32());

    // 3. Holding a rifle grenade (`WP_GPG40`) does not autoswitch to a picked rifle (`WP_KAR98`).
    let rn_ps = PlayerState {
        weapon: WeaponId::Gpg40.as_i32(),
        weapons: mask_of(&[WeaponId::Gpg40, WeaponId::Kar98]),
        ..PlayerState::default()
    };
    let mut rn_sel = WeaponSelection {
        weapon_select: WeaponId::Gpg40.as_i32(),
        ..WeaponSelection::default()
    };
    handle_pickup_autoswitch(
        1,
        mask_of(&[WeaponId::Gpg40]),
        &mut rn_sel,
        &make_ctx(&rn_ps),
        EntityEvent::ItemPickup,
        Some(kar98_item),
    );
    assert_eq!(rn_sel.weapon_select, WeaponId::Gpg40.as_i32());

    // 4. Mode 3 ("If better") compares weapon banks: MP40 and Panzerfaust share bank 2, so
    // picking up Panzerfaust while holding MP40 does NOT switch.
    let bank_ps = PlayerState {
        weapon: WeaponId::Mp40.as_i32(),
        weapons: mask_of(&[WeaponId::Mp40, WeaponId::Panzerfaust]),
        ..PlayerState::default()
    };
    let mut bank_sel = WeaponSelection {
        weapon_select: WeaponId::Mp40.as_i32(),
        ..WeaponSelection::default()
    };
    handle_pickup_autoswitch(
        3,
        mask_of(&[WeaponId::Mp40, WeaponId::Panzerfaust]),
        &mut bank_sel,
        &make_ctx(&bank_ps),
        EntityEvent::ItemPickup,
        Some(panzer_item),
    );
    assert_eq!(bank_sel.weapon_select, WeaponId::Mp40.as_i32());
}

#[test]
fn weap_ready_firing_and_missile_loops_emit_and_transition() {
    // #386: held weapon `readySound` / `firingSound` (1P, followed, 3P), projectile
    // `missileSound` (flight & removal, rifle-grenade flytime gate), and coexisting entity
    // `loopSound` + `.weap` script loops.
    let mut rt = CGameRuntime::default();
    let mut gs = Gamestate {
        client_num: 1,
        ..Gamestate::default()
    };
    gs.configstrings
        .insert(CS_SOUNDS + 4, "sound/world/hum.wav".to_owned());
    rt.on_gamestate(&gs).expect("gamestate applied");
    rt.weapon_assets
        .load_weap_text(
            WeaponId::Flamethrower,
            r#"weaponDef { client {
                readySound  "sound/weapons/flamethrower/flame_ready.wav"
                firingSound "sound/weapons/flamethrower/flame_fire.wav"
            } }"#,
        )
        .expect("flamethrower script");
    rt.weapon_assets
        .load_weap_text(
            WeaponId::Panzerfaust,
            r#"weaponDef { client {
                missileSound "sound/weapons/rocket/rocket_fly.wav"
            } }"#,
        )
        .expect("panzerfaust script");
    rt.weapon_assets
        .load_weap_text(
            WeaponId::Gpg40,
            r#"weaponDef { client {
                missileSound "sound/weapons/grenade/riflenade_fly.wav"
            } }"#,
        )
        .expect("gpg40 script");

    let clipmap = ClipMap::empty();
    let rocket = EntityState {
        number: 50,
        e_type: ET_MISSILE,
        weapon: WeaponId::Panzerfaust.as_i32(),
        origin: Vec3::new(300.0, 0.0, 50.0),
        pos: Trajectory {
            tr_type: TrajectoryType::Linear,
            tr_base: Vec3::new(300.0, 0.0, 50.0),
            tr_time: 1000,
            ..Trajectory::default()
        },
        ..EntityState::default()
    };
    let early_rn = EntityState {
        number: 51,
        e_type: ET_MISSILE,
        weapon: WeaponId::Gpg40.as_i32(),
        origin: Vec3::new(400.0, 0.0, 50.0),
        pos: Trajectory {
            tr_type: TrajectoryType::Gravity,
            tr_base: Vec3::new(400.0, 0.0, 50.0),
            tr_time: 900, // flytime 100 ms <= 300 ms -> silent
            ..Trajectory::default()
        },
        ..EntityState::default()
    };
    let mut other_player = EntityState {
        number: 3,
        e_type: ET_PLAYER,
        weapon: WeaponId::Flamethrower.as_i32(),
        // `CS_SOUNDS + 4 + GAMESOUND_MAX (14)`; coexists with `.weap` `readySound`.
        loop_sound: 18,
        origin: Vec3::new(100.0, 20.0, 0.0),
        pos: Trajectory {
            tr_type: TrajectoryType::Stationary,
            tr_base: Vec3::new(100.0, 20.0, 0.0),
            ..Trajectory::default()
        },
        ..EntityState::default()
    };

    // Frame 1: local 1P idle (`readySound`), 3P player with coexisting `loopSound` +
    // `readySound`, airborne rocket (`missileSound`), early rifle grenade (silent).
    let snap1 = Snapshot {
        server_time: 1000,
        message_num: 1,
        valid: true,
        player_state: PlayerState {
            client_num: 1,
            command_time: 1000,
            weapon: WeaponId::Flamethrower.as_i32(),
            origin: Vec3::new(10.0, 0.0, 0.0),
            ..PlayerState::default()
        },
        entities: vec![rocket, early_rn, other_player],
        ..Snapshot::default()
    };
    rt.on_snapshot(snap1).expect("snap1");
    let out1 = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1000,
                ..CGameFrameInput::default()
            },
        )
        .expect("frame 1");
    fn loops(out: &CGameOutput, ent: i32) -> Vec<&str> {
        out.audio
            .iter()
            .filter_map(|a| match a {
                CGameAudioEvent::Looping {
                    entity_num,
                    sound_path,
                    ..
                } if *entity_num == ent => Some(sound_path.as_str()),
                _ => None,
            })
            .collect()
    }
    assert_eq!(
        loops(&out1, 1),
        ["sound/weapons/flamethrower/flame_ready.wav"]
    );
    assert_eq!(
        loops(&out1, 3),
        [
            "sound/world/hum.wav",
            "sound/weapons/flamethrower/flame_ready.wav",
        ]
    );
    assert_eq!(loops(&out1, 50), ["sound/weapons/rocket/rocket_fly.wav"]);
    assert!(loops(&out1, 51).is_empty(), "rifle grenade waits 300 ms");

    // Frame 2: followed view (`PMF_FOLLOW`, client 2) transitions to `EF_FIRING`
    // (`firingSound`), rifle grenade passes 300 ms flytime, rocket removed -> `StopEntity(50)`.
    other_player.e_flags = EntityFlags::FIRING.bits() as i32;
    let snap2 = Snapshot {
        server_time: 1400,
        message_num: 2,
        valid: true,
        player_state: PlayerState {
            client_num: 2,
            command_time: 1400,
            pm_flags: PmFlags::FOLLOW.bits() as i32,
            weapon: WeaponId::Flamethrower.as_i32(),
            e_flags: EntityFlags::FIRING.bits() as i32,
            origin: Vec3::new(20.0, 0.0, 0.0),
            ..PlayerState::default()
        },
        entities: vec![early_rn, other_player],
        ..Snapshot::default()
    };
    rt.on_snapshot(snap2).expect("snap2");
    let out2 = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1400,
                ..CGameFrameInput::default()
            },
        )
        .expect("frame 2");
    assert_eq!(
        loops(&out2, 2),
        ["sound/weapons/flamethrower/flame_fire.wav"]
    );
    assert_eq!(
        loops(&out2, 3),
        [
            "sound/world/hum.wav",
            "sound/weapons/flamethrower/flame_fire.wav",
        ]
    );
    assert_eq!(
        loops(&out2, 51),
        ["sound/weapons/grenade/riflenade_fly.wav"]
    );
    assert!(
        out2.audio
            .contains(&CGameAudioEvent::StopEntity { entity_num: 50 }),
        "removed projectile must emit StopEntity"
    );
}

#[test]
fn artillery_parm_skips_recoil_and_batched_switch_preserves_weapon() {
    // #387: nonzero `eventParm` on `EV_FIRE_WEAPON` (Field Ops artillery call) must not
    // kick the viewmodel or update `last_fired_weapon`; a batched `[FireWeapon, ChangeWeapon]`
    // must record the pre-switch weapon in `last_fired_weapon` and `out.shots`.
    let mut rt = CGameRuntime::default();
    let gs = Gamestate {
        client_num: 1,
        ..Gamestate::default()
    };
    rt.on_gamestate(&gs).expect("gamestate applied");
    let clipmap = ClipMap::empty();

    // Prime snapshot on MP40.
    let mut ps = PlayerState {
        client_num: 1,
        command_time: 1000,
        weapon: WeaponId::Mp40.as_i32(),
        event_sequence: 1,
        ..PlayerState::default()
    };
    rt.on_snapshot(Snapshot {
        server_time: 1000,
        message_num: 1,
        valid: true,
        player_state: ps.clone(),
        ..Snapshot::default()
    })
    .expect("prime");
    let _ = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1000,
                ..CGameFrameInput::default()
            },
        )
        .expect("prime tick");

    // Artillery request (`eventParm = 1`): zero recoil, no `last_fired_weapon`, no shots.
    ps.command_time = 1050;
    ps.events[1 & 3] = EntityEvent::FireWeapon.as_raw();
    ps.event_parms[1 & 3] = 1;
    ps.event_sequence = 2;
    rt.on_snapshot(Snapshot {
        server_time: 1050,
        message_num: 2,
        valid: true,
        player_state: ps.clone(),
        ..Snapshot::default()
    })
    .expect("arty snap");
    let arty_out = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1050,
                ..CGameFrameInput::default()
            },
        )
        .expect("arty tick");
    assert!(arty_out.shots.is_empty());
    assert_eq!(rt.weapon_selection.last_fired_weapon, 0);
    assert_eq!(rt.viewmodel.recoil_angles.x, 0.0);

    // Batched `[FireWeapon, ChangeWeapon]` while `ps.weapon` has moved to Luger.
    ps.command_time = 1100;
    ps.weapon = WeaponId::Luger.as_i32();
    ps.events[2 & 3] = EntityEvent::FireWeapon.as_raw();
    ps.event_parms[2 & 3] = 0;
    ps.events[3 & 3] = EntityEvent::ChangeWeapon.as_raw();
    ps.event_parms[3 & 3] = 0;
    ps.event_sequence = 4;
    rt.on_snapshot(Snapshot {
        server_time: 1100,
        message_num: 3,
        valid: true,
        player_state: ps,
        ..Snapshot::default()
    })
    .expect("batched snap");
    let batched_out = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1100,
                ..CGameFrameInput::default()
            },
        )
        .expect("batched tick");
    assert_eq!(batched_out.shots.len(), 1);
    assert_eq!(batched_out.shots[0].weapon, WeaponId::Mp40);
    assert_eq!(
        rt.weapon_selection.last_fired_weapon,
        WeaponId::Mp40.as_i32()
    );
    assert!(rt.viewmodel.recoil_angles.x < 0.0);
}

#[test]
fn satchel_charge_origin_tracks_viewed_client_locally_and_while_spectating() {
    // #394: `ET_MISSILE` `WP_SATCHEL` ownership is in `s1.client_num`, matched against
    // `snap.ps.client_num` so both local Covert Ops and spectators see the planted satchel.
    let mut rt = CGameRuntime::default();
    let clipmap = ClipMap::empty();
    let mut ps = PlayerState {
        client_num: 4,
        weapon: WeaponId::SatchelDet.as_i32(),
        pm_flags: PmFlags::FOLLOW.bits() as i32,
        ..PlayerState::default()
    };
    ps.persistant[PERS_TEAM] = Team::Allies as i16;
    ps.stats[STAT_HEALTH] = 100;

    let mut foreign_satchel = etgold_net::EntityState {
        number: 80,
        e_type: ET_MISSILE,
        weapon: WeaponId::Satchel.as_i32(),
        client_num: 9,
        other_entity_num: 4, // decoy: old code checked other_entity_num!
        ..etgold_net::EntityState::default()
    };
    foreign_satchel.pos.tr_base = Vec3::new(100.0, 200.0, 30.0);

    let mut followed_satchel = etgold_net::EntityState {
        number: 81,
        e_type: ET_MISSILE,
        weapon: WeaponId::Satchel.as_i32(),
        client_num: 4,
        ..etgold_net::EntityState::default()
    };
    followed_satchel.pos.tr_base = Vec3::new(500.0, -100.0, 16.0);

    rt.on_snapshot(Snapshot {
        server_time: 2000,
        message_num: 1,
        valid: true,
        player_state: ps.clone(),
        entities: vec![foreign_satchel, followed_satchel],
        ..Snapshot::default()
    })
    .expect("snap");
    rt.tick_frame(
        &clipmap,
        CGameFrameInput {
            cg_time_ms: 2000,
            ..CGameFrameInput::default()
        },
    )
    .expect("tick");
    assert_eq!(
        rt.state.satchel_charge_origin,
        Some(Vec3::new(500.0, -100.0, 16.0))
    );

    // Once the satchel leaves the snapshot (detonated/defused), origin clears.
    rt.on_snapshot(Snapshot {
        server_time: 2050,
        message_num: 2,
        valid: true,
        player_state: ps,
        entities: vec![],
        ..Snapshot::default()
    })
    .expect("snap 2");
    rt.tick_frame(
        &clipmap,
        CGameFrameInput {
            cg_time_ms: 2050,
            ..CGameFrameInput::default()
        },
    )
    .expect("tick 2");
    assert_eq!(rt.state.satchel_charge_origin, None);
}

#[test]
fn player_revive_event_updates_cgame_state_last_revive_time() {
    // #395: `EV_PLAYER_REVIVE` propagates `last_revive_time_ms` into `CGameState`.
    let mut rt = CGameRuntime::default();
    let clipmap = ClipMap::empty();
    let mut ps = PlayerState {
        client_num: 2,
        weapon: WeaponId::MedicSyringe.as_i32(),
        ..PlayerState::default()
    };
    ps.persistant[PERS_TEAM] = Team::Axis as i16;
    ps.stats[STAT_HEALTH] = 100;

    let revive_ent = etgold_net::EntityState {
        number: 90,
        e_type: et_events_base(rt.events.profile()) + EntityEvent::PlayerRevive.as_raw(),
        client_num: 2,
        event_parm: 5,
        ..etgold_net::EntityState::default()
    };
    rt.on_snapshot(Snapshot {
        server_time: 3100,
        message_num: 1,
        valid: true,
        player_state: ps,
        entities: vec![revive_ent],
        ..Snapshot::default()
    })
    .expect("revive snap");
    rt.tick_frame(
        &clipmap,
        CGameFrameInput {
            cg_time_ms: 3100,
            ..CGameFrameInput::default()
        },
    )
    .expect("revive tick");
    assert_eq!(rt.state.last_revive_time_ms, Some(3100));
}

#[test]
fn local_tick_interp_tracks_mover_without_tick_beat_jitter() {
    let mut interp = LocalTickInterp::default();
    let mut ps = PlayerState {
        client_num: 1,
        command_time: 1000,
        origin: Vec3::new(100.0, 0.0, 24.0),
        ..PlayerState::default()
    };
    let p0 = interp.sample(&ps, 1000, 0.0, 8, Vec3::ZERO, None, 0.0);
    assert!((p0.x - 100.0).abs() < 1e-4);

    // Standing still on a vehicle moving at 100 u/s (0.1 u/ms) while rendering at 250 FPS
    // (4 ms steps) with 8 ms usercmd ticks: view must track the vehicle 1:1 with zero lag.
    for &(render_ms, sub_ms, cmd_ms, prev_x, curr_x) in &[
        (1004, 0.0, 1000, 100.0, 100.4),
        (1008, 0.0, 1008, 100.4, 100.8),
        (1012, 0.5, 1008, 100.8, 101.25),
        (1016, 0.5, 1016, 101.25, 101.65),
    ] {
        ps.command_time = cmd_ms;
        ps.origin.x = curr_x;
        let step = Some((
            (Vec3::new(prev_x, 0.0, 0.0), Vec3::ZERO),
            (Vec3::new(curr_x, 0.0, 0.0), Vec3::ZERO),
        ));
        let view = interp.sample(&ps, render_ms, sub_ms, 8, Vec3::ZERO, step, 0.0);
        assert!(
            (view.x - curr_x).abs() < 1e-4,
            "render={render_ms}+{sub_ms} cmd={cmd_ms}: view={} expected={curr_x}",
            view.x
        );
    }

    // Mounted tank gunner (`EF_MOUNTEDTANK`) bypasses 1-tick pmove lag even without a step.
    ps.e_flags = EntityFlags::MOUNTEDTANK.bits() as i32;
    ps.command_time = 1024;
    ps.origin.x = 105.0;
    let mounted_view = interp.sample(&ps, 1024, 0.0, 8, Vec3::ZERO, None, 0.0);
    assert!((mounted_view.x - 105.0).abs() < 1e-4, "{mounted_view:?}");
}

#[test]
fn local_tick_interp_stair_and_uphill_steps_never_plunge_or_overshoot() {
    // 1-tick 16u stair step at 250 Hz render / 125 Hz tick: eye Z must stay continuous at
    // `alpha = 0` and glide monotonically upward over `STEP_TIME` (200 ms) while XY still
    // interpolates smoothly across the 8 ms tick.
    let mut interp = LocalTickInterp::default();
    let mut view = ViewState::default();
    let mut ps = PlayerState {
        client_num: 1,
        command_time: 1000,
        origin: Vec3::new(0.0, 0.0, 0.0),
        ..PlayerState::default()
    };
    let base = interp.sample(&ps, 1000, 0.0, 8, Vec3::ZERO, None, 0.0);
    assert!((base.z - 0.0).abs() < 1e-4);

    ps.command_time = 1008;
    ps.origin = Vec3::new(2.5, 0.0, 16.0);
    let (prev_origin, prev_cmd) = interp
        .pre_step_origin(&ps, Vec3::ZERO, None)
        .expect("cached origin");
    assert_eq!(prev_cmd, 1000);
    let dz = ps.origin.z - prev_origin.z;
    let absorbed = view.on_step(dz, 1008, 0.25, false);
    assert!((absorbed - 16.0).abs() < 1e-4);

    let v0 = interp.sample(&ps, 1008, 0.25, 8, Vec3::ZERO, None, absorbed);
    let eye0 = v0.z + view.step_and_land_offset_sub(1008, 0.25);
    assert!(
        eye0.abs() < 1e-4,
        "step start must stay continuous at 0.0, got {eye0}"
    );
    // Horizontal motion still sub-tick blends (`alpha = 0.25 / 8`).
    assert!(v0.x > 0.0 && v0.x < 0.2, "v0.x={}", v0.x);

    let v1 = interp.sample(&ps, 1012, 0.25, 8, Vec3::ZERO, None, 0.0);
    let eye1 = v1.z + view.step_and_land_offset_sub(1012, 0.25);
    assert!((eye1 - 0.32).abs() < 1e-3, "4 ms later eye1={eye1}");

    // 2-tick catch-up frame (60 Hz render / 125 Hz tick): stepping up 16u over 16 ms must not
    // plunge or overshoot `curr_origin.z`.
    let mut interp = LocalTickInterp::default();
    let mut view = ViewState::default();
    let mut ps = PlayerState {
        client_num: 1,
        command_time: 1000,
        origin: Vec3::ZERO,
        ..PlayerState::default()
    };
    let _ = interp.sample(&ps, 1000, 0.0, 8, Vec3::ZERO, None, 0.0);
    ps.command_time = 1016;
    ps.origin = Vec3::new(5.0, 0.0, 16.0);
    let absorbed = view.on_step(16.0, 1016, 0.5, false);
    let v = interp.sample(&ps, 1016, 0.5, 8, Vec3::ZERO, None, absorbed);
    let eye = v.z + view.step_and_land_offset_sub(1016, 0.5);
    assert!(
        (v.z - 16.0).abs() < 1e-4 && eye.abs() < 1e-4,
        "2-tick step v.z={} eye={eye}",
        v.z
    );

    // Uphill `EV_STEP_4` seam with exact `dz = 2.2`: zero downward dip.
    let mut interp = LocalTickInterp::default();
    let mut view = ViewState::default();
    let mut ps = PlayerState {
        client_num: 1,
        command_time: 1000,
        origin: Vec3::new(0.0, 0.0, 10.0),
        ..PlayerState::default()
    };
    let _ = interp.sample(&ps, 1000, 0.0, 8, Vec3::ZERO, None, 0.0);
    ps.command_time = 1008;
    ps.origin = Vec3::new(2.5, 0.0, 12.2);
    let absorbed = view.on_step(2.2, 1008, 0.0, false);
    let v = interp.sample(&ps, 1008, 0.0, 8, Vec3::ZERO, None, absorbed);
    let eye = v.z + view.step_and_land_offset_sub(1008, 0.0);
    assert!(
        (eye - 10.0).abs() < 1e-4,
        "uphill 2.2u seam must stay at 10.0 without dipping, got {eye}"
    );
}

#[test]
fn frame_into_reuses_output_buffers_and_exposes_dynamic_colliders() {
    let mut engine = RecordingEngineApi::default();
    let mut rt = CGameRuntime::default();
    rt.init(&mut engine).unwrap();

    let mut solid_ent = EntityState {
        number: 12,
        e_type: ET_MOVER,
        solid: SOLID_BMODEL,
        modelindex: 3,
        ..EntityState::default()
    };
    solid_ent.pos.tr_type = TrajectoryType::Stationary;
    let snap = Snapshot {
        valid: true,
        server_time: 1000,
        player_state: PlayerState {
            client_num: 1,
            command_time: 1000,
            ..PlayerState::default()
        },
        entities: vec![solid_ent],
        ..Snapshot::default()
    };
    rt.on_snapshot(snap).unwrap();

    let mut out = CGameOutput::new();
    out.render.reserve(32);
    let cap_before = out.render.capacity();
    let input = CGameFrameInput {
        cg_time_ms: 1000,
        ..CGameFrameInput::default()
    };
    rt.frame_into(&mut engine, input, &mut out).unwrap();
    assert!(out.render.capacity() >= cap_before);
    assert!(!out.render.is_empty());
    assert_eq!(rt.dynamic_colliders().len(), 1);
}

#[test]
fn entity_sync_skips_model_path_for_non_external_model_types() {
    let mut rt = CGameRuntime::default();
    let clipmap = ClipMap::empty();
    rt.state.set_model_path(1, Some("*1".to_owned()));
    rt.state
        .set_model_path(2, Some("models/mapobjects/prop.md3".to_owned()));

    let mk = |number: i32, e_type: i32, solid: i32, modelindex: i32| EntityState {
        number,
        e_type,
        solid,
        modelindex,
        ..EntityState::default()
    };
    let snap = Snapshot {
        valid: true,
        server_time: 1000,
        player_state: PlayerState {
            client_num: 0,
            command_time: 1000,
            ..PlayerState::default()
        },
        entities: vec![
            mk(1, ET_PLAYER, 0, 2),
            mk(2, ET_ITEM, 0, 2),
            mk(3, ET_CORPSE, 0, 2),
            mk(4, ET_MOVER, SOLID_BMODEL, 1),
            mk(5, ET_EVENTS_LEGACY + EntityEvent::Footstep.as_raw(), 0, 2),
            mk(6, ET_GAMEMODEL, 0, 2),
        ],
        ..Snapshot::default()
    };
    rt.on_snapshot(snap).unwrap();
    let out = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1000,
                ..CGameFrameInput::default()
            },
        )
        .unwrap();

    let model_of = |num: i32| {
        out.render.iter().find_map(|ev| match ev {
            CGameRenderEvent::EntitySync {
                entity_num,
                model_path,
                ..
            } if *entity_num == num => Some(model_path.clone()),
            _ => None,
        })
    };
    assert_eq!(model_of(1), Some(None));
    assert_eq!(model_of(2), Some(None));
    assert_eq!(model_of(3), Some(None));
    assert_eq!(model_of(4), Some(None));
    assert_eq!(model_of(5), Some(None));
    assert_eq!(
        model_of(6),
        Some(Some("models/mapobjects/prop.md3".to_owned()))
    );
}

#[test]
fn looping_entity_bitset_emits_stop_when_sound_clears() {
    let mut rt = CGameRuntime::default();
    let clipmap = ClipMap::empty();
    rt.state
        .apply_configstring(CS_SOUNDS + 1, "sound/world/loop.wav");

    let mut ent = EntityState {
        number: 70,
        e_type: ET_GENERAL,
        loop_sound: 1,
        ..EntityState::default()
    };
    let snap1 = Snapshot {
        valid: true,
        server_time: 1000,
        entities: vec![ent],
        ..Snapshot::default()
    };
    rt.on_snapshot(snap1).unwrap();
    let out1 = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1000,
                ..CGameFrameInput::default()
            },
        )
        .unwrap();
    assert!(
        out1.audio
            .iter()
            .any(|a| matches!(a, CGameAudioEvent::Looping { entity_num: 70, .. }))
    );

    ent.loop_sound = 0;
    let snap2 = Snapshot {
        valid: true,
        server_time: 1050,
        entities: vec![ent],
        ..Snapshot::default()
    };
    rt.on_snapshot(snap2).unwrap();
    let out2 = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1050,
                ..CGameFrameInput::default()
            },
        )
        .unwrap();
    assert!(
        out2.audio
            .iter()
            .any(|a| matches!(a, CGameAudioEvent::StopEntity { entity_num: 70 }))
    );
}
