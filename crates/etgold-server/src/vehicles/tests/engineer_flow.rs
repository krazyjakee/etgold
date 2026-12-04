//! Engineer economy (#170 workstream 10): pliers reach and line of sight, any-team defuse with
//! the landmine refund, satchel disarm, construction paid from the charge bar, idle decay and
//! footprint campers crushed on completion.

use etgold_physics::bg_classes::{
    PC_COVERTOPS, PC_ENGINEER as BG_PC_ENGINEER, WP_DYNAMITE, WP_LANDMINE, WP_SATCHEL,
    WP_SATCHEL_DET,
};
use etgold_physics::weapon_entry;
use glam::Vec3;

use super::super::combat::GIB_HEALTH;
use super::super::ordnance::{ET_EVENTS, Path, ordnance_spec};
use super::{NativeVehicleGameHost, TestBridge, custom_test_world, make_solid_brush, test_host};
use crate::game_abi::{GameEngineBridge, GameHost};
use crate::vehicles::weapon_slot;

/// `EV_BUILDDECAYED_SOUND`.
const EV_BUILDDECAYED_SOUND: i32 = 120;

const SPAWNS: &str = r#"
{ "classname" "team_CTF_redspawn" "origin" "-200 0 24" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "200 0 24" "angle" "180" }
"#;

fn place(host: &mut NativeVehicleGameHost, cid: i32, origin: Vec3) {
    if let Some(p) = host.players.get_mut(&cid) {
        p.pm_ps.origin = origin;
        p.wire_ps.origin = origin;
    }
}

/// Point `cid`'s view at `target` from its current eye.
fn aim_at(host: &mut NativeVehicleGameHost, cid: i32, target: Vec3) {
    let Some(p) = host.players.get_mut(&cid) else {
        return;
    };
    let eye = p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32);
    let to = target - eye;
    let angles = Vec3::new(
        -to.z.atan2(to.x.hypot(to.y)).to_degrees(),
        to.y.atan2(to.x).to_degrees(),
        0.0,
    );
    p.pm_ps.view_angles = angles;
    p.wire_ps.viewangles = angles;
}

/// Throw `weapon` as `owner` and drop it, at rest, at `at`. Returns its entity number.
fn drop_charge(
    host: &mut NativeVehicleGameHost,
    bridge: &TestBridge,
    owner: i32,
    weapon: i32,
    at: Vec3,
    now: i32,
) -> i32 {
    let spec = ordnance_spec(weapon).expect("charge spec");
    host.launch_ordnance(owner, spec, 0, now, bridge.collision_world());
    let o = host
        .ordnance
        .live
        .iter_mut()
        .filter(|o| o.spec.weapon == weapon && o.owner == owner)
        .max_by_key(|o| o.entity_num)
        .expect("charge launched");
    o.origin = at;
    o.path = Path::stationary(at, now);
    o.entity_num
}

fn charge(host: &NativeVehicleGameHost, entity_num: i32) -> Option<(bool, i32)> {
    host.ordnance
        .live
        .iter()
        .find(|o| o.entity_num == entity_num)
        .map(|o| (o.armed, o.progress))
}

