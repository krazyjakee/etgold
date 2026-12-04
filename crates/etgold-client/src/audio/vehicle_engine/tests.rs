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
