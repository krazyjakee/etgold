use std::num::NonZeroU32;

use bevy_seedling::context::SampleRate;
use bevy_seedling::prelude::AudioSample;
use etgold_vfs::{Vfs, VfsConfig};

use super::*;
use crate::audio::buses::{AudioBusEnergyTracker, AudioBusVolumes, AudioMixGains};
use crate::audio::music::MusicCommand;
use crate::audio::playback::ClearLoopingSoundsEvent;
use crate::audio::stream::test_pcm_wav;
use crate::ui::UiScreen;

fn temp_vfs_dir(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "etgold-audio-runtime-{label}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn map_names_are_bare() {
    assert_eq!(bare_map_name("maps/Oasis.bsp"), "oasis");
    assert_eq!(bare_map_name("goldrush"), "goldrush");
}

#[test]
fn sound_cache_clears_automatically_when_audio_vfs_changes() {
    let root = temp_vfs_dir("cache-reset");
    let base = root.join("base");
    let home = root.join("home");
    std::fs::create_dir_all(base.join("etmain")).unwrap();
    std::fs::create_dir_all(home.join("etmain")).unwrap();

    let mut app = App::new();
    app.init_resource::<SoundCache>()
        .add_systems(Update, clear_sound_cache_on_vfs_change);

    // Sound requested before VFS mount is tombstoned.
    assert!(
        app.world_mut()
            .resource_mut::<SoundCache>()
            .load_or_get("sound/menu/select.wav", None, None, None)
            .is_none()
    );
    assert!(
        app.world()
            .resource::<SoundCache>()
            .is_missing("sound/menu/select.wav")
    );
    app.update();
    assert_eq!(app.world().resource::<SoundCache>().missing_count(), 1);

    // Mounting AudioVfs triggers is_changed() and clears tombstones.
    let vfs1 = Arc::new(Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap());
    app.insert_resource(AudioVfs::new(vfs1));
    app.update();
    assert_eq!(app.world().resource::<SoundCache>().missing_count(), 0);
    assert!(
        !app.world()
            .resource::<SoundCache>()
            .is_missing("sound/menu/select.wav")
    );

    // Unchanged AudioVfs preserves tombstones across frames.
    assert!(
        app.world_mut()
            .resource_mut::<SoundCache>()
            .load_or_get("sound/custom/downloaded.wav", None, None, None)
            .is_none()
    );
    app.update();
    assert_eq!(app.world().resource::<SoundCache>().missing_count(), 1);

    // Remounting AudioVfs clears tombstones again.
    let vfs2 = Arc::new(Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap());
    app.insert_resource(AudioVfs::new(vfs2));
    app.update();
    assert_eq!(app.world().resource::<SoundCache>().missing_count(), 0);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn drive_music_waits_for_sample_rate_and_tracks_menu_screen_lifecycle() {
    let root = temp_vfs_dir("menu-music");
    let base = root.join("base");
    let home = root.join("home");
    std::fs::create_dir_all(base.join("etmain/sound/music")).unwrap();
    std::fs::create_dir_all(home.join("etmain")).unwrap();
    std::fs::write(
        base.join("etmain/sound/music/menu_server.wav"),
        test_pcm_wav(2, 22_050, &[0i16; 2 * 220]),
    )
    .unwrap();
    let vfs = Arc::new(Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap());

    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<Time<Real>>()
        .init_resource::<Assets<AudioSample>>()
        .init_resource::<SoundCache>()
        .init_resource::<AudioMixGains>()
        .init_resource::<MusicPlayer>()
        .insert_resource(AudioVfs::new(vfs))
        .add_message::<MusicCommand>()
        .add_message::<LocalCommandEvent>()
        .add_message::<ClearLoopingSoundsEvent>()
        .add_systems(Update, drive_music);

    // Before SampleRate exists: menu music must wait rather than fall back to 48_000 Hz.
    app.update();
    assert!(app.world().resource::<MusicPlayer>().entity.is_none());
    assert!(
        app.world()
            .resource::<MusicPlayer>()
            .state
            .current
            .is_none()
    );

    // Explicit start command before SampleRate is deferred, not initialized at a guessed rate.
    app.world_mut().write_message(MusicCommand::Start {
        intro: MENU_MUSIC_TRACK.to_owned(),
        loop_track: MENU_MUSIC_TRACK.to_owned(),
        fade_in_ms: 0,
    });
    app.update();
    assert!(app.world().resource::<MusicPlayer>().entity.is_none());
    assert_eq!(
        app.world()
            .resource::<MusicPlayer>()
            .pending_play
            .as_deref(),
        Some(MENU_MUSIC_TRACK)
    );

    // Once the real SampleRate resource arrives, StreamedWav uses that exact rate.
    let out_rate = NonZeroU32::new(44_100).unwrap();
    app.insert_resource(SampleRate::new(out_rate));
    app.update();
    let menu_entity = app
        .world()
        .resource::<MusicPlayer>()
        .entity
        .expect("music should spawn once SampleRate is ready");
    assert!(app.world().resource::<MusicPlayer>().pending_play.is_none());
    let assets = app.world().resource::<Assets<AudioSample>>();
    assert_eq!(assets.len(), 1);
    let (_, sample) = assets.iter().next().unwrap();
    assert_eq!(sample.original_sample_rate(), out_rate);
    assert_eq!(sample.get().sample_rate(), Some(out_rate));

    // Transitioning MainMenu -> ServerBrowser keeps the same music stream playing.
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::ServerBrowser);
    app.update();
    assert_eq!(
        app.world().resource::<MusicPlayer>().entity,
        Some(menu_entity)
    );

    // Entering Connecting stops menu music cleanly.
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::Connecting);
    app.update();
    assert!(app.world().resource::<MusicPlayer>().entity.is_none());
    assert!(
        app.world()
            .resource::<MusicPlayer>()
            .state
            .current
            .is_none()
    );

    // Returning to MainMenu (disconnect) restores looping menu music.
    app.world_mut()
        .resource_mut::<NextState<UiScreen>>()
        .set(UiScreen::MainMenu);
    app.update();
    let player = app.world().resource::<MusicPlayer>();
    assert!(player.entity.is_some());
    assert_eq!(player.state.current.as_deref(), Some(MENU_MUSIC_TRACK));
    assert_eq!(player.state.loop_track.as_deref(), Some(MENU_MUSIC_TRACK));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pending_ui_audio_emits_deduplicated_ui_bus_sounds() {
    #[derive(Resource, Default)]
    struct Collected(Vec<(String, f32, AudioBus)>);

    fn collect(mut reader: MessageReader<PlaySoundEvent>, mut out: ResMut<Collected>) {
        for ev in reader.read() {
            if let PlaySoundEvent::Global { path, volume, bus } = ev {
                out.0.push((path.clone(), *volume, *bus));
            }
        }
    }

    let mut app = App::new();
    app.init_resource::<PendingUiAudio>()
        .init_resource::<Collected>()
        .add_message::<PlaySoundEvent>()
        .add_systems(Update, (flush_pending_ui_audio, collect).chain());

    {
        let mut pending = app.world_mut().resource_mut::<PendingUiAudio>();
        pending.push(UiAudioCue::Hover);
        pending.push(UiAudioCue::Hover);
        pending.push(UiAudioCue::Select);
        pending.push(UiAudioCue::Cancel);
    }
    app.update();

    let emitted = &app.world().resource::<Collected>().0;
    assert_eq!(
        emitted.as_slice(),
        &[
            (
                "sound/menu/filter.wav".to_owned(),
                UiAudioCue::HOVER_VOLUME,
                AudioBus::Ui
            ),
            ("sound/menu/select.wav".to_owned(), 1.0, AudioBus::Ui),
            ("sound/menu/cancel.wav".to_owned(), 1.0, AudioBus::Ui),
        ]
    );
    assert!(UiAudioCue::Hover.volume() < 0.5);
    assert!(UiAudioCue::Hover.volume() < UiAudioCue::Select.volume());
}