#[test]
fn pliers_need_reach_and_line_of_sight_and_any_team_defuses() {
    // A wall right in front of the first charge site.
    let wall = make_solid_brush([-17.0, 280.0, -16.0], [-14.0, 360.0, 160.0]);
    let mut bridge = TestBridge::new(custom_test_world(SPAWNS, vec![wall]));
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    // 0 and 2 are Axis, 1 and 3 Allies.
    for cid in [0, 1, 2, 3] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    host.set_player_class(2, BG_PC_ENGINEER);
    let now = 5_000;

    // Behind the wall: the eye trace is blocked, nothing happens.
    // Throw everything from the open spawn first, then move the charges into place.
    let blocked_at = Vec3::new(0.0, 320.0, 0.0);
    let open_at = Vec3::new(0.0, -320.0, 0.0);
    let mine_at = Vec3::new(0.0, -600.0, 0.0);
    let dyn_a = drop_charge(&mut host, &bridge, 2, WP_DYNAMITE, blocked_at, now);
    let dyn_b = drop_charge(&mut host, &bridge, 2, WP_DYNAMITE, open_at, now);
    let mine = drop_charge(&mut host, &bridge, 2, WP_LANDMINE, mine_at, now);
    place(&mut host, 2, blocked_at + Vec3::new(-40.0, 0.0, 24.0));
    aim_at(&mut host, 2, blocked_at + Vec3::new(0.0, 0.0, 4.0));
    for _ in 0..40 {
        host.pliers_charge_work(2, now, bridge.collision_world());
    }
    assert_eq!(charge(&host, dyn_a), Some((false, 0)), "wall blocks pliers");

    // Out of `CH_BREAKABLE_DIST`: nothing happens either.
    place(&mut host, 2, open_at + Vec3::new(-120.0, 0.0, 24.0));
    aim_at(&mut host, 2, open_at + Vec3::new(0.0, 0.0, 4.0));
    for _ in 0..40 {
        host.pliers_charge_work(2, now, bridge.collision_world());
    }
    assert_eq!(charge(&host, dyn_b), Some((false, 0)), "out of reach");

    // Close with a clear view: 36 hits of +7 arm it.
    place(&mut host, 2, open_at + Vec3::new(-40.0, 0.0, 24.0));
    aim_at(&mut host, 2, open_at + Vec3::new(0.0, 0.0, 4.0));
    for _ in 0..36 {
        host.pliers_charge_work(2, now, bridge.collision_world());
    }
    assert!(charge(&host, dyn_b).is_some_and(|(armed, _)| armed));

    // The arming team may defuse its own dynamite after the 1 s grace.
    host.pliers_charge_work(2, now + 500, bridge.collision_world());
    assert_eq!(charge(&host, dyn_b), Some((true, 5)), "grace period");
    for _ in 0..100 {
        if charge(&host, dyn_b).is_none() {
            break;
        }
        host.pliers_charge_work(2, now + 1_000, bridge.collision_world());
    }
    assert!(charge(&host, dyn_b).is_none(), "own dynamite defused");

    // Lifting your own armed landmine gives the mine back (`Add_Ammo`).
    if let Some(o) = host.ordnance.live.iter_mut().find(|o| o.entity_num == mine) {
        o.armed = true;
        o.armed_at_ms = now;
        o.progress = 0;
    }
    let mine_wd = weapon_entry(WP_LANDMINE);
    let (mine_ammo, mine_clip) = (
        weapon_slot(mine_wd.ammo_index),
        weapon_slot(mine_wd.clip_index),
    );
    if let Some(p) = host.players.get_mut(&2) {
        p.pm_ps.ammo[mine_ammo] = 0;
        p.pm_ps.ammoclip[mine_clip] = 0;
    }
    place(&mut host, 2, mine_at + Vec3::new(-32.0, 0.0, 24.0));
    aim_at(&mut host, 2, mine_at + Vec3::new(0.0, 0.0, 8.0));
    for _ in 0..100 {
        if charge(&host, mine).is_none() {
            break;
        }
        host.pliers_charge_work(2, now + 2_000, bridge.collision_world());
    }
    assert!(charge(&host, mine).is_none(), "own landmine lifted");
    assert_eq!(
        host.players[&2].pm_ps.ammo[mine_ammo], 1,
        "landmine refunded"
    );
}

#[test]
fn enemy_engineer_disarms_a_satchel_and_the_owner_gets_it_back() {
    let mut bridge = TestBridge::new(custom_test_world(SPAWNS, Vec::new()));
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    for cid in [0, 1] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    let now = 5_000;
    host.set_player_class(0, PC_COVERTOPS);
    host.set_player_class(1, BG_PC_ENGINEER);
    let det = weapon_slot(weapon_entry(WP_SATCHEL_DET).clip_index);
    let sat = weapon_slot(weapon_entry(WP_SATCHEL).clip_index);
    if let Some(p0) = host.players.get_mut(&0) {
        p0.pm_ps.ammoclip[det] = 1;
        p0.pm_ps.ammoclip[sat] = 0;
    }
    let at = Vec3::new(400.0, 400.0, 0.0);
    let satchel = drop_charge(&mut host, &bridge, 0, WP_SATCHEL, at, now);
    place(&mut host, 1, at + Vec3::new(40.0, 0.0, 24.0));
    aim_at(&mut host, 1, at + Vec3::new(0.0, 0.0, 4.0));
    // +3 per hit to 250: 83 hits leave it, the 84th disarms it.
    for _ in 0..83 {
        host.pliers_charge_work(1, now, bridge.collision_world());
    }
    assert_eq!(charge(&host, satchel).map(|(_, p)| p), Some(249));
    host.pliers_charge_work(1, now, bridge.collision_world());
    assert!(charge(&host, satchel).is_none(), "satchel disarmed");
    let ps0 = &host.players[&0].pm_ps;
    assert_eq!((ps0.ammoclip[det], ps0.ammoclip[sat]), (0, 1));
}

