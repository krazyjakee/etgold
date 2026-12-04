use etgold_net::{
    EntityState, PlayerState, PlayerVehicleSeat, UserCmd, VehicleNetState, WIRE_MAX_VEHICLE_SEATS,
    encode_entity_vehicle_seat, encode_player_vehicle_seat,
};
use etgold_physics::{
    ClipMap, IbspCollisionWorld, SeatRole, VehicleMoveInput, VehicleMoveState, VehicleType,
    VmoveConfig, vehicle_seat_world_transform, vmove,
};
use glam::Vec3;

use super::camera::{CHASE_CAM_BACK_DIST, CHASE_CAM_UP_OFFSET};
use super::predictor::seed_ground_contact;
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
    let mut resting = VehicleMoveState::spawn(VehicleType::Tank, Vec3::ZERO, 0.0, 0);
    seed_ground_contact(&mut resting, world, 512);
    assert!(resting.grounded);
    assert!(resting.ground_normal.z > 0.99);
    let mut hanging = VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(0.0, 0.0, 24.0), 0.0, 0);
    hanging.grounded = true;
    seed_ground_contact(&mut hanging, world, 512);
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
