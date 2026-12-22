use std::sync::Arc;

use etgold_net::{
    EntityState, PlayerState, PlayerVehicleSeat, UserCmd, VehicleNetState, WIRE_MAX_VEHICLE_SEATS,
    decode_entity_vehicle_def_id, encode_entity_vehicle_seat, encode_player_vehicle_seat,
    vehicle_def_id_to_wire_u8,
};
use etgold_physics::{
    ClipMap, DynamicVehicleSpec, IbspCollisionWorld, SeatRole, VehicleDefId, VehicleDefRegistry,
    VehicleMoveInput, VehicleMoveState, VehicleType, VmoveConfig, vehicle_seat_world_transform,
    vmove, vmove_with_spec,
};
use glam::Vec3;

use super::camera::{CHASE_CAM_BACK_DIST, CHASE_CAM_UP_OFFSET};
use super::predictor::seed_ground_contact_with_spec;
use super::*;
use crate::interp::InterpolatedEntity;

/// Flat ETGold World (`z = 0`) over `[-4096, 4096]^2` wrapped in an EGW-backed clip map.
fn flat_egw_clip() -> ClipMap {
    use etgold_bsp::{
        EGW_FORMAT_VERSION, EgwHeightfieldTile, EgwHeightfieldTileData, EgwManifest, EgwSunLight,
    };
    let res = 9_u32;
    let tile = EgwHeightfieldTile {
        origin_xy: [-4096.0, -4096.0],
        tile_size: 8192.0,
        resolution: res,
        min_z: 0.0,
        max_z: 256.0,
        height_path: "maps/flat/tile_0.ehf".to_owned(),
        splat_path: None,
        surface_flags: 0,
        material_layers: Vec::new(),
        layer_surface_flags: Vec::new(),
    };
    let data = EgwHeightfieldTileData {
        width: res,
        height: res,
        min_z: 0.0,
        max_z: 256.0,
        samples: vec![0; (res * res) as usize],
    };
    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "flat".to_owned(),
        world_mins: [-4096.0, -4096.0, -512.0],
        world_maxs: [4096.0, 4096.0, 2048.0],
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
    let world = etgold_physics::EgwCollisionWorld::from_manifest(
        &manifest,
        vec![etgold_physics::EgwHeightfieldData::new(tile, data)],
    );
    ClipMap::from_egw(std::sync::Arc::new(world))
}

fn tank_net(
    state: &VehicleMoveState,
    occupants: [Option<u8>; WIRE_MAX_VEHICLE_SEATS],
) -> VehicleNetState {
    VehicleNetState {
        entity_num: 512,
        vehicle_type_id: VehicleType::Tank.to_wire_u8(),
        team_num: 1,
        origin: state.origin,
        velocity: state.velocity,
        hull_angles: state.hull_angles,
        turret_yaw: state.turret_yaw,
        turret_pitch: state.turret_pitch,
        top_mg_yaw: state.top_mg_yaw,
        top_mg_pitch: state.top_mg_pitch,
        wheel_spin_deg: state.wheel_spin_deg,
        steer_angle_deg: state.steer_angle_deg,
        health: 600,
        max_health: 600,
        seat_count: 2,
        occupants,
        ..Default::default()
    }
}

fn seated_ps(command_time: i32, seat_index: u8) -> PlayerState {
    let mut ps = PlayerState {
        command_time,
        ..Default::default()
    };
    encode_player_vehicle_seat(
        &mut ps,
        Some(PlayerVehicleSeat {
            vehicle_entity_num: 512,
            seat_index,
        }),
    );
    ps
}

fn interp(state: EntityState) -> InterpolatedEntity {
    InterpolatedEntity {
        number: state.number,
        e_type: state.e_type,
        e_flags: state.e_flags,
        origin: state.pos.tr_base,
        angles: state.apos.tr_base,
        velocity: state.pos.tr_delta,
        inline_model_index: None,
        model_index: state.modelindex,
        weapon: state.weapon,
        client_num: state.client_num,
        team_num: state.team_num,
        teleported: false,
        state,
    }
}

