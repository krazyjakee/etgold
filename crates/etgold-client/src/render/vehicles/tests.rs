use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_net::VehicleNetState;
use etgold_physics::{
    TANK_SPEC, TRANSPORT_TRUCK_SPEC, VehicleDefId, VehicleDefRegistry, VehicleDefinition,
    VehicleType,
};

use super::articulation::*;
use super::assets::*;
use super::fx::{etgfx_effect_name_candidates, resolve_top_mg_tracer_start};
use super::spawn::*;
use crate::bridge::world::LiveEntity;
use crate::hardware_profile::HardwareTier;
use crate::render::coords::et_to_bevy_pos;
use crate::render::models::ModelMaterial;
use crate::render::presets::VisualPreset;

#[test]
fn model_angles_and_vehicle_articulation_preserve_yup_axes() {
    let q_zero = et_model_angles_to_bevy_quat(glam::Vec3::ZERO);
    assert!((q_zero * Vec3::X - Vec3::X).length() < 1e-5);
    assert!((q_zero * Vec3::Y - Vec3::Y).length() < 1e-5);
    assert!((q_zero * Vec3::Z - Vec3::Z).length() < 1e-5);

    // +90 deg yaw (ET North = +Y) maps local +X nose to Bevy -Z.
    let q_north = et_model_angles_to_bevy_quat(glam::Vec3::new(0.0, 90.0, 0.0));
    assert!((q_north * Vec3::X - Vec3::NEG_Z).length() < 1e-5);

    let net = VehicleNetState {
        entity_num: 512,
        vehicle_type_id: VehicleType::Tank.to_wire_u8(),
        origin: glam::Vec3::new(100.0, 200.0, 32.0),
        hull_angles: glam::Vec3::new(0.0, 90.0, 0.0),
        turret_yaw: 180.0,
        turret_pitch: -15.0,
        top_mg_yaw: 270.0,
        top_mg_pitch: -30.0,
        wheel_spin_deg: 45.0,
        steer_angle_deg: 15.0,
        ..Default::default()
    };
    let xforms = vehicle_part_transforms(&net);
    assert_eq!(xforms.hull.translation, Vec3::new(100.0, 32.0, -200.0));
    assert!((xforms.turret_local.rotation * Vec3::X - Vec3::NEG_Z).length() < 1e-4);
    assert!((xforms.barrel_local.rotation * Vec3::X).y > 0.2);

    // Track motion follows forward speed and neutral-steer turning cleanly.
    assert_eq!(
        compute_track_motion(120.0, 0.0),
        (TrackMotion::Forward, TrackMotion::Forward)
    );
    assert_eq!(
        compute_track_motion(-60.0, 0.0),
        (TrackMotion::Backward, TrackMotion::Backward)
    );
    assert_eq!(
        compute_track_motion(0.0, -1.0),
        (TrackMotion::Forward, TrackMotion::Backward)
    );
    assert_eq!(
        compute_track_motion(0.0, 0.0),
        (TrackMotion::Idle, TrackMotion::Idle)
    );
}

#[test]
fn crew_reanchor_and_planted_wheels_follow_the_right_frames() {
    let raw_origin = glam::Vec3::new(100.0, 0.0, 0.0);
    let drawn_origin = glam::Vec3::new(110.0, 0.0, 4.0);
    let drawn_angles = glam::Vec3::new(3.0, 90.0, -2.0);
    let from = hull_transform(raw_origin, glam::Vec3::ZERO);
    let to = hull_transform(drawn_origin, drawn_angles);
    // A rider 50 units forward / 80 up keeps that seat offset on the drawn hull.
    let mut rider = Transform::from_translation(et_to_bevy_pos(glam::Vec3::new(150.0, 0.0, 80.0)));
    reanchor(&mut rider, &from, &to);
    let expected = et_to_bevy_pos(etgold_physics::vehicle_local_to_world(
        drawn_origin,
        drawn_angles,
        glam::Vec3::new(50.0, 0.0, 80.0),
    ));
    assert!((rider.translation - expected).length() < 1e-3, "{rider:?}");
    let mut still = Transform::from_translation(Vec3::new(1.0, 2.0, 3.0));
    reanchor(&mut still, &from, &from);
    assert!((still.translation - Vec3::new(1.0, 2.0, 3.0)).length() < 1e-5);

    // A wheel hub posed in the bouncing body's space lands where the chassis puts it.
    let chassis = hull_transform(drawn_origin, glam::Vec3::new(0.0, 90.0, 0.0));
    let (rot, offset) = chassis_in_body_space(&to, &chassis);
    let hub = Vec3::new(72.0, 20.0, 38.0);
    let via_body = to.transform_point(offset + rot * hub);
    assert!((via_body - chassis.transform_point(hub)).length() < 1e-3);
    let (rot, offset) = chassis_in_body_space(&chassis, &chassis);
    assert!(offset.length() < 1e-5 && rot.angle_between(Quat::IDENTITY) < 1e-4);
}

