use super::classify::{
    EXPLOSION_PITCH_VARIATION, FOOTSTEP_PITCH_VARIATION, GUNSHOT_PITCH_VARIATION,
    IMPACT_PITCH_VARIATION,
};
use std::num::NonZeroU32;
use std::sync::Arc;

use super::buffered::{BUFFERED_SOUND_FALLBACK_MS, MAX_BUFFERED_SOUND_SCRIPTS};
use super::spawn::streamed_wav_sample;
use super::*;
use crate::audio::buses::{
    EffectsBusPool, EffectsSpatialPool, MAX_SPATIAL_SPAWNS_PER_FRAME, VoiceBusPool,
    linear_to_seedling_volume,
};
use crate::audio::cache::SoundCache;
use crate::audio::channels::et_distance_attenuation;
use crate::audio::reverb::EnclosureCache;
use crate::audio::scripts::{AudioRng, parse_sound_scripts};
use crate::audio::stream::test_pcm_wav;
use crate::audio::voice::VoiceChatLists;
use crate::render::MapCollision;
use bevy_seedling::prelude::{
    SampleEffects, SamplePlayer, SamplePriority, SpatialBasicNode, SpatialListener3D, VolumeNode,
};

#[test]
fn repetitive_sfx_get_subtle_pitch_variation() {
    let gun = Some(GUNSHOT_PITCH_VARIATION);
    assert_eq!(pitch_variation("sound/weapons/mp40/mp40_fire.wav"), gun);
    assert_eq!(pitch_variation("sound/weapons/mg42/mg42_far.wav"), gun);
    assert_eq!(
        pitch_variation("sound/weapons/luger/luger_silence.wav"),
        gun
    );
    assert_eq!(
        pitch_variation("sound/player/footsteps/stone1.wav"),
        Some(FOOTSTEP_PITCH_VARIATION)
    );
    for expl in [
        "sound/weapons/grenade/gren_expl.wav",
        "sound/weapons/dynamite/dynamite_expl_far.wav",
        "sound/weapons/artillery/artillery_expl_1.wav",
    ] {
        assert_eq!(
            pitch_variation(expl),
            Some(EXPLOSION_PITCH_VARIATION),
            "{expl}"
        );
    }
    assert_eq!(
        pitch_variation("sound/weapons/impact/stone2.wav"),
        Some(IMPACT_PITCH_VARIATION)
    );
    assert_eq!(
        pitch_variation("sound/weapons/grenade/bounce_hard1.wav"),
        Some(IMPACT_PITCH_VARIATION)
    );
    for native in [
        "sound/weapons/mp40/mp40_reload.wav",
        "sound/weapons/misc/silence_on.wav",
        "sound/chat/allies/medic1.wav",
        "sound/player/pain50_1.wav",
        "sound/menu/select.wav",
    ] {
        assert_eq!(pitch_variation(native), None, "{native}");
    }
}

#[test]
fn cgame_events_map_to_channel_sounds() {
    let ev = CGameAudioEvent::Spatial {
        sound_path: "sound/weapons/mp40/mp40_fire.wav".into(),
        origin: glam::Vec3::new(1.0, 2.0, 3.0),
        entity_num: Some(5),
        volume: 1.0,
        max_distance: 0.0,
    };
    let Some(PlaySoundEvent::Entity {
        entity_num,
        channel,
        origin,
        ..
    }) = play_sound_from_cgame(&ev)
    else {
        panic!("expected entity sound");
    };
    assert_eq!(entity_num, 5);
    assert_eq!(channel, SoundChannel::Weapon);
    assert_eq!(origin, Some(Vec3::new(1.0, 3.0, -2.0)));
    assert!(matches!(
        play_sound_from_cgame(&CGameAudioEvent::StopEntity { entity_num: 9 }),
        Some(PlaySoundEvent::StopEntity { entity_num: 9 })
    ));
    // `trap_S_AddRealLoopingSound(.., range = dmgFlags, volume = onFireStart)`.
    let Some(PlaySoundEvent::LoopingEntity {
        entity_num: 12,
        active: true,
        volume,
        range,
        ..
    }) = play_sound_from_cgame(&CGameAudioEvent::Looping {
        entity_num: 12,
        sound_path: "sound/vehicles/tank/tank_move.wav".into(),
        origin: glam::Vec3::new(4.0, 5.0, 6.0),
        volume: 0.5,
        range: 600.0,
    })
    else {
        panic!("expected looping sound");
    };
    assert_eq!((volume, range), (0.5, 600.0));
    // The cgame's explicit channel and `SND_*` flags win over the path heuristic
    // (landing would otherwise infer `CHAN_AUTO` too, medic calls `CHAN_AUTO`).
    let Some(PlaySoundEvent::Entity {
        entity_num: 3,
        channel,
        flags,
        origin: None,
        range,
        ..
    }) = play_sound_from_cgame(&CGameAudioEvent::ChannelSound {
        entity_num: 3,
        channel: etgold_cgame::CHAN_WEAPON,
        flags: etgold_cgame::SND_CUTOFF_ALL,
        sound_path: "".into(),
        origin: None,
        volume: 1.0,
        max_distance: 900.0,
    })
    else {
        panic!("expected channel sound");
    };
    assert_eq!(channel, SoundChannel::Weapon);
    assert_eq!(flags, SoundFlags::CUTOFF_ALL);
    assert_eq!(range, 900.0);
    assert!(
        play_sound_from_cgame(&CGameAudioEvent::AlertSpeaker {
            speaker_index: 2,
            action: etgold_cgame::ScriptSpeakerAction::Toggle,
        })
        .is_none()
    );
    assert_eq!(infer_channel("sound/world/door.wav"), SoundChannel::Auto);
    assert_eq!(resolve_vsay_sound_path("Medic"), "sound/chat/medic.wav");
    assert_eq!(
        resolve_vsay_sound_path("Sound\\Chat\\Custom.OGG"),
        "sound/chat/custom.ogg"
    );
}

