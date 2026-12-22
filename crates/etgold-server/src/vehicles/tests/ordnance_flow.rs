//! Explosive ordnance, class abilities, spawn protection and hull-surface reach (#137).

use etgold_net::{TrajectoryType, buttons};
use etgold_physics::bg_classes::{
    PC_COVERTOPS, PC_ENGINEER as BG_PC_ENGINEER, PC_FIELDOPS, PC_MEDIC, WP_CARBINE, WP_DYNAMITE,
    WP_GRENADE_LAUNCHER, WP_MP40, WP_PANZERFAUST, WP_SATCHEL, WP_SATCHEL_DET, WP_SMOKE_MARKER,
};
use etgold_physics::{PmFlags, PmType, weapon_entry};
use glam::Vec3;

use super::super::combat::{
    DamageCause, EV_GIB_PLAYER, EV_MEDIC_CALL, EV_PAIN, EXPLOSIVE_KNOCKBACK_MAX_XY,
    EXPLOSIVE_KNOCKBACK_MAX_Z, G_KNOCKBACK, GIB_HEALTH, MOD_SUICIDE,
};
use super::super::hitbox::{EV_PLAYER_HIT, HIT_BODYSHOT};
use super::super::ordnance::{
    self, ET_AIRSTRIKE_PLANE, ET_EVENTS, ET_ITEM, ET_MISSILE, EV_AIRSTRIKEMESSAGE, EV_ARTYMESSAGE,
    EV_GENERAL_SOUND, EV_MISSILE_FALLING, EV_MISSILE_MISS, EV_MISSILE_MISS_LARGE, EV_OBITUARY,
    EV_PLAYER_REVIVE, ITEM_HEALTH, MISSILE_PRESTEP_TIME_MS, PW_INVULNERABLE,
    TEMP_EVENT_LIFETIME_MS, means_of_death as mods, ordnance_spec,
};
use super::{
    NativeVehicleGameHost, TestBridge, UserCmd, custom_test_world, duel_test_world,
    run_to_next_wave, test_host, think, vehicle_test_world,
};
use crate::game_abi::{GameEngineBridge, GameHost};
use crate::interest::EntityTeam;
use crate::territory::TerritoryHostEvent;
use crate::vehicles::{CS_CHARGETIMES, DEATH_RESPAWN_LOCK_MS, VEHICLE_ENTER_RADIUS, weapon_slot};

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

fn frames(host: &mut NativeVehicleGameHost, bridge: &mut TestBridge, from: i32, to: i32) {
    let mut t = from;
    while t < to {
        t = (t + 50).min(to);
        host.run_frame(t, bridge).expect("run_frame");
    }
}

fn has_event(host: &NativeVehicleGameHost, event: i32, weapon: i32) -> bool {
    host.snapshot_entities()
        .iter()
        .any(|e| e.e_type == ET_EVENTS + event && e.weapon == weapon)
}

#[test]
fn grenade_splash_hurts_enemies_and_self_not_teammates_with_obituary_and_feedback() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    assert!(
        bridge
            .get_configstring(CS_CHARGETIMES)
            .contains("\\x1\\45000"),
        "charge times are published for client prediction"
    );
    for cid in [0, 1, 2] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    place(&mut host, 1, Vec3::new(200.0, 0.0, 24.0));
    place(&mut host, 2, Vec3::new(200.0, 60.0, 24.0));
    place(&mut host, 0, Vec3::new(-600.0, 0.0, 24.0));
    host.last_frame_time = 1_000;
    let grenade = ordnance_spec(WP_GRENADE_LAUNCHER).expect("grenade");
    let world = bridge.collision_world();
    host.detonate(
        grenade,
        0,
        EntityTeam::Axis,
        Vec3::new(200.0, 0.0, 0.0),
        Vec3::Z,
        1_000,
        world,
    );
    // 226 points at 24 units: a take above 190 gibs outright (`G_DamageExt`).
    assert_eq!(
        host.player_health(1),
        Some(GIB_HEALTH - 1),
        "point-blank grenade gibs"
    );
    assert!(
        host.players[&1]
            .pm_ps
            .pm_flags
            .contains(etgold_physics::PmFlags::LIMBO),
        "a gibbed body cannot be revived"
    );
    assert_eq!(host.player_health(2), Some(100), "friendly fire stays off");
    assert_eq!(host.player_health(0), Some(100), "thrower out of range");

    let ents = host.snapshot_entities();
    let blast = ents
        .iter()
        .find(|e| e.e_type == ET_EVENTS + EV_MISSILE_MISS)
        .expect("explosion temp event");
    assert_eq!((blast.weapon, blast.event_parm), (WP_GRENADE_LAUNCHER, 5));
    let obituary = ents
        .iter()
        .find(|e| e.e_type == ET_EVENTS + EV_OBITUARY)
        .expect("obituary temp event");
    assert_eq!(
        (
            obituary.other_entity_num,
            obituary.other_entity_num2,
            obituary.event_parm
        ),
        (1, 0, mods::MOD_GRENADE_LAUNCHER)
    );
    assert!(host.pending_territory_events.iter().any(|e| matches!(
        e,
        TerritoryHostEvent::Explosion {
            attacker_client_num: 0,
            ..
        }
    )));
    // The kill feed reaches every client (`SVF_BROADCAST`).
    assert!(
        host.tracked_entities(1_000)
            .iter()
            .any(|t| t.state.number == obituary.number && t.broadcast)
    );
    let gib = ents
        .iter()
        .find(|e| e.e_type == ET_EVENTS + EV_GIB_PLAYER)
        .expect("gib temp event");
    assert_eq!(gib.other_entity_num, 1);
    assert!(
        !ents.iter().any(|e| e.number == 1),
        "the gibbed body leaves the snapshot"
    );
    let events = host.drain_combat_events();
    assert!(events.iter().any(|e| e.victim == 1 && e.hit && e.indirect));
    // `P_DamageFeedback` skips the killing blow (`PM_DEAD`).
    assert_eq!(host.client_player_state(1).damage_event, 0);

    // Your own explosives still hurt you: ~200 units away from a 250 / 250 blast.
    host.detonate(
        grenade,
        0,
        EntityTeam::Axis,
        Vec3::new(-400.0, 0.0, 0.0),
        Vec3::Z,
        1_000,
        bridge.collision_world(),
    );
    let own = host.player_health(0).expect("thrower");
    assert!((45..=56).contains(&own), "self splash {own}");
    let thrower_ps = host.client_player_state(0);
    assert!(thrower_ps.damage_count > 0 && thrower_ps.damage_event == 1);
    let thrower = host
        .snapshot_entities()
        .into_iter()
        .find(|e| e.number == 0)
        .expect("thrower entity");
    assert!(thrower.events.contains(&EV_PAIN), "pain event");

    // Temp entities go away after their event window.
    host.run_frame(1_000 + TEMP_EVENT_LIFETIME_MS + 50, &mut bridge)
        .expect("frame");
    assert!(
        !host
            .snapshot_entities()
            .iter()
            .any(|e| e.e_type >= ET_EVENTS)
    );
}

