//! Explosive ordnance, class abilities, spawn protection and hull-surface reach (#137).

use etgold_net::{TrajectoryType, buttons};
use etgold_physics::bg_classes::{
    PC_COVERTOPS, PC_ENGINEER as BG_PC_ENGINEER, PC_FIELDOPS, PC_MEDIC, WP_CARBINE, WP_DYNAMITE,
    WP_GRENADE_LAUNCHER, WP_MP40, WP_PANZERFAUST, WP_SATCHEL, WP_SATCHEL_DET, WP_SMOKE_MARKER,
};
use etgold_physics::{PmType, weapon_entry};
use glam::Vec3;

use super::super::combat::{
    DamageCause, EV_GIB_PLAYER, EV_MEDIC_CALL, EV_PAIN, GIB_HEALTH, MOD_SUICIDE,
};
use super::super::ordnance::{
    self, ET_AIRSTRIKE_PLANE, ET_EVENTS, ET_ITEM, ET_MISSILE, EV_AIRSTRIKEMESSAGE, EV_ARTYMESSAGE,
    EV_GENERAL_SOUND, EV_MISSILE_FALLING, EV_MISSILE_MISS, EV_OBITUARY, EV_PLAYER_REVIVE,
    ITEM_HEALTH, MISSILE_PRESTEP_TIME_MS, PW_INVULNERABLE, TEMP_EVENT_LIFETIME_MS,
    means_of_death as mods, ordnance_spec,
};
use super::super::support::TAPOUT_RESPAWN_MS;
use super::{
    NativeVehicleGameHost, TestBridge, UserCmd, custom_test_world, duel_test_world, test_host,
    think, vehicle_test_world,
};
use crate::game_abi::{GameEngineBridge, GameHost};
use crate::interest::EntityTeam;
use crate::vehicles::{CS_CHARGETIMES, PLAYER_RESPAWN_DELAY_MS, VEHICLE_ENTER_RADIUS, weapon_slot};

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
    assert!(
        host.pending_territory_events
            .iter()
            .any(|e| e.starts_with("explosion:0:"))
    );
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

    // The Axis tank shrugs off Axis explosives, and takes half from Allied ones.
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

    // Enemies are not revived; tapping out ends the wounded window.
    place(&mut host, 1, Vec3::new(200.0, 0.0, 24.0));
    host.kill_player(1, 5_600, bridge.collision_world());
    host.syringe_revive(0, 5_650, bridge.collision_world());
    assert_eq!(host.player_health(1), Some(0));
    host.kill_player(2, 5_700, bridge.collision_world());
    host.tap_out(2, 5_900);
    assert_eq!(
        host.players[&2].respawn_at_ms,
        5_700 + PLAYER_RESPAWN_DELAY_MS
    );
    host.tap_out(2, 6_800);
    assert_eq!(host.players[&2].respawn_at_ms, 5_700 + TAPOUT_RESPAWN_MS);
    host.syringe_revive(0, 6_850, bridge.collision_world());
    assert_eq!(host.player_health(2), Some(0), "tapped out: no revive");
    host.run_frame(5_700 + TAPOUT_RESPAWN_MS, &mut bridge)
        .expect("respawn");
    assert_eq!(
        host.player_health(2),
        Some(110),
        "respawns at team max health"
    );
}

#[test]
fn ammo_pack_refills_and_spawn_protection_blocks_damage_until_fired_or_expired() {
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

    // Firing breaks a fresh spawn shield.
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
    assert_eq!(host.client_player_state(2).powerups[PW_INVULNERABLE], 0);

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
        host.pliers_charge_work(2, 6_000);
    }
    let armed = host
        .ordnance
        .live
        .iter()
        .find(|o| o.spec.weapon == WP_DYNAMITE)
        .expect("dynamite");
    assert!(armed.armed && armed.fuse_at_ms == Some(36_000));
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

    // Field ops artillery: needs a full bar, plays HQ confirm, whistles in a spotter round that
    // plants team-colored spotter smoke, and arcs in seven falling `WP_ARTY` shells.
    host.set_player_class(2, PC_FIELDOPS);
    assert!(host.player_health(2).is_some_and(|h| h > 0));
    aim(&mut host, 2, Vec3::new(4.0, 0.0, 0.0));
    let now = 36_050;
    host.call_artillery(2, now, bridge.collision_world());
    assert_eq!(host.ordnance.strikes.len(), 8);
    assert_eq!(host.client_player_state(2).class_weapon_time, now);
    assert!(has_event(&host, EV_ARTYMESSAGE, 0));
    host.call_artillery(2, now + 100, bridge.collision_world());
    assert_eq!(
        host.ordnance.strikes.len(),
        8,
        "no charge for a second mission"
    );
    let mut spotter_seen = false;
    let mut falling_seen = false;
    let mut shell_seen = false;
    let mut t = now;
    while t < now + 12_500 {
        t += 50;
        host.run_frame(t, &mut bridge).expect("barrage");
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
        shell_seen |= has_event(&host, EV_MISSILE_MISS, ordnance::WP_ARTY);
    }
    assert!(spotter_seen, "spotter round should plant stationary smoke");
    assert!(
        falling_seen,
        "barrage shells should fall with EV_MISSILE_FALLING"
    );
    assert!(shell_seen && host.ordnance.strikes.is_empty());

    // A thrown smoke marker confirms at 1.5 s, plays HQ + jet sound, spawns an ET_AIRSTRIKE_PLANE
    // overhead, and queues ten bombs perpendicular to the thrower -> marker line.
    let marker = ordnance_spec(WP_SMOKE_MARKER).expect("marker");
    host.launch_ordnance(2, marker, 0, t, bridge.collision_world());
    frames(&mut host, &mut bridge, t, t + 1_650);
    assert_eq!(host.ordnance.strikes.len(), 10);
    assert_eq!(host.ordnance.planes.len(), 1);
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
    assert_eq!(host.players[&2].respawn_at_ms, 2_000 + TAPOUT_RESPAWN_MS);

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
    assert_eq!(host.players[&0].respawn_at_ms, 2_100 + TAPOUT_RESPAWN_MS);
    assert_eq!(obituaries(&host), before);
}