#[test]
fn driver_prediction_replays_server_vmove_exactly_across_acks() {
    let clip = flat_egw_clip();
    let world = clip.egw_world().expect("egw world");
    let cfg = VmoveConfig::default();
    let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
    occupants[0] = Some(0);
    let start = VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(0.0, 0.0, 24.0), 0.0, 1000);
    let cmds: Vec<UserCmd> = (1..=150)
        .map(|i| UserCmd {
            server_time: 1000 + i * 8,
            forward_move: 127,
            right_move: if i > 75 { 64 } else { 0 },
            ..Default::default()
        })
        .collect();
    let server_step = |state: &mut VehicleMoveState, cmd: &UserCmd| {
        let input = VehicleMoveInput {
            server_time: cmd.server_time,
            forward_move: cmd.forward_move,
            right_move: cmd.right_move,
            up_move: cmd.up_move,
            driver_aim_angles: Vec3::ZERO,
            has_driver: true,
            top_gunner_aim_angles: None,
        };
        vmove(state, &input, world, 512, &cfg);
    };
    let mut server = start.clone();
    let mut acked = start.clone();
    for (i, cmd) in cmds.iter().enumerate() {
        server_step(&mut server, cmd);
        if i < 75 {
            server_step(&mut acked, cmd);
        }
    }
    assert!(server.origin.x > 20.0, "the tank drove forward");
    assert!(server.hull_angles.y != 0.0, "and turned");

    let mut predictor = ClientVehiclePredictor::new();
    // Snapshot before any command was acknowledged: replay all 150 commands.
    let es0 = tank_net(&start, occupants).to_entity_state(1000, 0);
    let seated = predictor
        .resolve_local_seat(&seated_ps(1000, 0), &[es0], &[], &cmds, &clip, 1320)
        .expect("seated");
    assert!(seated.predicted);
    assert_eq!(seated.role, SeatRole::DriverGunner);
    assert_eq!(seated.state.origin, server.origin);
    assert_eq!(seated.state.hull_angles, server.hull_angles);

    // The server acknowledges command 75: the new base replays the rest to the same state
    // and the reconciliation error against the earlier prediction is exactly zero.
    let ack_time = cmds[74].server_time;
    let es1 = tank_net(&acked, occupants).to_entity_state(ack_time, 0);
    let seated = predictor
        .resolve_local_seat(&seated_ps(ack_time, 0), &[es1], &[], &cmds, &clip, 1330)
        .expect("seated");
    assert_eq!(seated.state.origin, server.origin);
    assert_eq!(predictor.last_reconcile_error, 0.0);

    // Seat cameras: first person at the seat eye of the rendered (sprung) hull, chase camera
    // a full arm behind the smoothed pivot on open ground.
    let fp = local_vehicle_view(
        &seated,
        Vec3::ZERO,
        VehicleCameraMode::FirstPerson,
        &clip,
        1330,
        0.0,
    )
    .expect("fp");
    let visual = seated.visual_state(1330, 0.0);
    assert_eq!(
        fp.origin,
        vehicle_seat_world_transform(&visual, 0)
            .expect("pose")
            .eye_origin
    );
    let tp = local_vehicle_view(
        &seated,
        Vec3::ZERO,
        VehicleCameraMode::ThirdPerson,
        &clip,
        1330,
        0.0,
    )
    .expect("tp");
    let (chassis, suspension) = seated.presentation_at(1330, 0.0);
    let pivot = Vec3::new(
        chassis.origin.x,
        chassis.origin.y,
        seated.presentation.chase_pivot_z
            + CHASE_CAM_UP_OFFSET
            + suspension.heave * CHASE_CAM_SUSPENSION_FOLLOW,
    );
    assert!(((pivot - tp.origin).length() - CHASE_CAM_BACK_DIST).abs() < 1.0);

    // Leaving the vehicle drops the seat.
    assert!(
        predictor
            .resolve_local_seat(&PlayerState::default(), &[], &[], &cmds, &clip, 1340)
            .is_none()
    );
}

/// `count` 8 ms driver commands after `t = 1000` at throttle `forward_move`.
fn driver_cmds(count: i32, forward_move: i8) -> Vec<UserCmd> {
    (1..=count)
        .map(|i| UserCmd {
            server_time: 1000 + i * 8,
            forward_move,
            ..Default::default()
        })
        .collect()
}

/// A tank that idled for a second at the origin (chassis settled on its suspension),
/// stepped by the server-side `vmove` up to `t = 1000`.
fn settled_tank(clip: &ClipMap) -> VehicleMoveState {
    let world = clip.egw_world().expect("egw world");
    let mut state = VehicleMoveState::spawn(VehicleType::Tank, Vec3::ZERO, 0.0, 0);
    for i in 1..=125 {
        let input = VehicleMoveInput {
            server_time: i * 8,
            has_driver: true,
            ..Default::default()
        };
        vmove(&mut state, &input, world, 512, &VmoveConfig::default());
    }
    assert_eq!(state.command_time, 1000);
    state
}

#[test]
fn driver_presentation_blends_command_ticks_and_feeds_the_sprung_body() {
    let clip = flat_egw_clip();
    let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
    occupants[0] = Some(0);
    let start = settled_tank(&clip);
    let cmds = driver_cmds(40, 127);
    let es = tank_net(&start, occupants).to_entity_state(1000, 0);
    let mut predictor = ClientVehiclePredictor::new();
    let last = cmds.last().expect("cmds").server_time;
    let seated = predictor
        .resolve_local_seat(&seated_ps(1000, 0), &[es], &[], &cmds, &clip, last + 4)
        .expect("seated");
    let p = &seated.presentation;
    // The newest tick is the predicted state; the blend source is exactly one tick older.
    assert_eq!(p.to, seated.state);
    assert_eq!(p.to.command_time, last);
    assert_eq!(p.from.command_time, last - 8);
    assert!(p.to.origin.x > p.from.origin.x, "the tank drives forward");
    // Halfway through the tick the hull is drawn halfway between the two ticks.
    let (mid, _) = seated.presentation_at(last + 4, 0.0);
    assert!((mid.origin - (p.from.origin + p.to.origin) * 0.5).length() < 1e-3);
    assert_eq!(seated.presentation_at(last, 0.0).0.origin, p.from.origin);
    assert_eq!(seated.presentation_at(last + 8, 0.0).0.origin, p.to.origin);
    // Full throttle squats the cosmetic body nose-up, never touching the predicted state.
    assert!(p.suspension_to.pitch_deg < -0.2, "{:?}", p.suspension_to);
    assert!(seated.visual_state(last + 8, 0.0).hull_angles.x < seated.state.hull_angles.x);
}

#[test]
fn gunboat_helm_stays_outside_the_hull_even_with_old_seat_data_and_a_clipped_arm() {
    let clip = flat_egw_clip();
    let source =
        include_str!("../../../../maps/dublonisland/vehicles/gunboat_carrier.vehicle.toml");
    let eye = source
        .lines()
        .find(|line| line.starts_with("eye_offset = "))
        .unwrap();
    let old = source.replacen(eye, "eye_offset = [0.0, 0.0, 24.0]", 1);
    for definition in [source, old.as_str()] {
        let mut registry = VehicleDefRegistry::with_builtins();
        let id = registry.register_from_toml(definition).unwrap();
        let mut predictor = ClientVehiclePredictor::new();
        predictor.set_registry(Arc::new(registry));
        let mut boat = VehicleNetState {
            entity_num: 512,
            vehicle_type_id: vehicle_def_id_to_wire_u8(id.0).unwrap(),
            origin: Vec3::new(800.0, 300.0, 64.0),
            hull_angles: Vec3::new(0.0, 90.0, 0.0),
            health: 420,
            max_health: 420,
            seat_count: 6,
            ..Default::default()
        };
        boat.occupants[0] = Some(0);
        boat.occupants[1] = Some(1);
        let entities = [boat.to_entity_state(1000, 0)];
        let mut driver = predictor
            .resolve_local_seat(&seated_ps(1000, 0), &entities, &[], &[], &clip, 1000)
            .unwrap();
        for arm in [0.0, 0.25, 0.5, 1.0] {
            driver.presentation.chase_arm = arm;
            for pitch in [-35.0, 0.0, 35.0] {
                let view = local_vehicle_view(
                    &driver,
                    Vec3::new(pitch, 90.0, 0.0),
                    VehicleCameraMode::FirstPerson,
                    &clip,
                    1000,
                    0.5,
                )
                .unwrap();
                assert_eq!(view.mode, VehicleCameraMode::ThirdPerson);
                let delta = view.origin - driver.visual_state(1000, 0.5).origin;
                assert!(delta.z > 98.0 || delta.y.abs() > 168.0, "{delta:?}");
            }
        }
    }
}

