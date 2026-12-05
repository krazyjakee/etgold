//! Follow-spectating through the full cgame frame: the followed player's view is
//! interpolated between snapshots with no usercmd replay, and switching targets hard-cuts.

use etgold_cgame::weapons::WeaponId;
use etgold_cgame::{CGameFrameInput, CGameRenderEvent, CGameRuntime};
use etgold_net::{
    PlayerState, PlayerVehicleSeat, Snapshot, UserCmd, VehicleNetState, encode_player_vehicle_seat,
};
use etgold_physics::{ClipMap, PmFlags, STAT_HEALTH};
use glam::{Vec2, Vec3};

fn follow_snapshot(server_time: i32, client_num: i32, x: f32) -> Snapshot {
    let mut ps = PlayerState {
        client_num,
        command_time: server_time,
        pm_flags: PmFlags::FOLLOW.bits() as i32,
        origin: Vec3::new(x, 0.0, 0.0),
        viewangles: Vec3::new(0.0, x / 10.0, 0.0),
        viewheight: 40,
        ..PlayerState::default()
    };
    ps.stats[STAT_HEALTH] = 100;
    Snapshot {
        server_time,
        message_num: server_time / 50,
        valid: true,
        player_state: ps,
        ..Snapshot::default()
    }
}

fn camera(rt: &mut CGameRuntime, clipmap: &ClipMap, time: i32) -> (Vec3, Vec3) {
    let out = rt
        .tick_frame(
            clipmap,
            CGameFrameInput {
                cg_time_ms: time,
                ..CGameFrameInput::default()
            },
        )
        .expect("frame");
    out.render
        .iter()
        .find_map(|r| match r {
            CGameRenderEvent::CameraUpdate {
                origin,
                angles_deg,
                third_person,
                ..
            } => {
                assert!(!third_person, "first-person follow view");
                Some((*origin, *angles_deg))
            }
            _ => None,
        })
        .expect("camera")
}

#[test]
fn follow_view_interpolates_without_replaying_usercmds_and_hard_cuts_on_switch() {
    let clipmap = ClipMap::empty();
    let mut rt = CGameRuntime::default();
    rt.interpolator.push_snapshot(follow_snapshot(1000, 5, 0.0));
    rt.interpolator
        .push_snapshot(follow_snapshot(1050, 5, 100.0));
    for t in [1005, 1015, 1025] {
        rt.prediction.record_usercmd(UserCmd {
            server_time: t,
            forward_move: 127,
            ..UserCmd::default()
        });
    }

    let (origin, angles) = camera(&mut rt, &clipmap, 1025);
    assert!(
        (origin.x - 50.0).abs() < 1e-3,
        "smooth follow view: {origin:?}"
    );
    assert!(
        (origin.z - 40.0).abs() < 1e-3,
        "eye height of the followed player"
    );
    assert!(
        (angles.y - 5.0).abs() < 1e-3,
        "followed player's view angles lerp too"
    );
    assert_eq!(
        rt.prediction.last_replayed_count(),
        0,
        "zero usercmds replayed"
    );

    // Switch from client 5 to client 7 across the map.
    rt.interpolator
        .push_snapshot(follow_snapshot(1100, 7, 5000.0));
    let (origin, _) = camera(&mut rt, &clipmap, 1075);
    assert!(
        (origin.x - 100.0).abs() < 1e-3,
        "no lerp across the map: {origin:?}"
    );
    let (origin, _) = camera(&mut rt, &clipmap, 1100);
    assert!(
        (origin.x - 5000.0).abs() < 1e-3,
        "snaps to the new target: {origin:?}"
    );
}