#[test]
fn stock_sounds_take_cg_event_channels_and_effects_bus() {
    // (path, channel of the ET:Legacy `trap_S_StartSound*` call, mixing bus)
    let cases = [
        (
            "sound/player/footsteps/step1.wav",
            SoundChannel::Body,
            AudioBus::Effects,
        ),
        (
            "sound/player/land1.wav",
            SoundChannel::Auto,
            AudioBus::Effects,
        ),
        (
            "sound/player/land_hurt.wav",
            SoundChannel::Auto,
            AudioBus::Effects,
        ),
        (
            "sound/player/watr_in.wav",
            SoundChannel::Auto,
            AudioBus::Effects,
        ),
        (
            "sound/player/watr_un.wav",
            SoundChannel::Auto,
            AudioBus::Effects,
        ),
        (
            "sound/player/gib.wav",
            SoundChannel::Auto,
            AudioBus::Effects,
        ),
        (
            "sound/player/pain50_1.wav",
            SoundChannel::Voice,
            AudioBus::Voice,
        ),
        (
            "sound/chat/allies/medic.wav",
            SoundChannel::Auto,
            AudioBus::Voice,
        ),
        (
            "sound/weapons/mp40/mp40_fire.wav",
            SoundChannel::Weapon,
            AudioBus::Effects,
        ),
        (
            "sound/weapons/impact/metal1.wav",
            SoundChannel::Auto,
            AudioBus::Effects,
        ),
        (
            "sound/weapons/grenade/gren_bounce1.wav",
            SoundChannel::Auto,
            AudioBus::Effects,
        ),
        (
            "sound/weapons/mg42/mg42_overheat.wav",
            SoundChannel::Auto,
            AudioBus::Effects,
        ),
        (
            "sound/weapons/grenade/gren_expl1.wav",
            SoundChannel::Auto,
            AudioBus::Effects,
        ),
    ];
    for (path, channel, bus) in cases {
        let ev = CGameAudioEvent::Spatial {
            sound_path: path.into(),
            origin: glam::Vec3::ZERO,
            entity_num: Some(3),
            volume: 1.0,
            max_distance: 0.0,
        };
        let Some(PlaySoundEvent::Entity {
            channel: got,
            bus: requested,
            ..
        }) = play_sound_from_cgame(&ev)
        else {
            panic!("{path}: expected entity sound");
        };
        assert_eq!(got, channel, "{path}");
        assert_eq!(bus_for(got, path, requested), bus, "{path}");
    }
    // A world sound the cgame plays on CHAN_VOICE (EV_GENERAL_SOUND) stays on Effects, so
    // `s_voiceVolume 0` never silences it; announcer cues always mix as speech.
    assert_eq!(
        bus_for(
            SoundChannel::Voice,
            "sound/world/alarm.wav",
            AudioBus::Effects
        ),
        AudioBus::Effects
    );
    assert_eq!(
        bus_for(
            SoundChannel::Announcer,
            "sound/misc/x.wav",
            AudioBus::Effects
        ),
        AudioBus::Voice
    );
    assert_eq!(
        bus_for(SoundChannel::Voice, "sound/chat/x.wav", AudioBus::Ui),
        AudioBus::Ui
    );
    // Explicit channel and flags pass through (the cgame `trap_S_StartSoundEx` path).
    let PlaySoundEvent::Entity { channel, flags, .. } = cgame_channel_sound(
        4,
        SoundChannel::Weapon,
        SoundFlags::CUTOFF_ALL,
        "",
        None,
        1.0,
        0.0,
    ) else {
        panic!("expected entity sound");
    };
    assert_eq!(channel, SoundChannel::Weapon);
    assert_eq!(flags, SoundFlags::CUTOFF_ALL);
}

#[test]
fn buffered_sound_scripts_play_back_to_back() {
    let mut q = BufferedSoundScripts::default();
    assert!(q.push("axis_hq_objective_taken"));
    assert!(q.push("axis_hq_dynamite_planted"));
    // First plays immediately.
    assert_eq!(q.poll(0.0).as_deref(), Some("axis_hq_objective_taken"));
    q.started(0.0, 1500.0);
    // Nothing new while it plays (`cg.time <= bufferedSoundScriptEndTime`).
    assert_eq!(q.poll(1000.0), None);
    assert_eq!(q.poll(1500.0), None);
    assert_eq!(q.poll(1501.0).as_deref(), Some("axis_hq_dynamite_planted"));
    q.started(1501.0, 0.0);
    assert_eq!(q.poll(1502.0), None);
    assert!(q.is_empty());
    for i in 0..MAX_BUFFERED_SOUND_SCRIPTS {
        assert!(q.push(&format!("s{i}")));
    }
    assert!(!q.push("overflow"), "MAX_BUFFERED_SOUNDSCRIPTS");
    q.clear();
    assert!(q.is_empty() && q.poll(0.0).is_none());
}

fn playback_test_app(script: &str) -> App {
    let mut app = App::new();
    let mut scripts = SoundScripts::default();
    scripts.extend(parse_sound_scripts(script));
    app.init_resource::<SoundCache>()
        .init_resource::<LoopingEntitySounds>()
        .init_resource::<ChannelSounds>()
        .init_resource::<BufferedSoundScripts>()
        .init_resource::<VoiceChatLists>()
        .init_resource::<AudioRng>()
        .init_resource::<Time<Real>>()
        .insert_resource(scripts)
        .add_message::<PlaySoundEvent>()
        .add_systems(
            Update,
            (handle_play_sound_events, play_buffered_sound_scripts).chain(),
        );
    app
}

