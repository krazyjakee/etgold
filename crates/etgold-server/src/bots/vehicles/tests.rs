use etgold_physics::bg_classes::WP_MP40;
use etgold_physics::{VehicleDefRegistry, VehicleDefinition};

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
        &[Vec3::new(-180.0, 40.0, 18.0)],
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
