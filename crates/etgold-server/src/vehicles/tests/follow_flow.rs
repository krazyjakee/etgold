//! Spectator and limbo follow-cam (`follow`, `follownext`, `followprev`, `PMF_FOLLOW`, #188) and
//! the wounded medic view lock (`WolfFindMedic`).

use etgold_net::{PlayerVehicleSeat, UserCmd, angle2short, buttons};
use etgold_physics::bg_classes::PC_MEDIC;
use etgold_physics::{CONTENTS_SOLID, ENTITYNUM_NONE, LinkedEntity, PmFlags, STAT_PLAYER_CLASS};
use glam::Vec3;

use super::{NativeVehicleGameHost, TestBridge, duel_test_world, test_host, think};
use crate::game_abi::{GameEngineBridge, GameHost};

/// The client `cid`'s snapshot follows (`PMF_FOLLOW` + `ps.clientNum`), if any.
fn follows(host: &NativeVehicleGameHost, cid: i32) -> Option<i32> {
    let view = host.client_view_state(cid);
    (view.pm_flags & PmFlags::FOLLOW.bits() as i32 != 0).then_some(view.client_num)
}

fn cmd(server_time: i32, pressed: u8) -> UserCmd {
    UserCmd {
        server_time,
        buttons: pressed,
        ..Default::default()
    }
}

#[test]
fn spectator_after_death_moves_relative_to_the_new_heading() {
    // Start each key from rest so residual noclip velocity cannot mask a stale heading.
    for (yaw, forward, right, direction) in [
        (180.0, 127, 0, Vec3::NEG_X),
        (-90.0, 0, -127, Vec3::X),
        (90.0, -127, 0, Vec3::NEG_Y),
        (180.0, 0, 127, Vec3::Y),
    ] {
        let mut bridge = TestBridge::new(duel_test_world());
        let mut host = test_host();
        host.init(1000, 1, false, &mut bridge).expect("init");
        host.client_begin(0, &mut bridge).expect("begin");
        host.kill_player(0, 1000, bridge.collision_world());
        bridge.set_argv(&["team", "s"]);
        host.client_command(0, &mut bridge).expect("spectate");
        assert!(host.players[&0].spectator);
        assert_eq!(host.players[&0].health, 0);
        let start = host.client_view_state(0).origin;
        let mut input = cmd(1048, 0);
        input.set_view_angles(0.0, yaw, 0.0);
        input.forward_move = forward;
        input.right_move = right;
        think(&mut host, &mut bridge, 0, input);

        let view = host.client_view_state(0);
        let movement = (view.origin - start).normalize_or_zero();
        assert!(
            movement.dot(direction) > 0.999,
            "{input:?} moved {movement:?}"
        );
    }
}

fn free_spectator() -> (NativeVehicleGameHost, TestBridge) {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_connect(0, true, false, &mut bridge)
        .expect("connect");
    host.client_begin(0, &mut bridge).expect("begin");
    assert!(host.players[&0].spectator);
    (host, bridge)
}

#[test]
fn spectator_pitch_clamp_publishes_the_offset_used_for_flight() {
    // Hit the pitch limit, then back away. Prediction reconstructs pitch from cmd + delta.
    for sign in [-1_i16, 1] {
        let (mut host, mut bridge) = free_spectator();
        for (time, pitch) in [(48, 90.0), (96, 45.0)] {
            let mut input = cmd(time, 0);
            input.set_view_angles(f32::from(sign) * pitch, 0.0, 0.0);
            think(&mut host, &mut bridge, 0, input);
            let view = host.client_view_state(0);
            let predicted = (input.angles[0] + view.delta_angles[0]) as i16;
            assert_eq!(predicted, sign * (16000 - angle2short(90.0 - pitch)));
            assert_eq!(angle2short(view.viewangles.x), predicted);
        }
    }
}

#[test]
fn spectator_can_strafe_while_holding_activate() {
    let (mut host, mut bridge) = free_spectator();
    let start = host.client_view_state(0).origin;
    let mut input = cmd(48, buttons::BUTTON_ACTIVATE);
    input.set_view_angles(0.0, 90.0, 0.0);
    input.wbuttons = buttons::WBUTTON_LEANRIGHT;
    think(&mut host, &mut bridge, 0, input);
    let movement = host.client_view_state(0).origin - start;
    assert!(movement.normalize_or_zero().dot(Vec3::X) > 0.999);
}

