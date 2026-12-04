use super::*;
use crate::audio::cache::SoundCache;
use crate::audio::channels::SOUND_RANGE_DEFAULT;
use crate::audio::scripts::AudioRng;
use bevy::prelude::*;
use bevy_seedling::prelude::SpatialListener3D;

fn tick_steps(
    model: &mut EngineAudioModel,
    steps: usize,
    input: EngineTickInput,
) -> EngineMixOutput {
    let mut out = model.tick(input);
    for _ in 1..steps {
        out = model.tick(input);
    }
    out
}

#[test]
fn classifies_stock_and_custom_vehicle_engine_loops_and_ignores_non_engine_cues() {
    let tank_idle =
        classify_vehicle_engine_loop("sound/vehicles/tank/tank_idle.wav").expect("stock tank idle");
    assert_eq!(tank_idle.archetype, VehicleAudioArchetype::Tank);
    assert_eq!(tank_idle.idle_path, SOUND_TANK_IDLE);
    assert_eq!(tank_idle.move_path.as_deref(), Some(SOUND_TANK_MOVE));
    assert!(!tank_idle.is_move_hint);

    let tank_move = classify_vehicle_engine_loop("Sound\\Vehicles\\Tank\\TANK_MOVE.WAV")
        .expect("stock tank move");
    assert_eq!(tank_move.archetype, VehicleAudioArchetype::Tank);
    assert_eq!(tank_move.idle_path, SOUND_TANK_IDLE);
    assert_eq!(tank_move.move_path.as_deref(), Some(SOUND_TANK_MOVE));
    assert!(tank_move.is_move_hint);

    let truck = classify_vehicle_engine_loop("sound/vehicles/truck/truck_move.wav")
        .expect("stock truck move");
    assert_eq!(truck.archetype, VehicleAudioArchetype::Truck);
    assert_eq!(truck.idle_path, SOUND_TRUCK_IDLE);
    assert_eq!(truck.move_path.as_deref(), Some(SOUND_TRUCK_MOVE));

    let custom_pair = classify_vehicle_engine_loop("sound/vehicles/jeep/jeep_idle.wav")
        .expect("custom vehicle pair");
    assert_eq!(custom_pair.archetype, VehicleAudioArchetype::Generic);
    assert_eq!(custom_pair.idle_path, "sound/vehicles/jeep/jeep_idle.wav");
    assert_eq!(
        custom_pair.move_path.as_deref(),
        Some("sound/vehicles/jeep/jeep_move.wav")
    );

    let single = classify_vehicle_engine_loop("sound/vehicles/tug/tug_loop.wav")
        .expect("single-file classic tug loop");
    assert_eq!(single.archetype, VehicleAudioArchetype::Generic);
    assert_eq!(single.idle_path, "sound/vehicles/tug/tug_loop.wav");
    assert_eq!(single.move_path, None);

    for non_engine in [
        "sound/vehicles/tank/tank_fire.wav",
        "sound/vehicles/tank/tank_turret_spin.wav",
        "sound/vehicles/tank/tank_revup.wav",
        "sound/vehicles/tank/tank_revdown.wav",
        "sound/vehicles/misc/20mm_fire.wav",
        "sound/world/generator.wav",
        "sound/weapons/flamethrower/flame_fire.wav",
    ] {
        assert!(
            classify_vehicle_engine_loop(non_engine).is_none(),
            "{non_engine} must not be classified as an engine loop"
        );
    }

    assert_eq!(
        classify_vehicle_rev_cue("sound/vehicles/tank/tank_revup.wav"),
        Some(VehicleRevCue::RevUp)
    );
    assert_eq!(
        classify_vehicle_rev_cue("sound/vehicles/truck/truck_revdown.wav"),
        Some(VehicleRevCue::RevDown)
    );
    assert_eq!(
        classify_vehicle_rev_cue("sound/vehicles/tank/tank_move.wav"),
        None
    );
}