#[test]
fn global_hq_scripts_queue_instead_of_overlapping() {
    let mut app = playback_test_app(
        "hq_a { sound sound/vo/a.wav announcer global }
         hq_b { sound sound/vo/b.wav announcer global }",
    );
    {
        let mut cache = app.world_mut().resource_mut::<SoundCache>();
        cache.insert_preloaded("sound/vo/a.wav", Handle::default());
        cache.insert_preloaded("sound/vo/b.wav", Handle::default());
    }
    for name in ["hq_a", "hq_b"] {
        app.world_mut().write_message(PlaySoundEvent::Global {
            path: name.to_owned(),
            volume: 1.0,
            bus: AudioBus::Effects,
        });
    }
    app.update();
    let playing = |app: &mut App| {
        app.world_mut()
            .query::<(&SamplePlayer, Has<VoiceBusPool>)>()
            .iter(app.world())
            .map(|(_, voice)| voice)
            .collect::<Vec<_>>()
    };
    // Only the first announcement starts, on the voice bus (CHAN_ANNOUNCER).
    assert_eq!(playing(&mut app), vec![true]);
    assert_eq!(app.world().resource::<BufferedSoundScripts>().len(), 2);
    app.update();
    assert_eq!(
        playing(&mut app).len(),
        1,
        "second waits for the first to end"
    );
    // Once the first ended (fallback length without a VFS), the second starts.
    let past = BUFFERED_SOUND_FALLBACK_MS / 1000.0 + 0.1;
    app.world_mut()
        .resource_mut::<Time<Real>>()
        .advance_by(std::time::Duration::from_secs_f64(past));
    app.update();
    assert_eq!(playing(&mut app).len(), 2);
    assert_eq!(app.world().resource::<BufferedSoundScripts>().len(), 1);
}

#[test]
fn looping_entity_honours_volume_range_and_global_scripts() {
    let mut app = playback_test_app("amb_global { sound sound/world/wind.wav global looping }");
    {
        let mut cache = app.world_mut().resource_mut::<SoundCache>();
        cache.insert_preloaded("sound/world/wind.wav", Handle::default());
        cache.insert_preloaded("sound/world/gen.wav", Handle::default());
    }
    app.world_mut()
        .write_message(PlaySoundEvent::LoopingEntity {
            entity_num: 7,
            path: "amb_global".to_owned(),
            pos: Vec3::new(100.0, 0.0, 0.0),
            volume: 0.5,
            range: 2000.0,
            active: true,
        });
    app.world_mut()
        .write_message(PlaySoundEvent::LoopingEntity {
            entity_num: 8,
            path: "sound/world/gen.wav".to_owned(),
            pos: Vec3::new(5.0, 0.0, 0.0),
            volume: 0.25,
            range: 600.0,
            active: true,
        });
    app.update();
    let loops = app.world().resource::<LoopingEntitySounds>();
    let global = loops.get(7).unwrap().entity;
    let spatial = loops.get(8).unwrap();
    assert_eq!((spatial.volume, spatial.range), (0.25, 600.0));
    let spatial = spatial.entity;
    // `global` scripts are unattenuated: no spatial transform / pool.
    assert!(app.world().get::<Transform>(global).is_none());
    assert!(app.world().get::<EffectsBusPool>(global).is_some());
    assert!(app.world().get::<EffectsSpatialPool>(spatial).is_some());
}

#[test]
fn script_names_resolve_and_files_pass_through() {
    let mut scripts = SoundScripts::default();
    scripts.extend(parse_sound_scripts(
        "news { sound sound/vo/news.wav announcer global }",
    ));
    let r = resolve_sound(&scripts, "news", 7);
    assert_eq!(r.file, "sound/vo/news.wav");
    assert_eq!(r.channel, Some(SoundChannel::Announcer));
    assert!(!r.attenuate);
    assert_eq!(
        bus_for(SoundChannel::Announcer, &r.file, AudioBus::Effects),
        AudioBus::Voice
    );
    let plain = resolve_sound(&scripts, "sound/world/a.wav", 0);
    assert_eq!(plain.file, "sound/world/a.wav");
    assert!(plain.attenuate && plain.channel.is_none());
}

#[test]
fn looping_entity_sounds_tracks_and_clears_entries() {
    let mut world = World::new();
    let e1 = world.spawn_empty().id();
    let e2 = world.spawn_empty().id();

    let mut loops = LoopingEntitySounds::default();
    loops.active.insert(
        7,
        vec![ActiveLoopingSound {
            entity: e1,
            path: "sound/world/generator.wav".to_owned(),
            pos: Vec3::ZERO,
            volume: 1.0,
            range: SOUND_RANGE_DEFAULT,
            last_seen_frame: 1,
        }],
    );
    loops.active.insert(
        12,
        vec![ActiveLoopingSound {
            entity: e2,
            path: "sound/vehicles/tank/idle.wav".to_owned(),
            pos: Vec3::new(10.0, 0.0, 0.0),
            volume: 1.0,
            range: SOUND_RANGE_DEFAULT,
            last_seen_frame: 1,
        }],
    );
    assert_eq!(loops.len(), 2);

    {
        let mut commands = world.commands();
        assert!(loops.stop_entity(&mut commands, 7));
        assert!(!loops.stop_entity(&mut commands, 7));
        assert_eq!(loops.len(), 1);
        assert_eq!(loops.despawn_all(&mut commands), 1);
        assert!(loops.is_empty());
    }
    world.flush();
    assert!(world.get_entity(e1).is_err());
    assert!(world.get_entity(e2).is_err());
}

#[test]
fn looping_entity_sounds_prunes_stale_emitters_without_stop_entity() {
    let mut world = World::new();
    let stale_ent = world.spawn_empty().id();
    let fresh_ent = world.spawn_empty().id();

    let mut loops = LoopingEntitySounds::default();
    loops.active.insert(
        3,
        vec![ActiveLoopingSound {
            entity: stale_ent,
            path: "sound/weapons/dynamite/dynamite_timer.wav".to_owned(),
            pos: Vec3::ZERO,
            volume: 1.0,
            range: SOUND_RANGE_DEFAULT,
            last_seen_frame: 4,
        }],
    );
    loops.active.insert(
        8,
        vec![ActiveLoopingSound {
            entity: fresh_ent,
            path: "sound/vehicles/tank/tank_move.wav".to_owned(),
            pos: Vec3::new(5.0, 0.0, 0.0),
            volume: 1.0,
            range: SOUND_RANGE_DEFAULT,
            last_seen_frame: 5,
        }],
    );

    {
        let mut commands = world.commands();
        assert_eq!(loops.prune_stale(&mut commands, 5), 1);
    }
    world.flush();

    assert!(loops.get(3).is_none());
    assert!(loops.get(8).is_some());
    assert!(world.get_entity(stale_ent).is_err());
    assert!(world.get_entity(fresh_ent).is_ok());
}