#[test]
fn splash_knockback_pushes_enemies_halves_for_satchels_and_allows_explosive_jumps() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("axis");
    host.client_begin(1, &mut bridge).expect("allies");
    place(&mut host, 0, Vec3::new(-600.0, 0.0, 24.0));
    place(&mut host, 1, Vec3::new(200.0, 0.0, 24.0));
    if let Some(p) = host.players.get_mut(&1) {
        p.pm_ps.weapon = WP_MP40;
    }
    let reset_motion = |host: &mut NativeVehicleGameHost, cid: i32| {
        if let Some(p) = host.players.get_mut(&cid) {
            p.pm_ps.velocity = Vec3::ZERO;
            p.wire_ps.velocity = Vec3::ZERO;
            p.pm_ps.pm_time = 0;
            p.wire_ps.pm_time = 0;
            p.pm_ps.pm_flags.remove(PmFlags::TIME_KNOCKBACK);
            p.wire_ps.pm_flags &= !(PmFlags::TIME_KNOCKBACK.bits() as i32);
        }
    };
    let knock = |host: &NativeVehicleGameHost, cid: i32| {
        let ps = host.client_player_state(cid);
        assert_eq!(
            ps.velocity, host.players[&cid].pm_ps.velocity,
            "wire and pmove agree"
        );
        (
            ps.velocity,
            ps.pm_time,
            ps.pm_flags & PmFlags::TIME_KNOCKBACK.bits() as i32 != 0,
        )
    };
    host.last_frame_time = 1_000;
    let world = bridge.collision_world();

    // Enemy grenade 150 u to the side: 98 points, pushed away from the blast and up
    // (`dir[2] += 24`) at `98 * g_knockback / 200` u/s, `pm_time = 2 * 98`.
    let grenade = ordnance_spec(WP_GRENADE_LAUNCHER).expect("grenade");
    let side = Vec3::new(200.0, 150.0, 0.0);
    host.detonate(grenade, 0, EntityTeam::Axis, side, Vec3::Z, 1_000, world);
    assert_eq!(host.player_health(1), Some(2));
    let away = Vec3::new(0.0, -150.0, 22.0 + 24.0).normalize();
    let (v, pm_time, timed) = knock(&host, 1);
    assert!(
        (v - away * (98.0 * G_KNOCKBACK / 200.0)).length() < 0.5,
        "{v:?}"
    );
    assert!(v.y < 0.0 && v.z > 0.0);
    assert_eq!((pm_time, timed), (196, true));
    // The thrower hears the hit: `EV_PLAYER_HIT` with `HIT_BODYSHOT` (no head shots on splash).
    let thrower = host.client_player_state(0);
    assert!(
        thrower
            .events
            .iter()
            .zip(thrower.event_parms.iter())
            .any(|(&e, &parm)| e == EV_PLAYER_HIT && parm == HIT_BODYSHOT),
        "{:?}",
        thrower.events
    );

    // Satchels (and landmines) knock back half as hard: 98 / 2 = 49.
    health_set(&mut host, 1, 100);
    reset_motion(&mut host, 1);
    let satchel = ordnance_spec(WP_SATCHEL).expect("satchel");
    host.detonate(satchel, 0, EntityTeam::Axis, side, Vec3::Z, 1_100, world);
    let (v, pm_time, timed) = knock(&host, 1);
    assert!(
        (v - away * (49.0 * G_KNOCKBACK / 200.0)).length() < 0.5,
        "{v:?}"
    );
    assert_eq!((pm_time, timed), (98, true));

    // Rocket jump: your own panzerfaust 160 u behind your feet (184 points) throws you forward
    // and up, clamped to the explosive 480 u/s horizontal envelope; no vertical damping.
    health_set(&mut host, 0, 300);
    if let Some(p) = host.players.get_mut(&0) {
        p.pm_ps.weapon = WP_PANZERFAUST;
    }
    reset_motion(&mut host, 0);
    let behind = Vec3::new(-760.0, 0.0, 0.0);
    let panzer = ordnance_spec(WP_PANZERFAUST).expect("panzer");
    host.detonate(panzer, 0, EntityTeam::Axis, behind, Vec3::Z, 1_200, world);
    assert_eq!(host.player_health(0), Some(300 - 184));
    let push = Vec3::new(160.0, 0.0, 22.0 + 24.0).normalize();
    let (v, pm_time, timed) = knock(&host, 0);
    assert_eq!(v.x, EXPLOSIVE_KNOCKBACK_MAX_XY, "{v:?}");
    assert!(v.y.abs() < 1e-3);
    assert!(
        (v.z - push.z * (184.0 * G_KNOCKBACK / 200.0)).abs() < 0.5,
        "{v:?}"
    );
    assert!(v.z > 0.0 && v.z <= EXPLOSIVE_KNOCKBACK_MAX_Z);
    assert_eq!((pm_time, timed), (200, true));

    // Grenade jump: your own grenade lifts you only a quarter as much (88 points).
    health_set(&mut host, 0, 100);
    reset_motion(&mut host, 0);
    host.detonate(grenade, 0, EntityTeam::Axis, behind, Vec3::Z, 1_300, world);
    assert_eq!(host.player_health(0), Some(100 - 88));
    let full = push * (88.0 * G_KNOCKBACK / 200.0);
    let (v, _, timed) = knock(&host, 0);
    assert!((v.x - full.x).abs() < 0.5, "{v:?}");
    assert!((v.z - full.z * 0.25).abs() < 0.5, "{v:?}");
    assert!(timed);
}

