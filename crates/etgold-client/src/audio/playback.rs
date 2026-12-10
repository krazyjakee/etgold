//! Sound playback: ET `(entity, channel)` slots with cut rules, `S_SpatializeOrigin` linear
//! attenuation, sounds following moving entities, `.sounds` script resolution, voice lines, and
//! looping entity sounds.

mod buffered;
mod classify;
mod looping;
mod spawn;
#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::collections::HashMap;

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy_seedling::prelude::{
    EffectOf, SampleEffects, SamplePlayer, SamplePriority, SpatialBasicNode, SpatialListener3D,
    VolumeNode,
};
use etgold_cgame::{CGameAudioEvent, CGameRenderEvent};

pub use buffered::{BufferedSoundScripts, play_buffered_sound_scripts};
use classify::{bus_for, infer_channel, pitch_variation};
pub use looping::{ActiveLoopingSound, LoopingEntitySounds};
pub use spawn::SoundLoader;
pub(crate) use spawn::{
    ChannelRequest, despawn_sound, spawn_ambient_spatial_player, spawn_global_player,
    spawn_spatial_player, start_channel_sound,
};
use spawn::{apply_pitch_variation, load_resolved};

use crate::audio::buses::{
    AudioBus, MAX_SPATIAL_SPAWNS_PER_FRAME, linear_to_seedling_volume, spatial_sample_priority,
};
use crate::audio::cache::{is_menu_sound_path, normalize_sound_path, normalize_sound_path_cow};
use crate::audio::channels::{
    ChannelSlots, LOCAL_SOUND_ENTITY, NO_MUFFLE_CUTOFF_HZ, SOUND_RANGE_DEFAULT, SoundChannel,
    SoundFlags, audible_cutoff_distance, et_distance_attenuation, rear_shadow_cutoff_hz,
};
use crate::audio::distant::{
    DistantAudio, EXPLOSION_PRIORITY_BOOST, LineOfSight, LocalDistantRequest, LoudSoundCategory,
    category_for_paired_echo, classify_loud_sound, evaluate_distant_sound, is_paired_stock_echo,
    preferred_far_sample, probe_distant_los,
};
use crate::audio::reverb::{EnclosureCache, probe_enclosure};
use crate::audio::scripts::{AudioRng, SoundScripts, has_sound_extension};
use crate::audio::voice::VoiceChatLists;
use crate::bridge::net_loop::LiveFrame;
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::multiview::MultiviewCamera;
use crate::render::{MapCollision, SkyPortalCamera};

/// Legacy Firewheel spatial scale (`1 / 48`), kept for the plugin's `DefaultSpatialScale`.
/// ET-attenuated emitters override it with a unit scale.
pub const DEFAULT_ET_SPATIAL_SCALE: f32 = 1.0 / 48.0;

/// Default audible range (world units) for positional voice lines.
pub const DEFAULT_VSAY_MAX_DISTANCE: f32 = SOUND_RANGE_DEFAULT;

/// Hysteresis multiplier applied to already-playing spatial `LoopingEntity` emitters so walking
/// across an audible range boundary does not rapidly stop and restart them (matches
/// `audio/speakers.rs`).
const LOOP_STOP_HYSTERESIS: f32 = 1.12;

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

/// Optional per-emitter lowpass cutoff (Hz) combined with rear head shadow in
/// [`update_rear_head_shadow`]. Used by vehicle engines for throttle-load brightness and enclosed
/// cabin muffling without adding extra Firewheel DSP nodes.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct EmitterMuffleCutoff(pub f32);

impl Default for EmitterMuffleCutoff {
    fn default() -> Self {
        Self(NO_MUFFLE_CUTOFF_HZ)
    }
}