#[test]
fn vehicle_glb_lod1_paths_and_distance_thresholds_scale_with_tier_and_hysteresis() {
    assert_eq!(
        vehicle_glb_path(VehicleType::Tank, VehicleGlbLod::Lod0),
        TANK_SPEC.model_path
    );
    assert_eq!(
        vehicle_glb_path(VehicleType::Tank, VehicleGlbLod::Lod1),
        TANK_SPEC.lod1_model_path
    );
    assert_eq!(
        vehicle_glb_path(VehicleType::TransportTruck, VehicleGlbLod::Lod0),
        TRANSPORT_TRUCK_SPEC.model_path
    );
    assert_eq!(
        vehicle_glb_path(VehicleType::TransportTruck, VehicleGlbLod::Lod1),
        TRANSPORT_TRUCK_SPEC.lod1_model_path
    );

    let low = vehicle_lod1_distance_for_tier(HardwareTier::Low);
    let mid = vehicle_lod1_distance_for_tier(HardwareTier::Mid);
    let high = vehicle_lod1_distance_for_tier(HardwareTier::High);
    assert!(low < mid && mid < high);

    // Near vehicle stays LOD0; crossing `low` switches to LOD1.
    assert_eq!(
        select_vehicle_glb_lod(low - 1.0, low, VehicleGlbLod::Lod0, true),
        VehicleGlbLod::Lod0
    );
    assert_eq!(
        select_vehicle_glb_lod(low, low, VehicleGlbLod::Lod0, true),
        VehicleGlbLod::Lod1
    );

    // Hysteresis keeps LOD1 active until clearly inside `low - VEHICLE_LOD1_HYSTERESIS`.
    assert_eq!(
        select_vehicle_glb_lod(low - 32.0, low, VehicleGlbLod::Lod1, true),
        VehicleGlbLod::Lod1
    );
    assert_eq!(
        select_vehicle_glb_lod(
            low - VEHICLE_LOD1_HYSTERESIS - 1.0,
            low,
            VehicleGlbLod::Lod1,
            true
        ),
        VehicleGlbLod::Lod0
    );

    // Missing LOD1 asset or invalid distance safely degrades to LOD0.
    assert_eq!(
        select_vehicle_glb_lod(low * 4.0, low, VehicleGlbLod::Lod0, false),
        VehicleGlbLod::Lod0
    );
    assert_eq!(
        select_vehicle_glb_lod(f32::NAN, low, VehicleGlbLod::Lod1, true),
        VehicleGlbLod::Lod0
    );
}

