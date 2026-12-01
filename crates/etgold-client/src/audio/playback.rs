//! Sound playback: ET `(entity, channel)` slots with cut rules, `S_SpatializeOrigin` linear
//! attenuation, sounds following moving entities, `.sounds` script resolution, voice lines, and
//! looping entity sounds.

mod buffered;
mod classify;
mod looping;
mod spawn;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use bevy::prelude::*;
use bevy_seedling::prelude::{EffectOf, SamplePlayer, SpatialBasicNode, SpatialListener3D};
use etgold_cgame::{CGameAudioEvent, CGameRenderEvent};

pub use buffered::{
    BUFFERED_SOUND_FALLBACK_MS, BufferedSoundScripts, MAX_BUFFERED_SOUND_SCRIPTS,
    play_buffered_sound_scripts,
};
use classify::bus_for;
pub use classify::{infer_channel, is_speech_sound, pitch_variation};
pub use looping::{ActiveLoopingSound, LoopingEntitySounds};
use spawn::{apply_pitch_variation, load_resolved};
pub(crate) use spawn::{
    ChannelRequest, despawn_sound, spawn_ambient_spatial_player, spawn_global_player,
    spawn_spatial_player, start_channel_sound,
};
pub use spawn::{SampleStreamer, SoundLoader};

