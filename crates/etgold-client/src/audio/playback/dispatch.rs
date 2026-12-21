//! Per-frame [`PlaySoundEvent`] culling, proximity budgeting, and playback dispatch.

use bevy::ecs::message::MessageCursor;
use bevy::prelude::*;
use bevy_seedling::prelude::{
    SampleEffects, SamplePlayer, SamplePriority, SpatialBasicNode, SpatialListener3D, VolumeNode,
};

use super::buffered::BufferedSoundScripts;
use super::classify::bus_for;
use super::distant_pairing::{
    DistantCandidate, DistantPlaybackParams, record_culled_distant_candidate,
    schedule_distant_candidates,
};
use super::looping::{ActiveLoopingSound, LoopingEntitySounds};
use super::spatial::{sample_effect_mut, spatial_distance_et};
use super::spawn::{
    ChannelRequest, SoundLoader, apply_pitch_variation, despawn_sound, load_resolved,
    spawn_global_player, spawn_spatial_player, start_channel_sound,
};
use super::{
    ChannelSounds, DEFAULT_VSAY_MAX_DISTANCE, PlaySoundEvent, ResolvedSound, is_global_script,
    resolve_sound, resolve_vsay_sound_path,
};
use crate::audio::buses::{
    AudioBus, MAX_SPATIAL_SPAWNS_PER_FRAME, linear_to_seedling_volume, spatial_sample_priority,
};
use crate::audio::cache::{is_menu_sound_path, normalize_sound_path_cow};
use crate::audio::channels::{
    LOCAL_SOUND_ENTITY, SOUND_RANGE_DEFAULT, SoundChannel, SoundFlags, audible_cutoff_distance,
    et_distance_attenuation,
};
use crate::audio::scripts::{AudioRng, SoundScripts, has_sound_extension};
use crate::audio::voice::VoiceChatLists;
use crate::render::SkyPortalCamera;
use crate::render::coords::bevy_to_et_pos;
use crate::render::multiview::MultiviewCamera;

/// Hysteresis multiplier applied to already-playing spatial `LoopingEntity` emitters so walking
/// across an audible range boundary does not rapidly stop and restart them (matches
/// `audio/speakers.rs`).
const LOOP_STOP_HYSTERESIS: f32 = 1.12;

/// Per-system scratch buffers reused across frames by [`handle_play_sound_events`].
#[derive(Default)]
pub struct PlaybackScratch {
    frame_counter: u64,
    cursor: MessageCursor<PlaySoundEvent>,
    allowed: Vec<bool>,
    consumed_echo: Vec<bool>,
    spatial_candidates: Vec<(usize, f32)>,
    distant_candidates: Vec<DistantCandidate>,
}

/// Consumes [`PlaySoundEvent`] messages and dispatches playback.
///
/// Spatial `Spatial`, `Entity`, and new `LoopingEntity` spawns are distance-culled against the
/// active [`SpatialListener3D`] before resolving scripts, reading from the VFS, or spawning ECS
/// entities, then prioritized by proximity and capped at [`MAX_SPATIAL_SPAWNS_PER_FRAME`] so
/// large firefights do not saturate `EffectsSpatialPool`. Culled loud combat/world one-shots are
/// evaluated for outdoor/LOS propagation and scheduled as speed-of-sound-delayed distant voices
/// through [`crate::audio::distant::DistantAudio`] (deduplicated against stock stick echoes and
/// Native `FarNoise` cues). Already-active `LoopingEntity` emitters update their transform,
/// volume, and attenuation range in place without despawning.
#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::type_complexity
)]
pub fn handle_play_sound_events(
    mut commands: Commands,
    events: Res<Messages<PlaySoundEvent>>,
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
    let event_count = scratch.cursor.len(&events);
    if event_count == 0 && loops.is_empty() {
        return;
    }

    let listener_et = listeners
        .iter()
        .next()
        .map(|tf| bevy_to_et_pos(tf.translation()))
        .filter(|p| p.is_finite());

    let distant_enabled = distant_ctx.distant.is_some();
    scratch.allowed.clear();
    scratch.allowed.resize(event_count, true);
    scratch.consumed_echo.clear();
    scratch.consumed_echo.resize(event_count, false);
    scratch.spatial_candidates.clear();
    scratch.distant_candidates.clear();

    // Phase 1: distance-cull out-of-range spatial spawns before script resolution, VFS reads,
    // or ECS spawns; collect surviving close spawns for proximity budgeting and culled loud
    // one-shots for delayed distant playback without allocating a temporary event slice.
    let mut phase1_cursor = scratch.cursor.clone();
    let mut phase1_iter = phase1_cursor.read(&events).peekable();
    for idx in 0..event_count {
        let Some(event) = phase1_iter.next() else {
            break;
        };
        if scratch.consumed_echo[idx] {
            scratch.allowed[idx] = false;
            continue;
        }
        let next_event = phase1_iter.peek().copied();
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
                                record_culled_distant_candidate(
                                    next_event,
                                    idx,
                                    false,
                                    None,
                                    path,
                                    *pos,
                                    dist,
                                    *volume,
                                    l_et,
                                    &scripts,
                                    &mut rng,
                                    &mut scratch.consumed_echo,
                                    &mut scratch.allowed,
                                    &mut scratch.distant_candidates,
                                );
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
                                record_culled_distant_candidate(
                                    next_event,
                                    idx,
                                    true,
                                    (*entity_num >= 0).then_some(*entity_num),
                                    path,
                                    *pos,
                                    dist,
                                    *volume,
                                    l_et,
                                    &scripts,
                                    &mut rng,
                                    &mut scratch.consumed_echo,
                                    &mut scratch.allowed,
                                    &mut scratch.distant_candidates,
                                );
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

    schedule_distant_candidates(
        &mut scratch.distant_candidates,
        listener_et,
        &mut distant_ctx,
        &mut rng,
    );

    // Phase 2: dispatch surviving events in original arrival order.
    for (idx, event) in scratch.cursor.read(&events).enumerate() {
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
