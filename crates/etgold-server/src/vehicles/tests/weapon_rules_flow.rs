//! Weapon rule details and medic fidelity (parity audit A#24-26, A#37-38, B7 #67 / #69 / #70,
//! #170): knife backstab and covert ops damage, the flamethrower's chunks, burning and
//! afterburn, syringe refunds and the revive lock.

use etgold_net::UserCmd;
use etgold_physics::bg_classes::{PC_COVERTOPS, PC_MEDIC, WP_KNIFE, WP_MEDIC_SYRINGE};
use etgold_physics::{PmFlags, weapon_entry};
use glam::Vec3;

use super::super::combat::{MOD_BACKSTAB, MOD_FLAMETHROWER};
use super::super::ordnance::{ET_EVENTS, EV_OBITUARY, PW_INVULNERABLE};
use super::super::player::bullet_weapon_params;
use super::{HitscanShot, NativeVehicleGameHost, TestBridge, duel_test_world, test_host, think};
use crate::game_abi::{GameEngineBridge, GameHost};
use crate::vehicles::weapon_slot;

fn place(host: &mut NativeVehicleGameHost, cid: i32, origin: Vec3) {
    if let Some(p) = host.players.get_mut(&cid) {
        p.pm_ps.origin = origin;
        p.wire_ps.origin = origin;
    }
}

fn aim(host: &mut NativeVehicleGameHost, cid: i32, angles: Vec3) {
    if let Some(p) = host.players.get_mut(&cid) {
        p.pm_ps.view_angles = angles;
        p.wire_ps.viewangles = angles;
    }
}

fn health_set(host: &mut NativeVehicleGameHost, cid: i32, health: i32) {
    if let Some(p) = host.players.get_mut(&cid) {
        p.health = health;
        p.pm_ps.stats[etgold_physics::STAT_HEALTH] = health;
        p.wire_ps.stats[etgold_physics::STAT_HEALTH] = health as i16;
    }
}

fn obituary(host: &NativeVehicleGameHost, mod_id: i32) -> bool {
    host.snapshot_entities()
        .iter()
        .any(|e| e.e_type == ET_EVENTS + EV_OBITUARY && e.event_parm == mod_id)
}

/// Two-player duel (0 axis, 1 allies) with client 0 at the origin looking down +X.
fn duel() -> (NativeVehicleGameHost, TestBridge) {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("axis");
    host.client_begin(1, &mut bridge).expect("allies");
    place(&mut host, 0, Vec3::new(0.0, 0.0, 24.0));
    aim(&mut host, 0, Vec3::ZERO);
    (host, bridge)
}

fn stab(host: &mut NativeVehicleGameHost, bridge: &TestBridge, level_time: i32) {
    let knife =
        HitscanShot::for_bullet_weapon(WP_KNIFE, bullet_weapon_params(WP_KNIFE).expect("knife"));
    let eye = Vec3::new(0.0, 0.0, 50.0);
    let world = bridge.collision_world();
    host.apply_hitscan_shot(0, 0, eye, Vec3::X, knife, level_time, world);
}

#[test]
fn knife_deals_ten_plus_rand_doubles_for_covert_ops_and_backstabs_for_one_hundred() {
    let (mut host, bridge) = duel();
    place(&mut host, 1, Vec3::new(40.0, 0.0, 24.0));

    // Face to face: 10 + rand() % 5.
    aim(&mut host, 1, Vec3::new(0.0, 180.0, 0.0));
    stab(&mut host, &bridge, 100);
    let health = host.player_health(1).expect("target");
    assert!((86..=90).contains(&health), "frontal stab left {health}");

    // Covert ops: (10 << 1) + rand() % 5.
    host.set_player_class(0, PC_COVERTOPS);
    health_set(&mut host, 1, 100);
    stab(&mut host, &bridge, 200);
    let health = host.player_health(1).expect("target");
    assert!((76..=80).contains(&health), "covert stab left {health}");

    // From behind: 100 + rand() % 5 and `MOD_BACKSTAB` (no medic yell).
    health_set(&mut host, 1, 100);
    aim(&mut host, 1, Vec3::ZERO);
    stab(&mut host, &bridge, 300);
    let health = host.player_health(1).expect("target");
    assert!((-4..=0).contains(&health), "backstab left {health}");
    assert!(obituary(&host, MOD_BACKSTAB));
}

