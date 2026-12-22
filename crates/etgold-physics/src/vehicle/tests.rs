use etgold_bsp::{
    EGW_FORMAT_VERSION, EgwBrushPlane, EgwCollisionBrush, EgwHeightfieldTile,
    EgwHeightfieldTileData, EgwManifest, EgwSunLight,
};

use super::*;
use crate::collision_world::LinkedEntity;
use crate::contents::{CONTENTS_SOLID, CONTENTS_WATER, ENTITYNUM_NONE, MASK_PLAYERSOLID};
use crate::egw_collision::{EgwCollisionWorld, EgwHeightfieldData};
use crate::wet_move::{STAND_MAXS, STAND_MINS};

/// Single-tile EGW world over `[-4096, 4096]²` built from `tile` / `data`.
fn egw_world(tile: EgwHeightfieldTile, data: EgwHeightfieldTileData) -> EgwCollisionWorld {
    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "vehicle_test".to_owned(),
        world_mins: [-4096.0, -4096.0, tile.min_z],
        world_maxs: [4096.0, 4096.0, tile.max_z + 1024.0],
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

fn flat_egw_world() -> EgwCollisionWorld {
    let res = 17u32;
    let tile = EgwHeightfieldTile {
        origin_xy: [-4096.0, -4096.0],
        tile_size: 8192.0,
        resolution: res,
        min_z: -64.0,
        max_z: 64.0,
        height_path: "maps/test/tile_0.ehf".to_owned(),
        splat_path: None,
        surface_flags: 0,
        material_layers: Vec::new(),
        layer_surface_flags: Vec::new(),
    };
    let mid = u16::MAX / 2;
    let data = EgwHeightfieldTileData {
        width: res,
        height: res,
        min_z: -64.0,
        max_z: 64.0,
        samples: vec![mid; (res * res) as usize],
    };
    egw_world(tile, data)
}

/// 32-unit-grid heightfield world sampled from `height(x, y)`.
fn heightfield_world(height: impl Fn(f32, f32) -> f32) -> EgwCollisionWorld {
    let res = 257u32;
    let (min_z, max_z) = (-512.0f32, 1024.0f32);
    let tile = EgwHeightfieldTile {
        origin_xy: [-4096.0, -4096.0],
        tile_size: 8192.0,
        resolution: res,
        min_z,
        max_z,
        height_path: "maps/test/hills.ehf".to_owned(),
        splat_path: None,
        surface_flags: 0,
        material_layers: Vec::new(),
        layer_surface_flags: Vec::new(),
    };
    let cell = 8192.0 / (res - 1) as f32;
    let mut samples = Vec::with_capacity((res * res) as usize);
    for gy in 0..res {
        for gx in 0..res {
            let x = -4096.0 + gx as f32 * cell;
            let y = -4096.0 + gy as f32 * cell;
            let z = height(x, y).clamp(min_z, max_z);
            let t = (z - min_z) / (max_z - min_z);
            samples.push((t * f32::from(u16::MAX)).round() as u16);
        }
    }
    let data = EgwHeightfieldTileData {
        width: res,
        height: res,
        min_z,
        max_z,
        samples,
    };
    egw_world(tile, data)
}

/// Gentle ~20 degree rolling hills along `x` with a slight cross slope.
fn rolling_hills(x: f32, y: f32) -> f32 {
    90.0 * (x / 250.0).sin() + 24.0 * (y / 400.0).cos()
}

/// Step `state` for `ms` milliseconds of 16 ms driver commands.
fn drive(
    state: &mut VehicleMoveState,
    world: &dyn CollisionWorld,
    ms: i32,
    forward_move: i8,
    right_move: i8,
    mut each: impl FnMut(&VehicleMoveState),
) {
    let cfg = VmoveConfig::default();
    let end = state.command_time + ms;
    let mut time = state.command_time;
    while time < end {
        time = (time + 16).min(end);
        let input = VehicleMoveInput {
            server_time: time,
            forward_move,
            right_move,
            up_move: 0,
            driver_aim_angles: Vec3::ZERO,
            has_driver: true,
            top_gunner_aim_angles: None,
        };
        vmove(state, &input, world, 500, &cfg);
        each(state);
    }
}

#[test]
fn steering_eases_into_a_turn_and_returns_to_center_after_release() {
    let world = flat_egw_world();
    let mut tank = VehicleMoveState::spawn(VehicleType::Tank, Vec3::Z * 8.0, 0.0, 0);
    drive(&mut tank, &world, 500, 0, 0, |_| {});
    let start = tank.hull_angles.y;
    drive(&mut tank, &world, 16, 0, 127, |_| {});
    let first = shortest_deg_delta(start, tank.hull_angles.y);
    drive(&mut tank, &world, 200, 0, 127, |_| {});
    let turning = tank.hull_angles.y;
    drive(&mut tank, &world, 16, 0, 127, |_| {});
    let full = shortest_deg_delta(turning, tank.hull_angles.y);
    assert!(full < first && first < 0.0);

    let release = tank.hull_angles.y;
    drive(&mut tank, &world, 16, 0, 0, |_| {});
    let coast = shortest_deg_delta(release, tank.hull_angles.y);
    assert!(full < coast && coast < 0.0);
    drive(&mut tank, &world, 200, 0, 0, |_| {});
    assert_eq!(tank.steer_angle_deg, 0.0);
    let stopped = tank.hull_angles.y;
    drive(&mut tank, &world, 32, 0, 0, |_| {});
    assert_eq!(tank.hull_angles.y, stopped);
}

#[test]
fn tank_pivots_in_place_drives_forward_and_slews_both_weapons() {
    let world = flat_egw_world();
    let cfg = VmoveConfig::default();
    let mut tank = VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(0.0, 0.0, 8.0), 0.0, 0);

    // Pivot right in place while aiming main turret to +90 deg and top MG to -45 deg.
    for step in 1..=25 {
        let input = VehicleMoveInput {
            server_time: step * 16,
            forward_move: 0,
            right_move: 127,
            up_move: 0,
            driver_aim_angles: Vec3::new(-12.0, 90.0, 0.0),
            has_driver: true,
            top_gunner_aim_angles: Some(Vec3::new(-30.0, 315.0, 0.0)),
        };
        vmove(&mut tank, &input, &world, 500, &cfg);
    }

    assert!(tank.grounded);
    // Tracked vehicle must turn even with zero forward throttle.
    assert!(shortest_deg_delta(0.0, tank.hull_angles.y) < -10.0);
    // Main turret slews toward +90 deg and elevates (-12 deg).
    assert!(tank.turret_yaw > 10.0 && tank.turret_yaw <= 90.5);
    assert!(tank.turret_pitch < -5.0);
    // Top MG tracks independent gunner aim.
    assert!(shortest_deg_delta(0.0, tank.top_mg_yaw) < -10.0);
    assert!(tank.top_mg_pitch < -10.0);

    // Drive forward and verify deterministic parity between two worlds.
    let mut client_tank = tank.clone();
    let start_pos = tank.origin;
    for step in 26..=75 {
        let input = VehicleMoveInput {
            server_time: step * 16,
            forward_move: 127,
            right_move: 0,
            up_move: 0,
            driver_aim_angles: Vec3::new(-5.0, 90.0, 0.0),
            has_driver: true,
            top_gunner_aim_angles: Some(Vec3::new(-10.0, 315.0, 0.0)),
        };
        vmove(&mut tank, &input, &world, 500, &cfg);
        vmove(&mut client_tank, &input, &world, 500, &cfg);
    }

    assert_eq!(
        tank, client_tank,
        "server/client bg_vmove must be bit-identical"
    );
    assert!(tank.origin.distance(start_pos) > 50.0);
}

