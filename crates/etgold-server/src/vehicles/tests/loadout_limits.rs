use etgold_physics::bg_classes::{
    PC_FIELDOPS, PC_MEDIC, PC_SOLDIER, WP_BAZOOKA, WP_FLAMETHROWER, WP_MP40, WP_PANZERFAUST,
};
use etgold_physics::owns_weapon;

use super::{NativeVehicleGameHost, TestBridge, duel_test_world, test_host};
use crate::game_abi::{GameEngineBridge, GameHost};
use crate::interest::EntityTeam;

fn large_world(overrides: &[(&str, &str)]) -> (NativeVehicleGameHost, TestBridge) {
    let mut bridge = TestBridge::new(duel_test_world());
    bridge.egw_max_clients = Some(128);
    for &(name, value) in overrides {
        bridge.cvars.insert(name.to_owned(), value.to_owned());
    }
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    (host, bridge)
}

#[test]
fn full_roster_gets_six_field_ops_per_side_and_rotation_clears_limits() {
    let (mut host, mut bridge) = large_world(&[]);
    assert_eq!(
        bridge.get_configstring(43),
        r"\c0\-1\c1\16\c2\16\c3\6\c4\8\w0\3\w1\3\w2\8\w3\4\w4\8"
    );
    bridge.set_argv(&["class", "f"]);
    for cid in 0..128 {
        host.client_begin(cid, &mut bridge).expect("begin");
        host.client_command(cid, &mut bridge).expect("class");
        let expected = if cid < 12 { PC_FIELDOPS } else { PC_SOLDIER };
        assert_eq!(host.player_class(cid), Some(expected));
    }
    assert_eq!(
        bridge
            .server_commands
            .iter()
            .filter(|(_, msg)| msg.contains("Field Ops limit reached"))
            .count(),
        116
    );
    for slots in [Some(64), None] {
        host.shutdown(false, &mut bridge);
        bridge.egw_max_clients = slots;
        host.init(0, 1, false, &mut bridge).expect("init");
        assert!(bridge.get_configstring(43).is_empty());
        for cid in (0..14).step_by(2) {
            host.client_begin(cid, &mut bridge).expect("begin");
            host.set_player_class(cid, PC_FIELDOPS);
            assert_eq!(host.player_class(cid), Some(PC_FIELDOPS));
        }
    }
}

#[test]
fn warmup_restart_rechecks_saved_picks_against_new_limits() {
    let (mut host, mut bridge) = large_world(&[("team_maxFieldops", "-1")]);
    host.client_begin(0, &mut bridge).expect("begin");
    host.set_player_class(0, PC_FIELDOPS);
    host.round.preserve_sessions_next_restart = true;
    host.shutdown(true, &mut bridge);
    bridge.cvars.insert("team_maxFieldops".into(), "0".into());
    host.init(100, 1, true, &mut bridge).expect("restart");
    host.client_connect(0, false, false, &mut bridge)
        .expect("reconnect");
    host.client_begin(0, &mut bridge).expect("restore");
    assert!(!host.players[&0].spectator);
    assert_eq!(host.player_class(0), Some(PC_SOLDIER));
    assert_eq!(host.players[&0].primary_weapon, WP_MP40);
}

#[test]
fn live_and_pending_classes_reserve_slots_until_released() {
    let (mut host, mut bridge) = large_world(&[("team_maxFieldops", "1"), ("team_maxMedics", "1")]);
    for cid in [0, 2, 127] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    bridge.set_argv(&["team", "r", "f"]);
    host.client_command(0, &mut bridge).expect("first pick");
    host.client_command(0, &mut bridge).expect("reselect");
    host.client_command(127, &mut bridge)
        .expect("refused transfer");
    assert_eq!(host.players[&127].team, EntityTeam::Allies);
    assert!(host.players[&127].health > 0);
    assert!(bridge.server_commands.iter().any(|(id, msg)| {
        *id == 127 && msg.contains("Field Ops") && msg.contains("1 per team")
    }));

    bridge.set_argv(&["class", "m"]);
    host.client_command(0, &mut bridge).expect("latch medic");
    assert_eq!(host.players[&0].latched_class, PC_MEDIC);
    host.client_command(2, &mut bridge).expect("medic full");
    assert_eq!(host.players[&2].latched_class, PC_SOLDIER);
    bridge.set_argv(&["setclass", "3"]);
    host.client_command(2, &mut bridge).expect("field ops full");
    assert_eq!(host.players[&2].latched_class, PC_SOLDIER);
    host.respawn_player(0, 1000);
    host.client_command(2, &mut bridge)
        .expect("field ops freed");
    assert_eq!(host.player_class(2), Some(PC_FIELDOPS));

    bridge.set_argv(&["team", "s"]);
    host.client_command(2, &mut bridge).expect("spectate");
    host.set_player_class(0, PC_FIELDOPS);
    assert_eq!(host.player_class(0), Some(PC_FIELDOPS));
}

#[test]
fn bot_falls_back_on_its_requested_team_and_disconnect_frees_slot() {
    let (mut host, mut bridge) = large_world(&[("team_maxFieldops", "1")]);
    host.client_begin(0, &mut bridge).expect("begin");
    host.set_player_class(0, PC_FIELDOPS);
    host.client_connect(1, true, true, &mut bridge)
        .expect("bot");
    host.client_begin(1, &mut bridge).expect("begin bot");
    bridge.set_argv(&["team", "r", "f"]);
    host.client_command(1, &mut bridge).expect("bot join");
    assert_eq!(host.players[&1].team, EntityTeam::Axis);
    assert_eq!(host.players[&1].latched_class, PC_SOLDIER);
    host.client_disconnect(0, &mut bridge).expect("leave");
    host.client_command(1, &mut bridge).expect("slot open");
    assert_eq!(host.players[&1].latched_class, PC_FIELDOPS);
}

#[test]
fn weapon_quota_covers_inventory_pending_choices_and_enemy_drops() {
    let (mut host, mut bridge) = large_world(&[("team_maxPanzers", "1"), ("team_maxFlamers", "1")]);
    for cid in 0..3 {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    bridge.set_argv(&["class", "s", &WP_BAZOOKA.to_string()]);
    host.client_command(1, &mut bridge).expect("Allies");
    let drop = host
        .toss_primary_weapon(1, 1000, bridge.collision_world())
        .expect("dropped bazooka");
    bridge.set_argv(&["class", "s", &WP_PANZERFAUST.to_string()]);
    host.client_command(0, &mut bridge).expect("Axis");
    bridge.set_argv(&["class", "s", &WP_FLAMETHROWER.to_string()]);
    host.client_command(0, &mut bridge).expect("queue flamer");
    host.client_command(2, &mut bridge).expect("flamer full");
    assert_eq!(host.players[&2].primary_weapon, WP_MP40);
    assert!(!host.pickup_weapon_drop(2, drop, 2000, bridge.collision_world()));
    assert!(owns_weapon(host.players[&2].pm_ps.weapons, WP_MP40));

    host.respawn_player(0, 2500);
    assert!(host.pickup_weapon_drop(2, drop, 3000, bridge.collision_world()));
    bridge.set_argv(&["class", "s", &WP_PANZERFAUST.to_string()]);
    host.client_command(0, &mut bridge)
        .expect("rocket slot full");
    assert_eq!(host.players[&0].primary_weapon, WP_FLAMETHROWER);
}
