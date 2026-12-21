use std::sync::Arc;
use std::time::Duration;

use etgold_physics::{VehicleDefId, VehicleDefRegistry, VehicleDefinition, VehicleType};

use super::*;

const TEST_BOAT_TOML: &str = r#"
schema_version = 1
name = "test_gunboat"
display_name = "Test Gunboat"
class = "watercraft"

[hull]
mins = [-168.0, -54.0, 0.0]
maxs = [168.0, 54.0, 80.0]
mass_kg = 5400.0
ground_clearance = 12.0
deck_height = 52.0
superstructure_half_length = 48.0
collision_boxes = [{ mins = [-162.0, -50.0, 6.0], maxs = [162.0, 50.0, 68.0] }]

[handling]
max_forward_speed = 300.0
max_reverse_speed = 96.0
acceleration = 180.0
brake_decel = 210.0
rolling_drag = 1.7
lateral_grip = 5.5
turn_rate_deg_per_sec = 52.0
max_steer_angle_deg = 0.0
wheel_radius = 12.0
step_height = 12.0
max_climb_deg = 12.0

[buoyancy]
draft = 24.0
water_max_speed = 300.0
water_accel = 185.0
water_turn_rate = 52.0
water_drag = 1.6
buoyancy_stiffness = 19.0

[suspension]
probes = [[96.0, 36.0], [96.0, -36.0], [-96.0, 36.0], [-96.0, -36.0]]
sag = 5.0
travel = 10.0
droop = 10.0
damping = 0.45
tilt_rate = 8.0

[health]
max_health = 420
default_respawn_ms = 28000

[[seats]]
label = "Helmsman"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [-108.0, 0.0, 46.0]
eye_offset = [32.0, 0.0, 72.0]
exposed = false
attached_to_turret = false
can_fire_personal_weapon = false
pitch_min_deg = -35.0
pitch_max_deg = 35.0
exit_local_offset = [-108.0, 84.0, 20.0]

[render]
model_lod0 = "models/vehicles/test_gunboat_lod0.glb"
"#;

const TEST_AMTRAC_TOML: &str = r#"
schema_version = 1
name = "test_amtrac"
display_name = "Test Amtrac"
class = "amphibious"

[hull]
mins = [-128.0, -52.0, 0.0]
maxs = [128.0, 52.0, 76.0]
mass_kg = 11500.0
ground_clearance = 14.0
deck_height = 58.0
superstructure_half_length = 40.0
collision_boxes = [{ mins = [-122.0, -48.0, 10.0], maxs = [122.0, 48.0, 68.0] }]

[handling]
max_forward_speed = 380.0
max_reverse_speed = 130.0
acceleration = 260.0
brake_decel = 380.0
rolling_drag = 1.6
lateral_grip = 10.0
turn_rate_deg_per_sec = 58.0
max_steer_angle_deg = 0.0
wheel_radius = 14.0
step_height = 24.0
max_climb_deg = 32.0

[buoyancy]
draft = 26.0
water_max_speed = 240.0
water_accel = 150.0
water_turn_rate = 48.0
water_drag = 1.8
buoyancy_stiffness = 18.0

[suspension]
probes = [[96.0, 36.0], [96.0, -36.0], [-96.0, 36.0], [-96.0, -36.0]]
sag = 5.0
travel = 10.0
droop = 10.0
damping = 0.45
tilt_rate = 8.0

[health]
max_health = 460
default_respawn_ms = 30000

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [64.0, 18.0, 44.0]
eye_offset = [16.0, 0.0, 44.0]
exposed = false
attached_to_turret = false
can_fire_personal_weapon = false
pitch_min_deg = -30.0
pitch_max_deg = 30.0
exit_local_offset = [64.0, 84.0, 20.0]

[render]
model_lod0 = "models/vehicles/test_amtrac_lod0.glb"
"#;

fn test_water_volume(water_z: f32) -> EgwWaterVolume {
    EgwWaterVolume {
        mins: glam::Vec3::new(-4096.0, -4096.0, -512.0),
        maxs: glam::Vec3::new(4096.0, 4096.0, water_z),
        water_z,
        bottom_z: -512.0,
        shader: "textures/liquids_sd/siwa_water".to_owned(),
        fog_color: glam::Vec3::new(0.06, 0.22, 0.28),
        fog_density: 0.0022,
    }
}