#[test]
fn rocket_is_a_linear_et_missile_that_hits_the_enemy_and_grenades_arc_bounce_and_fuse() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("axis");
    host.client_begin(1, &mut bridge).expect("allies");
    host.last_frame_time = 1_000;
    let panzer = ordnance_spec(WP_PANZERFAUST).expect("panzer");
    host.launch_ordnance(0, panzer, 0, 1_000, bridge.collision_world());
    let rocket = host
        .snapshot_entities()
        .into_iter()
        .find(|e| e.e_type == ET_MISSILE)
        .expect("rocket entity");
    assert_eq!(rocket.weapon, WP_PANZERFAUST);
    assert_eq!(rocket.pos.tr_type, TrajectoryType::Linear);
    assert_eq!(rocket.pos.tr_type_raw, TrajectoryType::Linear.as_i32());
    assert_eq!(rocket.pos.tr_time, 1_000 - MISSILE_PRESTEP_TIME_MS);
    assert!(
        (rocket.pos.tr_delta.x - 2500.0).abs() < 1.0,
        "{:?}",
        rocket.pos
    );
    assert!(
        host.tracked_entities(1_000)
            .iter()
            .any(|t| t.state.number == rocket.number && !t.is_player)
    );

    frames(&mut host, &mut bridge, 1_000, 1_500);
    assert!(
        host.player_health(1).is_some_and(|h| h <= 0),
        "direct rocket hit"
    );
    assert!(
        !host
            .snapshot_entities()
            .iter()
            .any(|e| e.e_type == ET_MISSILE)
    );
    assert_eq!(
        host.player_health(0),
        Some(100),
        "shooter outside the blast"
    );

    // A hand grenade is tossed on an arc, bounces, lands and explodes on its cooked fuse.
    host.respawn_player(1, 1_500);
    let grenade = ordnance_spec(WP_GRENADE_LAUNCHER).expect("grenade");
    host.launch_ordnance(0, grenade, 1_500, 1_500, bridge.collision_world());
    let thrown = host
        .snapshot_entities()
        .into_iter()
        .find(|e| e.e_type == ET_MISSILE)
        .expect("grenade entity");
    assert_eq!(thrown.pos.tr_type, TrajectoryType::Gravity);
    assert!(thrown.pos.tr_delta.z > 0.0 && thrown.pos.tr_delta.x > 0.0);
    frames(&mut host, &mut bridge, 1_500, 2_950);
    let landed = host
        .snapshot_entities()
        .into_iter()
        .find(|e| e.e_type == ET_MISSILE)
        .expect("grenade still cooking");
    assert!(landed.event_sequence > 0, "bounced off the ground");
    assert!(landed.origin.z < 60.0, "came down: {:?}", landed.origin);
    frames(&mut host, &mut bridge, 2_950, 3_050);
    assert!(
        !host
            .snapshot_entities()
            .iter()
            .any(|e| e.e_type == ET_MISSILE)
    );
    assert!(has_event(&host, EV_MISSILE_MISS, WP_GRENADE_LAUNCHER));
}

#[test]
fn explosive_splash_reaches_vehicle_hulls_respecting_teams_and_armour() {
    let mut bridge = TestBridge::new(vehicle_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("axis");
    host.client_begin(1, &mut bridge).expect("allies");
    let grenade = ordnance_spec(WP_GRENADE_LAUNCHER).expect("grenade");
    let (tank_hp, truck_hp) = (host.vehicles[0].health, host.vehicles[1].health);
    let truck = host.vehicles[1].move_state.origin;
    let tank = host.vehicles[0].move_state.origin;

    // 100 units off the truck's flank (hull half-width 58): 250 * (1 - 100 / 250) = 150.
    host.detonate(
        grenade,
        0,
        EntityTeam::Axis,
        Vec3::new(truck.x, 158.0, truck.z),
        Vec3::Z,
        100,
        bridge.collision_world(),
    );
    let truck_loss = truck_hp - host.vehicles[1].health;
    assert!((140..=150).contains(&truck_loss), "truck took {truck_loss}");
    assert_eq!(host.vehicles[0].health, tank_hp, "far tank untouched");

    // An occupied Axis tank shrugs off Axis explosives, and takes half from Allied ones.
    host.vehicles[0].occupants[0] = Some(0);
    let near_tank = Vec3::new(tank.x, 170.0, tank.z);
    host.detonate(
        grenade,
        0,
        EntityTeam::Axis,
        near_tank,
        Vec3::Z,
        200,
        bridge.collision_world(),
    );
    assert_eq!(host.vehicles[0].health, tank_hp);
    host.detonate(
        grenade,
        1,
        EntityTeam::Allies,
        near_tank,
        Vec3::Z,
        300,
        bridge.collision_world(),
    );
    let tank_loss = tank_hp - host.vehicles[0].health;
    assert!(
        (70..=75).contains(&tank_loss),
        "armour halves splash: {tank_loss}"
    );
}

#[test]
fn medic_packs_revive_regen_and_team_max_health_with_tap_out() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    for cid in [0, 1, 2] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    host.set_player_class(0, PC_MEDIC);
    host.refresh_max_health();
    assert_eq!(host.players[&0].max_health, 123, "medic: 110 * 1.12");
    assert_eq!(host.players[&2].max_health, 110, "one medic on the team");
    assert_eq!(host.players[&1].max_health, 100, "no medic on the Allies");

    // A health pack is tossed ahead, lands, and heals the teammate who walks over it.
    host.last_frame_time = 1_000;
    host.throw_pack(
        0,
        super::super::ordnance::PackKind::Health,
        1_000,
        bridge.collision_world(),
    );
    frames(&mut host, &mut bridge, 1_000, 3_500);
    let pack = host
        .snapshot_entities()
        .into_iter()
        .find(|e| e.e_type == ET_ITEM)
        .expect("pack on the ground");
    assert_eq!(pack.modelindex, ITEM_HEALTH);
    assert_eq!(pack.pos.tr_type, TrajectoryType::Stationary);
    health_set(&mut host, 2, 50);
    place(&mut host, 2, pack.pos.tr_base + Vec3::new(0.0, 0.0, 24.0));
    host.run_frame(3_550, &mut bridge).expect("pickup");
    assert_eq!(host.player_health(2), Some(70));
    assert!(!host.snapshot_entities().iter().any(|e| e.e_type == ET_ITEM));
    assert!(
        host.client_player_state(2)
            .events
            .contains(&ordnance::EV_ITEM_PICKUP)
    );

    // Medics regenerate 3 HP a second.
    health_set(&mut host, 0, 50);
    host.run_frame(4_550, &mut bridge).expect("regen 1");
    host.run_frame(5_550, &mut bridge).expect("regen 2");
    assert_eq!(host.player_health(0), Some(56));

    // A wounded teammate is revived by a syringe aimed at the body.
    place(&mut host, 2, Vec3::new(200.0, 0.0, 24.0));
    host.kill_player(2, 5_550, bridge.collision_world());
    place(&mut host, 0, Vec3::new(180.0, 0.0, 24.0));
    aim(&mut host, 0, Vec3::new(80.0, 0.0, 0.0));
    host.syringe_revive(0, 5_600, bridge.collision_world());
    assert_eq!(host.player_health(2), Some(55), "half of 110");
    assert_eq!(host.client_player_state(2).pm_type, PmType::Normal as i32);
    let revive = host
        .snapshot_entities()
        .into_iter()
        .find(|e| e.e_type == ET_EVENTS + EV_PLAYER_REVIVE)
        .expect("revive event");
    assert_eq!(revive.client_num, 0);

    // Enemies are not revived; tapping out (after the 800 ms `respawnTime` lock) ends the
    // wounded window, and the next reinforcement wave respawns the player.
    let in_limbo = |host: &NativeVehicleGameHost, cid: i32| {
        host.players[&cid]
            .pm_ps
            .pm_flags
            .contains(etgold_physics::PmFlags::LIMBO)
    };
    place(&mut host, 1, Vec3::new(200.0, 0.0, 24.0));
    host.kill_player(1, 5_600, bridge.collision_world());
    host.syringe_revive(0, 5_650, bridge.collision_world());
    assert_eq!(host.player_health(1), Some(0));
    host.kill_player(2, 5_700, bridge.collision_world());
    assert_eq!(
        host.players[&2].respawn_at_ms,
        5_700 + DEATH_RESPAWN_LOCK_MS
    );
    host.tap_out(2, 5_700 + DEATH_RESPAWN_LOCK_MS);
    assert!(!in_limbo(&host, 2), "no tap out during the death animation");
    host.tap_out(2, 6_800);
    assert!(in_limbo(&host, 2));
    host.syringe_revive(0, 6_850, bridge.collision_world());
    assert_eq!(host.player_health(2), Some(0), "tapped out: no revive");
    host.run_frame(6_900, &mut bridge).expect("limbo frame");
    assert_eq!(host.player_health(2), Some(0), "waits for the wave");
    run_to_next_wave(&mut host, &mut bridge, 2, 6_900);
    assert_eq!(
        host.player_health(2),
        Some(110),
        "respawns at team max health"
    );
}

