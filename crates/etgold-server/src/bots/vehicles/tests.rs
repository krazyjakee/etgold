use etgold_physics::bg_classes::WP_MP40;

use super::*;

fn mk_vehicle(
    entity_num: i32,
    vehicle_type: VehicleType,
    team: EntityTeam,
    origin: Vec3,
    yaw_deg: f32,
    health: i32,
) -> BotVehicleSnapshot {
    let spec = vehicle_spec(vehicle_type);
    BotVehicleSnapshot {
        entity_num,
        vehicle_type,
        team,
        move_state: VehicleMoveState::spawn(vehicle_type, origin, yaw_deg, 1000),
        health,
        max_health: spec.max_health,
        seats: vec![None; spec.seats.len()],
        main_cannon_ready: true,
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