#[test]
fn boat_wake_trail_grows_expands_kelvin_width_and_keeps_bow_wings_outside_hull() {
    let def = VehicleDefinition::parse_toml(TEST_BOAT_TOML).expect("valid boat def");
    let spec = def.to_vehicle_spec();
    let dims = BoatWakeHullDims::from_spec(&spec);
    assert!((dims.half_width - 54.0).abs() < 1e-3);
    assert!((dims.bow_x - 168.0).abs() < 1e-3);
    assert!((dims.stern_x - (-168.0)).abs() < 1e-3);

    let mut track = BoatWakeTrack::new(3.0);
    let dt = 0.05;
    let speed = 280.0;
    let mut x = 0.0;
    for _ in 0..40 {
        x += speed * dt;
        let _ = track.step_live(
            LiveBoatSample {
                hull_pos: Vec3::new(x, -20.0, 0.0),
                fwd_xz: Vec3::X,
                right_xz: Vec3::Z,
                water_y: Some(0.0),
                dims,
                destroyed: false,
            },
            dt,
        );
    }

    assert!(
        track.nodes.len() >= 10 && track.nodes.len() <= mesh::MAX_WAKE_NODES,
        "expected growing trail nodes, got {}",
        track.nodes.len()
    );
    let oldest = track.nodes.front().expect("oldest node");
    let newest = track.nodes.back().expect("newest node");
    assert!(
        oldest.half_width() > newest.half_width(),
        "Kelvin V-wake must widen with age ({} vs {})",
        oldest.half_width(),
        newest.half_width()
    );

    let mut bufs = WakeRibbonBuffers::default();
    assert!(track.build_mesh_buffers(&mut bufs, VfxQuality::Ultra));
    assert!(!bufs.positions.is_empty());
    assert_eq!(bufs.positions.len(), bufs.normals.len());
    assert_eq!(bufs.positions.len(), bufs.uvs.len());
    assert_eq!(bufs.positions.len(), bufs.colors.len());
    assert_eq!(bufs.positions.len(), bufs.tangents.len());
    assert_eq!(bufs.indices.len() % 3, 0);

    // Every vertex must sit strictly outside the open hull well (`x in (stern_x, bow_x)`,
    // `|z| < 0.8 * half_width`) so open-well boats never have water planes clipping their decks.
    let anchor = track.anchor_pos;
    for p in &bufs.positions {
        let world = Vec3::from_array(*p) + anchor;
        let rel_x = world.x - x;
        let rel_z = world.z.abs();
        let inside_cockpit = rel_x > dims.stern_x + 2.0
            && rel_x < dims.bow_x - 2.0
            && rel_z < dims.half_width * 0.80;
        assert!(
            !inside_cockpit,
            "wake vertex clipped inside hull cockpit: rel_x={rel_x}, rel_z={rel_z}"
        );
    }
}

#[test]
fn boat_wake_resets_cleanly_on_teleport_and_fades_out_when_detached() {
    let def = VehicleDefinition::parse_toml(TEST_BOAT_TOML).expect("valid boat def");
    let spec = def.to_vehicle_spec();
    let dims = BoatWakeHullDims::from_spec(&spec);

    let mut track = BoatWakeTrack::new(1.0);
    let dt = 0.05;
    for i in 0..20 {
        let _ = track.step_live(
            LiveBoatSample {
                hull_pos: Vec3::new(i as f32 * 14.0, -20.0, 0.0),
                fwd_xz: Vec3::X,
                right_xz: Vec3::Z,
                water_y: Some(0.0),
                dims,
                destroyed: false,
            },
            dt,
        );
    }
    assert!(!track.nodes.is_empty());

    // Large respawn jump clears the old trail instead of stretching across the map.
    let outcome = track.step_live(
        LiveBoatSample {
            hull_pos: Vec3::new(4000.0, -20.0, 0.0),
            fwd_xz: Vec3::X,
            right_xz: Vec3::Z,
            water_y: Some(0.0),
            dims,
            destroyed: false,
        },
        dt,
    );
    assert!(outcome.teleported);
    assert!(track.nodes.is_empty());

    // Rebuild a trail, then detach and advance until all nodes expire.
    for i in 1..15 {
        let _ = track.step_live(
            LiveBoatSample {
                hull_pos: Vec3::new(4000.0 + i as f32 * 14.0, -20.0, 0.0),
                fwd_xz: Vec3::X,
                right_xz: Vec3::Z,
                water_y: Some(0.0),
                dims,
                destroyed: false,
            },
            dt,
        );
    }
    assert!(!track.nodes.is_empty());
    for _ in 0..200 {
        track.step_detached(0.05);
    }
    assert!(track.is_empty());
}

