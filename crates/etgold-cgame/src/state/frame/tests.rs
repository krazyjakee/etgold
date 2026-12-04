use std::sync::Arc;

use etgold_net::{EntityState, Gamestate, PlayerState, Snapshot, Trajectory, TrajectoryType};
use etgold_physics::ClipMap;
use glam::Vec3;

use crate::bg_public::{EF_FAKEBMODEL, ET_OID_TRIGGER, ET_SPEAKER};
use crate::engine_api::{
    CGameAudioEvent, CGameFrameInput, CGameModule, CGameOutput, HudAlertChannel,
};
use crate::events::GAMESOUND_MAX;
use crate::objectives::{CS_OID_TRIGGERS, CS_SOUNDS};
use crate::state::CGameRuntime;

fn trigger_snapshot(message_num: i32, server_time: i32, team_num: i32, x: f32) -> Snapshot {
    let mut ps = PlayerState {
        command_time: server_time,
        ..PlayerState::default()
    };
    ps.stats[0] = 100;
    ps.mins = Vec3::new(-15.0, -15.0, -24.0);
    ps.maxs = Vec3::new(15.0, 15.0, 32.0);
    Snapshot {
        server_time,
        message_num,
        valid: true,
        player_state: ps,
        entities: vec![EntityState {
            number: 80,
            e_type: ET_OID_TRIGGER,
            e_flags: EF_FAKEBMODEL,
            solid: 16 | 16 << 8 | 48 << 16,
            team_num,
            pos: Trajectory {
                tr_type: TrajectoryType::Stationary,
                tr_base: Vec3::new(x, 0.0, 0.0),
                ..Trajectory::default()
            },
            ..EntityState::default()
        }],
        ..Snapshot::default()
    }
}

fn objective_prints(out: &CGameOutput) -> Vec<&str> {
    out.alerts
        .iter()
        .filter(|a| a.channel == HudAlertChannel::ObjectivePrint)
        .map(|a| a.message.as_str())
        .collect()
}

#[test]
fn near_objective_alert_emits_once_on_entry_suppresses_steady_frames_and_tracks_changes() {
    let mut rt = CGameRuntime::default();
    let mut gs = Gamestate {
        client_num: 0,
        ..Gamestate::default()
    };
    gs.configstrings
        .insert(CS_OID_TRIGGERS + 1, "the Old City Wall".to_owned());
    gs.configstrings
        .insert(CS_OID_TRIGGERS + 2, "the North Radar".to_owned());
    rt.on_gamestate(&gs).expect("gamestate");

    let clipmap = ClipMap::empty();
    rt.on_snapshot(Arc::new(trigger_snapshot(1, 1000, 1, 20.0)))
        .expect("snap 1");

    // Frame 1 at t=1000: enters trigger 1 -> emits once.
    let out = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1000,
                ..CGameFrameInput::default()
            },
        )
        .expect("frame 1");
    assert_eq!(objective_prints(&out), ["You are near the Old City Wall"]);

    // Consecutive high-FPS frames within OBJECTIVE_PRINT_REFRESH_MS suppress duplicates.
    for t in [1008, 1016, 1032, 1064, 1100] {
        let steady = rt
            .tick_frame(
                &clipmap,
                CGameFrameInput {
                    cg_time_ms: t,
                    ..CGameFrameInput::default()
                },
            )
            .expect("steady frame");
        assert!(
            objective_prints(&steady).is_empty(),
            "steady frame at {t} ms must not re-emit ObjectivePrint"
        );
    }

    // After OBJECTIVE_PRINT_REFRESH_MS (125 ms), emits one refresh to keep TTL alive.
    let refresh = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1125,
                ..CGameFrameInput::default()
            },
        )
        .expect("refresh frame");
    let refreshed = objective_prints(&refresh);
    assert_eq!(refreshed, ["You are near the Old City Wall"]);

    // Switching to a different trigger immediately emits the new hint without waiting.
    rt.on_snapshot(Arc::new(trigger_snapshot(2, 1140, 2, 20.0)))
        .expect("snap 2");
    let switched = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1140,
                ..CGameFrameInput::default()
            },
        )
        .expect("switched frame");
    let switched_prints = objective_prints(&switched);
    assert_eq!(switched_prints, ["You are near the North Radar"]);

    // Leaving and re-entering immediately re-emits.
    rt.on_snapshot(Arc::new(trigger_snapshot(3, 1150, 2, 400.0)))
        .expect("snap 3");
    let left = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1150,
                ..CGameFrameInput::default()
            },
        )
        .expect("left frame");
    assert!(objective_prints(&left).is_empty());

    rt.on_snapshot(Arc::new(trigger_snapshot(4, 1160, 2, 20.0)))
        .expect("snap 4");
    let reentered = rt
        .tick_frame(
            &clipmap,
            CGameFrameInput {
                cg_time_ms: 1160,
                ..CGameFrameInput::default()
            },
        )
        .expect("reentered frame");
    let reentered_prints = objective_prints(&reentered);
    assert_eq!(reentered_prints, ["You are near the North Radar"]);
}