#[test]
fn chase_camera_eases_pivot_pops_and_releases_the_arm_slowly() {
    let clip = flat_egw_clip();
    let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
    occupants[0] = Some(0);
    // Parked (idle commands) so the pivot target holds still between the two frames.
    let start = settled_tank(&clip);
    let cmds = driver_cmds(10, 0);
    let es = tank_net(&start, occupants).to_entity_state(1000, 0);
    let mut predictor = ClientVehiclePredictor::new();
    let last = cmds.last().expect("cmds").server_time;
    let ps = seated_ps(1000, 0);
    let first = predictor
        .resolve_local_seat(&ps, &[es], &[], &cmds, &clip, last)
        .expect("seated");
    let settled_z = first.presentation.chase_pivot_z;
    assert!(
        (first.presentation.chase_arm - 1.0).abs() < 1e-6,
        "open ground"
    );

    // A 16-unit height pop and an obstruction that just cleared: both ease, neither snaps.
    predictor.chase_pivot_z = Some(settled_z - 16.0);
    predictor.chase_arm = Some(0.2);
    let seated = predictor
        .resolve_local_seat(&ps, &[es], &[], &cmds, &clip, last + 8)
        .expect("seated");
    let p = &seated.presentation;
    let (chassis, suspension) = seated.presentation_at(last + 8, 0.0);
    let popped = settled_z - 16.0;
    let moved = p.chase_pivot_z - popped;
    assert!(
        moved > 0.01 && moved < 0.5 * (chassis.origin.z - popped),
        "{moved}"
    );
    assert!(p.chase_arm > 0.2 && p.chase_arm < 0.3, "{}", p.chase_arm);
    let tp = local_vehicle_view(
        &seated,
        Vec3::ZERO,
        VehicleCameraMode::ThirdPerson,
        &clip,
        last + 8,
        0.0,
    )
    .expect("tp");
    let pivot = Vec3::new(
        chassis.origin.x,
        chassis.origin.y,
        p.chase_pivot_z + CHASE_CAM_UP_OFFSET + suspension.heave * CHASE_CAM_SUSPENSION_FOLLOW,
    );
    let arm = (pivot - tp.origin).length();
    assert!(
        (arm - p.chase_arm * CHASE_CAM_BACK_DIST).abs() < 1.0,
        "{arm}"
    );
}

#[test]
fn ground_contact_seed_and_smoothstep_error_decay() {
    let clip = flat_egw_clip();
    let world = clip.egw_world().expect("egw world");
    let tank_spec = DynamicVehicleSpec::from_static(VehicleType::Tank.spec());
    let mut resting = VehicleMoveState::spawn(VehicleType::Tank, Vec3::ZERO, 0.0, 0);
    seed_ground_contact_with_spec(&mut resting, &tank_spec, world, 512);
    assert!(resting.grounded);
    assert!(resting.ground_normal.z > 0.99);
    let mut hanging = VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(0.0, 0.0, 24.0), 0.0, 0);
    hanging.grounded = true;
    seed_ground_contact_with_spec(&mut hanging, &tank_spec, world, 512);
    assert!(
        !hanging.grounded,
        "a hull 24 units up is falling, as on the server"
    );

    let mut predictor = ClientVehiclePredictor::new();
    predictor.error_offset = Vec3::new(10.0, 0.0, 0.0);
    predictor.last_error_time = 1000;
    assert_eq!(
        predictor.smoothed_error_offset(1000),
        Vec3::new(10.0, 0.0, 0.0)
    );
    // Smoothstep: no velocity kink at the start, half way at half the window, then zero.
    assert!(predictor.smoothed_error_offset(1010).x > 9.5);
    let half = predictor.smoothed_error_offset(1000 + VEHICLE_ERROR_DECAY_MS / 2);
    assert!((half.x - 5.0).abs() < 1e-3);
    assert_eq!(
        predictor.smoothed_error_offset(1000 + VEHICLE_ERROR_DECAY_MS),
        Vec3::ZERO
    );
}

#[test]
fn gunner_rides_the_velocity_smoothed_interpolated_hull() {
    let clip = flat_egw_clip();
    let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
    occupants[0] = Some(3);
    occupants[1] = Some(0);
    let mut predictor = ClientVehiclePredictor::new();
    let ps = seated_ps(1000, 1);
    let mut resolve = |x: f32, time: i32| {
        let mut state = VehicleMoveState::spawn(VehicleType::Tank, Vec3::ZERO, 0.0, 0);
        state.origin.x = x;
        state.velocity = Vec3::new(260.0, 0.0, 0.0);
        let es = tank_net(&state, occupants).to_entity_state(time, 0);
        predictor
            .resolve_local_seat(&ps, &[es], &[interp(es)], &[], &clip, time)
            .expect("seated")
    };
    resolve(0.0, 1000);
    let steady = resolve(2.08, 1008);
    assert!((steady.presentation.to.origin.x - 2.08).abs() < 1e-3);
    // An uneven snapshot step (6.0 instead of 4.16) is bled in, not copied.
    let uneven = resolve(6.0, 1016);
    assert!(!uneven.predicted);
    assert_eq!(uneven.role, SeatRole::Gunner);
    assert_eq!(
        uneven.state.origin.x, 6.0,
        "gameplay state stays authoritative"
    );
    let shown = uneven.presentation.to.origin.x;
    assert!(shown > 4.17 && shown < 5.0, "{shown}");
    assert_eq!(uneven.presentation.from, uneven.presentation.to);
}

