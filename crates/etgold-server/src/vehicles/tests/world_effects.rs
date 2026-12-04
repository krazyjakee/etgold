//! World damage and dead-body physics (parity audit A6 / C2 #40-41 / C3 #29 / E4, #170):
//! `G_FallDamage` from the pmove landing events, `P_WorldEffects` drowning and lava, and
//! `PM_DEAD` pmove for wounded bodies.

use etgold_net::UserCmd;
use etgold_physics::{
    CONTENTS_LAVA, CONTENTS_WATER, DEAD_VIEWHEIGHT, ENTITYNUM_NONE, ENTITYNUM_WORLD,
    EV_FALL_DMG_10, EV_FALL_DMG_15, EV_FALL_DMG_25, EV_FALL_DMG_50, EV_FALL_NDIE, PmFlags, PmType,
    STAND_MAXS, STAT_AIRLEFT, STAT_HEALTH,
};
use glam::Vec3;

use super::super::combat::{EV_PAIN, GIB_HEALTH};
use super::super::host::{MOD_FALLING, MOD_WATER, fall_damage};
use super::super::ordnance::{ET_EVENTS, EV_GENERAL_SOUND, EV_OBITUARY};
use super::{NativeVehicleGameHost, TestBridge, duel_test_world, test_host, think};
use crate::game_abi::{GameEngineBridge, GameHost};

/// Put `cid` in the air at `origin` moving at `velocity`.
fn launch(host: &mut NativeVehicleGameHost, cid: i32, origin: Vec3, velocity: Vec3) {
    let p = host.players.get_mut(&cid).expect("player");
    p.pm_ps.origin = origin;
    p.wire_ps.origin = origin;
    p.pm_ps.velocity = velocity;
    p.wire_ps.velocity = velocity;
    p.pm_ps.ground_entity_num = ENTITYNUM_NONE;
    p.wire_ps.ground_entity_num = ENTITYNUM_NONE;
}

/// Idle commands for `cid` from `from` (exclusive) to `to` in 50 ms steps.
fn idle(host: &mut NativeVehicleGameHost, bridge: &mut TestBridge, cid: i32, from: i32, to: i32) {
    let mut t = from;
    while t < to {
        t += 50;
        think(
            host,
            bridge,
            cid,
            UserCmd {
                server_time: t,
                ..Default::default()
            },
        );
    }
}

fn obituary_mod(host: &NativeVehicleGameHost, victim: i32) -> Option<(i32, i32)> {
    host.snapshot_entities()
        .iter()
        .find(|e| e.e_type == ET_EVENTS + EV_OBITUARY && e.other_entity_num == victim)
        .map(|e| (e.event_parm, e.other_entity_num2))
}

#[test]
fn fall_damage_table_matches_g_fall_damage() {
    assert_eq!(fall_damage(EV_FALL_DMG_10, 100), 10);
    assert_eq!(fall_damage(EV_FALL_DMG_15, 100), 15);
    assert_eq!(fall_damage(EV_FALL_DMG_25, 100), 25);
    assert_eq!(fall_damage(EV_FALL_DMG_50, 100), 50);
    // `GIB_DAMAGE(health)` on the living, `-GIB_HEALTH + 1` on a wounded body.
    assert_eq!(fall_damage(EV_FALL_NDIE, 100), 100 - GIB_HEALTH + 1);
    assert_eq!(fall_damage(EV_FALL_NDIE, -20), -GIB_HEALTH + 1);
}

