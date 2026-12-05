//! Server integration tests for broadened `.vehicle.toml` capabilities (#203):
//! watercraft/amphibious non-drowning, custom ballistic/linear projectiles with `gravity_scale`
//! and splash, burst/clip/reload firing, and custom hitscan weapon slots.

use etgold_bsp::{EgwBrushPlane, EgwCollisionBrush};
use etgold_net::{TrajectoryType, UserCmd, buttons};
use etgold_physics::{CONTENTS_LAVA, CONTENTS_WATER};
use glam::Vec3;

use super::{
    GameEngineBridge, GameHost, TestBridge, custom_test_world, make_solid_brush, test_host, think,
};

fn make_liquid_brush(mins: [f32; 3], maxs: [f32; 3], contents: u32) -> EgwCollisionBrush {
    EgwCollisionBrush {
        mins,
        maxs,
        contents,
        planes: vec![
            EgwBrushPlane {
                normal: [1.0, 0.0, 0.0],
                dist: maxs[0],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [-1.0, 0.0, 0.0],
                dist: -mins[0],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 1.0, 0.0],
                dist: maxs[1],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, -1.0, 0.0],
                dist: -mins[1],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, 1.0],
                dist: maxs[2],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, -1.0],
                dist: -mins[2],
                surface_flags: 0,
            },
        ],
    }
}

const CUSTOM_WATERCRAFT_TOML: &str = r#"
schema_version = 1
name = "river_boat"
display_name = "River Patrol Boat"
class = "watercraft"

[hull]
mins = [-100.0, -44.0, 0.0]
maxs = [100.0, 44.0, 52.0]
ground_clearance = 8.0

[handling]
max_forward_speed = 120.0
max_reverse_speed = 60.0
acceleration = 90.0
brake_decel = 180.0
rolling_drag = 2.5
lateral_grip = 4.0
turn_rate_deg_per_sec = 48.0
wheel_radius = 12.0
step_height = 8.0
max_climb_deg = 12.0

[buoyancy]
draft = 18.0
water_max_speed = 320.0
water_accel = 200.0
water_turn_rate = 60.0
water_drag = 1.6
buoyancy_stiffness = 20.0

[suspension]
probes = [[72.0, 30.0], [72.0, -30.0], [-72.0, 30.0], [-72.0, -30.0]]
sag = 6.0
travel = 8.0
droop = 8.0
damping = 0.5
tilt_rate = 8.0

[health]
max_health = 300

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [-36.0, 0.0, 24.0]
eye_offset = [0.0, 0.0, 24.0]
pitch_min_deg = -35.0
pitch_max_deg = 25.0
exit_local_offset = [-36.0, 72.0, 12.0]

[render]
model_lod0 = "models/vehicles/river_boat_lod0.glb"
"#;

const CUSTOM_AMPHIBIOUS_TOML: &str = r#"
schema_version = 1
name = "amphib_car"
display_name = "Amphibious Scout"
class = "amphibious"

[hull]
mins = [-80.0, -36.0, 0.0]
maxs = [80.0, 36.0, 54.0]
ground_clearance = 12.0

[handling]
max_forward_speed = 360.0
max_reverse_speed = 120.0
acceleration = 260.0
brake_decel = 380.0
rolling_drag = 1.4
lateral_grip = 7.0
turn_rate_deg_per_sec = 72.0
max_steer_angle_deg = 32.0
wheel_radius = 14.0
step_height = 18.0
max_climb_deg = 30.0

[suspension]
probes = [[56.0, 28.0], [56.0, -28.0], [-56.0, 28.0], [-56.0, -28.0]]
sag = 6.0
travel = 10.0
droop = 10.0
damping = 0.45
tilt_rate = 10.0

[health]
max_health = 240

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [0.0, 0.0, 24.0]
eye_offset = [0.0, 0.0, 24.0]
pitch_min_deg = -35.0
pitch_max_deg = 25.0
exit_local_offset = [0.0, 64.0, 12.0]

