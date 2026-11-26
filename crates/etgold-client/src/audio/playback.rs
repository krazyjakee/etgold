//! Sound playback: ET `(entity, channel)` slots with cut rules, `S_SpatializeOrigin` linear
//! attenuation, sounds following moving entities, `.sounds` script resolution, voice lines, and
//! looping entity sounds.

use std::collections::HashMap;

use bevy::asset::io::embedded::EmbeddedAssetRegistry;
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy_seedling::prelude::{
    AudioSample, SamplePlayer, SpatialListener3D, SpatialScale, Volume as SeedlingVolume,
};
use bevy_seedling::sample_effects;
use etgold_cgame::{CGameAudioEvent, CGameRenderEvent};

use crate::audio::buses::{
    AmbientSpatialPool, AudioBus, EffectsBusPool, EffectsSpatialPool, MusicBusPool, UiBusPool,
    VoiceBusPool, VoiceSpatialPool, linear_to_seedling_volume,
};
use crate::audio::cache::{AudioVfs, SoundCache, normalize_sound_path};
use crate::audio::channels::{
    ChannelSlots, ChannelSound, ChannelStart, LOCAL_SOUND_ENTITY, SOUND_RANGE_DEFAULT,
    SoundChannel, SoundFlags, et_spatial_node,
};
use crate::audio::et_pos_to_bevy;
use crate::audio::scripts::{AudioRng, SoundScripts};
use crate::audio::voice::VoiceChatLists;
use crate::bridge::net_loop::LiveFrame;
use crate::render::SkyPortalCamera;

/// Legacy Firewheel spatial scale (`1 / 48`), kept for the plugin's `DefaultSpatialScale`.
/// ET-attenuated emitters override it with a unit scale.
pub const DEFAULT_ET_SPATIAL_SCALE: f32 = 1.0 / 48.0;