#[test]
fn remote_crew_ride_the_interpolated_hull_and_hidden_seats_are_not_drawn() {
    let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
    occupants[0] = Some(3);
    occupants[1] = Some(4);
    let state = VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(100.0, 0.0, 10.0), 90.0, 0);
    let tank = interp(tank_net(&state, occupants).to_entity_state(0, 0));
    let crew = |client: i32, seat_index: u8| {
        let mut es = EntityState {
            number: client,
            e_type: 1,
            ..Default::default()
        };
        encode_entity_vehicle_seat(
            &mut es,
            Some(PlayerVehicleSeat {
                vehicle_entity_num: 512,
                seat_index,
            }),
        );
        interp(es)
    };
    let rendered = [tank.clone(), crew(3, 0), crew(4, 1)];
    // Tank driver sits inside the armoured hull.
    assert_eq!(seated_crew_pose(&rendered[1], &rendered), Some(None));
    // The exposed top gunner rides on the turret roof.
    let pose = seated_crew_pose(&rendered[2], &rendered)
        .flatten()
        .expect("gunner pose");
    assert!(pose.origin.z > state.origin.z + 60.0);
    // On-foot players are untouched.
    let walker = interp(EntityState {
        number: 5,
        e_type: 1,
        ..Default::default()
    });
    assert_eq!(seated_crew_pose(&walker, &rendered), None);
}

#[test]
fn vehicle_hud_uses_bound_player_when_hull_occupancy_is_pending() {
    let mut ps = seated_ps(1000, 1);
    ps.client_num = 75;
    let tank = VehicleNetState {
        entity_num: 512,
        health: 600,
        seat_count: 2,
        ..Default::default()
    };
    let hud = build_vehicle_hud(&ps, &[tank.to_entity_state(1000, 0)], 1000).expect("tank HUD");
    assert_eq!(hud.seats[0].occupant_client, None);
    assert!(!hud.seats[0].occupied);
    assert_eq!(hud.seats[1].occupant_client, Some(75));
    assert!(hud.seats[1].is_local_player);
}

#[test]
fn vehicle_hud_camera_and_seated_pose_work_for_tank_and_truck() {
    let mut occ = [None; WIRE_MAX_VEHICLE_SEATS];
    occ[0] = Some(0);
    occ[1] = Some(4);
    let tank_net = VehicleNetState {
        entity_num: 512,
        vehicle_type_id: VehicleType::Tank.to_wire_u8(),
        team_num: 1,
        origin: Vec3::new(-9000.0, 0.0, 24.0),
        hull_angles: Vec3::new(0.0, 45.0, 0.0),
        turret_yaw: 90.0,
        turret_pitch: -8.0,
        top_mg_yaw: 135.0,
        top_mg_pitch: -15.0,
        health: 450,
        max_health: 600,
        forward_speed: 160.0,
        seat_count: 2,
        occupants: occ,
        cannon_reload_byte: 128,
        top_mg_heat: 64,
        ..Default::default()
    };
    let tank_es = tank_net.to_entity_state(1000, 0);

    let mut ps = PlayerState::default();
    encode_player_vehicle_seat(
        &mut ps,
        Some(PlayerVehicleSeat {
            vehicle_entity_num: 512,
            seat_index: 1,
        }),
    );
    let hud = build_vehicle_hud(&ps, &[tank_es], 1000).expect("tank hud");
    assert_eq!(hud.display_name, "Battle Tank");
    assert_eq!(hud.local_seat_role, SeatRole::Gunner);
    assert_eq!(hud.seats.len(), 2);
    assert!(hud.seats[0].occupied);
    assert_eq!(hud.seats[0].occupant_client, Some(0));
    assert!(hud.seats[1].is_local_player);
    assert!(hud.has_main_cannon && !hud.cannon_ready);
    assert!(hud.has_top_mg && hud.top_mg_heat_fraction > 0.2);

    // Remote top gunner entity derives its world seat pose cleanly from the tank.
    let mut remote_es = EntityState {
        number: 4,
        e_type: 1,
        ..Default::default()
    };
    encode_entity_vehicle_seat(
        &mut remote_es,
        Some(PlayerVehicleSeat {
            vehicle_entity_num: 512,
            seat_index: 1,
        }),
    );
    let pose = resolve_seated_entity_pose(&remote_es, &[tank_es]).expect("seat pose");
    assert!(pose.origin.z > tank_net.origin.z + 60.0);

    // Both first-person and third-person cameras return finite Z-up poses.
    let world = IbspCollisionWorld::empty();
    let mv = net_state_to_vehicle_move(&tank_net, 1000).expect("move state");
    let fp = compute_vehicle_camera(
        &mv,
        1,
        Vec3::ZERO,
        VehicleCameraMode::FirstPerson,
        Some(&world),
        512,
    )
    .expect("fp cam");
    let tp = compute_vehicle_camera(
        &mv,
        0,
        Vec3::ZERO,
        VehicleCameraMode::ThirdPerson,
        Some(&world),
        512,
    )
    .expect("tp cam");
    assert!(fp.origin.is_finite() && tp.origin.is_finite());
    assert!(tp.origin.distance(mv.origin) > 100.0);
}

