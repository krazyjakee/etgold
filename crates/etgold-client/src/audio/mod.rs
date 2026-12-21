//! Firewheel 3D audio (`bevy_seedling 0.9.0`) with Wolfenstein: Enemy Territory semantics:
//! `(entity, channel)` sound slots and `S_SpatializeOrigin` attenuation, `.sounds` scripts and
//! `.sps` map speakers, background music with streamed WAV, `.voice` voice chats, the announcer,
//! and audio cvars (bus volumes with `s_volume` aliases, focus muting, device selection).
//!
//! All public Bevy events and positions use Bevy's **Y-up** coordinate space
//! (`bevy::prelude::Vec3`); native id Tech 3 / W:ET **Z-up** coordinates are converted with
//! [`crate::render::coords::et_to_bevy_pos`].

pub mod announcer;
pub mod buses;
pub mod cache;
pub mod channels;
pub mod distant;
pub(crate) mod hq;
pub mod music;
pub mod playback;
pub mod reverb;
pub mod runtime;
pub mod scripts;
pub mod settings;
pub mod speakers;
pub mod stream;
pub mod vehicle_engine;
pub mod vehicle_horn;
pub mod voice;

use bevy::prelude::*;
use bevy_seedling::SeedlingCorePlugin;
use bevy_seedling::context::AudioContextConfig;
use bevy_seedling::prelude::{
    DefaultSpatialScale, FirewheelConfig, RegisterNode, SeedlingPlugins, SeedlingSystems,
};

use crate::cmd::{CmdSystems, LocalCommandEvent};
use crate::ui::CvarStore;

pub use announcer::{AnnouncerCue, AnnouncerEvent, AnnouncerState};
pub use buses::{
    AmbientSpatialPool, AudioBus, AudioBusEnergyTracker, AudioBusVolumes, AudioMixGains,
    EffectsBusPool, EffectsSpatialPool, MusicBusPool, UiBusPool, VoiceBusPool, VoiceSpatialPool,
};
pub use cache::{AudioVfs, SoundCache, normalize_sound_path};
pub use channels::{SOUND_RANGE_DEFAULT, SoundChannel, SoundFlags, et_distance_gain};
pub use music::{
    MusicCommand, intermission_music_command, music_from_configstrings, parse_music_server_command,
};
use playback::DEFAULT_ET_SPATIAL_SCALE;
pub use playback::{
    BufferedSoundScripts, ChannelSounds, ClearLoopingSoundsEvent, LoopingEntitySounds,
    PlaySoundEvent, SoundEntityOrigins, handle_play_sound_events, play_sound_from_cgame,
    resolve_vsay_sound_path,
};
pub use runtime::{
    MENU_MUSIC_TRACK, MusicPlayer, PendingUiAudio, UiAudioCue, drain_egui_ui_audio,
    is_menu_music_screen, queue_egui_ui_audio,
};
pub use scripts::{AudioRng, SoundScripts};
pub use speakers::{ScriptSpeakerCommand, ScriptSpeakers, SpeakerAction, SpeakerScriptLoad};
pub use vehicle_engine::{
    ClassicEngineObservation, VehicleAudioKey, VehicleEngineAudio, VehicleEngineFeed,
    classify_vehicle_engine_loop, classify_vehicle_rev_cue, update_vehicle_engine_audio,
};
pub use voice::{VoiceChatEvent, VoiceChatLists, VoiceSpriteTimers};

/// Top-level ET audio plugin.
#[derive(Debug, Default, Clone, Copy)]
pub struct EtAudioPlugin;

