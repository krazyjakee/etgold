//! Spectator and limbo follow-cam (`follow`, `follownext`, `followprev`, `PMF_FOLLOW`, #188) and
//! the wounded medic view lock (`WolfFindMedic`).

use etgold_net::{UserCmd, buttons};
use etgold_physics::bg_classes::PC_MEDIC;
use etgold_physics::{PmFlags, STAT_PLAYER_CLASS};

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
fn spectators_follow_cycle_and_drop_back_to_free_flight() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    // A fresh human (spectator), then Allies 1 and Axis 2.
    host.client_connect(0, true, false, &mut bridge)
        .expect("connect");
    for cid in [0, 1, 2] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    assert!(host.players[&0].spectator);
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
    think(
        &mut host,
        &mut bridge,
        0,
        cmd(150, buttons::BUTTON_ACTIVATE),
    );
    assert_eq!(follows(&host, 0), None);
    assert_eq!(
        host.client_player_state(0).origin,
        host.client_player_state(1).origin
    );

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