#[test]
fn coexisting_entity_and_weapon_loops_play_concurrently_and_transition_cleanly() {
    // Entity `loopSound` and `.weap` `readySound`/`firingSound` loops on the same
    // entity coexist without overwriting each other, and idle->fire prunes only the old
    // weapon loop.
    let mut app = playback_test_app("");
    {
        let mut cache = app.world_mut().resource_mut::<SoundCache>();
        cache.insert_preloaded("sound/world/hum.wav", Handle::default());
        cache.insert_preloaded(
            "sound/weapons/flamethrower/flame_ready.wav",
            Handle::default(),
        );
        cache.insert_preloaded(
            "sound/weapons/flamethrower/flame_fire.wav",
            Handle::default(),
        );
    }

    // Frame 1: entity 4 emits both its entity loopSound and its weapon `readySound`.
    app.world_mut()
        .write_message(PlaySoundEvent::LoopingEntity {
            entity_num: 4,
            path: "sound/world/hum.wav".to_owned(),
            pos: Vec3::ZERO,
            volume: 1.0,
            range: SOUND_RANGE_DEFAULT,
            active: true,
        });
    app.world_mut()
        .write_message(PlaySoundEvent::LoopingEntity {
            entity_num: 4,
            path: "sound/weapons/flamethrower/flame_ready.wav".to_owned(),
            pos: Vec3::ZERO,
            volume: 1.0,
            range: SOUND_RANGE_DEFAULT,
            active: true,
        });
    app.update();
    let (hum_ent, ready_ent) = {
        let loops = app.world().resource::<LoopingEntitySounds>();
        assert_eq!(loops.entity_count(4), 2);
        (
            loops.get_sound(4, "sound/world/hum.wav").unwrap().entity,
            loops
                .get_sound(4, "sound/weapons/flamethrower/flame_ready.wav")
                .unwrap()
                .entity,
        )
    };

    // Frame 2: transition from `readySound` to `firingSound` while `hum.wav` persists.
    app.world_mut()
        .write_message(PlaySoundEvent::LoopingEntity {
            entity_num: 4,
            path: "sound/world/hum.wav".to_owned(),
            pos: Vec3::new(10.0, 0.0, 0.0),
            volume: 1.0,
            range: SOUND_RANGE_DEFAULT,
            active: true,
        });
    app.world_mut()
        .write_message(PlaySoundEvent::LoopingEntity {
            entity_num: 4,
            path: "sound/weapons/flamethrower/flame_fire.wav".to_owned(),
            pos: Vec3::new(10.0, 0.0, 0.0),
            volume: 1.0,
            range: SOUND_RANGE_DEFAULT,
            active: true,
        });
    app.update();
    {
        let loops = app.world().resource::<LoopingEntitySounds>();
        assert_eq!(loops.entity_count(4), 2);
        assert_eq!(
            loops.get_sound(4, "sound/world/hum.wav").unwrap().entity,
            hum_ent,
            "coexisting entity loopSound must stay alive without restarting"
        );
        assert!(
            loops
                .get_sound(4, "sound/weapons/flamethrower/flame_ready.wav")
                .is_none(),
            "stale readySound must be pruned on transition to firingSound"
        );
        assert!(
            loops
                .get_sound(4, "sound/weapons/flamethrower/flame_fire.wav")
                .is_some()
        );
    }
    assert!(app.world().get_entity(ready_ent).is_err());

    // Frame 3: `StopEntity` stops all remaining loops on entity 4.
    app.world_mut()
        .write_message(PlaySoundEvent::StopEntity { entity_num: 4 });
    app.update();
    assert_eq!(
        app.world()
            .resource::<LoopingEntitySounds>()
            .entity_count(4),
        0
    );
}

#[test]
fn streamed_wav_audio_sample_matches_output_sample_rate() {
    let wav_bytes = test_pcm_wav(1, 22_050, &[0i16; 441]);
    for raw_rate in [44_100u32, 48_000u32] {
        let out_rate = NonZeroU32::new(raw_rate).unwrap();
        let sample = streamed_wav_sample(Arc::from(wav_bytes.clone()), out_rate)
            .expect("valid PCM WAV should construct streamed AudioSample");
        let resource = sample.get();
        assert_eq!(
            resource.sample_rate(),
            Some(out_rate),
            "StreamedWav must report resampled output rate"
        );
        assert_eq!(
            sample.original_sample_rate(),
            out_rate,
            "AudioSample must report StreamedWav output rate to avoid double resampling"
        );
        assert_eq!(resource.len_frames(), 441 * u64::from(raw_rate) / 22_050);
    }
}