#[test]
fn parked_vehicle_transform_guard_suppresses_sub_epsilon_jitter_and_quat_sign_flip() {
    #[derive(Resource, Default)]
    struct NextTransform(Option<Transform>);

    #[derive(Resource, Default)]
    struct ChangedCount(usize);

    fn apply_next(next: Res<NextTransform>, mut q: Query<&mut Transform>) {
        if let Some(target) = next.0 {
            for tf in &mut q {
                set_transform_if_changed(tf, target);
            }
        }
    }

    fn count_changed(q: Query<(), Changed<Transform>>, mut count: ResMut<ChangedCount>) {
        count.0 = q.iter().count();
    }

    let mut app = App::new();
    app.init_resource::<NextTransform>()
        .init_resource::<ChangedCount>()
        .add_systems(Update, (apply_next, count_changed).chain());

    let base = Transform {
        translation: Vec3::new(128.0, 20.0, -64.0),
        rotation: Quat::from_rotation_y(0.75_f32).normalize(),
        scale: Vec3::ONE,
    };
    let ent = app.world_mut().spawn(base).id();
    // Initial spawn counts as changed on the first tick.
    app.update();
    assert_eq!(app.world().resource::<ChangedCount>().0, 1);

    // Identical transform, sub-epsilon position jitter, and negated identical quaternion (-q)
    // must not trigger Bevy change detection.
    let jittered_flipped = Transform {
        translation: base.translation + Vec3::new(1e-5, -1e-5, 1e-5),
        rotation: -base.rotation,
        scale: Vec3::ONE,
    };
    app.world_mut().resource_mut::<NextTransform>().0 = Some(jittered_flipped);
    app.update();
    assert_eq!(app.world().resource::<ChangedCount>().0, 0);

    // Real motion updates the transform and triggers change detection.
    let moved = Transform {
        translation: base.translation + Vec3::new(2.0, 0.0, 0.0),
        rotation: Quat::from_rotation_y(0.80_f32).normalize(),
        scale: Vec3::ONE,
    };
    app.world_mut().resource_mut::<NextTransform>().0 = Some(moved);
    app.update();
    assert_eq!(app.world().resource::<ChangedCount>().0, 1);
    assert_eq!(*app.world().get::<Transform>(ent).unwrap(), moved);
}

#[test]
fn rider_entity_cache_resolves_seated_riders_without_full_scan_on_steady_frames() {
    #[derive(Resource, Default)]
    struct RiderTestState {
        scratch: VehicleSyncScratch,
        scanned: bool,
    }

    fn resolve_system(
        mut state: ResMut<RiderTestState>,
        live: Query<(Entity, &LiveEntity)>,
        added: Query<(Entity, &LiveEntity), Added<LiveEntity>>,
    ) {
        state.scanned = resolve_rider_entities(&mut state.scratch, &live, &added);
    }

    let mut app = App::new();
    app.init_resource::<RiderTestState>()
        .add_systems(Update, resolve_system);

    // Populate many unrelated non-rider LiveEntities alongside one remote rider (client 7),
    // then advance a tick so `Added<LiveEntity>` is no longer set when the riders enter.
    for num in 20..120 {
        app.world_mut().spawn(LiveEntity { entity_num: num });
    }
    let remote_rider = app.world_mut().spawn(LiveEntity { entity_num: 7 }).id();
    app.update();
    assert!(!app.world().resource::<RiderTestState>().scanned);

    // Seat remote rider (7) and first-person local driver (0, currently has no LiveEntity).
    {
        let mut state = app.world_mut().resource_mut::<RiderTestState>();
        state.scratch.riders.insert(7, (512, false));
        state.scratch.riders.insert(0, (512, true));
    }

    // Frame 1: initial cold lookup scans once to populate both entries.
    app.update();
    {
        let state = app.world().resource::<RiderTestState>();
        let entities = &state.scratch.rider_entities;
        assert!(state.scanned);
        assert_eq!(entities.get(&7), Some(&Some(remote_rider)));
        assert_eq!(entities.get(&0), Some(&None));
    }

    // Frame 2: steady state skips scanning `live_entities` even with an unspawned 1P rider.
    app.update();
    assert!(!app.world().resource::<RiderTestState>().scanned);

    // Frame 3: local driver switches to 3P -> `Added<LiveEntity>` updates cache without scan.
    let local_rider = app.world_mut().spawn(LiveEntity { entity_num: 0 }).id();
    app.update();
    {
        let state = app.world().resource::<RiderTestState>();
        let entities = &state.scratch.rider_entities;
        assert!(!state.scanned);
        assert_eq!(entities.get(&0), Some(&Some(local_rider)));
    }

    // Frame 4: remote rider despawns -> invalid handle detected once, then steady again.
    app.world_mut().entity_mut(remote_rider).despawn();
    app.update();
    {
        let state = app.world().resource::<RiderTestState>();
        assert!(state.scanned);
        assert_eq!(state.scratch.rider_entities.get(&7), Some(&None));
    }
    app.update();
    assert!(!app.world().resource::<RiderTestState>().scanned);
}