#[test]
fn ammo_pack_refills_and_spawn_protection_blocks_damage_until_expired() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = NativeVehicleGameHost::new();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("axis");
    host.client_begin(1, &mut bridge).expect("allies");
    host.last_frame_time = 100;
    let shielded = host
        .snapshot_entities()
        .into_iter()
        .find(|e| e.number == 1)
        .expect("allies entity");
    assert!(shielded.powerups & (1 << PW_INVULNERABLE) != 0);
    let cause = DamageCause::new(mods::MOD_MP40, WP_MP40);
    let from = Some(Vec3::new(-200.0, 0.0, 64.0));
    let world = bridge.collision_world();
    assert_eq!(host.damage_player(1, 0, 30, cause, from, 100, world), 0);
    assert_eq!(host.player_health(1), Some(100));

    host.run_frame(3_050, &mut bridge).expect("shield expires");
    let world = bridge.collision_world();
    assert_eq!(host.damage_player(1, 0, 30, cause, from, 3_050, world), 30);
    let ps = host.client_player_state(1);
    assert_eq!(ps.stats[0], 70);
    // `damage_from` is the attack direction (attacker at -X -> victim): yaw 0, which cgame
    // negates so the indicator points back at the attacker.
    assert_eq!(
        (ps.damage_event, ps.damage_count, ps.damage_yaw),
        (1, 30, 0)
    );
    assert_eq!(ps.powerups[PW_INVULNERABLE], 0);

    // Firing does not break a fresh spawn shield (ET only lets `PW_INVULNERABLE` expire).
    host.client_begin(2, &mut bridge).expect("axis 2");
    assert!(host.client_player_state(2).powerups[PW_INVULNERABLE] > 3_050);
    // `PMF_RESPAWNED`: attack must come up once after spawning before the weapon fires.
    think(
        &mut host,
        &mut bridge,
        2,
        UserCmd {
            server_time: 3_075,
            weapon: WP_MP40 as u8,
            ..Default::default()
        },
    );
    assert!(host.client_player_state(2).powerups[PW_INVULNERABLE] > 3_050);
    think(
        &mut host,
        &mut bridge,
        2,
        UserCmd {
            server_time: 3_100,
            buttons: buttons::BUTTON_ATTACK,
            weapon: WP_MP40 as u8,
            ..Default::default()
        },
    );
    assert!(host.players[&2].fired_since_spawn, "the shot went off");
    assert!(host.client_player_state(2).powerups[PW_INVULNERABLE] > 3_100);

    // Field ops ammo pack: one clip of reserve for the teammate who touches it.
    host.set_player_class(2, PC_FIELDOPS);
    let reserve = weapon_slot(weapon_entry(WP_MP40).ammo_index);
    if let Some(p0) = host.players.get_mut(&0) {
        p0.pm_ps.ammo[reserve] = 0;
    }
    host.throw_pack(
        2,
        super::super::ordnance::PackKind::Ammo,
        3_100,
        bridge.collision_world(),
    );
    frames(&mut host, &mut bridge, 3_100, 6_000);
    let pack = host
        .snapshot_entities()
        .into_iter()
        .find(|e| e.e_type == ET_ITEM)
        .expect("ammo pack");
    place(&mut host, 0, pack.pos.tr_base + Vec3::new(0.0, 0.0, 24.0));
    host.run_frame(6_050, &mut bridge).expect("pickup");
    let mp40 = weapon_entry(WP_MP40);
    assert_eq!(
        host.client_player_state(0).ammo[reserve],
        mp40.max_clip as i16
    );
}

