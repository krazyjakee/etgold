use etgold_bsp::{
    EGW_FORMAT_VERSION, EgwHeightfieldTile, EgwHeightfieldTileData, EgwManifest, EgwSunLight,
};
use etgold_net::buttons;
use etgold_physics::bg_classes::{WP_MP40, WP_PANZERFAUST, WP_SATCHEL};
use etgold_physics::{
    EgwCollisionWorld, EgwHeightfieldData, VehicleDefRegistry, VehicleDefinition, VmoveConfig,
    shortest_deg_delta, vehicle_spec, vmove,
};

use super::super::lifecycle::BotClass;
use super::super::locomotion::BotDifficulty;
use super::super::path::BotTeam;
use super::*;

const TEST_JEEP_VEHICLE_TOML: &str = r#"
schema_version = 1
name = "jeep"
display_name = "Recon Jeep"
class = "wheeled"

[hull]
mins = [-76.0, -38.0, 0.0]
maxs = [76.0, 38.0, 68.0]
mass_kg = 1100.0
ground_clearance = 14.0
deck_height = 56.0
superstructure_half_length = 0.0

[handling]
max_forward_speed = 520.0
max_reverse_speed = 160.0
acceleration = 360.0
brake_decel = 480.0
rolling_drag = 1.2
lateral_grip = 8.5
turn_rate_deg_per_sec = 82.0
max_steer_angle_deg = 36.0
wheel_radius = 16.0
step_height = 20.0
max_climb_deg = 32.0

[suspension]
probes = [
    [52.0, 30.0],
    [52.0, -30.0],
    [-52.0, 30.0],
    [-52.0, -30.0],
]
sag = 6.0
travel = 12.0
droop = 10.0
damping = 0.4
tilt_rate = 11.0
body_pitch_per_g = 5.0
body_roll_per_g = 6.0

[health]
max_health = 180
default_respawn_ms = 20000