#[test]
fn probe_boat_water_surface_supports_egw_water_volumes_and_ignores_dry_land() {
    let def = VehicleDefinition::parse_toml(TEST_AMTRAC_TOML).expect("valid amtrac def");
    let spec = def.to_vehicle_spec();
    let dims = BoatWakeHullDims::from_spec(&spec);
    let vols = [test_water_volume(0.0)];

    // Floating at Z = -24 (keel submerged beneath water_z = 0.0).
    let in_water = probe_boat_water_surface(
        glam::Vec3::new(100.0, 200.0, -24.0),
        glam::Vec3::X,
        dims,
        spec.hull_mins.z,
        spec.hull_maxs.z,
        None,
        &vols,
    );
    assert_eq!(in_water, Some(0.0));

    // Driven onto a beach at Z = +12 (keel above water_z = 0.0).
    let on_beach = probe_boat_water_surface(
        glam::Vec3::new(100.0, 200.0, 12.0),
        glam::Vec3::X,
        dims,
        spec.hull_mins.z,
        spec.hull_maxs.z,
        None,
        &vols,
    );
    assert_eq!(on_beach, None);

    // Outside water volume XY bounds.
    let dry_inland = probe_boat_water_surface(
        glam::Vec3::new(9000.0, 0.0, -24.0),
        glam::Vec3::X,
        dims,
        spec.hull_mins.z,
        spec.hull_maxs.z,
        None,
        &vols,
    );
    assert_eq!(dry_inland, None);
}

#[test]
fn update_boat_wakes_system_spawns_ribbons_for_boats_skips_tanks_and_splashes_amphibious_entry() {
    let mut reg = VehicleDefRegistry::with_builtins();
    let boat_id = reg.register_from_toml(TEST_BOAT_TOML).expect("boat");
    let amtrac_id = reg.register_from_toml(TEST_AMTRAC_TOML).expect("amtrac");

    let mut client_defs = ClientVehicleDefs::default();
    client_defs.registry = Arc::new(reg);
    client_defs.revision = 1;

    let mut app = App::new();
    app.insert_resource(Time::<()>::default())
        .insert_resource(client_defs)
        .insert_resource(EgwWaterState {
            volumes: vec![test_water_volume(0.0)],
            last_sample: None,
        })
        .init_resource::<BoatWakeState>()
        .init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<BoatWakeMaterial>>()
        .add_message::<SpawnVfxEvent>()
        .add_message::<WaterSplashEvent>()
        .add_systems(PostUpdate, update_boat_wakes_system);

    // Spawn 1 tank (non-floating), 1 moving boat (in water), and 1 amtrac starting on land.
    let tank = app
        .world_mut()
        .spawn((
            VehicleVisualRoot {
                entity_num: 10,
                def_id: VehicleDefId::TANK,
                vehicle_type: VehicleType::Tank,
                destroyed: false,
                team_num: 1,
            },
            Transform::from_xyz(0.0, -20.0, 0.0),
        ))
        .id();
    let boat = app
        .world_mut()
        .spawn((
            VehicleVisualRoot {
                entity_num: 20,
                def_id: boat_id,
                vehicle_type: VehicleType::TransportTruck,
                destroyed: false,
                team_num: 2,
            },
            Transform::from_xyz(0.0, -20.0, 0.0),
        ))
        .id();
    let amtrac = app
        .world_mut()
        .spawn((
            VehicleVisualRoot {
                entity_num: 30,
                def_id: amtrac_id,
                vehicle_type: VehicleType::TransportTruck,
                destroyed: false,
                team_num: 2,
            },
            // Starts dry above water plane (y = +16).
            Transform::from_xyz(0.0, 16.0, 400.0),
        ))
        .id();

    // Advance 12 frames at 20 Hz (`dt = 0.05 s`): tank & boat cruise at 260 u/s, amtrac drives
    // off the beach into the bay on frame 4.
    let mut saw_entry_splash = false;
    let mut saw_wake_spray = false;
    for step in 0..12 {
        app.world_mut()
            .resource_mut::<Time<()>>()
            .advance_by(Duration::from_millis(50));
        let x = step as f32 * 13.0;
        app.world_mut()
            .get_mut::<Transform>(tank)
            .unwrap()
            .translation
            .x = x;
        app.world_mut()
            .get_mut::<Transform>(boat)
            .unwrap()
            .translation
            .x = x;
        let amtrac_y = if step >= 4 { -22.0 } else { 16.0 };
        let mut atf = app.world_mut().get_mut::<Transform>(amtrac).unwrap();
        atf.translation.x = x;
        atf.translation.y = amtrac_y;
        app.update();

        let splash_msgs = app.world().resource::<Messages<WaterSplashEvent>>();
        if splash_msgs.iter_current_update_messages().next().is_some() {
            saw_entry_splash = true;
        }
        let vfx_msgs = app.world().resource::<Messages<SpawnVfxEvent>>();
        if vfx_msgs
            .iter_current_update_messages()
            .any(|ev| matches!(ev, SpawnVfxEvent::BoatWakeSpray { .. }))
        {
            saw_wake_spray = true;
        }
    }
    assert!(
        saw_entry_splash,
        "amphibious water entry should emit splashes"
    );
    assert!(
        saw_wake_spray,
        "cruising boats should emit bow/stern wake spray"
    );

    // Tank must NOT be tracked; boat + amtrac MUST be tracked and have spawned wake ribbons.
    let wake_state = app.world().resource::<BoatWakeState>();
    assert_eq!(wake_state.active_count(), 2);
    let mut ribbon_q = app
        .world_mut()
        .query_filtered::<(&Visibility, &Aabb), With<BoatWakeRibbon>>();
    let ribbons: Vec<_> = ribbon_q.iter(app.world()).collect();
    assert_eq!(
        ribbons.len(),
        2,
        "expected wake ribbons for boat and amtrac"
    );
    for (vis, aabb) in ribbons {
        assert_eq!(*vis, Visibility::Inherited);
        assert!(aabb.half_extents.x > 1.0 && aabb.half_extents.z > 1.0);
    }

    // Despawning the boat detaches its wake cleanly instead of crashing or vanishing instantly.
    app.world_mut().entity_mut(boat).despawn();
    app.world_mut()
        .resource_mut::<Time<()>>()
        .advance_by(Duration::from_millis(50));
    app.update();
    assert_eq!(app.world().resource::<BoatWakeState>().active_count(), 1);
    assert_eq!(app.world().resource::<BoatWakeState>().detached_count(), 1);
}