#[test]
fn vehicle_board_and_repair_reach_is_measured_from_the_oriented_hull() {
    let mut bridge = TestBridge::new(vehicle_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("axis");
    let tank = host.vehicles[0].move_state.origin;
    let nose = tank.x + 144.0;

    // 90 units in front of the nose: 234 from the centre, but within reach of the hull.
    place(&mut host, 0, Vec3::new(nose + 90.0, 0.0, 24.0));
    assert!(Vec3::new(nose + 90.0, 0.0, tank.z).distance(tank) > VEHICLE_ENTER_RADIUS);
    let seat = host
        .try_enter_nearest_vehicle(0, bridge.collision_world())
        .expect("boards from the nose");
    assert_eq!(seat.seat_index, 0);
    assert!(host.exit_vehicle(0, bridge.collision_world()));
    place(&mut host, 0, Vec3::new(nose + 110.0, 0.0, 24.0));
    assert!(
        host.try_enter_nearest_vehicle(0, bridge.collision_world())
            .is_none(),
        "out of reach"
    );

    // Engineers repair from the nose too (the old 180-unit centre radius could not).
    host.set_player_class(0, BG_PC_ENGINEER);
    host.vehicles[0].health = 400;
    place(&mut host, 0, Vec3::new(nose + 70.0, 0.0, 24.0));
    let repaired = host
        .repair_nearest_vehicle(0, 1.0, 100, bridge.collision_world())
        .expect("repairs from the nose");
    assert!(repaired > 400);
    place(&mut host, 0, Vec3::new(nose + 90.0, 0.0, 24.0));
    assert!(
        host.repair_nearest_vehicle(0, 1.0, 100, bridge.collision_world())
            .is_none()
    );
}

#[test]
fn satchel_detonator_dynamite_arming_and_fire_support() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    for cid in [0, 1, 2] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    host.last_frame_time = 1_000;

    // Covert ops satchel: thrown, rests, blown by the detonator, which then resets.
    host.set_player_class(0, PC_COVERTOPS);
    let det = weapon_slot(weapon_entry(WP_SATCHEL_DET).clip_index);
    let sat = weapon_slot(weapon_entry(WP_SATCHEL).clip_index);
    if let Some(p0) = host.players.get_mut(&0) {
        p0.pm_ps.ammoclip[det] = 1;
        p0.pm_ps.ammoclip[sat] = 0;
    }
    let satchel = ordnance_spec(WP_SATCHEL).expect("satchel");
    host.launch_ordnance(0, satchel, 0, 1_000, bridge.collision_world());
    frames(&mut host, &mut bridge, 1_000, 3_000);
    let resting = host
        .snapshot_entities()
        .into_iter()
        .find(|e| e.e_type == ET_MISSILE && e.weapon == WP_SATCHEL)
        .expect("satchel resting");
    assert_eq!(resting.pos.tr_type, TrajectoryType::Stationary);
    place(&mut host, 1, resting.origin + Vec3::new(40.0, 0.0, 24.0));
    host.detonate_satchels(0, 3_000, bridge.collision_world());
    assert!(
        host.player_health(1).is_some_and(|h| h <= 0),
        "satchel blast"
    );
    assert!(has_event(&host, EV_MISSILE_MISS, WP_SATCHEL));
    let ps0 = host.client_player_state(0);
    assert_eq!((ps0.ammoclip[det], ps0.ammoclip[sat]), (0, 1));

    // Engineer dynamite: inert until armed with pliers, then 30 s to detonation.
    host.set_player_class(2, BG_PC_ENGINEER);
    place(&mut host, 2, Vec3::new(-200.0, 100.0, 24.0));
    let dynamite = ordnance_spec(WP_DYNAMITE).expect("dynamite");
    host.launch_ordnance(2, dynamite, 0, 3_000, bridge.collision_world());
    frames(&mut host, &mut bridge, 3_000, 6_000);
    let charge = host
        .ordnance
        .live
        .iter()
        .find(|o| o.spec.weapon == WP_DYNAMITE)
        .map(|o| (o.origin, o.armed))
        .expect("dynamite placed");
    assert!(!charge.1);
    let pending = host.bot_dynamite();
    assert!(pending.armed.is_empty());
    assert_eq!(pending.unarmed.len(), 1);
    assert_eq!(pending.unarmed[0].1, charge.0);
    let stand = charge.0 + Vec3::new(-40.0, 0.0, 24.0);
    place(&mut host, 2, stand);
    let eye = stand + Vec3::new(0.0, 0.0, host.players[&2].pm_ps.view_height as f32);
    let to = charge.0 + Vec3::new(0.0, 0.0, 4.0) - eye;
    let pitch = -to.z.atan2(to.x.hypot(to.y)).to_degrees();
    aim(
        &mut host,
        2,
        Vec3::new(pitch, to.y.atan2(to.x).to_degrees(), 0.0),
    );
    for _ in 0..36 {
        host.pliers_charge_work(2, 6_000, bridge.collision_world());
    }
    let armed = host
        .ordnance
        .live
        .iter()
        .find(|o| o.spec.weapon == WP_DYNAMITE)
        .expect("dynamite");
    assert!(armed.armed && armed.fuse_at_ms == Some(36_000));
    let observed = host.bot_dynamite();
    assert!(observed.unarmed.is_empty());
    assert_eq!(observed.armed.len(), 1);
    assert_eq!(observed.armed[0].pos, armed.origin);
    // Step well clear before it blows.
    place(&mut host, 2, Vec3::new(-1_500.0, 0.0, 24.0));
    frames(&mut host, &mut bridge, 6_000, 36_050);
    assert!(has_event(&host, EV_MISSILE_MISS, WP_DYNAMITE));
    assert!(
        !host
            .ordnance
            .live
            .iter()
            .any(|o| o.spec.weapon == WP_DYNAMITE)
    );

    // Field ops artillery (Weapon_Artillery / artillerySpotterThink): needs a full bar, plays
    // HQ confirm, and 5 s later whistles in a spotter round that plants team-colored spotter
    // smoke, then four falling `WP_ARTY` shells: the first 5.95 s +- 0.8 s after the spotter
    // round, each next one 2 s +- 0.8 s after the previous.
    host.set_player_class(2, PC_FIELDOPS);
    assert!(host.player_health(2).is_some_and(|h| h > 0));
    aim(&mut host, 2, Vec3::new(4.0, 0.0, 0.0));
    let now = 36_050;
    host.call_artillery(2, now, bridge.collision_world());
    assert_eq!(
        host.ordnance.strikes.len(),
        5,
        "spotter round + four shells"
    );
    assert_eq!(host.client_player_state(2).class_weapon_time, now);
    let budget = host.ordnance.fire_support;
    assert!(
        budget.axis_artillery + budget.allied_artillery > 0,
        "team budget charged"
    );
    assert!(has_event(&host, EV_ARTYMESSAGE, 0));
    let mut schedule: Vec<i32> = host.ordnance.strikes.iter().map(|s| s.at_ms).collect();
    schedule.sort_unstable();
    assert_eq!(schedule[0], now + 5_000, "spotter round at +5 s");
    let first_shell = schedule[1] - schedule[0];
    assert!((5_150..=6_750).contains(&first_shell), "{schedule:?}");
    for pair in schedule[1..].windows(2) {
        assert!(
            (1_200..=2_800).contains(&(pair[1] - pair[0])),
            "{schedule:?}"
        );
    }
    assert!(
        host.ordnance
            .strikes
            .iter()
            .all(|s| s.team == host.players[&2].team)
    );
    host.call_artillery(2, now + 100, bridge.collision_world());
    assert_eq!(
        host.ordnance.strikes.len(),
        5,
        "no charge for a second mission"
    );
    let mut spotter_seen = false;
    let mut falling_seen = false;
    let mut shell_seen = false;
    let mut t = now;
    while t < now + 21_500 {
        t += 50;
        host.run_frame(t, &mut bridge).expect("barrage");
        if t < now + 5_000 {
            assert_eq!(host.ordnance.strikes.len(), 5, "nothing falls before +5 s");
        }
        spotter_seen |= host
            .ordnance
            .live
            .iter()
            .any(|o| o.spec.weapon == WP_SMOKE_MARKER && !o.path.is_moving());
        falling_seen |= host.snapshot_entities().iter().any(|e| {
            e.e_type == ET_MISSILE
                && e.weapon == ordnance::WP_ARTY
                && e.events.contains(&EV_MISSILE_FALLING)
        });
        shell_seen |= has_event(&host, EV_MISSILE_MISS_LARGE, ordnance::WP_ARTY);
    }
    assert!(spotter_seen, "spotter round should plant stationary smoke");
    assert!(
        falling_seen,
        "barrage shells should fall with EV_MISSILE_FALLING"
    );
    assert!(shell_seen && host.ordnance.strikes.is_empty());

    // Signals Lv3+ Field Ops: 66% charge bar cost and doubled (8-shell + 1 spotter) barrage,
    // and leaning blocks calling artillery (`FireWeapon`).
    if let Some(p) = host.players.get_mut(&2) {
        p.stats.skill_levels[super::super::host::xp_stats::SK_SIGNALS] = 3;
        p.pm_ps.class_weapon_time = t - 28_000; // > 66% of 40 s bar, < 100%
        p.wire_ps.class_weapon_time = p.pm_ps.class_weapon_time;
        p.pm_ps.leanf = 1.0;
    }
    host.ordnance.fire_support.axis_artillery = 0;
    host.ordnance.fire_support.allied_artillery = 0;
    host.call_artillery(2, t, bridge.collision_world());
    assert!(
        host.ordnance.strikes.is_empty(),
        "leaning blocks calling artillery"
    );
    if let Some(p) = host.players.get_mut(&2) {
        p.pm_ps.leanf = 0.0;
    }
    host.call_artillery(2, t, bridge.collision_world());
    assert_eq!(
        host.ordnance.strikes.len(),
        9,
        "Signals Lv3+ calls spotter round + 8 shells at 66% charge"
    );
    host.ordnance.strikes.clear();

    // A thrown smoke marker confirms at 1.5 s, plays HQ + jet sound, spawns an ET_AIRSTRIKE_PLANE
    // overhead, queues ten bombs perpendicular to the thrower -> marker line, and charges the
    // team's airstrike budget.
    let marker = ordnance_spec(WP_SMOKE_MARKER).expect("marker");
    host.launch_ordnance(2, marker, 0, t, bridge.collision_world());
    frames(&mut host, &mut bridge, t, t + 1_650);
    assert_eq!(host.ordnance.strikes.len(), 10);
    assert_eq!(host.ordnance.planes.len(), 1);
    let budget = host.ordnance.fire_support;
    assert!(
        budget.axis_airstrike + budget.allied_airstrike > 0,
        "team budget charged"
    );
    assert!(has_event(&host, EV_AIRSTRIKEMESSAGE, 0));
    assert!(has_event(&host, EV_GENERAL_SOUND, 0));
    // Advance past `plane.spawn_ms` (`confirm + AIRSTRIKE_DELAY_MS - AIRSTRIKE_PLANE_PREROLL_MS`,
    // ~t + 2_850) into the bomber's approach before the first bomb drops (~t + 4_050).
    frames(&mut host, &mut bridge, t + 1_650, t + 3_050);
    assert!(
        host.snapshot_entities()
            .iter()
            .any(|e| e.e_type == ET_AIRSTRIKE_PLANE),
        "airstrike plane should appear in snapshots during approach"
    );
}