/// A sample's own effect node of type `T`, or `None` if it has none.
///
/// Use this instead of seedling's `EffectsQuery::get_effect(_mut)`: bevy_seedling 0.9 counts every
/// entity in the sample's [`SampleEffects`] (matching or not) before matching, so it reports
/// `MatchedMultiple` for any sample with more than one effect. Every pooled spatial voice has
/// more than one, because seedling pads a sample's effects to its pool's full chain (reverb
/// send, spatial, ITD); the strict lookup therefore always failed and silently froze per-frame
/// volume updates at the spawn gain.
pub(crate) fn sample_effect_mut<'a, T>(
    nodes: &'a mut Query<&mut T>,
    effects: &SampleEffects,
) -> Option<Mut<'a, T>>
where
    T: Component<Mutability = bevy::ecs::component::Mutable>,
{
    let entity = effects.iter().find(|&e| nodes.contains(e))?;
    nodes.get_mut(entity).ok()
}

/// Cheap front/back cue: lowpasses spatial emitters behind the listener (head shadow), combining
/// with any [`EmitterMuffleCutoff`] on the emitter entity (taking the lower cutoff). The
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
    transforms: Query<(&GlobalTransform, Option<&EmitterMuffleCutoff>)>,
) {
    let Some(listener) = listeners.iter().next() else {
        return;
    };
    let (_, rotation, translation) = listener.to_scale_rotation_translation();
    let inverse = rotation.inverse();
    for (mut node, effect_of) in &mut emitters {
        let Ok((emitter, custom_muffle)) = transforms.get(effect_of.0) else {
            continue;
        };
        let local = inverse * (emitter.translation() - translation);
        let rear_cutoff = rear_shadow_cutoff_hz(local.to_array());
        let custom_cutoff = custom_muffle
            .map(|m| m.0)
            .filter(|hz| hz.is_finite())
            .unwrap_or(NO_MUFFLE_CUTOFF_HZ);
        let cutoff = rear_cutoff
            .min(custom_cutoff)
            .clamp(120.0, NO_MUFFLE_CUTOFF_HZ);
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

/// Returns `true` when `path` names a `global` (unattenuated) `.sounds` script.
fn is_global_script(scripts: &SoundScripts, path: &str) -> bool {
    !has_sound_extension(path) && scripts.get(path).is_some_and(|s| !s.attenuate)
}

/// Computes the Euclidean distance in ET Z-up world units between `listener_et` and a Bevy Y-up
/// sound position (`None` if either position or the resulting distance is non-finite).
fn spatial_distance_et(listener_et: glam::Vec3, pos_bevy: Vec3) -> Option<f32> {
    if !pos_bevy.is_finite() {
        return None;
    }
    let dist = listener_et.distance(bevy_to_et_pos(pos_bevy));
    dist.is_finite().then_some(dist)
}

/// Maximum culled loud spatial sounds probed for BSP line-of-sight and queued into
/// [`DistantAudio`] per frame so busy distant firefights stay strictly bounded.
const MAX_DISTANT_LOS_PROBES_PER_FRAME: usize = 8;

/// Optional resources used by [`handle_play_sound_events`] to route culled loud spatial sounds
/// into [`DistantAudio`] with outdoor/LOS probing and speed-of-sound delay.
#[derive(SystemParam)]
pub struct DistantPlaybackParams<'w> {
    time: Option<Res<'w, Time>>,
    distant: Option<ResMut<'w, DistantAudio>>,
    collision: Option<Res<'w, MapCollision>>,
    enclosure_cache: Option<ResMut<'w, EnclosureCache>>,
}

#[derive(Debug)]
struct DistantCandidate {
    category: LoudSoundCategory,
    entity_num: Option<i32>,
    source_path: String,
    paired_echo_path: Option<String>,
    pos_et: glam::Vec3,
    distance: f32,
    volume: f32,
}

/// Per-system scratch buffers reused across frames by [`handle_play_sound_events`].
#[derive(Default)]
pub struct PlaybackScratch {
    frame_counter: u64,
    allowed: Vec<bool>,
    consumed_echo: Vec<bool>,
    spatial_candidates: Vec<(usize, f32)>,
    distant_candidates: Vec<DistantCandidate>,
}

/// Resolves an attenuated `.sounds` script name for distant one-shot classification without
/// touching `rng` for plain file paths. Returns `None` for looping scripts.
fn resolve_distant_oneshot_path<'a>(
    scripts: &'a SoundScripts,
    path: &'a str,
    rng: &mut AudioRng,
) -> Option<&'a str> {
    if !has_sound_extension(path)
        && scripts.get(path).is_some()
        && let Some((script, file)) = scripts.resolve(path, rng.next_u32())
    {
        return (!script.looping).then_some(file);
    }
    Some(path)
}