#[test]
fn driver_prediction_cache_skips_unchanged_cmds_and_invalidates_cleanly() {
    let clip = flat_egw_clip();
    let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
    occupants[0] = Some(0);
    let start = settled_tank(&clip);
    let es = tank_net(&start, occupants).to_entity_state(1000, 0);
    let mut cmds: Vec<UserCmd> = (1..=16)
        .map(|i| UserCmd {
            server_time: 1000 + i * 8,
            forward_move: 127,
            right_move: if i > 6 { 48 } else { 0 },
            ..Default::default()
        })
        .collect();
    let ps = seated_ps(1000, 0);

    let mut predictor = ClientVehiclePredictor::new();
    let first = predictor
        .resolve_local_seat_with_snap_time(&ps, &[es], &[], &cmds[..10], &clip, 1080, Some(1000))
        .expect("first pass");
    assert_eq!(predictor.last_vmove_steps, 10);

    // Repeated render frame with unchanged snapshot and commands: full cache hit (0 vmove).
    let cached = predictor
        .resolve_local_seat_with_snap_time(&ps, &[es], &[], &cmds[..10], &clip, 1084, Some(1000))
        .expect("cached pass");
    assert_eq!(predictor.last_vmove_steps, 0);
    assert_eq!(cached.state, first.state);
    assert_eq!(cached.presentation.from, first.presentation.from);

    // Appending 3 new commands replays only those 3 and stays bit-identical to full replay.
    let inc = predictor
        .resolve_local_seat_with_snap_time(&ps, &[es], &[], &cmds[..13], &clip, 1104, Some(1000))
        .expect("incremental pass");
    assert_eq!(predictor.last_vmove_steps, 3);
    let mut fresh = ClientVehiclePredictor::new();
    let ref_inc = fresh
        .resolve_local_seat_with_snap_time(&ps, &[es], &[], &cmds[..13], &clip, 1104, Some(1000))
        .expect("fresh incremental");
    assert_eq!(inc.state, ref_inc.state);
    assert_eq!(inc.presentation.from, ref_inc.presentation.from);

    // New snapshot server time invalidates the base key and forces a full replay.
    let resnapped = predictor
        .resolve_local_seat_with_snap_time(&ps, &[es], &[], &cmds[..13], &clip, 1108, Some(1050))
        .expect("new snapshot");
    assert_eq!(predictor.last_vmove_steps, 13);
    assert_eq!(resnapped.state, ref_inc.state);

    // Modifying command 5 keeps steps 0..5 cached and replays only steps 5..13 (8 commands).
    cmds[5].right_move = -64;
    let diverged = predictor
        .resolve_local_seat_with_snap_time(&ps, &[es], &[], &cmds[..13], &clip, 1112, Some(1050))
        .expect("diverged");
    assert_eq!(predictor.last_vmove_steps, 8);
    let mut fresh_div = ClientVehiclePredictor::new();
    let ref_div = fresh_div
        .resolve_local_seat_with_snap_time(&ps, &[es], &[], &cmds[..13], &clip, 1112, Some(1050))
        .expect("fresh diverged");
    assert_eq!(diverged.state, ref_div.state);

    // Switching to a non-driver seat clears the driver replay cache; returning replays all.
    let gunner = predictor
        .resolve_local_seat_with_snap_time(
            &seated_ps(1000, 1),
            &[es],
            &[interp(es)],
            &cmds[..13],
            &clip,
            1116,
            Some(1050),
        )
        .expect("gunner");
    assert!(!gunner.predicted);
    assert_eq!(predictor.last_vmove_steps, 0);
    let back = predictor
        .resolve_local_seat_with_snap_time(&ps, &[es], &[], &cmds[..13], &clip, 1120, Some(1050))
        .expect("driver again");
    assert_eq!(predictor.last_vmove_steps, 13);
    assert_eq!(back.state, ref_div.state);
}

#[test]
fn chase_arm_trace_is_reused_between_presentation_and_local_view() {
    let clip = flat_egw_clip();
    let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
    occupants[0] = Some(0);
    let start = settled_tank(&clip);
    let cmds = driver_cmds(4, 0);
    let es = tank_net(&start, occupants).to_entity_state(1000, 0);
    let ps = seated_ps(1000, 0);
    let last = cmds.last().expect("cmds").server_time;

    let mut predictor = ClientVehiclePredictor::new();
    let mut seated = predictor
        .resolve_local_seat(&ps, &[es], &[], &cmds, &clip, last)
        .expect("seated");
    let trace = seated
        .presentation
        .chase_arm_trace
        .as_mut()
        .expect("presentation caches chase-arm trace");
    trace.fraction = 0.42;
    seated.presentation.chase_arm = 1.0;

    // Matching pose, angles, and clipmap reuse the cached fraction instead of re-tracing.
    let tp = local_vehicle_view(
        &seated,
        Vec3::ZERO,
        VehicleCameraMode::ThirdPerson,
        &clip,
        last,
        0.0,
    )
    .expect("tp cached");
    let (chassis, suspension) = seated.presentation_at(last, 0.0);
    let pivot = Vec3::new(
        chassis.origin.x,
        chassis.origin.y,
        seated.presentation.chase_pivot_z
            + CHASE_CAM_UP_OFFSET
            + suspension.heave * CHASE_CAM_SUSPENSION_FOLLOW,
    );
    let arm = (pivot - tp.origin).length();
    assert!((arm - 0.42 * CHASE_CAM_BACK_DIST).abs() < 1e-2, "{arm}");

    // Turning the view outside the cache cone misses and traces open ground (`1.0`).
    let rotated = local_vehicle_view(
        &seated,
        Vec3::new(0.0, 30.0, 0.0),
        VehicleCameraMode::ThirdPerson,
        &clip,
        last,
        0.0,
    )
    .expect("tp rotated");
    let arm_rot = (pivot - rotated.origin).length();
    assert!((arm_rot - CHASE_CAM_BACK_DIST).abs() < 1e-2, "{arm_rot}");
}

