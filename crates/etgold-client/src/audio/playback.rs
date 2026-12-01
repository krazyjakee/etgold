//! Sound playback: ET `(entity, channel)` slots with cut rules, `S_SpatializeOrigin` linear
//! attenuation, sounds following moving entities, `.sounds` script resolution, voice lines, and
//! looping entity sounds.

use std::borrow::Cow;
use std::collections::HashMap;

use bevy::asset::io::embedded::EmbeddedAssetRegistry;
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy_seedling::prelude::{
    AudioSample, EffectOf, RandomPitch, SamplePlayer, SpatialBasicNode, SpatialListener3D,
    SpatialScale, Volume as SeedlingVolume,
};
use bevy_seedling::sample_effects;
use etgold_cgame::{CGameAudioEvent, CGameRenderEvent};

use crate::audio::buses::{
    AmbientSpatialPool, AudioBus, EffectsBusPool, EffectsSpatialPool, MusicBusPool, UiBusPool,
    VoiceBusPool, VoiceSpatialPool, linear_to_seedling_volume,
};
use crate::audio::cache::{AudioVfs, SoundCache, is_normalized_sound_path, normalize_sound_path};
use crate::audio::channels::{
    ChannelSlots, ChannelSound, ChannelStart, LOCAL_SOUND_ENTITY, SOUND_RANGE_DEFAULT,
    SoundChannel, SoundFlags, et_spatial_node, rear_shadow_cutoff_hz,
};
use crate::audio::et_pos_to_bevy;
use crate::audio::reverb::{ListenerReverb, NoReverb};
use crate::audio::scripts::{AudioRng, SoundScripts, has_sound_extension};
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
            pos: et_pos_to_bevy(*origin),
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
            pos: et_pos_to_bevy(*origin),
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
        origin: origin.map(et_pos_to_bevy),
        volume,
        range,
        bus: AudioBus::Effects,
    }
}

fn infer_channel_normalized(p: &str) -> SoundChannel {
    let file = p.rsplit('/').next().unwrap_or(p);
    if let Some(rest) = p.strip_prefix("sound/weapons/") {
        let world_fx = rest.starts_with("impact/")
            || ["bounce", "expl", "heat"].iter().any(|k| file.contains(k));
        if world_fx {
            SoundChannel::Auto
        } else {
            SoundChannel::Weapon
        }
    } else if p.starts_with("sound/player/footsteps/") {
        SoundChannel::Body
    } else if p.starts_with("sound/player/") && is_vocal_file(file) {
        SoundChannel::Voice
    } else {
        SoundChannel::Auto
    }
}

/// Fallback channel for a stock sound file when the cgame does not report one, following the
/// `trap_S_StartSound*` channels of ET:Legacy `cg_event.c`: footsteps on `CHAN_BODY`; landing,
/// water transitions, gibs, bullet impacts, helmet pings, overheat, grenade bounces,
/// explosions and medic calls on `CHAN_AUTO`; pain / death / drowning vocals on `CHAN_VOICE`;
/// other weapon sounds (fire, reload, switch) on `CHAN_WEAPON`.
#[must_use]
pub fn infer_channel(path: &str) -> SoundChannel {
    if is_normalized_sound_path(path) {
        infer_channel_normalized(path)
    } else {
        infer_channel_normalized(&normalize_sound_path(path))
    }
}

/// Gunshot playback-speed deviation (`1.0 ± 3%`, about half a semitone): enough to break up
/// automatic fire without changing a weapon's recognisable character.
const GUNSHOT_PITCH_VARIATION: f64 = 0.03;
/// Footstep playback-speed deviation (`1.0 ± 5%`).
const FOOTSTEP_PITCH_VARIATION: f64 = 0.05;
/// Explosion playback-speed deviation (`1.0 ± 5%`).
const EXPLOSION_PITCH_VARIATION: f64 = 0.05;
/// Bullet impact / bounce playback-speed deviation (`1.0 ± 4%`).
const IMPACT_PITCH_VARIATION: f64 = 0.04;

fn pitch_variation_normalized(p: &str) -> Option<f64> {
    if p.starts_with("sound/player/footsteps/") {
        return Some(FOOTSTEP_PITCH_VARIATION);
    }
    let rest = p.strip_prefix("sound/weapons/")?;
    let file = rest.rsplit('/').next().unwrap_or(rest);
    if file.contains("expl") {
        Some(EXPLOSION_PITCH_VARIATION)
    } else if rest.starts_with("impact/") || file.contains("bounce") {
        Some(IMPACT_PITCH_VARIATION)
    } else if file.contains("fire") || file.contains("_far") || file.contains("_silence") {
        Some(GUNSHOT_PITCH_VARIATION)
    } else {
        None
    }
}

