//! Sample loading (cached or streamed) and spawning of sample-player entities on the mixing
//! buses, including `S_StartSoundEx` channel-slot starts.

use std::num::NonZeroU32;
use std::sync::Arc;

use bevy::asset::io::embedded::EmbeddedAssetRegistry;
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy_seedling::context::SampleRate;
use bevy_seedling::prelude::{
    AudioSample, RandomPitch, SamplePlayer, SamplePriority, SpatialScale, Volume as SeedlingVolume,
    VolumeNode,
};
use bevy_seedling::sample_effects;

use super::{ResolvedSound, pitch_variation};
use crate::audio::buses::{
    AmbientSpatialPool, AudioBus, EffectsBusPool, EffectsSpatialPool, MusicBusPool, UiBusPool,
    VoiceBusPool, VoiceSpatialPool, linear_to_seedling_volume,
};
use crate::audio::cache::{
    AudioVfs, SoundCache, normalize_sound_path_cow, read_sound_bytes, wav_vfs_path,
};
use crate::audio::channels::{
    ChannelSlots, ChannelSound, ChannelStart, SoundChannel, SoundFlags, et_spatial_node,
};
use crate::audio::reverb::{ListenerReverb, NoReverb};
use crate::audio::stream::{StreamedWav, parse_wav_header};

/// Stops a sound entity if it still exists.
pub(crate) fn despawn_sound(commands: &mut Commands, entity: Entity) {
    if let Ok(mut ec) = commands.get_entity(entity) {
        ec.try_despawn();
    }
}

/// Lazy VFS sample loading (both cached sounds and cached [`StreamedWav`] streams).
#[derive(SystemParam)]
pub struct SoundLoader<'w> {
    cache: ResMut<'w, SoundCache>,
    vfs: Option<Res<'w, AudioVfs>>,
    assets: Option<ResMut<'w, Assets<AudioSample>>>,
    rate: Option<Res<'w, SampleRate>>,
    embedded: Option<Res<'w, EmbeddedAssetRegistry>>,
    asset_server: Option<Res<'w, AssetServer>>,
}

impl SoundLoader<'_> {
    /// The mounted VFS, if any.
    #[must_use]
    pub fn vfs(&self) -> Option<&AudioVfs> {
        self.vfs.as_deref()
    }

    /// The output sample rate, once `bevy_seedling` has started the stream.
    #[must_use]
    pub fn rate(&self) -> Option<NonZeroU32> {
        self.rate.as_deref().map(SampleRate::get)
    }

    /// Loads `path` (graceful `None` + one warning when missing).
    pub fn load(&mut self, path: &str) -> Option<Handle<AudioSample>> {
        let rate = self.rate();
        self.cache.load_or_get(
            path,
            self.vfs.as_deref().map(|v| v.0.as_ref()),
            self.assets.as_deref_mut(),
            rate,
            self.embedded.as_deref(),
            self.asset_server.as_deref(),
        )
    }

    /// Returns a cached [`StreamedWav`] handle for `file` at the active output sample rate, or
    /// `None` (not PCM WAV / no output rate yet) so callers can fall back to [`Self::load`].
    pub fn load_streamed(&mut self, file: &str) -> Option<Handle<AudioSample>> {
        self.load_streamed_with_duration(file).map(|(h, _)| h)
    }

    /// Returns a cached [`StreamedWav`] handle and its PCM duration in milliseconds from at most
    /// one VFS read per `(normalized_path, out_rate)` (cleared on VFS remount).
    pub fn load_streamed_with_duration(
        &mut self,
        file: &str,
    ) -> Option<(Handle<AudioSample>, Option<f64>)> {
        let rate = self.rate();
        self.cache.load_streamed_with_duration(
            file,
            self.vfs.as_deref().map(|v| v.0.as_ref()),
            self.assets.as_deref_mut(),
            rate,
        )
    }

    /// `trap_S_GetSoundLength` in milliseconds for a PCM WAV: cached, else read from the VFS
    /// header and cached.
    pub fn duration_ms(&mut self, path: &str) -> Option<f64> {
        if let Some(dur) = self.cache.duration_ms(path) {
            return Some(dur);
        }
        let vfs = self.vfs.as_deref()?;
        let bytes = read_sound_bytes(&vfs.0, &wav_vfs_path(path)?).ok()?;
        let dur = parse_wav_header(&bytes)?.duration_ms();
        self.cache.insert_duration_ms(path, dur);
        Some(dur)
    }

    /// Records a PCM WAV duration in milliseconds in the underlying [`SoundCache`].
    pub fn insert_duration_ms(&mut self, path: &str, duration_ms: f64) {
        self.cache.insert_duration_ms(path, duration_ms);
    }
}