/// Legacy reference distance of [`compute_spatial_scale`].
pub const SPATIAL_REFERENCE_DISTANCE: f32 = 40.0;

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
    /// Continuous entity-bound looping sound (`entityState.loopSound`).
    ///
    /// Setting `active = false` stops and despawns the looping sound for `entity_num`.
    LoopingEntity {
        entity_num: u16,
        path: String,
        pos: Vec3,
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

/// Maps a cgame audio event to playback. Entity-attached sounds use the channel inferred by
/// [`infer_channel`] until the cgame reports channels. Returns `None` for non-playback control
/// events routed elsewhere (such as [`CGameAudioEvent::AlertSpeaker`]).
#[must_use]
pub fn play_sound_from_cgame(ev: &CGameAudioEvent) -> Option<PlaySoundEvent> {
    match ev {
        CGameAudioEvent::Spatial {
            sound_path,
            origin,
            entity_num: Some(entity_num),
            volume,
            max_distance,
        } => Some(PlaySoundEvent::Entity {
            entity_num: *entity_num,
            channel: infer_channel(sound_path),
            flags: SoundFlags::NONE,
            path: sound_path.clone(),
            origin: Some(et_pos_to_bevy(*origin)),
            volume: *volume,
            range: *max_distance,
            bus: AudioBus::Effects,
        }),
        CGameAudioEvent::Spatial {
            sound_path,
            origin,
            entity_num: None,
            volume,
            max_distance,
        } => Some(PlaySoundEvent::Spatial {
            path: sound_path.clone(),
            pos: et_pos_to_bevy(*origin),
            volume: *volume,
            max_distance: *max_distance,
            bus: AudioBus::Effects,
        }),
        CGameAudioEvent::Global { sound_path, volume } => Some(PlaySoundEvent::Global {
            path: sound_path.clone(),
            volume: *volume,
            bus: AudioBus::Effects,
        }),
        CGameAudioEvent::Looping {
            entity_num,
            sound_path,
            origin,
        } => Some(PlaySoundEvent::LoopingEntity {
            entity_num: u16::try_from(*entity_num).unwrap_or(u16::MAX),
            path: sound_path.clone(),
            pos: et_pos_to_bevy(*origin),
            active: true,
        }),
        CGameAudioEvent::StopEntity { entity_num } => Some(PlaySoundEvent::StopEntity {
            entity_num: *entity_num,
        }),
        CGameAudioEvent::AlertSpeaker { .. } => None,
    }
}

/// Channel the ET cgame uses for a sound file: weapon sounds play on `CHAN_WEAPON`
/// (`CG_FireWeapon`), player voice sounds on `CHAN_VOICE`, the rest on `CHAN_AUTO`.
#[must_use]
pub fn infer_channel(path: &str) -> SoundChannel {
    let p = normalize_sound_path(path);
    if p.starts_with("sound/weapons/") {
        SoundChannel::Weapon
    } else if p.starts_with("sound/player/") && !p.contains("footstep") {
        SoundChannel::Voice
    } else {
        SoundChannel::Auto
    }
}

/// Buffered Bevy message instructing the audio system to stop and despawn all active
/// entity looping and channel sounds (e.g., on map restart, disconnect, or round reset).
#[derive(Message, Debug, Clone, Copy, Default)]
pub struct ClearLoopingSoundsEvent;

/// Active entity-bound looping sound record tracked by [`LoopingEntitySounds`].
#[derive(Debug, Clone)]
pub struct ActiveLoopingSound {
    pub entity: Entity,
    pub path: String,
    pub pos: Vec3,
    /// Playback frame counter on which this looping entity was last refreshed.
    pub last_seen_frame: u64,
}

/// Tracks active `entityState.loopSound` sample entities keyed by network `entity_num`.
#[derive(Resource, Default, Debug)]
pub struct LoopingEntitySounds {
    active: HashMap<u16, ActiveLoopingSound>,
}

impl LoopingEntitySounds {
    /// Number of currently active looping entity sounds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.active.len()
    }

    /// Returns `true` when no entity looping sounds are active.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    /// Returns the tracked looping sound entry for `entity_num`, if active.
    #[must_use]
    pub fn get(&self, entity_num: u16) -> Option<&ActiveLoopingSound> {
        self.active.get(&entity_num)
    }

    /// Stops and despawns a single entity's looping sound if present.
    pub fn stop_entity(&mut self, commands: &mut Commands, entity_num: u16) -> bool {
        if let Some(entry) = self.active.remove(&entity_num) {
            despawn_sound(commands, entry.entity);
            true
        } else {
            false
        }
    }

    /// Stops and despawns any looping entity sound that was not refreshed on `current_frame`.
    ///
    /// Matches id Tech 3 / W:ET `S_ClearLoopingSounds` / `S_AddLoopingSound` semantics so
    /// entities leaving the snapshot / PVS without an explicit `StopEntity` never leak emitters.
    pub fn prune_stale(&mut self, commands: &mut Commands, current_frame: u64) -> usize {
        let stale: Vec<u16> = self
            .active
            .iter()
            .filter_map(|(&num, entry)| (entry.last_seen_frame < current_frame).then_some(num))
            .collect();
        let count = stale.len();
        for num in stale {
            self.stop_entity(commands, num);
        }
        count
    }

    /// Stops and despawns all tracked looping entity sounds (e.g. on map restart).
    pub fn despawn_all(&mut self, commands: &mut Commands) -> usize {
        let count = self.active.len();
        for (_, entry) in self.active.drain() {
            despawn_sound(commands, entry.entity);
        }
        count
    }
}

/// Channel-slot sounds (`s_channels`).
#[derive(Resource, Default, Debug)]
pub struct ChannelSounds(pub ChannelSlots<Entity>);

/// Latest Bevy-space origin per network entity (`entityPositions` / `S_UpdateEntityPosition`),
/// refreshed from the cgame's `EntitySync` render events.
#[derive(Resource, Default, Debug, Clone)]
pub struct SoundEntityOrigins(pub HashMap<i32, Vec3>);

/// Stops a sound entity if it still exists.
pub(crate) fn despawn_sound(commands: &mut Commands, entity: Entity) {
    if let Ok(mut ec) = commands.get_entity(entity) {
        ec.try_despawn();
    }
}

/// Legacy Firewheel spatial-scale approximation (kept for API compatibility).
#[inline]
#[must_use]
pub fn compute_spatial_scale(max_distance: f32) -> f32 {
    if !max_distance.is_finite() || max_distance <= 1.0 {
        DEFAULT_ET_SPATIAL_SCALE
    } else {
        (SPATIAL_REFERENCE_DISTANCE / max_distance).clamp(1e-4, 1.0)
    }
}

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