#[test]
fn spectators_follow_cycle_and_drop_back_to_free_flight() {
    // A fresh human (spectator), then Allies 1 and Axis 2.
    let (mut host, mut bridge) = free_spectator();
    for cid in [1, 2] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    assert_eq!(follows(&host, 0), None);

    bridge.set_argv(&["follow", "2"]);
    host.client_command(0, &mut bridge).expect("follow 2");
    assert_eq!(follows(&host, 0), Some(2));
    assert_eq!(
        host.client_view_state(0).origin,
        host.client_player_state(2).origin
    );
    // Game logic keeps the spectator's own state.
    let own = host.client_player_state(0);
    assert_eq!(own.client_num, 0);
    assert_eq!(own.pm_flags & PmFlags::FOLLOW.bits() as i32, 0);

    // `follownext` / `followprev` walk the slots, skipping the spectator itself.
    bridge.set_argv(&["follownext"]);
    host.client_command(0, &mut bridge).expect("follownext");
    assert_eq!(follows(&host, 0), Some(1));
    bridge.set_argv(&["followprev"]);
    host.client_command(0, &mut bridge).expect("followprev");
    assert_eq!(follows(&host, 0), Some(2));

    // `+attack` while following cycles; `+activate` drops to free flight where the followed
    // player stands.
    think(&mut host, &mut bridge, 0, cmd(50, buttons::BUTTON_ATTACK));
    assert_eq!(follows(&host, 0), Some(1));
    think(&mut host, &mut bridge, 0, cmd(100, 0));
    assert_eq!(follows(&host, 0), Some(1));
    let mut release = cmd(150, buttons::BUTTON_ACTIVATE);
    release.set_view_angles(45.0, -90.0, 0.0);
    think(&mut host, &mut bridge, 0, release);
    assert_eq!(follows(&host, 0), None);
    assert_eq!(
        host.client_player_state(0).origin,
        host.client_player_state(1).origin
    );
    // Mouse motion while detaching must not turn the first free-flight step.
    let mut fly = cmd(200, 0);
    fly.angles = release.angles;
    fly.forward_move = 127;
    think(&mut host, &mut bridge, 0, fly);
    let target = host.client_player_state(1);
    let movement = host.client_view_state(0).origin - target.origin;
    let (forward, _, _) = etgold_physics::angle_vectors(target.viewangles);
    assert!(movement.normalize_or_zero().dot(forward) > 0.999);

    // A playing team member cannot follow anyone.
    bridge.set_argv(&["follow", "2"]);
    host.client_command(1, &mut bridge)
        .expect("follow while alive");
    assert_eq!(follows(&host, 1), None);
}

#[test]
fn limbo_players_follow_living_teammates_only() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    // 0 and 2 are Axis, 1 is Allies.
    for cid in [0, 1, 2] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    let now = 1_000;
    host.last_frame_time = now;
    host.kill_player(0, now, bridge.collision_world());
    host.force_limbo(0, now);
    host.run_frame(now + 50, &mut bridge).expect("frame");

    // `limbo()`: the next living teammate, never the enemy.
    assert_eq!(follows(&host, 0), Some(2));
    let view = host.client_view_state(0);
    assert_ne!(view.pm_flags & PmFlags::LIMBO.bits() as i32, 0);
    assert_eq!(
        view.stats[STAT_PLAYER_CLASS],
        host.client_player_state(0).stats[STAT_PLAYER_CLASS]
    );
    bridge.set_argv(&["follow", "1"]);
    host.client_command(0, &mut bridge).expect("follow enemy");
    assert_eq!(follows(&host, 0), Some(2));

    // The last teammate goes down: nobody is left to follow.
    host.kill_player(2, now + 100, bridge.collision_world());
    host.force_limbo(2, now + 100);
    host.run_frame(now + 150, &mut bridge).expect("frame");
    assert_eq!(follows(&host, 0), None);
    assert_eq!(follows(&host, 2), None);
}

#[test]
fn wounded_players_look_at_the_nearest_teammate_medic() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    for cid in [0, 1, 2] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    host.set_player_class(2, PC_MEDIC);
    let now = 1_000;
    host.last_frame_time = now;
    host.kill_player(0, now, bridge.collision_world());
    host.run_frame(now + 50, &mut bridge).expect("frame");
    let ps = host.client_player_state(0);
    // `VIEWLOCK_MEDIC` on the Axis medic, not on the Allies soldier.
    assert_eq!((ps.viewlocked, ps.viewlocked_ent_num), (7, 2));
}