fn cruising_sample(x: f32, yaw: f32, dims: BoatWakeHullDims) -> LiveBoatSample {
    let (sin, cos) = yaw.sin_cos();
    LiveBoatSample {
        hull_pos: Vec3::new(x, -20.0, 0.0),
        fwd_xz: Vec3::new(cos, 0.0, sin),
        right_xz: Vec3::new(-sin, 0.0, cos),
        water_y: Some(0.0),
        dims,
        destroyed: false,
    }
}

#[test]
fn profiles_distinguish_shallow_skiffs_launches_and_amphibians() {
    let mut spec = VehicleDefinition::parse_toml(TEST_BOAT_TOML)
        .unwrap()
        .to_vehicle_spec();
    let launch = BoatWakeHullDims::from_spec(&spec);
    spec.hull_mins.y = -28.0;
    spec.hull_maxs.y = 28.0;
    spec.buoyancy.as_mut().unwrap().draft = 12.0;
    let skiff = BoatWakeHullDims::from_spec(&spec);
    let amphibian = VehicleDefinition::parse_toml(TEST_AMTRAC_TOML)
        .unwrap()
        .to_vehicle_spec();
    let lvt = BoatWakeHullDims::from_spec(&amphibian);
    for (lighter, heavier) in [(skiff, launch), (launch, lvt)] {
        assert!(lighter.spread_ratio < heavier.spread_ratio);
        assert!(lighter.foam_gain < heavier.foam_gain);
        assert!(lighter.spray_sweep > heavier.spray_sweep);
        assert!(lighter.lifetime_sec < heavier.lifetime_sec);
    }
}