#[test]
fn construction_costs_charge_decays_when_idle_and_crushes_campers() {
    let ents = format!(
        "{SPAWNS}{}",
        r#"{ "classname" "egw_objective" "objective_id" "nest" "objective_name" "Gun Nest"
  "kind" "constructible" "team" "axis" "origin" "0 600 0" "build_time_ms" "1000"
  "solid_boxes" "-32 -32 0 32 32 64" }
"#
    );
    let mut bridge = TestBridge::new(custom_test_world(&ents, Vec::new()));
    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    // 2 is an Axis engineer, 1 an Allied camper, 3 an Allied bystander.
    for cid in [0, 1, 2, 3] {
        host.client_begin(cid, &mut bridge).expect("begin");
    }
    host.set_player_class(2, BG_PC_ENGINEER);
    place(&mut host, 2, Vec3::new(0.0, 500.0, 24.0));
    place(&mut host, 1, Vec3::new(0.0, 600.0, 24.0));
    place(&mut host, 3, Vec3::new(400.0, 600.0, 24.0));
    let progress = |host: &NativeVehicleGameHost| host.objectives().objectives()[0].progress;
    let charge_time = host.pmove_config.charge_times.engineer;
    let mut now = 10_000;

    // One 100 ms tick: 10 % built, `chargebarreq * chargeTime * 100 / 1000` of the full bar paid.
    host.ordnance.server_commands.clear();
    host.objectives_pliers(2, 100, now, bridge.collision_world());
    assert!((progress(&host) - 0.1).abs() < 1e-5);
    assert_eq!(
        host.players[&2].pm_ps.class_weapon_time,
        now - charge_time + charge_time / 10
    );
    // The camper is warned, the bystander is not.
    let warning = "cp \"Warning, leave the construction area...\" 1";
    assert!(
        host.ordnance
            .server_commands
            .iter()
            .any(|(cid, text)| *cid == 1 && text == warning)
    );
    assert!(
        !host
            .ordnance
            .server_commands
            .iter()
            .any(|(cid, _)| *cid == 3)
    );

    // An empty bar builds nothing (`ReadyToConstruct`).
    now += 100;
    if let Some(p) = host.players.get_mut(&2) {
        p.pm_ps.class_weapon_time = now;
    }
    host.objectives_pliers(2, 100, now, bridge.collision_world());
    assert!((progress(&host) - 0.1).abs() < 1e-5);
    assert_eq!(host.players[&2].pm_ps.class_weapon_time, now);

    // Idle for 30 s since the last work: the partial build decays with the ET sound.
    host.objectives_frame(10_000 + 29_999, &mut bridge);
    assert!((progress(&host) - 0.1).abs() < 1e-5);
    host.objectives_frame(10_000 + 30_000, &mut bridge);
    assert_eq!(progress(&host), 0.0);
    assert!(
        host.snapshot_entities()
            .iter()
            .any(|e| e.e_type == ET_EVENTS + EV_BUILDDECAYED_SOUND)
    );

    // A full bar builds it in one go and the camper in the footprint is crushed.
    now = 50_000;
    if let Some(p) = host.players.get_mut(&2) {
        p.pm_ps.class_weapon_time = -999_999;
    }
    host.objectives_pliers(2, 1_000, now, bridge.collision_world());
    assert!(host.objectives().objectives()[0].is_built());
    assert_eq!(host.players[&2].pm_ps.class_weapon_time, now);
    assert!(
        host.player_health(1).is_some_and(|h| h <= GIB_HEALTH),
        "camper gibbed"
    );
    assert!(host.player_health(3).is_some_and(|h| h > 0));
    assert!(host.player_health(2).is_some_and(|h| h > 0));
}