#[test]
fn truck_requires_speed_to_steer_and_has_driver_plus_six_rear_seats() {
    let world = flat_egw_world();
    let cfg = VmoveConfig::default();
    let spec = vehicle_spec(VehicleType::TransportTruck);
    assert_eq!(spec.seats.len(), 7);
    assert_eq!(spec.seats[0].role, SeatRole::Driver);
    for s in &spec.seats[1..] {
        assert_eq!(s.role, SeatRole::Passenger);
        assert!(s.exposed);
        assert!(s.can_fire_personal_weapon);
    }

    let mut truck = VehicleMoveState::spawn(
        VehicleType::TransportTruck,
        Vec3::new(0.0, 0.0, 8.0),
        0.0,
        0,
    );
    // Stationary steering must not pivot hull yaw.
    for step in 1..=20 {
        let input = VehicleMoveInput {
            server_time: step * 16,
            forward_move: 0,
            right_move: 127,
            up_move: 0,
            driver_aim_angles: Vec3::ZERO,
            has_driver: true,
            top_gunner_aim_angles: None,
        };
        vmove(&mut truck, &input, &world, 501, &cfg);
    }
    assert!(shortest_deg_delta(0.0, truck.hull_angles.y).abs() < 0.5);

    // Driving forward while steering turns smoothly.
    for step in 21..=80 {
        let input = VehicleMoveInput {
            server_time: step * 16,
            forward_move: 127,
            right_move: 127,
            up_move: 0,
            driver_aim_angles: Vec3::ZERO,
            has_driver: true,
            top_gunner_aim_angles: None,
        };
        vmove(&mut truck, &input, &world, 501, &cfg);
    }
    assert!(shortest_deg_delta(0.0, truck.hull_angles.y) < -15.0);
    assert!(truck.forward_speed() > 120.0);

    // Clear exit spot must be found for every seat.
    for seat_idx in 0..(spec.seats.len() as u8) {
        let exit = find_clear_exit_origin(&truck, seat_idx, &world, 501);
        assert!(exit.is_some(), "seat {seat_idx} should have a clear exit");
    }
}

#[test]
fn vehicle_world_bounds_matches_transformed_corners_for_arbitrary_orientation() {
    for vehicle_type in [VehicleType::Tank, VehicleType::TransportTruck] {
        let mut state =
            VehicleMoveState::spawn(vehicle_type, Vec3::new(256.0, -512.0, 48.0), 137.5, 0);
        state.hull_angles = Vec3::new(-12.5, 137.5, 9.25);

        let (mins, maxs) = vehicle_world_bounds(&state);
        let spec = state.spec();
        let mut expected_mins = Vec3::splat(f32::INFINITY);
        let mut expected_maxs = Vec3::splat(f32::NEG_INFINITY);
        for x in [spec.hull_mins.x, spec.hull_maxs.x] {
            for y in [spec.hull_mins.y, spec.hull_maxs.y] {
                for z in [spec.hull_mins.z, spec.hull_maxs.z] {
                    let w =
                        vehicle_local_to_world(state.origin, state.hull_angles, Vec3::new(x, y, z));
                    expected_mins = expected_mins.min(w);
                    expected_maxs = expected_maxs.max(w);
                }
            }
        }
        assert_eq!(mins, expected_mins);
        assert_eq!(maxs, expected_maxs);
    }
}

