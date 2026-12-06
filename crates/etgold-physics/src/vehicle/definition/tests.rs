use glam::Vec3;

use super::*;
use crate::vehicle::{TANK_SPEC, TRANSPORT_TRUCK_SPEC, VehicleMoveState, VehicleSpec, VehicleType};

fn assert_spec_matches_static(dynamic: &DynamicVehicleSpec, expected: &VehicleSpec) {
    assert_eq!(dynamic.display_name, expected.display_name);
    assert_eq!(dynamic.model_path, expected.model_path);
    assert_eq!(dynamic.lod1_model_path, expected.lod1_model_path);
    assert_eq!(dynamic.hull_mins, expected.hull_mins);
    assert_eq!(dynamic.hull_maxs, expected.hull_maxs);
    assert_eq!(dynamic.ground_clearance, expected.ground_clearance);
    assert_eq!(dynamic.deck_height, expected.deck_height);
    assert_eq!(
        dynamic.superstructure_half_length,
        expected.superstructure_half_length
    );
    assert_eq!(
        dynamic.suspension_probes.as_slice(),
        expected.suspension_probes
    );
    assert_eq!(dynamic.suspension_sag, expected.suspension_sag);
    assert_eq!(dynamic.suspension_travel, expected.suspension_travel);
    assert_eq!(dynamic.suspension_droop, expected.suspension_droop);
    assert_eq!(dynamic.suspension_damping, expected.suspension_damping);
    assert_eq!(dynamic.tilt_rate, expected.tilt_rate);
    assert_eq!(dynamic.body_pitch_per_g, expected.body_pitch_per_g);
    assert_eq!(dynamic.body_roll_per_g, expected.body_roll_per_g);
    assert_eq!(dynamic.max_climb_deg, expected.max_climb_deg);
    assert_eq!(dynamic.max_health, expected.max_health);
    assert_eq!(dynamic.max_forward_speed, expected.max_forward_speed);
    assert_eq!(dynamic.max_reverse_speed, expected.max_reverse_speed);
    assert_eq!(dynamic.acceleration, expected.acceleration);
    assert_eq!(dynamic.brake_decel, expected.brake_decel);
    assert_eq!(dynamic.rolling_drag, expected.rolling_drag);
    assert_eq!(dynamic.lateral_grip, expected.lateral_grip);
    assert_eq!(dynamic.tracked, expected.tracked);
    assert_eq!(
        dynamic.turn_rate_deg_per_sec,
        expected.turn_rate_deg_per_sec
    );
    assert_eq!(dynamic.max_steer_angle_deg, expected.max_steer_angle_deg);
    assert_eq!(dynamic.wheel_radius, expected.wheel_radius);
    assert_eq!(dynamic.step_height, expected.step_height);
    assert_eq!(
        dynamic.turret_slew_deg_per_sec,
        expected.turret_slew_deg_per_sec
    );
    assert_eq!(dynamic.turret_pivot_local, expected.turret_pivot_local);
    assert_eq!(dynamic.cannon_muzzle_offset, expected.cannon_muzzle_offset);
    assert_eq!(
        dynamic.main_cannon_reload_ms,
        expected.main_cannon_reload_ms
    );
    assert_eq!(dynamic.main_cannon_damage, expected.main_cannon_damage);
    assert_eq!(
        dynamic.main_cannon_splash_radius,
        expected.main_cannon_splash_radius
    );
    assert_eq!(dynamic.main_cannon_speed, expected.main_cannon_speed);
    assert_eq!(dynamic.top_mg_pivot_offset, expected.top_mg_pivot_offset);
    assert_eq!(
        dynamic.top_mg_fire_interval_ms,
        expected.top_mg_fire_interval_ms
    );
    assert_eq!(dynamic.top_mg_damage, expected.top_mg_damage);
    assert_eq!(dynamic.top_mg_heat_per_shot, expected.top_mg_heat_per_shot);
    assert_eq!(dynamic.top_mg_cool_per_sec, expected.top_mg_cool_per_sec);
    assert_eq!(dynamic.default_respawn_ms, expected.default_respawn_ms);
    assert_eq!(dynamic.seats.len(), expected.seats.len());
    for (got, exp) in dynamic.seats.iter().zip(expected.seats) {
        assert_eq!(got.index, exp.index);
        assert_eq!(got.label, exp.label);
        assert_eq!(got.role, exp.role);
        assert_eq!(got.tag_name, exp.tag_name);
        assert_eq!(got.local_offset, exp.local_offset);
        assert_eq!(got.eye_offset, exp.eye_offset);
        assert_eq!(got.exposed, exp.exposed);
        assert_eq!(got.attached_to_turret, exp.attached_to_turret);
        assert_eq!(got.can_fire_personal_weapon, exp.can_fire_personal_weapon);
        assert_eq!(got.pitch_min_deg, exp.pitch_min_deg);
        assert_eq!(got.pitch_max_deg, exp.pitch_max_deg);
        assert_eq!(got.exit_local_offset, exp.exit_local_offset);
    }
}