/// Wraps PCM WAV bytes in a [`StreamedWav`] resampled to `out_rate`, advertising that exact
/// output rate so Firewheel plays it at native pitch and tempo without resampling again.
#[must_use]
pub(crate) fn streamed_wav_sample(bytes: Arc<[u8]>, out_rate: NonZeroU32) -> Option<AudioSample> {
    let res = StreamedWav::new(bytes, out_rate)?;
    Some(AudioSample::new(res, out_rate))
}

/// Standalone streamer for systems that only load cached [`StreamedWav`] samples without
/// [`SoundLoader`].
#[derive(SystemParam)]
pub struct SampleStreamer<'w> {
    cache: ResMut<'w, SoundCache>,
    assets: Option<ResMut<'w, Assets<AudioSample>>>,
    rate: Option<Res<'w, SampleRate>>,
}

impl SampleStreamer<'_> {
    /// The output sample rate, once `bevy_seedling` has started the stream.
    #[must_use]
    pub fn rate(&self) -> Option<NonZeroU32> {
        self.rate.as_deref().map(SampleRate::get)
    }

    /// A cached streamed sample of `file`, or `None` (not PCM WAV / no output rate yet).
    pub fn load(&mut self, vfs: Option<&AudioVfs>, file: &str) -> Option<Handle<AudioSample>> {
        self.load_with_duration(vfs, file).map(|(h, _)| h)
    }

    /// Loads or returns a cached streamed PCM WAV sample together with its duration in
    /// milliseconds.
    pub fn load_with_duration(
        &mut self,
        vfs: Option<&AudioVfs>,
        file: &str,
    ) -> Option<(Handle<AudioSample>, Option<f64>)> {
        let rate = self.rate();
        self.cache.load_streamed_with_duration(
            file,
            vfs.map(|v| v.0.as_ref()),
            self.assets.as_deref_mut(),
            rate,
        )
    }
}

/// Loads a resolved sound: cached streamed WAV for `streaming` scripts when possible, else cached.
pub(super) fn load_resolved(
    loader: &mut SoundLoader<'_>,
    r: &ResolvedSound,
) -> Option<Handle<AudioSample>> {
    if r.streaming
        && let Some(handle) = loader.load_streamed(&r.file)
    {
        return Some(handle);
    }
    loader.load(&r.file)
}

/// Tags a freshly spawned one-shot `file` player with a subtle [`RandomPitch`] when it is a
/// repetitive SFX ([`pitch_variation`]). Looping sounds keep native pitch.
pub(super) fn apply_pitch_variation(
    commands: &mut Commands,
    entity: Entity,
    file: &str,
    looping: bool,
) {
    if looping {
        return;
    }
    if let Some(deviation) = pitch_variation(file) {
        commands.entity(entity).insert(RandomPitch::new(deviation));
    }
}

/// Parameters of one channel-slot sound start.
pub(crate) struct ChannelRequest<'a> {
    pub entity_num: i32,
    pub channel: SoundChannel,
    pub flags: SoundFlags,
    pub file: &'a str,
    pub origin: Option<Vec3>,
    pub volume: f32,
    pub range: f32,
    pub bus: AudioBus,
    pub looping: bool,
    pub frame: u64,
    /// Pre-built sample (streamed scripts); `None` loads `file` through the cache.
    pub handle: Option<Handle<AudioSample>>,
    /// Head-locked sound of the listener's own entity (footsteps, own gunfire): stays
    /// non-spatial but still rings in the listener's surroundings ([`ListenerReverb`]).
    pub listener_reverb: bool,
    /// Voice priority for spatial pool allocation when saturated.
    pub priority: SamplePriority,
}