#[test]
fn vehicles_land_on_their_suspension_with_a_damped_bounce_then_rest() {
    let world = flat_egw_world();
    let cfg = VmoveConfig::default();
    for vehicle_type in [VehicleType::Tank, VehicleType::TransportTruck] {
        let mut v = VehicleMoveState::spawn(vehicle_type, Vec3::new(0.0, 0.0, 40.0), 30.0, 0);
        let mut lowest = f32::INFINITY;
        let mut rebounded = false;
        for step in 1..=400 {
            let input = VehicleMoveInput {
                server_time: step * 16,
                ..Default::default()
            };
            vmove(&mut v, &input, &world, 500, &cfg);
            if v.origin.z < lowest {
                lowest = v.origin.z;
            } else if lowest < 20.0 && v.velocity.z > 5.0 {
                rebounded = true;
            }
        }
        assert!(rebounded, "{vehicle_type:?} should bounce on its springs");
        assert!(v.grounded);
        assert_eq!(v.velocity, Vec3::ZERO, "{vehicle_type:?} came to rest");
        assert!(
            v.origin.z.abs() < 3.0,
            "{vehicle_type:?} rests on its wheels, got z = {}",
            v.origin.z
        );
        assert!(lowest < v.origin.z - 1.0, "springs compressed on landing");
        assert!(v.hull_angles.x.abs() < 0.5 && v.hull_angles.z.abs() < 0.5);
    }
}

#[test]
fn tank_and_truck_drive_over_rolling_hills_without_getting_stuck() {
    let world = heightfield_world(rolling_hills);
    for vehicle_type in [VehicleType::Tank, VehicleType::TransportTruck] {
        let start = Vec3::new(-1_200.0, 0.0, rolling_hills(-1_200.0, 0.0) + 4.0);
        let mut v = VehicleMoveState::spawn(vehicle_type, start, 0.0, 0);
        let mut max_pitch = 0.0f32;
        let mut min_speed = f32::INFINITY;
        let mut steps = 0;
        drive(&mut v, &world, 8_000, 127, 0, |s| {
            steps += 1;
            max_pitch = max_pitch.max(s.hull_angles.x.abs());
            if steps > 150 {
                min_speed = min_speed.min(s.forward_speed());
            }
            let ground = rolling_hills(s.origin.x, s.origin.y);
            assert!(
                s.origin.z > ground - 24.0 && s.origin.z < ground + 120.0,
                "{vehicle_type:?} left the terrain: {:?} over ground {ground}",
                s.origin
            );
        });
        assert!(
            v.origin.x > 400.0,
            "{vehicle_type:?} should cross the hills, got {:?}",
            v.origin
        );
        assert!(
            min_speed > 60.0,
            "{vehicle_type:?} bogged down ({min_speed})"
        );
        assert!(
            max_pitch > 8.0,
            "{vehicle_type:?} hull should follow the hills"
        );
        assert!(max_pitch < 30.0);
        assert!(
            v.origin.y.abs() < 100.0,
            "{vehicle_type:?} drifted: {:?}",
            v.origin
        );
    }
}

#[test]
fn driveable_ramps_climb_and_too_steep_faces_stop_without_wedging() {
    // 25 degree ramp: within the Tank's 36 degree climb limit.
    let ramp_25 = |x: f32, _y: f32| ((x - 300.0).max(0.0) * 25f32.to_radians().tan()).min(400.0);
    let world = heightfield_world(ramp_25);
    let mut tank = VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(0.0, 0.0, 4.0), 0.0, 0);
    drive(&mut tank, &world, 6_000, 127, 0, |_| {});
    assert!(
        tank.origin.z > 150.0,
        "a 25 degree ramp is climbable, got {:?}",
        tank.origin
    );

    // 50 degree face: steeper than any vehicle can climb.
    let ramp_50 = |x: f32, _y: f32| ((x - 300.0).max(0.0) * 50f32.to_radians().tan()).min(600.0);
    let world = heightfield_world(ramp_50);
    let mut tank = VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(0.0, 0.0, 4.0), 0.0, 0);
    let mut peak = f32::NEG_INFINITY;
    drive(&mut tank, &world, 4_000, 127, 0, |s| {
        peak = peak.max(s.origin.z)
    });
    assert!(
        peak < 80.0,
        "a 50 degree face is not climbable (peak z {peak})"
    );
    let pressed_x = tank.origin.x;
    drive(&mut tank, &world, 2_000, -127, 0, |_| {});
    assert!(
        tank.origin.x < pressed_x - 40.0,
        "reversing pulls the tank off the face ({pressed_x} -> {:?})",
        tank.origin
    );
    assert!(tank.grounded);
}

#[test]
fn vmove_depends_only_on_networked_kinematics() {
    let world = heightfield_world(rolling_hills);
    let start = Vec3::new(-600.0, 40.0, rolling_hills(-600.0, 40.0) + 12.0);
    let mut server = VehicleMoveState::spawn(VehicleType::TransportTruck, start, 15.0, 0);
    drive(&mut server, &world, 1_200, 127, 40, |_| {});
    // A client rebuilds the state from snapshot fields only (no grounded / ground normal).
    let mut client = VehicleMoveState {
        grounded: false,
        ground_normal: Vec3::Z,
        ..server.clone()
    };
    drive(&mut server, &world, 1_500, 127, -60, |_| {});
    drive(&mut client, &world, 1_500, 127, -60, |_| {});
    assert_eq!(server, client, "bg_vmove replay must be bit-identical");
}

