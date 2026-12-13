//! Sound playback: ET `(entity, channel)` slots with cut rules, `S_SpatializeOrigin` linear
//! attenuation, sounds following moving entities, `.sounds` script resolution, voice lines, and
//! looping entity sounds.

mod buffered;
mod classify;
mod dispatch;
mod distant_pairing;
mod looping;
mod spatial;
mod spawn;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use bevy::prelude::*;
use etgold_cgame::CGameAudioEvent;

pub use buffered::{BufferedSoundScripts, play_buffered_sound_scripts};
use classify::{bus_for, infer_channel, pitch_variation};
pub use dispatch::{PlaybackScratch, handle_play_sound_events};
pub use distant_pairing::DistantPlaybackParams;
#[cfg(test)]
use distant_pairing::MAX_DISTANT_LOS_PROBES_PER_FRAME;
pub use looping::{ActiveLoopingSound, LoopingEntitySounds};
pub(crate) use spatial::sample_effect_mut;
pub use spatial::{
    EmitterMuffleCutoff, attach_spatial_listener_to_camera, follow_entity_sounds,
    update_rear_head_shadow, update_sound_entity_origins,
};
pub use spawn::SoundLoader;
pub(crate) use spawn::{
    ChannelRequest, despawn_sound, spawn_ambient_spatial_player, spawn_global_player,
    spawn_spatial_player, start_channel_sound,
};

use crate::audio::buses::AudioBus;
use crate::audio::cache::normalize_sound_path;
use crate::audio::channels::{ChannelSlots, SOUND_RANGE_DEFAULT, SoundChannel, SoundFlags};
use crate::audio::distant::DistantAudio;
use crate::audio::scripts::{SoundScripts, has_sound_extension};
use crate::render::coords::et_to_bevy_pos;

/// Legacy Firewheel spatial scale (`1 / 48`), kept for the plugin's `DefaultSpatialScale`.
/// ET-attenuated emitters override it with a unit scale.
pub const DEFAULT_ET_SPATIAL_SCALE: f32 = 1.0 / 48.0;

/// Default audible range (world units) for positional voice lines.
pub const DEFAULT_VSAY_MAX_DISTANCE: f32 = SOUND_RANGE_DEFAULT;

/// Buffered Bevy message requesting audio playback through Firewheel (`bevy_seedling`).
#[derive(Message, Debug, Clone)]
pub enum PlaySoundEvent {
    /// Fire-and-forget positional sound at a fixed point (`range` = `max_distance`).
    Spatial {
        path: String,
        pos: Vec3,
        volume: f32,
        max_distance: f32,
        bus: AudioBus,
    },
    /// Non-spatial global sound (`EV_GLOBAL_SOUND`, announcer, UI clicks).
    Global {
        path: String,
        volume: f32,
        bus: AudioBus,
    },
    /// Quick-chat line without sender details (local preview); resolved through the Allied
    /// `.voice` list. Received chats use [`crate::audio::VoiceChatEvent`].
    Vsay {
        voice_id: String,
        sender_pos: Option<Vec3>,
        team_only: bool,
    },
    /// Continuous entity-bound looping sound (`entityState.loopSound`,
    /// `trap_S_AddLoopingSound` / `trap_S_AddRealLoopingSound`): `volume` is the linear loop
    /// volume (`onFireStart / 255`), `range` the attenuation range (`dmgFlags` of
    /// `ET_SPEAKER`, else `SOUND_RANGE_DEFAULT`). A `global` `.sounds` script plays unattenuated.
    ///
    /// Setting `active = false` stops and despawns the looping sound for `entity_num`.
    LoopingEntity {
        entity_num: u16,
        path: String,
        pos: Vec3,
        volume: f32,
        range: f32,
        active: bool,
    },
    /// `S_StartSoundEx`: a sound on an `(entity, channel)` slot. A new sound replaces the one on
    /// the same slot (see [`crate::audio::channels::new_sound_cuts`]); spatial sounds follow the
    /// entity. `origin: None` plays it locally (`S_StartLocalSound`). Script names (no file
    /// extension) resolve through `.sounds`.
    Entity {
        entity_num: i32,
        channel: SoundChannel,
        flags: SoundFlags,
        path: String,
        origin: Option<Vec3>,
        volume: f32,
        range: f32,
        bus: AudioBus,
    },
    /// Stops every channel, streaming and looping sound of an entity (`S_StopEntStreamingSound`).
    StopEntity { entity_num: i32 },
}