#[test]
fn sorted_and_unsorted_entity_lookups_find_vehicles() {
    let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
    occupants[0] = Some(3);
    occupants[1] = Some(4);
    let state = VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(100.0, 0.0, 10.0), 90.0, 0);
    let tank_es = tank_net(&state, occupants).to_entity_state(1000, 0);
    let filler = |number: i32| EntityState {
        number,
        ..Default::default()
    };
    let mut crew_es = EntityState {
        number: 4,
        e_type: 1,
        ..Default::default()
    };
    encode_entity_vehicle_seat(
        &mut crew_es,
        Some(PlayerVehicleSeat {
            vehicle_entity_num: 512,
            seat_index: 1,
        }),
    );
    let sorted = [filler(10), filler(200), tank_es, filler(800)];
    let unsorted = [filler(800), tank_es, filler(10)];
    let ps = seated_ps(1000, 1);

    for entities in [sorted.as_slice(), unsorted.as_slice()] {
        let hud = build_vehicle_hud(&ps, entities, 1000).expect("hud");
        assert_eq!(hud.vehicle_entity_num, 512);
        let pose = resolve_seated_entity_pose(&crew_es, entities).expect("pose");
        assert!(pose.origin.z > state.origin.z + 60.0);
    }
    let sorted_rendered = [
        interp(filler(10)),
        interp(filler(200)),
        interp(tank_es),
        interp(filler(800)),
    ];
    let pose = seated_crew_pose(&interp(crew_es), &sorted_rendered)
        .flatten()
        .expect("sorted crew pose");
    assert!(pose.origin.z > state.origin.z + 60.0);
}

const TEST_JEEP_TOML: &str = r#"
schema_version = 1
name = "willys_jeep"
display_name = "Willys Jeep"
class = "wheeled"

[hull]
mins = [-76.0, -34.0, 0.0]
maxs = [76.0, 34.0, 62.0]
mass_kg = 1150.0
ground_clearance = 14.0
deck_height = 56.0
superstructure_half_length = 0.0

[handling]
max_forward_speed = 520.0
max_reverse_speed = 160.0
acceleration = 360.0
brake_decel = 480.0
rolling_drag = 1.15
lateral_grip = 9.5
turn_rate_deg_per_sec = 92.0
max_steer_angle_deg = 36.0
wheel_radius = 15.0
step_height = 20.0
max_climb_deg = 34.0

[suspension]
probes = [
    [52.0, 26.0],
    [52.0, -26.0],
    [-52.0, 26.0],
    [-52.0, -26.0],
]
sag = 6.0
travel = 10.0
droop = 10.0
damping = 0.4
tilt_rate = 12.0
body_pitch_per_g = 5.0
body_roll_per_g = 4.5