#[test]
fn pivoting_against_a_wall_is_blocked_instead_of_rotating_into_it() {
    let mut world = flat_egw_world();
    world.link_entity(LinkedEntity::with_world_bounds(
        700,
        Vec3::ZERO,
        Vec3::ZERO,
        Vec3::new(-400.0, 71.0, -64.0),
        Vec3::new(400.0, 200.0, 300.0),
        CONTENTS_SOLID,
        None,
        ENTITYNUM_NONE,
    ));
    let mut tank = VehicleMoveState::spawn(VehicleType::Tank, Vec3::ZERO, 0.0, 0);
    drive(&mut tank, &world, 1_000, 0, 127, |_| {});
    assert!(
        shortest_deg_delta(0.0, tank.hull_angles.y).abs() < 2.0,
        "hull must not swing its rear into the wall, yaw {}",
        tank.hull_angles.y
    );
    // Driving along the wall still works.
    drive(&mut tank, &world, 1_000, 127, 0, |_| {});
    assert!(tank.origin.x > 50.0);
}

#[test]
fn a_vehicle_resting_on_a_narrow_obstacle_can_reverse_off_it() {
    for kind in [VehicleType::Tank, VehicleType::TransportTruck] {
        let mut world = flat_egw_world();
        let bottom = 24.0;
        let top = bottom + vehicle_spec(kind).ground_clearance;
        world.link_entity(LinkedEntity::with_world_bounds(
            700,
            Vec3::ZERO,
            Vec3::ZERO,
            Vec3::new(-10., -10., -16.),
            Vec3::new(10., 10., top),
            CONTENTS_SOLID,
            None,
            ENTITYNUM_NONE,
        ));
        let mut v = VehicleMoveState::spawn(kind, Vec3::Z * (bottom + 0.2), 0., 0);
        drive(&mut v, &world, 3000, -127, 0, |_| {});
        assert!(v.origin.x < -180., "{kind:?} hung up at {:?}", v.origin);
        assert!(v.origin.z < 8.);
    }
}

#[test]
fn chassis_boxes_cover_the_hull_footprint_above_the_clearance() {
    for vehicle_type in [VehicleType::Tank, VehicleType::TransportTruck] {
        let spec = vehicle_spec(vehicle_type);
        let state = VehicleMoveState::spawn(vehicle_type, Vec3::new(10.0, 20.0, 30.0), 0.0, 0);
        let boxes = chassis::chassis_boxes(&state);
        assert!(boxes.len() >= 4);
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for (center, half) in &boxes {
            lo = lo.min(*center - *half);
            hi = hi.max(*center + *half);
            assert!(center.z - half.z >= state.origin.z + spec.ground_clearance - 0.01);
        }
        let expect_lo = state.origin + spec.hull_mins;
        let expect_hi = state.origin + spec.hull_maxs;
        assert!((lo.x - expect_lo.x).abs() < 0.01 && (lo.y - expect_lo.y).abs() < 0.01);
        assert!((hi.x - expect_hi.x).abs() < 0.01 && (hi.y - expect_hi.y).abs() < 0.01);
        assert!(
            (hi.z - expect_hi.z).abs() < 0.01,
            "{vehicle_type:?} top {}",
            hi.z
        );
    }
}

#[test]
fn exit_spots_never_overlap_the_oriented_hull_at_any_heading() {
    for vehicle_type in [VehicleType::Tank, VehicleType::TransportTruck] {
        let spec = vehicle_spec(vehicle_type);
        for yaw in [0.0, 37.0, 90.0, 135.0, 222.5] {
            let mut world = flat_egw_world();
            let mut state =
                VehicleMoveState::spawn(vehicle_type, Vec3::new(100.0, -50.0, 0.0), yaw, 0);
            state.hull_angles.x = 4.0;
            state.hull_angles.z = -3.0;
            let mut hull = LinkedEntity::with_world_bounds(
                600,
                state.origin,
                state.hull_angles,
                spec.hull_mins,
                spec.hull_maxs,
                CONTENTS_SOLID,
                None,
                ENTITYNUM_NONE,
            );
            mark_oriented_hull_entity(&mut hull);
            world.link_entity(hull);
            for seat in 0..spec.seats.len() as u8 {
                let exit = find_clear_exit_origin(&state, seat, &world, 600)
                    .unwrap_or_else(|| panic!("{vehicle_type:?} yaw {yaw} seat {seat}"));
                let own = trace_oriented_box(
                    exit,
                    exit,
                    STAND_MINS,
                    STAND_MAXS,
                    state.origin,
                    state.hull_angles,
                    spec.hull_mins,
                    spec.hull_maxs,
                    CONTENTS_SOLID,
                    false,
                );
                assert!(
                    !own.start_solid,
                    "{vehicle_type:?} yaw {yaw} seat {seat}: {exit:?}"
                );
                // The exiting player (not the vehicle) is the pass entity in pmove.
                let tr = world.trace_world_and_entities(
                    exit,
                    exit,
                    STAND_MINS,
                    STAND_MAXS,
                    ENTITYNUM_NONE,
                    MASK_PLAYERSOLID,
                    true,
                );
                assert!(
                    !tr.start_solid,
                    "{vehicle_type:?} yaw {yaw} seat {seat}: {exit:?}"
                );
            }
        }
    }
}