fn sine_samples(channels: u16, rate: u32, frames: usize, freq_hz: f32) -> Vec<i16> {
    let mut out = Vec::with_capacity(frames * usize::from(channels));
    for i in 0..frames {
        let t = i as f32 / rate as f32;
        let sample = ((2.0 * std::f32::consts::PI * freq_hz * t).sin() * 18_000.0) as i16;
        for _ in 0..channels {
            out.push(sample);
        }
    }
    out
}

#[test]
fn audio_output_energy_reaches_all_four_buses() {
    use crate::audio::playback::play_sound_from_cgame;
    use etgold_cgame::{CGameAudioEvent, CGameVoiceChat, PlayerClass as CgPlayerClass};

    let root = temp_vfs_dir("bus-energy-smoke");
    let base = root.join("base");
    let home = root.join("home");
    for dir in [
        "etmain/sound/music",
        "etmain/sound/maps",
        "etmain/sound/world",
        "etmain/sound/weapons/mp40",
        "etmain/sound/chat/allies",
        "etmain/sound/menu",
        "etmain/scripts",
    ] {
        std::fs::create_dir_all(base.join(dir)).unwrap();
    }
    std::fs::create_dir_all(home.join("etmain")).unwrap();

    let music_wav = test_pcm_wav(2, 22_050, &sine_samples(2, 22_050, 441, 220.0));
    let wind_wav = test_pcm_wav(1, 22_050, &sine_samples(1, 22_050, 441, 330.0));
    let fire_wav = test_pcm_wav(1, 22_050, &sine_samples(1, 22_050, 441, 440.0));
    let voice_wav = test_pcm_wav(1, 22_050, &sine_samples(1, 22_050, 441, 550.0));
    let click_wav = test_pcm_wav(1, 22_050, &sine_samples(1, 22_050, 441, 880.0));

    std::fs::write(base.join("etmain/sound/music/menu_server.wav"), &music_wav).unwrap();
    std::fs::write(base.join("etmain/sound/world/wind.wav"), &wind_wav).unwrap();
    std::fs::write(
        base.join("etmain/sound/weapons/mp40/mp40_fire.wav"),
        &fire_wav,
    )
    .unwrap();
    std::fs::write(base.join("etmain/sound/chat/allies/medic.wav"), &voice_wav).unwrap();
    std::fs::write(base.join("etmain/sound/menu/select.wav"), &click_wav).unwrap();
    std::fs::write(
        base.join("etmain/sound/maps/oasis.sps"),
        r#"speakerScript {
            speakerDef {
                noise "sound/world/wind.wav"
                origin 0 0 64
                looped "on"
                broadcast "global"
                volume 127
            }
        }"#,
    )
    .unwrap();
    std::fs::write(
        base.join("etmain/scripts/wm_allies_chat.voice"),
        r#"male
        Medic {
            sound/chat/allies/medic.wav "I need a Medic!"
        }"#,
    )
    .unwrap();

    let vfs = Arc::new(Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap());
    let out_rate = NonZeroU32::new(48_000).unwrap();

    let mut app = App::new();
    app.add_plugins(bevy::state::app::StatesPlugin)
        .init_state::<UiScreen>()
        .init_resource::<Time<Real>>()
        .init_resource::<Assets<AudioSample>>()
        .init_resource::<SoundCache>()
        .init_resource::<AudioBusVolumes>()
        .init_resource::<AudioMixGains>()
        .init_resource::<AudioBusEnergyTracker>()
        .init_resource::<MusicPlayer>()
        .init_resource::<PendingUiAudio>()
        .init_resource::<SoundScripts>()
        .init_resource::<ScriptSpeakers>()
        .init_resource::<VoiceChatLists>()
        .init_resource::<VoiceSpriteTimers>()
        .init_resource::<ChannelSounds>()
        .init_resource::<BufferedSoundScripts>()
        .init_resource::<AudioRng>()
        .init_resource::<CvarStore>()
        .init_resource::<HudViewModel>()
        .insert_resource(SampleRate::new(out_rate))
        .insert_resource(AudioVfs::new(vfs))
        .add_message::<MusicCommand>()
        .add_message::<LocalCommandEvent>()
        .add_message::<ClearLoopingSoundsEvent>()
        .add_message::<PlaySoundEvent>()
        .add_message::<LoadMapRequest>()
        .add_message::<SpeakerScriptLoad>()
        .add_message::<ScriptSpeakerCommand>()
        .add_message::<VoiceChatEvent>()
        .add_message::<ConsolePrintEvent>()
        .add_systems(
            Update,
            (
                load_voice_lists,
                load_map_audio_scripts,
                flush_pending_ui_audio,
                track_play_sound_bus_energy,
                tick_script_speakers,
                handle_voice_chats,
                drive_music,
            )
                .chain(),
        );

    // Pre-populate handle stubs so headless test systems (without AssetServer) spawn emitters.
    {
        let mut cache = app.world_mut().resource_mut::<SoundCache>();
        cache.insert_preloaded("sound/world/wind.wav", Handle::default());
        cache.insert_preloaded("sound/chat/allies/medic.wav", Handle::default());
    }

    // (a) Main Menu automatically starts `sound/music/menu_server.wav` -> Music bus.
    app.update();
    let music = app.world().resource::<AudioBusEnergyTracker>().music;
    assert!(
        music.is_audible(),
        "Main Menu music must produce non-silent PCM energy on Music bus: {music:?}"
    );

    // (b) Offline map loads `sound/maps/oasis.sps` ambient speaker -> Effects bus.
    app.world_mut().write_message(LoadMapRequest::new("oasis"));
    app.update();
    let fx_after_sps = app.world().resource::<AudioBusEnergyTracker>().effects;
    assert!(
        fx_after_sps.is_audible() && fx_after_sps.events >= 1,
        "Map .sps ambient speaker must produce non-silent PCM energy on Effects bus: {fx_after_sps:?}"
    );

    // (c) Weapon fire, voice chat, and UI click -> Effects, Voice, and Ui buses.
    let weapon_ev = play_sound_from_cgame(&CGameAudioEvent::Spatial {
        sound_path: "sound/weapons/mp40/mp40_fire.wav".to_owned(),
        origin: glam::Vec3::new(10.0, 20.0, 30.0),
        entity_num: Some(1),
        volume: 1.0,
        max_distance: 2048.0,
    })
    .expect("weapon fire must map to PlaySoundEvent");
    app.world_mut().write_message(weapon_ev);
    app.world_mut().write_message(VoiceChatEvent {
        chat: CGameVoiceChat {
            mode: VoiceChatMode::Team,
            client_num: 1,
            voice_id: "Medic".to_owned(),
            voice_only: false,
            origin: None,
            random: 0.0,
            vsay_num: 0,
            custom_message: String::new(),
        },
        sender_team: Team::Allies,
        sender_name: "Miller".to_owned(),
        sender_class: (CgPlayerClass::Soldier, CgPlayerClass::Soldier),
        local_team: Team::Allies,
        sender_pos: None,
        sender_location: None,
        sender_body: None,
    });
    app.world_mut()
        .resource_mut::<PendingUiAudio>()
        .push(UiAudioCue::Select);
    app.update();

    let tracker = app.world().resource::<AudioBusEnergyTracker>();
    assert!(
        tracker.effects.events >= 2 && tracker.effects.is_audible(),
        "Effects bus must receive both .sps speaker and weapon fire energy: {:?}",
        tracker.effects
    );
    assert!(
        tracker.voice.is_audible(),
        "Voice bus must receive non-silent PCM energy from voice chat: {:?}",
        tracker.voice
    );
    assert!(
        tracker.ui.is_audible(),
        "Ui bus must receive non-silent PCM energy from UI click: {:?}",
        tracker.ui
    );
    assert!(
        tracker.all_sub_buses_audible(),
        "All four audio buses (Music, Effects, Voice, Ui) + Master must be audible"
    );

    let _ = std::fs::remove_dir_all(&root);
}