#[test]
fn medic_viewlock_holds_across_brief_occlusion_and_avoids_ping_pong() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    // Join 0..=4 so auto-balance puts even slots 0, 2, 4 on Axis and odd slots 1, 3 on Allies.
    for cid in [0, 1, 2, 3, 4] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    assert_eq!(host.players[&2].team, host.players[&0].team);
    assert_eq!(host.players[&4].team, host.players[&0].team);
    host.set_player_class(2, PC_MEDIC);
    host.set_player_class(4, PC_MEDIC);

    // Place downed Axis player 0 at origin, Axis medic 2 ahead (+X, 300u), Axis medic 4 behind
    // (-X, 320u) so switching between them would be a 180° flip.
    for (cid, origin) in [
        (0, Vec3::new(0.0, 0.0, 24.0)),
        (2, Vec3::new(300.0, 0.0, 24.0)),
        (4, Vec3::new(-320.0, 0.0, 24.0)),
    ] {
        let p = host.players.get_mut(&cid).expect("player");
        p.pm_ps.origin = origin;
        p.wire_ps.origin = origin;
    }

    let now = 1_000;
    host.last_frame_time = now;
    host.kill_player(0, now, bridge.collision_world());
    host.run_frame(now + 50, &mut bridge).expect("lock medic 2");
    let ps = host.client_player_state(0);
    assert_eq!((ps.viewlocked, ps.viewlocked_ent_num), (7, 2));

    // Medic 4 moves slightly closer than medic 2 (280u vs 300u), within switch hysteresis:
    // keep medic 2 instead of flipping 180° back and forth.
    {
        let m4 = host.players.get_mut(&4).expect("medic 4");
        m4.pm_ps.origin = Vec3::new(-280.0, 0.0, 24.0);
        m4.wire_ps.origin = Vec3::new(-280.0, 0.0, 24.0);
    }
    host.run_frame(now + 100, &mut bridge)
        .expect("hold medic 2 within switch hysteresis");
    let ps = host.client_player_state(0);
    assert_eq!((ps.viewlocked, ps.viewlocked_ent_num), (7, 2));

    // Move medic 4 out of range and drop a solid tree/pillar between player 0 and medic 2.
    {
        let m4 = host.players.get_mut(&4).expect("medic 4");
        m4.pm_ps.origin = Vec3::new(-2_000.0, 0.0, 24.0);
        m4.wire_ps.origin = Vec3::new(-2_000.0, 0.0, 24.0);
    }
    let pillar = LinkedEntity::with_world_bounds(
        500,
        Vec3::new(150.0, 0.0, 24.0),
        Vec3::ZERO,
        Vec3::new(-16.0, -32.0, -64.0),
        Vec3::new(16.0, 32.0, 96.0),
        CONTENTS_SOLID,
        None,
        ENTITYNUM_NONE,
    );
    bridge.link_entity(pillar);

    // Within the 600 ms LOS grace window, medic 2 stays locked instead of flickering to 0.
    host.run_frame(now + 300, &mut bridge)
        .expect("hold lock during brief occlusion");
    let ps = host.client_player_state(0);
    assert_eq!((ps.viewlocked, ps.viewlocked_ent_num), (7, 2));

    // Past the 600 ms grace window without regaining LOS, release cleanly to `VIEWLOCK_NONE`.
    host.run_frame(now + 750, &mut bridge)
        .expect("release lock after prolonged occlusion");
    let ps = host.client_player_state(0);
    assert_eq!((ps.viewlocked, ps.viewlocked_ent_num), (0, 0));

    // Unblock LOS, but seat medic 2 inside a vehicle: seated medics are not locked onto.
    bridge.unlink_entity(500);
    host.players.get_mut(&2).expect("medic 2").seat = Some(PlayerVehicleSeat {
        vehicle_entity_num: 900,
        seat_index: 0,
    });
    host.run_frame(now + 800, &mut bridge)
        .expect("ignore seated medic");
    let ps = host.client_player_state(0);
    assert_eq!((ps.viewlocked, ps.viewlocked_ent_num), (0, 0));
}