impl Plugin for EtAudioPlugin {
    fn build(&self, app: &mut App) {
        if !app.is_plugin_added::<SeedlingCorePlugin>() {
            app.add_plugins(SeedlingPlugins);
        }

        // Size Firewheel's node graph and immediate event buffer for busy 32-player matches and
        // map speaker transitions so rapid voice spawns never overflow the audio thread queue.
        app.register_node::<buses::UnderwaterLowpassNode>();
        app.register_node::<firewheel::nodes::freeverb::FreeverbNode>();
        app.register_node::<reverb::VehicleReflectionsNode>();
        app.insert_resource(AudioContextConfig(FirewheelConfig {
            channel_capacity: 256,
            initial_node_capacity: 384,
            initial_edge_capacity: 1024,
            immediate_event_capacity: 2048,
            ..Default::default()
        }))
        .insert_resource(DefaultSpatialScale(Vec3::splat(DEFAULT_ET_SPATIAL_SCALE)))
        .init_resource::<AudioBusVolumes>()
        .init_resource::<AudioMixGains>()
        .init_resource::<SoundCache>()
        .init_resource::<LoopingEntitySounds>()
        .init_resource::<VehicleEngineFeed>()
        .init_resource::<VehicleEngineAudio>()
        .init_resource::<distant::DistantAudio>()
        .init_resource::<ChannelSounds>()
        .init_resource::<BufferedSoundScripts>()
        .init_resource::<SoundScripts>()
        .init_resource::<ScriptSpeakers>()
        .init_resource::<VoiceChatLists>()
        .init_resource::<VoiceSpriteTimers>()
        .init_resource::<MusicPlayer>()
        .init_resource::<PendingUiAudio>()
        .init_resource::<AnnouncerState>()
        .init_resource::<runtime::ObjectiveRadio>()
        .init_resource::<runtime::WeaponScriptsLoadState>()
        .init_resource::<AudioRng>()
        .init_resource::<reverb::EnclosureCache>()
        .init_resource::<reverb::ReverbState>()
        .add_message::<PlaySoundEvent>()
        .add_message::<ClearLoopingSoundsEvent>()
        .add_message::<MusicCommand>()
        .add_message::<VoiceChatEvent>()
        .add_message::<AnnouncerEvent>()
        .add_message::<SpeakerScriptLoad>()
        .add_message::<ScriptSpeakerCommand>()
        .add_systems(
            Startup,
            (
                buses::setup_audio_buses,
                settings::register_audio_cvars_and_commands,
            ),
        )
        .add_systems(
            Update,
            (
                playback::attach_spatial_listener_to_camera,
                settings::sync_volume_cvars.run_if(resource_exists_and_changed::<CvarStore>),
                settings::sync_voice_alias_cvars.run_if(resource_exists_and_changed::<CvarStore>),
                settings::update_focus_mute,
                settings::apply_output_device
                    .after(CmdSystems::Execute)
                    .run_if(
                        resource_exists_and_changed::<CvarStore>
                            .or_eager(on_message::<LocalCommandEvent>),
                    ),
                runtime::clear_sound_cache_on_vfs_change,
                runtime::load_voice_lists.run_if(resource_exists_and_changed::<AudioVfs>),
                runtime::run_announcer,
                runtime::handle_say_player_class
                    .after(CmdSystems::Execute)
                    .run_if(on_message::<LocalCommandEvent>),
                runtime::load_map_audio_scripts.after(runtime::clear_sound_cache_on_vfs_change),
                runtime::load_weapon_scripts
                    .after(runtime::clear_sound_cache_on_vfs_change)
                    .run_if(runtime::weapon_scripts_need_sync),
                runtime::play_announcer_events
                    .after(runtime::run_announcer)
                    .run_if(on_message::<AnnouncerEvent>),
                runtime::flush_pending_ui_audio.run_if(|p: Res<PendingUiAudio>| !p.is_empty()),
            ),
        )
        .add_systems(
            Update,
            (
                vehicle_horn::play_vehicle_horns.before(playback::handle_play_sound_events),
                runtime::track_play_sound_bus_energy
                    .after(runtime::play_announcer_events)
                    .after(runtime::flush_pending_ui_audio)
                    .after(vehicle_horn::play_vehicle_horns)
                    .run_if(
                        resource_exists::<AudioBusEnergyTracker>
                            .and_then(on_message::<PlaySoundEvent>),
                    ),
                playback::handle_clear_looping_sounds.run_if(on_message::<ClearLoopingSoundsEvent>),
                playback::follow_entity_sounds.after(playback::handle_clear_looping_sounds),
                playback::handle_play_sound_events
                    .after(runtime::clear_sound_cache_on_vfs_change)
                    .after(runtime::load_map_audio_scripts)
                    .after(runtime::load_voice_lists)
                    .after(runtime::play_announcer_events)
                    .after(runtime::flush_pending_ui_audio)
                    .after(playback::handle_clear_looping_sounds)
                    .after(playback::follow_entity_sounds),
                runtime::handle_voice_chats
                    .after(runtime::clear_sound_cache_on_vfs_change)
                    .after(runtime::load_voice_lists)
                    .after(settings::sync_voice_alias_cvars)
                    .after(playback::handle_clear_looping_sounds)
                    .after(playback::handle_play_sound_events)
                    .run_if(on_message::<VoiceChatEvent>),
                playback::play_buffered_sound_scripts
                    .after(runtime::clear_sound_cache_on_vfs_change)
                    .after(runtime::load_map_audio_scripts)
                    .after(playback::handle_play_sound_events)
                    .after(runtime::handle_voice_chats)
                    .run_if(|b: Res<BufferedSoundScripts>| !b.is_empty()),
                runtime::tick_script_speakers
                    .after(runtime::clear_sound_cache_on_vfs_change)
                    .after(runtime::load_map_audio_scripts),
                runtime::drive_music
                    .after(CmdSystems::Execute)
                    .after(runtime::clear_sound_cache_on_vfs_change),
                buses::sync_bus_volumes
                    .after(settings::sync_volume_cvars)
                    .after(settings::update_focus_mute)
                    .after(runtime::drive_music)
                    .run_if(
                        resource_changed::<AudioBusVolumes>
                            .or_eager(resource_changed::<AudioMixGains>),
                    ),
            ),
        )
        .add_systems(
            Last,
            // After pool assignment, before seedling diffs node params to the audio thread.
            (
                playback::update_rear_head_shadow,
                reverb::update_environmental_reverb,
            )
                .after(SeedlingSystems::Pool)
                .before(SeedlingSystems::Queue),
        )
        .add_systems(
            PostUpdate,
            (
                buses::sync_underwater_audio_filter
                    .after(crate::render::fog::update_underwater_system),
                vehicle_engine::update_vehicle_engine_audio
                    .after(crate::bridge::net_loop::route_cgame_output_system)
                    .after(crate::bridge::world::sync_live_camera_system)
                    .before(TransformSystems::Propagate),
                distant::update_distant_audio
                    .after(crate::bridge::net_loop::route_cgame_output_system)
                    .after(crate::bridge::world::sync_live_camera_system)
                    .before(TransformSystems::Propagate),
            ),
        );
    }
}