#[test]
fn engine_fades_smoothly_on_start_idle_grace_and_shutdown() {
    let mut model = EngineAudioModel::new(VehicleAudioArchetype::Tank, false, 512);
    let base = EngineTickInput {
        dt: 0.02,
        active_demand: true,
        destroyed: false,
        speed_qu: 0.0,
        yaw_rate_deg_per_sec: 0.0,
        server_move_hint: None,
        volume_scale: 1.0,
        enclosed_first_person: false,
        doppler_factor: 1.0,
    };

    // First frame ramps in smoothly from near zero and emits cold-start revup.
    let first = model.tick(base);
    assert!(first.trigger_revup, "cold start should fire revup");
    assert!(first.idle_gain > 0.0 && first.idle_gain < 0.2);
    assert!(!first.is_silent);

    // After ~0.4 s, envelope is fully settled at 1.0.
    let settled = tick_steps(&mut model, 25, base);
    assert!((model.envelope() - 1.0).abs() < 1e-4);
    assert!(settled.idle_gain > 0.35);

    // Drop demand: Native vehicle holds idle grace (~2.8 s) rather than cutting abruptly.
    let off = EngineTickInput {
        active_demand: false,
        ..base
    };
    let during_grace = tick_steps(&mut model, 50, off); // 1.0 s
    assert!((model.envelope() - 1.0).abs() < 1e-4);
    assert!(!during_grace.is_silent);

    // Past the 2.8 s grace window, revdown fires once and envelope fades smoothly to silence.
    let mut saw_revdown = false;
    let mut final_out = during_grace;
    for _ in 0..160 {
        final_out = model.tick(off);
        if final_out.trigger_revdown {
            saw_revdown = true;
        }
    }
    assert!(saw_revdown, "shutdown past grace window must fire revdown");
    assert!(final_out.is_silent);
    assert_eq!(final_out.idle_gain, 0.0);
    assert_eq!(final_out.move_gain, 0.0);
}

#[test]
fn crossfades_idle_to_move_responds_to_tank_pivot_and_shifts_truck_gears() {
    // Tracked tank: neutral-steer pivot turning in place drives RPM, move layer, and brightness.
    let mut tank = EngineAudioModel::new(VehicleAudioArchetype::Tank, false, 513);
    let idle = tick_steps(
        &mut tank,
        30,
        EngineTickInput {
            dt: 0.02,
            active_demand: true,
            destroyed: false,
            speed_qu: 0.0,
            yaw_rate_deg_per_sec: 0.0,
            server_move_hint: None,
            volume_scale: 1.0,
            enclosed_first_person: false,
            doppler_factor: 1.0,
        },
    );
    let pivoting = tick_steps(
        &mut tank,
        40,
        EngineTickInput {
            dt: 0.02,
            active_demand: true,
            destroyed: false,
            speed_qu: 0.0,
            yaw_rate_deg_per_sec: 50.0,
            server_move_hint: None,
            volume_scale: 1.0,
            enclosed_first_person: false,
            doppler_factor: 1.0,
        },
    );
    assert!(
        pivoting.move_gain > idle.move_gain + 0.25,
        "pivot turn must blend in move layer"
    );
    assert!(
        pivoting.move_speed > idle.move_speed + 0.08,
        "pivot turn must raise engine pitch"
    );
    assert!(
        pivoting.muffle_cutoff_hz > idle.muffle_cutoff_hz + 1_000.0,
        "pivot load must brighten engine lowpass"
    );

    // Wheeled truck: accelerating from rest to top speed walks up through simulated gears.
    let mut truck = EngineAudioModel::new(VehicleAudioArchetype::Truck, false, 514);
    let mut max_gear = 0usize;
    for step in 0..120 {
        let speed = (step as f32 / 119.0) * 420.0;
        let _ = truck.tick(EngineTickInput {
            dt: 0.02,
            active_demand: true,
            destroyed: false,
            speed_qu: speed,
            yaw_rate_deg_per_sec: 0.0,
            server_move_hint: None,
            volume_scale: 1.0,
            enclosed_first_person: false,
            doppler_factor: 1.0,
        });
        max_gear = max_gear.max(truck.gear());
    }
    assert_eq!(
        max_gear, 3,
        "truck should shift through all 4 gears (0..=3)"
    );
}