#[test]
fn hard_landings_hurt_and_death_pits_gib_with_a_falling_obituary() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("axis");
    host.client_begin(1, &mut bridge).expect("allies");

    // Landing at ~660 u/s: delta 43.5 -> `EV_FALL_DMG_10`, no normal `EV_PAIN`.
    launch(
        &mut host,
        0,
        Vec3::new(-200.0, 0.0, 32.0),
        Vec3::new(0.0, 0.0, -650.0),
    );
    idle(&mut host, &mut bridge, 0, 0, 50);
    let ps = host.client_player_state(0);
    assert!(ps.events.contains(&EV_FALL_DMG_10), "{:?}", ps.events);
    assert_eq!(host.player_health(0), Some(90));
    assert_eq!(i32::from(ps.stats[STAT_HEALTH]), 90);
    assert!(
        !ps.events.contains(&EV_PAIN),
        "fall damage replaces the pain sound"
    );

    // A soft landing does no damage.
    launch(
        &mut host,
        0,
        Vec3::new(-200.0, 0.0, 32.0),
        Vec3::new(0.0, 0.0, -300.0),
    );
    idle(&mut host, &mut bridge, 0, 50, 1_500);
    assert_eq!(host.player_health(0), Some(90));

    // `EV_FALL_NDIE` (death pit): `GIB_DAMAGE(health)` gibs straight to limbo.
    launch(
        &mut host,
        1,
        Vec3::new(200.0, 0.0, 32.0),
        Vec3::new(0.0, 0.0, -1_000.0),
    );
    idle(&mut host, &mut bridge, 1, 0, 50);
    assert!(host.player_health(1).is_some_and(|h| h <= GIB_HEALTH));
    assert!(host.players[&1].pm_ps.pm_flags.contains(PmFlags::LIMBO));
    assert_eq!(obituary_mod(&host, 1), Some((MOD_FALLING, ENTITYNUM_WORLD)));
}

#[test]
fn dead_bodies_run_pm_dead_fall_slide_and_stand_back_up_on_revive() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("axis");
    host.client_begin(1, &mut bridge).expect("allies");
    host.client_begin(2, &mut bridge)
        .expect("axis medic stand-in");

    // Killed mid-air: the body drops to the ground instead of hanging there.
    launch(&mut host, 0, Vec3::new(-200.0, 0.0, 200.0), Vec3::ZERO);
    host.kill_player(0, 0, bridge.collision_world());
    assert_eq!(
        host.players[&0].pm_ps.stand_maxs_z, 0.0,
        "DEAD_BODYHEIGHT_BBOX"
    );
    idle(&mut host, &mut bridge, 0, 0, 2_000);
    let ps = host.client_player_state(0);
    assert_eq!(ps.pm_type, PmType::Dead as i32);
    assert!(
        (20.0..30.0).contains(&ps.origin.z),
        "body landed: {:?}",
        ps.origin
    );
    assert_ne!(ps.ground_entity_num, ENTITYNUM_NONE);
    assert_eq!(ps.viewheight, DEAD_VIEWHEIGHT);
    assert_eq!(ps.origin, host.players[&0].pm_ps.origin);
    assert_eq!(
        host.players[&0].pm_ps.maxs.z, 0.0,
        "PM_DEAD uses the death box"
    );
    // A ~176 unit drop is below the damage threshold: still a revivable body.
    assert_eq!(host.player_health(0), Some(0));
    assert!(!host.players[&0].pm_ps.pm_flags.contains(PmFlags::LIMBO));
    let es = host
        .snapshot_entities()
        .into_iter()
        .find(|e| e.number == 0)
        .expect("body entity");
    assert!(
        es.pos.tr_base.z < 30.0,
        "snapshot body follows: {:?}",
        es.pos
    );

    // Killed on the run: `player_die` keeps the velocity and the body slides to a stop.
    let start = Vec3::new(200.0, 0.0, 24.0);
    {
        let p = host.players.get_mut(&1).expect("allies");
        p.pm_ps.origin = start;
        p.wire_ps.origin = start;
        p.pm_ps.velocity = Vec3::new(320.0, 0.0, 0.0);
        p.wire_ps.velocity = p.pm_ps.velocity;
    }
    host.kill_player(1, 0, bridge.collision_world());
    assert_eq!(host.players[&1].pm_ps.velocity.x, 320.0);
    idle(&mut host, &mut bridge, 1, 0, 1_000);
    let ps = host.client_player_state(1);
    assert_eq!(ps.velocity, Vec3::ZERO);
    assert!(
        (start.x + 1.0..start.x + 100.0).contains(&ps.origin.x),
        "slid: {:?}",
        ps.origin
    );

    // `ReviveEntity` -> `ClientSpawn`: the standing box is back.
    host.revive_player(0, 2, 2_000);
    assert_eq!(host.players[&0].pm_ps.stand_maxs_z, STAND_MAXS.z);
    assert_eq!(host.players[&0].pm_ps.maxs.z, STAND_MAXS.z);
}