/// Maps a cgame audio event to playback. [`CGameAudioEvent::ChannelSound`] carries the
/// cgame's `soundChannel_t` / `SND_*` flags; entity-attached [`CGameAudioEvent::Spatial`]
/// sounds (weapon fire) fall back to the stock-asset channel table of [`infer_channel`].
/// Returns `None` for non-playback control events routed elsewhere (such as
/// [`CGameAudioEvent::AlertSpeaker`]).
#[must_use]
pub fn play_sound_from_cgame(ev: &CGameAudioEvent) -> Option<PlaySoundEvent> {
    match ev {
        CGameAudioEvent::Spatial {
            sound_path,
            origin,
            entity_num: Some(entity_num),
            volume,
            max_distance,
            ..
        } => Some(cgame_channel_sound(
            *entity_num,
            infer_channel(sound_path),
            SoundFlags::NONE,
            sound_path,
            Some(*origin),
            *volume,
            *max_distance,
        )),
        CGameAudioEvent::Spatial {
            sound_path,
            origin,
            entity_num: None,
            volume,
            max_distance,
            ..
        } => Some(PlaySoundEvent::Spatial {
            path: sound_path.to_string(),
            pos: et_to_bevy_pos(*origin),
            volume: *volume,
            max_distance: *max_distance,
            bus: AudioBus::Effects,
        }),
        CGameAudioEvent::Global {
            sound_path, volume, ..
        } => Some(PlaySoundEvent::Global {
            path: sound_path.to_string(),
            volume: *volume,
            bus: AudioBus::Effects,
        }),
        CGameAudioEvent::ChannelSound {
            entity_num,
            channel,
            flags,
            sound_path,
            origin,
            volume,
            max_distance,
        } => Some(cgame_channel_sound(
            *entity_num,
            SoundChannel::from_i32(*channel),
            SoundFlags(*flags),
            sound_path,
            *origin,
            *volume,
            *max_distance,
        )),
        CGameAudioEvent::Looping {
            entity_num,
            sound_path,
            origin,
            volume,
            range,
        } => Some(PlaySoundEvent::LoopingEntity {
            entity_num: u16::try_from(*entity_num).unwrap_or(u16::MAX),
            path: sound_path.to_string(),
            pos: et_to_bevy_pos(*origin),
            volume: *volume,
            range: *range,
            active: true,
        }),
        CGameAudioEvent::StopEntity { entity_num } => Some(PlaySoundEvent::StopEntity {
            entity_num: *entity_num,
        }),
        CGameAudioEvent::AlertSpeaker { .. } => None,
    }
}

/// `trap_S_StartSoundEx(origin, entnum, channel, sfx, flags)` from the cgame: a sound on an
/// explicit `(entity, channel)` slot with `SND_*` cut flags. `origin: None` follows the entity
/// (`origin == NULL`); the mixing bus follows the channel and sound (see `bus_for`).
#[must_use]
pub fn cgame_channel_sound(
    entity_num: i32,
    channel: SoundChannel,
    flags: SoundFlags,
    sound_path: &str,
    origin: Option<glam::Vec3>,
    volume: f32,
    range: f32,
) -> PlaySoundEvent {
    PlaySoundEvent::Entity {
        entity_num,
        channel,
        flags,
        path: sound_path.to_owned(),
        origin: origin.map(et_to_bevy_pos),
        volume,
        range,
        bus: AudioBus::Effects,
    }
}