#[test]
fn flame_chunks_burn_enemies_then_the_fire_burns_out() {
    let (mut host, bridge) = duel();
    place(&mut host, 1, Vec3::new(150.0, 0.0, 24.0));
    aim(&mut host, 1, Vec3::new(0.0, 180.0, 0.0));

    // `fire_flamechunk` spawns on every other 50 ms shot.
    host.fire_flamethrower(0, 100, bridge.collision_world());
    host.fire_flamethrower(0, 150, bridge.collision_world());
    assert_eq!(host.flames.chunk_count(), 1);

    let mut t = 100;
    while host.player_health(1) == Some(100) && t < 1_000 {
        t += 50;
        host.run_flames(t, bridge.collision_world());
    }
    // `G_BurnMeGood`: 5 damage per burn, and the target catches fire for 2 s.
    assert_eq!(host.player_health(1), Some(95), "first burn at {t}");
    let burn = host.players[&1].burn;
    assert_eq!((burn.on_fire_start, burn.on_fire_end), (t, t + 2_000));
    assert_eq!(burn.attacker, 0);
    assert_eq!(host.client_player_state(1).on_fire_start, t);
    let es = host
        .snapshot_entities()
        .into_iter()
        .find(|e| e.number == 1)
        .expect("player entity");
    assert_eq!((es.on_fire_start, es.on_fire_end), (t, t + 2_000));

    // The chunk dies after ~2 s and the afterburn after `FIRE_FLASH_TIME`; then no more damage.
    while t < 4_500 {
        t += 50;
        host.run_flames(t, bridge.collision_world());
    }
    assert_eq!(host.flames.chunk_count(), 0);
    let settled = host.player_health(1).expect("target");
    assert!(settled < 95, "kept burning: {settled}");
    while t < 6_000 {
        t += 50;
        host.run_flames(t, bridge.collision_world());
    }
    assert_eq!(host.player_health(1), Some(settled));
}

#[test]
fn afterburn_ticks_every_400_ms_while_alight() {
    let (mut host, bridge) = duel();
    if let Some(p) = host.players.get_mut(&1) {
        p.burn.on_fire_start = 1_000;
        p.burn.on_fire_end = 3_000;
        p.burn.attacker = 0;
    }
    let world = bridge.collision_world();
    host.run_flames(1_000, world);
    assert_eq!(host.player_health(1), Some(95));
    host.run_flames(1_200, world);
    assert_eq!(host.player_health(1), Some(95), "MIN_BURN_INTERVAL");
    host.run_flames(1_399, world);
    assert_eq!(host.player_health(1), Some(90));
    host.run_flames(3_100, world);
    assert_eq!(host.player_health(1), Some(90), "the fire is out");

    // A burning death is credited to the flamer as `MOD_FLAMETHROWER`.
    health_set(&mut host, 1, 5);
    if let Some(p) = host.players.get_mut(&1) {
        p.burn.on_fire_end = 6_000;
    }
    host.run_flames(4_000, bridge.collision_world());
    assert_eq!(host.player_health(1), Some(0));
    assert!(obituary(&host, MOD_FLAMETHROWER));
}