#[test]
fn distance_culls_spatial_entity_and_looping_before_vfs_or_spawn() {
    let mut app = playback_test_app("amb_global { sound sound/world/wind.wav global looping }");
    {
        let mut cache = app.world_mut().resource_mut::<SoundCache>();
        cache.insert_preloaded("sound/near/shot.wav", Handle::default());
        cache.insert_preloaded("sound/global/flag.wav", Handle::default());
        cache.insert_preloaded("sound/world/wind.wav", Handle::default());
    }
    app.world_mut().spawn((
        SpatialListener3D,
        GlobalTransform::from_translation(Vec3::ZERO),
    ));

    // Three out-of-range uncached sounds must be culled before touching SoundCache or spawning.
    app.world_mut().write_message(PlaySoundEvent::Spatial {
        path: "sound/far/spatial.wav".to_owned(),
        pos: Vec3::new(2000.0, 0.0, 0.0),
        volume: 1.0,
        max_distance: SOUND_RANGE_DEFAULT,
        bus: AudioBus::Effects,
    });
    app.world_mut().write_message(PlaySoundEvent::Entity {
        entity_num: 11,
        channel: SoundChannel::Weapon,
        flags: SoundFlags::NONE,
        path: "sound/far/entity.wav".to_owned(),
        origin: Some(Vec3::new(0.0, 0.0, -2500.0)),
        volume: 1.0,
        range: SOUND_RANGE_DEFAULT,
        bus: AudioBus::Effects,
    });
    app.world_mut()
        .write_message(PlaySoundEvent::LoopingEntity {
            entity_num: 12,
            path: "sound/far/loop.wav".to_owned(),
            pos: Vec3::new(3000.0, 0.0, 0.0),
            volume: 1.0,
            range: SOUND_RANGE_DEFAULT,
            active: true,
        });

    // In-range spatial, NO_ATTENUATION entity, and global script loop must all still play.
    app.world_mut().write_message(PlaySoundEvent::Spatial {
        path: "sound/near/shot.wav".to_owned(),
        pos: Vec3::new(300.0, 0.0, 0.0),
        volume: 1.0,
        max_distance: SOUND_RANGE_DEFAULT,
        bus: AudioBus::Effects,
    });
    app.world_mut().write_message(PlaySoundEvent::Entity {
        entity_num: 13,
        channel: SoundChannel::Auto,
        flags: SoundFlags::NO_ATTENUATION,
        path: "sound/global/flag.wav".to_owned(),
        origin: Some(Vec3::new(5000.0, 0.0, 0.0)),
        volume: 1.0,
        range: SOUND_RANGE_DEFAULT,
        bus: AudioBus::Effects,
    });
    app.world_mut()
        .write_message(PlaySoundEvent::LoopingEntity {
            entity_num: 14,
            path: "amb_global".to_owned(),
            pos: Vec3::new(9000.0, 0.0, 0.0),
            volume: 0.5,
            range: SOUND_RANGE_DEFAULT,
            active: true,
        });

    app.update();

    let cache = app.world().resource::<SoundCache>();
    assert_eq!(
        cache.missing_count(),
        0,
        "distance-culled sounds must not trigger VFS/cache lookups"
    );
    assert!(
        app.world()
            .resource::<LoopingEntitySounds>()
            .get(12)
            .is_none()
    );
    assert!(
        app.world()
            .resource::<LoopingEntitySounds>()
            .get(14)
            .is_some()
    );
    let spawned = app
        .world_mut()
        .query::<&SamplePlayer>()
        .iter(app.world())
        .count();
    assert_eq!(spawned, 3);
}

#[test]
fn spatial_spawn_budget_prioritizes_closest_sounds_per_frame() {
    let mut app = playback_test_app("");
    app.world_mut()
        .resource_mut::<SoundCache>()
        .insert_preloaded("sound/weapons/mp40/mp40_fire.wav", Handle::default());
    app.world_mut().spawn((
        SpatialListener3D,
        GlobalTransform::from_translation(Vec3::ZERO),
    ));

    // Enqueue 32 in-range spatial shots from farthest to closest.
    for i in (1..=32u32).rev() {
        app.world_mut().write_message(PlaySoundEvent::Spatial {
            path: "sound/weapons/mp40/mp40_fire.wav".to_owned(),
            pos: Vec3::new(i as f32 * 30.0, 0.0, 0.0),
            volume: 1.0,
            max_distance: SOUND_RANGE_DEFAULT,
            bus: AudioBus::Effects,
        });
    }

    app.update();

    let mut spawned: Vec<(f32, SamplePriority)> = app
        .world_mut()
        .query::<(&Transform, &SamplePriority, &SamplePlayer)>()
        .iter(app.world())
        .map(|(tf, prio, _)| (tf.translation.x, *prio))
        .collect();
    assert_eq!(spawned.len(), MAX_SPATIAL_SPAWNS_PER_FRAME);
    spawned.sort_by(|a, b| a.0.total_cmp(&b.0));
    let expected_max_dist = MAX_SPATIAL_SPAWNS_PER_FRAME as f32 * 30.0;
    assert!(
        spawned.last().unwrap().0 <= expected_max_dist + 1e-3,
        "only the closest {MAX_SPATIAL_SPAWNS_PER_FRAME} spatial spawns should survive: {spawned:?}"
    );
    assert!(
        spawned.first().unwrap().1 > spawned.last().unwrap().1,
        "closer spatial spawns must carry higher SamplePriority"
    );
}

