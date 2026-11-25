//! Firewheel 3D spatial audio (`bevy_seedling 0.9.0`), bus volume routing, VFS-backed
//! `.wav`/`.ogg` sample caching, and entity looping-sound lifecycle management.
//!
//! All public Bevy events and positions use Bevy's **Y-up** coordinate space
//! (`bevy::prelude::Vec3`). Callers holding native id Tech 3 / W:ET **Z-up**
//! coordinates (`glam::Vec3`) can convert them with [`et_pos_to_bevy`].

pub mod buses;
pub mod cache;
pub mod playback;

use bevy::prelude::*;
use bevy_seedling::SeedlingCorePlugin;
use bevy_seedling::prelude::{DefaultSpatialScale, SeedlingPlugins};

pub use buses::{
    AudioBus, AudioBusVolumes, EffectsBusNode, EffectsBusPool, EffectsSpatialPool, MusicBusNode,
    MusicBusPool, UiBusNode, UiBusPool, VoiceBusNode, VoiceBusPool, VoiceSpatialPool,
    setup_audio_buses, sync_bus_volumes,
};
pub use cache::{AudioVfs, SoundCache, normalize_sound_path};
pub use playback::{
    ActiveLoopingSound, ClearLoopingSoundsEvent, DEFAULT_ET_SPATIAL_SCALE,
    DEFAULT_VSAY_MAX_DISTANCE, LoopingEntitySounds, PlaySoundEvent, SPATIAL_REFERENCE_DISTANCE,
    attach_spatial_listener_to_camera, compute_spatial_scale, handle_clear_looping_sounds,
    handle_play_sound_events, resolve_vsay_sound_path,
};

/// Converts a native Wolfenstein: Enemy Territory **Z-up** position (`glam::Vec3`)
/// into Bevy's right-handed **Y-up** coordinate space (`(x, z, -y)`).
#[inline]
#[must_use]
pub fn et_pos_to_bevy(v: glam::Vec3) -> Vec3 {
    Vec3::new(v.x, v.z, -v.y)
}

/// Top-level Bevy plugin wiring `bevy_seedling 0.9.0` Firewheel 3D spatial audio,
/// per-bus volume routing (`Master`, `Effects`, `Music`, `Voice`, `Ui`), VFS sample
/// caching, and looping entity sound tracking.
#[derive(Debug, Default, Clone, Copy)]
pub struct EtAudioPlugin;

impl Plugin for EtAudioPlugin {
    fn build(&self, app: &mut App) {
        if !app.is_plugin_added::<SeedlingCorePlugin>() {
            app.add_plugins(SeedlingPlugins);
        }

        app.insert_resource(DefaultSpatialScale(Vec3::splat(DEFAULT_ET_SPATIAL_SCALE)))
            .init_resource::<AudioBusVolumes>()
            .init_resource::<SoundCache>()
            .init_resource::<LoopingEntitySounds>()
            .add_message::<PlaySoundEvent>()
            .add_message::<ClearLoopingSoundsEvent>()
            .add_systems(Startup, buses::setup_audio_buses)
            .add_systems(
                Update,
                (
                    playback::attach_spatial_listener_to_camera,
                    buses::sync_bus_volumes,
                    playback::handle_clear_looping_sounds,
                    playback::handle_play_sound_events,
                ),
            );
    }
}
