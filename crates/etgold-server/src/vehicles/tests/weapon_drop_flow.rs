//! Dropped weapons: `TossWeapons` on limbo, the `ET_ITEM` they become, Activate pickup / swap
//! with the class rules and the 1 s cooldown, and touch ammo pickup (#187).

use etgold_net::TrajectoryType;
use etgold_physics::bg_classes::{
    PC_ENGINEER, PC_MEDIC, WP_CARBINE, WP_GPG40, WP_KAR98, WP_MP40, WP_THOMPSON,
};
use etgold_physics::{owns_weapon, weapon_entry};
use glam::Vec3;

use super::super::ordnance::{ET_ITEM, EV_ITEM_PICKUP};
use super::{NativeVehicleGameHost, TestBridge, duel_test_world, test_host};
use crate::game_abi::{GameEngineBridge, GameHost};
use crate::vehicles::weapon_slot;

/// `ITEM_WEAPON_MP40` / `ITEM_WEAPON_KAR98` in ET:Legacy's `bg_itemlist`.
const ITEM_WEAPON_MP40: i32 = 20;
const ITEM_WEAPON_KAR98: i32 = 41;

fn frames(host: &mut NativeVehicleGameHost, bridge: &mut TestBridge, from: i32, to: i32) {
    let mut t = from;
    while t < to {
        t = (t + 50).min(to);
        host.run_frame(t, bridge).expect("run_frame");
    }
}

fn place(host: &mut NativeVehicleGameHost, cid: i32, origin: Vec3) {
    if let Some(p) = host.players.get_mut(&cid) {
        p.pm_ps.origin = origin;
        p.wire_ps.origin = origin;
    }
}

fn owns(host: &NativeVehicleGameHost, cid: i32, weapon: i32) -> bool {
    owns_weapon(host.players[&cid].pm_ps.weapons, weapon)
}

fn drop_of(host: &NativeVehicleGameHost, owner: i32, weapon: i32) -> Option<(i32, Vec3, i32)> {
    host.ordnance
        .weapon_drops
        .iter()
        .find(|d| d.owner == owner && d.weapon == weapon)
        .map(|d| (d.entity_num, d.origin, d.count))
}

#[test]
fn limbo_tosses_the_primary_weapon_with_its_clip_until_it_sinks() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    for cid in [0, 1] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    host.set_player_class(0, PC_MEDIC);
    assert!(owns(&host, 0, WP_MP40));
    let clip_slot = weapon_slot(weapon_entry(WP_MP40).clip_index);
    if let Some(p) = host.players.get_mut(&0) {
        p.pm_ps.ammoclip[clip_slot] = 17;
    }

    // Wounded: nothing is dropped yet; limbo tosses the MP40 once.
    let died = 1_000;
    host.last_frame_time = died;
    host.kill_player(0, died, bridge.collision_world());
    frames(&mut host, &mut bridge, died, died + 100);
    assert!(host.ordnance.weapon_drops.is_empty());
    host.force_limbo(0, died + 100);
    host.run_frame(died + 150, &mut bridge)
        .expect("limbo frame");
    assert_eq!(host.ordnance.weapon_drops.len(), 1);
    let (_, _, count) = drop_of(&host, 0, WP_MP40).expect("MP40 dropped");
    assert_eq!(count, 17, "the clip goes with the weapon");
    assert!(!owns(&host, 0, WP_MP40));
    frames(&mut host, &mut bridge, died + 150, died + 2_000);
    assert_eq!(host.ordnance.weapon_drops.len(), 1, "tossed once");

    let item = host.ordnance.weapon_drops[0].entity_state();
    assert_eq!(item.e_type, ET_ITEM);
    assert_eq!(item.modelindex, ITEM_WEAPON_MP40);
    assert_eq!(item.other_entity_num2, 1, "dropped item");
    assert_eq!(item.pos.tr_type, TrajectoryType::Stationary, "landed");

    // A team switch enters limbo without a body: nothing more is dropped.
    host.set_player_class(1, PC_ENGINEER);
    bridge.set_argv(&["team", "r", "2", "0", "0"]);
    host.client_command(1, &mut bridge).expect("switch team");
    frames(&mut host, &mut bridge, died + 2_000, died + 2_100);
    assert_eq!(host.ordnance.weapon_drops.len(), 1);

    // `G_MagicSink`: gone 30 s after the drop.
    frames(&mut host, &mut bridge, died + 2_100, died + 31_500);
    assert!(host.ordnance.weapon_drops.is_empty());
}