/// Random playback-speed deviation for highly repetitive one-shot SFX (gunshots, distant
/// fire, footsteps, explosions, bullet impacts, grenade bounces) so back-to-back repeats of
/// the same sample do not sound machine-identical. `None` keeps native pitch (speech, music,
/// UI, reloads, ambience).
#[must_use]
pub fn pitch_variation(path: &str) -> Option<f64> {
    if is_normalized_sound_path(path) {
        pitch_variation_normalized(path)
    } else {
        pitch_variation_normalized(&normalize_sound_path(path))
    }
}

/// Tags a freshly spawned one-shot `file` player with a subtle [`RandomPitch`] when it is a
/// repetitive SFX ([`pitch_variation`]). Looping sounds keep native pitch.
fn apply_pitch_variation(commands: &mut Commands, entity: Entity, file: &str, looping: bool) {
    if looping {
        return;
    }
    if let Some(deviation) = pitch_variation(file) {
        commands.entity(entity).insert(RandomPitch::new(deviation));
    }
}

/// Player vocalisation file names (`CG_PainEvent`, death / drown / gasp cues).
fn is_vocal_file(file: &str) -> bool {
    ["pain", "death", "drown", "gasp", "gurp", "burn", "scream"]
        .iter()
        .any(|k| file.starts_with(k))
}

fn is_speech_sound_normalized(p: &str) -> bool {
    let file = p.rsplit('/').next().unwrap_or(p);
    p.starts_with("sound/chat/")
        || p.starts_with("sound/vo/")
        || p.starts_with("sound/osp/")
        || (p.starts_with("sound/player/")
            && !p.starts_with("sound/player/footsteps/")
            && is_vocal_file(file))
}