/// Ensures the primary [`Camera3d`] carries a [`SpatialListener3D`] (never the sky-portal
/// camera).
pub fn attach_spatial_listener_to_camera(
    mut commands: Commands,
    existing_listeners: Query<
        Entity,
        (
            With<SpatialListener3D>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    cameras: Query<
        Entity,
        (
            With<Camera3d>,
            Without<SpatialListener3D>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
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
) {
    if !events.is_empty() {
        events.clear();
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
                origins.0.insert(*entity_num, et_pos_to_bevy(*origin));
            }
            CGameRenderEvent::CameraUpdate { origin, .. } => {
                origins
                    .0
                    .insert(frame.local_client_num, et_pos_to_bevy(*origin));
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

/// Lazy VFS sample loading.
#[derive(SystemParam)]
pub struct SoundLoader<'w> {
    cache: ResMut<'w, SoundCache>,
    vfs: Option<Res<'w, AudioVfs>>,
    embedded: Option<Res<'w, EmbeddedAssetRegistry>>,
    asset_server: Option<Res<'w, AssetServer>>,
}

impl SoundLoader<'_> {
    /// Loads `path` (graceful `None` + one warning when missing).
    pub fn load(&mut self, path: &str) -> Option<Handle<AudioSample>> {
        self.cache.load_or_get(
            path,
            self.vfs.as_deref().map(|v| v.0.as_ref()),
            self.embedded.as_deref(),
            self.asset_server.as_deref(),
        )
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
        },
        None => ResolvedSound {
            file: path.to_owned(),
            channel: None,
            attenuate: true,
            looping: false,
        },
    }
}

/// Script/announcer channels route to the voice bus.
fn bus_for(channel: SoundChannel, requested: AudioBus) -> AudioBus {
    match channel {
        SoundChannel::Announcer | SoundChannel::Voice if requested == AudioBus::Effects => {
            AudioBus::Voice
        }
        _ => requested,
    }
}

/// Consumes [`PlaySoundEvent`] messages and dispatches playback.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn handle_play_sound_events(
    mut commands: Commands,
    mut events: MessageReader<PlaySoundEvent>,
    mut loader: SoundLoader<'_>,
    mut loops: ResMut<LoopingEntitySounds>,
    mut channels: ResMut<ChannelSounds>,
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
                let Some(handle) = loader.load(&r.file) else {
                    continue;
                };
                let bus = r.channel.map_or(*bus, |c| bus_for(c, *bus));
                if r.attenuate {
                    spawn_spatial_player(
                        &mut commands,
                        handle,
                        *pos,
                        *volume,
                        *max_distance,
                        bus,
                        r.looping,
                    );
                } else {
                    spawn_global_player(&mut commands, handle, *volume, bus, r.looping);
                }
            }
            PlaySoundEvent::Global { path, volume, bus } => {
                let r = resolve_sound(&scripts, path, rng.next_u32());
                let Some(handle) = loader.load(&r.file) else {
                    continue;
                };
                let bus = r.channel.map_or(*bus, |c| bus_for(c, *bus));
                spawn_global_player(&mut commands, handle, *volume, bus, r.looping);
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
                start_channel_sound(
                    &mut commands,
                    &mut channels.0,
                    &mut loader,
                    ChannelRequest {
                        entity_num: *entity_num,
                        channel,
                        flags: *flags,
                        file: &r.file,
                        origin: if r.attenuate { *origin } else { None },
                        volume: *volume,
                        range: *range,
                        bus: bus_for(channel, *bus),
                        looping: r.looping,
                        frame,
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
                active,
            } => {
                if !*active {
                    loops.stop_entity(&mut commands, *entity_num);
                    continue;
                }

                let normalized = normalize_sound_path(path);
                if let Some(existing) = loops.active.get_mut(entity_num) {
                    if existing.path == normalized {
                        existing.pos = *pos;
                        existing.last_seen_frame = frame;
                        if let Ok(mut tf) = transforms.get_mut(existing.entity)
                            && tf.translation != *pos
                        {
                            tf.translation = *pos;
                        }
                        continue;
                    }
                    let old_entity = existing.entity;
                    loops.active.remove(entity_num);
                    despawn_sound(&mut commands, old_entity);
                }

                let r = resolve_sound(&scripts, &normalized, rng.next_u32());
                let Some(handle) = loader.load(&r.file) else {
                    continue;
                };
                let entity = spawn_spatial_player(
                    &mut commands,
                    handle,
                    *pos,
                    1.0,
                    SOUND_RANGE_DEFAULT,
                    AudioBus::Effects,
                    true,
                );
                loops.active.insert(
                    *entity_num,
                    ActiveLoopingSound {
                        entity,
                        path: normalized,
                        pos: *pos,
                        last_seen_frame: frame,
                    },
                );
            }
        }
    }
    if !loops.is_empty() {
        loops.prune_stale(&mut commands, frame);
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
}