/// Checks whether `batch[idx + 1]` is the stock `flashEchoSound` or explosion `far` stick-sound
/// paired with a culled primary sound at `batch[idx]`.
fn pair_adjacent_stock_echo<'a>(
    batch: &[&'a PlaySoundEvent],
    idx: usize,
    primary_is_entity: bool,
    primary_path: &str,
    primary_pos_et: glam::Vec3,
    listener_et: glam::Vec3,
) -> Option<&'a str> {
    let PlaySoundEvent::Spatial {
        path: echo_path,
        pos: echo_pos,
        bus: AudioBus::Effects,
        ..
    } = batch.get(idx + 1)?
    else {
        return None;
    };
    if !echo_pos.is_finite() {
        return None;
    }
    let echo_pos_et = bevy_to_et_pos(*echo_pos);
    is_paired_stock_echo(
        primary_is_entity,
        primary_path,
        primary_pos_et,
        echo_path,
        echo_pos_et,
        listener_et,
    )
    .then_some(echo_path.as_str())
}

/// Consumes [`PlaySoundEvent`] messages and dispatches playback.
///
/// Spatial `Spatial`, `Entity`, and new `LoopingEntity` spawns are distance-culled against the
/// active [`SpatialListener3D`] before resolving scripts, reading from the VFS, or spawning ECS
/// entities, then prioritized by proximity and capped at [`MAX_SPATIAL_SPAWNS_PER_FRAME`] so
/// large firefights do not saturate `EffectsSpatialPool`. Culled loud combat/world one-shots are
/// evaluated for outdoor/LOS propagation and scheduled as speed-of-sound-delayed distant voices
/// through [`DistantAudio`] (deduplicated against stock stick echoes and Native `FarNoise` cues).
/// Already-active `LoopingEntity` emitters update their transform, volume, and attenuation range
/// in place without despawning.
#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::type_complexity
)]
pub fn handle_play_sound_events(
    mut commands: Commands,
    mut events: MessageReader<PlaySoundEvent>,
    mut loader: SoundLoader<'_>,
    mut loops: ResMut<LoopingEntitySounds>,
    mut channels: ResMut<ChannelSounds>,
    mut buffered: ResMut<BufferedSoundScripts>,
    scripts: Res<SoundScripts>,
    voices: Res<VoiceChatLists>,
    mut rng: ResMut<AudioRng>,
    mut scratch: Local<PlaybackScratch>,
    mut distant_ctx: DistantPlaybackParams<'_>,
    listeners: Query<
        &GlobalTransform,
        (
            With<SpatialListener3D>,
            Without<SkyPortalCamera>,
            Without<MultiviewCamera>,
        ),
    >,
    mut loop_players: Query<(Option<&mut Transform>, Option<&SampleEffects>), With<SamplePlayer>>,
    mut spatial_nodes: Query<&mut SpatialBasicNode>,
    mut volume_nodes: Query<&mut VolumeNode>,
) {
    let scratch = &mut *scratch;
    scratch.frame_counter += 1;
    let frame = scratch.frame_counter;
    if events.is_empty() && loops.is_empty() {
        return;
    }

    let listener_et = listeners
        .iter()
        .next()
        .map(|tf| bevy_to_et_pos(tf.translation()))
        .filter(|p| p.is_finite());

    let batch: Vec<&PlaySoundEvent> = events.read().collect();
    let distant_enabled = distant_ctx.distant.is_some();
    scratch.allowed.clear();
    scratch.allowed.resize(batch.len(), true);
    scratch.consumed_echo.clear();
    scratch.consumed_echo.resize(batch.len(), false);
    scratch.spatial_candidates.clear();
    scratch.distant_candidates.clear();

    // Phase 1: distance-cull out-of-range spatial spawns before script resolution, VFS reads,
    // or ECS spawns; collect surviving close spawns for proximity budgeting and culled loud
    // one-shots for delayed distant playback.
    for (idx, event) in batch.iter().enumerate() {
        if scratch.consumed_echo[idx] {
            scratch.allowed[idx] = false;
            continue;
        }
        match event {
            PlaySoundEvent::Spatial {
                path,
                pos,
                volume,
                max_distance,
                bus,
            } => {
                if is_global_script(&scripts, path) {
                    continue;
                }
                if let Some(l_et) = listener_et {
                    let cutoff = audible_cutoff_distance(*max_distance);
                    match spatial_distance_et(l_et, *pos) {
                        Some(dist) if dist <= cutoff => {
                            scratch.spatial_candidates.push((idx, dist));
                        }
                        Some(dist) => {
                            scratch.allowed[idx] = false;
                            if distant_enabled
                                && *bus == AudioBus::Effects
                                && volume.is_finite()
                                && *volume > 0.0
                            {
                                let pos_et = bevy_to_et_pos(*pos);
                                let paired_echo = pair_adjacent_stock_echo(
                                    &batch, idx, false, path, pos_et, l_et,
                                );
                                if paired_echo.is_some() {
                                    scratch.consumed_echo[idx + 1] = true;
                                    scratch.allowed[idx + 1] = false;
                                }
                                if let Some(resolved) =
                                    resolve_distant_oneshot_path(&scripts, path, &mut rng)
                                {
                                    let category = match paired_echo {
                                        Some(echo) => {
                                            Some(category_for_paired_echo(resolved, echo))
                                        }
                                        None => classify_loud_sound(resolved, *volume),
                                    };
                                    if let Some(category) = category {
                                        scratch.distant_candidates.push(DistantCandidate {
                                            category,
                                            entity_num: None,
                                            source_path: resolved.to_owned(),
                                            paired_echo_path: paired_echo.map(str::to_owned),
                                            pos_et,
                                            distance: dist,
                                            volume: *volume,
                                        });
                                    }
                                }
                            }
                        }
                        None => scratch.allowed[idx] = false,
                    }
                } else {
                    scratch.spatial_candidates.push((idx, 0.0));
                }
            }
            PlaySoundEvent::Entity {
                entity_num,
                flags,
                path,
                origin: Some(pos),
                volume,
                range,
                bus,
                ..
            } => {
                if path.is_empty()
                    || flags.contains(SoundFlags::NO_ATTENUATION)
                    || is_global_script(&scripts, path)
                {
                    continue;
                }
                if let Some(l_et) = listener_et {
                    let cutoff = audible_cutoff_distance(*range);
                    match spatial_distance_et(l_et, *pos) {
                        Some(dist) if dist <= cutoff => {
                            scratch.spatial_candidates.push((idx, dist));
                        }
                        Some(dist) => {
                            scratch.allowed[idx] = false;
                            if distant_enabled
                                && *bus == AudioBus::Effects
                                && volume.is_finite()
                                && *volume > 0.0
                            {
                                let pos_et = bevy_to_et_pos(*pos);
                                let paired_echo =
                                    pair_adjacent_stock_echo(&batch, idx, true, path, pos_et, l_et);
                                if paired_echo.is_some() {
                                    scratch.consumed_echo[idx + 1] = true;
                                    scratch.allowed[idx + 1] = false;
                                }
                                if let Some(resolved) =
                                    resolve_distant_oneshot_path(&scripts, path, &mut rng)
                                {
                                    let category = match paired_echo {
                                        Some(echo) => {
                                            Some(category_for_paired_echo(resolved, echo))
                                        }
                                        None => classify_loud_sound(resolved, *volume),
                                    };
                                    if let Some(category) = category {
                                        scratch.distant_candidates.push(DistantCandidate {
                                            category,
                                            entity_num: (*entity_num >= 0).then_some(*entity_num),
                                            source_path: resolved.to_owned(),
                                            paired_echo_path: paired_echo.map(str::to_owned),
                                            pos_et,
                                            distance: dist,
                                            volume: *volume,
                                        });
                                    }
                                }
                            }
                        }
                        None => scratch.allowed[idx] = false,
                    }
                } else {
                    scratch.spatial_candidates.push((idx, 0.0));
                }
            }
            PlaySoundEvent::LoopingEntity {
                entity_num,
                path,
                pos,
                range,
                active: true,
                ..
            } => {
                if is_global_script(&scripts, path) {
                    continue;
                }
                // Already-active loops update (or stop via hysteresis) in place and do not
                // consume the per-frame new-spawn budget.
                let normalized = normalize_sound_path_cow(path);
                let already_active = loops
                    .active
                    .get(entity_num)
                    .is_some_and(|v| v.iter().any(|e| e.path == normalized.as_ref()));
                if already_active {
                    continue;
                }
                if let Some(l_et) = listener_et {
                    let cutoff = audible_cutoff_distance(*range);
                    match spatial_distance_et(l_et, *pos) {
                        Some(dist) if dist <= cutoff => {
                            scratch.spatial_candidates.push((idx, dist));
                        }
                        _ => scratch.allowed[idx] = false,
                    }
                } else {
                    scratch.spatial_candidates.push((idx, 0.0));
                }
            }
            PlaySoundEvent::Global { .. }
            | PlaySoundEvent::Vsay { .. }
            | PlaySoundEvent::Entity { origin: None, .. }
            | PlaySoundEvent::StopEntity { .. }
            | PlaySoundEvent::LoopingEntity { active: false, .. } => {}
        }
    }

    if scratch.spatial_candidates.len() > MAX_SPATIAL_SPAWNS_PER_FRAME {
        scratch
            .spatial_candidates
            .sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        for &(idx, _) in &scratch.spatial_candidates[MAX_SPATIAL_SPAWNS_PER_FRAME..] {
            scratch.allowed[idx] = false;
        }
    }

    // Phase 1b: schedule culled loud sounds into `DistantAudio` with bounded BSP LOS probes,
    // preferring paired `flashEchoSound` / stock `*_far.wav` samples over lowpassed source clips.
    if !scratch.distant_candidates.is_empty()
        && let (Some(l_et), Some(distant)) = (listener_et, distant_ctx.distant.as_deref_mut())
    {
        let now = distant_ctx
            .time
            .as_deref()
            .map_or(0.0, Time::elapsed_secs_f64);
        scratch.distant_candidates.sort_by(|a, b| {
            a.category
                .priority_rank()
                .cmp(&b.category.priority_rank())
                .then_with(|| a.distance.total_cmp(&b.distance))
        });
        let clip = distant_ctx
            .collision
            .as_deref()
            .and_then(|c| c.clip.as_ref());
        let listener_enclosed = match (clip, distant_ctx.enclosure_cache.as_deref_mut()) {
            (Some(clip), Some(cache)) => cache.listener_enclosed(clip, l_et),
            (Some(clip), None) => probe_enclosure(clip, l_et).map_or(0.0, |enc| enc.enclosed),
            _ => 0.0,
        };
        let mut probes_remaining = MAX_DISTANT_LOS_PROBES_PER_FRAME;
        for cand in scratch.distant_candidates.drain(..) {
            let dedup_kind = cand.category.dedup_kind();
            if distant.is_duplicate_of_native(dedup_kind, cand.entity_num, cand.pos_et, now)
                || distant.is_on_local_cooldown(dedup_kind, cand.entity_num, cand.pos_et, now)
            {
                continue;
            }
            if probes_remaining == 0 {
                break;
            }
            probes_remaining -= 1;
            let los = match clip {
                Some(clip) => probe_distant_los(clip, l_et, cand.pos_et, listener_enclosed),
                None => LineOfSight::Direct,
            };
            let (path, fallback_path, uses_baked_far) = if let Some(echo) = cand.paired_echo_path {
                (Cow::Owned(echo), Some(Cow::Owned(cand.source_path)), true)
            } else if let Some(stock_far) = preferred_far_sample(&cand.source_path) {
                (
                    Cow::Borrowed(stock_far),
                    Some(Cow::Owned(cand.source_path)),
                    true,
                )
            } else {
                (Cow::Owned(cand.source_path), None, false)
            };
            let Some(eval) = evaluate_distant_sound(
                cand.category,
                cand.distance,
                cand.volume,
                los,
                uses_baked_far,
            ) else {
                continue;
            };
            let priority_boost = match cand.category {
                LoudSoundCategory::Explosion { .. } | LoudSoundCategory::Cannon => {
                    EXPLOSION_PRIORITY_BOOST
                }
                LoudSoundCategory::Gunfire
                | LoudSoundCategory::HeavyWeapon
                | LoudSoundCategory::LoudWorld => 0.0,
            };
            distant.schedule_local_oneshot(
                LocalDistantRequest {
                    kind: dedup_kind,
                    entity_num: cand.entity_num,
                    path,
                    fallback_path,
                    pos_et: cand.pos_et,
                    gain: eval.gain,
                    cutoff_hz: eval.cutoff_hz,
                    delay_secs: eval.delay_secs,
                    priority_boost,
                },
                &mut rng,
                now,
            );
        }
    }

    // Phase 2: dispatch surviving events in original arrival order.
    for (idx, event) in batch.into_iter().enumerate() {
        if !scratch.allowed[idx] {
            continue;
        }
        match event {
            PlaySoundEvent::Spatial {
                path,
                pos,
                volume,
                max_distance,
                bus,
            } => {
                let r = resolve_sound(&scripts, path, rng.next_u32());
                let Some(handle) = load_resolved(&mut loader, &r) else {
                    continue;
                };
                let bus = bus_for(r.channel.unwrap_or_default(), &r.file, *bus);
                let entity = if r.attenuate {
                    let priority = listener_et
                        .and_then(|l_et| spatial_distance_et(l_et, *pos))
                        .map(|dist| spatial_sample_priority(dist, *max_distance, *volume))
                        .unwrap_or_default();
                    spawn_spatial_player(
                        &mut commands,
                        handle,
                        *pos,
                        *volume,
                        *max_distance,
                        bus,
                        r.looping,
                        priority,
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
                let handle = r.streaming.then(|| loader.load_streamed(&r.file)).flatten();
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
                        priority: SamplePriority::default(),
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
                let priority = origin
                    .and_then(|pos| {
                        listener_et
                            .and_then(|l_et| spatial_distance_et(l_et, pos))
                            .map(|dist| {
                                spatial_sample_priority(dist, DEFAULT_VSAY_MAX_DISTANCE, 1.0)
                            })
                    })
                    .unwrap_or_default();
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
                        priority,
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
                let handle = r.streaming.then(|| loader.load_streamed(&r.file)).flatten();
                let attenuate = r.attenuate && !flags.contains(SoundFlags::NO_ATTENUATION);
                let effective_origin = if attenuate { *origin } else { None };
                let priority = effective_origin
                    .and_then(|pos| {
                        listener_et
                            .and_then(|l_et| spatial_distance_et(l_et, pos))
                            .map(|dist| spatial_sample_priority(dist, *range, *volume))
                    })
                    .unwrap_or_default();
                start_channel_sound(
                    &mut commands,
                    &mut channels.0,
                    &mut loader,
                    ChannelRequest {
                        entity_num: *entity_num,
                        channel,
                        flags: *flags,
                        file: &r.file,
                        origin: effective_origin,
                        volume: *volume,
                        range: *range,
                        bus: bus_for(channel, &r.file, *bus),
                        looping: r.looping,
                        frame,
                        handle,
                        // The view entity's sounds arrive head-locked (`origin: None`, see
                        // `play_sound_from_cgame_for_listener`); world sounds always carry one.
                        listener_reverb: *entity_num >= 0 && origin.is_none(),
                        priority,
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
                let existing_idx = loops
                    .active
                    .get(entity_num)
                    .and_then(|v| v.iter().position(|e| e.path == normalized.as_ref()));
                if let Some(entry_idx) = existing_idx {
                    let (entity, last_seen_frame, prev_volume, prev_range) = {
                        let e = &loops.active[entity_num][entry_idx];
                        (e.entity, e.last_seen_frame, e.volume, e.range)
                    };
                    if last_seen_frame == frame {
                        continue;
                    }
                    let mut out_of_range = false;
                    let mut alive = false;
                    if let Ok((tf, effects)) = loop_players.get_mut(entity) {
                        alive = true;
                        if tf.is_some()
                            && let Some(l_et) = listener_et
                        {
                            let cutoff = audible_cutoff_distance(*range) * LOOP_STOP_HYSTERESIS;
                            if !spatial_distance_et(l_et, *pos).is_some_and(|d| d <= cutoff) {
                                out_of_range = true;
                            }
                        }
                        if !out_of_range {
                            if let Some(mut tf) = tf
                                && tf.translation != *pos
                            {
                                tf.translation = *pos;
                            }
                            if (prev_volume != *volume || prev_range != *range)
                                && let Some(effects) = effects
                            {
                                if let Some(mut spatial_node) =
                                    sample_effect_mut(&mut spatial_nodes, effects)
                                {
                                    spatial_node.volume = linear_to_seedling_volume(*volume);
                                    spatial_node.distance_attenuation =
                                        et_distance_attenuation(*range);
                                } else if let Some(mut vol_node) =
                                    sample_effect_mut(&mut volume_nodes, effects)
                                {
                                    vol_node.volume = linear_to_seedling_volume(*volume);
                                }
                            }
                        }
                    }
                    if out_of_range {
                        if let Some(old) = loops.take(*entity_num, &normalized) {
                            despawn_sound(&mut commands, old.entity);
                        }
                        continue;
                    }
                    if alive {
                        if let Some(existing) = loops
                            .active
                            .get_mut(entity_num)
                            .and_then(|v| v.get_mut(entry_idx))
                        {
                            existing.pos = *pos;
                            existing.volume = *volume;
                            existing.range = *range;
                            existing.last_seen_frame = frame;
                        }
                        continue;
                    }
                    // Tracked entity is no longer alive: drop the stale record and respawn below
                    // if still audible.
                    if let Some(old) = loops.take(*entity_num, &normalized) {
                        despawn_sound(&mut commands, old.entity);
                    }
                    if !is_global_script(&scripts, &normalized)
                        && let Some(l_et) = listener_et
                    {
                        let cutoff = audible_cutoff_distance(*range);
                        if !spatial_distance_et(l_et, *pos).is_some_and(|d| d <= cutoff) {
                            continue;
                        }
                    }
                }

                let r = resolve_sound(&scripts, &normalized, rng.next_u32());
                let Some(handle) = load_resolved(&mut loader, &r) else {
                    continue;
                };
                let bus = bus_for(r.channel.unwrap_or_default(), &r.file, AudioBus::Effects);
                let entity = if r.attenuate {
                    let priority = listener_et
                        .and_then(|l_et| spatial_distance_et(l_et, *pos))
                        .map(|dist| spatial_sample_priority(dist, *range, *volume))
                        .unwrap_or_default();
                    spawn_spatial_player(
                        &mut commands,
                        handle,
                        *pos,
                        *volume,
                        *range,
                        bus,
                        true,
                        priority,
                    )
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