#[test]
fn vehicle_visual_assets_invalidates_on_map_epoch_and_preset_change() {
    let mut world = World::new();
    let r1 = world.spawn_empty().id();
    let r2 = world.spawn_empty().id();
    let r3 = world.spawn_empty().id();

    let make_rig = |root: Entity| SpawnedVehicleRig {
        root,
        def_id: VehicleDefId::TANK,
        is_stock_md3: false,
        respawn_on_team: false,
        glb_lods: None,
        turret: None,
        turret_pivot_bevy: Vec3::ZERO,
        barrel: None,
        top_mg: None,
        top_mg_on_hull: false,
        top_mg_gun: None,
        wheels: Vec::new(),
        hull_mesh_entities: Vec::new(),
        track_surfaces: Vec::new(),
        last_hull_yaw: 0.0,
        destroyed: false,
        team_num: 1,
    };

    let mut assets = VehicleVisualAssets::default();
    assert!(
        assets
            .sync_gpu_state(0x100, 0x200, 1, VisualPreset::EtGold)
            .is_empty()
    );
    let stock_key = StockModelKey {
        def_id: VehicleDefId::TANK,
        is_axis: true,
        destroyed: false,
    };
    let glb_key = GlbModelKey {
        def_id: VehicleDefId::TANK,
        lod: VehicleGlbLod::Lod0,
        destroyed: false,
    };
    assets.stock_md3.insert(stock_key, None);
    assets.glb.insert(glb_key, None);
    assets.spawned.insert(10, make_rig(r1));
    assets.motion.insert(10, RenderedVehicleMotion::default());

    // Identical state keeps caches and spawned rigs untouched.
    assert!(
        assets
            .sync_gpu_state(0x100, 0x200, 1, VisualPreset::EtGold)
            .is_empty()
    );
    assert_eq!(assets.stock_md3.len(), 1);
    assert_eq!(assets.glb.len(), 1);
    assert_eq!(assets.spawned.len(), 1);

    // `vid_restart` (texture_epoch change) clears GPU caches and returns spawned roots while
    // preserving motion smoothing on the same map.
    let despawned = assets.sync_gpu_state(0x100, 0x200, 2, VisualPreset::EtGold);
    assert_eq!(despawned, vec![r1]);
    assert!(assets.stock_md3.is_empty());
    assert!(assets.glb.is_empty());
    assert_eq!(assets.motion.len(), 1);

    // Preset switch invalidates GPU caches and respawns active rigs.
    assets.stock_md3.insert(stock_key, None);
    assets.spawned.insert(10, make_rig(r2));
    let despawned = assets.sync_gpu_state(0x100, 0x200, 2, VisualPreset::Classic);
    assert_eq!(despawned, vec![r2]);
    assert!(assets.stock_md3.is_empty());

    // Map change invalidates GPU caches, despawns rigs, and clears motion state.
    assets.glb.insert(glb_key, None);
    assets.spawned.insert(10, make_rig(r3));
    let despawned = assets.sync_gpu_state(0x100, 0x300, 2, VisualPreset::Classic);
    assert_eq!(despawned, vec![r3]);
    assert!(assets.glb.is_empty());
    assert!(assets.motion.is_empty());
}