#[test]
fn secondary_passenger_can_lower_scope_and_fire_after_changing_seats() {
    use etgold_physics::bg_classes::{WP_GARAND, WP_GARAND_SCOPE};
    use etgold_physics::weapon::{ANIM_TOGGLEBIT, WEAP_ALTSWITCHTO};
    use etgold_physics::{EntityFlags, WeaponState};

    let mut bridge = TestBridge::new(vehicle_test_world());
    let mut host = test_host();
    host.init(0, 42, false, &mut bridge).expect("init");
    for cid in [0, 2, 1, 3, 5] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    let clip = weapon_slot(weapon_entry(WP_GARAND).clip_index);
    let player = host.players.get_mut(&5).unwrap();
    let pm = &mut player.pm_ps;
    for id in [WP_GARAND, WP_GARAND_SCOPE] {
        pm.weapons[(id >> 5) as usize] |= 1 << (id & 31);
    }
    pm.ammoclip[clip] = 3;
    pm.weapon = WP_GARAND_SCOPE;
    pm.weap_anim = WEAP_ALTSWITCHTO;
    pm.weaponstate = WeaponState::Raising as i32;
    pm.eflags.insert(EntityFlags::ZOOMING);
    player.wire_ps.weapon = pm.weapon;
    player.wire_ps.weap_anim = pm.weap_anim;
    player.wire_ps.e_flags |= EntityFlags::ZOOMING.bits() as i32;
    for (cid, index) in [(1, 0), (3, 1), (5, 2)] {
        let seat = host
            .try_enter_nearest_vehicle(cid, bridge.collision_world())
            .unwrap();
        assert_eq!(seat.seat_index, index);
    }
    let ps = host.client_player_state(5);
    assert_eq!(ps.e_flags & EntityFlags::ZOOMING.bits() as i32, 0);
    assert_ne!(ps.weap_anim & !ANIM_TOGGLEBIT, WEAP_ALTSWITCHTO);
    let mut cmd = UserCmd {
        server_time: 100,
        weapon: WP_GARAND as u8,
        ..Default::default()
    };
    host.last_frame_time = 100;
    think(&mut host, &mut bridge, 5, cmd);
    assert_eq!(host.client_player_state(5).weapon, WP_GARAND);
    assert_eq!(host.switch_seat(5, Some(3)), Some(3));
    cmd.buttons = buttons::BUTTON_ATTACK;
    cmd.server_time = 400;
    host.last_frame_time = 400;
    think(&mut host, &mut bridge, 5, cmd);
    assert_eq!(host.client_player_state(5).ammoclip[clip], 2);
}

#[test]
fn seated_truck_passenger_fires_their_own_weapon() {
    let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-400 0 24" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "150 0 32" "angle" "180" }
{ "classname" "vehicle_spawn" "vehicle_type" "transport_truck" "team" "allies" "origin" "0 0 16" "angle" "0" }
"#;
    let mut bridge = TestBridge::new(custom_test_world(ents, Vec::new()));
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    for cid in [0, 1, 3] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    host.bullet_spread = false;
    let _ = host
        .try_enter_nearest_vehicle(1, bridge.collision_world())
        .expect("driver");
    let seat = host
        .try_enter_nearest_vehicle(3, bridge.collision_world())
        .expect("passenger");
    let truck = seat.vehicle_entity_num;
    let eye = etgold_physics::vehicle_seat_world_transform(
        &host.vehicle_by_entity(truck).expect("truck").move_state,
        seat.seat_index,
    )
    .expect("pose")
    .eye_origin;
    let clip = weapon_slot(weapon_entry(WP_CARBINE).clip_index);
    if let Some(p3) = host.players.get_mut(&3) {
        p3.pm_ps.weapon = WP_CARBINE;
        p3.pm_ps.ammoclip[clip] = 1;
        p3.pm_ps.ammo[weapon_slot(weapon_entry(WP_CARBINE).ammo_index)] = 10;
    }
    place(&mut host, 0, eye + Vec3::new(0.0, 300.0, -24.0));
    let world = bridge.collision_world();
    host.fire_passenger_weapon(3, truck, eye, Vec3::new(0.0, 90.0, 0.0), 100, world);
    assert_eq!(
        host.player_health(0),
        Some(100 - 34),
        "carbine damage, not a fixed 18"
    );
    assert_eq!(host.client_player_state(3).ammoclip[clip], 0);
    // The empty clip reloads from reserve instead of firing.
    host.fire_passenger_weapon(3, truck, eye, Vec3::new(0.0, 90.0, 0.0), 5_000, world);
    assert_eq!(host.player_health(0), Some(66));
    assert!(host.client_player_state(3).ammoclip[clip] > 0);
}

