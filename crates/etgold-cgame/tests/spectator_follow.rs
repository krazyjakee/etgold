//! Follow-spectating through the full cgame frame (Issue #54): the followed player's view is
//! interpolated between snapshots with no usercmd replay, and switching targets hard-cuts.

use etgold_cgame::{CGameFrameInput, CGameRenderEvent, CGameRuntime};
use etgold_net::{PlayerState, Snapshot, UserCmd};
use etgold_physics::{ClipMap, PmFlags, STAT_HEALTH};
use glam::Vec3;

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