#[test]
fn small_vehicle_subparts_carry_not_shadow_caster() {
    use bevy::ecs::world::CommandQueue;

    let mut world = World::new();
    let mut meshes = Assets::<Mesh>::default();
    let mut materials = Assets::<StandardMaterial>::default();
    let mut q3_materials = Assets::<crate::render::material::Q3EnhancedMaterial>::default();
    let settings = crate::render::presets::RenderSettings::default();
    let mut assets = VehicleVisualAssets::default();
    assets.ensure_initialized(&mut meshes, &mut materials, &mut q3_materials, &settings);

    let net = VehicleNetState {
        entity_num: 42,
        vehicle_type_id: VehicleType::Tank.to_wire_u8(),
        team_num: 1,
        ..Default::default()
    };
    let xforms = vehicle_part_transforms(&net);

    // 1) Fallback cuboid tank: barrel and top_mg children omit shadow casting.
    let mut queue = CommandQueue::default();
    let mut commands = Commands::new(&mut queue, &world);
    let rig = spawn_vehicle_rig(&mut commands, &assets, &net, VehicleType::Tank, &xforms);
    queue.apply(&mut world);
    let barrel = rig.barrel.expect("barrel pivot");
    let top_mg = rig.top_mg.expect("top_mg pivot");
    let barrel_children: Vec<Entity> = world
        .get::<Children>(barrel)
        .expect("barrel children")
        .iter()
        .collect();
    let mg_children: Vec<Entity> = world
        .get::<Children>(top_mg)
        .expect("top_mg children")
        .iter()
        .collect();
    assert!(
        barrel_children
            .iter()
            .all(|&e| world.get::<NotShadowCaster>(e).is_some())
    );
    assert!(
        mg_children
            .iter()
            .all(|&e| world.get::<NotShadowCaster>(e).is_some())
    );
    assert!(
        rig.hull_mesh_entities
            .iter()
            .all(|&e| world.get::<NotShadowCaster>(e).is_none())
    );

    // 2) Stock MD3 vehicle: cogwheels and top MG parts carry NotShadowCaster; hull casts.
    let mesh = meshes.add(Cuboid::new(1.0, 1.0, 1.0));
    let mat = ModelMaterial::Standard(materials.add(StandardMaterial::default()));
    let stock = StockMd3VehicleModel {
        hull_parts: vec![
            StockSurfacePart {
                mesh: mesh.clone(),
                material: mat.clone(),
                track_anim: None,
                casts_shadow: true,
            },
            StockSurfacePart {
                mesh: mesh.clone(),
                material: mat.clone(),
                track_anim: None,
                casts_shadow: false,
            },
        ],
        hull_offset_bevy: Vec3::ZERO,
        turret_parts: vec![(mesh.clone(), mat.clone())],
        turret_pivot_bevy: Vec3::ZERO,
        mg_base_parts: vec![(mesh.clone(), mat.clone())],
        mg_base_offset_bevy: Vec3::ZERO,
        mg_nest_parts: vec![(mesh.clone(), mat.clone())],
        mg_nest_pivot_bevy: Vec3::ZERO,
        mg_gun_parts: vec![(mesh, mat)],
        mg_gun_pivot_bevy: Vec3::ZERO,
        mg_on_hull: false,
        full_turret: true,
        wheels: [None, None, None, None],
    };
    let mut queue = CommandQueue::default();
    let mut commands = Commands::new(&mut queue, &world);
    let md3_rig = spawn_stock_md3_vehicle_rig(
        &mut commands,
        &stock,
        &net,
        VehicleDefId::TANK,
        VehicleType::Tank,
        &xforms,
        true,
    );
    queue.apply(&mut world);
    let mg_nest = md3_rig.top_mg.expect("mg nest");
    let mg_gun = md3_rig.top_mg_gun.expect("mg gun");
    for node in [mg_nest, mg_gun] {
        let children: Vec<Entity> = world
            .get::<Children>(node)
            .expect("mg children")
            .iter()
            .collect();
        assert!(
            children
                .iter()
                .filter(|&&e| world.get::<Mesh3d>(e).is_some())
                .all(|&e| world.get::<NotShadowCaster>(e).is_some())
        );
    }
    // Exactly 1 hull surface (hull armor) casts shadows; cogwheels has NotShadowCaster.
    let root_meshes: Vec<Entity> = world
        .get::<Children>(md3_rig.root)
        .expect("root children")
        .iter()
        .filter(|&e| world.get::<Mesh3d>(e).is_some())
        .collect();
    assert_eq!(root_meshes.len(), 2);
    let non_casters = root_meshes
        .iter()
        .filter(|&&e| world.get::<NotShadowCaster>(e).is_some())
        .count();
    assert_eq!(non_casters, 1);
}