#[test]
fn wounded_bodies_take_damage_until_limbo_or_gib_and_kill_goes_to_limbo() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    for cid in [0, 1, 2] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    host.last_frame_time = 1_000;
    let in_limbo = |host: &NativeVehicleGameHost, cid: i32| {
        host.players[&cid]
            .pm_ps
            .pm_flags
            .contains(etgold_physics::PmFlags::LIMBO)
    };
    let pains = |host: &NativeVehicleGameHost, cid: i32| {
        host.players[&cid]
            .es_events
            .iter()
            .filter(|&&e| e == EV_PAIN)
            .count()
    };
    let bullet = DamageCause::new(mods::MOD_MP40, WP_MP40);
    let from = Some(Vec3::new(-200.0, 0.0, 64.0));
    let world = bridge.collision_world();

    // Survivable hits grunt at most every 700 ms; the killing hit leaves a revivable body at
    // negative health that yells for a medic.
    assert_eq!(host.damage_player(1, 0, 30, bullet, from, 1_000, world), 30);
    assert_eq!(pains(&host, 1), 1);
    assert_eq!(host.damage_player(1, 0, 30, bullet, from, 1_100, world), 30);
    assert_eq!(pains(&host, 1), 1, "pain debounce");
    assert_eq!(host.damage_player(1, 0, 60, bullet, from, 1_200, world), 60);
    assert_eq!(host.player_health(1), Some(-20));
    assert!(!in_limbo(&host, 1), "wounded, still revivable");
    assert!(host.players[&1].es_events.contains(&EV_MEDIC_CALL));

    // The wounded body keeps taking bullets: below -113 it is forced into limbo, and bullets
    // never take it past GIB_HEALTH + 1.
    assert_eq!(
        host.damage_player(1, 0, 100, bullet, from, 1_300, world),
        100
    );
    assert_eq!(host.player_health(1), Some(-120));
    assert!(in_limbo(&host, 1), "FORCE_LIMBO_HEALTH");
    assert_eq!(
        host.damage_player(1, 0, 100, bullet, from, 1_400, world),
        100
    );
    assert_eq!(host.player_health(1), Some(GIB_HEALTH + 1));

    // Splash finishes it: EV_GIB_PLAYER, and the body leaves the snapshot for good.
    place(&mut host, 1, Vec3::new(200.0, 0.0, 24.0));
    let grenade = ordnance_spec(WP_GRENADE_LAUNCHER).expect("grenade");
    host.detonate(
        grenade,
        0,
        EntityTeam::Axis,
        Vec3::new(200.0, 150.0, 0.0),
        Vec3::Z,
        1_500,
        world,
    );
    assert!(host.player_health(1).is_some_and(|h| h <= GIB_HEALTH));
    let ents = host.snapshot_entities();
    assert!(
        ents.iter()
            .any(|e| e.e_type == ET_EVENTS + EV_GIB_PLAYER && e.other_entity_num == 1)
    );
    assert!(!ents.iter().any(|e| e.number == 1), "gibbed body hidden");
    assert_eq!(
        host.damage_player(1, 0, 500, bullet, from, 1_600, world),
        0,
        "gibbed bodies take no damage"
    );

    // `/kill` while alive: MOD_SUICIDE obituary and straight to limbo.
    host.cmd_kill(2, 2_000, world);
    assert!(in_limbo(&host, 2));
    let suicide = host
        .snapshot_entities()
        .into_iter()
        .find(|e| e.e_type == ET_EVENTS + EV_OBITUARY && e.other_entity_num == 2)
        .expect("suicide obituary");
    assert_eq!(
        (suicide.other_entity_num2, suicide.event_parm),
        (2, MOD_SUICIDE)
    );
    assert_eq!(
        host.players[&2].respawn_at_ms,
        2_000 + DEATH_RESPAWN_LOCK_MS
    );

    // `/kill` while wounded only taps out: no second death, timer reset or obituary.
    assert_eq!(
        host.damage_player(0, 1, 120, bullet, from, 2_100, world),
        120
    );
    assert!(!in_limbo(&host, 0));
    let obituaries = |host: &NativeVehicleGameHost| {
        host.snapshot_entities()
            .iter()
            .filter(|e| e.e_type == ET_EVENTS + EV_OBITUARY)
            .count()
    };
    let before = obituaries(&host);
    host.cmd_kill(0, 2_200, world);
    assert!(in_limbo(&host, 0));
    assert_eq!(host.players[&0].died_at_ms, 2_100);
    assert_eq!(
        host.players[&0].respawn_at_ms,
        2_100 + DEATH_RESPAWN_LOCK_MS
    );
    assert_eq!(obituaries(&host), before);
}

/// Aim `cid`, standing at its current origin, at `target`.
fn aim_at(host: &mut NativeVehicleGameHost, cid: i32, target: Vec3) {
    let p = &host.players[&cid];
    let eye = p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32);
    let to = target - eye;
    let pitch = -to.z.atan2(to.x.hypot(to.y)).to_degrees();
    aim(
        host,
        cid,
        Vec3::new(pitch, to.y.atan2(to.x).to_degrees(), 0.0),
    );
}

/// Throw a landmine from `from`, let it settle, and return its slot and resting origin.
fn settled_landmine(
    host: &mut NativeVehicleGameHost,
    bridge: &mut TestBridge,
    cid: i32,
    from: Vec3,
    now: i32,
) -> (i32, Vec3) {
    use etgold_physics::bg_classes::WP_LANDMINE;
    place(host, cid, from);
    aim(host, cid, Vec3::ZERO);
    let spec = ordnance_spec(WP_LANDMINE).expect("landmine");
    host.launch_ordnance(cid, spec, 0, now, bridge.collision_world());
    let entity_num = host
        .ordnance
        .live
        .iter()
        .filter(|o| o.spec.weapon == WP_LANDMINE)
        .map(|o| o.entity_num)
        .max()
        .expect("landmine thrown");
    frames(host, bridge, now, now + 2_000);
    let mine = host
        .ordnance
        .live
        .iter()
        .find(|o| o.entity_num == entity_num)
        .expect("landmine resting");
    assert!(!mine.path.is_moving() && !mine.armed);
    (entity_num, mine.origin)
}

fn landmine(host: &NativeVehicleGameHost, entity_num: i32) -> Option<&ordnance::LiveOrdnance> {
    host.ordnance
        .live
        .iter()
        .find(|o| o.entity_num == entity_num)
}

fn arm_landmine(host: &mut NativeVehicleGameHost, entity_num: i32, now: i32) {
    let o = host
        .ordnance
        .live
        .iter_mut()
        .find(|o| o.entity_num == entity_num)
        .expect("landmine");
    o.armed = true;
    o.armed_at_ms = now;
    o.progress = 5;
}