#[test]
fn looping_entity_updates_spatial_and_global_params_in_place_without_respawning() {
    let mut app = playback_test_app("amb_global { sound sound/world/wind.wav global looping }");
    {
        let mut cache = app.world_mut().resource_mut::<SoundCache>();
        cache.insert_preloaded("sound/world/wind.wav", Handle::default());
        cache.insert_preloaded("sound/world/gen.wav", Handle::default());
    }

    // Frame 1: initial spawn.
    app.world_mut()
        .write_message(PlaySoundEvent::LoopingEntity {
            entity_num: 7,
            path: "amb_global".to_owned(),
            pos: Vec3::new(100.0, 0.0, 0.0),
            volume: 0.5,
            range: 2000.0,
            active: true,
        });
    app.world_mut()
        .write_message(PlaySoundEvent::LoopingEntity {
            entity_num: 8,
            path: "sound/world/gen.wav".to_owned(),
            pos: Vec3::new(10.0, 0.0, 0.0),
            volume: 0.25,
            range: 600.0,
            active: true,
        });
    app.update();

    let (global_ent, spatial_ent) = {
        let loops = app.world().resource::<LoopingEntitySounds>();
        (loops.get(7).unwrap().entity, loops.get(8).unwrap().entity)
    };

    // Frame 2: change volume, range, and position on both loops.
    app.world_mut()
        .write_message(PlaySoundEvent::LoopingEntity {
            entity_num: 7,
            path: "amb_global".to_owned(),
            pos: Vec3::new(100.0, 0.0, 0.0),
            volume: 0.9,
            range: 2000.0,
            active: true,
        });
    app.world_mut()
        .write_message(PlaySoundEvent::LoopingEntity {
            entity_num: 8,
            path: "sound/world/gen.wav".to_owned(),
            pos: Vec3::new(25.0, 0.0, 0.0),
            volume: 0.8,
            range: 1600.0,
            active: true,
        });
    app.update();

    let loops = app.world().resource::<LoopingEntitySounds>();
    let updated_global = loops.get(7).unwrap();
    let updated_spatial = loops.get(8).unwrap();
    assert_eq!(
        updated_global.entity, global_ent,
        "global looping entity must update in place without respawning"
    );
    assert_eq!(
        updated_spatial.entity, spatial_ent,
        "spatial looping entity must update in place without respawning"
    );
    assert_eq!(updated_global.volume, 0.9);
    assert_eq!(
        (updated_spatial.volume, updated_spatial.range),
        (0.8, 1600.0)
    );

    let spatial_tf = app.world().get::<Transform>(spatial_ent).unwrap();
    assert_eq!(spatial_tf.translation, Vec3::new(25.0, 0.0, 0.0));

    let spatial_effects = app.world().get::<SampleEffects>(spatial_ent).unwrap();
    let spatial_node = spatial_effects
        .iter()
        .find_map(|e| app.world().get::<SpatialBasicNode>(e))
        .expect("spatial looping entity must own a SpatialBasicNode effect");
    assert_eq!(spatial_node.volume, linear_to_seedling_volume(0.8));
    assert_eq!(
        spatial_node.distance_attenuation,
        et_distance_attenuation(1600.0)
    );

    let global_effects = app.world().get::<SampleEffects>(global_ent).unwrap();
    let global_vol = global_effects
        .iter()
        .find_map(|e| app.world().get::<VolumeNode>(e))
        .expect("global looping entity must own a VolumeNode effect");
    assert_eq!(global_vol.volume, linear_to_seedling_volume(0.9));
}

#[test]
fn active_spatial_looping_entity_uses_hysteresis_then_stops_when_far() {
    let mut app = playback_test_app("");
    app.world_mut()
        .resource_mut::<SoundCache>()
        .insert_preloaded("sound/vehicles/tank/idle.wav", Handle::default());
    app.world_mut().spawn((
        SpatialListener3D,
        GlobalTransform::from_translation(Vec3::ZERO),
    ));

    // Frame 1: in range (`500 <= 1000 * 1.064`).
    app.world_mut()
        .write_message(PlaySoundEvent::LoopingEntity {
            entity_num: 10,
            path: "sound/vehicles/tank/idle.wav".to_owned(),
            pos: Vec3::new(500.0, 0.0, 0.0),
            volume: 1.0,
            range: 1000.0,
            active: true,
        });
    app.update();
    let ent = app
        .world()
        .resource::<LoopingEntitySounds>()
        .get(10)
        .expect("in-range loop should spawn")
        .entity;

    // Frame 2: just past base cutoff (1064) but inside hysteresis (1064 * 1.12 = 1191.68).
    app.world_mut()
        .write_message(PlaySoundEvent::LoopingEntity {
            entity_num: 10,
            path: "sound/vehicles/tank/idle.wav".to_owned(),
            pos: Vec3::new(1100.0, 0.0, 0.0),
            volume: 1.0,
            range: 1000.0,
            active: true,
        });
    app.update();
    assert_eq!(
        app.world()
            .resource::<LoopingEntitySounds>()
            .get(10)
            .map(|e| e.entity),
        Some(ent),
        "active loop inside hysteresis band must stay alive"
    );

    // Frame 3: beyond hysteresis cutoff -> despawned cleanly.
    app.world_mut()
        .write_message(PlaySoundEvent::LoopingEntity {
            entity_num: 10,
            path: "sound/vehicles/tank/idle.wav".to_owned(),
            pos: Vec3::new(1300.0, 0.0, 0.0),
            volume: 1.0,
            range: 1000.0,
            active: true,
        });
    app.update();
    assert!(
        app.world()
            .resource::<LoopingEntitySounds>()
            .get(10)
            .is_none()
    );
    assert!(app.world().get_entity(ent).is_err());
}