#[test]
fn custom_vehicle_render_paths_nodes_and_etgfx_hooks_resolve_data_driven() {
    const CUSTOM_ARMORED_CAR_TOML: &str = r#"
schema_version = 1
name = "sdkfz_222"
display_name = "Sd.Kfz. 222"
class = "wheeled"

[hull]
mins = [-84.0, -38.0, 0.0]
maxs = [84.0, 38.0, 74.0]
ground_clearance = 16.0

[handling]
max_forward_speed = 460.0
max_reverse_speed = 140.0
acceleration = 300.0
brake_decel = 420.0
rolling_drag = 1.25
lateral_grip = 8.5
turn_rate_deg_per_sec = 76.0
max_steer_angle_deg = 32.0
wheel_radius = 18.0
step_height = 22.0
max_climb_deg = 30.0

[suspension]
probes = [[60.0, 30.0], [60.0, -30.0], [-60.0, 30.0], [-60.0, -30.0]]
sag = 7.0
travel = 11.0
droop = 10.0
damping = 0.42
tilt_rate = 10.0

[health]
max_health = 240

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [18.0, 0.0, 34.0]
eye_offset = [0.0, 0.0, 22.0]
exposed = false
pitch_min_deg = -25.0
pitch_max_deg = 25.0
exit_local_offset = [18.0, 68.0, 0.0]

[[seats]]
label = "Pedestal MG"
role = "gunner"
attach_tag = "tag_seat_top_mg"
local_offset = [-12.0, 0.0, 56.0]
eye_offset = [0.0, 0.0, 20.0]
exposed = true
weapon_slot = "top_mg"
pitch_min_deg = -55.0
pitch_max_deg = 15.0
exit_local_offset = [-12.0, -68.0, 0.0]

[weapons.top_mg]
pivot_offset = [-8.0, 0.0, 66.0]
fire_interval_ms = 85
damage = 22
heat_per_shot = 10
cool_per_sec = 65.0

[render]
model_lod0 = "models/vehicles/sdkfz_222_lod0.glb"
model_lod1 = "models/vehicles/sdkfz_222_lod1.glb"
damaged_model = "models/vehicles/sdkfz_222_wreck.glb"
hull_node = "car_hull"
turret_node = "car_turret"
barrel_node = "car_20mm"
top_mg_node = "car_mg_mount"
track_nodes = ["side_track_left", "side_track_right"]
wheel_nodes = ["hub_fl", "hub_fr", "hub_ml", "hub_mr", "hub_rl", "hub_rr"]
steerable_wheel_nodes = ["hub_fl", "hub_fr"]

[effects]
exhaust = "effects/sdkfz_exhaust.etgfx"
damaged_smoke = "effects/sdkfz_smoke.etgfx"
destruction = "effects/sdkfz_boom.etgfx"
"#;

    let def = VehicleDefinition::parse_toml(CUSTOM_ARMORED_CAR_TOML).expect("valid custom def");
    let spec = def.to_vehicle_spec();

    let intact = resolve_vehicle_render_paths(&def, 1, false);
    assert_eq!(intact.legacy_stock_type, None);
    assert_eq!(intact.custom_md3_hull, None);
    assert_eq!(
        intact.glb_lod0.as_deref(),
        Some("models/vehicles/sdkfz_222_lod0.glb")
    );
    assert_eq!(
        intact.glb_lod1.as_deref(),
        Some("models/vehicles/sdkfz_222_lod1.glb")
    );
    assert!(intact.distinct_damaged_model);

    let wreck = resolve_vehicle_render_paths(&def, 1, true);
    assert_eq!(
        wreck.glb_lod0.as_deref(),
        Some("models/vehicles/sdkfz_222_wreck.glb")
    );
    assert_eq!(wreck.glb_lod1, None);
    assert_eq!(
        vehicle_glb_path_for_def(&def, VehicleGlbLod::Lod1, false),
        Some("models/vehicles/sdkfz_222_lod1.glb")
    );
    assert_eq!(
        vehicle_glb_path_for_def(&def, VehicleGlbLod::Lod0, true),
        Some("models/vehicles/sdkfz_222_wreck.glb")
    );

    // Custom glTF node classification supports custom turret/barrel/MG, 6 wheels, and tracks.
    assert_eq!(
        classify_glb_node("car_turret", &def.render),
        RigGroup::Turret
    );
    assert_eq!(classify_glb_node("car_20mm", &def.render), RigGroup::Barrel);
    assert_eq!(
        classify_glb_node("car_mg_mount", &def.render),
        RigGroup::TopMg
    );
    assert_eq!(
        classify_glb_node("hub_fl", &def.render),
        RigGroup::Wheel {
            index: 0,
            steerable: true
        }
    );
    assert_eq!(
        classify_glb_node("hub_rr", &def.render),
        RigGroup::Wheel {
            index: 5,
            steerable: false
        }
    );
    assert_eq!(
        classify_glb_node("side_track_left", &def.render),
        RigGroup::TrackLeft
    );
    assert_eq!(
        classify_glb_node("side_track_right", &def.render),
        RigGroup::TrackRight
    );

    // Turretless pedestal MG uses hull yaw as base and the spec's `top_mg_pivot_offset`.
    let net = VehicleNetState {
        entity_num: 900,
        vehicle_type_id: 3,
        hull_angles: glam::Vec3::new(0.0, 90.0, 0.0),
        top_mg_yaw: 180.0,
        top_mg_pitch: -10.0,
        ..Default::default()
    };
    let xforms = vehicle_part_transforms_for_spec(&net, &spec);
    assert_eq!(
        xforms.top_mg_local.translation,
        et_to_bevy_pos(spec.top_mg_pivot_offset)
    );
    // Built-in Tank keeps legacy Churchill stock MD3 path selection untouched.
    let reg = VehicleDefRegistry::with_builtins();
    let tank_def = reg.get(VehicleDefId::TANK).expect("tank def");
    let tank_paths = resolve_vehicle_render_paths(tank_def, 2, false);
    assert_eq!(tank_paths.legacy_stock_type, Some(VehicleType::Tank));

    // `.etgfx` effect path stem extraction works cleanly.
    assert_eq!(
        etgfx_effect_name_candidates("effects/sdkfz_exhaust.etgfx"),
        ("sdkfz_exhaust", "effects/sdkfz_exhaust.etgfx")
    );
}