use crate::audio::buses::AudioBus;
use crate::audio::cache::{is_menu_sound_path, normalize_sound_path, normalize_sound_path_cow};
use crate::audio::channels::{
    ChannelSlots, LOCAL_SOUND_ENTITY, SOUND_RANGE_DEFAULT, SoundChannel, SoundFlags,
    rear_shadow_cutoff_hz,
};
use crate::audio::scripts::{AudioRng, SoundScripts, has_sound_extension};
use crate::audio::voice::VoiceChatLists;
use crate::bridge::net_loop::LiveFrame;
use crate::render::coords::et_to_bevy_pos;
use crate::render::SkyPortalCamera;
use crate::render::multiview::MultiviewCamera;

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
            path: sound_path.clone(),
            pos: et_to_bevy_pos(*origin),
            volume: *volume,
            max_distance: *max_distance,
            bus: AudioBus::Effects,
        }),
        CGameAudioEvent::Global {
            sound_path, volume, ..
        } => Some(PlaySoundEvent::Global {
            path: sound_path.clone(),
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
            path: sound_path.clone(),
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

/// Cheap front/back cue: lowpasses spatial emitters behind the listener (head shadow). The
/// listener-relative direction is computed here (not read from seedling's `offset`) so a sound's
/// first frame, which carries the most localizable transient, is already filtered; the node's
/// parameter smoothing keeps camera turns click-free.
pub fn update_rear_head_shadow(
    listeners: Query<
        &GlobalTransform,
        (
            With<SpatialListener3D>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    mut emitters: Query<(&mut SpatialBasicNode, &EffectOf)>,
    transforms: Query<&GlobalTransform>,
) {
    let Some(listener) = listeners.iter().next() else {
        return;
    };
    let (_, rotation, translation) = listener.to_scale_rotation_translation();
    let inverse = rotation.inverse();
    for (mut node, effect_of) in &mut emitters {
        let Ok(emitter) = transforms.get(effect_of.0) else {
            continue;
        };
        let local = inverse * (emitter.translation() - translation);
        let cutoff = rear_shadow_cutoff_hz(local.to_array());
        if (node.muffle_cutoff_hz - cutoff).abs() > 1.0 {
            node.muffle_cutoff_hz = cutoff;
        }
    }
}

/// Ensures the primary [`Camera3d`] carries a [`SpatialListener3D`] (never the sky-portal
/// camera).
pub fn attach_spatial_listener_to_camera(
    mut commands: Commands,
    existing_listeners: Query<
        Entity,
        (
            With<SpatialListener3D>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    cameras: Query<
        Entity,
        (
            With<Camera3d>,
            Without<SpatialListener3D>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
) {
    if !existing_listeners.is_empty() {
        return;
    }
    if let Some(camera) = cameras.iter().next() {
        commands.entity(camera).insert(SpatialListener3D);
    }
}

/// Handles [`ClearLoopingSoundsEvent`] by despawning every looping and channel sound.
pub fn handle_clear_looping_sounds(
    mut commands: Commands,
    mut events: MessageReader<ClearLoopingSoundsEvent>,
    mut loops: ResMut<LoopingEntitySounds>,
    mut channels: ResMut<ChannelSounds>,
    mut buffered: ResMut<BufferedSoundScripts>,
) {
    if !events.is_empty() {
        events.clear();
        buffered.clear();
        let cleared = loops.despawn_all(&mut commands);
        for e in channels.0.drain() {
            despawn_sound(&mut commands, e);
        }
        if cleared > 0 {
            tracing::debug!(cleared, "cleared active looping entity sounds");
        }
    }
}

/// Refreshes [`SoundEntityOrigins`] from the latest cgame frame (entities + local view).
pub fn update_sound_entity_origins(
    frame: Option<Res<LiveFrame>>,
    mut origins: ResMut<SoundEntityOrigins>,
) {
    let Some(frame) = frame else { return };
    if !frame.active || !frame.is_changed() {
        return;
    }
    for ev in &frame.output.render {
        match ev {
            CGameRenderEvent::EntitySync {
                entity_num, origin, ..
            } => {
                origins.0.insert(*entity_num, et_to_bevy_pos(*origin));
            }
            CGameRenderEvent::CameraUpdate { origin, .. } => {
                origins
                    .0
                    .insert(frame.local_client_num, et_to_bevy_pos(*origin));
            }
            _ => {}
        }
    }
}

/// Moves spatial channel sounds with their entities and forgets finished ones.
pub fn follow_entity_sounds(
    origins: Res<SoundEntityOrigins>,
    mut channels: ResMut<ChannelSounds>,
    players: Query<(), With<SamplePlayer>>,
    mut transforms: Query<&mut Transform, With<SamplePlayer>>,
) {
    if channels.0.is_empty() {
        return;
    }
    channels.0.retain_alive(|e| players.contains(*e));
    for sound in channels.0.iter() {
        if !sound.spatial || sound.entity_num < 0 {
            continue;
        }
        if let (Some(pos), Ok(mut tf)) = (
            origins.0.get(&sound.entity_num),
            transforms.get_mut(sound.handle),
        ) && tf.translation != *pos
        {
            tf.translation = *pos;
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

/// Consumes [`PlaySoundEvent`] messages and dispatches playback.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn handle_play_sound_events(
    mut commands: Commands,
    mut events: MessageReader<PlaySoundEvent>,
    mut loader: SoundLoader<'_>,
    mut streamer: SampleStreamer<'_>,
    mut loops: ResMut<LoopingEntitySounds>,
    mut channels: ResMut<ChannelSounds>,
    mut buffered: ResMut<BufferedSoundScripts>,
    scripts: Res<SoundScripts>,
    voices: Res<VoiceChatLists>,
    mut rng: ResMut<AudioRng>,
    mut frame: Local<u64>,
    mut transforms: Query<&mut Transform>,
) {
    *frame += 1;
    let frame = *frame;
    if events.is_empty() && loops.is_empty() {
        return;
    }
    for event in events.read() {
        match event {
            PlaySoundEvent::Spatial {
                path,
                pos,
                volume,
                max_distance,
                bus,
            } => {
                let r = resolve_sound(&scripts, path, rng.next_u32());
                let Some(handle) = load_resolved(&mut loader, &mut streamer, &r) else {
                    continue;
                };
                let bus = bus_for(r.channel.unwrap_or_default(), &r.file, *bus);
                let entity = if r.attenuate {
                    spawn_spatial_player(
                        &mut commands,
                        handle,
                        *pos,
                        *volume,
                        *max_distance,
                        bus,
                        r.looping,
                    )
                } else {
                    spawn_global_player(&mut commands, handle, *volume, bus, r.looping)
                };
                apply_pitch_variation(&mut commands, entity, &r.file, r.looping);
            }
            PlaySoundEvent::Global { path, volume, bus } => {
                // Menu audio (`sound/menu/*`, `sound/music/menu_server`) bypasses mod `.sounds`
                // scripts and loads strictly from base `etmain` assets.
                let menu_sound = is_menu_sound_path(path);
                // `CG_PlayGlobalSound`: script names are buffered (`CG_SoundPlaySoundScript(..,
                // qtrue)`), files play locally on `CHAN_AUTO`.
                if !menu_sound && !has_sound_extension(path) && scripts.get(path).is_some() {
                    if !buffered.push(path) {
                        tracing::debug!(script = %path, "buffered sound script queue full");
                    }
                    continue;
                }
                let r = if menu_sound {
                    ResolvedSound {
                        file: path.to_owned(),
                        channel: None,
                        attenuate: false,
                        looping: false,
                        streaming: false,
                    }
                } else {
                    resolve_sound(&scripts, path, rng.next_u32())
                };
                let channel = r.channel.unwrap_or_default();
                let handle = r
                    .streaming
                    .then(|| streamer.load(loader.vfs(), &r.file))
                    .flatten();
                start_channel_sound(
                    &mut commands,
                    &mut channels.0,
                    &mut loader,
                    ChannelRequest {
                        entity_num: LOCAL_SOUND_ENTITY,
                        channel,
                        flags: SoundFlags::NONE,
                        file: &r.file,
                        origin: None,
                        volume: *volume,
                        range: SOUND_RANGE_DEFAULT,
                        bus: bus_for(channel, &r.file, *bus),
                        looping: r.looping,
                        frame,
                        handle,
                        listener_reverb: false,
                    },
                );
            }
            PlaySoundEvent::Vsay {
                voice_id,
                sender_pos,
                team_only,
            } => {
                let random = (rng.next_u32() % 1000) as f32 / 1000.0;
                let path = voices
                    .allies
                    .lookup(voice_id, random, -1)
                    .map_or_else(|| resolve_vsay_sound_path(voice_id), |v| v.sound.clone());
                let origin = if *team_only { None } else { *sender_pos };
                start_channel_sound(
                    &mut commands,
                    &mut channels.0,
                    &mut loader,
                    ChannelRequest {
                        entity_num: LOCAL_SOUND_ENTITY,
                        channel: SoundChannel::Voice,
                        flags: SoundFlags::NONE,
                        file: &path,
                        origin,
                        volume: 1.0,
                        range: DEFAULT_VSAY_MAX_DISTANCE,
                        bus: AudioBus::Voice,
                        looping: false,
                        frame,
                        handle: None,
                        listener_reverb: false,
                    },
                );
            }
            PlaySoundEvent::Entity {
                entity_num,
                channel,
                flags,
                path,
                origin,
                volume,
                range,
                bus,
            } => {
                let r = resolve_sound(&scripts, path, rng.next_u32());
                let channel = r.channel.unwrap_or(*channel);
                let handle = r
                    .streaming
                    .then(|| streamer.load(loader.vfs(), &r.file))
                    .flatten();
                let attenuate = r.attenuate && !flags.contains(SoundFlags::NO_ATTENUATION);
                start_channel_sound(
                    &mut commands,
                    &mut channels.0,
                    &mut loader,
                    ChannelRequest {
                        entity_num: *entity_num,
                        channel,
                        flags: *flags,
                        file: &r.file,
                        origin: if attenuate { *origin } else { None },
                        volume: *volume,
                        range: *range,
                        bus: bus_for(channel, &r.file, *bus),
                        looping: r.looping,
                        frame,
                        handle,
                        // The view entity's sounds arrive head-locked (`origin: None`, see
                        // `play_sound_from_cgame_for_listener`); world sounds always carry one.
                        listener_reverb: *entity_num >= 0 && origin.is_none(),
                    },
                );
            }
            PlaySoundEvent::StopEntity { entity_num } => {
                for e in channels.0.stop_entity(*entity_num) {
                    despawn_sound(&mut commands, e);
                }
                if let Ok(num) = u16::try_from(*entity_num) {
                    loops.stop_entity(&mut commands, num);
                }
            }
            PlaySoundEvent::LoopingEntity {
                entity_num,
                path,
                pos,
                volume,
                range,
                active,
            } => {
                if !*active {
                    if path.is_empty() {
                        loops.stop_entity(&mut commands, *entity_num);
                    } else {
                        loops.stop_sound(&mut commands, *entity_num, path);
                    }
                    continue;
                }

                let normalized = normalize_sound_path_cow(path);
                if let Some(existing) = loops
                    .active
                    .get_mut(entity_num)
                    .and_then(|v| v.iter_mut().find(|e| e.path == normalized.as_ref()))
                {
                    if existing.volume == *volume && existing.range == *range {
                        existing.pos = *pos;
                        existing.last_seen_frame = frame;
                        if let Ok(mut tf) = transforms.get_mut(existing.entity)
                            && tf.translation != *pos
                        {
                            tf.translation = *pos;
                        }
                        continue;
                    }
                    if let Some(old) = loops.take(*entity_num, &normalized) {
                        despawn_sound(&mut commands, old.entity);
                    }
                }

                let r = resolve_sound(&scripts, &normalized, rng.next_u32());
                let Some(handle) = load_resolved(&mut loader, &mut streamer, &r) else {
                    continue;
                };
                let bus = bus_for(r.channel.unwrap_or_default(), &r.file, AudioBus::Effects);
                let entity = if r.attenuate {
                    spawn_spatial_player(&mut commands, handle, *pos, *volume, *range, bus, true)
                } else {
                    // `global` script: `attenuation 0`.
                    spawn_global_player(&mut commands, handle, *volume, bus, true)
                };
                loops
                    .active
                    .entry(*entity_num)
                    .or_default()
                    .push(ActiveLoopingSound {
                        entity,
                        path: normalized.into_owned(),
                        pos: *pos,
                        volume: *volume,
                        range: *range,
                        last_seen_frame: frame,
                    });
            }
        }
    }
    if !loops.is_empty() {
        loops.prune_stale(&mut commands, frame);
    }
}