#[test]
fn enclosed_first_person_cabin_warms_filter_and_narrows_panning() {
    let mut exterior_model = EngineAudioModel::new(VehicleAudioArchetype::Tank, false, 515);
    let mut interior_model = EngineAudioModel::new(VehicleAudioArchetype::Tank, false, 515);
    let common = EngineTickInput {
        dt: 0.02,
        active_demand: true,
        destroyed: false,
        speed_qu: 220.0,
        yaw_rate_deg_per_sec: 0.0,
        server_move_hint: None,
        volume_scale: 1.0,
        enclosed_first_person: false,
        doppler_factor: 1.0,
    };
    let ext = tick_steps(&mut exterior_model, 50, common);
    let int = tick_steps(
        &mut interior_model,
        50,
        EngineTickInput {
            enclosed_first_person: true,
            ..common
        },
    );
    assert!(int.muffle_cutoff_hz < ext.muffle_cutoff_hz);
    assert!(int.panning_threshold < ext.panning_threshold);
    assert!(int.move_gain < ext.move_gain);
}

#[test]
fn doppler_turret_and_suspension_thump_behave_within_bounds() {
    let approach = doppler_pitch_factor(
        [0.0, 0.0, 0.0],
        [0.0, 0.0, 0.0],
        [200.0, 0.0, 0.0],
        [-300.0, 0.0, 0.0],
    );
    let recede = doppler_pitch_factor(
        [0.0, 0.0, 0.0],
        [0.0, 0.0, 0.0],
        [200.0, 0.0, 0.0],
        [300.0, 0.0, 0.0],
    );
    assert!(approach > 1.01 && approach <= 1.045);
    assert!((0.955..0.99).contains(&recede));
    assert_eq!(
        doppler_pitch_factor([0.0; 3], [0.0; 3], [f32::NAN, 0.0, 0.0], [0.0; 3]),
        1.0
    );

    let mut turret = TurretAudioModel::default();
    let mut started = false;
    let mut stopped = false;
    for _ in 0..20 {
        let out = turret.tick(0.02, 55.0, true, false);
        started |= out.trigger_start;
    }
    assert!(started, "fast turret slew must trigger start cue");
    assert!(!turret.is_silent());
    for _ in 0..40 {
        let out = turret.tick(0.02, 0.0, true, false);
        stopped |= out.trigger_stop;
    }
    assert!(stopped, "halting turret slew must trigger stop cue");
    assert!(turret.is_silent());

    let mut thump = SuspensionThumpModel::default();
    assert!(thump.tick(0.02, -160.0, true).is_none());
    let hit = thump
        .tick(0.02, 10.0, true)
        .expect("hard landing must trigger suspension thump");
    assert!(hit.0 > 0.2 && hit.1 < 0.7);
    assert!(
        thump.tick(0.02, -180.0, true).is_none() && thump.tick(0.02, 10.0, true).is_none(),
        "cooldown must suppress rapid repeat thumps"
    );
}