[health.damage_multipliers]
bullet = 0.4
explosive = 1.0
anti_tank = 1.5
satchel = 1.5
landmine = 1.5
airstrike = 1.0
artillery = 1.0
flamethrower = 0.8

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [10.0, 14.0, 28.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = false
pitch_min_deg = -35.0
pitch_max_deg = 35.0
exit_local_offset = [10.0, 68.0, 0.0]

[[seats]]
label = "Rear MG"
role = "gunner"
attach_tag = "tag_seat_mg"
local_offset = [-36.0, 0.0, 36.0]
eye_offset = [0.0, 0.0, 28.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = false
weapon_slot = "top_mg"
pitch_min_deg = -45.0
pitch_max_deg = 15.0
exit_local_offset = [-104.0, 0.0, 0.0]

[[seats]]
label = "Shotgun"
role = "passenger"
attach_tag = "tag_seat_pass_1"
local_offset = [10.0, -14.0, 28.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = true
pitch_min_deg = -70.0
pitch_max_deg = 55.0
exit_local_offset = [10.0, -68.0, 0.0]

[weapons.top_mg]
weapon_ref = "mg42"
pivot_offset = [-36.0, 0.0, 56.0]
muzzle_tag = "tag_muzzle_top_mg"
fire_interval_ms = 90
damage = 18
heat_per_shot = 10
cool_per_sec = 70.0
slew_deg_per_sec = 210.0

[render]
model_lod0 = "models/vehicles/jeep_lod0.glb"
model_lod1 = "models/vehicles/jeep_lod1.glb"
hull_node = "hull"
top_mg_node = "top_mg_mount"
wheel_nodes = ["wheel_fl", "wheel_fr", "wheel_rl", "wheel_rr"]
steerable_wheel_nodes = ["wheel_fl", "wheel_fr"]
"#;

fn mk_vehicle(
    entity_num: i32,
    vehicle_type: VehicleType,
    team: EntityTeam,
    origin: Vec3,
    yaw_deg: f32,
    health: i32,
) -> BotVehicleSnapshot {
    let reg = VehicleDefRegistry::with_builtins();
    let def_id = VehicleDefId::from_vehicle_type(vehicle_type);
    let spec = Arc::new(reg.get_spec(def_id).expect("built-in vehicle spec").clone());
    let max_health = spec.max_health;
    let seat_count = spec.seats.len();
    BotVehicleSnapshot {
        entity_num,
        vehicle_type,
        def_id,
        spec,
        team,
        move_state: VehicleMoveState::spawn(vehicle_type, origin, yaw_deg, 1000),
        health,
        max_health,
        seats: vec![None; seat_count],
        main_cannon_ready: true,
        top_mg_heat: 0,
        top_mg_overheated: false,
        incoming_hazard: false,
    }
}

fn mk_custom_jeep(
    entity_num: i32,
    team: EntityTeam,
    origin: Vec3,
    yaw_deg: f32,
    health: i32,
) -> BotVehicleSnapshot {
    let def = VehicleDefinition::parse_toml(TEST_JEEP_VEHICLE_TOML).expect("valid jeep toml");
    let spec = Arc::new(def.to_vehicle_spec());
    let max_health = spec.max_health;
    let seat_count = spec.seats.len();
    BotVehicleSnapshot {
        entity_num,
        vehicle_type: VehicleType::TransportTruck,
        def_id: VehicleDefId(VehicleDefId::FIRST_CUSTOM_ID),
        spec,
        team,
        move_state: VehicleMoveState::spawn(VehicleType::TransportTruck, origin, yaw_deg, 1000),
        health,
        max_health,
        seats: vec![None; seat_count],
        main_cannon_ready: false,
        top_mg_heat: 0,
        top_mg_overheated: false,
        incoming_hazard: false,
    }
}

#[test]
fn boarding_prioritizes_human_co_crewing_and_never_hijacks_human_seats() {
    let mut tank = mk_vehicle(
        512,
        VehicleType::Tank,
        EntityTeam::Axis,
        Vec3::ZERO,
        0.0,
        600,
    );
    // Human drives seat 0; Top MG seat 1 is open.
    tank.seats[0] = Some(VehicleSeatOccupant {
        client_num: 1,
        is_human: true,
    });
    let truck = mk_vehicle(
        513,
        VehicleType::TransportTruck,
        EntityTeam::Axis,
        Vec3::new(150.0, 0.0, 0.0),
        0.0,
        300,
    );

    let decision = select_vehicle_to_board(
        Vec3::new(170.0, 0.0, 24.0),
        BotTeam::Axis,
        BotClass::Soldier,
        &[tank.clone(), truck],
        800.0,
    )
    .expect("should board human tank top MG");
    assert_eq!(decision.vehicle_entity, 512);
    assert_eq!(decision.seat_index, 1);
    assert_eq!(decision.role, SeatRole::Gunner);
    assert!(decision.in_enter_reach);

    // Once both seats are occupied, tank is skipped (never hijacked).
    tank.seats[1] = Some(VehicleSeatOccupant {
        client_num: 2,
        is_human: false,
    });
    let none = select_vehicle_to_board(
        Vec3::new(50.0, 0.0, 24.0),
        BotTeam::Axis,
        BotClass::Soldier,
        &[tank],
        800.0,
    );
    assert!(none.is_none());
}

#[test]
fn vehicle_driver_steers_pauses_for_allies_and_executes_reverse_turn_unstuck() {
    // 1. Transport truck pauses for nearby ally, then dismounts at frontline standoff.
    let truck = mk_vehicle(
        513,
        VehicleType::TransportTruck,
        EntityTeam::Allies,
        Vec3::ZERO,
        0.0,
        300,
    );
    let mut drv = VehicleDriverState::new();
    let pause = step_vehicle_driver(
        &mut drv,
        &truck,
        1000,
        50,
        Vec3::new(1000.0, 0.0, 0.0),
        Vec3::new(2000.0, 0.0, 0.0),
        false,
        &[(Vec3::new(-180.0, 40.0, 18.0), Vec3::ZERO)],
        Vec3::ZERO,
        false,
    );
    assert!(pause.holding_position);
    assert_eq!(pause.cmd.up_move, -127);

    // 2. Waypoint to the left (+Y while facing +X yaw=0) steers left (`right_move < 0`).
    let mut drv2 = VehicleDriverState::new();
    let left_turn = step_vehicle_driver(
        &mut drv2,
        &truck,
        1050,
        50,
        Vec3::new(400.0, 300.0, 0.0),
        Vec3::new(2000.0, 300.0, 0.0),
        false,
        &[],
        Vec3::ZERO,
        false,
    );
    assert!(left_turn.cmd.forward_move > 0);
    assert!(left_turn.cmd.right_move < 0);

    // 3. Stalling for >= VEHICLE_STUCK_TRIGGER_MS triggers reverse-turn unstuck maneuver.
    let mut unstuck_seen = false;
    for step in 0..24 {
        let out = step_vehicle_driver(
            &mut drv2,
            &truck,
            1100 + step * 50,
            50,
            Vec3::new(500.0, 0.0, 0.0),
            Vec3::new(2000.0, 0.0, 0.0),
            false,
            &[],
            Vec3::ZERO,
            false,
        );
        if out.reversing_unstuck {
            assert!(out.cmd.forward_move < 0);
            assert_ne!(out.cmd.right_move, 0);
            unstuck_seen = true;
            break;
        }
    }
    assert!(
        unstuck_seen,
        "stalled vehicle must trigger reverse-turn unstuck"
    );

    // 4. Truck reaching frontline standoff brakes and signals passenger dismount.
    let drop = step_vehicle_driver(
        &mut drv2,
        &truck,
        3000,
        50,
        Vec3::new(200.0, 0.0, 0.0),
        Vec3::new(300.0, 0.0, 0.0),
        false,
        &[],
        Vec3::ZERO,
        false,
    );
    assert!(drop.dismount_passengers);
    assert_eq!(drop.cmd.up_move, -127);
}

#[test]
fn tank_cannon_lead_arc_clamping_and_top_mg_heat_discipline() {
    let mut tank = mk_vehicle(
        512,
        VehicleType::Tank,
        EntityTeam::Axis,
        Vec3::ZERO,
        0.0,
        600,
    );
    // Moving enemy vehicle at +1200 X traveling +200 Y -> lead point shifts +Y.
    let aim = compute_tank_cannon_aim(
        &tank,
        Vec3::new(1200.0, 0.0, 74.0),
        Vec3::new(0.0, 200.0, 0.0),
        true,
        BotDifficulty::Expert,
    );
    assert!(aim.lead_point.y > 70.0);
    assert!(aim.aim_angles_deg.y > 0.0);
    assert!(aim.should_fire);

    // Target high overhead exceeds main cannon elevation limit (-22 deg) -> clamped, no fire.
    let high = compute_tank_cannon_aim(
        &tank,
        Vec3::new(200.0, 0.0, 600.0),
        Vec3::ZERO,
        false,
        BotDifficulty::Hard,
    );
    let min_pitch = vehicle_spec(VehicleType::Tank).seats[0].pitch_min_deg;
    assert!((high.aim_angles_deg.x - min_pitch).abs() <= 1e-3);
    assert!(!high.should_fire);

    // Top MG stops firing at heat >= TOP_MG_HEAT_STOP and resumes below TOP_MG_HEAT_RESUME.
    let mut cooling = false;
    tank.top_mg_heat = TOP_MG_HEAT_STOP;
    let hot = compute_tank_top_mg_aim(&tank, Vec3::new(500.0, 0.0, 96.0), Vec3::ZERO, &mut cooling);
    assert!(cooling);
    assert!(!hot.should_fire);

    tank.top_mg_heat = TOP_MG_HEAT_RESUME;
    let cool =
        compute_tank_top_mg_aim(&tank, Vec3::new(500.0, 0.0, 96.0), Vec3::ZERO, &mut cooling);
    assert!(!cooling);
    assert!(cool.should_fire);
}

#[test]
fn infantry_anti_armor_bias_targets_exposed_gunners_or_uses_ordnance() {
    let mut enemy_tank = mk_vehicle(
        512,
        VehicleType::Tank,
        EntityTeam::Allies,
        Vec3::ZERO,
        0.0,
        600,
    );

    // SMG-only Medic against buttoned-up Tank avoids wasting small arms on armored hull.
    let avoid = evaluate_infantry_vs_vehicle(
        Vec3::new(400.0, 0.0, 24.0),
        BotClass::Medic,
        &[WP_MP40],
        &enemy_tank,
    );
    assert_eq!(avoid, AntiArmorDecision::AvoidArmoredHull);

    // Once enemy occupies exposed Top MG seat 1, SMG infantry targets the exposed gunner.
    enemy_tank.seats[1] = Some(VehicleSeatOccupant {
        client_num: 9,
        is_human: true,
    });
    let gunner = evaluate_infantry_vs_vehicle(
        Vec3::new(400.0, 0.0, 24.0),
        BotClass::Medic,
        &[WP_MP40],
        &enemy_tank,
    );
    assert!(matches!(
        gunner,
        AntiArmorDecision::TargetExposedOccupant { seat_index: 1, .. }
    ));

    // Panzerfaust Soldier engages the tank hull directly.
    let panzer = evaluate_infantry_vs_vehicle(
        Vec3::new(600.0, 0.0, 24.0),
        BotClass::Soldier,
        &[WP_MP40, WP_PANZERFAUST],
        &enemy_tank,
    );
    assert!(matches!(
        panzer,
        AntiArmorDecision::EngageHull {
            weapon: WP_PANZERFAUST,
            ..
        }
    ));

    // Covert Ops with Satchel close to hull engages with Satchel.
    let satchel = evaluate_infantry_vs_vehicle(
        Vec3::new(220.0, 0.0, 24.0),
        BotClass::CovertOps,
        &[WP_SATCHEL],
        &enemy_tank,
    );
    assert!(matches!(
        satchel,
        AntiArmorDecision::EngageHull {
            weapon: WP_SATCHEL,
            ..
        }
    ));
}

#[test]
fn engineer_hull_perimeter_repair_and_vehicle_bailout_conditions() {
    let mut friendly_tank = mk_vehicle(
        512,
        VehicleType::Tank,
        EntityTeam::Axis,
        Vec3::ZERO,
        0.0,
        320,
    );
    friendly_tank.seats[0] = Some(VehicleSeatOccupant {
        client_num: 3,
        is_human: true,
    });

    // Threat from +X (1000, 0, 0) -> Engineer crouches on the sheltered -X rear hull side.
    let rep = find_vehicle_repair_directive(
        Vec3::new(-180.0, 0.0, 24.0),
        BotTeam::Axis,
        BotClass::Engineer,
        Some(Vec3::new(1000.0, 0.0, 24.0)),
        &[friendly_tank.clone()],
        600.0,
    )
    .expect("engineer repair directive");
    assert!(rep.crouch);
    assert!(rep.in_repair_reach);
    assert!(
        rep.stand_pos.x < -100.0,
        "must shelter behind rear hull away from +X threat"
    );

    // Bailout checks: healthy -> None, critical HP -> CriticalDamage, incoming airstrike ->
    // IncomingOrdnance, flipped -> ImmobilizedOrFlipped.
    assert_eq!(should_bail_out(&friendly_tank, 0), None);

    let mut crit = friendly_tank.clone();
    crit.health = 60;
    assert_eq!(
        should_bail_out(&crit, 0),
        Some(BailoutReason::CriticalDamage)
    );

    let mut strike = friendly_tank.clone();
    strike.incoming_hazard = true;
    assert_eq!(
        should_bail_out(&strike, 0),
        Some(BailoutReason::IncomingOrdnance)
    );

    let mut flipped = friendly_tank;
    flipped.move_state.hull_angles.z = 75.0;
    assert_eq!(
        should_bail_out(&flipped, 0),
        Some(BailoutReason::ImmobilizedOrFlipped)
    );
}

#[test]
fn custom_wheeled_jeep_boarding_driving_gunning_anti_armor_and_repair() {
    let mut jeep = mk_custom_jeep(520, EntityTeam::Allies, Vec3::ZERO, 0.0, 180);
    assert_eq!(jeep.vehicle_class(), VehicleClass::Wheeled);
    assert!(!jeep.is_tracked());
    assert!(jeep.has_top_mg());
    assert!(!jeep.has_main_cannon());
    assert!(!jeep.is_armored_against_small_arms());

    // 1. Empty jeep: bot boards Driver seat 0.
    let drv_board = select_vehicle_to_board(
        Vec3::new(90.0, 0.0, 18.0),
        BotTeam::Allies,
        BotClass::Soldier,
        &[jeep.clone()],
        600.0,
    )
    .expect("bot boards empty custom jeep as driver");
    assert_eq!(drv_board.vehicle_entity, 520);
    assert_eq!(drv_board.seat_index, 0);
    assert_eq!(drv_board.role, SeatRole::Driver);
    assert!(drv_board.in_enter_reach);

    // 2. Human driving seat 0: second bot prefers Top MG Gunner seat 1 over Passenger seat 2.
    jeep.seats[0] = Some(VehicleSeatOccupant {
        client_num: 1,
        is_human: true,
    });
    let gun_board = select_vehicle_to_board(
        Vec3::new(90.0, 0.0, 18.0),
        BotTeam::Allies,
        BotClass::Soldier,
        &[jeep.clone()],
        600.0,
    )
    .expect("bot co-crews custom jeep MG gunner seat");
    assert_eq!(gun_board.seat_index, 1);
    assert_eq!(gun_board.role, SeatRole::Gunner);

    // 3. Driving & gunning: wheeled steering turns toward waypoint; top MG aims and fires.
    let mut drv_state = VehicleDriverState::new();
    let drive = step_vehicle_driver(
        &mut drv_state,
        &jeep,
        1000,
        50,
        Vec3::new(400.0, 220.0, 0.0),
        Vec3::new(1500.0, 220.0, 0.0),
        false,
        &[],
        Vec3::ZERO,
        false,
    );
    assert!(drive.cmd.forward_move > 0);
    assert!(drive.cmd.right_move < 0);

    let mut cooling = false;
    let mg_aim =
        compute_tank_top_mg_aim(&jeep, Vec3::new(500.0, 0.0, 56.0), Vec3::ZERO, &mut cooling);
    assert!(mg_aim.should_fire);

    // 4. Enemy SMG infantry engages soft-skinned custom jeep hull or exposed occupants.
    let vs_jeep = evaluate_infantry_vs_vehicle(
        Vec3::new(350.0, 0.0, 24.0),
        BotClass::Medic,
        &[WP_MP40],
        &jeep,
    );
    assert!(matches!(
        vs_jeep,
        AntiArmorDecision::TargetExposedOccupant { seat_index: 0, .. }
    ));
    let empty_jeep = mk_custom_jeep(521, EntityTeam::Allies, Vec3::ZERO, 0.0, 180);
    let vs_empty = evaluate_infantry_vs_vehicle(
        Vec3::new(350.0, 0.0, 24.0),
        BotClass::Medic,
        &[WP_MP40],
        &empty_jeep,
    );
    assert!(matches!(
        vs_empty,
        AntiArmorDecision::EngageHull {
            weapon: WP_MP40,
            ..
        }
    ));

    // 5. Engineer repairs damaged friendly custom jeep and path filter adapts to hull width.
    let mut damaged_jeep = jeep;
    damaged_jeep.health = 90;
    let rep = find_vehicle_repair_directive(
        Vec3::new(-110.0, 0.0, 18.0),
        BotTeam::Allies,
        BotClass::Engineer,
        Some(Vec3::new(800.0, 0.0, 18.0)),
        &[damaged_jeep.clone()],
        500.0,
    )
    .expect("engineer repairs damaged custom jeep");
    assert!(rep.crouch);
    assert!(rep.in_repair_reach);
    let filter = vehicle_path_filter_for_spec(BotTeam::Allies, &damaged_jeep.spec);
    assert!((48.0..TANK_NAV_CLEARANCE).contains(&filter.min_clearance));
}

/// Flat ground (`z = 0`) over `[-4096, 4096]^2` for driving bot vehicles through real `bg_vmove`.
fn flat_drive_world() -> EgwCollisionWorld {
    let res = 17u32;
    let tile = EgwHeightfieldTile {
        origin_xy: [-4096.0, -4096.0],
        tile_size: 8192.0,
        resolution: res,
        min_z: -64.0,
        max_z: 64.0,
        height_path: "maps/bot_drive_test/tile_0.ehf".to_owned(),
        splat_path: None,
        surface_flags: 0,
        material_layers: Vec::new(),
        layer_surface_flags: Vec::new(),
    };
    let data = EgwHeightfieldTileData {
        width: res,
        height: res,
        min_z: -64.0,
        max_z: 64.0,
        samples: vec![u16::MAX / 2; (res * res) as usize],
    };
    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "bot_drive_test".to_owned(),
        world_mins: [-4096.0, -4096.0, -64.0],
        world_maxs: [4096.0, 4096.0, 1024.0],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: String::new(),
        territory_links: Vec::new(),
        interior_lightmaps: Vec::new(),
        sun: EgwSunLight::default(),
        probe_volume: None,
        command_map: None,
        tiles: vec![tile.clone()],
        instances: Vec::new(),
        collision_brushes: Vec::new(),
        inline_models: Vec::new(),
        portal_areas: Vec::new(),
        bsp_prefabs: Vec::new(),
        territories: Vec::new(),
        materials: Vec::new(),
        grass_layers: Vec::new(),
    };
    EgwCollisionWorld::from_manifest(&manifest, vec![EgwHeightfieldData::new(tile, data)])
}

#[test]
fn min_turning_circle_geometry_matches_bg_vmove_steering() {
    let truck = mk_vehicle(
        513,
        VehicleType::TransportTruck,
        EntityTeam::Allies,
        Vec3::ZERO,
        0.0,
        300,
    );
    // Truck: 68 deg/s at full authority (120 u/s) -> ~101u tightest radius.
    let r_min = vehicle_turn_radius_at_speed(&truck.spec, 0.0);
    assert!((r_min - 101.1).abs() < 1.0, "r_min = {r_min}");
    assert!(vehicle_turn_radius_at_speed(&truck.spec, 420.0) > 350.0);

    // Facing +X: a point 150u to the left needs a 75u arc (inside); 250u needs 125u (outside).
    let arc = forward_arc_radius_to(Vec3::ZERO, 0.0, Vec3::new(0.0, 150.0, 0.0));
    assert!((arc - 75.0).abs() < 0.1);
    let inside = |x: f32, y: f32| waypoint_inside_min_turn_circle(&truck, Vec3::new(x, y, 0.0));
    assert!(inside(0.0, 150.0));
    assert!(inside(40.0, -120.0));
    assert!(!inside(0.0, 250.0));
    assert!(!inside(600.0, 150.0));
    assert!(!inside(-500.0, 0.0));

    // Tracked hulls pivot in place: nothing is ever inside their turning circle.
    let tank = mk_vehicle(
        512,
        VehicleType::Tank,
        EntityTeam::Axis,
        Vec3::ZERO,
        0.0,
        600,
    );
    let near_left = Vec3::new(0.0, 40.0, 0.0);
    assert!(!waypoint_inside_min_turn_circle(&tank, near_left));
}

#[test]
fn truck_reaches_waypoint_inside_min_turning_circle_without_orbiting() {
    let world = flat_drive_world();
    let cfg = VmoveConfig::default();
    let mut truck = mk_vehicle(
        513,
        VehicleType::TransportTruck,
        EntityTeam::Allies,
        Vec3::new(0.0, 0.0, 8.0),
        0.0,
        300,
    );
    // Rolling out of the spawn at cruise speed with the next waypoint hard left and close:
    // unreachable on any forward arc, so plain pursuit circles it forever.
    truck.move_state.velocity = Vec3::new(400.0, 0.0, 0.0);
    let waypoint = Vec3::new(0.0, 150.0, 8.0);
    let final_goal = Vec3::new(0.0, 4000.0, 8.0);
    assert!(waypoint_inside_min_turn_circle(&truck, waypoint));
    // Same reach radius the runtime uses to advance a driver's waypoints.
    let reach = ((truck.spec.hull_maxs.x - truck.spec.hull_mins.x) * 0.5).clamp(64.0, 192.0);

    let mut drv = VehicleDriverState::new();
    let mut time = truck.move_state.command_time;
    let mut yaw_swept = 0.0f32;
    let mut turned_around = false;
    let mut reached_ms = None;
    for tick in 0..400 {
        let dist = Vec2::new(
            waypoint.x - truck.move_state.origin.x,
            waypoint.y - truck.move_state.origin.y,
        )
        .length();
        if dist <= reach {
            reached_ms = Some(tick * 50);
            break;
        }
        time += 50;
        let out = step_vehicle_driver(
            &mut drv,
            &truck,
            time,
            50,
            waypoint,
            final_goal,
            false,
            &[],
            Vec3::ZERO,
            false,
        );
        turned_around |= out.turning_around;
        let yaw_before = truck.move_state.hull_angles.y;
        vmove(&mut truck.move_state, &out.vmove_input, &world, 513, &cfg);
        yaw_swept += shortest_deg_delta(yaw_before, truck.move_state.hull_angles.y).abs();
    }
    let Some(reached_ms) = reached_ms else {
        panic!(
            "truck never reached the waypoint: origin {:?}, yaw swept {yaw_swept}",
            truck.move_state.origin
        );
    };
    assert!(
        turned_around,
        "a waypoint inside the turning circle needs a reverse turnaround"
    );
    assert!(reached_ms <= 15_000, "took {reached_ms} ms");
    assert!(
        yaw_swept < 540.0,
        "truck circled the waypoint: swept {yaw_swept} deg"
    );
}

#[test]
fn driver_without_progress_replans_then_abandons_the_vehicle() {
    let mut truck = mk_vehicle(
        513,
        VehicleType::TransportTruck,
        EntityTeam::Allies,
        Vec3::ZERO,
        0.0,
        300,
    );
    let goal = Vec3::new(5000.0, 0.0, 0.0);

    // Driving straight at the goal is progress: no replan, no abandon.
    let mut straight = VehicleDriverState::new();
    for i in 0..500 {
        truck.move_state.origin = Vec3::new(i as f32 * 20.0 - 4000.0, 0.0, 0.0);
        let out = step_vehicle_driver(
            &mut straight,
            &truck,
            1_000 + i * 50,
            50,
            goal,
            goal,
            false,
            &[],
            Vec3::ZERO,
            false,
        );
        assert!(!out.replan_requested);
    }
    assert!(!straight.abandon_requested());

    // Orbiting (moving every tick, never getting anywhere): each 8 s window without progress
    // asks for a fresh path, and the third in a row gives up on the vehicle.
    let mut orbit = VehicleDriverState::new();
    let mut replans = Vec::new();
    for i in 0..=480 {
        let theta = (i as f32 * 5.0).to_radians();
        truck.move_state.origin = Vec3::new(300.0 * theta.cos(), 300.0 * theta.sin(), 0.0);
        truck.move_state.hull_angles.y = i as f32 * 5.0 + 90.0;
        let out = step_vehicle_driver(
            &mut orbit,
            &truck,
            1_000 + i * 50,
            50,
            goal,
            goal,
            false,
            &[],
            Vec3::ZERO,
            false,
        );
        assert!(
            !out.reversing_unstuck,
            "orbiting hull is moving, not stalled"
        );
        if out.replan_requested {
            replans.push(i);
        }
    }
    assert_eq!(replans, vec![160, 320, 480]);
    assert_eq!(
        orbit.no_progress_strikes(),
        VEHICLE_NO_PROGRESS_ABANDON_STRIKES
    );
    assert!(orbit.abandon_requested());
    // The hull itself is fine: the bail comes from the driver giving up, not damage.
    assert!(should_bail_out(&truck, 0).is_none());

    orbit.reset();
    assert!(!orbit.abandon_requested());
    assert_eq!(orbit.no_progress_strikes(), 0);
}

#[test]
fn bot_driver_honks_and_waits_only_for_allies_heading_aboard() {
    let mut truck = mk_vehicle(
        513,
        VehicleType::TransportTruck,
        EntityTeam::Allies,
        Vec3::ZERO,
        0.0,
        300,
    );
    truck.seats[0] = Some(VehicleSeatOccupant {
        client_num: 4,
        is_human: false,
    });
    let wp = Vec3::new(1000.0, 0.0, 0.0);
    let goal = Vec3::new(3000.0, 0.0, 0.0);
    let idle_ally = (Vec3::new(0.0, 230.0, 0.0), Vec3::ZERO);
    let walking_ally = (Vec3::new(0.0, 230.0, 0.0), Vec3::new(0.0, -120.0, 0.0));
    let heading = |(o, v): (Vec3, Vec3)| ally_heading_for_vehicle(&truck, o, v);
    assert!(!heading(idle_ally));
    assert!(heading(walking_ally));
    assert!(heading((Vec3::new(0.0, 120.0, 0.0), Vec3::ZERO)));

    // An ally just standing nearby: honk once, wait out the grace period, then leave.
    let mut drv = VehicleDriverState::new();
    let mut honks = 0;
    let mut paused_ticks = 0;
    for i in 0..60 {
        let out = step_vehicle_driver(
            &mut drv,
            &truck,
            1_000 + i * 50,
            50,
            wp,
            goal,
            false,
            &[idle_ally],
            Vec3::ZERO,
            false,
        );
        let attack = out.cmd.buttons & buttons::BUTTON_ATTACK != 0;
        assert_eq!(out.sound_horn, attack);
        if out.sound_horn {
            assert_eq!(i, 0, "honk when the pickup pause starts");
            honks += 1;
        }
        if !out.holding_position {
            break;
        }
        paused_ticks += 1;
    }
    assert_eq!(honks, 1);
    assert_eq!(paused_ticks, (TRUCK_PICKUP_GRACE_MS / 50) as usize);
    // Pause spent: it doesn't stop again for the same spot even if the ally now walks over.
    let again = step_vehicle_driver(
        &mut drv,
        &truck,
        5_000,
        50,
        wp,
        goal,
        false,
        &[walking_ally],
        Vec3::ZERO,
        false,
    );
    assert!(!again.holding_position);

    // An ally walking over keeps it waiting up to the full pause, with a second honk.
    let mut drv = VehicleDriverState::new();
    let mut honk_ticks = Vec::new();
    let mut paused_ticks = 0;
    for i in 0..100 {
        let out = step_vehicle_driver(
            &mut drv,
            &truck,
            1_000 + i * 50,
            50,
            wp,
            goal,
            false,
            &[walking_ally],
            Vec3::ZERO,
            false,
        );
        if out.sound_horn {
            honk_ticks.push(i);
        }
        if !out.holding_position {
            break;
        }
        paused_ticks += 1;
    }
    let rehonk_tick = (TRUCK_PICKUP_REHONK_MS / 50 - 1) as i32;
    assert_eq!(honk_ticks, vec![0, rehonk_tick]);
    assert_eq!(paused_ticks, (TRUCK_PICKUP_PAUSE_MS / 50) as usize);

    // No pickup stop when already cruising at speed: pickups are convenient only, not sudden stops.
    let mut cruising = truck.clone();
    cruising.move_state.velocity = Vec3::new(360.0, 0.0, 0.0);
    let mut drv = VehicleDriverState::new();
    let cruise_out = step_vehicle_driver(
        &mut drv,
        &cruising,
        1_000,
        50,
        wp,
        goal,
        false,
        &[walking_ally],
        Vec3::ZERO,
        false,
    );
    assert!(!cruise_out.holding_position);
    assert!(!cruise_out.sound_horn);

    // No pickup stop (or horn) with an enemy in view, or for an armed tank.
    let mut drv = VehicleDriverState::new();
    let under_fire = step_vehicle_driver(
        &mut drv,
        &truck,
        1_000,
        50,
        wp,
        goal,
        true,
        &[walking_ally],
        Vec3::ZERO,
        false,
    );
    assert!(!under_fire.holding_position);
    assert!(!under_fire.sound_horn);
    let tank = mk_vehicle(
        512,
        VehicleType::Tank,
        EntityTeam::Allies,
        Vec3::ZERO,
        0.0,
        600,
    );
    let mut drv = VehicleDriverState::new();
    let tank_out = step_vehicle_driver(
        &mut drv,
        &tank,
        1_000,
        50,
        wp,
        goal,
        false,
        &[walking_ally],
        Vec3::ZERO,
        false,
    );
    assert!(!tank_out.holding_position);
    assert!(!tank_out.sound_horn);
}

#[test]
fn infantry_take_a_ride_on_a_waiting_crewed_vehicle() {
    let mut truck = mk_vehicle(
        513,
        VehicleType::TransportTruck,
        EntityTeam::Allies,
        Vec3::ZERO,
        0.0,
        300,
    );
    let team = BotTeam::Allies;
    let bot = Vec3::new(0.0, 260.0, 24.0);
    let far_goal = Vec3::new(3000.0, 0.0, 0.0);

    // Nobody driving: not a ride.
    assert!(!truck.is_waiting_for_passengers());
    let no_driver = select_waiting_ride(bot, team, far_goal, &[truck.clone()], None);
    assert!(no_driver.is_none());

    truck.seats[0] = Some(VehicleSeatOccupant {
        client_num: 4,
        is_human: false,
    });
    assert!(truck.is_waiting_for_passengers());
    let ride = select_waiting_ride(bot, team, far_goal, &[truck.clone()], None)
        .expect("ride the waiting truck");
    assert_eq!(ride.vehicle_entity, 513);
    assert_eq!(ride.role, SeatRole::Passenger);
    assert_ne!(ride.seat_index, 0);
    assert!(!ride.in_enter_reach);

    // Goal close by, wrong team, recently bailed, or the truck already moving: no ride.
    let near_goal = Vec3::new(400.0, 260.0, 0.0);
    let short_trip = select_waiting_ride(bot, team, near_goal, &[truck.clone()], None);
    assert!(short_trip.is_none());
    let enemy = select_waiting_ride(bot, BotTeam::Axis, far_goal, &[truck.clone()], None);
    assert!(enemy.is_none());
    let bailed = select_waiting_ride(bot, team, far_goal, &[truck.clone()], Some(513));
    assert!(bailed.is_none());
    let mut moving = truck.clone();
    moving.move_state.velocity = Vec3::new(200.0, 0.0, 0.0);
    assert!(!moving.is_waiting_for_passengers());
    let rolling_away = select_waiting_ride(bot, team, far_goal, &[moving], None);
    assert!(rolling_away.is_none());

    // Full truck: nothing to ride.
    let mut full = truck.clone();
    for (idx, seat) in full.seats.iter_mut().enumerate() {
        *seat = Some(VehicleSeatOccupant {
            client_num: 10 + idx as i32,
            is_human: false,
        });
    }
    let no_seat = select_waiting_ride(bot, team, far_goal, &[full], None);
    assert!(no_seat.is_none());

    // Boarding scores a waiting truck's passenger seat above a slowly creeping one, and ignores a
    // fast-moving bot truck so infantry never chase vehicles off-road.
    let class = BotClass::Soldier;
    let waiting = select_vehicle_to_board(bot, team, class, &[truck.clone()], 900.0);
    let waiting_score = waiting.expect("board waiting truck").score;
    let mut creeping = truck.clone();
    creeping.move_state.velocity = Vec3::new(60.0, 0.0, 0.0);
    let creeping = select_vehicle_to_board(bot, team, class, &[creeping], 900.0);
    let creeping_score = creeping.expect("board slowly creeping truck").score;
    assert!(waiting_score > creeping_score);
    let mut rolling = truck;
    rolling.move_state.velocity = Vec3::new(200.0, 0.0, 0.0);
    assert!(
        select_vehicle_to_board(bot, team, class, &[rolling], 900.0).is_none(),
        "infantry must not chase a fast-moving bot truck off-road"
    );
}

#[test]
fn driver_holds_position_when_awaiting_path_instead_of_driving_blind() {
    let truck = mk_vehicle(
        513,
        VehicleType::TransportTruck,
        EntityTeam::Allies,
        Vec3::ZERO,
        0.0,
        300,
    );
    let mut drv = VehicleDriverState::new();
    let out = step_vehicle_driver_with_context(
        &mut drv,
        &truck,
        1_000,
        50,
        Vec3::ZERO,
        Vec3::new(3_000.0, 0.0, 0.0),
        false,
        &[],
        Vec3::ZERO,
        false,
        VehicleDriveContext {
            awaiting_path: true,
            ..VehicleDriveContext::default()
        },
    );
    assert!(out.holding_position);
    assert_eq!(out.cmd.forward_move, 0);
    assert_eq!(out.cmd.up_move, -127);
}

#[test]
fn driver_brakes_for_upcoming_corner_and_reverses_for_rear_waypoint() {
    let mut truck = mk_vehicle(
        513,
        VehicleType::TransportTruck,
        EntityTeam::Allies,
        Vec3::ZERO,
        0.0,
        300,
    );
    // Approaching a sharp 90 deg turn at full cruise speed: anticipatory braking slows early.
    truck.move_state.velocity = Vec3::new(420.0, 0.0, 0.0);
    let mut drv = VehicleDriverState::new();
    let corner_out = step_vehicle_driver_with_context(
        &mut drv,
        &truck,
        1_000,
        50,
        Vec3::new(240.0, 0.0, 0.0),
        Vec3::new(240.0, 2_000.0, 0.0),
        false,
        &[],
        Vec3::ZERO,
        false,
        VehicleDriveContext {
            upcoming_corner: Some((140.0, 90.0)),
            ..VehicleDriveContext::default()
        },
    );
    assert!(
        corner_out.cmd.forward_move < 0,
        "driver should brake before entering a 90 deg corner at 420 u/s"
    );

    // Waypoint straight behind the truck at 500u (where `forward_arc_radius_to` is INFINITY):
    // must trigger a reverse turnaround rather than accelerating forward away from the waypoint.
    truck.move_state.velocity = Vec3::ZERO;
    let mut rear_drv = VehicleDriverState::new();
    let rear_out = step_vehicle_driver_with_context(
        &mut rear_drv,
        &truck,
        1_050,
        50,
        Vec3::new(-500.0, 10.0, 0.0),
        Vec3::new(-2_000.0, 0.0, 0.0),
        false,
        &[],
        Vec3::ZERO,
        false,
        VehicleDriveContext::default(),
    );
    assert!(rear_out.turning_around);
    assert!(rear_out.cmd.forward_move < 0);
}

#[test]
fn driver_commits_to_passing_a_trunk_before_returning_to_the_route() {
    let truck = mk_vehicle(
        513,
        VehicleType::TransportTruck,
        EntityTeam::Allies,
        Vec3::ZERO,
        0.0,
        300,
    );
    let mut driver = VehicleDriverState::new();
    let mut steer = |time, obstacle_turn| {
        step_vehicle_driver_with_context(
            &mut driver,
            &truck,
            time,
            50,
            Vec3::new(400.0, 120.0, 0.0),
            Vec3::new(3_000.0, 120.0, 0.0),
            false,
            &[],
            Vec3::ZERO,
            false,
            VehicleDriveContext {
                obstacle_turn,
                ..VehicleDriveContext::default()
            },
        )
        .cmd
        .right_move
    };
    assert!(steer(1_000, 1) > 0);
    assert!(steer(1_050, 0) > 0);
    for i in 2..7 {
        assert!(steer(1_000 + 50 * i, 0) > 0);
    }
    assert!(steer(1_350, 0) < 0);
}

#[test]
fn driver_escapes_water_with_inverted_reverse_steer_and_single_replan() {
    let mut truck = mk_vehicle(
        513,
        VehicleType::TransportTruck,
        EntityTeam::Allies,
        Vec3::ZERO,
        0.0,
        300,
    );
    truck.move_state.velocity = Vec3::new(-60.0, 0.0, 0.0);
    let mut drv = VehicleDriverState::new();
    let ctx = VehicleDriveContext {
        water_ahead: true,
        water_steer_away: -127,
        ..VehicleDriveContext::default()
    };
    let first = step_vehicle_driver_with_context(
        &mut drv,
        &truck,
        1_000,
        50,
        Vec3::new(500.0, 0.0, 0.0),
        Vec3::new(2_000.0, 0.0, 0.0),
        false,
        &[],
        Vec3::ZERO,
        false,
        ctx,
    );
    assert!(first.replan_requested);
    assert!(first.reversing_unstuck);
    assert_eq!(first.cmd.forward_move, -127);
    assert_eq!(
        first.cmd.right_move, 127,
        "wheeled reverse steering must invert away-from-water steer while rolling backward"
    );

    // Subsequent tick inside the escape window keeps reversing without spamming replans.
    let second = step_vehicle_driver_with_context(
        &mut drv,
        &truck,
        1_050,
        50,
        Vec3::new(500.0, 0.0, 0.0),
        Vec3::new(2_000.0, 0.0, 0.0),
        false,
        &[],
        Vec3::ZERO,
        false,
        ctx,
    );
    assert!(!second.replan_requested);
    assert!(second.reversing_unstuck);
}

#[test]
fn driver_holds_tank_standoff_across_brief_los_flicker() {
    let tank = mk_vehicle(
        512,
        VehicleType::Tank,
        EntityTeam::Axis,
        Vec3::ZERO,
        0.0,
        600,
    );
    let mut drv = VehicleDriverState::new();
    let goal = Vec3::new(700.0, 0.0, 0.0);
    let engage = step_vehicle_driver(
        &mut drv,
        &tank,
        1_000,
        50,
        goal,
        goal,
        true,
        &[],
        Vec3::ZERO,
        false,
    );
    assert!(engage.holding_position);

    // Brief 10 Hz perception flicker must not make the tank lurch forward out of standoff.
    let flicker = step_vehicle_driver(
        &mut drv,
        &tank,
        1_050,
        50,
        goal,
        goal,
        false,
        &[],
        Vec3::ZERO,
        false,
    );
    assert!(flicker.holding_position);
}

#[test]
fn vehicle_lookahead_and_corner_detects_sharp_turn_and_anchors_corner() {
    use etgold_bsp::NAV_AREA_ROAD_VEHICLE;

    use super::super::locomotion::BotLocomotionState;
    use super::super::path::{NavPath, NavWaypoint};

    let mut loco = BotLocomotionState::new();
    loco.set_path(NavPath {
        waypoints: vec![
            NavWaypoint {
                pos: Vec3::new(0.0, 0.0, 0.0),
                area_flags: NAV_AREA_ROAD_VEHICLE,
                poly: None,
                offmesh_link: None,
                is_offmesh_exit: false,
            },
            NavWaypoint {
                pos: Vec3::new(200.0, 0.0, 0.0),
                area_flags: NAV_AREA_ROAD_VEHICLE,
                poly: None,
                offmesh_link: None,
                is_offmesh_exit: false,
            },
            NavWaypoint {
                pos: Vec3::new(200.0, 600.0, 0.0),
                area_flags: NAV_AREA_ROAD_VEHICLE,
                poly: None,
                offmesh_link: None,
                is_offmesh_exit: false,
            },
        ],
        corridor: Vec::new(),
        total_cost: 800.0,
        partial: false,
        expansions: 2,
        nav_generation: 0,
    });

    let (target, corner) = loco
        .vehicle_lookahead_and_corner(Vec3::new(50.0, 0.0, 0.0), 300.0, 600.0)
        .expect("active path produces lookahead");
    assert!(
        (target - Vec3::new(200.0, 0.0, 0.0)).length() < 1e-3,
        "lookahead must anchor at a sharp 90 deg corner instead of cutting across the inner wall"
    );
    let (corner_dist, corner_deg) = corner.expect("sharp corner reported for anticipatory braking");
    assert!((corner_dist - 150.0).abs() < 1e-2);
    assert!((corner_deg - 90.0).abs() < 1e-2);
}

#[test]
fn vehicle_path_filter_enforces_climb_slope_limit() {
    use etgold_bsp::{NAV_AREA_WALKABLE, NavPoly, NavPolyRef, NavPolyVerts};

    use super::super::path::DynamicNavState;

    let truck = mk_vehicle(
        513,
        VehicleType::TransportTruck,
        EntityTeam::Allies,
        Vec3::ZERO,
        0.0,
        300,
    );
    let filter = vehicle_path_filter_for_spec(BotTeam::Allies, &truck.spec);
    let dynamic = DynamicNavState::new();
    let poly_ref = NavPolyRef::new(0, 0);

    let gentle = NavPoly {
        verts: NavPolyVerts::new(),
        mins: Vec3::ZERO,
        maxs: Vec3::ZERO,
        center: Vec3::ZERO,
        normal: Vec3::new(0.0, 0.0, 1.0),
        area_flags: NAV_AREA_WALKABLE,
        clearance_radius: 128.0,
        first_link: 0,
        link_count: 0,
    };
    let steep = NavPoly {
        normal: Vec3::new(0.64, 0.0, 0.77).normalize(), // ~40 deg > 30 deg Truck climb limit
        ..gentle.clone()
    };

    assert!(filter.allows_poly(&gentle, poly_ref, &dynamic));
    assert!(
        !filter.allows_poly(&steep, poly_ref, &dynamic),
        "truck path filter must reject slopes steeper than max_climb_deg"
    );
}