#[test]
fn activate_swaps_for_a_class_primary_with_a_one_second_cooldown() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    // 0 and 2 are Axis, 1 is Allies.
    for cid in [0, 1, 2] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    if let Some(p) = host.players.get_mut(&0) {
        p.primary_weapon = WP_KAR98;
    }
    host.set_player_class(0, PC_ENGINEER);
    host.set_player_class(1, PC_ENGINEER);
    host.set_player_class(2, PC_MEDIC);
    assert!(owns(&host, 0, WP_KAR98) && owns(&host, 0, WP_GPG40));
    assert!(owns(&host, 1, WP_THOMPSON));

    let now = 1_000;
    host.last_frame_time = now;
    host.toss_primary_weapon(0, now, bridge.collision_world())
        .expect("KAR98 dropped");
    assert!(!owns(&host, 0, WP_KAR98) && !owns(&host, 0, WP_GPG40));
    frames(&mut host, &mut bridge, now, now + 2_000);
    let (kar, origin, count) = drop_of(&host, 0, WP_KAR98).expect("KAR98 on the ground");
    assert_eq!(
        host.ordnance.weapon_drops[0].entity_state().modelindex,
        ITEM_WEAPON_KAR98
    );

    // A medic has no rifle among its primaries.
    let now = now + 2_000;
    let world = bridge.collision_world();
    assert!(!host.pickup_weapon_drop(2, kar, now, world));

    // The Allied engineer looks at it from 48 u and presses Activate: the Axis rifle counts as
    // the Carbine, the Thompson is dropped in exchange.
    let stand = origin + Vec3::new(-48.0, 0.0, 24.0);
    place(&mut host, 1, stand);
    let eye = stand + Vec3::new(0.0, 0.0, host.players[&1].pm_ps.view_height as f32);
    let to = origin + Vec3::new(0.0, 0.0, 10.0) - eye;
    let pitch = (-to.z).atan2(to.truncate().length()).to_degrees();
    if let Some(p) = host.players.get_mut(&1) {
        p.pm_ps.view_angles = Vec3::new(pitch, 0.0, 0.0);
    }
    assert!(host.activate_weapon_drop(1, now, world));
    assert!(owns(&host, 1, WP_KAR98) && owns(&host, 1, WP_GPG40));
    assert!(!owns(&host, 1, WP_THOMPSON) && !owns(&host, 1, WP_CARBINE));
    let ps = &host.players[&1].pm_ps;
    assert_eq!(ps.weapon, WP_KAR98);
    assert_eq!(
        ps.ammoclip[weapon_slot(weapon_entry(WP_KAR98).clip_index)],
        count
    );
    assert!(ps.events.contains(&EV_ITEM_PICKUP));
    assert!(drop_of(&host, 0, WP_KAR98).is_none(), "picked up");
    let (thompson, ..) = drop_of(&host, 1, WP_THOMPSON).expect("Thompson dropped");

    // `dropWeaponTime`: no second swap within a second.
    let world = bridge.collision_world();
    assert!(!host.pickup_weapon_drop(1, thompson, now + 500, world));
    assert!(host.pickup_weapon_drop(1, thompson, now + 1_000, world));
    assert!(owns(&host, 1, WP_THOMPSON) && !owns(&host, 1, WP_KAR98));
}

#[test]
fn touching_a_dropped_weapon_already_carried_takes_its_ammo() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    for cid in [0, 2] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    host.set_player_class(0, PC_MEDIC);
    host.set_player_class(2, PC_MEDIC);
    let now = 1_000;
    host.last_frame_time = now;
    host.toss_primary_weapon(2, now, bridge.collision_world())
        .expect("MP40 dropped");
    // Keep the dropper (who no longer carries an MP40) out of the way.
    place(&mut host, 2, Vec3::new(-600.0, 300.0, 24.0));
    frames(&mut host, &mut bridge, now, now + 2_000);
    let (_, origin, count) = drop_of(&host, 2, WP_MP40).expect("MP40 on the ground");

    let reserve = weapon_slot(weapon_entry(WP_MP40).ammo_index);
    if let Some(p) = host.players.get_mut(&0) {
        p.pm_ps.ammo[reserve] = 0;
    }
    place(&mut host, 0, origin + Vec3::new(0.0, 0.0, 24.0));
    host.run_frame(now + 2_050, &mut bridge).expect("touch");
    assert!(host.ordnance.weapon_drops.is_empty());
    assert_eq!(host.players[&0].pm_ps.ammo[reserve], count);
    assert!(owns(&host, 0, WP_MP40));
}