/// Buffered Bevy message instructing the audio system to stop and despawn all active
/// entity looping and channel sounds (e.g., on map restart, disconnect, or round reset).
#[derive(Message, Debug, Clone, Copy, Default)]
pub struct ClearLoopingSoundsEvent;

/// Channel-slot sounds (`s_channels`).
#[derive(Resource, Default, Debug)]
pub struct ChannelSounds(pub ChannelSlots<Entity>);

/// Latest Bevy-space origin per network entity (`entityPositions` / `S_UpdateEntityPosition`),
/// refreshed from the cgame's `EntitySync` render events.
#[derive(Resource, Default, Debug, Clone)]
pub struct SoundEntityOrigins(pub HashMap<i32, Vec3>);

/// Fallback voice path for an id when no `.voice` script is loaded: explicit paths are
/// normalized, ids map to `sound/chat/<id>.wav`.
#[must_use]
pub fn resolve_vsay_sound_path(voice_id: &str) -> String {
    let trimmed = voice_id.trim();
    if trimmed.contains('/') || trimmed.contains('\\') {
        normalize_sound_path(trimmed)
    } else {
        format!("sound/chat/{}.wav", trimmed.to_ascii_lowercase())
    }
}

/// Handles [`ClearLoopingSoundsEvent`] by despawning every looping, vehicle-engine, and channel
/// sound and clearing pending delayed distant audio.
#[allow(clippy::too_many_arguments)]
pub fn handle_clear_looping_sounds(
    mut commands: Commands,
    mut events: MessageReader<ClearLoopingSoundsEvent>,
    mut loops: ResMut<LoopingEntitySounds>,
    mut channels: ResMut<ChannelSounds>,
    mut buffered: ResMut<BufferedSoundScripts>,
    mut vehicle_engines: Option<ResMut<crate::audio::vehicle_engine::VehicleEngineAudio>>,
    mut vehicle_feed: Option<ResMut<crate::audio::vehicle_engine::VehicleEngineFeed>>,
    mut distant_audio: Option<ResMut<DistantAudio>>,
) {
    if !events.is_empty() {
        events.clear();
        buffered.clear();
        let cleared = loops.despawn_all(&mut commands);
        let cleared_vehicles = vehicle_engines
            .as_deref_mut()
            .map_or(0, |ve| ve.despawn_all(&mut commands));
        if let Some(feed) = vehicle_feed.as_deref_mut() {
            feed.clear();
        }
        if let Some(distant) = distant_audio.as_deref_mut() {
            distant.clear_pending();
        }
        for e in channels.0.drain() {
            despawn_sound(&mut commands, e);
        }
        if cleared > 0 || cleared_vehicles > 0 {
            tracing::debug!(
                cleared,
                cleared_vehicles,
                "cleared active looping and vehicle engine sounds"
            );
        }
    }
}

/// A sound name after `.sounds` resolution.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedSound {
    /// File to play.
    pub file: String,
    /// Script channel, if a script matched.
    pub channel: Option<SoundChannel>,
    /// `false` for `global` scripts.
    pub attenuate: bool,
    /// Script `looping` flag.
    pub looping: bool,
    /// Script `streaming` flag (`trap_S_StartStreamingSound`).
    pub streaming: bool,
}

/// Resolves script names through `.sounds`; plain file names pass through.
#[must_use]
pub fn resolve_sound(scripts: &SoundScripts, path: &str, random: u32) -> ResolvedSound {
    match scripts.resolve(path, random) {
        Some((script, file)) => ResolvedSound {
            file: file.to_owned(),
            channel: Some(script.channel),
            attenuate: script.attenuate,
            looping: script.looping,
            streaming: script.streaming,
        },
        None => ResolvedSound {
            file: path.to_owned(),
            channel: None,
            attenuate: true,
            looping: false,
            streaming: false,
        },
    }
}

/// Returns `true` when `path` names a `global` (unattenuated) `.sounds` script.
fn is_global_script(scripts: &SoundScripts, path: &str) -> bool {
    !has_sound_extension(path) && scripts.get(path).is_some_and(|s| !s.attenuate)
}