#[test]
fn boxed_in_crew_exit_onto_the_roof_never_inside_the_hull() {
    let mut world = flat_egw_world();
    let walls = [
        (
            Vec3::new(-400.0, -400.0, -64.0),
            Vec3::new(400.0, -72.0, 400.0),
        ),
        (
            Vec3::new(-400.0, 72.0, -64.0),
            Vec3::new(400.0, 400.0, 400.0),
        ),
        (
            Vec3::new(-400.0, -400.0, -64.0),
            Vec3::new(-150.0, 400.0, 400.0),
        ),
        (
            Vec3::new(146.0, -400.0, -64.0),
            Vec3::new(400.0, 400.0, 400.0),
        ),
    ];
    for (i, (mins, maxs)) in walls.into_iter().enumerate() {
        world.link_entity(LinkedEntity::with_world_bounds(
            700 + i as i32,
            Vec3::ZERO,
            Vec3::ZERO,
            mins,
            maxs,
            CONTENTS_SOLID,
            None,
            ENTITYNUM_NONE,
        ));
    }
    let tank = VehicleMoveState::spawn(VehicleType::Tank, Vec3::ZERO, 0.0, 0);
    let spec = tank.spec();
    let exit = find_clear_exit_origin(&tank, 0, &world, 600).expect("roof exit");
    assert!(
        exit.z + STAND_MINS.z >= spec.hull_maxs.z - 0.5,
        "boxed-in crew stand on the roof, got {exit:?}"
    );
    let roof = vehicle_roof_exit_origin(&tank, 0);
    let inside = trace_oriented_box(
        roof,
        roof,
        STAND_MINS,
        STAND_MAXS,
        tank.origin,
        tank.hull_angles,
        spec.hull_mins,
        spec.hull_maxs,
        CONTENTS_SOLID,
        false,
    );
    assert!(
        !inside.start_solid,
        "fallback roof spot {roof:?} is outside the hull"
    );
}

#[test]
fn egw_world_traces_marked_vehicle_hulls_as_rotated_boxes() {
    let mut world = flat_egw_world();
    let tank = VehicleMoveState::spawn(VehicleType::Tank, Vec3::ZERO, 90.0, 0);
    let spec = tank.spec();
    let mut linked = LinkedEntity::with_world_bounds(
        600,
        tank.origin,
        tank.hull_angles,
        spec.hull_mins,
        spec.hull_maxs,
        CONTENTS_SOLID,
        None,
        ENTITYNUM_NONE,
    );
    mark_oriented_hull_entity(&mut linked);
    world.link_entity(linked);

    // Walking toward the yawed tank's nose stops at the nose, not at the axial box edge.
    let tr = world.trace_world_and_entities(
        Vec3::new(0.0, 400.0, 30.0),
        Vec3::new(0.0, 0.0, 30.0),
        STAND_MINS,
        STAND_MAXS,
        ENTITYNUM_NONE,
        MASK_PLAYERSOLID,
        true,
    );
    assert_eq!(tr.entity_num, 600);
    assert!(
        (tr.end_pos.y - (spec.hull_maxs.x + 18.0)).abs() < 1.0,
        "{:?}",
        tr.end_pos
    );
    // Walking past the rotated flank is clear (an axial box would block at x = 144 + 18).
    let flank = world.trace_world_and_entities(
        Vec3::new(100.0, 400.0, 30.0),
        Vec3::new(100.0, -400.0, 30.0),
        STAND_MINS,
        STAND_MAXS,
        ENTITYNUM_NONE,
        MASK_PLAYERSOLID,
        true,
    );
    assert_eq!(flank.fraction, 1.0);
    let probe_inside = world.point_contents_world_and_entities(Vec3::new(0.0, 130.0, 50.0), 0);
    assert_ne!(probe_inside & CONTENTS_SOLID, 0);
    let probe_flank = world.point_contents_world_and_entities(Vec3::new(130.0, 0.0, 50.0), 0);
    assert_eq!(probe_flank & CONTENTS_SOLID, 0);
}

#[test]
fn vmove_with_builtin_toml_defs_is_bit_identical_to_static_vmove() {
    let world = heightfield_world(rolling_hills);
    let reg = VehicleDefRegistry::with_builtins();
    let cfg = VmoveConfig::default();

    for (vtype, def_id) in [
        (VehicleType::Tank, VehicleDefId::TANK),
        (VehicleType::TransportTruck, VehicleDefId::TRANSPORT_TRUCK),
    ] {
        let dyn_spec = reg.get_spec(def_id).expect("builtin dynamic spec");
        let start = Vec3::new(-900.0, 40.0, rolling_hills(-900.0, 40.0) + 12.0);
        let mut static_state = VehicleMoveState::spawn(vtype, start, 12.0, 0);
        let mut dynamic_state = static_state.clone();

        for step in 1..=150 {
            let input = VehicleMoveInput {
                server_time: step * 16,
                forward_move: 127,
                right_move: if step % 40 < 20 { 64 } else { -48 },
                up_move: 0,
                driver_aim_angles: Vec3::new(-8.0, 90.0, 0.0),
                has_driver: true,
                top_gunner_aim_angles: Some(Vec3::new(-18.0, 210.0, 0.0)),
            };
            vmove(&mut static_state, &input, &world, 500, &cfg);
            vmove_with_spec(&mut dynamic_state, &input, dyn_spec, &world, 500, &cfg);
            assert_eq!(
                static_state, dynamic_state,
                "{vtype:?} diverged at step {step}"
            );
        }
        assert_eq!(
            vehicle_world_bounds(&static_state),
            vehicle_world_bounds_with_spec(&dynamic_state, dyn_spec)
        );
        assert_eq!(
            vehicle_seat_world_transform(&static_state, 0),
            vehicle_seat_world_transform_with_spec(&dynamic_state, dyn_spec, 0)
        );
        assert_eq!(
            tank_cannon_muzzle(&static_state),
            vehicle_cannon_muzzle_with_spec(&dynamic_state, dyn_spec)
        );
        assert_eq!(
            tank_top_mg_muzzle(&static_state),
            vehicle_top_mg_muzzle_with_spec(&dynamic_state, dyn_spec)
        );
    }
}

