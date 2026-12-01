//! Diagnostic bus-energy tap fed from playback requests (active only while an
//! [`AudioBusEnergyTracker`] resource exists).

use std::num::NonZeroU32;
use std::sync::Arc;

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy_seedling::context::SampleRate;

use crate::audio::buses::{AudioBus, AudioBusEnergyTracker, AudioBusVolumes, AudioMixGains};
use crate::audio::cache::{
    AudioVfs, is_menu_sound_path, normalize_sound_path_cow, read_sound_bytes, wav_vfs_path,
};
use crate::audio::playback::{
    LoopingEntitySounds, PlaySoundEvent, resolve_sound, resolve_vsay_sound_path,
};
use crate::audio::scripts::SoundScripts;
use crate::audio::voice::VoiceChatLists;

/// Fallback output rate used by [`AudioEnergyTap`] when `SampleRate` is absent (headless tests).
const DEFAULT_TAP_SAMPLE_RATE: NonZeroU32 = NonZeroU32::new(48_000).unwrap();

/// Optional diagnostic energy-tap resources bundled into a single [`SystemParam`].
#[derive(SystemParam)]
pub struct AudioEnergyTap<'w> {
    vfs: Option<Res<'w, AudioVfs>>,
    sample_rate: Option<Res<'w, SampleRate>>,
    volumes: Option<Res<'w, AudioBusVolumes>>,
    gains: Option<Res<'w, AudioMixGains>>,
    tracker: Option<ResMut<'w, AudioBusEnergyTracker>>,
}

impl AudioEnergyTap<'_> {
    /// Decodes `path` from the VFS and records its output energy on `bus`.
    pub fn tap_sound(&mut self, bus: AudioBus, path: &str, source_gain: f32) {
        let Some(tracker) = self.tracker.as_deref_mut() else {
            return;
        };
        let rate = self
            .sample_rate
            .as_deref()
            .map_or(DEFAULT_TAP_SAMPLE_RATE, SampleRate::get);
        let volumes = self.volumes.as_deref().copied().unwrap_or_default();
        let gains = self.gains.as_deref().copied().unwrap_or_default();
        tap_vfs_wav(
            tracker,
            self.vfs.as_deref(),
            path,
            rate,
            bus,
            source_gain,
            &volumes,
            &gains,
        );
    }
}

/// Records the energy of the PCM WAV behind `path` (decoded once per path and rate).
#[allow(clippy::too_many_arguments)]
pub(super) fn tap_vfs_wav(
    tracker: &mut AudioBusEnergyTracker,
    vfs: Option<&AudioVfs>,
    path: &str,
    out_rate: NonZeroU32,
    bus: AudioBus,
    source_gain: f32,
    volumes: &AudioBusVolumes,
    gains: &AudioMixGains,
) {
    let (Some(vfs), Some(wav)) = (vfs, wav_vfs_path(path)) else {
        return;
    };
    tracker.tap_cached_or_decode_wav(&wav, bus, out_rate, source_gain, volumes, gains, || {
        read_sound_bytes(&vfs.0, &wav).ok().map(Arc::from)
    });
}

/// Observes [`PlaySoundEvent`] messages and records real decoded PCM bus energy into
/// [`AudioBusEnergyTracker`] across `Effects`, `Voice`, `Ui`, and `Music` buses.
pub fn track_play_sound_bus_energy(
    mut events: MessageReader<PlaySoundEvent>,
    scripts: Res<SoundScripts>,
    voices: Res<VoiceChatLists>,
    loops: Option<Res<LoopingEntitySounds>>,
    mut tap: AudioEnergyTap<'_>,
) {
    if events.is_empty() {
        return;
    }
    for ev in events.read() {
        match ev {
            // Menu audio bypasses `.sounds` scripts (see `handle_play_sound_events`).
            PlaySoundEvent::Global { path, volume, bus } if is_menu_sound_path(path) => {
                tap.tap_sound(*bus, path, *volume);
            }
            PlaySoundEvent::Global { path, volume, bus }
            | PlaySoundEvent::Spatial {
                path, volume, bus, ..
            }
            | PlaySoundEvent::Entity {
                path, volume, bus, ..
            } => {
                let resolved = resolve_sound(&scripts, path, 0);
                tap.tap_sound(*bus, &resolved.file, *volume);
            }
            PlaySoundEvent::LoopingEntity {
                entity_num,
                path,
                volume,
                active: true,
                ..
            } => {
                if loops
                    .as_deref()
                    .and_then(|l| l.get_sound(*entity_num, path))
                    .is_some()
                {
                    continue;
                }
                let resolved = resolve_sound(&scripts, &normalize_sound_path_cow(path), 0);
                tap.tap_sound(AudioBus::Effects, &resolved.file, *volume);
            }
            PlaySoundEvent::Vsay { voice_id, .. } => {
                let path = voices
                    .allies
                    .lookup(voice_id, 0.0, -1)
                    .map(|v| v.sound.clone())
                    .unwrap_or_else(|| resolve_vsay_sound_path(voice_id));
                tap.tap_sound(AudioBus::Voice, &path, 1.0);
            }
            PlaySoundEvent::LoopingEntity { active: false, .. }
            | PlaySoundEvent::StopEntity { .. } => {}
        }
    }
}