[render]
model_lod0 = "models/vehicles/amphib_car_lod0.glb"
"#;

const CUSTOM_WEAPONS_HALFTRACK_TOML: &str = r#"
schema_version = 1
name = "rocket_halftrack"
display_name = "Rocket Halftrack"
class = "tracked"

[hull]
mins = [-100.0, -48.0, 0.0]
maxs = [100.0, 48.0, 76.0]
ground_clearance = 16.0

[handling]
max_forward_speed = 280.0
max_reverse_speed = 100.0
acceleration = 220.0
brake_decel = 340.0
rolling_drag = 1.6
lateral_grip = 8.0
turn_rate_deg_per_sec = 58.0
wheel_radius = 16.0
step_height = 22.0
max_climb_deg = 32.0

[suspension]
probes = [[72.0, 36.0], [72.0, -36.0], [-72.0, 36.0], [-72.0, -36.0]]
sag = 7.0
travel = 12.0
droop = 10.0
damping = 0.5
tilt_rate = 9.0

[health]
max_health = 400

[[seats]]
label = "Rocket Driver"
role = "driver_gunner"
attach_tag = "tag_seat_driver"
local_offset = [16.0, 0.0, 42.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = false
weapon_slot = "rocket_salvo"
pitch_min_deg = -45.0
pitch_max_deg = 15.0
exit_local_offset = [16.0, 84.0, 0.0]

[[seats]]
label = "Mortar Gunner"
role = "gunner"
attach_tag = "tag_seat_mortar"
local_offset = [-36.0, 0.0, 48.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
weapon_slot = "mortar_pod"
pitch_min_deg = -60.0
pitch_max_deg = 15.0
exit_local_offset = [-36.0, -84.0, 0.0]

[[seats]]
label = "Autocannon Gunner"
role = "gunner"
attach_tag = "tag_seat_auto"
local_offset = [0.0, 0.0, 56.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
weapon_slot = "autocannon"
pitch_min_deg = -45.0
pitch_max_deg = 25.0
exit_local_offset = [0.0, -92.0, 0.0]

[[weapons.custom]]
slot = "rocket_salvo"
fire_mode = "projectile"
pivot_offset = [20.0, 0.0, 72.0]
muzzle_offset = [48.0, 0.0, 0.0]
slew_deg_per_sec = 90.0
damage = 120
fire_interval_ms = 800
projectile_speed = 1800.0
gravity_scale = 0.0
splash_radius = 180.0
splash_damage = 120
burst_count = 3
burst_interval_ms = 100
clip_size = 3
reload_ms = 2500
spread_deg = 0.0

[[weapons.custom]]
slot = "mortar_pod"
weapon_ref = "mortar"
fire_mode = "projectile"
pivot_offset = [-24.0, 0.0, 72.0]
muzzle_offset = [36.0, 0.0, 4.0]
slew_deg_per_sec = 120.0
damage = 150
fire_interval_ms = 1000
projectile_speed = 1000.0
gravity_scale = 2.0
splash_radius = 220.0
splash_damage = 140
burst_count = 1
burst_interval_ms = 80
clip_size = 0
reload_ms = 1000
spread_deg = 0.0

[[weapons.custom]]
slot = "autocannon"
fire_mode = "hitscan"
pivot_offset = [20.0, 0.0, 56.0]
muzzle_offset = [40.0, 0.0, 0.0]
slew_deg_per_sec = 180.0
damage = 25
rpm = 300.0
burst_count = 2
burst_interval_ms = 50
clip_size = 0
reload_ms = 1000
spread_deg = 0.0

[render]
model_lod0 = "models/vehicles/rocket_halftrack_lod0.glb"
"#;

#[test]
fn watercraft_and_amphibious_survive_water_while_land_vehicles_drown() {
    let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-400 0 32" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "400 0 32" "angle" "180" }
{ "classname" "vehicle_spawn" "vehicle_type" "river_boat" "team" "axis" "origin" "0 -200 16" "angle" "0" }
{ "classname" "vehicle_spawn" "vehicle_type" "amphib_car" "team" "axis" "origin" "0 0 16" "angle" "0" }
{ "classname" "vehicle_spawn" "vehicle_type" "transport_truck" "team" "axis" "origin" "0 200 16" "angle" "0" }
"#;
    let water = make_liquid_brush(
        [-300.0, -350.0, -32.0],
        [300.0, 350.0, 80.0],
        CONTENTS_WATER,
    );
    let lava = make_liquid_brush([500.0, -200.0, -32.0], [900.0, 200.0, 80.0], CONTENTS_LAVA);
    let mut bridge = TestBridge::new(custom_test_world(ents, vec![water, lava]));
    bridge.add_vfs_file(
        "vehicles/river_boat.vehicle.toml",
        CUSTOM_WATERCRAFT_TOML.as_bytes(),
    );
    bridge.add_vfs_file(
        "vehicles/amphib_car.vehicle.toml",
        CUSTOM_AMPHIBIOUS_TOML.as_bytes(),
    );

    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    assert_eq!(host.vehicles().len(), 3);

    // Check liquid destruction on all 3 vehicles sitting inside CONTENTS_WATER.
    let boat_drowned = host.check_vehicle_liquid_destruction(0, 100, bridge.collision_world());
    let amphib_drowned = host.check_vehicle_liquid_destruction(1, 100, bridge.collision_world());
    let truck_drowned = host.check_vehicle_liquid_destruction(2, 100, bridge.collision_world());

    assert!(!boat_drowned && !host.vehicles()[0].is_destroyed());
    assert!(!amphib_drowned && !host.vehicles()[1].is_destroyed());
    assert!(truck_drowned && host.vehicles()[2].is_destroyed());

    // Lava still destroys floating watercraft.
    host.vehicles[0].move_state.origin = Vec3::new(700.0, 0.0, 16.0);
    assert!(host.check_vehicle_liquid_destruction(0, 200, bridge.collision_world()));
    assert!(host.vehicles()[0].is_destroyed());
}

#[test]
fn custom_projectile_weapon_fires_burst_arc_splash_and_clip_reload() {
    let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-240 0 32" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "620 0 32" "angle" "180" }
{ "classname" "vehicle_spawn" "vehicle_type" "rocket_halftrack" "team" "axis" "origin" "0 0 16" "angle" "0" }
"#;
    // Target wall at x = 600 so projectiles detonate cleanly near the enemy at x = 560.
    let wall = make_solid_brush([600.0, -300.0, -32.0], [640.0, 300.0, 400.0]);
    let mut bridge = TestBridge::new(custom_test_world(ents, vec![wall]));
    bridge.add_vfs_file(
        "vehicles/rocket_halftrack.vehicle.toml",
        CUSTOM_WEAPONS_HALFTRACK_TOML.as_bytes(),
    );

    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("axis driver");
    host.client_begin(1, &mut bridge).expect("allies target");
    host.client_begin(2, &mut bridge).expect("axis gunner");

    if let Some(p0) = host.players.get_mut(&0) {
        p0.pm_ps.origin = Vec3::new(0.0, 72.0, 24.0);
        p0.wire_ps.origin = p0.pm_ps.origin;
    }
    if let Some(p2) = host.players.get_mut(&2) {
        p2.pm_ps.origin = Vec3::new(-40.0, -72.0, 24.0);
        p2.wire_ps.origin = p2.pm_ps.origin;
    }
    if let Some(p1) = host.players.get_mut(&1) {
        p1.pm_ps.origin = Vec3::new(560.0, 0.0, 32.0);
        p1.wire_ps.origin = p1.pm_ps.origin;
    }

    let s0 = host
        .try_enter_nearest_vehicle(0, bridge.collision_world())
        .expect("driver boards");
    let s2 = host
        .try_enter_nearest_vehicle(2, bridge.collision_world())
        .expect("gunner boards");
    assert_eq!(s0.seat_index, 0);
    assert_eq!(s2.seat_index, 1);

    // 1. Driver fires `rocket_salvo` (burst_count = 3, burst_interval_ms = 100, gravity_scale = 0,
    //    clip_size = 3, reload_ms = 2500).
    let fire_cmd = UserCmd {
        server_time: 1000,
        buttons: buttons::BUTTON_ATTACK,
        ..UserCmd::default()
    };
    host.last_frame_time = 1000;
    think(&mut host, &mut bridge, 0, fire_cmd);
    assert_eq!(
        host.ordnance.live.len(),
        1,
        "first rocket launches at t=1000"
    );
    assert_eq!(
        host.ordnance.live[0].path.tr_type,
        TrajectoryType::Linear,
        "gravity_scale = 0.0 uses linear trajectory"
    );

    // Advance frames at 1050, 1100, 1150, 1200 to trigger burst rounds 2 and 3.
    let mut fired_total = 1usize;
    for t in [1050, 1100, 1150, 1200] {
        let before = host.ordnance.live.len();
        host.run_frame(t, &mut bridge).expect("run_frame");
        let after = host.ordnance.live.len();
        if after > before {
            fired_total += after - before;
        }
    }
    assert_eq!(fired_total, 3, "3-round rocket burst should fire 3 rounds");
    let slot_state = host.vehicles[0]
        .custom_weapon_states
        .iter()
        .find(|s| s.slot == "rocket_salvo")
        .expect("rocket_salvo slot");
    assert_eq!(slot_state.clip_remaining, 0);
    assert!(
        slot_state.next_fire_time >= 3700,
        "empty clip must enforce reload_ms (expected >= 3700, got {})",
        slot_state.next_fire_time
    );

    // Trying to fire during clip reload must not launch a projectile.
    let live_before_reload_try = host.ordnance.live.len();
    think(
        &mut host,
        &mut bridge,
        0,
        UserCmd {
            server_time: 2000,
            buttons: buttons::BUTTON_ATTACK,
            ..UserCmd::default()
        },
    );
    assert_eq!(host.ordnance.live.len(), live_before_reload_try);

    // Enemy near wall took explosive splash damage from the rockets.
    for t in (1250..=1650).step_by(50) {
        host.run_frame(t, &mut bridge).expect("run_frame");
    }
    assert!(
        host.player_health(1).unwrap_or(100) < 100,
        "rocket salvo splash must damage enemy near wall"
    );

    // 2. Gunner fires `mortar_pod` (`gravity_scale = 2.0`, ballistic drop faster than 1.0g).
    host.ordnance.live.clear();
    let mortar_cmd = UserCmd {
        server_time: 1700,
        buttons: buttons::BUTTON_ATTACK,
        ..UserCmd::default()
    };
    think(&mut host, &mut bridge, 2, mortar_cmd);
    assert_eq!(host.ordnance.live.len(), 1, "mortar shell launched");
    let z0 = host.ordnance.live[0].origin.z;
    for t in [1750, 1800, 1850, 1900] {
        host.run_frame(t, &mut bridge).expect("run_frame");
    }
    // Over 0.2 s at 2.0g (1600 u/s²), drop is 0.5 * 1600 * 0.04 = 32 u (vs 16 u at 1.0g).
    assert!(
        !host.ordnance.live.is_empty(),
        "mortar shell should still be in flight after 200 ms"
    );
    let drop = z0 - host.ordnance.live[0].origin.z;
    assert!(
        drop > 26.0,
        "gravity_scale = 2.0 mortar should drop ~32 u in 0.2 s (> 1.0g's 16 u), got {drop}"
    );
}

#[test]
fn custom_hitscan_weapon_enforces_rpm_burst_and_damages_target() {
    let ents = r#"
{ "classname" "team_CTF_redspawn" "origin" "-240 0 32" "angle" "0" }
{ "classname" "team_CTF_bluespawn" "origin" "400 0 32" "angle" "180" }
{ "classname" "vehicle_spawn" "vehicle_type" "rocket_halftrack" "team" "axis" "origin" "0 0 16" "angle" "0" }
"#;
    let mut bridge = TestBridge::new(custom_test_world(ents, Vec::new()));
    bridge.add_vfs_file(
        "vehicles/rocket_halftrack.vehicle.toml",
        CUSTOM_WEAPONS_HALFTRACK_TOML.as_bytes(),
    );

    let mut host = test_host();
    host.init(0, 1, false, &mut bridge).expect("init");
    host.client_begin(0, &mut bridge).expect("axis driver");
    host.client_begin(1, &mut bridge).expect("allies target");
    host.client_begin(2, &mut bridge).expect("axis mortar");
    host.client_begin(4, &mut bridge).expect("axis autocannon");

    for cid in [0, 2, 4] {
        if let Some(p) = host.players.get_mut(&cid) {
            p.pm_ps.origin = Vec3::new(0.0, 72.0, 24.0);
            p.wire_ps.origin = p.pm_ps.origin;
        }
    }
    // Place enemy directly along +X in front of the autocannon muzzle (z ≈ 56 -> torso hits).
    if let Some(p1) = host.players.get_mut(&1) {
        p1.pm_ps.origin = Vec3::new(260.0, 0.0, 44.0);
        p1.wire_ps.origin = p1.pm_ps.origin;
    }

    let _ = host.try_enter_nearest_vehicle(0, bridge.collision_world());
    let _ = host.try_enter_nearest_vehicle(2, bridge.collision_world());
    let s4 = host
        .try_enter_nearest_vehicle(4, bridge.collision_world())
        .expect("autocannon gunner boards seat 2");
    assert_eq!(s4.seat_index, 2);

    let hp_start = host.player_health(1).expect("target health");
    assert_eq!(hp_start, 100);

    // First trigger pull fires round 1 of the 2-round burst (25 dmg).
    host.last_frame_time = 1000;
    think(
        &mut host,
        &mut bridge,
        4,
        UserCmd {
            server_time: 1000,
            buttons: buttons::BUTTON_ATTACK,
            ..UserCmd::default()
        },
    );
    assert_eq!(host.player_health(1), Some(75));

    // Mid-cooldown pull at +20 ms must be ignored.
    host.last_frame_time = 1020;
    think(
        &mut host,
        &mut bridge,
        4,
        UserCmd {
            server_time: 1020,
            buttons: buttons::BUTTON_ATTACK,
            ..UserCmd::default()
        },
    );
    assert_eq!(host.player_health(1), Some(75));

    // At +50 ms (`burst_interval_ms = 50`), round 2 of the burst fires automatically (25 dmg).
    host.run_frame(1050, &mut bridge).expect("run_frame");
    assert_eq!(host.player_health(1), Some(50));

    // At +150 ms (still inside 300 rpm = 200 ms interval), trigger pull is blocked.
    host.last_frame_time = 1150;
    think(
        &mut host,
        &mut bridge,
        4,
        UserCmd {
            server_time: 1150,
            buttons: buttons::BUTTON_ATTACK,
            ..UserCmd::default()
        },
    );
    assert_eq!(host.player_health(1), Some(50));

    // At +200 ms, cooldown clears and next burst fires round 1 (25 dmg).
    host.last_frame_time = 1200;
    think(
        &mut host,
        &mut bridge,
        4,
        UserCmd {
            server_time: 1200,
            buttons: buttons::BUTTON_ATTACK,
            ..UserCmd::default()
        },
    );
    assert_eq!(host.player_health(1), Some(25));
}