#[test]
fn landmine_primes_after_2s_triggers_on_enemies_and_planter_and_blows_after_step_off() {
    use etgold_physics::EntityFlags;
    use etgold_physics::bg_classes::{WP_LANDMINE, WP_PLIERS};

    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    // 0 and 2 are Axis, 1, 3 and 5 Allies.
    for cid in [0, 1, 2, 3, 5] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    host.last_frame_time = 1_000;
    let far = |x: f32, y: f32| Vec3::new(x, y, 24.0);
    place(&mut host, 0, far(-1_500.0, -1_500.0));
    place(&mut host, 1, far(1_500.0, -1_500.0));
    place(&mut host, 3, far(1_500.0, 1_500.0));
    place(&mut host, 5, far(1_500.0, 0.0));
    host.set_player_class(2, BG_PC_ENGINEER);
    let (a, m) = settled_landmine(&mut host, &mut bridge, 2, far(-200.0, 100.0), 1_000);

    // The planter arms it standing 40 units away, inside the 64-unit trigger sphere: the 2 s
    // prime delay (`G_LandminePrime`) lets them walk off without setting it off.
    arm_landmine(&mut host, a, 3_000);
    place(&mut host, 2, m + Vec3::new(-40.0, 0.0, 24.0));
    frames(&mut host, &mut bridge, 3_000, 4_500);
    assert!(!landmine(&host, a).expect("mine").triggered, "not live yet");
    place(&mut host, 2, far(-1_500.0, 1_500.0));
    frames(&mut host, &mut bridge, 4_500, 5_500);
    assert!(!landmine(&host, a).expect("mine").triggered);

    // Friendly fire is off: a teammate standing on it never sets it off.
    place(&mut host, 0, m + Vec3::new(0.0, 0.0, 24.0));
    frames(&mut host, &mut bridge, 5_500, 6_000);
    assert!(!landmine(&host, a).expect("mine").triggered, "teammate");
    place(&mut host, 0, far(-1_500.0, -1_500.0));

    // `G_LandmineSnapshotCallback`: the armed mine is kept off enemy snapshots...
    assert_eq!(host.landmine_enemy_reveal(a), Some(Vec::new()));
    let tracked = host.tracked_entities(6_000);
    let entry = tracked
        .iter()
        .find(|t| t.state.number == a)
        .expect("tracked mine");
    assert_eq!(entry.enemy_reveal, Some(Vec::new()));
    // ...except for an enemy covert ops looking through binoculars, who spots it in 2.5 s.
    host.set_player_class(3, PC_COVERTOPS);
    place(&mut host, 3, m + Vec3::new(-200.0, 0.0, 24.0));
    aim_at(&mut host, 3, m + Vec3::new(0.0, 0.0, 4.0));
    if let Some(p) = host.players.get_mut(&3) {
        p.pm_ps.eflags.insert(EntityFlags::ZOOMING);
    }
    assert_eq!(host.landmine_enemy_reveal(a), Some(vec![3]));
    frames(&mut host, &mut bridge, 6_000, 9_000);
    let mine = landmine(&host, a).expect("mine");
    assert!(mine.spotted && !mine.triggered, "landmine revealed");
    assert_eq!(
        host.landmine_enemy_reveal(a),
        None,
        "spotted mines go to everyone"
    );
    let es = host
        .snapshot_entities()
        .into_iter()
        .find(|e| e.number == a)
        .expect("mine entity");
    assert_eq!((es.effect1_time, es.modelindex2), (1, 1));
    let (at_ms, progress) = host.ordnance.mine_spot_hints[&3];
    assert_eq!(progress, 250);
    host.last_frame_time = at_ms;
    host.ordnance_cursor_hint(3, bridge.collision_world());
    assert_eq!(
        host.client_player_state(3).server_cursor_hint,
        44,
        "HINT_LANDMINE"
    );
    host.last_frame_time = 9_000;
    place(&mut host, 3, far(1_500.0, 1_500.0));

    // An enemy anywhere in the 64-unit sphere (|dz| < 45) triggers it, and it holds while they
    // stay on it...
    place(&mut host, 1, m + Vec3::new(40.0, 0.0, 24.0));
    frames(&mut host, &mut bridge, 9_000, 9_050);
    let mine = landmine(&host, a).expect("mine");
    assert!(mine.triggered && mine.fuse_at_ms.is_none());
    let es = host
        .snapshot_entities()
        .into_iter()
        .find(|e| e.number == a)
        .expect("mine entity");
    assert_eq!((es.effect1_time, es.time), (2, 9_050));
    frames(&mut host, &mut bridge, 9_050, 10_050);
    assert!(landmine(&host, a).is_some_and(|o| o.fuse_at_ms.is_none()));
    assert_eq!(host.player_health(1), Some(100));
    // ...then blows 300 ms after the last player steps off (`LandMinePostTrigger`).
    place(&mut host, 1, far(1_500.0, -1_500.0));
    frames(&mut host, &mut bridge, 10_050, 10_300);
    assert_eq!(landmine(&host, a).and_then(|o| o.fuse_at_ms), Some(10_400));
    frames(&mut host, &mut bridge, 10_300, 10_450);
    assert!(landmine(&host, a).is_none());
    assert!(has_event(&host, EV_MISSILE_MISS, WP_LANDMINE));

    // The planter sets off their own mine once it is live, and an engineer can still defuse a
    // triggered mine while someone stands on it ("don't move, engineer!").
    let (b, m) = settled_landmine(&mut host, &mut bridge, 2, far(-200.0, -600.0), 10_450);
    arm_landmine(&mut host, b, 12_450);
    place(&mut host, 2, far(-1_500.0, 1_500.0));
    frames(&mut host, &mut bridge, 12_450, 14_500);
    place(&mut host, 2, m + Vec3::new(0.0, 0.0, 24.0));
    frames(&mut host, &mut bridge, 14_500, 14_550);
    assert!(
        landmine(&host, b).is_some_and(|o| o.triggered),
        "planter triggers"
    );
    host.set_player_class(5, BG_PC_ENGINEER);
    place(&mut host, 5, m + Vec3::new(-32.0, 0.0, 24.0));
    aim_at(&mut host, 5, m + Vec3::new(0.0, 0.0, 8.0));
    if let Some(p) = host.players.get_mut(&5) {
        p.pm_ps.weapon = WP_PLIERS;
        p.wire_ps.weapon = WP_PLIERS;
    }
    for _ in 0..300 {
        if landmine(&host, b).is_none() {
            break;
        }
        host.pliers_charge_work(5, 14_550, bridge.collision_world());
    }
    assert!(landmine(&host, b).is_none(), "triggered mine defused");
    place(&mut host, 2, far(-1_500.0, 1_500.0));
    place(&mut host, 5, far(1_500.0, 0.0));
    frames(&mut host, &mut bridge, 14_550, 15_200);
    assert!(!has_event(&host, EV_MISSILE_MISS, WP_LANDMINE));
    assert_eq!(host.player_health(2), Some(100));
}