#[test]
fn custom_jeep_toml_drives_steers_slews_rear_mg_and_exits_via_vmove_with_spec() {
    let jeep_toml = r#"
schema_version = 1
name = "jeep"
display_name = "Recon Jeep"
class = "wheeled"

[hull]
mins = [-68.0, -34.0, 0.0]
maxs = [68.0, 34.0, 56.0]
mass_kg = 1100.0
ground_clearance = 14.0
deck_height = 56.0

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

[health]
max_health = 180
default_respawn_ms = 20000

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
label = "Rear MG"
role = "gunner"
attach_tag = "tag_seat_mg"
local_offset = [-36.0, 0.0, 36.0]
eye_offset = [0.0, 0.0, 28.0]
exposed = true
weapon_slot = "top_mg"
pitch_min_deg = -45.0
pitch_max_deg = 15.0
yaw_min_deg = -90.0
yaw_max_deg = 90.0
exit_local_offset = [-96.0, 0.0, 0.0]

[weapons.top_mg]
weapon_ref = "browning"
pivot_offset = [-24.0, 0.0, 52.0]
fire_interval_ms = 90
damage = 18
heat_per_shot = 10
cool_per_sec = 70.0
slew_deg_per_sec = 210.0

[render]
model_lod0 = "models/vehicles/jeep_lod0.glb"
"#;
    let mut reg = VehicleDefRegistry::with_builtins();
    let jeep_id = reg.register_from_toml(jeep_toml).expect("register jeep");
    let jeep_spec = reg.get_spec(jeep_id).expect("jeep spec");

    let world = flat_egw_world();
    let cfg = VmoveConfig::default();
    let mut jeep = VehicleMoveState::spawn(
        VehicleType::TransportTruck,
        Vec3::new(0.0, 0.0, 8.0),
        0.0,
        0,
    );

    // Drive forward faster than the truck's 420 u/s top speed and aim the yaw-clamped rear MG
    // to +160 deg (should clamp at +90 deg relative to hull yaw).
    for step in 1..=120 {
        let input = VehicleMoveInput {
            server_time: step * 16,
            forward_move: 127,
            right_move: 0,
            up_move: 0,
            driver_aim_angles: Vec3::ZERO,
            has_driver: true,
            top_gunner_aim_angles: Some(Vec3::new(-25.0, 160.0, 0.0)),
        };
        vmove_with_spec(&mut jeep, &input, jeep_spec, &world, 502, &cfg);
    }

    assert!(jeep.grounded);
    assert!(
        jeep.forward_speed() > 450.0,
        "jeep should exceed truck speed using its own 540 u/s spec, got {}",
        jeep.forward_speed()
    );
    let rel_mg_yaw = shortest_deg_delta(jeep.hull_angles.y, jeep.top_mg_yaw);
    assert!(
        (rel_mg_yaw - 90.0).abs() < 1.0,
        "rear MG yaw must respect [-90, +90] arc limit, got {rel_mg_yaw}"
    );
    assert!(jeep.top_mg_pitch < -20.0);
    assert!(vehicle_cannon_muzzle_with_spec(&jeep, jeep_spec).is_none());
    assert!(vehicle_top_mg_muzzle_with_spec(&jeep, jeep_spec).is_some());

    for seat_idx in 0..jeep_spec.seats.len() as u8 {
        let exit = find_clear_exit_origin_with_spec(&jeep, jeep_spec, seat_idx, &world, 502);
        assert!(
            exit.is_some(),
            "jeep seat {seat_idx} should find clear exit"
        );
    }
}

#[test]
fn axis_and_allied_tanks_share_main_gun_traverse_limits_and_independent_top_mg() {
    let world = flat_egw_world();
    let cfg = VmoveConfig::default();
    let mut reg = VehicleDefRegistry::with_builtins();
    for (name, toml_src) in [
        ("axis_tank", definition::STOCK_AXIS_TANK_VEHICLE_TOML),
        ("allied_tank", definition::STOCK_ALLIED_TANK_VEHICLE_TOML),
    ] {
        let def = VehicleDefinition::parse_toml(toml_src).expect(name);
        reg.register(def).expect("register stock tank");
    }

    let axis_spec = reg
        .get_spec(reg.id_by_name("axis_tank").expect("axis_tank"))
        .expect("axis spec");
    let allied_spec = reg
        .get_spec(reg.id_by_name("allied_tank").expect("allied_tank"))
        .expect("allied spec");
    assert_eq!(axis_spec.seats[0].yaw_min_deg, Some(-25.0));
    assert_eq!(axis_spec.seats[0].yaw_max_deg, Some(25.0));
    assert_eq!(
        axis_spec.seats[0].yaw_min_deg,
        allied_spec.seats[0].yaw_min_deg
    );
    assert_eq!(
        axis_spec.seats[0].yaw_max_deg,
        allied_spec.seats[0].yaw_max_deg
    );
    assert_eq!(axis_spec.seats[1].yaw_min_deg, None);
    assert_eq!(axis_spec.seats[1].yaw_max_deg, None);
    assert_eq!(allied_spec.seats[1].yaw_min_deg, None);
    assert_eq!(allied_spec.seats[1].yaw_max_deg, None);

    for spec in [axis_spec, allied_spec] {
        let mut tank = VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(0.0, 0.0, 8.0), 0.0, 0);
        // Driver tries to aim 170° behind left while top MG gunner tracks 180° straight behind.
        for step in 1..=60 {
            let input = VehicleMoveInput {
                server_time: step * 16,
                forward_move: 0,
                right_move: 0,
                up_move: 0,
                driver_aim_angles: Vec3::new(0.0, 170.0, 0.0),
                has_driver: true,
                top_gunner_aim_angles: Some(Vec3::new(-10.0, 180.0, 0.0)),
            };
            vmove_with_spec(&mut tank, &input, spec, &world, 510, &cfg);
        }
        let rel_turret = shortest_deg_delta(tank.hull_angles.y, tank.turret_yaw);
        assert!(
            (rel_turret - 25.0).abs() < 0.5,
            "{}: main gun must clamp at +25 deg, got {rel_turret}",
            spec.name
        );
        let rel_mg = shortest_deg_delta(tank.hull_angles.y, tank.top_mg_yaw);
        assert!(
            rel_mg.abs() > 175.0,
            "{}: top MG must freely traverse 180 deg behind tank, got {rel_mg}",
            spec.name
        );

        // Switching driver aim to rear-right (-170°) must sweep across the front arc to -25°
        // rather than snagging on the +25° stop.
        for step in 61..=140 {
            let input = VehicleMoveInput {
                server_time: step * 16,
                forward_move: 0,
                right_move: 0,
                up_move: 0,
                driver_aim_angles: Vec3::new(0.0, -170.0, 0.0),
                has_driver: true,
                top_gunner_aim_angles: Some(Vec3::new(-10.0, 180.0, 0.0)),
            };
            vmove_with_spec(&mut tank, &input, spec, &world, 510, &cfg);
        }
        let rel_turret_right = shortest_deg_delta(tank.hull_angles.y, tank.turret_yaw);
        assert!(
            (rel_turret_right - (-25.0)).abs() < 0.5,
            "{}: main gun must sweep through front arc to -25 deg, got {rel_turret_right}",
            spec.name
        );
    }
}