#[test]
fn follow_spectator_mouse_movement_does_not_sway_followed_viewmodel() {
    let clipmap = ClipMap::empty();
    let mut rt = CGameRuntime::default();
    let mut snap0 = follow_snapshot(1000, 5, 0.0);
    snap0.player_state.weapon = WeaponId::Mp40.as_i32();
    let mut snap1 = follow_snapshot(1050, 5, 0.0);
    snap1.player_state.weapon = WeaponId::Mp40.as_i32();
    rt.interpolator.push_snapshot(snap0);
    rt.interpolator.push_snapshot(snap1);

    for step in 0..10 {
        let out = rt
            .tick_frame(
                &clipmap,
                CGameFrameInput {
                    cg_time_ms: 1000 + step * 5,
                    dt_sec: 1.0 / 60.0,
                    look_delta_deg: Vec2::new(15.0, -25.0),
                    ..CGameFrameInput::default()
                },
            )
            .expect("frame");
        let angles_deg = out
            .render
            .iter()
            .find_map(|r| match r {
                CGameRenderEvent::ViewModelUpdate { angles_deg, .. } => Some(*angles_deg),
                _ => None,
            })
            .expect("first-person viewmodel while following");
        assert!(
            angles_deg.length() < 1e-5,
            "step {step}: spectator mouse movement swayed followed viewmodel: {angles_deg:?}"
        );
    }
}

#[test]
fn follow_vehicle_camera_moves_smoothly_at_high_fps_and_across_late_snapshots() {
    let clipmap = ClipMap::empty();
    let mut rt = CGameRuntime::default();
    let vehicle_num = 80;
    let make_snap = |server_time: i32| {
        let s = (server_time - 1000) as f32 * 0.001;
        let vx = 200.0 + 400.0 * s;
        let x = 200.0 * s + 200.0 * s * s;
        let mut veh = VehicleNetState {
            entity_num: vehicle_num,
            vehicle_type_id: 1,
            origin: Vec3::new(x, 0.0, 0.0),
            velocity: Vec3::new(vx, 0.0, 0.0),
            health: 1000,
            max_health: 1000,
            forward_speed: vx,
            seat_count: 2,
            ..VehicleNetState::default()
        };
        veh.occupants[0] = Some(5);
        let mut ps = PlayerState {
            client_num: 5,
            command_time: server_time,
            pm_flags: PmFlags::FOLLOW.bits() as i32,
            origin: Vec3::new(x, 0.0, 0.0),
            velocity: Vec3::new(vx, 0.0, 0.0),
            viewangles: Vec3::ZERO,
            viewheight: 40,
            ..PlayerState::default()
        };
        ps.stats[STAT_HEALTH] = 100;
        encode_player_vehicle_seat(
            &mut ps,
            Some(PlayerVehicleSeat {
                vehicle_entity_num: vehicle_num,
                seat_index: 0,
            }),
        );
        Snapshot {
            server_time,
            message_num: server_time / 50,
            valid: true,
            player_state: ps,
            entities: vec![veh.to_entity_state(server_time, 0)],
            ..Snapshot::default()
        }
    };

    rt.interpolator.push_snapshot(make_snap(1000));
    rt.interpolator.push_snapshot(make_snap(1050));

    let mut next_snap_time = 1100;
    let mut prev_x: Option<f32> = None;
    let frame_step_ms = 1000.0 / 240.0;
    for frame in 0..108 {
        let now_ms = 1000.0 + frame as f64 * frame_step_ms;
        // Deliver snapshot 1100 2 ms late (while extrapolating past 1050), then deliver 1150+
        // on time while the late-arrival correction is still active.
        while next_snap_time <= 1500 {
            let arrive_ms = if next_snap_time == 1100 {
                1052.0
            } else {
                f64::from(next_snap_time - 50)
            };
            if now_ms >= arrive_ms {
                rt.interpolator.push_snapshot(make_snap(next_snap_time));
                next_snap_time += 50;
            } else {
                break;
            }
        }
        let cg_time_ms = now_ms.floor() as i32;
        let sub_ms = (now_ms - f64::from(cg_time_ms)) as f32;
        let out = rt
            .tick_frame(
                &clipmap,
                CGameFrameInput {
                    cg_time_ms,
                    sub_ms,
                    dt_sec: (frame_step_ms * 0.001) as f32,
                    ..CGameFrameInput::default()
                },
            )
            .expect("frame");
        let cam_origin = out
            .render
            .iter()
            .find_map(|r| match r {
                CGameRenderEvent::CameraUpdate { origin, .. } => Some(*origin),
                _ => None,
            })
            .expect("camera");
        if let Some(prev) = prev_x {
            let dx = cam_origin.x - prev;
            assert!(
                dx > 0.2 && dx < 3.5,
                "frame {frame} (t={now_ms:.2}): bad camera step {dx:.4} ({prev:.3} -> {:.3})",
                cam_origin.x
            );
        }
        prev_x = Some(cam_origin.x);
    }
}