/// `S_StartSoundEx`: applies channel cut rules, then spawns and records the sound. An empty
/// `file` only applies the cut (`trap_S_StartSoundEx(NULL, n, CHAN_WEAPON, 0, SND_CUTOFF_ALL)`).
pub(crate) fn start_channel_sound(
    commands: &mut Commands,
    slots: &mut ChannelSlots<Entity>,
    loader: &mut SoundLoader<'_>,
    req: ChannelRequest<'_>,
) -> Option<Entity> {
    let file = normalize_sound_path_cow(req.file);
    let ChannelStart::Play { cut } =
        slots.begin(req.entity_num, req.channel, req.flags, &file, req.frame)
    else {
        return None;
    };
    for e in cut {
        despawn_sound(commands, e);
    }
    if file.is_empty() {
        return None;
    }
    let handle = match req.handle {
        Some(h) => h,
        None => loader.load(&file)?,
    };
    let entity = match req.origin {
        Some(pos) => spawn_spatial_player(
            commands,
            handle,
            pos,
            req.volume,
            req.range,
            req.bus,
            req.looping,
            req.priority,
        ),
        None => {
            let e = spawn_global_player(commands, handle, req.volume, req.bus, req.looping);
            if req.listener_reverb {
                commands.entity(e).insert(ListenerReverb);
            }
            e
        }
    };
    apply_pitch_variation(commands, entity, &file, req.looping);
    slots.insert(ChannelSound {
        entity_num: req.entity_num,
        channel: req.channel,
        flags: req.flags,
        sound: file.into_owned(),
        frame: req.frame,
        spatial: req.origin.is_some(),
        handle: entity,
    });
    Some(entity)
}

/// Spawns a non-spatial sample on `bus`.
///
/// Looping sounds on [`AudioBus::Effects`] / [`AudioBus::Voice`] drive gain via a mutable
/// [`VolumeNode`] effect so [`crate::audio::PlaySoundEvent::LoopingEntity`] can update volume in
/// place without despawning or restarting playback.
pub(crate) fn spawn_global_player(
    commands: &mut Commands,
    handle: Handle<AudioSample>,
    volume: f32,
    bus: AudioBus,
    looping: bool,
) -> Entity {
    let seedling_vol = linear_to_seedling_volume(volume);
    if looping && matches!(bus, AudioBus::Master | AudioBus::Effects | AudioBus::Voice) {
        let player = SamplePlayer::new(handle)
            .with_volume(SeedlingVolume::UNITY_GAIN)
            .looping();
        let effects = sample_effects![VolumeNode {
            volume: seedling_vol,
            ..Default::default()
        }];
        return match bus {
            AudioBus::Voice => commands.spawn((VoiceBusPool, player, effects)).id(),
            _ => commands.spawn((EffectsBusPool, player, effects)).id(),
        };
    }
    let mut player = SamplePlayer::new(handle).with_volume(seedling_vol);
    if looping {
        player = player.looping();
    }
    match bus {
        AudioBus::Master | AudioBus::Effects => commands.spawn((EffectsBusPool, player)).id(),
        AudioBus::Music => commands.spawn((MusicBusPool, player)).id(),
        AudioBus::Voice => commands.spawn((VoiceBusPool, player)).id(),
        AudioBus::Ui => commands.spawn((UiBusPool, player)).id(),
    }
}

/// Spawns a positional sample with ET linear attenuation over `range` world units.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_spatial_player(
    commands: &mut Commands,
    handle: Handle<AudioSample>,
    pos: Vec3,
    volume: f32,
    range: f32,
    bus: AudioBus,
    looping: bool,
    priority: SamplePriority,
) -> Entity {
    let mut player = SamplePlayer::new(handle).with_volume(SeedlingVolume::UNITY_GAIN);
    if looping {
        player = player.looping();
    }
    let transform = Transform::from_translation(pos);
    let effects = sample_effects![(et_spatial_node(range, volume), SpatialScale(Vec3::ONE))];

    match bus {
        AudioBus::Voice => commands
            .spawn((VoiceSpatialPool, transform, player, priority, effects))
            .id(),
        AudioBus::Master | AudioBus::Effects => commands
            .spawn((EffectsSpatialPool, transform, player, priority, effects))
            .id(),
        // Positional music / UI cues share the effects voices but never get room reverb.
        AudioBus::Music | AudioBus::Ui => commands
            .spawn((
                EffectsSpatialPool,
                NoReverb,
                transform,
                player,
                priority,
                effects,
            ))
            .id(),
    }
}

/// Spawns a positional looping map `.sps` ambient emitter on [`AmbientSpatialPool`] so ambient
/// loops are isolated from spatial combat SFX voices.
pub(crate) fn spawn_ambient_spatial_player(
    commands: &mut Commands,
    handle: Handle<AudioSample>,
    pos: Vec3,
    volume: f32,
    range: f32,
) -> Entity {
    let player = SamplePlayer::new(handle)
        .with_volume(SeedlingVolume::UNITY_GAIN)
        .looping();
    let transform = Transform::from_translation(pos);
    let effects = sample_effects![(et_spatial_node(range, volume), SpatialScale(Vec3::ONE))];
    commands
        .spawn((AmbientSpatialPool, transform, player, effects))
        .id()
}