#[test]
fn builtin_tank_and_truck_tomls_match_static_specs_bit_identically() {
    let reg = VehicleDefRegistry::with_builtins();
    assert_eq!(reg.len(), 2);
    assert_eq!(reg.id_by_name("tank"), Some(VehicleDefId::TANK));
    assert_eq!(reg.id_by_name("TANK"), Some(VehicleDefId::TANK));
    assert_eq!(
        reg.id_by_name("transport_truck"),
        Some(VehicleDefId::TRANSPORT_TRUCK)
    );
    assert_eq!(reg.id_by_name("truck"), Some(VehicleDefId::TRANSPORT_TRUCK));

    let tank_spec = reg.get_spec(VehicleDefId::TANK).expect("tank spec");
    assert_spec_matches_static(tank_spec, &TANK_SPEC);

    let truck_spec = reg
        .get_spec(VehicleDefId::TRANSPORT_TRUCK)
        .expect("truck spec");
    assert_spec_matches_static(truck_spec, &TRANSPORT_TRUCK_SPEC);
}

#[test]
fn custom_jeep_definition_parses_and_registers_with_custom_id() {
    let jeep_toml = r#"
schema_version = 1
name = "Willys_Jeep"
display_name = "Willys MB Jeep"
class = "wheeled"

[hull]
mins = [-68.0, -34.0, 0.0]
maxs = [68.0, 34.0, 56.0]
mass_kg = 1100.0
ground_clearance = 14.0
deck_height = 56.0
collision_boxes = [
    { mins = [-64.0, -32.0, 14.0], maxs = [64.0, 32.0, 52.0] },
]

[handling]
max_forward_speed = 540.0
max_reverse_speed = 180.0
acceleration = 380.0
brake_decel = 520.0
rolling_drag = 1.1
lateral_grip = 9.5
turn_rate_deg_per_sec = 92.0
max_steer_angle_deg = 38.0
wheel_radius = 14.0
step_height = 20.0
max_climb_deg = 34.0

[suspension]
probes = [[48.0, 28.0], [48.0, -28.0], [-48.0, 28.0], [-48.0, -28.0]]
sag = 6.0
travel = 10.0
droop = 10.0
damping = 0.4
tilt_rate = 12.0
body_pitch_per_g = 5.0
body_roll_per_g = 6.0

[health]
max_health = 180
default_respawn_ms = 20000

[health.damage_multipliers]
bullet = 0.5
explosive = 1.25
anti_tank = 2.0

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [6.0, 14.0, 24.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
pitch_min_deg = -45.0
pitch_max_deg = 35.0
exit_local_offset = [10.0, 58.0, 0.0]

[[seats]]
label = "Passenger"
role = "passenger"
attach_tag = "tag_seat_pass_1"
local_offset = [6.0, -14.0, 24.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
can_fire_personal_weapon = true
pitch_min_deg = -75.0
pitch_max_deg = 60.0
exit_local_offset = [10.0, -58.0, 0.0]

[[seats]]
label = "Rear MG"
role = "gunner"
attach_tag = "tag_seat_mg"
local_offset = [-36.0, 0.0, 36.0]
eye_offset = [0.0, 0.0, 28.0]
exposed = true
weapon_slot = "top_mg"
pitch_min_deg = -50.0
pitch_max_deg = 20.0
yaw_min_deg = -120.0
yaw_max_deg = 120.0
exit_local_offset = [-96.0, 0.0, 0.0]

[weapons.top_mg]
weapon_ref = "browning"
pivot_offset = [-24.0, 0.0, 52.0]
muzzle_tag = "tag_muzzle_mg"
fire_interval_ms = 90
damage = 18
heat_per_shot = 10
cool_per_sec = 70.0
slew_deg_per_sec = 210.0

[render]
model_lod0 = "models/vehicles/jeep_lod0.glb"
model_lod1 = "models/vehicles/jeep_lod1.glb"
damaged_model = "models/vehicles/jeep_wreck.glb"
hull_node = "hull"
top_mg_node = "rear_mg"
wheel_nodes = ["wheel_fl", "wheel_fr", "wheel_rl", "wheel_rr"]
steerable_wheel_nodes = ["wheel_fl", "wheel_fr"]

[audio]
engine_profile = "truck"
idle_loop = "sound/vehicles/truck/truck_idle.wav"
move_loop = "sound/vehicles/truck/truck_move.wav"
has_gears = true

[effects]
exhaust = "effects/vehicles/jeep_exhaust.etgfx"
damaged_smoke = "effects/vehicles/jeep_smoke.etgfx"
destruction = "effects/vehicles/jeep_boom.etgfx"
"#;
    let mut reg = VehicleDefRegistry::with_builtins();
    let id = reg.register_from_toml(jeep_toml).expect("register jeep");
    assert_eq!(id, VehicleDefId(2));
    assert_eq!(id.to_wire_modelindex(), Some(3));
    assert_eq!(VehicleDefId::from_wire_modelindex(3), Some(id));
    assert_eq!(id.to_vehicle_type(), None);

    let (found_id, def) = reg.get_by_name("willys_jeep").expect("lookup jeep");
    assert_eq!(found_id, id);
    assert_eq!(def.name, "willys_jeep");
    assert_eq!(def.seats.len(), 3);
    assert_eq!(def.seats[2].yaw_min_deg, Some(-120.0));
    assert_eq!(def.seats[2].yaw_max_deg, Some(120.0));

    let spec = reg.get_spec(id).expect("jeep spec");
    assert!(!spec.tracked);
    assert_eq!(spec.max_forward_speed, 540.0);
    assert_eq!(spec.top_mg_damage, 18);
    assert_eq!(spec.top_mg_slew_deg_per_sec, 210.0);
    assert_eq!(spec.main_cannon_damage, 0);

    // Duplicate name rejected.
    assert!(matches!(
        reg.register_from_toml(jeep_toml),
        Err(VehicleDefError::DuplicateName(ref n)) if n == "willys_jeep"
    ));
}

#[test]
fn rejects_malicious_and_out_of_bounds_vehicle_tomls() {
    // Oversized payload rejected before TOML parse (OOM guard).
    let huge = " ".repeat(MAX_VEHICLE_DEF_BYTES + 1);
    assert!(matches!(
        VehicleDefinition::parse_toml(&huge),
        Err(VehicleDefError::TooLarge { .. })
    ));

    let mutate = |old: &str, new: &str| {
        let patched = BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML.replace(old, new);
        assert_ne!(
            patched, BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML,
            "pattern '{old}' missing"
        );
        VehicleDefinition::parse_toml(&patched)
    };

    // Unsupported schema version.
    assert!(mutate("schema_version = 1", "schema_version = 99").is_err());
    // NaN / Inf floats.
    assert!(mutate("max_forward_speed = 420.0", "max_forward_speed = nan").is_err());
    assert!(mutate("acceleration = 270.0", "acceleration = inf").is_err());
    // Out-of-bounds speed & health (> 1023 wire cap).
    assert!(mutate("max_forward_speed = 420.0", "max_forward_speed = 99999.0").is_err());
    assert!(mutate("max_health = 300", "max_health = 5000").is_err());
    assert!(mutate("max_health = 300", "max_health = 0").is_err());
    // Path traversal in model path.
    assert!(
        mutate(
            "model_lod0 = \"models/vehicles/transport_truck_lod0.glb\"",
            "model_lod0 = \"../../etc/passwd.glb\""
        )
        .is_err()
    );
    // Backslash / invalid model extension.
    assert!(
        mutate(
            "model_lod0 = \"models/vehicles/transport_truck_lod0.glb\"",
            "model_lod0 = \"models/vehicles/bad.exe\""
        )
        .is_err()
    );
    // Inverted hull bounds.
    assert!(mutate("mins = [-140.0, -58.0, 0.0]", "mins = [200.0, -58.0, 0.0]").is_err());
    // Too few suspension probes (< 3).
    assert!(
        mutate(
            "probes = [\n    [99.0, 42.0],\n    [99.0, -42.0],\n    \
             [-71.0, 44.0],\n    [-71.0, -44.0],\n]",
            "probes = [[10.0, 10.0], [-10.0, -10.0]]"
        )
        .is_err()
    );
    // Seat 0 not a driver.
    assert!(mutate("role = \"driver\"", "role = \"passenger\"").is_err());
    // More than MAX_VEHICLE_SEATS (8) seats.
    let mut nine_seats = BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML.to_owned();
    for extra in 7..=8 {
        nine_seats.push_str(&format!(
            "\n[[seats]]\nlabel = \"Extra {extra}\"\nrole = \"passenger\"\n\
             attach_tag = \"tag_extra_{extra}\"\nlocal_offset = [-90.0, 0.0, 38.0]\n\
             eye_offset = [0.0, 0.0, 28.0]\npitch_min_deg = -45.0\npitch_max_deg = 45.0\n\
             exit_local_offset = [-180.0, 0.0, 0.0]\n"
        ));
    }
    assert!(VehicleDefinition::parse_toml(&nine_seats).is_err());
    // Weapon slot pointing at nonexistent weapon.
    assert!(
        mutate(
            "role = \"driver\"",
            "role = \"driver_gunner\"\nweapon_slot = \"main_cannon\""
        )
        .is_err()
    );
    // Invalid .etgfx extension.
    let bad_fx = format!(
        "{BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML}\n[effects]\nexhaust = \"effects/smoke.txt\"\n"
    );
    assert!(VehicleDefinition::parse_toml(&bad_fx).is_err());
}

#[test]
fn stock_team_definitions_parse_and_resolve_per_team_roles() {
    let mut reg = VehicleDefRegistry::with_builtins();
    for (name, toml) in STOCK_TEAM_VEHICLE_DEFS {
        let def = VehicleDefinition::parse_toml(toml).expect("stock team def parses");
        assert_eq!(def.name, name);
        assert!(def.team.is_some(), "{name} declares a team");
        assert_eq!(
            stock_team_vehicle_def_toml(&format!("vehicles/{name}.vehicle.toml")),
            Some(toml)
        );
        reg.register_from_toml(toml)
            .expect("register stock team def");
    }
    assert_eq!(
        stock_team_vehicle_def_toml("vehicles/tank.vehicle.toml"),
        None
    );
    assert_eq!(stock_team_vehicle_def_toml("allied_tank"), None);

    let id = |name: &str| reg.id_by_name(name).expect("registered");
    let (allied_tank, axis_tank) = (id("allied_tank"), id("axis_tank"));
    let (allied_truck, axis_truck) = (id("allied_truck"), id("axis_truck"));
    assert!(allied_tank.0 >= VehicleDefId::FIRST_CUSTOM_ID);

    let allies = Some(VehicleFaction::Allies);
    let axis = Some(VehicleFaction::Axis);
    assert_eq!(reg.resolve_role("tank", allies), Some(allied_tank));
    assert_eq!(reg.resolve_role(" TANK ", axis), Some(axis_tank));
    assert_eq!(reg.resolve_role("tank", None), Some(VehicleDefId::TANK));
    assert_eq!(
        reg.resolve_role("transport_truck", allies),
        Some(allied_truck)
    );
    assert_eq!(reg.resolve_role("truck", axis), Some(axis_truck));
    assert_eq!(
        reg.resolve_role("truck", None),
        Some(VehicleDefId::TRANSPORT_TRUCK)
    );
    assert_eq!(reg.resolve_role("hovercraft", axis), None);

    // Same-archetype variants keep the built-in physics and gameplay bit-for-bit, aside from
    // per-model muzzle offsets and the shared Axis/Allies ±25° main-gun traverse limit and
    // fast independent roof MG slew rate.
    let base_tank = reg.get_spec(VehicleDefId::TANK).expect("tank").clone();
    let mut expected = base_tank.clone();
    expected.name = "allied_tank".to_owned();
    expected.display_name = "Churchill Tank".to_owned();
    let allied_spec = reg.get_spec(allied_tank).expect("allied tank spec");
    // Muzzle placement is tuned per model, so it stays out of the same-archetype comparison.
    expected.cannon_muzzle_offset = allied_spec.cannon_muzzle_offset;
    expected.seats[0].yaw_min_deg = Some(-25.0);
    expected.seats[0].yaw_max_deg = Some(25.0);
    expected.top_mg_slew_deg_per_sec = 720.0;
    assert_eq!(allied_spec, &expected);
    for truck in [allied_truck, axis_truck] {
        let spec = reg.get_spec(truck).expect("truck spec");
        let mut expected = reg
            .get_spec(VehicleDefId::TRANSPORT_TRUCK)
            .expect("transport_truck")
            .clone();
        expected.name.clone_from(&spec.name);
        expected.display_name.clone_from(&spec.display_name);
        assert_eq!(spec, &expected);
    }

    // The Jagdpanther keeps the tank's armour and weapons on its own hull and gun mount, and
    // shares the exact same ±25° main-gun traverse limit and independent roof MG settings as
    // the Allied Churchill.
    let jagd = reg.get_spec(axis_tank).expect("axis tank spec");
    assert_eq!(jagd.legacy_vehicle_type, Some(VehicleType::Tank));
    assert!(jagd.tracked);
    assert_eq!(jagd.max_health, base_tank.max_health);
    assert_eq!(jagd.main_cannon_damage, base_tank.main_cannon_damage);
    assert_eq!(jagd.seats.len(), base_tank.seats.len());
    assert_eq!(jagd.seats[0].yaw_min_deg, allied_spec.seats[0].yaw_min_deg);
    assert_eq!(jagd.seats[0].yaw_max_deg, allied_spec.seats[0].yaw_max_deg);
    assert_eq!(jagd.seats[0].yaw_min_deg, Some(-25.0));
    assert_eq!(jagd.seats[0].yaw_max_deg, Some(25.0));
    assert_eq!(jagd.seats[1].yaw_min_deg, None);
    assert_eq!(jagd.seats[1].yaw_max_deg, None);
    assert_eq!(allied_spec.seats[1].yaw_min_deg, None);
    assert_eq!(allied_spec.seats[1].yaw_max_deg, None);
    assert_eq!(
        jagd.top_mg_slew_deg_per_sec,
        allied_spec.top_mg_slew_deg_per_sec
    );
    assert_eq!(jagd.turret_pivot_local, Vec3::new(83.25, 0.0, 96.75));
    assert!(jagd.hull_maxs.x - jagd.hull_mins.x > base_tank.hull_maxs.x - base_tank.hull_mins.x);

    let render = |id| &reg.get(id).expect("def").render;
    assert_eq!(
        render(allied_tank).stock_rig_type(),
        Some(VehicleType::Tank)
    );
    assert_eq!(render(axis_tank).stock_rig_type(), None);
    assert_eq!(
        render(allied_truck).stock_rig_type(),
        Some(VehicleType::TransportTruck)
    );
    assert_ne!(
        render(allied_truck).stock_hull_allies,
        render(axis_truck).stock_hull_allies
    );
}

#[test]
fn map_role_definitions_override_stock_team_vehicles() {
    let tiger = STOCK_AXIS_TANK_VEHICLE_TOML
        .replacen("name = \"axis_tank\"", "name = \"tiger\"", 1)
        .replacen(
            "display_name = \"Jagdpanther\"",
            "display_name = \"Tiger\"",
            1,
        );
    let mut reg = VehicleDefRegistry::with_builtins();
    let tiger_id = reg.register_from_toml(&tiger).expect("map tiger");
    for (_, toml) in STOCK_TEAM_VEHICLE_DEFS {
        reg.register_from_toml(toml).expect("stock team def");
    }
    assert_eq!(
        reg.resolve_role("tank", Some(VehicleFaction::Axis)),
        Some(tiger_id)
    );
    assert_eq!(
        reg.resolve_role("tank", Some(VehicleFaction::Allies)),
        reg.id_by_name("allied_tank")
    );
}

#[test]
fn team_role_fields_are_validated() {
    let with = |extra: &str| {
        BUILTIN_TANK_VEHICLE_TOML.replacen(
            "class = \"tracked\"\n",
            &format!("class = \"tracked\"\n{extra}\n"),
            1,
        )
    };
    assert!(VehicleDefinition::parse_toml(&with("archetype = \"transport_truck\"")).is_ok());
    assert!(VehicleDefinition::parse_toml(&with("archetype = \"hovercraft\"")).is_err());
    assert!(VehicleDefinition::parse_toml(&with("role = \"Bad Role\"")).is_err());
    assert!(VehicleDefinition::parse_toml(&with("team = \"spectator\"")).is_err());
    let bad_rig =
        BUILTIN_TANK_VEHICLE_TOML.replacen("[render]\n", "[render]\nstock_rig = \"sherman\"\n", 1);
    assert!(VehicleDefinition::parse_toml(&bad_rig).is_err());
}

#[test]
fn canonical_hash_normalizes_crlf_line_endings() {
    let lf = "a = 1\nb = 2\n";
    let crlf = "a = 1\r\nb = 2\r\n";
    assert_eq!(
        canonical_vehicle_def_hash(lf),
        canonical_vehicle_def_hash(crlf)
    );
    assert_eq!(format_vehicle_def_hash(lf).len(), 16);
}

#[test]
fn custom_weapons_audio_overrides_and_watercraft_parse_and_validate() {
    let boat_toml = r#"
schema_version = 1
name = "assault_boat"
display_name = "River Assault Boat"
class = "watercraft"

[hull]
mins = [-120.0, -48.0, 0.0]
maxs = [120.0, 48.0, 54.0]
mass_kg = 2800.0
ground_clearance = 8.0

[handling]
max_forward_speed = 120.0
max_reverse_speed = 60.0
acceleration = 90.0
brake_decel = 180.0
rolling_drag = 2.5
lateral_grip = 4.0
turn_rate_deg_per_sec = 48.0
max_steer_angle_deg = 25.0
wheel_radius = 12.0
step_height = 8.0
max_climb_deg = 12.0

[buoyancy]
draft = 20.0
water_max_speed = 360.0
water_accel = 210.0
water_turn_rate = 62.0
water_drag = 1.6
buoyancy_stiffness = 22.0

[suspension]
probes = [[88.0, 32.0], [88.0, -32.0], [-88.0, 32.0], [-88.0, -32.0]]
sag = 6.0
travel = 8.0
droop = 8.0
damping = 0.5
tilt_rate = 8.0

[health]
max_health = 320

[[seats]]
label = "Coxswain"
role = "driver_gunner"
attach_tag = "tag_seat_driver"
local_offset = [-48.0, 0.0, 26.0]
eye_offset = [0.0, 0.0, 26.0]
exposed = true
weapon_slot = "rocket_pod"
pitch_min_deg = -40.0
pitch_max_deg = 15.0
yaw_min_deg = -35.0
yaw_max_deg = 35.0
exit_local_offset = [-48.0, 72.0, 12.0]

[[seats]]
label = "Bow Gunner"
role = "gunner"
attach_tag = "tag_seat_bow_mg"
local_offset = [64.0, 0.0, 30.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
weapon_slot = "bow_autocannon"
pitch_min_deg = -45.0
pitch_max_deg = 20.0
yaw_min_deg = -75.0
yaw_max_deg = 75.0
exit_local_offset = [64.0, -72.0, 12.0]

[[weapons.custom]]
slot = "rocket_pod"
fire_mode = "projectile"
pivot_offset = [24.0, 0.0, 42.0]
muzzle_offset = [32.0, 0.0, 4.0]
muzzle_tag = "tag_muzzle_rocket"
slew_deg_per_sec = 90.0
damage = 140
fire_interval_ms = 1200
projectile_speed = 1600.0
gravity_scale = 0.35
splash_radius = 192.0
splash_damage = 120
burst_count = 3
burst_interval_ms = 140
clip_size = 6
reload_ms = 4000
spread_deg = 1.5
fire_sound = "sound/custom/rocket_salvo.wav"

[[weapons.custom]]
slot = "bow_autocannon"
fire_mode = "hitscan"
pivot_offset = [84.0, 0.0, 40.0]
muzzle_offset = [26.0, 0.0, 0.0]
slew_deg_per_sec = 220.0
damage = 28
rpm = 300.0
burst_count = 2
burst_interval_ms = 60
clip_size = 40
reload_ms = 2400
spread_deg = 0.8
fire_sound = "sound/custom/autocannon.ogg"

[render]
model_lod0 = "models/vehicles/assault_boat_lod0.glb"

[audio]
horn = "sound/custom/foghorn.wav"
revup = "sound/custom/boat_revup.wav"
revdown = "sound/custom/boat_revdown.wav"
turret_loop = "sound/custom/boat_turret.wav"
weapon_fire = "sound/custom/boat_gun.wav"
"#;

    let def = VehicleDefinition::parse_toml(boat_toml).expect("valid watercraft def");
    assert_eq!(def.class, VehicleClass::Watercraft);
    assert!(def.class.can_float());
    assert!(def.class.is_watercraft_only());
    assert_eq!(def.effective_audio_profile(), VehicleAudioProfile::Generic);
    assert_eq!(
        def.audio.rev_up.as_deref(),
        Some("sound/custom/boat_revup.wav")
    );
    assert_eq!(
        def.audio.rev_down.as_deref(),
        Some("sound/custom/boat_revdown.wav")
    );
    assert_eq!(
        def.audio.turret_spin.as_deref(),
        Some("sound/custom/boat_turret.wav")
    );
    assert_eq!(def.audio.horn.as_deref(), Some("sound/custom/foghorn.wav"));
    assert_eq!(
        def.audio.effective_main_weapon_fire(),
        Some("sound/custom/boat_gun.wav")
    );

    let spec = def.to_vehicle_spec();
    let buoy = spec.buoyancy.expect("watercraft has buoyancy");
    assert_eq!(buoy.draft, 20.0);
    assert_eq!(buoy.water_max_speed, 360.0);
    assert_eq!(spec.custom_weapons.len(), 2);

    let rocket = spec.seat_weapon(0).expect("seat 0 rocket pod");
    assert_eq!(rocket.slot, "rocket_pod");
    assert_eq!(rocket.fire_mode, VehicleWeaponFireMode::Projectile);
    assert_eq!(rocket.gravity_scale, 0.35);
    assert_eq!(rocket.splash_damage, 120);
    assert_eq!(rocket.burst_count, 3);
    assert_eq!(rocket.clip_size, 6);
    assert!(spec.seat_uses_custom_weapon(0));

    let gun = spec.seat_weapon(1).expect("seat 1 bow autocannon");
    assert_eq!(gun.slot, "bow_autocannon");
    assert_eq!(gun.fire_mode, VehicleWeaponFireMode::Hitscan);
    assert_eq!(gun.fire_interval_ms, 200);
    assert_eq!(gun.burst_count, 2);
    assert!(spec.seat_uses_custom_weapon(1));

    // Muzzle helper clamps yaw to seat traverse limits (±35° around hull yaw 0°).
    let state = VehicleMoveState::spawn(VehicleType::TransportTruck, Vec3::ZERO, 0.0, 0);
    let aim = Vec3::new(0.0, 90.0, 0.0);
    let (muzzle, dir) =
        vehicle_seat_weapon_muzzle_with_spec(&state, &spec, 0, aim).expect("seat 0 muzzle");
    assert!(muzzle.x > 24.0);
    let yaw_deg = dir.y.atan2(dir.x).to_degrees();
    assert!(
        (yaw_deg - 35.0).abs() < 1e-2,
        "expected 35 deg, got {yaw_deg}"
    );

    // Amphibious class gets default [buoyancy] when omitted.
    let amph_toml = BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML
        .replacen("name = \"transport_truck\"", "name = \"dukw\"", 1)
        .replacen("class = \"wheeled\"", "class = \"amphibious\"", 1);
    let amph = VehicleDefinition::parse_toml(&amph_toml).expect("valid amphibious def");
    assert_eq!(amph.class, VehicleClass::Amphibious);
    assert!(amph.class.can_float() && amph.class.is_amphibious());
    let amph_spec = amph.to_vehicle_spec();
    assert_eq!(amph_spec.buoyancy, Some(VehicleBuoyancyDef::default()));
}

#[test]
fn rejects_invalid_custom_weapons_buoyancy_and_audio_paths() {
    let base_boat = r#"
schema_version = 1
name = "test_craft"
display_name = "Test Craft"
class = "amphibious"

[hull]
mins = [-100.0, -40.0, 0.0]
maxs = [100.0, 40.0, 50.0]
ground_clearance = 10.0

[handling]
max_forward_speed = 300.0
max_reverse_speed = 100.0
acceleration = 200.0
brake_decel = 300.0
rolling_drag = 1.5
lateral_grip = 6.0
turn_rate_deg_per_sec = 60.0
wheel_radius = 14.0
step_height = 16.0
max_climb_deg = 25.0

[buoyancy]
draft = 16.0
water_max_speed = 260.0
water_accel = 150.0
water_turn_rate = 50.0
water_drag = 1.8
buoyancy_stiffness = 18.0

[suspension]
probes = [[70.0, 30.0], [70.0, -30.0], [-70.0, 30.0], [-70.0, -30.0]]
sag = 6.0
travel = 10.0
droop = 10.0
damping = 0.4
tilt_rate = 10.0

[health]
max_health = 250

[[seats]]
label = "Driver"
role = "driver_gunner"
attach_tag = "tag_seat_driver"
local_offset = [0.0, 0.0, 24.0]
eye_offset = [0.0, 0.0, 24.0]
weapon_slot = "mortar_tube"
pitch_min_deg = -45.0
pitch_max_deg = 10.0
exit_local_offset = [0.0, 64.0, 0.0]

[[weapons.custom]]
slot = "mortar_tube"
fire_mode = "projectile"
damage = 150
fire_interval_ms = 1000
projectile_speed = 1400.0
gravity_scale = 1.5
splash_radius = 200.0
burst_count = 2
burst_interval_ms = 100
clip_size = 4
reload_ms = 3000
spread_deg = 2.0
fire_sound = "sound/custom/mortar.wav"

[render]
model_lod0 = "models/vehicles/craft_lod0.glb"

[audio]
weapon_fire = "sound/custom/fire.wav"
"#;
    assert!(VehicleDefinition::parse_toml(base_boat).is_ok());

    let bad = |old: &str, new: &str| {
        let patched = base_boat.replace(old, new);
        assert_ne!(patched, base_boat, "missing pattern '{old}'");
        VehicleDefinition::parse_toml(&patched)
    };

    // Untrusted buoyancy bounds (NaN, Inf, negative, huge).
    assert!(bad("draft = 16.0", "draft = nan").is_err());
    assert!(bad("water_max_speed = 260.0", "water_max_speed = inf").is_err());
    assert!(bad("water_drag = 1.8", "water_drag = 0.0").is_err());
    assert!(bad("buoyancy_stiffness = 18.0", "buoyancy_stiffness = 999.0").is_err());

    // Untrusted weapon bounds.
    assert!(bad("gravity_scale = 1.5", "gravity_scale = -1.0").is_err());
    assert!(bad("gravity_scale = 1.5", "gravity_scale = 99.0").is_err());
    assert!(bad("projectile_speed = 1400.0", "projectile_speed = 50.0").is_err());
    assert!(bad("projectile_speed = 1400.0", "projectile_speed = 99999.0").is_err());
    assert!(bad("splash_radius = 200.0", "splash_radius = 5000.0").is_err());
    assert!(bad("burst_count = 2", "burst_count = 0").is_err());
    assert!(bad("burst_count = 2", "burst_count = 50").is_err());
    assert!(bad("burst_interval_ms = 100", "burst_interval_ms = 5").is_err());
    assert!(bad("clip_size = 4", "clip_size = 999").is_err());
    assert!(bad("spread_deg = 2.0", "spread_deg = 90.0").is_err());
    assert!(bad("fire_interval_ms = 1000", "fire_interval_ms = 5").is_err());
    assert!(bad("slot = \"mortar_tube\"", "slot = \"main_cannon\"").is_err());

    // Path traversal & invalid audio extension on weapon_fire / fire_sound.
    assert!(
        bad(
            "fire_sound = \"sound/custom/mortar.wav\"",
            "fire_sound = \"../secret.wav\""
        )
        .is_err()
    );
    assert!(
        bad(
            "fire_sound = \"sound/custom/mortar.wav\"",
            "fire_sound = \"sound/custom/mortar.mp3\""
        )
        .is_err()
    );
    assert!(
        bad(
            "weapon_fire = \"sound/custom/fire.wav\"",
            "weapon_fire = \"/etc/passwd.wav\""
        )
        .is_err()
    );
}