#[test]
fn stock_team_vehicles_resolve_distinct_allied_and_axis_models() {
    use etgold_physics::vehicle::definition::STOCK_TEAM_VEHICLE_DEFS;

    let mut reg = VehicleDefRegistry::with_builtins();
    for (_, toml) in STOCK_TEAM_VEHICLE_DEFS {
        reg.register_from_toml(toml).expect("stock team def");
    }
    let def = |name: &str| {
        let id = reg.id_by_name(name).expect("registered");
        reg.get(id).expect("def")
    };

    // Built-in tank: the stock rig keeps its team camo paths (Axis Churchill "oasis").
    let tank = reg.get(VehicleDefId::TANK).expect("tank def");
    let axis_tank_paths = resolve_vehicle_render_paths(tank, 1, false);
    assert_eq!(
        axis_tank_paths.stock_rig_hull.as_deref(),
        Some("models/mapobjects/tanks_sd/churchhill_oasis.md3")
    );
    let wreck = resolve_vehicle_render_paths(tank, 1, true);
    assert_eq!(
        wreck.stock_rig_hull.as_deref(),
        Some("models/mapobjects/tanks_sd/churchhill_broken_oasis.md3")
    );

    // Allied Churchill: articulated stock rig.
    let allied_tank = resolve_vehicle_render_paths(def("allied_tank"), 2, false);
    assert_eq!(allied_tank.legacy_stock_type, Some(VehicleType::Tank));
    assert_eq!(
        allied_tank.stock_rig_hull.as_deref(),
        Some("models/mapobjects/tanks_sd/churchhill.md3")
    );

    // Axis Jagdpanther: stock `.md3` hull + gun mount through the custom `.md3` path.
    let axis_tank = resolve_vehicle_render_paths(def("axis_tank"), 1, false);
    assert_eq!(axis_tank.legacy_stock_type, None);
    assert_eq!(
        axis_tank.custom_md3_hull.as_deref(),
        Some("models/mapobjects/tanks_sd/jagdpanther_africa_body.md3")
    );
    assert_eq!(
        axis_tank.custom_md3_turret.as_deref(),
        Some("models/mapobjects/tanks_sd/jagdpanther_africa_turret.md3")
    );
    let jagd_wreck = resolve_vehicle_render_paths(def("axis_tank"), 1, true);
    assert_eq!(
        jagd_wreck.custom_md3_hull.as_deref(),
        Some("models/mapobjects/tanks_sd/jagdpanther_damaged_body.md3")
    );

    // Trucks: flatbed vs high-sided Opel Blitz on the articulated Blitz rig.
    let allied_truck = resolve_vehicle_render_paths(def("allied_truck"), 2, false);
    let axis_truck = resolve_vehicle_render_paths(def("axis_truck"), 1, false);
    for paths in [&allied_truck, &axis_truck] {
        assert_eq!(paths.legacy_stock_type, Some(VehicleType::TransportTruck));
    }
    assert_eq!(
        allied_truck.stock_rig_hull.as_deref(),
        Some("models/mapobjects/blitz_sd/blitzbody2.md3")
    );
    assert_eq!(
        axis_truck.stock_rig_hull.as_deref(),
        Some("models/mapobjects/blitz_sd/blitzbody.md3")
    );
}