[health]
max_health = 180
default_respawn_ms = 20000

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [6.0, 14.0, 28.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = false
pitch_min_deg = -35.0
pitch_max_deg = 35.0
exit_local_offset = [12.0, 66.0, 0.0]

[[seats]]
label = "Passenger"
role = "passenger"
attach_tag = "tag_seat_pass_1"
local_offset = [6.0, -14.0, 28.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = true
pitch_min_deg = -75.0
pitch_max_deg = 65.0
exit_local_offset = [12.0, -66.0, 0.0]

[[seats]]
label = "Rear MG"
role = "gunner"
attach_tag = "tag_seat_top_mg"
local_offset = [-36.0, 0.0, 38.0]
eye_offset = [0.0, 0.0, 26.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = false
weapon_slot = "top_mg"
pitch_min_deg = -50.0
pitch_max_deg = 20.0
exit_local_offset = [-96.0, 0.0, 0.0]

[weapons.top_mg]
weapon_ref = "browning"
pivot_offset = [-32.0, 0.0, 56.0]
muzzle_tag = "tag_muzzle_top_mg"
fire_interval_ms = 90
damage = 18
heat_per_shot = 10
cool_per_sec = 70.0
slew_deg_per_sec = 210.0

[render]
model_lod0 = "models/vehicles/willys_jeep_lod0.glb"
model_lod1 = "models/vehicles/willys_jeep_lod1.glb"
damaged_model = "models/vehicles/willys_jeep_wreck.glb"
hull_node = "jeep_hull"
top_mg_node = "jeep_pedestal_mg"
wheel_nodes = ["jeep_wheel_fl", "jeep_wheel_fr", "jeep_wheel_rl", "jeep_wheel_rr"]
steerable_wheel_nodes = ["jeep_wheel_fl", "jeep_wheel_fr"]
"#;

#[test]
fn custom_jeep_definition_predicts_with_vmove_with_spec_and_populates_hud_and_seats() {
    let mut reg = VehicleDefRegistry::with_builtins();
    let jeep_id = reg
        .register_from_toml(TEST_JEEP_TOML)
        .expect("register jeep");
    assert_eq!(jeep_id, VehicleDefId(2));
    let spec = reg.get_spec(jeep_id).expect("jeep spec").clone();
    let reg_arc = Arc::new(reg);

    let clip = flat_egw_clip();
    let world = clip.egw_world().expect("egw world");
    let cfg = VmoveConfig::default();

    let mut start =
        VehicleMoveState::spawn(fallback_vehicle_type_for_spec(&spec), Vec3::ZERO, 0.0, 1000);
    let cmds: Vec<UserCmd> = (1..=120)
        .map(|i| UserCmd {
            server_time: 1000 + i * 8,
            forward_move: 127,
            right_move: if i > 60 { 48 } else { 0 },
            ..Default::default()
        })
        .collect();
    let mut server = start.clone();
    for cmd in &cmds {
        let input = VehicleMoveInput {
            server_time: cmd.server_time,
            forward_move: cmd.forward_move,
            right_move: cmd.right_move,
            up_move: cmd.up_move,
            driver_aim_angles: Vec3::ZERO,
            has_driver: true,
            top_gunner_aim_angles: None,
        };
        vmove_with_spec(&mut server, &input, &spec, world, 512, &cfg);
    }
    assert!(server.origin.x > 60.0, "jeep drove forward");

    // Encode the jeep with wire vehicle_type_id = 3 (def_id 2 -> modelindex 3).
    let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
    occupants[0] = Some(0);
    occupants[2] = Some(5);
    start.command_time = 1000;
    let jeep_net = VehicleNetState {
        entity_num: 512,
        vehicle_type_id: vehicle_def_id_to_wire_u8(jeep_id.0).expect("wire u8"),
        team_num: 2,
        origin: start.origin,
        velocity: start.velocity,
        hull_angles: start.hull_angles,
        health: 150,
        max_health: 180,
        forward_speed: 200.0,
        seat_count: 3,
        occupants,
        top_mg_heat: 80,
        ..Default::default()
    };
    let jeep_es = jeep_net.to_entity_state(1000, 0);
    assert_eq!(decode_entity_vehicle_def_id(&jeep_es), Some(2));

    let mut predictor = ClientVehiclePredictor::new();
    predictor.set_registry(Arc::clone(&reg_arc));
    let seated = predictor
        .resolve_local_seat(&seated_ps(1000, 0), &[jeep_es], &[], &cmds, &clip, 1960)
        .expect("custom jeep driver seated");
    assert!(seated.predicted);
    assert_eq!(seated.def_id, jeep_id);
    assert_eq!(seated.role, SeatRole::Driver);
    assert_eq!(seated.state.origin, server.origin);
    assert_eq!(seated.state.hull_angles, server.hull_angles);

    // A right turn from zero crosses the yaw seam. Keep a live look offset
    // through the whole rendered tick, including the chase arm's midpoint.
    let (aim, _) = predictor.last_predicted_view().unwrap();
    assert!(aim.y < -1.0);
    for time in [1960, 1964, 1968] {
        let view = local_vehicle_view(
            &seated,
            aim + Vec3::Y * 15.0,
            VehicleCameraMode::ThirdPerson,
            &clip,
            time,
            0.0,
        )
        .unwrap();
        let hull = seated.presentation_at(time, 0.0).0;
        let offset = etgold_physics::shortest_deg_delta(hull.hull_angles.y, view.angles_deg.y);
        assert!((offset - 15.0).abs() < 0.01, "{time}: {offset}");
    }

    // First-person camera uses the custom jeep driver seat offset (`local + eye z = 52`).
    let fp = local_vehicle_view(
        &seated,
        Vec3::ZERO,
        VehicleCameraMode::FirstPerson,
        &clip,
        1960,
        0.0,
    )
    .expect("jeep fp view");
    assert!(fp.origin.is_finite());

    // HUD reflects custom display name, 3 seats, no main cannon, and top MG weapon.
    let hud = build_vehicle_hud_with_registry(&seated_ps(1000, 2), &[jeep_es], 1000, &reg_arc)
        .expect("jeep hud");
    assert_eq!(hud.def_id, jeep_id);
    assert_eq!(hud.def_name, "willys_jeep");
    assert_eq!(hud.display_name, "Willys Jeep");
    assert_eq!(hud.seats.len(), 3);
    assert_eq!(hud.seats[2].label, "Rear MG");
    assert_eq!(hud.seats[2].weapon_slot.as_deref(), Some("top_mg"));
    assert!(!hud.has_main_cannon);
    assert!(hud.has_top_mg);
    assert_eq!(hud.local_seat_role, SeatRole::Gunner);

    // Remote passenger seat pose resolves using the custom spec.
    let mut passenger_es = EntityState {
        number: 5,
        e_type: 1,
        ..Default::default()
    };
    encode_entity_vehicle_seat(
        &mut passenger_es,
        Some(PlayerVehicleSeat {
            vehicle_entity_num: 512,
            seat_index: 1,
        }),
    );
    let pose = resolve_seated_entity_pose_with_registry(&passenger_es, &[jeep_es], &reg_arc)
        .expect("jeep passenger pose");
    assert!((pose.origin.y - (-14.0)).abs() < 1e-3, "{pose:?}");
}

#[test]
fn seat_can_aim_follows_seat_weapons_not_vehicle_names() {
    use super::predictor::seat_can_aim;
    let reg = builtin_vehicle_registry();
    let (_, tank) = reg.get_spec_by_name("tank").expect("tank");
    assert!(seat_can_aim(tank, 0), "tank driver aims the main cannon");
    assert!(seat_can_aim(tank, 1), "tank top MG gunner aims");
    let (_, truck) = reg.get_spec_by_name("transport_truck").expect("truck");
    assert!(!seat_can_aim(truck, 0), "truck driver has nothing to fire");
    for (idx, seat) in truck.seats.iter().enumerate().skip(1) {
        let idx = u8::try_from(idx).expect("seat index");
        assert_eq!(seat_can_aim(truck, idx), seat.can_fire_personal_weapon);
    }
    assert!(!seat_can_aim(truck, 200), "missing seat");

    let mut custom = truck.clone();
    custom.seats[1].can_fire_personal_weapon = false;
    assert!(!seat_can_aim(&custom, 1), "enclosed passenger");
    custom.seats[1].weapon_slot = Some("top_mg".to_owned());
    assert!(seat_can_aim(&custom, 1), "passenger with mounted weapon");
    custom.seats[1].can_fire_personal_weapon = true;
    assert!(!custom.seats[1].uses_personal_weapon());
    custom.seats[1].role = SeatRole::Gunner;
    assert!(seat_can_aim(&custom, 1), "mounted weapon slot");
}

#[test]
fn amphibious_and_boat_drivers_stay_in_chase_view_without_an_optic_toggle() {
    let clip = flat_egw_clip();
    for text in [
        include_str!("../../../../maps/dublonisland/vehicles/amtrac_lvt.vehicle.toml"),
        include_str!("../../../../maps/dublonisland/vehicles/gunboat_carrier.vehicle.toml"),
        include_str!("../../../../maps/dublonisland/vehicles/troop_launch.vehicle.toml"),
        include_str!("../../../../maps/dublonisland/vehicles/motor_dinghy.vehicle.toml"),
    ] {
        let mut registry = VehicleDefRegistry::with_builtins();
        let id = registry.register_from_toml(text).unwrap();
        let spec = registry.get_spec(id).unwrap();
        assert!(spec.allows_driver_chase_camera());
        let mut state =
            VehicleMoveState::spawn(fallback_vehicle_type_for_spec(spec), Vec3::ZERO, 0.0, 0);
        state.hull_angles.x = 20.0;
        let (_, top) = etgold_physics::vehicle_world_bounds_with_spec(&state, spec);
        let mut seated = LocalSeatedVehicle {
            vehicle_entity_num: 512,
            def_id: id,
            spec: Arc::new(spec.clone()),
            seat_index: 0,
            role: spec.seats[0].role,
            presentation: VehiclePresentation::still(&state),
            state,
            predicted: true,
        };
        for optic in [false, true] {
            assert_eq!(
                seated.camera_mode(false, optic),
                VehicleCameraMode::ThirdPerson
            );
        }
        let net = VehicleNetState {
            entity_num: 512,
            vehicle_type_id: vehicle_def_id_to_wire_u8(id.0).unwrap(),
            ..Default::default()
        };
        let entities = [net.to_entity_state(1000, 0)];
        let hud = build_vehicle_hud_with_registry(&seated_ps(1000, 0), &entities, 1000, &registry)
            .unwrap();
        assert!(!hud.allows_chase_camera, "no key hint for a fixed camera");

        // Cresting a slope with a lagging pivot, looking up as a wall pulls the arm in.
        seated.presentation.chase_pivot_z = -120.0;
        for arm in [0.0, 0.2] {
            seated.presentation.chase_arm = arm;
            let view = local_vehicle_view(
                &seated,
                Vec3::new(-30.0, 0.0, 0.0),
                VehicleCameraMode::FirstPerson,
                &clip,
                0,
                0.0,
            )
            .unwrap();
            assert_eq!(view.mode, VehicleCameraMode::ThirdPerson);
            assert!(view.origin.z > top.z, "{}", spec.name);
        }

        seated.seat_index = 1;
        seated.role = spec.seats[1].role;
        assert_eq!(
            seated.camera_mode(false, false),
            VehicleCameraMode::FirstPerson
        );
    }
}

#[test]
fn wheeled_vehicles_stay_first_person_while_tank_drivers_allow_chase_camera() {
    let reg = builtin_vehicle_registry();
    let (tank_id, tank_spec) = reg.get_spec_by_name("tank").expect("tank");
    let (truck_id, truck_spec) = reg.get_spec_by_name("transport_truck").expect("truck");
    assert!(tank_spec.allows_driver_chase_camera());
    assert!(!truck_spec.allows_driver_chase_camera());

    let make_seated = |def_id: VehicleDefId, spec: &DynamicVehicleSpec, seat_index: u8| {
        let state = VehicleMoveState::spawn(VehicleType::Tank, Vec3::ZERO, 0.0, 0);
        LocalSeatedVehicle {
            vehicle_entity_num: 512,
            def_id,
            spec: Arc::new(spec.clone()),
            seat_index,
            role: spec.seats[usize::from(seat_index)].role,
            presentation: VehiclePresentation::still(&state),
            state,
            predicted: true,
        }
    };

    let tank_driver = make_seated(tank_id, tank_spec, 0);
    assert!(tank_driver.allows_chase_camera());
    assert_eq!(
        tank_driver.camera_mode(false, false),
        VehicleCameraMode::ThirdPerson
    );
    assert_eq!(
        tank_driver.camera_mode(false, true),
        VehicleCameraMode::FirstPerson
    );

    let tank_gunner = make_seated(tank_id, tank_spec, 1);
    assert!(!tank_gunner.allows_chase_camera());
    assert_eq!(
        tank_gunner.camera_mode(false, false),
        VehicleCameraMode::FirstPerson
    );

    let truck_driver = make_seated(truck_id, truck_spec, 0);
    assert!(!truck_driver.allows_chase_camera());
    assert_eq!(
        truck_driver.camera_mode(false, false),
        VehicleCameraMode::FirstPerson
    );
    assert_eq!(
        truck_driver.camera_mode(false, true),
        VehicleCameraMode::FirstPerson
    );
    assert_eq!(
        truck_driver.camera_mode(true, false),
        VehicleCameraMode::ThirdPerson
    );

    let mut enclosed = truck_spec.clone();
    enclosed.seats[0].exposed = false;
    let cab_driver = make_seated(truck_id, &enclosed, 0);
    assert_eq!(
        cab_driver.camera_mode(false, true),
        VehicleCameraMode::ThirdPerson
    );
    assert!(!enclosed.can_toggle_driver_camera());

    // HUD reports chase toggle availability accurately per vehicle/seat.
    let tank_net = VehicleNetState {
        entity_num: 512,
        vehicle_type_id: vehicle_def_id_to_wire_u8(tank_id.0).expect("tank wire u8"),
        health: tank_spec.max_health,
        max_health: tank_spec.max_health,
        ..Default::default()
    };
    let tank_es = tank_net.to_entity_state(1000, 0);
    let tank_hud = build_vehicle_hud_with_registry(&seated_ps(1000, 0), &[tank_es], 1000, reg)
        .expect("tank hud");
    assert!(tank_hud.allows_chase_camera);

    let truck_net = VehicleNetState {
        entity_num: 512,
        vehicle_type_id: vehicle_def_id_to_wire_u8(truck_id.0).expect("truck wire u8"),
        health: truck_spec.max_health,
        max_health: truck_spec.max_health,
        ..Default::default()
    };
    let truck_es = truck_net.to_entity_state(1000, 0);
    let truck_hud = build_vehicle_hud_with_registry(&seated_ps(1000, 0), &[truck_es], 1000, reg)
        .expect("truck hud");
    assert!(!truck_hud.allows_chase_camera);
}