#[test]
fn classic_mover_crossfades_without_respawning_and_fades_out_on_stop() {
    let mut app = App::new();
    app.init_resource::<SoundCache>()
        .init_resource::<AudioRng>()
        .init_resource::<VehicleEngineFeed>()
        .init_resource::<VehicleEngineAudio>()
        .add_systems(Update, update_vehicle_engine_audio);

    {
        let mut cache = app.world_mut().resource_mut::<SoundCache>();
        cache.insert_preloaded(SOUND_TANK_IDLE, Handle::default());
        cache.insert_preloaded(SOUND_TANK_MOVE, Handle::default());
        cache.insert_preloaded("sound/vehicles/tug/tug_loop.wav", Handle::default());
    }
    app.world_mut().spawn((
        SpatialListener3D,
        GlobalTransform::from_translation(Vec3::ZERO),
    ));

    // Frame 1: classic Goldrush tank idling -> spawns both idle and move layers.
    app.world_mut()
        .resource_mut::<VehicleEngineFeed>()
        .push_loop(ClassicEngineObservation {
            entity_num: 42,
            spec: classify_vehicle_engine_loop(SOUND_TANK_IDLE).unwrap(),
            origin_et: glam::Vec3::new(100.0, 0.0, 0.0),
            volume: 1.0,
            range: SOUND_RANGE_DEFAULT,
        });
    app.update();

    let (idle_ent, move_ent) = {
        let audio = app.world().resource::<VehicleEngineAudio>();
        let entry = audio.get(VehicleAudioKey::Classic(42)).unwrap();
        (
            entry.idle_entity().expect("idle emitter spawned"),
            entry.move_entity().expect("move emitter spawned"),
        )
    };

    // Frame 2: classic map switches to `tank_move.wav` while moving -> same entities stay alive!
    app.world_mut()
        .resource_mut::<VehicleEngineFeed>()
        .push_loop(ClassicEngineObservation {
            entity_num: 42,
            spec: classify_vehicle_engine_loop(SOUND_TANK_MOVE).unwrap(),
            origin_et: glam::Vec3::new(103.0, 0.0, 0.0),
            volume: 1.0,
            range: SOUND_RANGE_DEFAULT,
        });
    app.update();

    {
        let audio = app.world().resource::<VehicleEngineAudio>();
        let entry = audio.get(VehicleAudioKey::Classic(42)).unwrap();
        assert_eq!(
            entry.idle_entity(),
            Some(idle_ent),
            "idle->move swap must not respawn idle emitter"
        );
        assert_eq!(
            entry.move_entity(),
            Some(move_ent),
            "idle->move swap must not respawn move emitter"
        );
    }

    // Explicit StopEntity begins smooth fade-out rather than abrupt 1-frame despawn.
    app.world_mut()
        .resource_mut::<VehicleEngineFeed>()
        .push_stop(42);
    app.update();
    assert!(
        app.world()
            .resource::<VehicleEngineAudio>()
            .get(VehicleAudioKey::Classic(42))
            .is_some(),
        "StopEntity must fade out smoothly rather than cutting on frame 1"
    );

    // After enough fade frames (~0.5 s at 60 Hz default dt), emitters despawn cleanly.
    for _ in 0..40 {
        app.update();
    }
    assert!(
        app.world()
            .resource::<VehicleEngineAudio>()
            .get(VehicleAudioKey::Classic(42))
            .is_none()
    );
    assert!(app.world().get_entity(idle_ent).is_err());
    assert!(app.world().get_entity(move_ent).is_err());

    // Single-file custom vehicle loop works cleanly without a paired move WAV.
    app.world_mut()
        .resource_mut::<VehicleEngineFeed>()
        .push_loop(ClassicEngineObservation {
            entity_num: 77,
            spec: classify_vehicle_engine_loop("sound/vehicles/tug/tug_loop.wav").unwrap(),
            origin_et: glam::Vec3::new(120.0, 0.0, 0.0),
            volume: 0.9,
            range: SOUND_RANGE_DEFAULT,
        });
    app.update();
    let tug = app
        .world()
        .resource::<VehicleEngineAudio>()
        .get(VehicleAudioKey::Classic(77))
        .expect("single-file tug should track cleanly");
    assert!(tug.idle_entity().is_some());
    assert!(tug.move_entity().is_none());
}