#[test]
fn streaming_sound_script_reuses_cached_streamed_wav_handle() {
    use bevy_seedling::context::SampleRate;
    use bevy_seedling::prelude::AudioSample;
    use etgold_vfs::{Vfs, VfsConfig};

    use crate::audio::cache::AudioVfs;

    let dir = std::env::temp_dir().join(format!(
        "etgold-playback-stream-cache-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let base = dir.join("base");
    let home = dir.join("home");
    std::fs::create_dir_all(base.join("etmain/sound/vo")).unwrap();
    std::fs::create_dir_all(home.join("etmain")).unwrap();
    std::fs::write(
        base.join("etmain/sound/vo/news.wav"),
        test_pcm_wav(1, 22_050, &[0i16; 2205]),
    )
    .unwrap();
    let vfs = Arc::new(Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap());

    let mut app = playback_test_app("news_stream { sound sound/vo/news.wav voice streaming }");
    app.init_resource::<Assets<AudioSample>>()
        .insert_resource(SampleRate::new(NonZeroU32::new(48_000).unwrap()))
        .insert_resource(AudioVfs::new(vfs));

    for _ in 0..2 {
        app.world_mut().write_message(PlaySoundEvent::Spatial {
            path: "news_stream".to_owned(),
            pos: Vec3::ZERO,
            volume: 1.0,
            max_distance: SOUND_RANGE_DEFAULT,
            bus: AudioBus::Effects,
        });
        app.update();
    }

    assert_eq!(app.world().resource::<Assets<AudioSample>>().len(), 1);
    assert_eq!(app.world().resource::<SoundCache>().streamed_count(), 1);
    let handles: Vec<_> = app
        .world_mut()
        .query::<&SamplePlayer>()
        .iter(app.world())
        .map(|p| p.sample.id())
        .collect();
    assert_eq!(handles.len(), 2);
    assert_eq!(handles[0], handles[1]);

    let _ = std::fs::remove_dir_all(&dir);
}

fn distant_playback_test_app(clip: Option<Arc<etgold_physics::ClipMap>>) -> App {
    let mut app = playback_test_app("");
    app.init_resource::<Time>()
        .init_resource::<DistantAudio>()
        .init_resource::<EnclosureCache>()
        .insert_resource(MapCollision { clip })
        .add_systems(
            Update,
            crate::audio::distant::update_distant_audio.after(handle_play_sound_events),
        );
    app
}

fn tall_wall_clipmap() -> Arc<etgold_physics::ClipMap> {
    use std::collections::HashMap;

    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspEntity, BspHeader, BspLeaf, BspMap,
        BspModel, BspNode, BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };
    use etgold_physics::{CONTENTS_SOLID, ClipMap};

    let mins = glam::Vec3::new(1_000.0, -2_048.0, -64.0);
    let maxs = glam::Vec3::new(1_128.0, 2_048.0, 512.0);
    let mut planes = vec![BspPlane {
        normal: glam::Vec3::X,
        dist: 0.0,
    }];
    let mut brush_sides = Vec::new();
    for (normal, dist) in [
        (glam::Vec3::X, maxs.x),
        (-glam::Vec3::X, -mins.x),
        (glam::Vec3::Y, maxs.y),
        (-glam::Vec3::Y, -mins.y),
        (glam::Vec3::Z, maxs.z),
        (-glam::Vec3::Z, -mins.z),
    ] {
        brush_sides.push(BspBrushSide {
            plane_num: planes.len() as i32,
            shader_num: 0,
        });
        planes.push(BspPlane { normal, dist });
    }
    let leaf = |cluster: i32, lmins: [i32; 3], lmaxs: [i32; 3]| BspLeaf {
        cluster,
        area: 0,
        mins: lmins,
        maxs: lmaxs,
        first_leaf_face: 0,
        num_leaf_faces: 0,
        first_leaf_brush: 0,
        num_leaf_brushes: 1,
    };
    let mut worldspawn = HashMap::new();
    worldspawn.insert("classname".to_owned(), "worldspawn".to_owned());
    let bsp = BspMap {
        header: BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: vec![BspEntity {
            properties: worldspawn,
        }],
        shaders: vec![BspShader {
            name: "textures/common/stone".to_owned(),
            surface_flags: 0,
            content_flags: CONTENTS_SOLID as i32,
        }],
        planes,
        nodes: vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-8192, -8192, -4096],
            maxs: [8192, 8192, 4096],
        }],
        leaves: vec![
            leaf(0, [0, -8192, -4096], [8192, 8192, 4096]),
            leaf(1, [-8192, -8192, -4096], [0, 8192, 4096]),
        ],
        leaf_faces: Vec::new(),
        leaf_brushes: vec![0],
        models: vec![BspModel {
            mins: glam::Vec3::new(-8192.0, -8192.0, -4096.0),
            maxs: glam::Vec3::new(8192.0, 8192.0, 4096.0),
            first_face: 0,
            num_faces: 0,
            first_brush: 0,
            num_brushes: 1,
        }],
        brushes: vec![BspBrush {
            first_side: 0,
            num_sides: 6,
            shader_num: 0,
        }],
        brush_sides,
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces: Vec::new(),
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    };
    Arc::new(ClipMap::from_bsp(&bsp))
}

#[test]
fn distant_gunfire_replaces_stock_stick_echo_with_delayed_los_distant_voice() {
    use std::time::Duration;

    use crate::audio::buses::DistantSpatialPool;
    use crate::audio::distant::SPEED_OF_SOUND_UPS;

    let mut app = distant_playback_test_app(Some(Arc::new(etgold_physics::ClipMap::empty())));
    {
        let mut cache = app.world_mut().resource_mut::<SoundCache>();
        cache.insert_preloaded(
            "sound/weapons/thompson/thompson_fire.wav",
            Handle::default(),
        );
        cache.insert_preloaded("sound/weapons/thompson/thompson_far.wav", Handle::default());
    }
    app.world_mut().spawn((
        SpatialListener3D,
        GlobalTransform::from_translation(Vec3::ZERO),
    ));

    let shooter_et = glam::Vec3::new(2_700.0, 0.0, 0.0);
    let stick_et = glam::Vec3::new(64.0, 0.0, 0.0);
    app.world_mut().write_message(PlaySoundEvent::Entity {
        entity_num: 5,
        channel: SoundChannel::Weapon,
        flags: SoundFlags::NONE,
        path: "sound/weapons/thompson/thompson_fire.wav".to_owned(),
        origin: Some(et_to_bevy_pos(shooter_et)),
        volume: 1.0,
        range: SOUND_RANGE_DEFAULT,
        bus: AudioBus::Effects,
    });
    app.world_mut().write_message(PlaySoundEvent::Spatial {
        path: "sound/weapons/thompson/thompson_far.wav".to_owned(),
        pos: et_to_bevy_pos(stick_et),
        volume: 1.0,
        max_distance: SOUND_RANGE_DEFAULT,
        bus: AudioBus::Effects,
    });

    // Frame 1: close pool gets 0 (both culled shot & stick echo suppressed); distant sound waits
    // in flight for `2700 / 13500 = 0.2 s`.
    app.update();
    assert_eq!(
        app.world_mut()
            .query_filtered::<&SamplePlayer, With<EffectsSpatialPool>>()
            .iter(app.world())
            .count(),
        0,
        "immediate stick echo must be suppressed so distant shot is never doubled"
    );
    assert_eq!(
        app.world_mut()
            .query_filtered::<&SamplePlayer, With<DistantSpatialPool>>()
            .iter(app.world())
            .count(),
        0,
        "distant shot must not play before its speed-of-sound arrival time"
    );
    {
        let distant = app.world().resource::<DistantAudio>();
        assert_eq!(distant.queued_len(), 1);
        let shot = &distant.queued_shots()[0];
        assert_eq!(
            shot.path.as_ref(),
            "sound/weapons/thompson/thompson_far.wav"
        );
        let expected_delay = f64::from(2_700.0 / SPEED_OF_SOUND_UPS);
        assert!((shot.at_secs - expected_delay).abs() < 1e-4);
    }

    // Frame 2: advance past arrival time -> single delayed voice at true emitter position.
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_millis(250));
    app.update();
    let distant_spawns: Vec<Vec3> = app
        .world_mut()
        .query_filtered::<&Transform, With<DistantSpatialPool>>()
        .iter(app.world())
        .map(|tf| tf.translation)
        .collect();
    assert_eq!(distant_spawns.len(), 1);
    assert!(distant_spawns[0].distance(et_to_bevy_pos(shooter_et)) < 1e-3);
    assert_eq!(
        app.world_mut()
            .query_filtered::<&SamplePlayer, With<EffectsSpatialPool>>()
            .iter(app.world())
            .count(),
        0
    );
}