#[test]
fn tick_frame_into_reuses_output_buffers_and_keeps_looping_sounds_zero_alloc() {
    let mut rt = CGameRuntime::default();
    let mut gs = Gamestate {
        client_num: 0,
        ..Gamestate::default()
    };
    gs.configstrings
        .insert(CS_SOUNDS + 1, "sound/world/hum.wav".to_owned());
    rt.on_gamestate(&gs).expect("gamestate");

    let make_snap = |message_num: i32, server_time: i32, loop_sound: i32| Snapshot {
        server_time,
        message_num,
        valid: true,
        player_state: PlayerState {
            command_time: server_time,
            ..PlayerState::default()
        },
        entities: vec![EntityState {
            number: 90,
            e_type: ET_SPEAKER,
            loop_sound,
            pos: Trajectory {
                tr_type: TrajectoryType::Stationary,
                tr_base: Vec3::new(100.0, 200.0, 32.0),
                ..Trajectory::default()
            },
            ..EntityState::default()
        }],
        ..Snapshot::default()
    };

    let clipmap = ClipMap::empty();
    rt.on_snapshot(Arc::new(make_snap(1, 1000, GAMESOUND_MAX + 1)))
        .expect("snap 1");

    let mut out = CGameOutput::new();
    out.render.reserve(16);
    out.audio.reserve(16);
    let render_ptr = out.render.as_ptr();
    let audio_ptr = out.audio.as_ptr();

    rt.tick_frame_into(
        &clipmap,
        CGameFrameInput {
            cg_time_ms: 1000,
            ..CGameFrameInput::default()
        },
        &mut out,
    )
    .expect("frame 1");
    assert_eq!(out.render.as_ptr(), render_ptr);
    assert_eq!(out.audio.as_ptr(), audio_ptr);
    let first_loop_path = out
        .audio
        .iter()
        .find_map(|ev| match ev {
            CGameAudioEvent::Looping {
                entity_num: 90,
                sound_path,
                ..
            } => Some(Arc::clone(sound_path)),
            _ => None,
        })
        .expect("frame 1 emits Looping");
    assert_eq!(first_loop_path.as_ref(), "sound/world/hum.wav");

    // Second steady frame keeps emitting for client keepalive while reusing buffers and Arc.
    rt.tick_frame_into(
        &clipmap,
        CGameFrameInput {
            cg_time_ms: 1016,
            ..CGameFrameInput::default()
        },
        &mut out,
    )
    .expect("frame 2");
    assert_eq!(out.render.as_ptr(), render_ptr);
    assert_eq!(out.audio.as_ptr(), audio_ptr);
    let second_loop_path = out
        .audio
        .iter()
        .find_map(|ev| match ev {
            CGameAudioEvent::Looping {
                entity_num: 90,
                sound_path,
                ..
            } => Some(Arc::clone(sound_path)),
            _ => None,
        })
        .expect("frame 2 keeps emitting Looping for keepalive");
    assert!(Arc::ptr_eq(&first_loop_path, &second_loop_path));

    // Dropping `loop_sound` emits `StopEntity`.
    rt.on_snapshot(Arc::new(make_snap(2, 1050, 0)))
        .expect("snap 2");
    rt.tick_frame_into(
        &clipmap,
        CGameFrameInput {
            cg_time_ms: 1050,
            ..CGameFrameInput::default()
        },
        &mut out,
    )
    .expect("frame 3");
    assert!(
        out.audio
            .iter()
            .any(|ev| matches!(ev, CGameAudioEvent::StopEntity { entity_num: 90 }))
    );
}