#[test]
fn sampling_keeps_the_stern_attached_and_only_higher_tiers_raise_crests() {
    use bevy::mesh::{Indices, VertexAttributeValues};

    let spec = VehicleDefinition::parse_toml(TEST_BOAT_TOML)
        .unwrap()
        .to_vehicle_spec();
    let dims = BoatWakeHullDims::from_spec(&spec);
    let mut track = BoatWakeTrack::new(0.0);
    for x in [0.0, 40.0, 80.0, 120.0, 160.0] {
        track.step_live(cruising_sample(x, 0.0, dims), 0.1);
    }
    let mut mesh = empty_wake_mesh();
    let mut bufs = WakeRibbonBuffers::default();
    for extra in [0, 1] {
        if extra == 1 {
            // Between samples, the live head adds exactly one row.
            track.step_live(cruising_sample(165.0, 0.0, dims), 0.02);
        }
        for quality in [VfxQuality::Classic, VfxQuality::Enhanced, VfxQuality::Ultra] {
            let stride = if quality == VfxQuality::Classic { 2 } else { 7 };
            let rows = track.nodes.len() + extra;
            assert!(track.build_mesh_buffers(&mut bufs, quality));
            assert_eq!(bufs.positions.len(), rows * stride + 20);
            assert_eq!(bufs.indices.len(), (rows - 1) * (stride - 1) * 6 + 48);
            assert!(
                bufs.indices
                    .iter()
                    .all(|&i| (i as usize) < bufs.positions.len())
            );
            let transom = (rows - 1) * stride..rows * stride;
            assert!(bufs.colors[transom.clone()].iter().all(|c| c[3] > 0.9));
            assert!(bufs.positions[transom].iter().all(|p| p[1].abs() < 1e-5));
            if quality == VfxQuality::Classic {
                assert!(bufs.positions.iter().all(|p| p[1].abs() < 1e-5));
            } else {
                assert!(bufs.positions[stride + 1][1] > 0.0);
                assert!(bufs.positions[stride + 5][1] > 0.0);
                assert!(bufs.positions[stride + 3][1].abs() < 1e-5);
            }

            // Changing quality must reuse the same mesh and transfer the staged allocations.
            let positions = bufs.positions.as_ptr();
            let indices = bufs.indices.as_ptr();
            assert!(bufs.write_to_mesh(&mut mesh).is_some());
            assert!(matches!(mesh.attribute(Mesh::ATTRIBUTE_POSITION),
                Some(VertexAttributeValues::Float32x3(v)) if v.as_ptr() == positions));
            assert!(matches!(mesh.indices(), Some(Indices::U16(v)) if v.as_ptr() == indices));
        }
    }
}

#[test]
fn turning_bias_stays_with_each_shed_row() {
    let spec = VehicleDefinition::parse_toml(TEST_BOAT_TOML)
        .unwrap()
        .to_vehicle_spec();
    let dims = BoatWakeHullDims::from_spec(&spec);
    for sign in [-1.0, 1.0] {
        let mut track = BoatWakeTrack::new(0.0);
        track.step_live(cruising_sample(0.0, 0.0, dims), 0.1);
        track.step_live(cruising_sample(40.0, 0.0, dims), 0.1);
        let turn = track.step_live(cruising_sample(80.0, sign * 0.08, dims), 0.1);
        assert!(turn.turn * sign > 0.0);
        track.step_live(cruising_sample(120.0, 0.0, dims), 0.1);
        let mut bufs = WakeRibbonBuffers::default();
        assert!(track.build_mesh_buffers(&mut bufs, VfxQuality::Enhanced));
        let node = track.nodes[1];
        let (outer, inner) = if sign > 0.0 { (7, 13) } else { (13, 7) };
        let (outer_crest, inner_crest) = if sign > 0.0 { (8, 12) } else { (12, 8) };
        assert!(bufs.positions[outer_crest][1] > bufs.positions[inner_crest][1]);
        let centre = node.pos - track.anchor_pos;
        let width = |i: usize| Vec3::from_array(bufs.positions[i]).distance(centre);
        assert!(width(outer) > width(inner));
        assert!(bufs.colors[outer][1] > bufs.colors[inner][1]);
    }
}

#[test]
fn reversing_breaks_the_strip_immediately_in_both_directions() {
    let spec = VehicleDefinition::parse_toml(TEST_BOAT_TOML)
        .unwrap()
        .to_vehicle_spec();
    let dims = BoatWakeHullDims::from_spec(&spec);
    let mut track = BoatWakeTrack::new(0.0);
    for x in [0.0, 40.0, 80.0, 120.0, 115.0, 75.0, 35.0, 40.0] {
        track.step_live(cruising_sample(x, 0.0, dims), 0.1);
    }
    let mut bufs = WakeRibbonBuffers::default();
    assert!(track.build_mesh_buffers(&mut bufs, VfxQuality::Ultra));
    let breaks: Vec<_> = track
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(i, node)| node.break_before.then_some(i))
        .collect();
    assert_eq!(breaks, [3, 6]);
    for split in breaks {
        let first = (split * 7) as u16;
        for triangle in bufs.indices.as_chunks::<3>().0 {
            assert!(triangle.iter().all(|&i| i < first) || triangle.iter().all(|&i| i >= first));
        }
    }
}