/// `S_StartSoundEx`: applies channel cut rules, then spawns and records the sound.
pub(crate) fn start_channel_sound(
    commands: &mut Commands,
    slots: &mut ChannelSlots<Entity>,
    loader: &mut SoundLoader<'_>,
    req: ChannelRequest<'_>,
) -> Option<Entity> {
    let file = normalize_sound_path(req.file);
    let ChannelStart::Play { cut } =
        slots.begin(req.entity_num, req.channel, req.flags, &file, req.frame)
    else {
        return None;
    };
    for e in cut {
        despawn_sound(commands, e);
    }
    let handle = loader.load(&file)?;
    let entity = match req.origin {
        Some(pos) => spawn_spatial_player(
            commands,
            handle,
            pos,
            req.volume,
            req.range,
            req.bus,
            req.looping,
        ),
        None => spawn_global_player(commands, handle, req.volume, req.bus, req.looping),
    };
    slots.insert(ChannelSound {
        entity_num: req.entity_num,
        channel: req.channel,
        flags: req.flags,
        sound: file,
        frame: req.frame,
        spatial: req.origin.is_some(),
        handle: entity,
    });
    Some(entity)
}

/// Spawns a non-spatial sample on `bus`.
pub(crate) fn spawn_global_player(
    commands: &mut Commands,
    handle: Handle<AudioSample>,
    volume: f32,
    bus: AudioBus,
    looping: bool,
) -> Entity {
    let mut player = SamplePlayer::new(handle).with_volume(linear_to_seedling_volume(volume));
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
pub(crate) fn spawn_spatial_player(
    commands: &mut Commands,
    handle: Handle<AudioSample>,
    pos: Vec3,
    volume: f32,
    range: f32,
    bus: AudioBus,
    looping: bool,
) -> Entity {
    let mut player = SamplePlayer::new(handle).with_volume(SeedlingVolume::UNITY_GAIN);
    if looping {
        player = player.looping();
    }
    let transform = Transform::from_translation(pos);
    let effects = sample_effects![(et_spatial_node(range, volume), SpatialScale(Vec3::ONE))];

    match bus {
        AudioBus::Voice => commands
            .spawn((VoiceSpatialPool, transform, player, effects))
            .id(),
        AudioBus::Master | AudioBus::Effects | AudioBus::Music | AudioBus::Ui => commands
            .spawn((EffectsSpatialPool, transform, player, effects))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::scripts::parse_sound_scripts;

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
        assert!(matches!(
            play_sound_from_cgame(&CGameAudioEvent::Looping {
                entity_num: 12,
                sound_path: "sound/vehicles/tank/tank_move.wav".into(),
                origin: glam::Vec3::new(4.0, 5.0, 6.0),
            }),
            Some(PlaySoundEvent::LoopingEntity {
                entity_num: 12,
                active: true,
                ..
            })
        ));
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
        assert!(compute_spatial_scale(300.0) > compute_spatial_scale(1200.0));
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
            bus_for(SoundChannel::Announcer, AudioBus::Effects),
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
            ActiveLoopingSound {
                entity: e1,
                path: "sound/world/generator.wav".to_owned(),
                pos: Vec3::ZERO,
                last_seen_frame: 1,
            },
        );
        loops.active.insert(
            12,
            ActiveLoopingSound {
                entity: e2,
                path: "sound/vehicles/tank/idle.wav".to_owned(),
                pos: Vec3::new(10.0, 0.0, 0.0),
                last_seen_frame: 1,
            },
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
            ActiveLoopingSound {
                entity: stale_ent,
                path: "sound/weapons/dynamite/dynamite_timer.wav".to_owned(),
                pos: Vec3::ZERO,
                last_seen_frame: 4,
            },
        );
        loops.active.insert(
            8,
            ActiveLoopingSound {
                entity: fresh_ent,
                path: "sound/vehicles/tank/tank_move.wav".to_owned(),
                pos: Vec3::new(5.0, 0.0, 0.0),
                last_seen_frame: 5,
            },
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
}