#[test]
fn data_driven_vehicle_audio_selects_profile_tuning_and_track_or_tyre_layers() {
    use etgold_physics::{VehicleDefId, VehicleDefRegistry, VehicleDefinition};

    const CUSTOM_JEEP_AUDIO_TOML: &str = r#"
schema_version = 1
name = "scout_jeep"
display_name = "Scout Jeep"
class = "wheeled"

[hull]
mins = [-72.0, -32.0, 0.0]
maxs = [72.0, 32.0, 58.0]
ground_clearance = 14.0

[handling]
max_forward_speed = 540.0
max_reverse_speed = 160.0
acceleration = 350.0
brake_decel = 480.0
rolling_drag = 1.2
lateral_grip = 9.0
turn_rate_deg_per_sec = 90.0
max_steer_angle_deg = 35.0
wheel_radius = 15.0
step_height = 20.0
max_climb_deg = 32.0

[suspension]
probes = [[50.0, 24.0], [50.0, -24.0], [-50.0, 24.0], [-50.0, -24.0]]
sag = 6.0
travel = 10.0
droop = 10.0
damping = 0.4
tilt_rate = 11.0

[health]
max_health = 160

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [6.0, 12.0, 28.0]
eye_offset = [0.0, 0.0, 24.0]
pitch_min_deg = -35.0
pitch_max_deg = 35.0
exit_local_offset = [10.0, 64.0, 0.0]

[render]
model_lod0 = "models/vehicles/scout_jeep_lod0.glb"

[audio]
engine_profile = "truck"
idle_loop = "sound/vehicles/jeep/jeep_idle.wav"
move_loop = "sound/vehicles/jeep/jeep_move.wav"
rev_up = "sound/vehicles/jeep/jeep_revup.wav"
track_or_tyre_loop = "sound/vehicles/jeep/tyre_gravel.wav"
suspension_thump = "sound/vehicles/jeep/bump.wav"
has_gears = true
"#;

    const CUSTOM_HALFTRACK_AUDIO_TOML: &str = r#"
schema_version = 1
name = "light_halftrack"
display_name = "Light Halftrack"
class = "tracked"

[hull]
mins = [-110.0, -48.0, 0.0]
maxs = [110.0, 48.0, 82.0]
ground_clearance = 18.0

[handling]
max_forward_speed = 320.0
max_reverse_speed = 110.0
acceleration = 230.0
brake_decel = 360.0
rolling_drag = 1.6
lateral_grip = 8.5
turn_rate_deg_per_sec = 64.0
max_steer_angle_deg = 0.0
wheel_radius = 16.0
step_height = 24.0
max_climb_deg = 35.0

[suspension]
probes = [[80.0, 38.0], [80.0, -38.0], [-80.0, 38.0], [-80.0, -38.0]]
sag = 7.0
travel = 14.0
droop = 11.0
damping = 0.45
tilt_rate = 9.0

[health]
max_health = 350

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [24.0, 14.0, 40.0]
eye_offset = [0.0, 0.0, 24.0]
pitch_min_deg = -30.0
pitch_max_deg = 25.0
exit_local_offset = [24.0, 76.0, 0.0]

[render]
model_lod0 = "models/vehicles/halftrack_lod0.glb"

[audio]
track_or_tyre_loop = "sound/vehicles/halftrack/tracks_clatter.wav"
"#;

    // Built-ins stay identical to static TANK_ENGINE_TUNING / TRUCK_ENGINE_TUNING.
    let reg = VehicleDefRegistry::with_builtins();
    let tank_def = reg.get(VehicleDefId::TANK).expect("tank def");
    let tank_spec = reg.get_spec(VehicleDefId::TANK).expect("tank spec");
    assert_eq!(
        EngineTuning::for_definition(tank_def, tank_spec),
        VehicleAudioArchetype::Tank.tuning()
    );
    let truck_def = reg.get(VehicleDefId::TRANSPORT_TRUCK).expect("truck def");
    let truck_spec = reg
        .get_spec(VehicleDefId::TRANSPORT_TRUCK)
        .expect("truck spec");
    assert_eq!(
        EngineTuning::for_definition(truck_def, truck_spec),
        VehicleAudioArchetype::Truck.tuning()
    );

    // Custom wheeled jeep uses custom idle/move/revup/tyre paths + 540 u/s reference + gears.
    let jeep_def = VehicleDefinition::parse_toml(CUSTOM_JEEP_AUDIO_TOML).expect("jeep def");
    let jeep_spec = jeep_def.to_vehicle_spec();
    let jeep_loop = VehicleLoopSpec::for_definition(&jeep_def, &jeep_spec);
    let jeep_tuning = EngineTuning::for_definition(&jeep_def, &jeep_spec);
    assert_eq!(jeep_loop.archetype, VehicleAudioArchetype::Truck);
    assert_eq!(jeep_loop.idle_path, "sound/vehicles/jeep/jeep_idle.wav");
    assert_eq!(
        jeep_loop.move_path.as_deref(),
        Some("sound/vehicles/jeep/jeep_move.wav")
    );
    assert_eq!(
        jeep_loop.revup_path.as_deref(),
        Some("sound/vehicles/jeep/jeep_revup.wav")
    );
    assert_eq!(
        jeep_loop.track_or_tyre_path.as_deref(),
        Some("sound/vehicles/jeep/tyre_gravel.wav")
    );
    assert_eq!(
        jeep_loop.suspension_thump_path.as_deref(),
        Some("sound/vehicles/jeep/bump.wav")
    );
    assert_eq!(jeep_tuning.native_ref_speed, 540.0);
    assert_eq!(jeep_tuning.pivot_yaw_ref_deg_per_sec, 0.0);
    assert!(jeep_tuning.has_gears);

    // Custom tracked halftrack infers Tank profile, fallback tank idle/move, 320 u/s speed ref,
    // 64 deg/s neutral-steer pivot load, and its declared track clatter loop.
    let ht_def = VehicleDefinition::parse_toml(CUSTOM_HALFTRACK_AUDIO_TOML).expect("halftrack def");
    let ht_spec = ht_def.to_vehicle_spec();
    let ht_loop = VehicleLoopSpec::for_definition(&ht_def, &ht_spec);
    let ht_tuning = EngineTuning::for_definition(&ht_def, &ht_spec);
    assert_eq!(ht_loop.archetype, VehicleAudioArchetype::Tank);
    assert_eq!(ht_loop.idle_path, SOUND_TANK_IDLE);
    assert_eq!(ht_loop.move_path.as_deref(), Some(SOUND_TANK_MOVE));
    assert_eq!(
        ht_loop.track_or_tyre_path.as_deref(),
        Some("sound/vehicles/halftrack/tracks_clatter.wav")
    );
    assert_eq!(ht_tuning.native_ref_speed, 320.0);
    assert_eq!(ht_tuning.pivot_yaw_ref_deg_per_sec, 64.0);
    assert!(!ht_tuning.has_gears);

    // EngineAudioModel with custom tuning produces silent surface_roll when parked and active
    // surface_roll gain/speed when driving or neutral-steer pivoting.
    let mut model = EngineAudioModel::with_tuning(ht_loop.archetype, ht_tuning, false, 100);
    let base_in = EngineTickInput {
        dt: 0.05,
        active_demand: true,
        destroyed: false,
        speed_qu: 0.0,
        yaw_rate_deg_per_sec: 0.0,
        server_move_hint: None,
        volume_scale: 1.0,
        enclosed_first_person: false,
        doppler_factor: 1.0,
    };
    let parked = tick_steps(&mut model, 20, base_in);
    assert!(parked.surface_roll_gain < 0.01);
    let moving = tick_steps(
        &mut model,
        30,
        EngineTickInput {
            speed_qu: 240.0,
            ..base_in
        },
    );
    assert!(moving.surface_roll_gain > 0.25);
    assert!(moving.surface_roll_speed > 1.0);
}
