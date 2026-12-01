use super::classify::{
    EXPLOSION_PITCH_VARIATION, FOOTSTEP_PITCH_VARIATION, GUNSHOT_PITCH_VARIATION,
    IMPACT_PITCH_VARIATION,
};
use std::num::NonZeroU32;
use std::sync::Arc;

use super::buffered::{BUFFERED_SOUND_FALLBACK_MS, MAX_BUFFERED_SOUND_SCRIPTS};
use super::spawn::streamed_wav_sample;
use super::*;
use crate::audio::buses::{EffectsBusPool, EffectsSpatialPool, VoiceBusPool};
use crate::audio::cache::SoundCache;
use crate::audio::scripts::parse_sound_scripts;
use crate::audio::stream::test_pcm_wav;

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
        sound_path: String::new(),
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