#[test]
fn drowning_ramps_once_a_second_after_the_breath_runs_out_and_lava_burns() {
    let mut bridge = TestBridge::new(duel_test_world());
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("axis");
    host.client_begin(1, &mut bridge).expect("allies");

    let submerge = |host: &mut NativeVehicleGameHost, level: i32, contents: u32| {
        let p = host.players.get_mut(&0).expect("player");
        p.pm_ps.water_level = level;
        p.pm_ps.water_type = contents;
    };

    // Dry: the air clock follows `STAT_AIRLEFT` (12 s).
    host.player_world_effects(1_000, bridge.collision_world());
    submerge(&mut host, 3, CONTENTS_WATER);
    host.player_world_effects(13_000, bridge.collision_world());
    assert_eq!(host.player_health(0), Some(100), "still holding breath");
    host.player_world_effects(13_001, bridge.collision_world());
    assert_eq!(host.player_health(0), Some(96), "2 + 2");
    host.player_world_effects(13_500, bridge.collision_world());
    assert_eq!(host.player_health(0), Some(96), "once a second");
    host.player_world_effects(14_001, bridge.collision_world());
    assert_eq!(host.player_health(0), Some(90));
    host.player_world_effects(15_001, bridge.collision_world());
    assert_eq!(host.player_health(0), Some(82));
    assert!(
        !host.client_player_state(0).events.contains(&EV_PAIN),
        "a gurp replaces the pain sound"
    );

    // Surfacing refills the clock and restarts the ramp.
    submerge(&mut host, 0, 0);
    if let Some(p) = host.players.get_mut(&0) {
        p.pm_ps.stats[STAT_AIRLEFT] = 12_000;
    }
    host.player_world_effects(15_100, bridge.collision_world());
    submerge(&mut host, 3, CONTENTS_WATER);
    host.player_world_effects(16_000, bridge.collision_world());
    assert_eq!(host.player_health(0), Some(82));
    host.player_world_effects(27_101, bridge.collision_world());
    assert_eq!(host.player_health(0), Some(78), "ramp restarted at 4");

    // Drowning kills with `MOD_WATER` and the last-breath bubbles.
    if let Some(p) = host.players.get_mut(&0) {
        p.health = 3;
        p.pm_ps.stats[STAT_HEALTH] = 3;
    }
    host.last_frame_time = 28_101;
    host.player_world_effects(28_101, bridge.collision_world());
    assert!(host.player_health(0).is_some_and(|h| h <= 0));
    assert_eq!(obituary_mod(&host, 0), Some((MOD_WATER, ENTITYNUM_WORLD)));
    assert!(
        host.snapshot_entities()
            .iter()
            .any(|e| e.e_type == ET_EVENTS + EV_GENERAL_SOUND && e.event_parm == 3),
        "GAMESOUND_PLAYER_BUBBLE"
    );

    // Lava: `30 * waterlevel` per pain debounce.
    if let Some(p) = host.players.get_mut(&1) {
        p.pm_ps.water_level = 1;
        p.pm_ps.water_type = CONTENTS_LAVA;
    }
    host.player_world_effects(30_000, bridge.collision_world());
    assert_eq!(host.player_health(1), Some(70));
    host.player_world_effects(30_100, bridge.collision_world());
    assert_eq!(host.player_health(1), Some(70), "pain debounce");
    host.player_world_effects(30_700, bridge.collision_world());
    assert_eq!(host.player_health(1), Some(40));
}