#[test]
fn seated_crew_sit_on_the_drawn_hull_seat_whatever_their_own_origin() {
    let registry = VehicleDefRegistry::with_builtins();
    let spec = registry
        .get_spec(VehicleDefId::TRANSPORT_TRUCK)
        .expect("builtin truck");
    let (seat_index, seat) = spec
        .seats
        .iter()
        .enumerate()
        .find(|(_, seat)| !seat.attached_to_turret)
        .expect("hull-mounted seat");
    let seat_index = u8::try_from(seat_index).expect("seat index");
    let mut drawn = etgold_physics::VehicleMoveState::spawn(
        VehicleType::TransportTruck,
        glam::Vec3::new(512.0, -64.0, 32.0),
        135.0,
        0,
    );
    // Sprung body pitched and rolled on rough ground.
    drawn.hull_angles = glam::Vec3::new(4.0, 135.0, -3.0);

    let on_hull = seat_translation_on_hull(&drawn, spec, seat_index);
    let on_hull = on_hull.expect("seat pose");
    let expected = hull_transform(drawn.origin, drawn.hull_angles)
        .transform_point(et_to_bevy_pos(seat.local_offset));
    assert!(
        (on_hull - expected).length() < 1e-2,
        "{on_hull} vs {expected}"
    );
    assert!(seat_translation_on_hull(&drawn, spec, 200).is_none());
}

#[test]
fn first_person_top_mg_tracer_uses_viewmodel_muzzle_and_clamps_point_blank() {
    let eye = Vec3::new(0.0, 128.0, 0.0);
    let fp_muzzle = Vec3::new(112.0, 110.0, 9.0);
    let world_muzzle = Vec3::new(18.0, 96.0, 0.0);
    let far_impact = Vec3::new(600.0, 128.0, 0.0);
    let close_impact = Vec3::new(40.0, 128.0, 0.0);
    let anchors = crate::render::weapons::MuzzleAnchors {
        first_person: Some((3, fp_muzzle, Vec3::X)),
        ..Default::default()
    };

    // Normal first-person shot starts at the viewmodel `tag_flash` anchor.
    let fp_start =
        resolve_top_mg_tracer_start(true, 3, Some(&anchors), Some(eye), world_muzzle, far_impact);
    assert_eq!(fp_start, fp_muzzle);

    // Point-blank shot closer than the uncompressed viewmodel muzzle stays on the
    // `eye -> fp_muzzle` screen ray and strictly in front of the impact.
    let close_start = resolve_top_mg_tracer_start(
        true,
        3,
        Some(&anchors),
        Some(eye),
        world_muzzle,
        close_impact,
    );
    assert!(
        close_start.x < close_impact.x,
        "point-blank tracer must start ahead of impact: {close_start} vs {close_impact}"
    );
    let ray_a = (fp_muzzle - eye).normalize();
    let ray_b = (close_start - eye).normalize();
    assert!(
        ray_a.dot(ray_b) > 0.9999,
        "clamped start must lie on the exact barrel-tip screen ray: {ray_a} vs {ray_b}"
    );

    // Third-person, other client, or hidden viewmodel (`cg_drawGun 0`) falls back to world muzzle.
    assert_eq!(
        resolve_top_mg_tracer_start(
            false,
            3,
            Some(&anchors),
            Some(eye),
            world_muzzle,
            far_impact
        ),
        world_muzzle
    );
    assert_eq!(
        resolve_top_mg_tracer_start(true, 4, Some(&anchors), Some(eye), world_muzzle, far_impact),
        world_muzzle
    );
    assert_eq!(
        resolve_top_mg_tracer_start(true, 3, None, Some(eye), world_muzzle, far_impact),
        world_muzzle
    );
}