#[test]
fn distant_uncovered_heavy_weapon_plays_delayed_and_occluded_wall_muffles_it() {
    use std::time::Duration;

    use crate::audio::buses::DistantSpatialPool;

    let run_case = |clip: Arc<etgold_physics::ClipMap>| -> (f32, f32) {
        let mut app = distant_playback_test_app(Some(clip));
        app.world_mut()
            .resource_mut::<SoundCache>()
            .insert_preloaded("sound/weapons/rocket/rocket_fire.wav", Handle::default());
        app.world_mut().spawn((
            SpatialListener3D,
            GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(0.0, 0.0, 48.0))),
        ));
        app.world_mut().write_message(PlaySoundEvent::Entity {
            entity_num: 9,
            channel: SoundChannel::Weapon,
            flags: SoundFlags::NONE,
            path: "sound/weapons/rocket/rocket_fire.wav".to_owned(),
            origin: Some(et_to_bevy_pos(glam::Vec3::new(2_500.0, 0.0, 16.0))),
            volume: 1.0,
            range: SOUND_RANGE_DEFAULT,
            bus: AudioBus::Effects,
        });
        app.update();
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_millis(250));
        app.update();

        let mut query = app
            .world_mut()
            .query_filtered::<(&EmitterMuffleCutoff, &SampleEffects), With<DistantSpatialPool>>();
        let world = app.world();
        let (muffle, effects) = query
            .single(world)
            .expect("distant rocket launch must spawn on DistantSpatialPool");
        let gain = effects
            .iter()
            .find_map(|e| world.get::<SpatialBasicNode>(e))
            .expect("distant voice must carry SpatialBasicNode")
            .volume
            .linear();
        (gain, muffle.0)
    };

    let (open_gain, open_cutoff) = run_case(Arc::new(etgold_physics::ClipMap::empty()));
    let (wall_gain, wall_cutoff) = run_case(tall_wall_clipmap());
    assert!(
        open_gain > wall_gain,
        "direct outdoor LOS must be louder than blocked wall ({open_gain} vs {wall_gain})"
    );
    assert!(
        open_cutoff > wall_cutoff && wall_cutoff <= 1_250.0,
        "direct outdoor LOS must be brighter than blocked wall ({open_cutoff} vs {wall_cutoff})"
    );
}

#[test]
fn distant_heavy_firefight_respects_probe_and_pool_budgets() {
    let mut app = distant_playback_test_app(Some(Arc::new(etgold_physics::ClipMap::empty())));
    app.world_mut().spawn((
        SpatialListener3D,
        GlobalTransform::from_translation(Vec3::ZERO),
    ));

    // 32 distant shooters + 4 distant dynamite explosions in one frame.
    for i in 0..32 {
        app.world_mut().write_message(PlaySoundEvent::Entity {
            entity_num: i + 1,
            channel: SoundChannel::Weapon,
            flags: SoundFlags::NONE,
            path: "sound/weapons/mp40/mp40_fire.wav".to_owned(),
            origin: Some(et_to_bevy_pos(glam::Vec3::new(
                2_200.0 + (i as f32) * 30.0,
                0.0,
                0.0,
            ))),
            volume: 1.0,
            range: SOUND_RANGE_DEFAULT,
            bus: AudioBus::Effects,
        });
    }
    for i in 0..4 {
        app.world_mut().write_message(PlaySoundEvent::Spatial {
            path: "sound/weapons/dynamite/dynamite_expl.wav".to_owned(),
            pos: et_to_bevy_pos(glam::Vec3::new(3_000.0, (i as f32) * 400.0, 0.0)),
            volume: 1.0,
            max_distance: SOUND_RANGE_DEFAULT,
            bus: AudioBus::Effects,
        });
    }

    app.update();

    assert_eq!(
        app.world_mut()
            .query_filtered::<&SamplePlayer, With<EffectsSpatialPool>>()
            .iter(app.world())
            .count(),
        0,
        "distant firefight must not consume EffectsSpatialPool voices"
    );
    let distant = app.world().resource::<DistantAudio>();
    assert_eq!(distant.queued_len(), MAX_DISTANT_LOS_PROBES_PER_FRAME);
    assert_eq!(
        distant
            .queued_shots()
            .iter()
            .filter(|s| s.path.contains("dynamite_expl_far"))
            .count(),
        4,
        "all 4 distant explosions must win the per-frame distant probe budget ahead of small arms"
    );
}