/// Whether a sound file is speech: voice chats and medic calls (`sound/chat/`), HQ / announcer
/// voice-overs (`sound/vo/`, `sound/osp/`), and player vocals. Speech mixes on
/// [`AudioBus::Voice`] (`s_voiceVolume`); everything else stays on the effects bus.
#[must_use]
pub fn is_speech_sound(path: &str) -> bool {
    if is_normalized_sound_path(path) {
        is_speech_sound_normalized(path)
    } else {
        is_speech_sound_normalized(&normalize_sound_path(path))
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
    /// Linear loop volume.
    pub volume: f32,
    /// Attenuation range.
    pub range: f32,
    /// Playback frame counter on which this looping entity was last refreshed.
    pub last_seen_frame: u64,
}

/// Tracks active entity looping sample entities (`entityState.loopSound` and `.weap`
/// `readySound` / `firingSound` / `missileSound` loops), keyed by `(entity_num, normalized_path)`
/// so coexisting server and weapon-script loops play concurrently (#386).
#[derive(Resource, Default, Debug)]
pub struct LoopingEntitySounds {
    active: HashMap<(u16, String), ActiveLoopingSound>,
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

    /// Returns any tracked looping sound entry for `entity_num`, if active.
    #[must_use]
    pub fn get(&self, entity_num: u16) -> Option<&ActiveLoopingSound> {
        self.active
            .iter()
            .find(|((num, _), _)| *num == entity_num)
            .map(|(_, entry)| entry)
    }

    /// Returns the tracked looping sound entry for `(entity_num, path)`, if active.
    #[must_use]
    pub fn get_sound(&self, entity_num: u16, path: &str) -> Option<&ActiveLoopingSound> {
        let normalized = if is_normalized_sound_path(path) {
            path.to_owned()
        } else {
            normalize_sound_path(path)
        };
        self.active.get(&(entity_num, normalized))
    }

    /// Number of active looping sounds attached to `entity_num`.
    #[must_use]
    pub fn entity_count(&self, entity_num: u16) -> usize {
        self.active
            .keys()
            .filter(|(num, _)| *num == entity_num)
            .count()
    }

    /// Stops and despawns a single `(entity_num, path)` looping sound if present.
    pub fn stop_sound(&mut self, commands: &mut Commands, entity_num: u16, path: &str) -> bool {
        let normalized = if is_normalized_sound_path(path) {
            path.to_owned()
        } else {
            normalize_sound_path(path)
        };
        if let Some(entry) = self.active.remove(&(entity_num, normalized)) {
            despawn_sound(commands, entry.entity);
            true
        } else {
            false
        }
    }

    /// Stops and despawns every looping sound attached to `entity_num`.
    pub fn stop_entity(&mut self, commands: &mut Commands, entity_num: u16) -> bool {
        let before = self.active.len();
        self.active.retain(|(num, _), entry| {
            if *num == entity_num {
                despawn_sound(commands, entry.entity);
                false
            } else {
                true
            }
        });
        self.active.len() < before
    }

    /// Stops and despawns any looping entity sound that was not refreshed on `current_frame`.
    ///
    /// Matches id Tech 3 / W:ET `S_ClearLoopingSounds` / `S_AddLoopingSound` semantics so
    /// entities leaving the snapshot / PVS without an explicit `StopEntity` never leak emitters.
    pub fn prune_stale(&mut self, commands: &mut Commands, current_frame: u64) -> usize {
        let before = self.active.len();
        self.active.retain(|_, entry| {
            if entry.last_seen_frame < current_frame {
                despawn_sound(commands, entry.entity);
                false
            } else {
                true
            }
        });
        before - self.active.len()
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
            Without<crate::render::multiview::MultiviewCamera>,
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
    /// The mounted VFS, if any.
    #[must_use]
    pub fn vfs(&self) -> Option<&AudioVfs> {
        self.vfs.as_deref()
    }

    /// Loads `path` (graceful `None` + one warning when missing).
    pub fn load(&mut self, path: &str) -> Option<Handle<AudioSample>> {
        self.cache.load_or_get(
            path,
            self.vfs.as_deref().map(|v| v.0.as_ref()),
            self.embedded.as_deref(),
            self.asset_server.as_deref(),
        )
    }

    /// Returns the cached PCM WAV duration in milliseconds for `path`, falling back to a VFS
    /// header read and caching the result when not yet cached.
    pub fn duration_ms(&mut self, path: &str) -> Option<f64> {
        if let Some(dur) = self.cache.duration_ms(path) {
            return Some(dur);
        }
        let dur = sound_length_ms(self.vfs.as_deref(), path)?;
        self.cache.insert_duration_ms(path, dur);
        Some(dur)
    }

    /// Records a PCM WAV duration in milliseconds in the underlying [`SoundCache`].
    pub fn insert_duration_ms(&mut self, path: &str, duration_ms: f64) {
        self.cache.insert_duration_ms(path, duration_ms);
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

/// Mixing bus of a sound requested on the effects bus: `CHAN_ANNOUNCER` and speech
/// ([`is_speech_sound`]) mix on [`AudioBus::Voice`]; everything else — including world sounds
/// the cgame plays on `CHAN_VOICE` (`EV_GENERAL_SOUND`) and landing / water / gib cues — stays on
/// [`AudioBus::Effects`], so `s_voiceVolume` only scales speech. Other requested buses are kept.
fn bus_for(channel: SoundChannel, file: &str, requested: AudioBus) -> AudioBus {
    if requested == AudioBus::Effects
        && (channel == SoundChannel::Announcer || is_speech_sound(file))
    {
        AudioBus::Voice
    } else {
        requested
    }
}

/// `MAX_BUFFERED_SOUNDSCRIPTS`.
pub const MAX_BUFFERED_SOUND_SCRIPTS: usize = 16;

/// Length assumed for a buffered script sound whose duration cannot be read (non-PCM files).
pub const BUFFERED_SOUND_FALLBACK_MS: f64 = 2000.0;

/// `CG_AddBufferedSoundScript` / `CG_UpdateBufferedSoundScripts`: global sound scripts (HQ /
/// objective announcements of `EV_GLOBAL_SOUND`, `vschat`) play one after another, each once
/// the previous one's length has elapsed, instead of talking over each other.
#[derive(Resource, Debug, Default, Clone)]
pub struct BufferedSoundScripts {
    queue: std::collections::VecDeque<String>,
    /// End time of the sound playing at the queue front (`bufferedSoundScriptEndTime`).
    until_ms: Option<f64>,
}

impl BufferedSoundScripts {
    /// Queues a script name; dropped when [`MAX_BUFFERED_SOUND_SCRIPTS`] are already queued.
    pub fn push(&mut self, name: &str) -> bool {
        if self.queue.len() >= MAX_BUFFERED_SOUND_SCRIPTS {
            return false;
        }
        self.queue.push_back(name.to_owned());
        true
    }

    /// The script to start now: the queue front when nothing plays yet, or the next one once
    /// the playing sound ended (`cg.time > bufferedSoundScriptEndTime`). Call
    /// [`Self::started`] after starting it.
    pub fn poll(&mut self, now_ms: f64) -> Option<String> {
        if let Some(until) = self.until_ms {
            if now_ms <= until {
                return None;
            }
            self.queue.pop_front();
            self.until_ms = None;
        }
        self.queue.front().cloned()
    }

    /// Records that the front script started at `now_ms` and lasts `length_ms`.
    pub fn started(&mut self, now_ms: f64, length_ms: f64) {
        self.until_ms = Some(now_ms + length_ms.max(0.0));
    }

    /// Queued scripts, including the playing one.
    #[must_use]
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// Whether nothing is queued.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Drops every queued script (`cg.numbufferedSoundScripts = 0` on map restart).
    pub fn clear(&mut self) {
        self.queue.clear();
        self.until_ms = None;
    }
}

/// `trap_S_GetSoundLength` for a PCM WAV in the VFS, in milliseconds.
#[must_use]
pub fn sound_length_ms(vfs: Option<&AudioVfs>, file: &str) -> Option<f64> {
    let bytes = vfs?.0.read_bytes(&wav_file_name(file)?).ok()?;
    let info = crate::audio::stream::parse_wav_header(&bytes)?;
    Some(info.frames() as f64 * 1000.0 / f64::from(info.sample_rate))
}

/// The `.wav` VFS path of a sound file (`None` for other formats).
fn wav_file_name(file: &str) -> Option<Cow<'_, str>> {
    let norm: Cow<'_, str> = if is_normalized_sound_path(file) {
        Cow::Borrowed(file)
    } else {
        Cow::Owned(normalize_sound_path(file))
    };
    if norm.ends_with(".wav") {
        Some(norm)
    } else if crate::audio::scripts::has_sound_extension(&norm) {
        None
    } else {
        Some(Cow::Owned(format!("{norm}.wav")))
    }
}

/// Builds streamed samples for `streaming` sound scripts (`trap_S_StartStreamingSound`): the
/// PCM WAV is decoded block by block ([`crate::audio::stream::StreamedWav`]) instead of being
/// expanded into memory up front.
#[derive(SystemParam)]
pub struct SampleStreamer<'w> {
    assets: Option<ResMut<'w, Assets<AudioSample>>>,
    rate: Option<Res<'w, bevy_seedling::context::SampleRate>>,
}

impl SampleStreamer<'_> {
    /// A streamed sample of `file`, or `None` (not PCM WAV / no output rate yet) so callers fall
    /// back to the cached loader.
    pub fn load(&mut self, vfs: Option<&AudioVfs>, file: &str) -> Option<Handle<AudioSample>> {
        self.load_with_duration(vfs, file).map(|(h, _)| h)
    }

    /// Loads a streamed PCM WAV sample together with its duration in milliseconds from a single
    /// VFS read (avoiding a second full-file read+decompression in [`sound_length_ms`]).
    pub fn load_with_duration(
        &mut self,
        vfs: Option<&AudioVfs>,
        file: &str,
    ) -> Option<(Handle<AudioSample>, Option<f64>)> {
        let rate = self.rate.as_deref()?.get();
        let assets = self.assets.as_deref_mut()?;
        let bytes = vfs?.0.read_bytes(&wav_file_name(file)?).ok()?;
        let duration_ms = crate::audio::stream::parse_wav_header(&bytes)
            .map(|info| info.frames() as f64 * 1000.0 / f64::from(info.sample_rate));
        let sample =
            crate::audio::runtime::build_streamed_music_sample(std::sync::Arc::from(bytes), rate)?;
        Some((assets.add(sample), duration_ms))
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
                let menu_sound = crate::audio::cache::is_menu_sound_path(path);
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

                let normalized = if is_normalized_sound_path(path) {
                    path.clone()
                } else {
                    normalize_sound_path(path)
                };
                let key = (*entity_num, normalized.clone());

                if let Some(existing) = loops.active.get_mut(&key) {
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
                    let old_entity = existing.entity;
                    loops.active.remove(&key);
                    despawn_sound(&mut commands, old_entity);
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
                loops.active.insert(
                    key,
                    ActiveLoopingSound {
                        entity,
                        path: normalized,
                        pos: *pos,
                        volume: *volume,
                        range: *range,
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

/// Loads a resolved sound: streamed for `streaming` scripts when possible, else cached.
fn load_resolved(
    loader: &mut SoundLoader<'_>,
    streamer: &mut SampleStreamer<'_>,
    r: &ResolvedSound,
) -> Option<Handle<AudioSample>> {
    if r.streaming
        && let Some(handle) = streamer.load(loader.vfs(), &r.file)
    {
        return Some(handle);
    }
    loader.load(&r.file)
}

/// `CG_UpdateBufferedSoundScripts`: starts the next buffered global sound script once the
/// previous one finished (`CG_SoundPickOldestRandomSound(sound, NULL, -1)`: unpositioned, on the
/// script's channel).
#[allow(clippy::too_many_arguments)]
pub fn play_buffered_sound_scripts(
    mut commands: Commands,
    time: Res<Time<Real>>,
    mut buffered: ResMut<BufferedSoundScripts>,
    mut channels: ResMut<ChannelSounds>,
    mut loader: SoundLoader<'_>,
    mut streamer: SampleStreamer<'_>,
    scripts: Res<SoundScripts>,
    mut rng: ResMut<AudioRng>,
    mut frame: Local<u64>,
) {
    *frame += 1;
    if buffered.is_empty() {
        return;
    }
    let now = time.elapsed_secs_f64() * 1000.0;
    let Some(name) = buffered.poll(now) else {
        return;
    };
    let r = resolve_sound(&scripts, &name, rng.next_u32());
    let channel = r.channel.unwrap_or_default();
    let streamed = r
        .streaming
        .then(|| streamer.load_with_duration(loader.vfs(), &r.file))
        .flatten();
    let (handle, streamed_duration_ms) = match streamed {
        Some((h, dur)) => (Some(h), dur),
        None => (None, None),
    };
    let played = start_channel_sound(
        &mut commands,
        &mut channels.0,
        &mut loader,
        ChannelRequest {
            entity_num: LOCAL_SOUND_ENTITY,
            channel,
            flags: SoundFlags::NONE,
            file: &r.file,
            origin: None,
            volume: 1.0,
            range: SOUND_RANGE_DEFAULT,
            bus: bus_for(channel, &r.file, AudioBus::Effects),
            looping: false,
            frame: *frame,
            handle,
            listener_reverb: false,
        },
    );
    let length = if played.is_some() {
        if let Some(dur) = streamed_duration_ms {
            loader.insert_duration_ms(&r.file, dur);
            dur
        } else {
            loader
                .duration_ms(&r.file)
                .unwrap_or(BUFFERED_SOUND_FALLBACK_MS)
        }
    } else {
        0.0
    };
    buffered.started(now, length);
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
}

/// `S_StartSoundEx`: applies channel cut rules, then spawns and records the sound. An empty
/// `file` only applies the cut (`trap_S_StartSoundEx(NULL, n, CHAN_WEAPON, 0, SND_CUTOFF_ALL)`).
pub(crate) fn start_channel_sound(
    commands: &mut Commands,
    slots: &mut ChannelSlots<Entity>,
    loader: &mut SoundLoader<'_>,
    req: ChannelRequest<'_>,
) -> Option<Entity> {
    let file: Cow<'_, str> = if is_normalized_sound_path(req.file) {
        Cow::Borrowed(req.file)
    } else {
        Cow::Owned(normalize_sound_path(req.file))
    };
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
        AudioBus::Master | AudioBus::Effects => commands
            .spawn((EffectsSpatialPool, transform, player, effects))
            .id(),
        // Positional music / UI cues share the effects voices but never get room reverb.
        AudioBus::Music | AudioBus::Ui => commands
            .spawn((EffectsSpatialPool, NoReverb, transform, player, effects))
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
    fn repetitive_sfx_get_subtle_pitch_variation() {
        let gun = Some(GUNSHOT_PITCH_VARIATION);
        assert_eq!(pitch_variation("sound/weapons/mp40/mp40_fire.wav"), gun);
        assert_eq!(pitch_variation("sound/weapons/mg42/mg42_far.wav"), gun);
        assert_eq!(pitch_variation("sound/weapons/luger/luger_silence.wav"), gun);
        assert_eq!(
            pitch_variation("sound/player/footsteps/stone1.wav"),
            Some(FOOTSTEP_PITCH_VARIATION)
        );
        for expl in [
            "sound/weapons/grenade/gren_expl.wav",
            "sound/weapons/dynamite/dynamite_expl_far.wav",
            "sound/weapons/artillery/artillery_expl_1.wav",
        ] {
            assert_eq!(pitch_variation(expl), Some(EXPLOSION_PITCH_VARIATION), "{expl}");
        }
        assert_eq!(
            pitch_variation("sound/weapons/impact/stone2.wav"),
            Some(IMPACT_PITCH_VARIATION)
        );
        assert_eq!(
            pitch_variation("sound/weapons/grenade/bounce_hard1.wav"),
            Some(IMPACT_PITCH_VARIATION)
        );
        for native in [
            "sound/weapons/mp40/mp40_reload.wav",
            "sound/weapons/misc/silence_on.wav",
            "sound/chat/allies/medic1.wav",
            "sound/player/pain50_1.wav",
            "sound/menu/select.wav",
        ] {
            assert_eq!(pitch_variation(native), None, "{native}");
        }
    }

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
        // `trap_S_AddRealLoopingSound(.., range = dmgFlags, volume = onFireStart)`.
        let Some(PlaySoundEvent::LoopingEntity {
            entity_num: 12,
            active: true,
            volume,
            range,
            ..
        }) = play_sound_from_cgame(&CGameAudioEvent::Looping {
            entity_num: 12,
            sound_path: "sound/vehicles/tank/tank_move.wav".into(),
            origin: glam::Vec3::new(4.0, 5.0, 6.0),
            volume: 0.5,
            range: 600.0,
        })
        else {
            panic!("expected looping sound");
        };
        assert_eq!((volume, range), (0.5, 600.0));
        // #292: the cgame's explicit channel and `SND_*` flags win over the path heuristic
        // (landing would otherwise infer `CHAN_AUTO` too, medic calls `CHAN_AUTO`).
        let Some(PlaySoundEvent::Entity {
            entity_num: 3,
            channel,
            flags,
            origin: None,
            range,
            ..
        }) = play_sound_from_cgame(&CGameAudioEvent::ChannelSound {
            entity_num: 3,
            channel: etgold_cgame::CHAN_WEAPON,
            flags: etgold_cgame::SND_CUTOFF_ALL,
            sound_path: String::new(),
            origin: None,
            volume: 1.0,
            max_distance: 900.0,
        })
        else {
            panic!("expected channel sound");
        };
        assert_eq!(channel, SoundChannel::Weapon);
        assert_eq!(flags, SoundFlags::CUTOFF_ALL);
        assert_eq!(range, 900.0);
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
    fn stock_sounds_take_cg_event_channels_and_effects_bus() {
        // (path, channel of the ET:Legacy `trap_S_StartSound*` call, mixing bus)
        let cases = [
            (
                "sound/player/footsteps/step1.wav",
                SoundChannel::Body,
                AudioBus::Effects,
            ),
            (
                "sound/player/land1.wav",
                SoundChannel::Auto,
                AudioBus::Effects,
            ),
            (
                "sound/player/land_hurt.wav",
                SoundChannel::Auto,
                AudioBus::Effects,
            ),
            (
                "sound/player/watr_in.wav",
                SoundChannel::Auto,
                AudioBus::Effects,
            ),
            (
                "sound/player/watr_un.wav",
                SoundChannel::Auto,
                AudioBus::Effects,
            ),
            (
                "sound/player/gib.wav",
                SoundChannel::Auto,
                AudioBus::Effects,
            ),
            (
                "sound/player/pain50_1.wav",
                SoundChannel::Voice,
                AudioBus::Voice,
            ),
            (
                "sound/chat/allies/medic.wav",
                SoundChannel::Auto,
                AudioBus::Voice,
            ),
            (
                "sound/weapons/mp40/mp40_fire.wav",
                SoundChannel::Weapon,
                AudioBus::Effects,
            ),
            (
                "sound/weapons/impact/metal1.wav",
                SoundChannel::Auto,
                AudioBus::Effects,
            ),
            (
                "sound/weapons/grenade/gren_bounce1.wav",
                SoundChannel::Auto,
                AudioBus::Effects,
            ),
            (
                "sound/weapons/mg42/mg42_overheat.wav",
                SoundChannel::Auto,
                AudioBus::Effects,
            ),
            (
                "sound/weapons/grenade/gren_expl1.wav",
                SoundChannel::Auto,
                AudioBus::Effects,
            ),
        ];
        for (path, channel, bus) in cases {
            let ev = CGameAudioEvent::Spatial {
                sound_path: path.into(),
                origin: glam::Vec3::ZERO,
                entity_num: Some(3),
                volume: 1.0,
                max_distance: 0.0,
            };
            let Some(PlaySoundEvent::Entity {
                channel: got,
                bus: requested,
                ..
            }) = play_sound_from_cgame(&ev)
            else {
                panic!("{path}: expected entity sound");
            };
            assert_eq!(got, channel, "{path}");
            assert_eq!(bus_for(got, path, requested), bus, "{path}");
        }
        // A world sound the cgame plays on CHAN_VOICE (EV_GENERAL_SOUND) stays on Effects, so
        // `s_voiceVolume 0` never silences it; announcer cues always mix as speech.
        assert_eq!(
            bus_for(
                SoundChannel::Voice,
                "sound/world/alarm.wav",
                AudioBus::Effects
            ),
            AudioBus::Effects
        );
        assert_eq!(
            bus_for(
                SoundChannel::Announcer,
                "sound/misc/x.wav",
                AudioBus::Effects
            ),
            AudioBus::Voice
        );
        assert_eq!(
            bus_for(SoundChannel::Voice, "sound/chat/x.wav", AudioBus::Ui),
            AudioBus::Ui
        );
        // Explicit channel and flags pass through (the cgame `trap_S_StartSoundEx` path).
        let PlaySoundEvent::Entity { channel, flags, .. } = cgame_channel_sound(
            4,
            SoundChannel::Weapon,
            SoundFlags::CUTOFF_ALL,
            "",
            None,
            1.0,
            0.0,
        ) else {
            panic!("expected entity sound");
        };
        assert_eq!(channel, SoundChannel::Weapon);
        assert_eq!(flags, SoundFlags::CUTOFF_ALL);
    }

    #[test]
    fn buffered_sound_scripts_play_back_to_back() {
        let mut q = BufferedSoundScripts::default();
        assert!(q.push("axis_hq_objective_taken"));
        assert!(q.push("axis_hq_dynamite_planted"));
        // First plays immediately.
        assert_eq!(q.poll(0.0).as_deref(), Some("axis_hq_objective_taken"));
        q.started(0.0, 1500.0);
        // Nothing new while it plays (`cg.time <= bufferedSoundScriptEndTime`).
        assert_eq!(q.poll(1000.0), None);
        assert_eq!(q.poll(1500.0), None);
        assert_eq!(q.poll(1501.0).as_deref(), Some("axis_hq_dynamite_planted"));
        q.started(1501.0, 0.0);
        assert_eq!(q.poll(1502.0), None);
        assert!(q.is_empty());
        for i in 0..MAX_BUFFERED_SOUND_SCRIPTS {
            assert!(q.push(&format!("s{i}")));
        }
        assert!(!q.push("overflow"), "MAX_BUFFERED_SOUNDSCRIPTS");
        q.clear();
        assert!(q.is_empty() && q.poll(0.0).is_none());
    }

    fn playback_test_app(script: &str) -> App {
        let mut app = App::new();
        let mut scripts = SoundScripts::default();
        scripts.extend(parse_sound_scripts(script));
        app.init_resource::<SoundCache>()
            .init_resource::<LoopingEntitySounds>()
            .init_resource::<ChannelSounds>()
            .init_resource::<BufferedSoundScripts>()
            .init_resource::<VoiceChatLists>()
            .init_resource::<AudioRng>()
            .init_resource::<Time<Real>>()
            .insert_resource(scripts)
            .add_message::<PlaySoundEvent>()
            .add_systems(
                Update,
                (handle_play_sound_events, play_buffered_sound_scripts).chain(),
            );
        app
    }

    #[test]
    fn global_hq_scripts_queue_instead_of_overlapping() {
        let mut app = playback_test_app(
            "hq_a { sound sound/vo/a.wav announcer global }
             hq_b { sound sound/vo/b.wav announcer global }",
        );
        {
            let mut cache = app.world_mut().resource_mut::<SoundCache>();
            cache.insert_preloaded("sound/vo/a.wav", Handle::default());
            cache.insert_preloaded("sound/vo/b.wav", Handle::default());
        }
        for name in ["hq_a", "hq_b"] {
            app.world_mut().write_message(PlaySoundEvent::Global {
                path: name.to_owned(),
                volume: 1.0,
                bus: AudioBus::Effects,
            });
        }
        app.update();
        let playing = |app: &mut App| {
            app.world_mut()
                .query::<(&SamplePlayer, Has<VoiceBusPool>)>()
                .iter(app.world())
                .map(|(_, voice)| voice)
                .collect::<Vec<_>>()
        };
        // Only the first announcement starts, on the voice bus (CHAN_ANNOUNCER).
        assert_eq!(playing(&mut app), vec![true]);
        assert_eq!(app.world().resource::<BufferedSoundScripts>().len(), 2);
        app.update();
        assert_eq!(
            playing(&mut app).len(),
            1,
            "second waits for the first to end"
        );
        // Once the first ended (fallback length without a VFS), the second starts.
        let past = BUFFERED_SOUND_FALLBACK_MS / 1000.0 + 0.1;
        app.world_mut()
            .resource_mut::<Time<Real>>()
            .advance_by(std::time::Duration::from_secs_f64(past));
        app.update();
        assert_eq!(playing(&mut app).len(), 2);
        assert_eq!(app.world().resource::<BufferedSoundScripts>().len(), 1);
    }

    #[test]
    fn looping_entity_honours_volume_range_and_global_scripts() {
        let mut app = playback_test_app("amb_global { sound sound/world/wind.wav global looping }");
        {
            let mut cache = app.world_mut().resource_mut::<SoundCache>();
            cache.insert_preloaded("sound/world/wind.wav", Handle::default());
            cache.insert_preloaded("sound/world/gen.wav", Handle::default());
        }
        app.world_mut()
            .write_message(PlaySoundEvent::LoopingEntity {
                entity_num: 7,
                path: "amb_global".to_owned(),
                pos: Vec3::new(100.0, 0.0, 0.0),
                volume: 0.5,
                range: 2000.0,
                active: true,
            });
        app.world_mut()
            .write_message(PlaySoundEvent::LoopingEntity {
                entity_num: 8,
                path: "sound/world/gen.wav".to_owned(),
                pos: Vec3::new(5.0, 0.0, 0.0),
                volume: 0.25,
                range: 600.0,
                active: true,
            });
        app.update();
        let loops = app.world().resource::<LoopingEntitySounds>();
        let global = loops.get(7).unwrap().entity;
        let spatial = loops.get(8).unwrap();
        assert_eq!((spatial.volume, spatial.range), (0.25, 600.0));
        let spatial = spatial.entity;
        // `global` scripts are unattenuated: no spatial transform / pool.
        assert!(app.world().get::<Transform>(global).is_none());
        assert!(app.world().get::<EffectsBusPool>(global).is_some());
        assert!(app.world().get::<EffectsSpatialPool>(spatial).is_some());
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
            bus_for(SoundChannel::Announcer, &r.file, AudioBus::Effects),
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
            (7, "sound/world/generator.wav".to_owned()),
            ActiveLoopingSound {
                entity: e1,
                path: "sound/world/generator.wav".to_owned(),
                pos: Vec3::ZERO,
                volume: 1.0,
                range: SOUND_RANGE_DEFAULT,
                last_seen_frame: 1,
            },
        );
        loops.active.insert(
            (12, "sound/vehicles/tank/idle.wav".to_owned()),
            ActiveLoopingSound {
                entity: e2,
                path: "sound/vehicles/tank/idle.wav".to_owned(),
                pos: Vec3::new(10.0, 0.0, 0.0),
                volume: 1.0,
                range: SOUND_RANGE_DEFAULT,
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
            (3, "sound/weapons/dynamite/dynamite_timer.wav".to_owned()),
            ActiveLoopingSound {
                entity: stale_ent,
                path: "sound/weapons/dynamite/dynamite_timer.wav".to_owned(),
                pos: Vec3::ZERO,
                volume: 1.0,
                range: SOUND_RANGE_DEFAULT,
                last_seen_frame: 4,
            },
        );
        loops.active.insert(
            (8, "sound/vehicles/tank/tank_move.wav".to_owned()),
            ActiveLoopingSound {
                entity: fresh_ent,
                path: "sound/vehicles/tank/tank_move.wav".to_owned(),
                pos: Vec3::new(5.0, 0.0, 0.0),
                volume: 1.0,
                range: SOUND_RANGE_DEFAULT,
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

    #[test]
    fn coexisting_entity_and_weapon_loops_play_concurrently_and_transition_cleanly() {
        // #386: entity `loopSound` and `.weap` `readySound`/`firingSound` loops on the same
        // entity coexist without overwriting each other, and idle->fire prunes only the old
        // weapon loop.
        let mut app = playback_test_app("");
        {
            let mut cache = app.world_mut().resource_mut::<SoundCache>();
            cache.insert_preloaded("sound/world/hum.wav", Handle::default());
            cache.insert_preloaded(
                "sound/weapons/flamethrower/flame_ready.wav",
                Handle::default(),
            );
            cache.insert_preloaded(
                "sound/weapons/flamethrower/flame_fire.wav",
                Handle::default(),
            );
        }

        // Frame 1: entity 4 emits both its entity loopSound and its weapon `readySound`.
        app.world_mut()
            .write_message(PlaySoundEvent::LoopingEntity {
                entity_num: 4,
                path: "sound/world/hum.wav".to_owned(),
                pos: Vec3::ZERO,
                volume: 1.0,
                range: SOUND_RANGE_DEFAULT,
                active: true,
            });
        app.world_mut()
            .write_message(PlaySoundEvent::LoopingEntity {
                entity_num: 4,
                path: "sound/weapons/flamethrower/flame_ready.wav".to_owned(),
                pos: Vec3::ZERO,
                volume: 1.0,
                range: SOUND_RANGE_DEFAULT,
                active: true,
            });
        app.update();
        let (hum_ent, ready_ent) = {
            let loops = app.world().resource::<LoopingEntitySounds>();
            assert_eq!(loops.entity_count(4), 2);
            (
                loops.get_sound(4, "sound/world/hum.wav").unwrap().entity,
                loops
                    .get_sound(4, "sound/weapons/flamethrower/flame_ready.wav")
                    .unwrap()
                    .entity,
            )
        };

        // Frame 2: transition from `readySound` to `firingSound` while `hum.wav` persists.
        app.world_mut()
            .write_message(PlaySoundEvent::LoopingEntity {
                entity_num: 4,
                path: "sound/world/hum.wav".to_owned(),
                pos: Vec3::new(10.0, 0.0, 0.0),
                volume: 1.0,
                range: SOUND_RANGE_DEFAULT,
                active: true,
            });
        app.world_mut()
            .write_message(PlaySoundEvent::LoopingEntity {
                entity_num: 4,
                path: "sound/weapons/flamethrower/flame_fire.wav".to_owned(),
                pos: Vec3::new(10.0, 0.0, 0.0),
                volume: 1.0,
                range: SOUND_RANGE_DEFAULT,
                active: true,
            });
        app.update();
        {
            let loops = app.world().resource::<LoopingEntitySounds>();
            assert_eq!(loops.entity_count(4), 2);
            assert_eq!(
                loops.get_sound(4, "sound/world/hum.wav").unwrap().entity,
                hum_ent,
                "coexisting entity loopSound must stay alive without restarting"
            );
            assert!(
                loops
                    .get_sound(4, "sound/weapons/flamethrower/flame_ready.wav")
                    .is_none(),
                "stale readySound must be pruned on transition to firingSound"
            );
            assert!(
                loops
                    .get_sound(4, "sound/weapons/flamethrower/flame_fire.wav")
                    .is_some()
            );
        }
        assert!(app.world().get_entity(ready_ent).is_err());

        // Frame 3: `StopEntity` stops all remaining loops on entity 4.
        app.world_mut()
            .write_message(PlaySoundEvent::StopEntity { entity_num: 4 });
        app.update();
        assert_eq!(
            app.world()
                .resource::<LoopingEntitySounds>()
                .entity_count(4),
            0
        );
    }
}