#[test]
fn flames_spare_teammates_and_the_invulnerable_but_burn_a_careless_flamer() {
    let (mut host, mut bridge) = duel();
    host.client_begin(2, &mut bridge).expect("axis 2");
    place(&mut host, 1, Vec3::new(2_000.0, 2_000.0, 24.0));
    place(&mut host, 2, Vec3::new(150.0, 0.0, 24.0));

    // Friendly fire is off: a teammate in the stream is untouched.
    host.fire_flamethrower(0, 100, bridge.collision_world());
    for t in (150..=2_500).step_by(50) {
        host.run_flames(t, bridge.collision_world());
    }
    assert_eq!(host.player_health(2), Some(100));
    assert_eq!(host.players[&2].burn.on_fire_end, 0);

    // A spawn-protected enemy does not catch fire.
    place(&mut host, 2, Vec3::new(-2_000.0, 2_000.0, 24.0));
    place(&mut host, 1, Vec3::new(150.0, 0.0, 24.0));
    if let Some(p) = host.players.get_mut(&1) {
        p.wire_ps.powerups[PW_INVULNERABLE] = 99_000;
    }
    host.fire_flamethrower(0, 3_000, bridge.collision_world());
    host.fire_flamethrower(0, 3_050, bridge.collision_world());
    for t in (3_050..=5_500).step_by(50) {
        host.run_flames(t, bridge.collision_world());
    }
    assert_eq!(host.player_health(1), Some(100));
    assert!(host.players[&1].burn.on_fire_end < 5_500);

    // Aiming the nozzle at your own feet sets you alight (`Weapon_FlamethrowerFire`).
    aim(&mut host, 0, Vec3::new(89.0, 0.0, 0.0));
    host.fire_flamethrower(0, 6_000, bridge.collision_world());
    assert_eq!(host.player_health(0), Some(95));
    assert_eq!(host.players[&0].burn.on_fire_end, 8_000);
}

#[test]
fn missed_syringes_are_refunded_and_revives_lock_the_player() {
    let (mut host, mut bridge) = duel();
    host.client_begin(2, &mut bridge).expect("axis 2");
    host.set_player_class(0, PC_MEDIC);
    let clip = weapon_slot(weapon_entry(WP_MEDIC_SYRINGE).clip_index);
    let before = host.players[&0].pm_ps.ammoclip[clip];

    // Nobody to revive: `Weapon_Syringe` gives the syringe back.
    place(&mut host, 1, Vec3::new(2_000.0, 2_000.0, 24.0));
    place(&mut host, 2, Vec3::new(-2_000.0, 2_000.0, 24.0));
    host.syringe_revive(0, 100, bridge.collision_world());
    assert_eq!(host.players[&0].pm_ps.ammoclip[clip], before + 1);
    assert_eq!(
        i32::from(host.client_player_state(0).ammoclip[clip]),
        before + 1
    );

    // A revive uses it, and `ReviveEntity` locks the patient for the 2.1 s stand-up.
    place(&mut host, 2, Vec3::new(200.0, 0.0, 24.0));
    host.kill_player(2, 150, bridge.collision_world());
    place(&mut host, 0, Vec3::new(180.0, 0.0, 24.0));
    aim(&mut host, 0, Vec3::new(80.0, 0.0, 0.0));
    host.syringe_revive(0, 200, bridge.collision_world());
    assert!(host.player_health(2).is_some_and(|h| h > 0), "revived");
    assert_eq!(host.players[&0].pm_ps.ammoclip[clip], before + 1);
    let p2 = &host.players[&2];
    assert!(p2.pm_ps.pm_flags.contains(PmFlags::TIME_LOCKPLAYER));
    assert_eq!(p2.pm_ps.pm_time, 2_100);
    assert_eq!(host.client_player_state(2).pm_time, 2_100);

    let start = host.players[&2].pm_ps.origin;
    for t in (250..=1_200).step_by(50) {
        let run = UserCmd {
            server_time: t,
            forward_move: 127,
            ..Default::default()
        };
        think(&mut host, &mut bridge, 2, run);
    }
    let moved = (host.players[&2].pm_ps.origin - start).truncate().length();
    assert!(moved < 1.0, "moved {moved} while locked");
}