fn water_basin_world(water_top_z: f32, floor_z: f32) -> EgwCollisionWorld {
    let res = 17u32;
    let tile = EgwHeightfieldTile {
        origin_xy: [-4096.0, -4096.0],
        tile_size: 8192.0,
        resolution: res,
        min_z: floor_z,
        max_z: floor_z + 128.0,
        height_path: "maps/test/basin.ehf".to_owned(),
        splat_path: None,
        surface_flags: 0,
        material_layers: Vec::new(),
        layer_surface_flags: Vec::new(),
    };
    let data = EgwHeightfieldTileData {
        width: res,
        height: res,
        min_z: floor_z,
        max_z: floor_z + 128.0,
        samples: vec![0; (res * res) as usize],
    };
    let mins = [-2048.0, -2048.0, floor_z];
    let maxs = [2048.0, 2048.0, water_top_z];
    let water_brush = EgwCollisionBrush {
        mins,
        maxs,
        contents: CONTENTS_WATER,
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
    };
    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        scenario: None,
        name: "water_basin_test".to_owned(),
        world_mins: [-4096.0, -4096.0, floor_z - 64.0],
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
        collision_brushes: vec![water_brush],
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
fn watercraft_floats_propels_turns_in_water_and_is_immobilized_on_dry_land() {
    let boat_toml = BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML
        .replacen("name = \"transport_truck\"", "name = \"patrol_boat\"", 1)
        .replacen("class = \"wheeled\"", "class = \"watercraft\"", 1);
    let boat_toml = format!(
        "{boat_toml}\n[buoyancy]\ndraft = 20.0\nwater_max_speed = 320.0\n\
         water_accel = 200.0\nwater_turn_rate = 60.0\nwater_drag = 1.6\nbuoyancy_stiffness = 20.0\n"
    );
    let boat_spec = VehicleDefinition::parse_toml(&boat_toml)
        .expect("parse patrol boat")
        .to_vehicle_spec();

    // 1. Deep water basin (water surface z = 0, riverbed z = -256): floats near -draft and drives.
    let basin = water_basin_world(0.0, -256.0);
    let cfg = VmoveConfig::default();
    let mut boat = VehicleMoveState::spawn(
        VehicleType::TransportTruck,
        Vec3::new(0.0, 0.0, 12.0),
        0.0,
        0,
    );
    for step in 1..=180 {
        let input = VehicleMoveInput {
            server_time: step * 16,
            forward_move: 0,
            right_move: 0,
            up_move: 0,
            driver_aim_angles: Vec3::ZERO,
            has_driver: true,
            top_gunner_aim_angles: None,
        };
        vmove_with_spec(&mut boat, &input, &boat_spec, &basin, 520, &cfg);
    }
    assert!(
        boat.grounded,
        "floating watercraft should be water-supported"
    );
    assert!(
        (boat.origin.z - (-20.0)).abs() < 6.0,
        "watercraft should settle near -draft (-20), got z={}",
        boat.origin.z
    );

    let start_x = boat.origin.x;
    for step in 181..=300 {
        let input = VehicleMoveInput {
            server_time: step * 16,
            forward_move: 127,
            right_move: 0,
            up_move: 0,
            driver_aim_angles: Vec3::ZERO,
            has_driver: true,
            top_gunner_aim_angles: None,
        };
        vmove_with_spec(&mut boat, &input, &boat_spec, &basin, 520, &cfg);
    }
    assert!(
        boat.origin.x > start_x + 200.0 && boat.forward_speed() > 180.0,
        "watercraft must accelerate in water: x={}, fwd={}",
        boat.origin.x,
        boat.forward_speed()
    );

    // Steer right in water.
    let yaw_before = boat.hull_angles.y;
    for step in 301..=360 {
        let input = VehicleMoveInput {
            server_time: step * 16,
            forward_move: 127,
            right_move: 127,
            up_move: 0,
            driver_aim_angles: Vec3::ZERO,
            has_driver: true,
            top_gunner_aim_angles: None,
        };
        vmove_with_spec(&mut boat, &input, &boat_spec, &basin, 520, &cfg);
    }
    let yaw_delta = shortest_deg_delta(yaw_before, boat.hull_angles.y);
    assert!(
        yaw_delta < -15.0,
        "watercraft should turn right (negative yaw delta) in water, got {yaw_delta}"
    );

    // 2. Dry land: watercraft is immobilized and cannot drive forward.
    let land = flat_egw_world();
    let mut beached = VehicleMoveState::spawn(
        VehicleType::TransportTruck,
        Vec3::new(0.0, 0.0, 8.0),
        0.0,
        0,
    );
    for step in 1..=120 {
        let input = VehicleMoveInput {
            server_time: step * 16,
            forward_move: 127,
            right_move: 64,
            up_move: 0,
            driver_aim_angles: Vec3::ZERO,
            has_driver: true,
            top_gunner_aim_angles: None,
        };
        vmove_with_spec(&mut beached, &input, &boat_spec, &land, 521, &cfg);
    }
    assert!(
        beached.origin.x.abs() < 4.0 && beached.forward_speed().abs() < 4.0,
        "watercraft must stay immobilized on dry land: x={}, fwd={}",
        beached.origin.x,
        beached.forward_speed()
    );
}

#[test]
fn amphibious_drives_on_land_and_floats_propels_in_water() {
    let amph_toml = BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML
        .replacen("name = \"transport_truck\"", "name = \"dukw\"", 1)
        .replacen("class = \"wheeled\"", "class = \"amphibious\"", 1);
    let amph_spec = VehicleDefinition::parse_toml(&amph_toml)
        .expect("parse amphibious vehicle")
        .to_vehicle_spec();
    let cfg = VmoveConfig::default();

    // 1. Drives normally on dry land.
    let land = flat_egw_world();
    let mut on_land = VehicleMoveState::spawn(
        VehicleType::TransportTruck,
        Vec3::new(0.0, 0.0, 8.0),
        0.0,
        0,
    );
    for step in 1..=100 {
        let input = VehicleMoveInput {
            server_time: step * 16,
            forward_move: 127,
            right_move: 0,
            up_move: 0,
            driver_aim_angles: Vec3::ZERO,
            has_driver: true,
            top_gunner_aim_angles: None,
        };
        vmove_with_spec(&mut on_land, &input, &amph_spec, &land, 522, &cfg);
    }
    assert!(
        on_land.origin.x > 120.0 && on_land.forward_speed() > 160.0,
        "amphibious vehicle must drive on dry land: x={}, fwd={}",
        on_land.origin.x,
        on_land.forward_speed()
    );

    // 2. Floats and propels in deep water.
    let basin = water_basin_world(0.0, -256.0);
    let mut in_water = VehicleMoveState::spawn(
        VehicleType::TransportTruck,
        Vec3::new(0.0, 0.0, 10.0),
        0.0,
        0,
    );
    for step in 1..=150 {
        let input = VehicleMoveInput {
            server_time: step * 16,
            forward_move: 127,
            right_move: 0,
            up_move: 0,
            driver_aim_angles: Vec3::ZERO,
            has_driver: true,
            top_gunner_aim_angles: None,
        };
        vmove_with_spec(&mut in_water, &input, &amph_spec, &basin, 523, &cfg);
    }
    let default_draft = definition::VehicleBuoyancyDef::default().draft;
    assert!(
        (in_water.origin.z - (-default_draft)).abs() < 8.0,
        "amphibious vehicle should float near -draft (-{default_draft}), got z={}",
        in_water.origin.z
    );
    assert!(
        in_water.origin.x > 150.0 && in_water.forward_speed() > 140.0,
        "amphibious vehicle must propel in water: x={}, fwd={}",
        in_water.origin.x,
        in_water.forward_speed()
    );
}

#[test]
fn tank_top_mg_muzzles_sit_at_cupola_barrel_height() {
    let mut reg = VehicleDefRegistry::with_builtins();
    let allied_tank = reg
        .register_from_toml(definition::STOCK_ALLIED_TANK_VEHICLE_TOML)
        .expect("register allied_tank");
    let axis_tank = reg
        .register_from_toml(definition::STOCK_AXIS_TANK_VEHICLE_TOML)
        .expect("register axis_tank");
    let tank_ids = [VehicleDefId::TANK, allied_tank, axis_tank];
    for id in tank_ids {
        let spec = reg.get_spec(id).expect("tank spec");
        let state = VehicleMoveState::spawn(VehicleType::Tank, Vec3::ZERO, 0.0, 0);
        let (muzzle, _) =
            vehicle_top_mg_muzzle_with_spec(&state, spec).expect("tank top MG muzzle");
        let gunner_seat = spec
            .seats
            .iter()
            .position(|s| s.role == SeatRole::Gunner)
            .expect("gunner seat");
        let pose = vehicle_seat_world_transform_with_spec(&state, spec, gunner_seat as u8)
            .expect("gunner pose");
        assert!(
            muzzle.z > spec.hull_maxs.z,
            "{}: top MG muzzle z ({}) must clear turret roof ({})",
            spec.name,
            muzzle.z,
            spec.hull_maxs.z
        );
        let drop_below_eye = pose.eye_origin.z - muzzle.z;
        assert!(
            (4.0..=10.0).contains(&drop_below_eye),
            "{}: top MG muzzle should sit just below gunner eye (drop = {drop_below_eye})",
            spec.name
        );
    }
}
